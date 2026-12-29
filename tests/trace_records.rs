//! Tests the structured traces with running sessions.
#![cfg(all(
    feature = "Trace_Records",
    feature = "RfsmExpressionModel",
    feature = "xml"
))]

use std::collections::HashSet;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use serde_json::json;

use rufsm::actions::{Action, ActionWrapper};
use rufsm::datamodel::Data;
use rufsm::fsm::{Event, FinishMode, GlobalData, ScxmlSession, SessionId, EVENT_CANCEL_SESSION};
use rufsm::fsm_executor::FsmExecutor;
use rufsm::tracer::trace_records::{RecordTracerFactory, TraceContent, TraceHistory, TraceRecord};
use rufsm::tracer::{set_tracer_factory, TraceMode};

/// The tracer factory is global, so all tests share the history.
fn history() -> &'static Arc<TraceHistory> {
    static HISTORY: OnceLock<Arc<TraceHistory>> = OnceLock::new();
    HISTORY.get_or_init(|| {
        let history = Arc::new(TraceHistory::new(100_000));
        set_tracer_factory(Box::new(RecordTracerFactory::new(history.clone())));
        history
    })
}

fn start(content: &str, actions: ActionWrapper) -> ScxmlSession {
    history();
    let xml = format!(
        "<scxml xmlns='http://www.w3.org/2005/07/scxml' version='1.0' name='test' \
         datamodel='rfsm-expression' {}</scxml>",
        content
    );
    FsmExecutor::new_without_io_processor()
        .execute_with_data_from_xml(
            &xml,
            actions,
            &[],
            None,
            &String::new(),
            FinishMode::DISPOSE,
            // The records don't depend on the trace mode.
            TraceMode::NONE,
        )
        .unwrap()
}

fn send(session: &ScxmlSession, event: &str) {
    session
        .sender
        .send(Box::new(Event::new_simple(event)))
        .unwrap();
}

/// Waits until the session has ended and returns its records.
fn records_until_end(session: SessionId) -> Vec<Arc<TraceRecord>> {
    let mut records = Vec::new();
    let mut last = 0;
    loop {
        let new_records = history().wait_after(last, Duration::from_secs(20));
        last = new_records.last().expect("Session doesn't end").sequence;
        records.extend(new_records.into_iter().filter(|r| r.session == session));
        if matches!(
            records.last().map(|r| &r.content),
            Some(TraceContent::SessionEnded { .. })
        ) {
            return records;
        }
    }
}

/// Short description of all records, events only by name.
fn describe(records: &[Arc<TraceRecord>]) -> Vec<String> {
    records
        .iter()
        .map(|r| match &r.content {
            TraceContent::SessionStarted { name, .. } => format!("start {}", name),
            TraceContent::SessionEnded { failed } => format!("end {}", failed),
            TraceContent::SessionPaused => "pause".to_string(),
            TraceContent::SessionResumed => "resume".to_string(),
            TraceContent::StateEntered { state } => format!("+{}", state),
            TraceContent::StateExited { state } => format!("-{}", state),
            TraceContent::TransitionTaken {
                source,
                index,
                targets,
                ..
            } => format!("{}[{}]->{}", source, index, targets.join(" ")),
            TraceContent::InternalEventSent { event } => format!("raise {}", event.name),
            TraceContent::InternalEventReceived { event } => format!("internal {}", event.name),
            TraceContent::ExternalEventSent { event, .. } => format!("send {}", event.name),
            TraceContent::RemoteEventSent { event, .. } => format!("remote {}", event.name),
            TraceContent::ExternalEventReceived { event } => format!("external {}", event.name),
        })
        .collect()
}

#[test]
fn states_transitions_and_events_are_recorded() {
    let session = start(
        "initial='p'><parallel id='p'>\
         <state id='a' initial='a1'><state id='a1'>\
           <transition event='never' target='a2'/>\
           <transition event='go' target='a2'><raise event='done'/></transition></state>\
           <state id='a2'/></state>\
         <state id='b' initial='b1'><state id='b1'>\
           <transition event='go' target='b2'/></state><state id='b2'/></state>\
         <transition event='done' target='end'/>\
         </parallel><final id='end'/>",
        ActionWrapper::new(),
    );
    send(&session, "go");
    let records = records_until_end(session.session_id);
    assert_eq!(
        describe(&records),
        [
            "start test",
            "+p",
            "+a",
            "+a1",
            "+b",
            "+b1",
            "external go",
            "a1[1]->a2",
            "b1[0]->b2",
            "-b1",
            "-a1",
            "raise done",
            "+a2",
            "+b2",
            "internal done",
            "p[0]->end",
            "-b2",
            "-b",
            "-a2",
            "-a",
            "-p",
            "+end",
            "-end",
            "end false"
        ]
    );
}

#[test]
fn invoked_session_refers_to_its_parent() {
    let session = start(
        "initial='s'><state id='s'><invoke id='child' type='scxml'><content>\
           <scxml xmlns='http://www.w3.org/2005/07/scxml' version='1.0' name='inner' \
             datamodel='rfsm-expression'><state id='i'><onentry>\
             <send target='#_parent' event='hello'><param name='x' expr='[1,2]'/></send>\
           </onentry></state></scxml></content></invoke>\
         <transition event='hello' target='end'/></state><final id='end'/>",
        ActionWrapper::new(),
    );
    let records = records_until_end(session.session_id);
    let hello = records
        .iter()
        .find_map(|r| match &r.content {
            TraceContent::ExternalEventReceived { event } if event.name == "hello" => Some(event),
            _ => None,
        })
        .unwrap();
    assert_eq!(hello.data, Some(json!({"x": [1, 2]})));
    assert_eq!(hello.invoke_id.as_deref(), Some("child"));

    let child = history()
        .read_after(0)
        .into_iter()
        .find(|r| {
            matches!(&r.content, TraceContent::SessionStarted { parent, .. }
                if *parent == Some(session.session_id))
        })
        .unwrap();
    assert_eq!(
        child.content,
        TraceContent::SessionStarted {
            name: "inner".to_string(),
            file: None,
            datamodel: "rfsm-expression".to_string(),
            parent: Some(session.session_id),
            invoke_id: Some("child".to_string()),
            run: None,
        }
    );
    let child_records = records_until_end(child.session);
    assert_eq!(child_records[0].sequence, child.sequence);
    let description = describe(&child_records);
    assert_eq!(
        &description[description.len() - 3..],
        [
            &format!("external {}", EVENT_CANCEL_SESSION),
            "-i",
            "end false"
        ]
    );
}

struct PanicAction {}

impl Action for PanicAction {
    fn execute(&self, _arguments: &[Data], _global: &GlobalData) -> Result<Data, String> {
        panic!("Expected by the test");
    }

    fn get_copy(&self) -> Box<dyn Action> {
        Box::new(PanicAction {})
    }
}

/// The global data is locked while the action panics.
#[test]
fn panic_ends_the_session_as_failed() {
    let mut actions = ActionWrapper::new();
    actions.add_action("fail", Box::new(PanicAction {}));
    let session = start(
        "><state id='s'><transition event='go'><script>fail()</script></transition></state>",
        actions,
    );
    send(&session, "go");
    let records = records_until_end(session.session_id);
    assert_eq!(
        describe(&records),
        ["start test", "+s", "external go", "s[0]->", "end true"]
    );
}

#[test]
fn sequence_is_ascending_without_gaps() {
    let sessions: Vec<SessionId> = (0..20)
        .map(|_| start("><final id='end'/>", ActionWrapper::new()).session_id)
        .collect();
    for session in sessions {
        assert_eq!(
            describe(&records_until_end(session)),
            ["start test", "+end", "-end", "end false"]
        );
    }
    let records = history().read_after(0);
    let sequences: HashSet<u64> = records.iter().map(|r| r.sequence).collect();
    assert_eq!(sequences.len() as u64, records.last().unwrap().sequence);
    assert!(records.windows(2).all(|r| r[0].sequence < r[1].sequence));
}

/// The loop has no events, so the session never looks into its queue.
#[test]
fn cancel_of_endless_loop_is_traced() {
    struct Wait;
    impl Action for Wait {
        fn execute(&self, _: &[Data], _: &GlobalData) -> Result<Data, String> {
            std::thread::sleep(Duration::from_millis(1));
            Ok(Data::Null())
        }
        fn get_copy(&self) -> Box<dyn Action> {
            Box::new(Wait)
        }
    }
    let mut actions = ActionWrapper::new();
    actions.add_action("wait", Box::new(Wait));
    let session = start(
        "><state id='a'><transition target='b'><script>wait()</script></transition></state>\
         <state id='b'><transition target='a'/></state>",
        actions,
    );
    std::thread::sleep(Duration::from_millis(20));
    session.cancel();
    let cancelled = records_until_end(session.session_id)
        .iter()
        .filter(|r| match &r.content {
            TraceContent::ExternalEventReceived { event } => event.name == EVENT_CANCEL_SESSION,
            _ => false,
        })
        .count();
    assert_eq!(cancelled, 1);
}
