//! Tests packages and runs.
#![cfg(all(
    feature = "RfsmExpressionModel",
    feature = "Trace_Records",
    feature = "xml"
))]

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rufsm::actions::{Action, ActionWrapper};
use rufsm::datamodel::Data;
use rufsm::fsm::{GlobalData, ParamPair};
use rufsm::fsm_executor::FsmExecutor;
use rufsm::fsm_server::{FsmServer, RunInfo, RunPhase};
use rufsm::source_file::FsmPackage;
use rufsm::tracer::TraceMode;

/// Collects the arguments of the action "report".
#[derive(Clone, Default)]
struct Reports(Arc<Mutex<Vec<String>>>);

impl Action for Reports {
    fn execute(&self, arguments: &[Data], _global: &GlobalData) -> Result<Data, String> {
        self.0.lock().unwrap().push(arguments[0].to_string());
        Ok(Data::Null())
    }

    fn get_copy(&self) -> Box<dyn Action> {
        Box::new(self.clone())
    }
}

impl Reports {
    fn has(&self, report: &str) -> bool {
        self.0.lock().unwrap().iter().any(|r| r == report)
    }

    fn wait_for(&self, report: &str) {
        wait_until(report, || self.has(report));
    }
}

fn wait_until(what: &str, condition: impl Fn() -> bool) {
    let start = Instant::now();
    while !condition() {
        assert!(start.elapsed() < Duration::from_secs(10), "{}", what);
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn server() -> (FsmServer, Reports) {
    let reports = Reports::default();
    let mut actions = ActionWrapper::new();
    actions.add_action("report", reports.get_copy());
    let executor = FsmExecutor::new_without_io_processor();
    (FsmServer::new(executor, actions, TraceMode::NONE), reports)
}

fn scxml(content: &str) -> String {
    format!(
        "<scxml xmlns='http://www.w3.org/2005/07/scxml' version='1.0' datamodel='rfsm-expression'>{}</scxml>",
        content
    )
}

fn upload(server: &FsmServer, name: &str, files: &[(&str, String)]) -> Result<u32, Vec<String>> {
    let files = files.iter().map(|(n, c)| (n.to_string(), c.clone()));
    server.upload(name, FsmPackage::new("main.scxml", files).unwrap())
}

/// Reports "<name>" on entry and "<name> left" at the end.
fn waiting(name: &str) -> String {
    scxml(&format!(
        "<state id='s'><onentry><script>report('{name}')</script></onentry>\
         <onexit><script>report('{name} left')</script></onexit></state>"
    ))
}

fn phase(server: &FsmServer, run: &RunInfo) -> RunPhase {
    server.runs().iter().find(|r| r.id == run.id).unwrap().phase
}

fn wait_for_end(server: &FsmServer, run: &RunInfo) {
    wait_until("end of the run", || phase(server, run) == RunPhase::Ended);
}

#[test]
fn package_is_checked() {
    let (server, _) = server();
    let check = |files: &[(&str, String)]| upload(&server, "p", files).unwrap_err().join("\n");
    let invoke = |src: &str| scxml(&format!("<state id='s'><invoke src='{}'/></state>", src));

    assert!(check(&[("main.scxml", "<scxml".to_string())]).starts_with("main.scxml: "));
    let missing = check(&[("main.scxml", invoke("missing.scxml"))]);
    assert!(
        missing.contains("State 's'") && missing.contains("missing.scxml"),
        "{missing}"
    );
    // All errors are reported, also if the files invoke each other.
    let nested = check(&[
        (
            "main.scxml",
            scxml("<state id='a'><invoke src='a.scxml'/><invoke src='b.scxml'/></state>"),
        ),
        ("a.scxml", invoke("main.scxml")),
        (
            "b.scxml",
            scxml("<state id='x'><transition target='unknown'/></state>"),
        ),
    ]);
    assert!(
        nested.starts_with("b.scxml: ") && nested.contains("unknown"),
        "{nested}"
    );
    assert!(server.packages().is_empty());
    assert!(server.start("p", None, &[]).is_err());

    // The web is not checked.
    let web = invoke("http://127.0.0.1:1/child.scxml");
    assert_eq!(upload(&server, "p", &[("main.scxml", web)]), Ok(1));
}

#[test]
fn run_keeps_its_version() {
    let (server, reports) = server();
    let main = scxml(
        "<datamodel><data id='go' expr='0'/></datamodel>\
         <state id='s'><transition cond='go==1' target='child'/><onentry><script>report('main')</script></onentry>\
         <transition event='later' target='child'/><onentry><send event='later' delay='300ms'/></onentry></state>\
         <state id='child'><invoke src='child.scxml'/></state>",
    );
    let files = |child: &str| {
        [
            ("main.scxml", main.clone()),
            ("child.scxml", waiting(child)),
        ]
    };
    assert_eq!(upload(&server, "p", &files("one")), Ok(1));
    let first = server.start("p", None, &[]).unwrap();
    assert_eq!(upload(&server, "p", &files("two")), Ok(2));
    let packages = server.packages();
    assert_eq!((packages.len(), packages[0].version), (1, 2));

    // Starts the child of the old version, although there is a new one.
    reports.wait_for("one");
    assert!(!reports.has("two"));
    let go = [ParamPair::new("go", &Data::Integer(1))];
    let second = server.start("p", None, &go).unwrap();
    reports.wait_for("two");
    assert_eq!((first.version, second.version), (1, 2));
    assert_ne!(first.id, second.id);

    server.stop(first.id).unwrap();
    reports.wait_for("one left");
    wait_for_end(&server, &first);
    assert_eq!(phase(&server, &second), RunPhase::Running);
    assert!(!reports.has("two left"));
    assert!(server.stop(first.id).is_err());
}

#[test]
fn restart_waits_for_the_old_run() {
    let (server, reports) = server();
    upload(&server, "p", &[("main.scxml", waiting("one"))]).unwrap();
    let first = server.start("p", None, &[]).unwrap();
    reports.wait_for("one");
    upload(&server, "p", &[("main.scxml", waiting("two"))]).unwrap();
    // The old run continues if there is some error.
    assert!(server.restart(first.id, Some(3), &[]).is_err());
    assert_eq!(phase(&server, &first), RunPhase::Running);

    let second = server.restart(first.id, None, &[]).unwrap();
    assert_eq!(second.version, 2);
    reports.wait_for("two");
    assert_eq!(*reports.0.lock().unwrap(), ["one", "one left", "two"]);
    // Somebody else has restarted it before.
    assert!(server.restart(first.id, None, &[]).is_err());
    // Back to the first version.
    assert_eq!(server.restart(second.id, Some(1), &[]).unwrap().version, 1);
}

#[test]
fn endless_loop_can_be_stopped() {
    let (server, reports) = server();
    let child = scxml(
        "<state id='a'><onentry><script>report('loop')</script></onentry><transition target='b'/></state>\
         <state id='b'><transition target='a'/></state>",
    );
    let main = scxml("<state id='s'><invoke src='child.scxml'/></state>");
    upload(
        &server,
        "p",
        &[("main.scxml", main), ("child.scxml", child)],
    )
    .unwrap();
    let run = server.start("p", None, &[]).unwrap();
    reports.wait_for("loop");
    server.stop(run.id).unwrap();
    wait_for_end(&server, &run);
}

/// The child has no parent anymore if its parent was aborted by a panic.
#[test]
fn aborted_run_can_be_stopped() {
    struct Abort;
    impl Action for Abort {
        fn execute(&self, _: &[Data], _: &GlobalData) -> Result<Data, String> {
            panic!("Expected by the test");
        }
        fn get_copy(&self) -> Box<dyn Action> {
            Box::new(Abort)
        }
    }
    let reports = Reports::default();
    let mut actions = ActionWrapper::new();
    actions.add_action("report", reports.get_copy());
    actions.add_action("abort", Box::new(Abort));
    let executor = FsmExecutor::new_without_io_processor();
    let server = FsmServer::new(executor.clone(), actions, TraceMode::NONE);

    let main = scxml(
        "<state id='s'><invoke src='child.scxml'/><onentry><send event='x' delay='200ms'/></onentry>\
         <transition event='x'><script>abort()</script></transition></state>",
    );
    let files = [("main.scxml", main), ("child.scxml", waiting("child"))];
    upload(&server, "p", &files).unwrap();
    let run = server.start("p", None, &[]).unwrap();
    reports.wait_for("child");
    // The child is still active after the main session was aborted.
    let is_main_active = || {
        let state = executor.state.lock().unwrap();
        state.sessions.contains_key(&run.session)
    };
    wait_until("abort", || !is_main_active());
    assert_eq!(phase(&server, &run), RunPhase::Running);
    server.stop(run.id).unwrap();
    wait_for_end(&server, &run);
}

/// Sessions of other runs are not accessible, sessions of the same run are.
#[test]
fn runs_are_separated() {
    let (server, reports) = server();
    let receiver = |name: &str| {
        scxml(&format!(
            "<state id='s'><onentry><script>report('{name}'+_sessionid)</script></onentry>\
             <transition event='hello'><script>report('{name} hello')</script></transition></state>"
        ))
    };
    upload(&server, "receiver", &[("main.scxml", receiver("other"))]).unwrap();
    let other = server.start("receiver", None, &[]).unwrap();
    reports.wait_for(&format!("other{}", other.session));

    let sender = scxml(
        "<datamodel><data id='id' expr='0'/></datamodel>\
         <state id='s'><invoke src='child.scxml' id='c'/>\
           <onentry><send event='go' delay='100ms'/></onentry>\
           <transition event='go'><send event='hello' target='#_c'/>\
             <send event='hello' targetexpr=\"'#_scxml_'+id\"/></transition>\
           <transition event='error.communication'><script>report('rejected')</script></transition></state>",
    );
    let files = [("main.scxml", sender), ("child.scxml", receiver("child"))];
    upload(&server, "sender", &files).unwrap();
    let id = [ParamPair::new("id", &Data::Integer(other.session as i64))];
    server.start("sender", None, &id).unwrap();
    reports.wait_for("rejected");
    reports.wait_for("child hello");
    assert!(!reports.has("other hello"));
}
