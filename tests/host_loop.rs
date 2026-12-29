//! Tests sessions without own threads.
#![cfg(all(feature = "RfsmExpressionModel", feature = "xml"))]

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use rufsm::actions::{Action, ActionWrapper};
use rufsm::datamodel::Data;
use rufsm::fsm::{Event, FinishMode, GlobalData, ScxmlSession};
use rufsm::fsm_executor::FsmExecutor;
use rufsm::host_loop::HostLoop;
#[cfg(feature = "Trace")]
use rufsm::tracer::TraceMode;

const LONG: Duration = Duration::from_secs(10);

fn scxml(content: &str) -> String {
    format!(
        "<scxml xmlns='http://www.w3.org/2005/07/scxml' version='1.0' \
         datamodel='rfsm-expression'>{}</scxml>",
        content
    )
}

fn start(executor: &FsmExecutor, content: &str) -> ScxmlSession {
    start_xml(executor, &scxml(content), ActionWrapper::new()).unwrap()
}

fn start_xml(
    executor: &FsmExecutor,
    xml: &str,
    actions: ActionWrapper,
) -> Result<ScxmlSession, String> {
    executor.clone().execute_with_data_from_xml(
        xml,
        actions,
        &[],
        None,
        &String::new(),
        FinishMode::KEEP,
        #[cfg(feature = "Trace")]
        TraceMode::NONE,
    )
}

fn new_loop() -> (FsmExecutor, HostLoop) {
    let executor = FsmExecutor::new_without_io_processor();
    let host = HostLoop::new(&executor);
    (executor, host)
}

fn send(session: &ScxmlSession, event: &str) {
    let event = Box::new(Event::new_simple(event));
    session.sender.send(event).unwrap();
}

/// Empty if the session is still active.
fn final_states(session: &ScxmlSession) -> Vec<String> {
    let global = session.global_data.lock().unwrap();
    global.final_configuration.clone().unwrap()
}

/// Calls the loop at the requested times until all sessions have ended.
fn run_until_end(host: &mut HostLoop) {
    let start = Instant::now();
    loop {
        let next_call = host.run(LONG);
        if host.is_empty() {
            return;
        }
        assert!(start.elapsed() < LONG, "The sessions don't end");
        thread::sleep(next_call.expect("The sessions wait forever"));
    }
}

/// Ends with the event "end", in state "pass" if "next" was received exactly once before.
const TWO_STEPS: &str = "<state id='a'><transition event='next' target='b'/>\
       <transition event='end' target='fail'/></state>\
     <state id='b'><transition event='next' target='fail'/>\
       <transition event='end' target='pass'/></state>\
     <final id='pass'/><final id='fail'/>";

const ENDLESS: &str = "<state id='a'><transition target='b'/></state>\
     <state id='b'><transition target='a'/></state>";

#[test]
fn sessions_only_work_inside_the_loop() {
    let (executor, mut host) = new_loop();
    assert!(host.is_empty());
    let session = start(&executor, TWO_STEPS);
    assert!(session.thread.is_none());
    send(&session, "next");
    thread::sleep(Duration::from_millis(30));
    assert!(session
        .global_data
        .lock()
        .unwrap()
        .configuration
        .toList()
        .iterator()
        .next()
        .is_none());

    assert_eq!(host.run(LONG), None);
    assert!(!host.is_empty());
    send(&session, "end");
    assert_eq!(host.run(LONG), None);
    assert_eq!(final_states(&session), ["pass"]);
    assert!(host.is_empty());
}

#[test]
fn events_are_delayed_and_canceled() {
    let (executor, mut host) = new_loop();
    let session = start(
        &executor,
        "<state id='a'><onentry><send event='second' delay='80ms'/>\
           <send event='canceled' id='c' delay='10ms'/><send event='first' delay='40ms'/>\
           <cancel sendid='c'/></onentry>\
           <transition event='first' target='b'/><transition event='*' target='fail'/></state>\
         <state id='b'><transition event='second' target='pass'/>\
           <transition event='*' target='fail'/></state>\
         <final id='pass'/><final id='fail'/>",
    );
    let begin = Instant::now();
    let next_call = host.run(LONG).unwrap();
    assert!(!next_call.is_zero() && next_call <= Duration::from_millis(40));
    run_until_end(&mut host);
    assert_eq!(final_states(&session), ["pass"]);
    assert!(begin.elapsed() >= Duration::from_millis(80));
}

/// The time of the event counts, not the order of the sessions.
#[test]
fn delayed_events_of_different_sessions_keep_their_order() {
    let (executor, mut host) = new_loop();
    let receiver = start(
        &executor,
        "<state id='a'><transition event='first' target='b'/>\
           <transition event='second' target='fail'/></state>\
         <state id='b'><transition event='second' target='pass'/></state>\
         <final id='pass'/><final id='fail'/>",
    );
    for (event, delay) in [("second", 20), ("first", 10)] {
        start(
            &executor,
            &format!(
                "<state id='s'><onentry><send target='#_scxml_{}' event='{}' delay='{}ms'/>\
                   <send event='end' delay='50ms'/></onentry>\
                   <transition event='end' target='e'/></state><final id='e'/>",
                receiver.session_id, event, delay
            ),
        );
    }
    host.run(Duration::ZERO);
    host.run(LONG);
    // Both are due now.
    thread::sleep(Duration::from_millis(30));
    run_until_end(&mut host);
    assert_eq!(final_states(&receiver), ["pass"]);
}

#[test]
fn invoked_sessions_are_part_of_the_loop() {
    let (executor, mut host) = new_loop();
    let session = start(
        &executor,
        &format!(
            "<state id='s'><invoke id='child' type='scxml'><content>{}</content></invoke>\
               <transition event='ready'><send target='#_child' event='ping'/></transition>\
               <transition event='done.invoke.child' target='t'/></state>\
             <state id='t'><invoke type='scxml'><content>{}</content></invoke>\
               <transition event='ready' target='pass'/></state>\
             <final id='pass'/>",
            scxml(
                "<state id='c'><onentry><send target='#_parent' event='ready'/></onentry>\
                   <transition event='ping' target='end'/></state><final id='end'/>"
            ),
            // Has to be canceled by the parent.
            scxml(
                "<state id='c'><onentry><send target='#_parent' event='ready'/></onentry></state>"
            )
        ),
    );
    assert_eq!(host.run(LONG), None);
    assert_eq!(final_states(&session), ["pass"]);
    assert!(host.is_empty());
}

#[test]
fn endless_loops_do_not_block_other_sessions() {
    let (executor, mut host) = new_loop();
    let endless = start(&executor, ENDLESS);
    let other = start(&executor, TWO_STEPS);
    send(&other, "next");
    send(&other, "end");
    let begin = Instant::now();
    assert_eq!(
        host.run(Duration::from_millis(100)),
        Some(Duration::ZERO),
        "There is always something to do"
    );
    assert!(begin.elapsed() < Duration::from_secs(5));
    assert_eq!(final_states(&other), ["pass"]);
    assert!(!host.is_empty());

    endless.cancel();
    assert_eq!(host.run(LONG), None);
    assert!(host.is_empty());
}

#[derive(Clone, Default)]
struct Count {
    calls: Arc<AtomicU32>,
}

impl Action for Count {
    fn execute(&self, _arguments: &[Data], _global: &GlobalData) -> Result<Data, String> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        Ok(Data::Boolean(false))
    }

    fn get_copy(&self) -> Box<dyn Action> {
        Box::new(self.clone())
    }
}

/// Conditions of transitions without event are only checked after a transition, so further calls of
/// the loop must not evaluate them.
#[test]
fn idle_sessions_do_not_evaluate_conditions() {
    let (executor, mut host) = new_loop();
    let count = Count::default();
    let mut actions = ActionWrapper::new();
    actions.add_action("count", Box::new(count.clone()));
    let content = "<state id='a'><transition cond='count()' target='fail'/>\
           <transition event='next'><log expr='1'/></transition></state><final id='fail'/>";
    let session = start_xml(&executor, &scxml(content), actions).unwrap();
    for calls in 1..=3 {
        for _ in 0..10 {
            assert_eq!(host.run(LONG), None);
        }
        assert_eq!(count.calls.load(Ordering::Relaxed), calls);
        send(&session, "next");
    }
}

/// Events can be sent by other threads, and sessions can be started there.
#[test]
fn other_threads_can_use_the_sessions() {
    let (executor, mut host) = new_loop();
    let other = executor.clone();
    let session = thread::spawn(move || {
        let session = start(&other, TWO_STEPS);
        send(&session, "next");
        send(&session, "end");
        session
    })
    .join()
    .unwrap();
    assert!(!host.is_empty());
    assert_eq!(host.run(LONG), None);
    assert_eq!(final_states(&session), ["pass"]);
}

#[test]
fn a_dropped_loop_removes_its_sessions() {
    let (mut executor, mut host) = new_loop();
    executor
        .execute_with_data_from_xml(
            &scxml(TWO_STEPS),
            ActionWrapper::new(),
            &[],
            None,
            &String::new(),
            FinishMode::DISPOSE,
            #[cfg(feature = "Trace")]
            TraceMode::NONE,
        )
        .unwrap();
    host.run(LONG);
    assert_eq!(executor.state.lock().unwrap().sessions.len(), 1);
    drop(host);
    assert!(executor.state.lock().unwrap().sessions.is_empty());
}

#[test]
fn unknown_datamodels_are_rejected() {
    let (executor, mut host) = new_loop();
    let unknown = scxml(TWO_STEPS).replace("rfsm-expression", "other");
    let message = start_xml(&executor, &unknown, ActionWrapper::new())
        .err()
        .unwrap();
    assert_eq!(message, "Unsupported datamodel 'other'");

    let session = start(
        &executor,
        &format!(
            "<state id='s'><invoke type='scxml'><content>{}</content></invoke>\
               <transition event='error.communication' target='pass'/></state>\
             <final id='pass'/>",
            unknown
        ),
    );
    host.run(LONG);
    assert_eq!(final_states(&session), ["pass"]);
}

#[cfg(feature = "Trace_Records")]
mod traced {
    use std::sync::{Mutex, OnceLock};

    use rufsm::datamodel::DataArc;
    use rufsm::fsm_server::FsmServer;
    use rufsm::tracer::set_tracer_factory;
    use rufsm::tracer::trace_connection::TraceConnection;
    use rufsm::tracer::trace_records::{RecordTracerFactory, TraceContent, TraceHistory};
    use serde_json::{json, Value};

    use super::*;

    /// The tracer factory is global, so all tests share the history.
    fn history() -> &'static Arc<TraceHistory> {
        static HISTORY: OnceLock<Arc<TraceHistory>> = OnceLock::new();
        HISTORY.get_or_init(|| {
            let history = Arc::new(TraceHistory::new(100_000));
            set_tracer_factory(Box::new(RecordTracerFactory::new(history.clone())));
            history
        })
    }

    #[test]
    fn sessions_can_be_controlled() {
        let history = history();
        let (executor, mut host) = new_loop();
        let session = start(
            &executor,
            "<datamodel><data id='n' expr='0'/></datamodel>\
             <state id='a'><transition event='add'><assign location='n' expr='n + 1'/></transition>\
               <transition event='end' target='pass'/></state><final id='pass'/>",
        );
        host.run(LONG);
        let id = session.session_id;
        let results = Arc::new(Mutex::new(Vec::new()));
        let evaluate = |host: &mut HostLoop, expression: &str| {
            let results = results.clone();
            let callback = move |result: Result<DataArc, String>| {
                let text = result.unwrap().lock().unwrap().to_string();
                results.lock().unwrap().push(text);
            };
            history
                .evaluate(id, expression.to_string(), Box::new(callback))
                .unwrap();
            assert_eq!(host.run(LONG), None);
        };

        history.pause_session(id, 1).unwrap();
        for event in ["add", "add", "add", "end"] {
            send(&session, event);
        }
        evaluate(&mut host, "n");
        history.step_session(id).unwrap();
        assert_eq!(host.run(LONG), None);
        evaluate(&mut host, "n");
        history.resume_session(id).unwrap();
        assert_eq!(host.run(LONG), None);
        assert_eq!(final_states(&session), ["pass"]);
        assert_eq!(*results.lock().unwrap(), ["0", "1"]);
    }

    #[derive(Clone)]
    struct Panic {}

    impl Action for Panic {
        fn execute(&self, _arguments: &[Data], _global: &GlobalData) -> Result<Data, String> {
            panic!("Expected")
        }

        fn get_copy(&self) -> Box<dyn Action> {
            Box::new(self.clone())
        }
    }

    #[test]
    fn a_panic_only_ends_its_own_session() {
        let history = history();
        let (executor, mut host) = new_loop();
        let mut actions = ActionWrapper::new();
        actions.add_action("fail", Box::new(Panic {}));
        let failing = executor
            .clone()
            .execute_with_data_from_xml(
                &scxml("<state id='a'><onentry><script>fail()</script></onentry></state>"),
                actions,
                &[],
                None,
                &String::new(),
                FinishMode::DISPOSE,
                TraceMode::NONE,
            )
            .unwrap();
        let other = start(&executor, TWO_STEPS);
        send(&other, "next");
        send(&other, "end");
        assert_eq!(host.run(LONG), None);
        assert_eq!(final_states(&other), ["pass"]);
        assert!(host.is_empty());
        assert!(!executor
            .state
            .lock()
            .unwrap()
            .sessions
            .contains_key(&failing.session_id));
        let has_failed = history.read_after(0).iter().any(|record| {
            record.session == failing.session_id
                && matches!(record.content, TraceContent::SessionEnded { failed: true })
        });
        assert!(has_failed);
    }

    /// Uses the protocol like a web page.
    struct Client {
        connection: TraceConnection,
        host: HostLoop,
        server: Arc<FsmServer>,
    }

    impl Client {
        fn request(&mut self, request: Value) -> Value {
            let mut response = self.connection.handle(&request.to_string());
            let start = Instant::now();
            while response.is_none() {
                assert!(start.elapsed() < LONG, "No response to {}", request);
                self.host.run(LONG);
                self.server.continue_restarts();
                response = self.connection.next_message();
            }
            serde_json::from_str(&response.unwrap()).unwrap()
        }

        fn upload(&mut self, content: &str) -> Value {
            self.request(
                json!({"request": "upload", "package": "p", "main": "m.scxml",
                "files": {"m.scxml": scxml(content)}}),
            )
        }
    }

    #[test]
    fn packages_can_be_started_again() {
        let executor = FsmExecutor::new_without_io_processor();
        let host = HostLoop::new(&executor);
        let server = Arc::new(FsmServer::new(
            executor,
            ActionWrapper::new(),
            TraceMode::ALL,
        ));
        let mut client = Client {
            connection: TraceConnection::new(history().clone(), None, Some(server.clone())),
            host,
            server,
        };
        let content = "<datamodel><data id='n' expr='1'/></datamodel><state id='a'/>";
        assert_eq!(client.upload(content)["version"], 1);
        assert_eq!(
            client.upload("<state id='a'/><state id='b'/>")["version"],
            2
        );
        let errors = client.upload("<state id='a'><transition target='x'/></state>");
        assert_eq!(errors["type"], "error");

        let run = client.request(
            json!({"request": "start", "package": "p", "version": 1, "name": "bernd",
                "data": {"n": 7}}),
        );
        let value = client
            .request(json!({"request": "evaluate", "session": run["session"], "expression": "n"}));
        assert_eq!(value["value"], 7);
        let unknown = json!({"request": "restart", "run": run["run"], "version": 9});
        assert_eq!(client.request(unknown)["type"], "error");
        let restart = json!({"request": "restart", "run": run["run"], "id": 5});
        let new_run = client.request(restart.clone());
        assert_eq!(new_run["type"], "run", "{}", new_run);
        assert_eq!(new_run["id"], 5);
        assert_eq!(new_run["version"], 2);
        assert_eq!(new_run["name"], "bernd");
        assert_ne!(new_run["session"], run["session"]);
        // The old one has ended.
        assert_eq!(client.request(restart)["type"], "error");
        assert_eq!(client.server.continue_restarts(), None);
        let runs = client.request(json!({"request": "runs"}));
        assert_eq!(runs["runs"][0]["phase"], "ended");
        assert_eq!(runs["runs"][1]["phase"], "running");
        let stop = json!({"request": "stop", "run": new_run["run"]});
        assert_eq!(client.request(stop)["type"], "ok");
        client.host.run(LONG);
        assert!(client.host.is_empty());
        assert!(client.server.restart(1, None, &[]).is_err());
    }
}
