//! Tests the trace server with real connections.
#![cfg(all(
    feature = "TraceServer",
    feature = "RfsmExpressionModel",
    feature = "xml"
))]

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

/// The tracer factory is global, so there is only one server for sessions.
fn session_server() -> &'static TraceServer {
    static SERVER: OnceLock<TraceServer> = OnceLock::new();
    SERVER.get_or_init(|| {
        let history = Arc::new(TraceHistory::new(10_000));
        set_tracer_factory(Box::new(RecordTracerFactory::new(history.clone())));
        TraceServer::start(history, TraceServerOptions::local(0)).unwrap()
    })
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

fn history_server(options: TraceServerOptions) -> (Arc<TraceHistory>, TraceServer) {
    let history = Arc::new(TraceHistory::new(1_000));
    let server = TraceServer::start(history.clone(), options).unwrap();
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
        assert!(TraceServer::start(Arc::new(TraceHistory::new(1)), options).is_err());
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
    assert!(TcpStream::connect(address).await.is_err());
}
