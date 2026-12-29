//! Tests the exchange of events by sockets of the host, see doc/EventProtocol.md.
#![cfg(all(
    feature = "WebSocketEventIOProcessor",
    feature = "RfsmExpressionModel",
    feature = "xml"
))]

use std::collections::HashMap;
use std::io::ErrorKind;
use std::net::TcpStream;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rufsm::actions::ActionWrapper;
use rufsm::event_io_processor::host_connections::{
    ConnectionRequest, HostConnectionOptions, HostConnections,
};
use rufsm::event_io_processor::websocket::WebSocketOptions;
use rufsm::fsm::{FinishMode, ScxmlSession};
use rufsm::fsm_executor::FsmExecutor;
use rufsm::host_loop::HostLoop;
#[cfg(feature = "Trace")]
use rufsm::tracer::TraceMode;
use tokio_tungstenite::tungstenite::{client, Error, Message, WebSocket};

/// Echoes "ping" with the data and ends with "pong".
const ECHO: &str = "<state id='s'>\
    <transition event='ping'><send event='pong' targetexpr='_event.origin'>\
      <param name='n' expr='_event.data.n + 1'/></send></transition></state>";

fn start(executor: &FsmExecutor, name: &str, content: &str) -> ScxmlSession {
    let xml = format!(
        "<scxml xmlns='http://www.w3.org/2005/07/scxml' version='1.0' \
         datamodel='rfsm-expression'>{}<final id='pass'/><final id='fail'/></scxml>",
        content
    );
    let session = executor.clone().execute_with_data_from_xml(
        &xml,
        ActionWrapper::new(),
        &[],
        None,
        &String::new(),
        FinishMode::KEEP,
        #[cfg(feature = "Trace")]
        TraceMode::NONE,
    );
    let session = session.unwrap();
    executor.set_session_name(session.session_id, name);
    session
}

fn final_states(session: &ScxmlSession) -> Vec<String> {
    let global = session.global_data.lock().unwrap();
    global.final_configuration.clone().unwrap()
}

/// A program with a single thread, similar to a web page.
struct Page {
    executor: FsmExecutor,
    host: HostLoop,
    connections: Arc<HostConnections>,
    sockets: HashMap<u32, WebSocket<TcpStream>>,
}

impl Page {
    fn new(options: HostConnectionOptions) -> Page {
        let mut executor = FsmExecutor::new_without_io_processor();
        let host = HostLoop::new(&executor);
        Page {
            connections: executor.use_host_connections(options).unwrap(),
            executor,
            host,
            sockets: HashMap::new(),
        }
    }

    fn run_once(&mut self) {
        self.host.run(Duration::from_millis(10));
        self.connections.check_timeouts();
        while let Some(request) = self.connections.next_request() {
            match request {
                ConnectionRequest::Open { id, url } => {
                    let address = url.strip_prefix("ws://").unwrap().trim_end_matches('/');
                    match TcpStream::connect(address) {
                        Ok(stream) => {
                            let (socket, _) = client(url.as_str(), stream).unwrap();
                            let timeout = Some(Duration::from_millis(1));
                            socket.get_ref().set_read_timeout(timeout).unwrap();
                            self.sockets.insert(id, socket);
                        }
                        Err(err) => self.connections.on_closed(id, &err.to_string()),
                    }
                }
                ConnectionRequest::Send { id, message } => {
                    let socket = self.sockets.get_mut(&id).unwrap();
                    socket.send(Message::text(message)).unwrap();
                }
                ConnectionRequest::Close { id } => {
                    self.sockets.remove(&id);
                }
            }
        }
        let connections = &self.connections;
        self.sockets.retain(|id, socket| match socket.read() {
            Ok(Message::Text(text)) => {
                connections.on_message(*id, &text);
                true
            }
            Ok(_) => true,
            Err(Error::Io(err))
                if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) =>
            {
                true
            }
            Err(err) => {
                connections.on_closed(*id, &err.to_string());
                false
            }
        });
    }

    fn assert_passes(&mut self, session: &ScxmlSession) {
        let start = Instant::now();
        while final_states(session).is_empty() {
            assert!(start.elapsed() < Duration::from_secs(10), "No final state");
            self.run_once();
        }
        assert_eq!(final_states(session), ["pass"]);
    }
}

fn new_server(token: Option<&str>) -> (FsmExecutor, String) {
    let mut options = WebSocketOptions::local(0);
    options.token = token.map(str::to_string);
    let mut executor = FsmExecutor::new_without_io_processor();
    let endpoint = executor.use_websocket(options).unwrap();
    let address = format!("ws://{}/", endpoint.address().unwrap());
    (executor, address)
}

fn ping(address: &str) -> String {
    format!(
        "<state id='s'><onentry><send event='ping' target='{}'><param name='n' expr='1'/></send>\
         </onentry><transition event='pong' cond='_event.data.n == 2' target='pass'/>\
         <transition event='*' target='fail'/></state>",
        address
    )
}

/// Expects "error.communication".
fn failing(address: &str) -> String {
    format!(
        "<state id='s'><onentry><send id='x' event='ping' target='{}'/></onentry>\
         <transition event='error.communication' cond=\"_event.sendid == 'x'\" target='pass'/>\
         <transition event='*' target='fail'/></state>",
        address
    )
}

#[test]
fn events_are_exchanged_with_other_programs() {
    for token in [None, Some("secret")] {
        let (mut server, address) = new_server(token);
        start(&server, "echo", ECHO);
        let mut options = HostConnectionOptions::new("a1");
        options.token = token.map(str::to_string);
        let mut page = Page::new(options);
        let sessions = [1, 2, 3].map(|_| {
            let content = ping(&format!("{}echo", address));
            start(&page.executor, "ping", &content)
        });
        for session in &sessions {
            page.assert_passes(session);
        }
        assert_eq!(page.sockets.len(), 1);
        server.shutdown();
    }
}

/// The page can't accept connections, but its open ones can be used in both directions.
#[test]
fn other_programs_can_start_the_conversation() {
    let (mut server, address) = new_server(None);
    let registry = "<datamodel><data id='page' expr='null'/></datamodel><state id='s'>\
        <transition event='register'><send event='ping' targetexpr='_event.origin'>\
          <param name='n' expr='5'/></send></transition>\
        <transition event='pong' cond='_event.data.n == 6' target='pass'/></state>";
    let session = start(&server, "registry", registry);
    let mut page = Page::new(HostConnectionOptions::new("a2"));
    let content = format!(
        "<state id='r'><onentry><send event='register' target='{}registry'/></onentry>\
         <transition event='ping'><send event='pong' targetexpr='_event.origin'>\
         <param name='n' expr='_event.data.n + 1'/></send></transition></state>",
        address
    );
    start(&page.executor, "page", &content);
    page.assert_passes(&session);
    server.shutdown();
}

#[test]
fn failures_are_reported() {
    let (mut server, address) = new_server(Some("secret"));
    let mut options = HostConnectionOptions::new("a3");
    options.timeout = Duration::from_millis(300);
    let mut page = Page::new(options);
    // Accepts the connection, but never says hello.
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let silent_address = format!("ws://{}/", silent.local_addr().unwrap());
    let accept = std::thread::spawn(move || {
        let socket = tokio_tungstenite::tungstenite::accept(silent.accept().unwrap().0);
        std::thread::sleep(Duration::from_secs(1));
        drop(socket);
    });
    for address in [
        // The token is missing.
        format!("{}echo", address),
        format!("{}echo", silent_address),
        "ws://127.0.0.1:1/echo".to_string(),
        "ws+unix:///tmp/x.sock:/echo".to_string(),
        "ws:///_scxml/unknown/1".to_string(),
    ] {
        let session = start(&page.executor, "failing", &failing(&address));
        page.assert_passes(&session);
    }
    accept.join().unwrap();
    assert!(page.sockets.is_empty());
    server.shutdown();
}

#[test]
fn unknown_sessions_are_reported() {
    let (mut server, address) = new_server(None);
    let mut page = Page::new(HostConnectionOptions::new("a4"));
    let session = start(
        &page.executor,
        "x",
        &failing(&format!("{}unknown", address)),
    );
    page.assert_passes(&session);
    // The connection is still usable.
    start(&server, "echo", ECHO);
    let session = start(&page.executor, "x", &ping(&format!("{}echo", address)));
    page.assert_passes(&session);
    page.executor.shutdown();
    page.run_once();
    assert!(page.sockets.is_empty());
    server.shutdown();
}

#[test]
fn own_sessions_are_reached_without_socket() {
    let mut page = Page::new(HostConnectionOptions::new("a5"));
    let echo = start(&page.executor, "echo", ECHO);
    let address = format!("ws:///_scxml/a5/{}", echo.session_id);
    let session = start(&page.executor, "ping", &ping(&address));
    page.assert_passes(&session);
    assert!(page.sockets.is_empty());
}

#[test]
fn illegal_identifications_are_rejected() {
    for program in ["", "a/b", "ä"] {
        let options = HostConnectionOptions::new(program);
        let mut executor = FsmExecutor::new_without_io_processor();
        assert!(executor.use_host_connections(options).is_err());
    }
}
