//! Structured traces, to be used by programs like a trace server.

use std::collections::VecDeque;
use std::fmt::Display;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::datamodel::data_to_json;
use crate::fsm::{Event, Fsm, SessionId, State, Transition};
use crate::tracer::{DefaultTracerFactory, TraceMode, Tracer, TracerFactory};

/// A single trace of a session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TraceRecord {
    /// Consecutive number in the [TraceHistory], starting with 1.
    pub sequence: u64,
    /// Milliseconds since 1970-01-01 UTC.
    pub time_ms: i64,
    pub session: SessionId,
    #[serde(flatten)]
    pub content: TraceContent,
}

/// What happened. In JSON the member "type" contains the name of the variant.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum TraceContent {
    /// Always the first record of a session.
    SessionStarted {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        file: Option<String>,
        datamodel: String,
        /// Set if the session was started by an \<invoke\>.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent: Option<SessionId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        invoke_id: Option<String>,
    },
    /// Always the last record of a session.
    SessionEnded {
        /// True if the session was aborted by a panic.
        failed: bool,
    },
    StateEntered {
        state: String,
    },
    StateExited {
        state: String,
    },
    /// A transition is taken. The exited and entered states follow.\
    /// Source and index identify the transition, also if the same FSM is loaded again.
    TransitionTaken {
        source: String,
        /// Zero based position in the transitions of the source, in document order.
        index: usize,
        targets: Vec<String>,
        /// The event descriptors, empty for eventless transitions.
        events: Vec<String>,
    },
    /// The event was added to the internal queue.
    InternalEventSent {
        event: TraceEvent,
    },
    InternalEventReceived {
        event: TraceEvent,
    },
    /// The event was sent to a session.
    ExternalEventSent {
        event: TraceEvent,
        to: SessionId,
    },
    ExternalEventReceived {
        event: TraceEvent,
    },
}

/// Copy of an event at the time of the trace.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TraceEvent {
    pub name: String,
    /// "platform", "internal" or "external"
    pub event_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub send_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invoke_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    /// The content or an object with the parameters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl From<&Event> for TraceEvent {
    fn from(event: &Event) -> Self {
        let data = match (&event.content, &event.param_values) {
            (Some(content), _) => Some(data_to_json(content, false)),
            (None, Some(params)) => Some(Value::Object(
                params
                    .iter()
                    .map(|p| (p.name.clone(), data_to_json(&p.value, false)))
                    .collect(),
            )),
            (None, None) => None,
        };
        TraceEvent {
            name: event.name.clone(),
            event_type: event.etype.name().to_string(),
            send_id: event.sendid.clone(),
            invoke_id: event.invoke_id.clone(),
            origin: event.origin.clone(),
            data,
        }
    }
}

#[derive(Debug)]
struct HistoryState {
    last_sequence: u64,
    records: VecDeque<Arc<TraceRecord>>,
}

/// Keeps the last records of all sessions.\
/// Sessions are never blocked by slow readers. If a reader is too slow, it misses the oldest records.
#[derive(Debug)]
pub struct TraceHistory {
    capacity: usize,
    state: Mutex<HistoryState>,
    changed: Condvar,
}

impl TraceHistory {
    /// capacity - Maximal number of records to keep.
    pub fn new(capacity: usize) -> TraceHistory {
        TraceHistory {
            capacity: capacity.max(1),
            state: Mutex::new(HistoryState {
                last_sequence: 0,
                records: VecDeque::new(),
            }),
            changed: Condvar::new(),
        }
    }

    pub fn add(&self, session: SessionId, content: TraceContent) {
        let mut state = self.state.lock().unwrap();
        state.last_sequence += 1;
        let record = TraceRecord {
            sequence: state.last_sequence,
            time_ms: chrono::Utc::now().timestamp_millis(),
            session,
            content,
        };
        if state.records.len() == self.capacity {
            state.records.pop_front();
        }
        state.records.push_back(Arc::new(record));
        drop(state);
        self.changed.notify_all();
    }

    /// Gets all kept records after the specified sequence number, 0 for all.\
    /// If the first one is not the direct successor, records were lost.
    pub fn read_after(&self, sequence: u64) -> Vec<Arc<TraceRecord>> {
        Self::records_after(&self.state.lock().unwrap(), sequence)
    }

    /// Same as [read_after](TraceHistory::read_after), but waits until there is at least one record.
    /// The result is empty if the timeout is exceeded.
    pub fn wait_after(&self, sequence: u64, timeout: Duration) -> Vec<Arc<TraceRecord>> {
        let guard = self.state.lock().unwrap();
        let (guard, _) = self
            .changed
            .wait_timeout_while(guard, timeout, |state| state.last_sequence <= sequence)
            .unwrap();
        Self::records_after(&guard, sequence)
    }

    fn records_after(state: &HistoryState, sequence: u64) -> Vec<Arc<TraceRecord>> {
        let missing = state.last_sequence.saturating_sub(sequence) as usize;
        let skip = state.records.len().saturating_sub(missing);
        state.records.iter().skip(skip).cloned().collect()
    }
}

/// Adds sessions, states, transitions and events to a [TraceHistory], independent of the trace mode.\
/// All traces are also passed to another tracer, which considers the trace mode as usual.
#[derive(Debug)]
pub struct RecordTracer {
    history: Arc<TraceHistory>,
    inner: Box<dyn Tracer>,
}

impl RecordTracer {
    pub fn new(history: Arc<TraceHistory>, inner: Box<dyn Tracer>) -> RecordTracer {
        RecordTracer { history, inner }
    }
}

impl Tracer for RecordTracer {
    fn trace(&self, session_id: SessionId, msg: &str) {
        self.inner.trace(session_id, msg);
    }

    fn enable_trace(&mut self, flag: TraceMode) {
        self.inner.enable_trace(flag);
    }

    fn disable_trace(&mut self, flag: TraceMode) {
        self.inner.disable_trace(flag);
    }

    fn is_trace(&self, flag: TraceMode) -> bool {
        self.inner.is_trace(flag)
    }

    fn trace_mode(&self) -> TraceMode {
        self.inner.trace_mode()
    }

    fn enter_method(&self, session_id: SessionId, what: &str, arguments: &[(&str, &dyn Display)]) {
        self.inner.enter_method(session_id, what, arguments);
    }

    fn exit_method(&self, session_id: SessionId, what: &str, arguments: &[(&str, &dyn Display)]) {
        self.inner.exit_method(session_id, what, arguments);
    }

    fn session_started(&self, session_id: SessionId, fsm: &Fsm) {
        let content = TraceContent::SessionStarted {
            name: fsm.name.clone(),
            file: fsm.file.clone(),
            datamodel: fsm.datamodel.clone(),
            parent: fsm.parent_session_id,
            invoke_id: fsm.caller_invoke_id.clone(),
        };
        self.history.add(session_id, content);
        self.inner.session_started(session_id, fsm);
    }

    fn session_ended(&self, session_id: SessionId, failed: bool) {
        self.history
            .add(session_id, TraceContent::SessionEnded { failed });
        self.inner.session_ended(session_id, failed);
    }

    fn trace_transition(&self, session_id: SessionId, fsm: &Fsm, t: &Transition) {
        let source = fsm.get_state_by_id(t.source);
        let content = TraceContent::TransitionTaken {
            source: source.name.clone(),
            index: source
                .transitions
                .iterator()
                .position(|id| *id == t.id)
                .unwrap_or_default(),
            targets: t
                .target
                .iter()
                .map(|id| fsm.get_state_by_id(*id).name.clone())
                .collect(),
            events: t.events.clone(),
        };
        self.history.add(session_id, content);
        self.inner.trace_transition(session_id, fsm, t);
    }

    fn trace_enter_state(&self, session_id: SessionId, s: &State) {
        let state = s.name.clone();
        self.history
            .add(session_id, TraceContent::StateEntered { state });
        self.inner.trace_enter_state(session_id, s);
    }

    fn trace_exit_state(&self, session_id: SessionId, s: &State) {
        let state = s.name.clone();
        self.history
            .add(session_id, TraceContent::StateExited { state });
        self.inner.trace_exit_state(session_id, s);
    }

    fn event_internal_sent(&self, session_id: SessionId, what: &Event) {
        let event = what.into();
        self.history
            .add(session_id, TraceContent::InternalEventSent { event });
        self.inner.event_internal_sent(session_id, what);
    }

    fn event_internal_received(&self, session_id: SessionId, what: &Event) {
        let event = what.into();
        self.history
            .add(session_id, TraceContent::InternalEventReceived { event });
        self.inner.event_internal_received(session_id, what);
    }

    fn event_external_sent(
        &self,
        from_session_id: SessionId,
        to_session_id: SessionId,
        what: &Event,
    ) {
        let content = TraceContent::ExternalEventSent {
            event: what.into(),
            to: to_session_id,
        };
        self.history.add(from_session_id, content);
        self.inner
            .event_external_sent(from_session_id, to_session_id, what);
    }

    fn event_external_received(&mut self, session_id: SessionId, what: &Event) {
        let event = what.into();
        self.history
            .add(session_id, TraceContent::ExternalEventReceived { event });
        self.inner.event_external_received(session_id, what);
    }
}

/// Creates [RecordTracer]s for a common history. To be used with
/// [set_tracer_factory](crate::tracer::set_tracer_factory).
pub struct RecordTracerFactory {
    history: Arc<TraceHistory>,
    inner: Box<dyn TracerFactory>,
}

impl RecordTracerFactory {
    /// The traces are also printed by the default tracer.
    pub fn new(history: Arc<TraceHistory>) -> RecordTracerFactory {
        RecordTracerFactory {
            history,
            inner: Box::new(DefaultTracerFactory::new()),
        }
    }
}

impl TracerFactory for RecordTracerFactory {
    fn create(&mut self) -> Box<dyn Tracer> {
        Box::new(RecordTracer::new(self.history.clone(), self.inner.create()))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;
    use crate::datamodel::{create_data_arc, Data};
    use crate::fsm::ParamPair;

    fn sequences(records: &[Arc<TraceRecord>]) -> Vec<u64> {
        records.iter().map(|r| r.sequence).collect()
    }

    #[test]
    fn history_keeps_the_last_records() {
        let history = TraceHistory::new(3);
        assert!(history.read_after(0).is_empty());
        for _ in 0..5 {
            history.add(1, TraceContent::SessionEnded { failed: false });
        }
        assert_eq!(sequences(&history.read_after(0)), [3, 4, 5]);
        assert_eq!(sequences(&history.read_after(3)), [4, 5]);
        assert!(history.read_after(5).is_empty());
        assert!(history.read_after(99).is_empty());
    }

    #[test]
    fn wait_returns_with_the_next_record_or_after_the_timeout() {
        let history = Arc::new(TraceHistory::new(3));
        assert!(history.wait_after(0, Duration::from_millis(20)).is_empty());
        let writer = history.clone();
        let thread = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            writer.add(1, TraceContent::SessionEnded { failed: false });
        });
        let records = history.wait_after(0, Duration::from_secs(20));
        assert_eq!(sequences(&records), [1]);
        thread.join().unwrap();
    }

    #[test]
    fn records_can_be_converted_to_json_and_back() {
        let mut event = Event::new_simple("e");
        event.param_values = Some(vec![ParamPair::new("p", &Data::Integer(1))]);
        let record = TraceRecord {
            sequence: 7,
            time_ms: 8,
            session: 9,
            content: TraceContent::ExternalEventSent {
                event: (&event).into(),
                to: 10,
            },
        };
        let json = serde_json::to_value(&record).unwrap();
        assert_eq!(
            json,
            serde_json::json!({"sequence": 7, "timeMs": 8, "session": 9, "to": 10,
                "type": "externalEventSent",
                "event": {"name": "e", "eventType": "external", "data": {"p": 1}}})
        );
        assert_eq!(serde_json::from_value::<TraceRecord>(json).unwrap(), record);
    }

    /// The session possibly holds a lock while it creates a trace.
    #[test]
    fn locked_data_does_not_block() {
        let locked = create_data_arc(Data::Integer(1));
        let guard = locked.lock().unwrap();
        let mut event = Event::new_simple("e");
        event.content = Some(Data::Map(HashMap::from([(
            "a".to_string(),
            locked.clone(),
        )])));
        let trace = TraceEvent::from(&event);
        drop(guard);
        assert_eq!(trace.data, Some(serde_json::json!({"a": "<locked arc>"})));
    }
}
