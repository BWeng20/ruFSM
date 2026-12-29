//! Structured traces, to be used by programs like a trace server.

use std::collections::{BTreeMap, VecDeque};
use std::fmt::Display;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::datamodel::data_to_json;
use crate::fsm::{Event, Fsm, SessionId, State, Transition};
use crate::fsm_executor::RunId;
use crate::tracer::fsm_model::FsmModel;
use crate::tracer::session_control::{EvaluationCallback, SessionControl};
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
        /// Set if the session was started by a server.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run: Option<RunId>,
    },
    /// Always the last record of a session.
    SessionEnded {
        /// True if the session was aborted by a panic.
        failed: bool,
    },
    /// The session handles no more events, but finishes the current one.
    SessionPaused,
    SessionResumed,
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
    /// The event was sent to a session of another program.
    RemoteEventSent {
        event: TraceEvent,
        /// The address of the session.
        target: String,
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

/// Number of ended sessions that are kept by the [TraceHistory].
const MAX_ENDED_SESSIONS: usize = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SessionPhase {
    Running,
    Paused,
    Ended,
    /// Aborted by a panic.
    Failed,
}

/// Current status of a session, as result of all its traces.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionStatus {
    pub session: SessionId,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// Set if the session was started by an \<invoke\>.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<SessionId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invoke_id: Option<String>,
    /// Set if the session was started by a server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<RunId>,
    pub phase: SessionPhase,
    /// Names of the active states in the order they were entered.
    pub active_states: Vec<String>,
}

#[derive(Debug)]
struct SessionEntry {
    status: SessionStatus,
    model: Arc<FsmModel>,
    /// None if the session has ended.
    control: Option<SessionControl>,
}

#[derive(Debug, Default)]
struct HistoryState {
    last_sequence: u64,
    records: VecDeque<Arc<TraceRecord>>,
    sessions: BTreeMap<SessionId, SessionEntry>,
    ended_sessions: VecDeque<SessionId>,
}

impl HistoryState {
    /// Returns the control if the session has ended.
    fn update_session(
        &mut self,
        session: SessionId,
        content: &TraceContent,
    ) -> Option<SessionControl> {
        let SessionEntry {
            status, control, ..
        } = self.sessions.get_mut(&session)?;
        match content {
            TraceContent::StateEntered { state } => status.active_states.push(state.clone()),
            TraceContent::StateExited { state } => status.active_states.retain(|s| s != state),
            TraceContent::SessionPaused => status.phase = SessionPhase::Paused,
            TraceContent::SessionResumed => status.phase = SessionPhase::Running,
            TraceContent::SessionEnded { failed } => {
                let control = control.take();
                status.phase = if *failed {
                    SessionPhase::Failed
                } else {
                    SessionPhase::Ended
                };
                self.ended_sessions.push_back(session);
                if self.ended_sessions.len() > MAX_ENDED_SESSIONS {
                    if let Some(oldest) = self.ended_sessions.pop_front() {
                        self.sessions.remove(&oldest);
                    }
                }
                return control;
            }
            _ => {}
        }
        None
    }
}

/// Keeps the last records of all sessions and the current status of the sessions.\
/// Sessions are never blocked by slow readers. If a reader is too slow, it misses the oldest records.
#[derive(Debug)]
pub struct TraceHistory {
    capacity: usize,
    state: Mutex<HistoryState>,
    changed: Condvar,
    #[cfg(feature = "TraceServer")]
    changes: tokio::sync::watch::Sender<()>,
}

impl TraceHistory {
    /// capacity - Maximal number of records to keep.
    pub fn new(capacity: usize) -> TraceHistory {
        TraceHistory {
            capacity: capacity.max(1),
            state: Mutex::new(HistoryState::default()),
            changed: Condvar::new(),
            #[cfg(feature = "TraceServer")]
            changes: tokio::sync::watch::Sender::new(()),
        }
    }

    /// Adds the start of a session.\
    /// control - Used to control the session until it ends.\
    /// run - Set if the session belongs to a run of a [FsmServer](crate::fsm_server::FsmServer).
    pub fn add_session(
        &self,
        session: SessionId,
        fsm: &Fsm,
        control: &SessionControl,
        run: Option<RunId>,
    ) {
        let status = SessionStatus {
            session,
            name: fsm.name.clone(),
            file: fsm.file.clone(),
            parent: fsm.parent_session_id,
            invoke_id: fsm.caller_invoke_id.clone(),
            run,
            phase: SessionPhase::Running,
            active_states: Vec::new(),
        };
        let content = TraceContent::SessionStarted {
            name: fsm.name.clone(),
            file: fsm.file.clone(),
            datamodel: fsm.datamodel.clone(),
            parent: fsm.parent_session_id,
            invoke_id: fsm.caller_invoke_id.clone(),
            run,
        };
        let model = Arc::new(FsmModel::new(fsm));
        let mut state = self.state.lock().unwrap();
        let entry = SessionEntry {
            status,
            model,
            control: Some(control.clone()),
        };
        state.sessions.insert(session, entry);
        self.add_record(state, session, content);
    }

    pub fn add(&self, session: SessionId, content: TraceContent) {
        self.add_record(self.state.lock().unwrap(), session, content);
    }

    fn add_record(
        &self,
        mut state: MutexGuard<HistoryState>,
        session: SessionId,
        content: TraceContent,
    ) {
        let ended = state.update_session(session, &content);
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
        self.notify();
        if let Some(control) = ended {
            control.close();
        }
    }

    /// Informs all readers.
    pub(crate) fn notify(&self) {
        self.changed.notify_all();
        #[cfg(feature = "TraceServer")]
        self.changes.send_replace(());
    }

    /// Gets all kept records after the specified sequence number, 0 for all.\
    /// If the first one is not the direct successor, records were lost.
    pub fn read_after(&self, sequence: u64) -> Vec<Arc<TraceRecord>> {
        self.read_some_after(sequence, usize::MAX)
    }

    /// Same as [read_after](TraceHistory::read_after), but returns only the first records.
    pub fn read_some_after(&self, sequence: u64, max: usize) -> Vec<Arc<TraceRecord>> {
        Self::records_after(&self.state.lock().unwrap(), sequence, max)
    }

    /// Sequence number of the last record, 0 if there was none.
    pub fn last_sequence(&self) -> u64 {
        self.state.lock().unwrap().last_sequence
    }

    /// Gets the status of all running and of the last ended sessions, together with the sequence
    /// number of the last considered record.
    pub fn snapshot(&self) -> (u64, Vec<SessionStatus>) {
        let state = self.state.lock().unwrap();
        let sessions = state.sessions.values().map(|s| s.status.clone()).collect();
        (state.last_sequence, sessions)
    }

    /// Gets the model of a session of the [snapshot](TraceHistory::snapshot).
    pub fn model(&self, session: SessionId) -> Option<Arc<FsmModel>> {
        let state = self.state.lock().unwrap();
        state.sessions.get(&session).map(|s| s.model.clone())
    }

    /// Gets the control of a session that has not ended yet.
    fn control(state: &HistoryState, session: SessionId) -> Result<SessionControl, String> {
        match state.sessions.get(&session) {
            None => Err(format!("Unknown session {}", session)),
            Some(entry) => entry
                .control
                .clone()
                .ok_or_else(|| format!("Session {} has already ended", session)),
        }
    }

    /// Adds an event to the external event queue of a session.
    pub fn send_event(&self, session: SessionId, event: Event) -> Result<(), String> {
        if Self::control(&self.state.lock().unwrap(), session)?.send_event(event) {
            Ok(())
        } else {
            Err(format!("Session {} has already ended", session))
        }
    }

    /// Pauses a session, see [SessionControl].\
    /// owner - Any number, see [release_sessions](TraceHistory::release_sessions).
    pub fn pause_session(&self, session: SessionId, owner: u64) -> Result<(), String> {
        let state = self.state.lock().unwrap();
        if Self::control(&state, session)?.pause(owner) {
            self.add_record(state, session, TraceContent::SessionPaused);
        }
        Ok(())
    }

    /// Continues a paused session, independent of who has paused it.
    pub fn resume_session(&self, session: SessionId) -> Result<(), String> {
        let state = self.state.lock().unwrap();
        // The session can't trace anything before the state is unlocked.
        if Self::control(&state, session)?.resume() {
            self.add_record(state, session, TraceContent::SessionResumed);
        }
        Ok(())
    }

    /// Lets a paused session handle one event with all transitions that follow from it. If there is
    /// none, the session is paused again after the next one.
    pub fn step_session(&self, session: SessionId) -> Result<(), String> {
        if Self::control(&self.state.lock().unwrap(), session)?.step() {
            Ok(())
        } else {
            Err(format!("Session {} is not paused", session))
        }
    }

    /// Continues all sessions that are paused by this owner only.
    pub fn release_sessions(&self, owner: u64) {
        let sessions: Vec<SessionId> = {
            let state = self.state.lock().unwrap();
            state.sessions.keys().copied().collect()
        };
        for session in sessions {
            let state = self.state.lock().unwrap();
            if Self::control(&state, session).is_ok_and(|control| control.release(owner)) {
                self.add_record(state, session, TraceContent::SessionResumed);
            }
        }
    }

    /// Evaluates an expression in the datamodel of the session. It can also change data.\
    /// This is done between two events, also if the session is paused. The callback is called by the
    /// thread of the session.
    pub fn evaluate(
        &self,
        session: SessionId,
        expression: String,
        callback: EvaluationCallback,
    ) -> Result<(), String> {
        // The session can't end as long as the state is locked, so the callback is always called.
        let state = self.state.lock().unwrap();
        Self::control(&state, session)?.evaluate(expression, callback);
        Ok(())
    }

    /// Cancels a session and all sessions that were invoked by it. The current transition is finished
    /// before, events in the queue are not handled.\
    /// If the session was invoked itself, the parent is not informed, as there is no such event in
    /// SCXML.
    pub fn cancel_session(&self, session: SessionId) -> Result<(), String> {
        if Self::control(&self.state.lock().unwrap(), session)?.cancel() {
            Ok(())
        } else {
            Err(format!("Session {} has already ended", session))
        }
    }

    /// Is marked as changed after each new record.
    #[cfg(feature = "TraceServer")]
    pub fn changes(&self) -> tokio::sync::watch::Receiver<()> {
        self.changes.subscribe()
    }

    /// Same as [read_after](TraceHistory::read_after), but waits until there is at least one record.
    /// The result is empty if the timeout is exceeded.
    pub fn wait_after(&self, sequence: u64, timeout: Duration) -> Vec<Arc<TraceRecord>> {
        let guard = self.state.lock().unwrap();
        let (guard, _) = self
            .changed
            .wait_timeout_while(guard, timeout, |state| state.last_sequence <= sequence)
            .unwrap();
        Self::records_after(&guard, sequence, usize::MAX)
    }

    fn records_after(state: &HistoryState, sequence: u64, max: usize) -> Vec<Arc<TraceRecord>> {
        let missing = state.last_sequence.saturating_sub(sequence) as usize;
        let skip = state.records.len().saturating_sub(missing);
        state.records.iter().skip(skip).take(max).cloned().collect()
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

    fn session_started(
        &self,
        session_id: SessionId,
        fsm: &Fsm,
        control: &SessionControl,
        run: Option<RunId>,
    ) {
        self.history.add_session(session_id, fsm, control, run);
        self.inner.session_started(session_id, fsm, control, run);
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

    fn event_remote_sent(&self, from_session_id: SessionId, target: &str, what: &Event) {
        let content = TraceContent::RemoteEventSent {
            event: what.into(),
            target: target.to_string(),
        };
        self.history.add(from_session_id, content);
        self.inner.event_remote_sent(from_session_id, target, what);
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

        let content = TraceContent::RemoteEventSent {
            event: (&event).into(),
            target: "ws://h:1/a".to_string(),
        };
        assert_eq!(
            serde_json::to_value(&content).unwrap(),
            serde_json::json!({"type": "remoteEventSent", "target": "ws://h:1/a",
                "event": {"name": "e", "eventType": "external", "data": {"p": 1}}})
        );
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
