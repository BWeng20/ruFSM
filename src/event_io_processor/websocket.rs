//! Connections to other programs by WebSocket or by domain sockets, used by the SCXML Event I/O Processor to exchange events with
//! their sessions. See doc/EventProtocol.md.

use std::collections::HashMap;
use std::io::BufReader;
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use socket2::Socket;
use tokio::net::TcpStream;
use tokio::runtime::{Handle, Runtime};
use tokio::sync::{oneshot, Notify, OwnedSemaphorePermit, Semaphore};
use tokio::time::{sleep, timeout};
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http::StatusCode;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::{Error, Message};
use tokio_tungstenite::{accept_hdr_async_with_config, client_async_with_config, WebSocketStream};

use crate::common::{info, warn, ArgOption};
use crate::datamodel::GlobalDataArc;
use crate::event_io_processor::domain_socket::{self, DomainListener};
use crate::event_io_processor::remote_events::{
    create_failure_handler, deliver_event, random_text, EventConnection, Received, RemoteAddress,
    RemoteEndpoint, RemoteEvent, RemoteServer, RemoteTarget, SendFailure, ServerCheck,
    MAX_MESSAGE_SIZE,
};
use crate::fsm::{Event, SessionId};
use crate::fsm_executor::{ExecutorState, ExecutorStateArc};

pub const WS_PORT_OPTION: &str = "ws:port";
pub const WS_TOKEN_OPTION: &str = "ws:token";

/// Option for the port to receive events from other programs. 0 means any free port.\
/// The path of a domain socket is also possible, see [WebSocketOptions::socket_path].\
/// Without a port, sessions can only send events and get answers.
pub static WS_PORT_ARGUMENT: ArgOption = ArgOption {
    name: WS_PORT_OPTION,
    with_value: true,
    required: false,
};

/// Option for [WebSocketOptions::token].
pub static WS_TOKEN_ARGUMENT: ArgOption = ArgOption {
    name: WS_TOKEN_OPTION,
    with_value: true,
    required: false,
};

/// Limit for accepted and also for opened connections.
const MAX_CONNECTIONS: usize = 100;
/// Buffer for the messages of domain sockets.
const LOCAL_BUFFER_SIZE: usize = 64 * 1024;
/// A silent connection is checked after this time.
const PING_INTERVAL: Duration = Duration::from_secs(30);
/// Maximal time to deliver the last events at the end of the program.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone)]
pub struct WebSocketOptions {
    /// Address to accept connections. If it is not set, other programs can only answer.
    pub address: Option<SocketAddr>,
    /// Path of a domain socket to accept connections of programs on the same computer. This is
    /// faster. Can be combined with an address.\
    /// The file is created and also removed. Only the same user can connect, on Windows the
    /// permissions of the folder are used.
    pub socket_path: Option<PathBuf>,
    /// Name or IP under which other programs reach this one. The IP of the address if not set.
    pub host: Option<String>,
    /// If set, programs that connect to this one have to know it. Also used to connect to others
    /// that need a token. Mandatory if the address can be reached by other computers.
    pub token: Option<String>,
    /// Web pages that are allowed to connect, e.g. "https://example.com". Browsers permit all
    /// pages to connect to local servers, so others are rejected. Pages of a server on the same
    /// computer ("localhost" or "127.0.0.1") are always allowed, as local programs can connect too.
    pub allowed_origins: Vec<String>,
    /// Maximal time to connect to another program and to wait for a confirmation.
    pub timeout: Duration,
}

impl Default for WebSocketOptions {
    /// Accepts no connections.
    fn default() -> Self {
        WebSocketOptions {
            address: None,
            socket_path: None,
            host: None,
            token: None,
            allowed_origins: Vec::new(),
            timeout: Duration::from_secs(10),
        }
    }
}

impl WebSocketOptions {
    /// Accepts connections from local programs only.
    pub fn local(port: u16) -> WebSocketOptions {
        WebSocketOptions {
            address: Some(SocketAddr::from((Ipv4Addr::LOCALHOST, port))),
            ..Default::default()
        }
    }

    /// Uses [WS_PORT_OPTION] and [WS_TOKEN_OPTION].
    pub fn from_arguments(
        named_arguments: &HashMap<&str, String>,
    ) -> Result<WebSocketOptions, String> {
        let mut options = match named_arguments.get(WS_PORT_OPTION) {
            None => WebSocketOptions::default(),
            Some(path) if path.contains(['/', '\\']) => WebSocketOptions {
                socket_path: Some(PathBuf::from(path)),
                ..Default::default()
            },
            Some(port) => WebSocketOptions::local(port.trim().parse::<u16>().map_err(|_| {
                format!(
                    "Illegal value '{}' for option '{}', a port number or the path of a domain \
                     socket is expected",
                    port, WS_PORT_OPTION
                )
            })?),
        };
        options.token = named_arguments.get(WS_TOKEN_OPTION).cloned();
        Ok(options)
    }
}

/// A connection to another program.
struct Peer {
    /// Set if this program opened the connection.
    server: Option<RemoteServer>,
    /// No other lock must be requested while this one is held.
    connection: Mutex<EventConnection>,
    /// Is notified if there is something to send.
    changed: Notify,
    /// True if a ping shall be sent.
    ping: AtomicBool,
}

impl Peer {
    fn new(server: Option<RemoteServer>, connection: EventConnection) -> Arc<Peer> {
        Arc::new(Peer {
            server,
            connection: Mutex::new(connection),
            changed: Notify::new(),
            ping: AtomicBool::new(false),
        })
    }

    fn connection(&self) -> MutexGuard<'_, EventConnection> {
        self.connection.lock().unwrap()
    }
}

struct Shared {
    /// Random identification of this program. Session ids start again with each program start, so
    /// they are not enough to identify a session.
    program: String,
    /// The addresses of this program. The first one is used as location of the sessions.
    servers: Vec<RemoteServer>,
    options: WebSocketOptions,
    executor: Weak<Mutex<ExecutorState>>,
    /// None after the shutdown.
    peers: Mutex<Option<Vec<Arc<Peer>>>>,
}

/// Exchanges events with other programs.
pub struct WebSocketEndpoint {
    shared: Arc<Shared>,
    /// Is created if needed and has its own thread.
    runtime: Mutex<Option<Runtime>>,
    domain_listener: Option<Arc<DomainListener>>,
}

impl WebSocketEndpoint {
    pub(crate) fn start(
        mut options: WebSocketOptions,
        executor: &ExecutorStateArc,
    ) -> Result<WebSocketEndpoint, String> {
        if options.token.as_ref().is_some_and(|t| t.is_empty()) {
            return Err("The token for events must not be empty".to_string());
        }
        let mut listener = None;
        let mut servers = Vec::new();
        if let Some(address) = options.address {
            if options.token.is_none() && !address.ip().is_loopback() {
                return Err(format!(
                    "A token is needed to receive events by the address {}",
                    address
                ));
            }
            let to_message = |err| format!("Can't receive events by {}: {}", address, err);
            let socket = TcpListener::bind(address).map_err(to_message)?;
            socket.set_nonblocking(true).map_err(to_message)?;
            let address = socket.local_addr().map_err(to_message)?;
            options.address = Some(address);
            servers.push(RemoteServer::Tcp(match &options.host {
                // Same format as in received addresses.
                Some(host) => format!("{}:{}", host.to_ascii_lowercase(), address.port()),
                None => address.to_string(),
            }));
            listener = Some(socket);
        }
        let mut domain_listener = None;
        if let Some(path) = &options.socket_path {
            servers.push(RemoteServer::unix(path)?);
            let listener = DomainListener::bind(path)
                .map_err(|err| format!("Can't receive events by '{}': {}", path.display(), err))?;
            domain_listener = Some(Arc::new(listener));
        }
        let endpoint = WebSocketEndpoint {
            shared: Arc::new(Shared {
                program: random_text(8)?,
                servers,
                options,
                executor: Arc::downgrade(&executor.arc),
                peers: Mutex::new(Some(Vec::new())),
            }),
            runtime: Mutex::new(None),
            domain_listener,
        };
        if let Some(listener) = listener {
            let handle = endpoint.runtime()?;
            let listener = {
                let _guard = handle.enter();
                tokio::net::TcpListener::from_std(listener).map_err(|err| err.to_string())?
            };
            handle.spawn(accept_programs(listener, endpoint.shared.clone()));
        }
        if let Some(listener) = endpoint.domain_listener.clone() {
            let handle = endpoint.runtime()?;
            let shared = endpoint.shared.clone();
            std::thread::Builder::new()
                .name("events_accept".to_string())
                .spawn(move || accept_local_programs(&listener, &handle, &shared))
                .map_err(|err| err.to_string())?;
        }
        for server in &endpoint.shared.servers {
            info!("Events are received by {}/", server);
        }
        Ok(endpoint)
    }

    fn runtime(&self) -> Result<Handle, String> {
        let mut runtime = self.runtime.lock().unwrap();
        if let Some(runtime) = &*runtime {
            return Ok(runtime.handle().clone());
        }
        let new_runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .thread_name("events")
            .enable_io()
            .enable_time()
            .build()
            .map_err(|err| err.to_string())?;
        let handle = new_runtime.handle().clone();
        *runtime = Some(new_runtime);
        Ok(handle)
    }

    /// The used address, contains the real port if port 0 was specified.
    pub fn address(&self) -> Option<SocketAddr> {
        self.shared.options.address
    }

    /// The address of a session for other programs.
    pub fn location(&self, session: SessionId) -> String {
        let target = RemoteTarget::Session {
            program: self.shared.program.clone(),
            session,
        };
        RemoteAddress::of_session(self.shared.servers.first(), &target)
    }

    /// Get the connection to use for an address, a new one is opened if needed.
    fn get_peer(
        &self,
        address: &RemoteAddress,
        check_server: &ServerCheck,
    ) -> Result<Arc<Peer>, String> {
        let handle = self.runtime()?;
        let mut guard = self.shared.peers.lock().unwrap();
        let peers = guard.as_mut().ok_or("The program ends")?;
        if let RemoteTarget::Session { program, .. } = &address.target {
            // Use the connection of the other program, possibly it can't be reached otherwise.
            let mut candidates = peers.iter();
            if let Some(peer) = candidates.find(|p| p.connection().peer() == Some(program)) {
                return Ok(peer.clone());
            }
        }
        let server = address
            .server
            .as_ref()
            .ok_or("The program is not connected anymore")?;
        check_server(server)?;
        if let Some(peer) = peers.iter().find(|p| p.server.as_ref() == Some(server)) {
            return Ok(peer.clone());
        }
        if peers.iter().filter(|p| p.server.is_some()).count() >= MAX_CONNECTIONS {
            return Err("Too many connections".to_string());
        }
        let shared = self.shared.clone();
        let connection =
            EventConnection::opened(shared.program.clone(), shared.options.token.clone());
        let peer = Peer::new(Some(server.clone()), connection);
        peers.push(peer.clone());
        handle.spawn(open_connection(server.clone(), peer.clone(), shared));
        Ok(peer)
    }

    fn stop(&self) {
        if let Some(listener) = &self.domain_listener {
            listener.close();
        }
        if let Some(runtime) = self.runtime.lock().unwrap().take() {
            // In contrast to the normal "drop" also possible inside of asynchronous code.
            runtime.shutdown_background();
        }
    }
}

impl RemoteEndpoint for WebSocketEndpoint {
    fn location(&self, session: SessionId) -> String {
        WebSocketEndpoint::location(self, session)
    }
    fn is_local(&self, address: &RemoteAddress) -> bool {
        match &address.target {
            RemoteTarget::Session { program, .. } => *program == self.shared.program,
            RemoteTarget::Name(_) => address
                .server
                .as_ref()
                .is_some_and(|server| self.shared.servers.contains(server)),
        }
    }

    fn send(
        &self,
        address: &RemoteAddress,
        event: &Event,
        global: &GlobalDataArc,
        check_server: &ServerCheck,
    ) -> Result<(), String> {
        let remote_event = RemoteEvent::new(&address.target, event);
        let mut on_failure = create_failure_handler(event, global);
        loop {
            let peer = self.get_peer(address, check_server)?;
            let result = peer.connection().send(&remote_event, on_failure);
            match result {
                Ok(()) => {
                    peer.changed.notify_one();
                    return Ok(());
                }
                Err(SendFailure::Rejected(message)) => return Err(message),
                Err(SendFailure::Closed(handler)) => {
                    // The connection ended in the meantime.
                    on_failure = handler;
                    self.shared.remove(&peer);
                }
            }
        }
    }

    /// Waits for a short time until all events are delivered.
    fn shutdown(&self) {
        let start = Instant::now();
        while self.shared.is_busy() && start.elapsed() < SHUTDOWN_TIMEOUT {
            std::thread::sleep(Duration::from_millis(5));
        }
        self.shared.peers.lock().unwrap().take();
        self.stop();
    }
}

impl std::fmt::Debug for WebSocketEndpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebSocketEndpoint")
            .field("servers", &self.shared.servers)
            .finish_non_exhaustive()
    }
}

impl Drop for WebSocketEndpoint {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Shared {
    fn is_busy(&self) -> bool {
        let peers = self.peers.lock().unwrap();
        let mut peers = peers.iter().flatten();
        peers.any(|peer| peer.connection().is_busy())
    }

    /// Returns false after the shutdown.
    fn add(&self, peer: &Arc<Peer>) -> bool {
        match &mut *self.peers.lock().unwrap() {
            None => false,
            Some(peers) => {
                peers.push(peer.clone());
                true
            }
        }
    }

    fn remove(&self, peer: &Arc<Peer>) {
        if let Some(peers) = &mut *self.peers.lock().unwrap() {
            peers.retain(|p| !Arc::ptr_eq(p, peer));
        }
    }

    /// Closes the connection after its end and informs the sessions about lost events.
    fn finish(&self, peer: &Arc<Peer>, reason: String) {
        self.remove(peer);
        let handlers = peer.connection().close();
        if handlers.is_empty() {
            info!("Connection for events ended: {}", reason);
            return;
        }
        // The sessions are possibly busy, the other connections must not wait for them.
        tokio::task::spawn_blocking(move || {
            for handler in handlers {
                handler(&reason);
            }
        });
    }
}

fn socket_config() -> Option<WebSocketConfig> {
    Some(
        WebSocketConfig::default()
            .max_message_size(Some(MAX_MESSAGE_SIZE))
            .max_frame_size(Some(MAX_MESSAGE_SIZE)),
    )
}

async fn accept_programs(listener: tokio::net::TcpListener, shared: Arc<Shared>) {
    let connections = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    loop {
        let stream = match listener.accept().await {
            Ok((stream, _)) => stream,
            Err(err) => {
                warn!("Can't accept a connection for events: {}", err);
                sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let Ok(permit) = connections.clone().try_acquire_owned() else {
            warn!("Too many connections for events");
            continue;
        };
        let shared = shared.clone();
        tokio::spawn(async move {
            if let Err(message) = accept_connection(stream, &shared).await {
                warn!("Rejected a connection for events: {}", message);
            }
            drop(permit);
        });
    }
}

/// Returns true for pages of a web server on the same computer.
fn is_local_origin(origin: &[u8]) -> bool {
    let host = ["http://", "https://"]
        .iter()
        .find_map(|scheme| origin.strip_prefix(scheme.as_bytes()));
    ["localhost", "127.0.0.1", "[::1]"].iter().any(|local| {
        host.and_then(|host| host.strip_prefix(local.as_bytes()))
            .is_some_and(|port| {
                port.is_empty()
                    || port
                        .strip_prefix(b":")
                        .is_some_and(|p| !p.is_empty() && p.iter().all(u8::is_ascii_digit))
            })
    })
}

async fn accept_connection(stream: TcpStream, shared: &Arc<Shared>) -> Result<(), String> {
    #[allow(clippy::result_large_err)]
    let check_origin = |request: &Request, response: Response| {
        // Only browsers send the origin.
        match request.headers().get("origin") {
            Some(origin)
                if !is_local_origin(origin.as_bytes())
                    && !shared
                        .options
                        .allowed_origins
                        .iter()
                        .any(|allowed| origin == allowed.as_str()) =>
            {
                let mut error = ErrorResponse::new(Some("Origin is not allowed".to_string()));
                *error.status_mut() = StatusCode::FORBIDDEN;
                Err(error)
            }
            _ => Ok(response),
        }
    };
    let _ = stream.set_nodelay(true);
    let handshake = accept_hdr_async_with_config(stream, check_origin, socket_config());
    let socket = timeout(shared.options.timeout, handshake)
        .await
        .map_err(|_| "Timeout".to_string())?
        .map_err(|err| err.to_string())?;
    let connection =
        EventConnection::accepted(shared.program.clone(), shared.options.token.clone())?;
    let peer = Peer::new(None, connection);
    if shared.add(&peer) {
        let reason = run_connection(socket, &peer, shared).await;
        shared.finish(&peer, reason);
    }
    Ok(())
}

async fn open_connection(server: RemoteServer, peer: Arc<Peer>, shared: Arc<Shared>) {
    let reason = match &server {
        RemoteServer::Tcp(address) => {
            let connect = async {
                let stream = TcpStream::connect(address).await.map_err(Error::Io)?;
                let _ = stream.set_nodelay(true);
                client_async_with_config(format!("{}/", server), stream, socket_config()).await
            };
            match timeout(shared.options.timeout, connect).await {
                Err(_) => "Timeout".to_string(),
                Ok(Err(err)) => err.to_string(),
                Ok(Ok((socket, _))) => run_connection(socket, &peer, &shared).await,
            }
        }
        RemoteServer::Unix(path) => {
            let path = PathBuf::from(path);
            let connect = tokio::task::spawn_blocking(move || domain_socket::connect(&path));
            match timeout(shared.options.timeout, connect).await {
                Err(_) => "Timeout".to_string(),
                Ok(Err(err)) => err.to_string(),
                Ok(Ok(Err(err))) => err.to_string(),
                Ok(Ok(Ok(socket))) => run_local_connection(socket, &peer, &shared).await,
            }
        }
    };
    let reason = format!("{}/: {}", server, reason);
    shared.finish(&peer, reason);
}

/// Accepts connections by the domain socket until it is closed.
fn accept_local_programs(listener: &DomainListener, handle: &Handle, shared: &Arc<Shared>) {
    let connections = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    while let Some(result) = listener.accept() {
        let socket = match result {
            Ok(socket) => socket,
            Err(err) => {
                warn!("Can't accept a connection for events: {}", err);
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
        };
        match connections.clone().try_acquire_owned() {
            Ok(permit) => {
                handle.spawn(accept_local_connection(socket, shared.clone(), permit));
            }
            Err(_) => warn!("Too many connections for events"),
        }
    }
}

async fn accept_local_connection(
    socket: Socket,
    shared: Arc<Shared>,
    _permit: OwnedSemaphorePermit,
) {
    let token = shared.options.token.clone();
    match EventConnection::accepted(shared.program.clone(), token) {
        Err(message) => warn!("Rejected a connection for events: {}", message),
        Ok(connection) => {
            let peer = Peer::new(None, connection);
            if shared.add(&peer) {
                let reason = run_local_connection(socket, &peer, &shared).await;
                shared.finish(&peer, reason);
            }
        }
    }
}

/// Ends the threads of a connection, also if the runtime is stopped.
struct LocalConnection {
    socket: Socket,
    peer: Arc<Peer>,
    closed: AtomicBool,
}

struct LocalConnectionGuard(Arc<LocalConnection>);

impl Drop for LocalConnectionGuard {
    fn drop(&mut self) {
        self.0.closed.store(true, Ordering::SeqCst);
        // Wakes up the reader and also the writer.
        let _ = self.0.socket.shutdown(Shutdown::Both);
        self.0.peer.changed.notify_one();
    }
}

/// Exchanges messages by a domain socket until the connection ends, returns the reason.\
/// The access to these sockets blocks on Windows, so there are threads to read and to write.
async fn run_local_connection(socket: Socket, peer: &Arc<Peer>, shared: &Arc<Shared>) -> String {
    let connection = Arc::new(LocalConnection {
        socket,
        peer: peer.clone(),
        closed: AtomicBool::new(false),
    });
    let _guard = LocalConnectionGuard(connection.clone());
    let handle = Handle::current();

    let (reader_end, reader) = oneshot::channel();
    let read = {
        let (connection, shared, handle) = (connection.clone(), shared.clone(), handle.clone());
        move || {
            let _guard = handle.enter();
            if let Some(reason) = read_local_messages(&connection, &shared) {
                let _ = reader_end.send(reason);
            }
        }
    };
    let (writer_end, writer) = oneshot::channel();
    let write = move || {
        let _ = writer_end.send(write_local_messages(&connection, &handle));
    };
    let start = |name: &str, run: Box<dyn FnOnce() + Send>| {
        std::thread::Builder::new()
            .name(name.to_string())
            .spawn(run)
    };
    let result =
        start("events_read", Box::new(read)).and_then(|_| start("events_write", Box::new(write)));
    if let Err(err) = result {
        return err.to_string();
    }
    tokio::select! {
        Ok(reason) = reader => reason,
        Ok(reason) = writer => reason,
        reason = watch_connection(peer, shared.options.timeout) => reason,
    }
}

/// Returns None if the writer has to end the connection after it has sent the failure.
fn read_local_messages(connection: &LocalConnection, shared: &Shared) -> Option<String> {
    let peer = &connection.peer;
    let mut reader = BufReader::with_capacity(LOCAL_BUFFER_SIZE, &connection.socket);
    loop {
        let result = match domain_socket::read_message(&mut reader) {
            Ok(None) => return Some("The other program closed the connection".to_string()),
            Err(err) if err.kind() != std::io::ErrorKind::InvalidData => {
                return Some(err.to_string())
            }
            Err(err) => Err(err.to_string()),
            Ok(Some(message)) => handle_message(&message, peer, shared),
        };
        if let Err(message) = &result {
            peer.connection().fail(message);
        }
        peer.changed.notify_one();
        if result.is_err() {
            return None;
        }
    }
}

fn write_local_messages(connection: &LocalConnection, handle: &Handle) -> String {
    let peer = &connection.peer;
    let mut buffer = Vec::new();
    while !connection.closed.load(Ordering::SeqCst) {
        let failure = peer.connection().failure().map(str::to_string);
        loop {
            // Small messages are sent together.
            buffer.clear();
            while buffer.len() < LOCAL_BUFFER_SIZE {
                let message = peer.connection().next_message();
                match message {
                    None => break,
                    Some(message) => domain_socket::add_message(&mut buffer, &message),
                }
            }
            if buffer.is_empty() {
                break;
            }
            if let Err(err) = domain_socket::write_all(&connection.socket, &buffer) {
                return err.to_string();
            }
        }
        if let Some(failure) = failure {
            return failure;
        }
        handle.block_on(peer.changed.notified());
    }
    "The connection was closed".to_string()
}

/// Exchanges messages until the connection ends, returns the reason.
async fn run_connection(
    socket: WebSocketStream<TcpStream>,
    peer: &Peer,
    shared: &Shared,
) -> String {
    let (sink, messages) = socket.split();
    // Reading must never wait for writing: If both programs send many events, they would wait for
    // each other.
    tokio::select! {
        reason = read_messages(messages, peer, shared) => reason,
        reason = write_messages(sink, peer, shared.options.timeout) => reason,
        reason = watch_connection(peer, shared.options.timeout) => reason,
    }
}

async fn read_messages(
    mut messages: SplitStream<WebSocketStream<TcpStream>>,
    peer: &Peer,
    shared: &Shared,
) -> String {
    let mut waits_for_pong = false;
    loop {
        let message = match timeout(PING_INTERVAL, messages.next()).await {
            Err(_) if waits_for_pong => return "The other program doesn't answer".to_string(),
            Err(_) => {
                waits_for_pong = true;
                peer.ping.store(true, Ordering::Relaxed);
                peer.changed.notify_one();
                continue;
            }
            Ok(None | Some(Err(Error::ConnectionClosed))) => {
                return "The other program closed the connection".to_string()
            }
            Ok(Some(Err(err))) => return err.to_string(),
            Ok(Some(Ok(message))) => message,
        };
        waits_for_pong = false;
        let result = match message {
            Message::Text(text) => handle_message(&text, peer, shared),
            Message::Binary(_) => Err("Binary messages are not supported".to_string()),
            // Ping and close are answered by the library, but only sent with the next flush.
            _ => Ok(()),
        };
        if let Err(message) = result {
            peer.connection().fail(&message);
            peer.changed.notify_one();
            // The writer ends the connection after the message was sent.
            std::future::pending::<()>().await;
        }
        peer.changed.notify_one();
    }
}

fn handle_message(message: &str, peer: &Peer, shared: &Shared) -> Result<(), String> {
    let received = peer.connection().receive(message)?;
    match received {
        Received::Nothing => {}
        Received::Event { id, target, event } => {
            let result = deliver_event(&shared.executor, &shared.program, &target, event);
            peer.connection().answer(id, result);
        }
        Received::Failed(on_failure, message) => {
            tokio::task::spawn_blocking(move || on_failure(&message));
        }
    }
    Ok(())
}

async fn write_messages(
    mut sink: SplitSink<WebSocketStream<TcpStream>, Message>,
    peer: &Peer,
    max_time: Duration,
) -> String {
    loop {
        let failure = peer.connection().failure().map(str::to_string);
        let send_all = async {
            loop {
                let message = peer.connection().next_message();
                match message {
                    None => break,
                    Some(message) => timeout(max_time, sink.feed(Message::text(message))).await,
                }
                .map_err(|_| "Timeout".to_string())?
                .map_err(|err| err.to_string())?;
            }
            if peer.ping.swap(false, Ordering::Relaxed) {
                let ping = sink.feed(Message::Ping(Default::default()));
                ping.await.map_err(|err| err.to_string())?;
            }
            timeout(max_time, sink.flush())
                .await
                .map_err(|_| "Timeout".to_string())?
                .map_err(|err| err.to_string())
        };
        if let Err(message) = send_all.await {
            return message;
        }
        if let Some(failure) = failure {
            let _ = timeout(max_time, sink.close()).await;
            return failure;
        }
        peer.changed.notified().await;
    }
}

/// Ends if the other program doesn't log in or doesn't confirm events in time.
async fn watch_connection(peer: &Peer, max_time: Duration) -> String {
    let mut oldest = None;
    let mut since = Instant::now();
    loop {
        sleep(max_time / 10).await;
        let (is_open, current) = {
            let connection = peer.connection();
            (connection.is_open(), connection.oldest_unconfirmed())
        };
        if !is_open {
            if since.elapsed() > max_time {
                return "The login was not finished in time".to_string();
            }
        } else if current.is_none() || current != oldest {
            oldest = current;
            since = Instant::now();
        } else if since.elapsed() > max_time {
            return "The other program doesn't confirm events".to_string();
        }
    }
}
