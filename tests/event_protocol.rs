//! Tests the exchange of events between programs, see doc/EventProtocol.md.\
//! Each "program" has its own executor.
#![cfg(all(
    feature = "WebSocketEventIOProcessor",
    feature = "RfsmExpressionModel",
    feature = "xml"
))]

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rufsm::access_limits::AccessLimits;
use rufsm::actions::{Action, ActionWrapper};
use rufsm::datamodel::Data;
use rufsm::event_io_processor::websocket::{WebSocketEndpoint, WebSocketOptions};
use rufsm::fsm::{Event, FinishMode, GlobalData, ScxmlSession};
use rufsm::fsm_executor::FsmExecutor;
use rufsm::fsm_server::FsmServer;
use rufsm::source_file::FsmPackage;
#[cfg(feature = "Trace")]
use rufsm::tracer::TraceMode;
use socket2::{Domain, SockAddr, Socket, Type};
use tokio_tungstenite::tungstenite::{accept, client, Message, WebSocket};

struct Program {
    executor: FsmExecutor,
    endpoint: Arc<WebSocketEndpoint>,
}

impl Drop for Program {
    fn drop(&mut self) {
        self.executor.shutdown();
    }
}

impl Program {
    fn new(options: WebSocketOptions) -> Program {
        let mut executor = FsmExecutor::new_without_io_processor();
        let endpoint = executor.use_websocket(options).unwrap();
        Program { executor, endpoint }
    }

    /// Accepts connections.
    fn server() -> Program {
        Self::new(WebSocketOptions::local(0))
    }

    /// Can only open connections.
    fn client() -> Program {
        Self::new(WebSocketOptions::default())
    }

    /// Accepts connections by a domain socket.
    fn local_server() -> Program {
        Self::new(local_options())
    }

    fn address(&self, name: &str) -> String {
        let location = self.endpoint.location(1);
        let (server, _) = location.split_once("_scxml/").unwrap();
        assert!(!server.starts_with("ws:///"), "{}", server);
        format!("{}{}", server, name)
    }

    /// Starts a session that keeps its final state.
    fn start(&mut self, name: &str, content: &str) -> ScxmlSession {
        self.start_with_mode(name, content, FinishMode::KEEP)
    }

    fn start_with_mode(&mut self, name: &str, content: &str, mode: FinishMode) -> ScxmlSession {
        let xml = format!(
            "<scxml xmlns='http://www.w3.org/2005/07/scxml' version='1.0' name='test' \
             datamodel='rfsm-expression'>{}<final id='pass'/><final id='fail'/></scxml>",
            content
        );
        let session = self.executor.execute_with_data_from_xml(
            &xml,
            ActionWrapper::new(),
            &[],
            None,
            &String::new(),
            mode,
            #[cfg(feature = "Trace")]
            TraceMode::NONE,
        );
        let session = session.unwrap();
        self.executor.set_session_name(session.session_id, name);
        session
    }
}

/// All kinds of connections.
const SERVERS: [fn() -> Program; 2] = [Program::server, Program::local_server];

/// Options with a new domain socket.
fn local_options() -> WebSocketOptions {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let id = COUNTER.fetch_add(1, Ordering::Relaxed);
    let name = format!("rfsm test {} {}.sock", std::process::id(), id);
    WebSocketOptions {
        socket_path: Some(std::env::temp_dir().join(name)),
        ..Default::default()
    }
}

/// Waits for the end of the session and checks the final state.
fn assert_passes(mut session: ScxmlSession) {
    let start = Instant::now();
    let thread = session.thread.take().unwrap();
    while !thread.is_finished() {
        assert!(start.elapsed() < Duration::from_secs(30), "No end");
        std::thread::sleep(Duration::from_millis(2));
    }
    thread.join().unwrap();
    let global = session.global_data.lock().unwrap();
    assert_eq!(global.final_configuration.clone().unwrap(), ["pass"]);
}

/// Answers each "ping" with the received data.
const ECHO: &str = "<state id='s'>\
    <transition event='ping'><send event='pong' targetexpr='_event.origin'>\
      <param name='d' expr='_event.data'/></send></transition>\
    <transition event='stop' target='pass'/></state>";

/// Sends "ping" to an address and waits for the answer.
fn ping(address: &str) -> String {
    format!(
        "<datamodel><data id='o' expr=\"{{'peer':'{}','list':[1,2.5,'1+1',true,null]}}\"/>\
         </datamodel><state id='s'>\
           <onentry><send event='ping' id='p1' targetexpr='o.peer'><param name='o' expr='o'/>\
           </send></onentry>\
           <transition event='pong' cond=\"_event.data.d.o.list[2]=='1+1' &amp; \
             _event.data.d.o.list[1]==2.5 &amp; _event.origintype=='http://www.w3.org/TR/scxml/#SCXMLEventProcessor' \
             \" target='pass'/>\
           <transition event='*' target='fail'/></state>",
        address
    )
}

/// Sends an event and expects that it can't be delivered.
fn failing(address: &str) -> String {
    format!(
        "<state id='s'><onentry><send event='e' id='x1' target='{}'/></onentry>\
         <transition event='error.communication' cond=\"_event.sendid=='x1'\" target='pass'/>\
         <transition event='*' target='fail'/></state>",
        address
    )
}

#[test]
fn sessions_of_other_programs_can_answer() {
    for server in SERVERS {
        let mut light = server();
        light.start("light", ECHO);
        for create in [Program::client, Program::server, Program::local_server] {
            let mut program = create();
            let address = light.address("light");
            assert_passes(program.start("a", &ping(&address)));
            // The connection can be used again.
            assert_passes(program.start("b", &ping(&address)));
        }
    }
}

#[test]
fn answers_reach_the_right_session() {
    let mut light = Program::server();
    light.start("light", ECHO);
    let mut program = Program::client();
    let address = light.address("light");
    let sessions: Vec<_> = (0..20)
        .map(|i| {
            let content = format!(
                "<state id='s'><onentry><send event='ping' target='{0}'>\
                 <param name='n' expr='{1}'/></send><send event='timeout' delay='20s'/></onentry>\
                 <transition event='pong' cond='_event.data.d.n=={1}' target='pass'/>\
                 <transition event='*' target='fail'/></state>",
                address, i
            );
            program.start("same", &content)
        })
        .collect();
    sessions.into_iter().for_each(assert_passes);
}

/// A program can be reached by both kinds of connections.
#[test]
fn port_and_domain_socket_can_be_combined() {
    let path = local_options().socket_path;
    let mut light = Program::new(WebSocketOptions {
        socket_path: path.clone(),
        ..WebSocketOptions::local(0)
    });
    light.start("light", ECHO);
    let path = path.unwrap();
    assert!(path.exists());
    let text = path.to_str().unwrap().replace('\\', "/");
    let text = text.trim_start_matches('/').replace(' ', "%20");
    let local_address = format!("ws+unix:///{}:/light", text);
    let address = light.address("light");
    assert!(address.starts_with("ws://127.0.0.1:"), "{}", address);
    for address in [&address, &local_address] {
        assert_passes(Program::client().start("a", &ping(address)));
        assert_passes(light.start("a", &ping(address)));
    }
    drop(light);
    assert!(!path.exists());
    assert_passes(Program::client().start("a", &failing(&local_address)));
}

#[test]
fn own_addresses_are_delivered_directly() {
    for server in SERVERS {
        let mut program = server();
        let echo = program.start("light", ECHO);
        let by_id = program.endpoint.location(echo.session_id);
        for address in [program.address("light"), by_id] {
            assert_passes(program.start("a", &ping(&address)));
        }
        let missing = [program.address("other"), program.address("_scxml/other/1")];
        for address in missing {
            assert_passes(program.start("a", &failing(&address)));
        }
    }
    // Without a port, the location can also be used.
    let mut program = Program::client();
    let echo = program.start("light", ECHO);
    let address = program.endpoint.location(echo.session_id);
    assert!(address.starts_with("ws:///_scxml/"), "{}", address);
    assert_passes(program.start("a", &ping(&address)));
}

/// Names of packages stay the same if a run is started again, session addresses don't.
#[test]
fn packages_are_addressed_by_name() {
    let mut light = Program::server();
    let server = FsmServer::new(
        light.executor.clone(),
        ActionWrapper::new(),
        #[cfg(feature = "Trace")]
        TraceMode::NONE,
    );
    let content = format!(
        "<scxml xmlns='http://www.w3.org/2005/07/scxml' version='1.0' name='other' \
         datamodel='rfsm-expression'>{}<final id='pass'/></scxml>",
        ECHO
    );
    let files = [("main.scxml".to_string(), content)];
    let package = FsmPackage::new("main.scxml", files).unwrap();
    server.upload("traffic light", package).unwrap();
    let run = server.start("traffic light", None, &[]).unwrap();
    let address = light.address("traffic%20light");
    let old_location = light.endpoint.location(run.session);
    let mut program = Program::client();
    assert_passes(program.start("a", &ping(&address)));

    let run = server.restart(run.id, None, &[]).unwrap();
    assert_passes(program.start("a", &ping(&address)));
    assert_passes(program.start("a", &failing(&old_location)));

    // All runs can be reached, also from inside of the program.
    assert_passes(light.start("a", &ping(&address)));

    let second = server.start("traffic light", None, &[]).unwrap();
    assert_passes(program.start("a", &failing(&address)));
    for id in [run.id, second.id] {
        server.stop(id).unwrap();
    }

    // The name of a file has no extension.
    server.add_document("tests/data/simple.scxml");
    server.start("tests/data/simple.scxml", None, &[]).unwrap();
    let send = "<state id='s'><onentry><send event='unknown' target='@'/>\
         <send event='end' delay='300ms'/></onentry>\
         <transition event='end' target='pass'/><transition event='*' target='fail'/></state>";
    let content = send.replace('@', &light.address("simple"));
    assert_passes(program.start("a", &content));
}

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

/// Uploads and starts an FSM.
fn start_uploaded(program: &Program, limits: AccessLimits, content: &str) -> (FsmServer, Reports) {
    let reports = Reports::default();
    let mut actions = ActionWrapper::new();
    actions.add_action("report", reports.get_copy());
    let server = FsmServer::new(
        program.executor.clone(),
        actions,
        #[cfg(feature = "Trace")]
        TraceMode::NONE,
    )
    .with_upload_limits(limits);
    let content = format!(
        "<scxml xmlns='http://www.w3.org/2005/07/scxml' version='1.0' \
         datamodel='rfsm-expression'>{}<final id='pass'/></scxml>",
        content
    );
    let files = [("main.scxml".to_string(), content)];
    let package = FsmPackage::new("main.scxml", files).unwrap();
    server.upload("uploaded", package).unwrap();
    server.start("uploaded", None, &[]).unwrap();
    (server, reports)
}

#[test]
fn events_of_uploaded_fsms_are_limited() {
    let mut light = Program::server();
    light.start("light", ECHO);
    let program = Program::client();
    let send = |limits: AccessLimits, address: &str| {
        let content = format!(
            "<state id='s'><onentry><send event='ping' target='{}'/></onentry>\
             <transition event='*' target='pass'><script>report(_event.name)</script></transition>\
             </state>",
            address
        );
        let (_server, reports) = start_uploaded(&program, limits, &content);
        let start = Instant::now();
        loop {
            if let Some(report) = reports.0.lock().unwrap().first() {
                return report.clone();
            }
            assert!(start.elapsed() < Duration::from_secs(30), "{}", address);
            std::thread::sleep(Duration::from_millis(2));
        }
    };
    let address = light.address("light");
    assert_eq!(send(AccessLimits::strict(), &address), "pong");
    // Also reach the own computer, but are treated like others.
    let host = if cfg!(windows) {
        "localhost."
    } else {
        "0.0.0.0"
    };
    let other = address.replace("127.0.0.1", host);
    assert_eq!(send(AccessLimits::strict(), &other), "error.communication");
    assert_eq!(send(AccessLimits::unlimited(), &other), "pong");
    // The connection of the other session must not be used.
    assert_eq!(send(AccessLimits::strict(), &other), "error.communication");
}

/// Answers use the connection of the other program, so they are always possible.
#[test]
fn uploaded_fsms_can_answer_to_all_programs() {
    let light = Program::server();
    let _server = start_uploaded(&light, AccessLimits::strict(), ECHO);
    let mut program = Program::new(WebSocketOptions {
        host: Some("example.invalid".to_string()),
        ..WebSocketOptions::local(0)
    });
    assert!(program.address("a").starts_with("ws://example.invalid:"));
    assert_passes(program.start("a", &ping(&light.address("uploaded"))));
}

/// The same package can be used several times with different names.
#[test]
fn runs_are_addressed_by_their_own_name() {
    let light = Program::server();
    let server = FsmServer::new(
        light.executor.clone(),
        ActionWrapper::new(),
        #[cfg(feature = "Trace")]
        TraceMode::NONE,
    );
    let content = "<scxml xmlns='http://www.w3.org/2005/07/scxml' version='1.0' \
         datamodel='rfsm-expression'><datamodel><data id='n' expr='0'/></datamodel>\
         <state id='s'><transition event='ping'><assign location='n' expr='n+1'/>\
           <send event='pong' targetexpr='_event.origin'><param name='n' expr='n'/></send>\
         </transition></state></scxml>";
    let files = [("main.scxml".to_string(), content.to_string())];
    let package = FsmPackage::new("main.scxml", files).unwrap();
    server.upload("light", package).unwrap();
    let start = |name: Option<&str>| server.start_with_name(name, "light", None, &[]);
    let bernd = start(Some("bernd")).unwrap();
    assert_eq!(bernd.name.as_deref(), Some("bernd"));
    let anna = start(Some("anna")).unwrap();
    assert_eq!(start(None).unwrap().name, None);
    // Also the default names are considered.
    for name in ["bernd", "light", "", "a b", "a/b"] {
        assert!(start(Some(name)).is_err(), "{}", name);
    }

    let mut program = Program::client();
    let mut check = |name: &str, count: u32| {
        let content = format!(
            "<state id='s'><onentry><send event='ping' target='{}'/></onentry>\
             <transition event='pong' cond='_event.data.n=={}' target='pass'/>\
             <transition event='*' target='fail'/></state>",
            light.address(name),
            count
        );
        assert_passes(program.start("a", &content));
    };
    check("bernd", 1);
    check("bernd", 2);
    check("anna", 1);
    check("light", 1);

    // A restart keeps the name.
    let restarted = server.restart(bernd.id, None, &[]).unwrap();
    assert_eq!(restarted.name.as_deref(), Some("bernd"));
    check("bernd", 1);
    check("anna", 2);

    // The name of a stopped run can be used again.
    server.stop(anna.id).unwrap();
    start(Some("anna")).unwrap();
    check("anna", 1);
    assert!(server.event_sender("light", Some("anna")).is_some());
    assert!(server.event_sender("light", Some("other")).is_none());
}

#[test]
fn unreachable_sessions_are_reported() {
    let mut light = Program::server();
    light.start("twice", ECHO);
    light.start("twice", ECHO);
    let content = "<state id='s'><transition target='pass'/></state>";
    let mut ended = light.start_with_mode("ended", content, FinishMode::DISPOSE);
    let ended_address = light.endpoint.location(ended.session_id);
    ended.thread.take().unwrap().join().unwrap();
    let unused = TcpListener::bind("127.0.0.1:0").unwrap();
    let unused_address = format!("ws://{}/x", unused.local_addr().unwrap());
    drop(unused);

    let mut program = Program::client();
    let sessions: Vec<_> = [
        light.address("missing"),
        light.address("twice"),
        light.address("ended"),
        ended_address,
        // From a previous start of the program.
        light.address("_scxml/0123456789abcdef/1"),
        "ws:///_scxml/0123456789abcdef/1".to_string(),
        unused_address,
        "ws://host.invalid:1/x".to_string(),
        "ws+unix:///missing/fsm.sock:/x".to_string(),
    ]
    .iter()
    .map(|address| program.start("a", &failing(address)))
    .collect();
    sessions.into_iter().for_each(assert_passes);
}

#[test]
fn illegal_targets_are_errors_of_the_fsm() {
    let mut program = Program::server();
    program.start("light", ECHO);
    for (address, event) in [
        ("ws://h/", "e"),
        ("ws:///light", "e"),
        ("wss://h/light", "e"),
        ("ws://h:x/light", "e"),
        ("ws+unix:///x.sock/light", "e"),
        // Only used internally.
        (&program.address("light"), "error.platform.cancel"),
    ] {
        let content = format!(
            "<state id='s'><onentry><send event='{}' target='{}'/></onentry>\
             <transition event='error.execution' target='pass'/>\
             <transition event='*' target='fail'/></state>",
            event, address
        );
        assert_passes(program.start("a", &content));
    }
}

#[test]
fn token_is_needed_if_it_is_set() {
    let with_token = |mut options: WebSocketOptions, token: &str| {
        options.token = Some(token.to_string());
        Program::new(options)
    };
    for options in [WebSocketOptions::local(0), local_options()] {
        let mut light = with_token(options, "secret");
        light.start("light", ECHO);
        let address = light.address("light");
        let mut program = with_token(WebSocketOptions::default(), "secret");
        assert_passes(program.start("a", &ping(&address)));
        for mut program in [
            Program::client(),
            with_token(WebSocketOptions::default(), "wrong"),
        ] {
            assert_passes(program.start("a", &failing(&address)));
        }
    }

    // Without a token only local programs are allowed.
    let mut options = WebSocketOptions::local(0);
    options.address = Some(SocketAddr::from(([0, 0, 0, 0], 0)));
    let mut executor = FsmExecutor::new_without_io_processor();
    assert!(executor.use_websocket(options.clone()).is_err());
    options.token = Some(String::new());
    assert!(executor.use_websocket(options.clone()).is_err());
    options.token = Some("secret".to_string());
    options.host = Some("MyHost".to_string());
    let endpoint = executor.use_websocket(options).unwrap();
    let port = endpoint.address().unwrap().port();
    let start = format!("ws://myhost:{}/_scxml/", port);
    assert!(endpoint.location(1).starts_with(&start));
    executor.shutdown();
}

/// Sends and receives many events at the same time.
#[test]
fn events_keep_their_order() {
    const COUNT: u32 = 900;
    /// Sends all events at once after a "go".
    fn counter(peer: &str) -> String {
        format!(
            "<datamodel><data id='n' expr='0'/><data id='i' expr='0'/>\
             <data id='text' expr=\"'{1}'\"/></datamodel>\
             <state id='s'><transition event='n' cond='_event.data.i != n' target='fail'/>\
               <transition event='n' cond='n == {2}' target='pass'/>\
               <transition event='n'><assign location='n' expr='n + 1'/></transition>\
               <transition event='error' target='fail'/>\
               <state id='wait'><transition event='go' target='send'/></state>\
               <state id='send'>\
                 <transition cond='i &lt;= {2}'><send event='n' target='{0}'>\
                   <param name='i' expr='i'/><param name='text' expr='text'/></send>\
                   <assign location='i' expr='i + 1'/></transition>\
                 <transition target='idle'/></state><state id='idle'/></state>",
            peer,
            "x".repeat(2000),
            COUNT - 1
        )
    }
    for server in SERVERS {
        let (mut a, mut b) = (server(), server());
        let session_a = a.start("a", &counter(&b.address("b")));
        let session_b = b.start("b", &counter(&a.address("a")));
        for session in [&session_a, &session_b] {
            let go = Box::new(Event::new_simple("go"));
            session.sender.send(go).unwrap();
        }
        assert_passes(session_a);
        assert_passes(session_b);
    }
}

#[test]
fn last_events_are_sent_before_the_program_ends() {
    for server in SERVERS {
        let mut light = server();
        let waiting = light.start(
            "light",
            "<state id='s'><transition event='bye' target='pass'/></state>",
        );
        let mut program = Program::client();
        let content = format!(
            "<state id='s'><transition target='pass'><send event='bye' target='{}'/>\
             </transition></state>",
            light.address("light")
        );
        assert_passes(program.start("a", &content));
        drop(program);
        assert_passes(waiting);
    }
}

/// Server that reads events but never confirms them.
fn accept_silently(listener: &TcpListener) -> WebSocket<TcpStream> {
    let mut socket = accept(listener.accept().unwrap().0).unwrap();
    let hello = r#"{"type":"hello","protocol":"scxml-events","version":1,"program":"p1"}"#;
    socket.send(Message::text(hello)).unwrap();
    assert!(socket.read().unwrap().to_text().unwrap().contains("login"));
    socket.send(Message::text(r#"{"type":"welcome"}"#)).unwrap();
    let event = socket.read().unwrap();
    assert!(event.to_text().unwrap().contains("\"name\":\"e\""));
    socket
}

#[test]
fn missing_confirmations_are_reported() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("ws://{}/x", listener.local_addr().unwrap());
    let mut program = Program::new(WebSocketOptions {
        timeout: Duration::from_millis(500),
        ..Default::default()
    });
    // The connection ends.
    let session = program.start("a", &failing(&address));
    drop(accept_silently(&listener));
    assert_passes(session);
    // The next event opens a new connection.
    let session = program.start("a", &failing(&address));
    let _socket = accept_silently(&listener);
    assert_passes(session);
    // No answer at all.
    assert_passes(program.start("a", &failing(&address)));
}

/// Domain sockets have no WebSocket frames, only the size and the text of each message.
#[test]
fn domain_sockets_reject_illegal_messages() {
    let options = local_options();
    let path = options.socket_path.clone().unwrap();
    let mut light = Program::new(options);
    let session = light.start(
        "light",
        "<state id='s'><transition event='next' target='pass'/></state>",
    );
    let connect = || {
        let socket = Socket::new(Domain::UNIX, Type::STREAM, None).unwrap();
        socket.connect(&SockAddr::unix(&path).unwrap()).unwrap();
        let limit = Some(Duration::from_secs(20));
        socket.set_read_timeout(limit).unwrap();
        socket
    };
    let send = |mut socket: &Socket, message: &str| {
        let size = (message.len() as u32).to_be_bytes();
        socket.write_all(&size).unwrap();
        socket.write_all(message.as_bytes()).unwrap();
    };
    let receive = |mut socket: &Socket| {
        let mut size = [0; 4];
        socket.read_exact(&mut size).unwrap();
        let mut text = vec![0; u32::from_be_bytes(size) as usize];
        socket.read_exact(&mut text).unwrap();
        String::from_utf8(text).unwrap()
    };
    let socket = connect();
    assert!(receive(&socket).contains("hello"));
    send(&socket, "x");
    assert!(receive(&socket).contains("Illegal message"));
    assert_eq!((&socket).read(&mut [0; 1]).unwrap_or(0), 0);

    let socket = connect();
    receive(&socket);
    (&socket).write_all(&[0xff; 4]).unwrap();
    assert!(receive(&socket).contains("too large"));

    let socket = connect();
    receive(&socket);
    send(&socket, r#"{"type":"login","version":1,"program":"c1"}"#);
    assert!(receive(&socket).contains("welcome"));
    send(
        &socket,
        r#"{"type":"event","id":1,"target":"light","origin":"ws:///_scxml/c1/1","name":"next"}"#,
    );
    assert_eq!(receive(&socket), r#"{"type":"ok","id":1}"#);
    assert_passes(session);
}

#[test]
fn web_pages_and_illegal_messages_are_rejected() {
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;

    let mut options = WebSocketOptions::local(0);
    options.allowed_origins = vec!["http://good".to_string()];
    let mut light = Program::new(options);
    let session = light.start(
        "light",
        "<state id='s'><transition event='next' target='pass'/>\
         <transition event='*' target='fail'/></state>",
    );
    let connect = |origin: Option<&str>| {
        let mut request = light.address("").into_client_request().unwrap();
        if let Some(origin) = origin {
            let headers = request.headers_mut();
            headers.insert("origin", origin.parse().unwrap());
        }
        let stream = TcpStream::connect(light.endpoint.address().unwrap()).unwrap();
        client(request, stream).map(|(socket, _)| socket).ok()
    };
    for origin in [
        "http://bad",
        "null",
        "http://localhost.bad",
        "http://localhost:80.bad",
        "http://bad/http://localhost",
        "ftp://localhost",
        "http://127.0.0.1:",
    ] {
        assert!(connect(Some(origin)).is_none(), "{}", origin);
    }
    // Pages of local servers are always allowed.
    for origin in [
        "http://localhost",
        "https://localhost:8080",
        "http://127.0.0.1:8080",
        "http://[::1]:80",
    ] {
        assert!(connect(Some(origin)).is_some(), "{}", origin);
    }
    assert!(connect(Some("http://good")).is_some());

    let event = |id: u32, name: &str, origin: &str| {
        format!(
            r#"{{"type":"event","id":{},"target":"light","origin":"{}","name":"{}"}}"#,
            id, origin, name
        )
    };
    let own = "ws:///_scxml/c1/1";
    // Without login.
    let mut socket = connect(None).unwrap();
    socket.read().unwrap();
    socket.send(Message::text(event(1, "bad", own))).unwrap();
    let answer = socket.read().unwrap();
    assert!(answer.to_text().unwrap().contains("Unexpected message"));
    assert!(socket.read().is_err() || socket.read().is_err());

    let mut socket = connect(None).unwrap();
    socket.read().unwrap();
    let login = r#"{"type":"login","version":1,"program":"c1"}"#;
    socket.send(Message::text(login)).unwrap();
    socket.read().unwrap();
    for (id, name, origin, expected) in [
        (1, "error.platform.cancel", own, r#""type":"error","id":1"#),
        (2, "bad", "ws:///_scxml/c2/1", r#""type":"error","id":2"#),
        (3, "next", own, r#"{"type":"ok","id":3}"#),
    ] {
        socket.send(Message::text(event(id, name, origin))).unwrap();
        let answer = socket.read().unwrap();
        assert!(answer.to_text().unwrap().contains(expected), "{}", answer);
    }
    assert_passes(session);
}

/// An error handler that sends events to its own session must not restart the limit for errors.
#[test]
fn endless_error_loops_end() {
    let mut program = Program::server();
    let session = program.start(
        "loop",
        "<datamodel><data id='n' expr='0'/></datamodel><state id='s'>\
           <onentry><assign location='unknown.a' expr='1'/></onentry>\
           <transition event='error.execution' target='s'>\
             <assign location='n' expr='n + 1'/><send event='x'/></transition>\
           <transition event='x'><assign location='unknown.a' expr='1'/></transition>\
           <transition event='check' cond='n &lt; 30' target='pass'/>\
           <transition event='check' target='fail'/></state>",
    );
    std::thread::sleep(Duration::from_millis(300));
    session
        .sender
        .send(Box::new(Event::new_simple("check")))
        .unwrap();
    assert_passes(session);
}

#[test]
fn options_are_checked() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let create = |options: &[(&'static str, &str)]| {
        #[allow(unused_mut)]
        let mut options: std::collections::HashMap<&str, String> =
            options.iter().map(|(n, v)| (*n, v.to_string())).collect();
        #[cfg(feature = "BasicHttpEventIOProcessor")]
        options.insert("http:port", "0".to_string());
        runtime.block_on(FsmExecutor::new_with_options(&options))
    };
    let used = TcpListener::bind("127.0.0.1:0").unwrap();
    let used_port = used.local_addr().unwrap().port().to_string();
    for options in [
        [("ws:port", "x"), ("ws:token", "t")],
        [("ws:port", &used_port), ("ws:token", "t")],
        [("ws:port", "0"), ("ws:token", "")],
    ] {
        assert!(create(&options).is_err(), "{:?}", options);
    }
    let path = local_options().socket_path.unwrap();
    let path = path.to_str().unwrap();
    for options in [
        &[("ws:port", "0")][..],
        &[("ws:port", path)],
        &[("ws:token", "t")],
        &[],
    ] {
        let mut executor = create(options).unwrap();
        if options.contains(&("ws:port", path)) {
            assert!(create(options).is_err(), "The socket is in use");
        }
        executor.shutdown();
    }
}
