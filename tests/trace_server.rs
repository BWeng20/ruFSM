//! Tests the trace server with real connections.
#![cfg(all(
    feature = "TraceServer",
    feature = "RfsmExpressionModel",
    feature = "xml"
))]

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::{Error, Message};
use tokio_tungstenite::{client_async, WebSocketStream};

use rufsm::actions::ActionWrapper;
use rufsm::fsm::{Event, FinishMode, ScxmlSession};
use rufsm::fsm_executor::FsmExecutor;
use rufsm::fsm_server::FsmServer;
use rufsm::tracer::trace_records::{RecordTracerFactory, TraceContent, TraceHistory};
use rufsm::tracer::trace_server::{TraceServer, TraceServerOptions};
use rufsm::tracer::{set_tracer_factory, TraceMode};

struct Client {
    socket: WebSocketStream<TcpStream>,
}

impl Client {
    async fn connect(server: &TraceServer, origin: Option<&str>) -> Result<Client, Error> {
        let mut request = format!("ws://{}", server.address()).into_client_request()?;
        if let Some(origin) = origin {
            request
                .headers_mut()
                .insert("origin", origin.parse().unwrap());
        }
        let stream = TcpStream::connect(server.address()).await.unwrap();
        let (socket, _) = client_async(request, stream).await?;
        let mut client = Client { socket };
        assert_eq!(client.receive().await["type"], "hello");
        Ok(client)
    }

    async fn receive(&mut self) -> Value {
        let message = tokio::time::timeout(Duration::from_secs(20), self.socket.next());
        let message = message.await.expect("No message").unwrap().unwrap();
        serde_json::from_str(message.to_text().unwrap()).unwrap()
    }

    async fn request(&mut self, request: Value) -> Value {
        let message = Message::text(request.to_string());
        self.socket.send(message).await.unwrap();
        self.receive().await
    }
}

/// The tracer factory is global, so all tests share the history. The number of connections to a
/// server is limited, so there are several servers.
fn session_server() -> &'static TraceServer {
    static SERVERS: OnceLock<Vec<TraceServer>> = OnceLock::new();
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let servers = SERVERS.get_or_init(|| {
        let history = Arc::new(TraceHistory::new(10_000));
        set_tracer_factory(Box::new(RecordTracerFactory::new(history.clone())));
        let options = TraceServerOptions::local(0);
        (0..4)
            .map(|_| {
                TraceServer::start(history.clone(), options.clone(), Some(fsm_server())).unwrap()
            })
            .collect()
    });
    &servers[NEXT.fetch_add(1, Ordering::Relaxed) % servers.len()]
}

/// Shared by all tests, so each test needs its own package names.
fn fsm_server() -> Arc<FsmServer> {
    static SERVER: OnceLock<Arc<FsmServer>> = OnceLock::new();
    let create = || {
        let executor = FsmExecutor::new_without_io_processor();
        Arc::new(FsmServer::new(
            executor,
            ActionWrapper::new(),
            TraceMode::NONE,
        ))
    };
    SERVER.get_or_init(create).clone()
}

fn start_session() -> ScxmlSession {
    FsmExecutor::new_without_io_processor()
        .execute_with_data_from_xml(
            "<scxml xmlns='http://www.w3.org/2005/07/scxml' version='1.0' name='test' \
             datamodel='rfsm-expression' initial='a'><state id='a'>\
             <transition event='never' target='end'/>\
             <transition event='go' cond='1&lt;2' target='p'/></state>\
             <parallel id='p'><history id='h'><transition target='p1'/></history>\
             <state id='p1'><invoke id='i' src='other.scxml'/><state id='p11'/></state>\
             <state id='p2'><transition event='stop.now' target='end'/></state></parallel>\
             <final id='end'/></scxml>",
            ActionWrapper::new(),
            &[],
            None,
            &String::new(),
            FinishMode::DISPOSE,
            TraceMode::NONE,
        )
        .unwrap()
}

#[tokio::test]
async fn session_can_be_monitored() {
    let server = session_server();
    let session = start_session();
    let id = session.session_id;
    let mut client = Client::connect(server, None).await.unwrap();

    // The session needs some time to enter the first state.
    let start = Instant::now();
    let sequence = loop {
        let snapshot = client
            .request(json!({"id": 1, "request": "snapshot"}))
            .await;
        assert_eq!(
            (&snapshot["id"], &snapshot["type"]),
            (&json!(1), &json!("snapshot"))
        );
        let sessions = snapshot["sessions"].as_array().unwrap();
        let status = sessions.iter().find(|s| s["session"] == id).unwrap();
        if status["activeStates"] == json!(["a"]) {
            let expected = json!({"session": id, "name": "test", "phase": "running",
                "activeStates": ["a"]});
            assert_eq!(status, &expected);
            break snapshot["sequence"].as_u64().unwrap();
        }
        assert!(start.elapsed() < Duration::from_secs(20), "{}", status);
        tokio::time::sleep(Duration::from_millis(5)).await;
    };

    let model = client
        .request(json!({"request": "model", "session": id}))
        .await;
    assert_eq!(
        model["model"],
        json!({"name": "test", "datamodel": "rfsm-expression", "initial": ["a"], "states": [
            {"name": "a", "kind": "state", "transitions": [
                {"events": ["never"], "targets": ["end"], "internal": false},
                {"events": ["go"], "condition": "1<2", "targets": ["p"], "internal": false}]},
            {"name": "p", "kind": "parallel", "states": [
                {"name": "p1", "kind": "state", "initial": ["p11"],
                    "invokes": [{"id": "i", "source": "other.scxml"}],
                    "states": [{"name": "p11", "kind": "state"}]},
                {"name": "p2", "kind": "state", "transitions": [
                    {"events": ["stop.now"], "targets": ["end"], "internal": false}]},
                {"name": "h", "kind": "shallowHistory", "transitions": [
                    {"events": [], "targets": ["p1"], "internal": false}]}]},
            {"name": "end", "kind": "final"}]})
    );

    let subscribe = json!({"id": 2, "request": "subscribe", "after": sequence});
    assert_eq!(
        client.request(subscribe).await,
        json!({"id": 2, "type": "ok"})
    );
    for event in ["go", "stop.now"] {
        session
            .sender
            .send(Box::new(Event::new_simple(event)))
            .unwrap();
    }
    let mut entered = Vec::new();
    let mut last = sequence;
    'traces: loop {
        let message = client.receive().await;
        assert_eq!(
            (&message["type"], &message["lost"]),
            (&json!("traces"), &json!(false))
        );
        for record in message["records"].as_array().unwrap() {
            last += 1;
            assert_eq!(record["sequence"], last);
            if record["session"] == id {
                match record["type"].as_str().unwrap() {
                    "stateEntered" => entered.push(record["state"].clone()),
                    "sessionEnded" => break 'traces,
                    _ => {}
                }
            }
        }
    }
    assert_eq!(json!(entered), json!(["p", "p1", "p11", "p2", "end"]));
}

/// Reads the traces of a single session. A message can contain several traces.
struct TraceReader {
    client: Client,
    session: u32,
    pending: VecDeque<Value>,
}

impl TraceReader {
    /// Skips all traces until one fits.
    async fn wait_for(&mut self, fits: impl Fn(&Value) -> bool) -> Value {
        loop {
            while let Some(record) = self.pending.pop_front() {
                if record["session"] == self.session && fits(&record) {
                    return record;
                }
            }
            let message = self.client.receive().await;
            self.pending
                .extend(message["records"].as_array().unwrap().iter().cloned());
        }
    }
}

#[tokio::test]
async fn session_can_be_controlled() {
    let server = session_server();
    for datamodel in [
        "rfsm-expression",
        #[cfg(feature = "ECMAScriptModel")]
        "ecmascript",
    ] {
        let session = FsmExecutor::new_without_io_processor()
            .execute_with_data_from_xml(
                &format!(
                    "<scxml xmlns='http://www.w3.org/2005/07/scxml' version='1.0' \
                     datamodel='{}' initial='a'><state id='a'>\
                     <transition event='go' cond='_event.data.x[1] == 5' target='b'/></state>\
                     <state id='b'><transition event='text' cond='_event.data == \"1+1\"' \
                     target='c'/></state><state id='c'/></scxml>",
                    datamodel
                ),
                ActionWrapper::new(),
                &[],
                None,
                &String::new(),
                FinishMode::DISPOSE,
                TraceMode::NONE,
            )
            .unwrap();
        let id = session.session_id;
        let ok = json!({"id": 1, "type": "ok"});
        // Requests and traces have own connections, so there are no traces between the responses.
        let mut control = Client::connect(server, None).await.unwrap();
        let mut client = Client::connect(server, None).await.unwrap();
        client.request(json!({"request": "subscribe"})).await;
        let mut traces = TraceReader {
            client,
            session: id,
            pending: VecDeque::new(),
        };

        for (event, data, state) in [
            ("go", json!({"x": [null, 5]}), "b"),
            // Is not evaluated.
            ("text", json!("1+1"), "c"),
        ] {
            let request = json!({"id": 1, "request": "sendEvent", "session": id, "event": event,
                "data": data});
            assert_eq!(control.request(request).await, ok);
            let received = traces.wait_for(|r| r["type"] == "externalEventReceived");
            assert_eq!(
                received.await["event"],
                json!({"name": event, "eventType": "external", "data": data})
            );
            traces
                .wait_for(|r| r["type"] == "stateEntered" && r["state"] == state)
                .await;
        }

        let cancel = json!({"id": 1, "request": "cancelSession", "session": id});
        assert_eq!(control.request(cancel.clone()).await, ok);
        let ended = traces.wait_for(|r| r["type"] == "sessionEnded").await;
        assert_eq!(ended["failed"], false);
        let event = json!({"id": 1, "request": "sendEvent", "session": id, "event": "go"});
        for request in [cancel, event] {
            let message = format!("Session {} has already ended", id);
            assert_eq!(
                control.request(request).await,
                json!({"id": 1, "type": "error", "message": message})
            );
        }
    }
}

const DATAMODELS: &[&str] = &[
    "rfsm-expression",
    #[cfg(feature = "ECMAScriptModel")]
    "ecmascript",
];

/// A client that has paused a session and another one that reads the traces.
struct PausedSession {
    control: Client,
    traces: TraceReader,
    id: u32,
}

impl PausedSession {
    /// Event "inc" increments "n" and, with an internal event, "m". Event "later" increments only
    /// "m", by an internal error event that is raised by a timer.
    async fn start(datamodel: &str) -> PausedSession {
        let server = session_server();
        let session = FsmExecutor::new_without_io_processor()
            .execute_with_data_from_xml(
                &format!(
                    "<scxml xmlns='http://www.w3.org/2005/07/scxml' version='1.0' datamodel='{}'>\
                     <datamodel><data id='n' expr='0'/><data id='m' expr='0'/></datamodel>\
                     <state id='a'><transition event='inc'><assign location='n' expr='n+1'/>\
                     <raise event='internal'/></transition>\
                     <transition event='internal'><assign location='m' expr='m+1'/></transition>\
                     <transition event='later'>\
                     <send event='x' target='#_scxml_99999' delay='10ms'/></transition>\
                     <transition event='error.communication'>\
                     <assign location='m' expr='m+1'/></transition>\
                     </state></scxml>",
                    datamodel
                ),
                ActionWrapper::new(),
                &[],
                None,
                &String::new(),
                FinishMode::DISPOSE,
                TraceMode::NONE,
            )
            .unwrap();
        let id = session.session_id;
        let mut client = Client::connect(server, None).await.unwrap();
        client.request(json!({"request": "subscribe"})).await;
        let mut result = PausedSession {
            control: Client::connect(server, None).await.unwrap(),
            traces: TraceReader {
                client,
                session: id,
                pending: VecDeque::new(),
            },
            id,
        };
        result.ok("pauseSession").await;
        result.wait_for("sessionPaused").await;
        result
    }

    async fn request(&mut self, request: &str) -> Value {
        let request = json!({"id": 5, "request": request, "session": self.id});
        self.control.request(request).await
    }

    async fn ok(&mut self, request: &str) {
        assert_eq!(self.request(request).await, json!({"id": 5, "type": "ok"}));
    }

    async fn send(&mut self, event: &str) {
        let request = json!({"request": "sendEvent", "session": self.id, "event": event});
        assert_eq!(self.control.request(request).await["type"], "ok");
    }

    async fn evaluate(&mut self, expression: &str) -> Value {
        let request = json!({"id": 6, "request": "evaluate", "session": self.id,
            "expression": expression});
        let response = self.control.request(request).await;
        assert_eq!(response["id"], 6);
        response
    }

    async fn assert_values(&mut self, n: i32, m: i32) {
        let values = self.evaluate("[n, m]").await;
        assert_eq!(values, json!({"id": 6, "type": "result", "value": [n, m]}));
    }

    async fn wait_for(&mut self, trace: &str) {
        self.traces.wait_for(|r| r["type"] == trace).await;
    }

    async fn phase(&mut self) -> Value {
        let snapshot = self.control.request(json!({"request": "snapshot"})).await;
        let mut sessions = snapshot["sessions"].as_array().unwrap().iter();
        sessions.find(|s| s["session"] == self.id).unwrap()["phase"].clone()
    }
}

#[tokio::test]
async fn paused_session_handles_events_in_steps() {
    for datamodel in DATAMODELS {
        let mut session = PausedSession::start(datamodel).await;
        assert_eq!(session.phase().await, "paused");
        for _ in 0..4 {
            session.send("inc").await;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        session.assert_values(0, 0).await;
        for step in 1..=2 {
            session.ok("stepSession").await;
            // The internal event belongs to the step.
            session.wait_for("internalEventReceived").await;
            tokio::time::sleep(Duration::from_millis(50)).await;
            session.assert_values(step, step).await;
        }
        session.ok("resumeSession").await;
        session.wait_for("sessionResumed").await;
        assert_eq!(session.phase().await, "running");
        for _ in 0..2 {
            session.wait_for("internalEventReceived").await;
        }
        session.assert_values(4, 4).await;
        let message = format!("Session {} is not paused", session.id);
        assert_eq!(
            session.request("stepSession").await,
            json!({"id": 5, "type": "error", "message": message})
        );
    }
}

#[tokio::test]
async fn step_waits_for_the_next_event() {
    let mut session = PausedSession::start("rfsm-expression").await;
    session.ok("stepSession").await;
    session.send("later").await;
    session.wait_for("externalEventReceived").await;
    // The delayed error event is not part of the step.
    session.wait_for("internalEventSent").await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    session.assert_values(0, 0).await;
    session.ok("stepSession").await;
    session.wait_for("internalEventReceived").await;
    session.assert_values(0, 1).await;
}

#[tokio::test]
async fn expressions_are_evaluated_without_side_effects_of_errors() {
    for datamodel in DATAMODELS {
        let mut session = PausedSession::start(datamodel).await;
        assert_eq!(session.evaluate("'a' + 'b'").await["value"], "ab");
        assert_eq!(session.evaluate("In('a')").await["value"], true);
        for expression in ["1 +", "unknown.x"] {
            let response = session.evaluate(expression).await;
            assert_eq!(response["type"], "error", "{}: {}", expression, response);
        }
        session.evaluate("n = 7").await;
        session.assert_values(7, 0).await;
        session.ok("resumeSession").await;
        session.assert_values(7, 0).await;
        session.send("inc").await;
        // An error event would be the first one.
        let sent = session
            .traces
            .wait_for(|r| r["type"] == "internalEventSent")
            .await;
        assert_eq!(sent["event"]["name"], "internal");
    }
}

#[tokio::test]
async fn paused_session_can_be_cancelled() {
    let mut session = PausedSession::start("rfsm-expression").await;
    session.ok("cancelSession").await;
    session.wait_for("sessionEnded").await;
    assert_eq!(session.phase().await, "ended");
    for request in ["pauseSession", "resumeSession", "stepSession"] {
        assert_eq!(session.request(request).await["type"], "error");
    }
    assert_eq!(session.evaluate("1").await["type"], "error");

    // Events that are waiting are skipped.
    let mut session = PausedSession::start("rfsm-expression").await;
    session.send("inc").await;
    session.ok("cancelSession").await;
    let next = session.traces.wait_for(|r| {
        ["externalEventReceived", "stateExited"].contains(&r["type"].as_str().unwrap())
    });
    assert_eq!(next.await["event"]["name"], "error.platform.cancel");
}

#[tokio::test]
async fn session_continues_if_the_client_disconnects() {
    let mut session = PausedSession::start("rfsm-expression").await;
    session.send("inc").await;
    let other = Client::connect(session_server(), None).await.unwrap();
    // The connection of the client that has paused the session is closed.
    session.control = other;
    session.wait_for("sessionResumed").await;
    session.wait_for("internalEventReceived").await;
    session.assert_values(1, 1).await;
}

fn history_server(options: TraceServerOptions) -> (Arc<TraceHistory>, TraceServer) {
    let history = Arc::new(TraceHistory::new(1_000));
    let server = TraceServer::start(history.clone(), options, None).unwrap();
    (history, server)
}

#[tokio::test]
async fn unknown_web_pages_are_rejected() {
    let mut options = TraceServerOptions::local(0);
    options
        .allowed_origins
        .push("http://localhost:8080".to_string());
    let (_, server) = history_server(options);
    assert!(Client::connect(&server, Some("http://localhost:8080"))
        .await
        .is_ok());
    for origin in ["http://example.com", "null", "http://localhost:80"] {
        match Client::connect(&server, Some(origin)).await {
            Err(Error::Http(response)) => assert_eq!(response.status(), 403),
            _ => panic!("'{}' must be rejected", origin),
        }
    }
}

#[test]
fn token_is_needed_for_other_computers() {
    for (address, token) in [
        ("0.0.0.0:0", None),
        ("[::]:0", None),
        ("127.0.0.1:0", Some("")),
    ] {
        let options = TraceServerOptions {
            address: address.parse().unwrap(),
            token: token.map(str::to_string),
            allowed_origins: Vec::new(),
        };
        assert!(TraceServer::start(Arc::new(TraceHistory::new(1)), options, None).is_err());
    }
}

/// A client that doesn't read must neither block the sessions nor other clients.
#[tokio::test]
async fn slow_client_does_not_block() {
    const COUNT: u64 = 200_000;
    let (history, server) = history_server(TraceServerOptions::local(0));
    let mut slow = Client::connect(&server, None).await.unwrap();
    let mut fast = Client::connect(&server, None).await.unwrap();
    for client in [&mut slow, &mut fast] {
        client.request(json!({"request": "subscribe"})).await;
    }
    let writer = std::thread::spawn(move || {
        let start = Instant::now();
        for i in 0..COUNT {
            let state = format!("state_{}", i);
            history.add(1, TraceContent::StateEntered { state });
        }
        start.elapsed()
    });
    let mut last = 0;
    while last < COUNT {
        let message = fast.receive().await;
        let records = message["records"].as_array().unwrap();
        let first = records[0]["sequence"].as_u64().unwrap();
        assert_eq!(message["lost"], first > last + 1);
        last = records.last().unwrap()["sequence"].as_u64().unwrap();
    }
    let duration = tokio::task::spawn_blocking(|| writer.join().unwrap())
        .await
        .unwrap();
    println!("{} traces in {:?}", COUNT, duration);
    assert!(duration < Duration::from_secs(20));
    // The slow client can continue, but it lost some traces.
    let mut lost = false;
    last = 0;
    while last < COUNT {
        let message = slow.receive().await;
        lost |= message["lost"] == true;
        let records = message["records"].as_array().unwrap();
        last = records.last().unwrap()["sequence"].as_u64().unwrap();
    }
    assert!(lost);
}

#[tokio::test]
async fn server_ends_if_dropped() {
    let (_, server) = history_server(TraceServerOptions::local(0));
    let address = server.address();
    let mut client = Client::connect(&server, None).await.unwrap();
    // Not possible for a normal runtime, as this code is asynchronous.
    drop(server);
    let end = tokio::time::timeout(Duration::from_secs(20), client.socket.next());
    assert!(!matches!(end.await.unwrap(), Some(Ok(Message::Text(_)))));
    // The server ends in the background, so the port is possibly closed after the connection.
    let start = Instant::now();
    while TcpStream::connect(address).await.is_ok() {
        assert!(start.elapsed() < Duration::from_secs(20));
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

fn package(content: &str) -> String {
    format!(
        "<scxml xmlns='http://www.w3.org/2005/07/scxml' version='1.0' name='main' \
         datamodel='rfsm-expression'>{}</scxml>",
        content
    )
}

/// Waits until all sessions of the run have the expected active states, in the order they were started.
async fn wait_for_states(client: &mut Client, run: &Value, expected: Value) -> Vec<Value> {
    let start = Instant::now();
    loop {
        let snapshot = client.request(json!({"request": "snapshot"})).await;
        let sessions = snapshot["sessions"].as_array().unwrap().iter();
        let sessions: Vec<Value> = sessions.filter(|s| s["run"] == *run).cloned().collect();
        let states: Vec<&Value> = sessions.iter().map(|s| &s["activeStates"]).collect();
        if json!(states) == expected {
            return sessions;
        }
        assert!(start.elapsed() < Duration::from_secs(20), "{states:?}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn packages_can_be_uploaded_and_started() {
    let mut client = Client::connect(session_server(), None).await.unwrap();
    let main = |state: &str| {
        package(&format!(
            "<datamodel><data id='n' expr='1'/></datamodel>\
             <state id='{state}'><invoke src='sub/child.scxml' id='c'/></state>"
        ))
    };
    let child = package("<state id='child'/>");
    let upload = |state: &str| {
        json!({"id": 1, "request": "upload", "package": "p", "main": "main.scxml",
            "files": {"main.scxml": main(state), "sub/child.scxml": child}})
    };

    // Nothing is stored if there is some error.
    let mut incomplete = upload("one");
    let files = incomplete["files"].as_object_mut().unwrap();
    files.remove("sub/child.scxml");
    let response = client.request(incomplete).await;
    assert_eq!(response["type"], "error");
    assert_eq!(
        response["errors"].as_array().unwrap().len(),
        1,
        "{response}"
    );
    let response = client
        .request(json!({"id": 2, "request": "start", "package": "p"}))
        .await;
    assert_eq!(
        (&response["id"], &response["type"]),
        (&json!(2), &json!("error"))
    );

    let uploaded =
        |version: u32| json!({"id": 1, "type": "uploaded", "package": "p", "version": version});
    assert_eq!(client.request(upload("one")).await, uploaded(1));
    let first = client
        .request(json!({"request": "start", "name": "bernd", "package": "p", "data": {"n": 5}}))
        .await;
    assert_eq!(
        (&first["type"], &first["version"], &first["phase"]),
        (&json!("run"), &json!(1), &json!("running"))
    );
    assert_eq!(first["name"], "bernd");
    let same_name = json!({"request": "start", "name": "bernd", "package": "p"});
    assert_eq!(client.request(same_name).await["type"], "error");
    let sessions = wait_for_states(&mut client, &first["run"], json!([["one"], ["child"]])).await;
    assert_eq!(sessions[0]["session"], first["session"]);
    assert_eq!(sessions[1]["parent"], first["session"]);
    let n = json!({"request": "evaluate", "session": first["session"], "expression": "n"});
    assert_eq!(client.request(n).await["value"], 5);

    assert_eq!(client.request(upload("two")).await, uploaded(2));
    let packages = client.request(json!({"request": "packages"})).await;
    let packages = packages["packages"].as_array().unwrap();
    assert!(packages.contains(&json!({"name": "p", "version": 2})));
    let restart = json!({"request": "restart", "run": first["run"]});
    let second = client.request(restart.clone()).await;
    assert_eq!(
        (&second["type"], &second["version"]),
        (&json!("run"), &json!(2))
    );
    wait_for_states(&mut client, &second["run"], json!([["two"], ["child"]])).await;
    wait_for_states(&mut client, &first["run"], json!([[], []])).await;
    // Is already restarted.
    assert_eq!(client.request(restart).await["type"], "error");

    // The run doesn't depend on the client.
    drop(client);
    let mut client = Client::connect(session_server(), None).await.unwrap();
    let runs = client.request(json!({"request": "runs"})).await;
    let phase = |run: &Value| {
        let runs = runs["runs"].as_array().unwrap();
        runs.iter().find(|r| r["run"] == *run).unwrap()["phase"].clone()
    };
    assert_eq!(
        (phase(&first["run"]), phase(&second["run"])),
        (json!("ended"), json!("running"))
    );
    let stop = json!({"request": "stop", "run": second["run"]});
    assert_eq!(client.request(stop.clone()).await, json!({"type": "ok"}));
    wait_for_states(&mut client, &second["run"], json!([[], []])).await;
    assert_eq!(client.request(stop).await["type"], "error");
}

/// A client can send the next request without waiting for the response.
#[tokio::test]
async fn server_requests_are_handled_in_order() {
    let mut client = Client::connect(session_server(), None).await.unwrap();
    // Larger than a normal frame.
    let content = package(&format!("<!--{}--><final id='f'/>", "x".repeat(2_000_000)));
    for request in [
        json!({"id": 1, "request": "upload", "package": "order", "main": "m", "files": {"m": content}}),
        json!({"id": 2, "request": "start", "package": "order"}),
        json!({"id": 3, "request": "start", "package": "order", "version": 2}),
    ] {
        client
            .socket
            .send(Message::text(request.to_string()))
            .await
            .unwrap();
    }
    for (id, content) in [(1, "uploaded"), (2, "run"), (3, "error")] {
        let response = client.receive().await;
        assert_eq!(
            (&response["id"], &response["type"]),
            (&json!(id), &json!(content))
        );
    }
}
