//! WebSocket server for trace clients, see doc/TraceProtocol.md.

use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr, TcpListener};
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::runtime::Runtime;
use tokio::sync::Semaphore;
use tokio_tungstenite::accept_hdr_async_with_config;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http::StatusCode;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::{Error, Message};

use crate::common::{info, warn, ArgOption};
use crate::fsm_server::FsmServer;
use crate::tracer::set_tracer_factory;
use crate::tracer::trace_connection::TraceConnection;
use crate::tracer::trace_records::{RecordTracerFactory, TraceHistory};

/// Option for the port of the server. 0 means any free port.
pub static TRACE_PORT_ARGUMENT: ArgOption = ArgOption {
    name: "trace:port",
    with_value: true,
    required: false,
};

/// Option for [TraceServerOptions::token].
pub static TRACE_TOKEN_ARGUMENT: ArgOption = ArgOption {
    name: "trace:token",
    with_value: true,
    required: false,
};

/// Number of traces that are kept for clients that connect later.
const DEFAULT_HISTORY_SIZE: usize = 10_000;
const MAX_CONNECTIONS: usize = 16;
/// Has to be large enough to upload packages.
const MAX_REQUEST_SIZE: usize = 16 * 1024 * 1024;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone)]
pub struct TraceServerOptions {
    pub address: SocketAddr,
    /// If set, clients have to log in. Mandatory if the server can be reached by other computers.
    pub token: Option<String>,
    /// Web pages that are allowed to connect, e.g. "http://localhost:8080". Browsers permit all
    /// pages to connect to local servers, so others are rejected.
    pub allowed_origins: Vec<String>,
}

impl TraceServerOptions {
    /// Options for a server that can be used by local programs only.
    pub fn local(port: u16) -> TraceServerOptions {
        TraceServerOptions {
            address: SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
            token: None,
            allowed_origins: Vec::new(),
        }
    }
}

/// Starts a local server if [TRACE_PORT_ARGUMENT] is set. All sessions that are started later are
/// traced.\
/// fsm_server - Used by the clients to upload and start packages.
pub fn start_from_arguments(
    named_arguments: &HashMap<&'static str, String>,
    fsm_server: Arc<FsmServer>,
) -> Result<Option<TraceServer>, String> {
    let Some(port) = named_arguments.get(TRACE_PORT_ARGUMENT.name) else {
        return match named_arguments.get(TRACE_TOKEN_ARGUMENT.name) {
            None => Ok(None),
            Some(_) => Err(format!(
                "Option '{}' needs also '{}'",
                TRACE_TOKEN_ARGUMENT.name, TRACE_PORT_ARGUMENT.name
            )),
        };
    };
    let port = port.trim().parse::<u16>().map_err(|_| {
        format!(
            "Illegal value '{}' for option '{}', a port number is expected",
            port, TRACE_PORT_ARGUMENT.name
        )
    })?;
    let mut options = TraceServerOptions::local(port);
    options.token = named_arguments.get(TRACE_TOKEN_ARGUMENT.name).cloned();
    let history = Arc::new(TraceHistory::new(DEFAULT_HISTORY_SIZE));
    let server = TraceServer::start(history.clone(), options, Some(fsm_server))?;
    set_tracer_factory(Box::new(RecordTracerFactory::new(history)));
    Ok(Some(server))
}

struct Context {
    history: Arc<TraceHistory>,
    options: TraceServerOptions,
    fsm_server: Option<Arc<FsmServer>>,
}

/// The server runs until it is dropped. It has its own thread, so it can be used from any program.
pub struct TraceServer {
    address: SocketAddr,
    runtime: Option<Runtime>,
}

impl TraceServer {
    /// fsm_server - If set, clients can upload and start packages.
    pub fn start(
        history: Arc<TraceHistory>,
        options: TraceServerOptions,
        fsm_server: Option<Arc<FsmServer>>,
    ) -> Result<TraceServer, String> {
        if options.token.as_ref().is_some_and(|t| t.is_empty()) {
            return Err("The token of the trace server must not be empty".to_string());
        }
        if options.token.is_none() && !options.address.ip().is_loopback() {
            return Err(format!(
                "The trace server needs a token to use the address {}",
                options.address
            ));
        }
        let to_message = |err| format!("The trace server can't use {}: {}", options.address, err);
        let listener = TcpListener::bind(options.address).map_err(to_message)?;
        listener.set_nonblocking(true).map_err(to_message)?;
        let address = listener.local_addr().map_err(to_message)?;
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .thread_name("trace_server")
            .enable_io()
            .enable_time()
            .build()
            .map_err(to_message)?;
        let listener = {
            let _guard = runtime.enter();
            tokio::net::TcpListener::from_std(listener).map_err(to_message)?
        };
        runtime.spawn(accept_clients(
            listener,
            Arc::new(Context {
                history,
                options,
                fsm_server,
            }),
        ));
        info!("Trace server is listening on ws://{}", address);
        Ok(TraceServer {
            address,
            runtime: Some(runtime),
        })
    }

    /// The used address, contains the real port if port 0 was specified.
    pub fn address(&self) -> SocketAddr {
        self.address
    }
}

impl Drop for TraceServer {
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.take() {
            // In contrast to the normal "drop" also possible inside of asynchronous code.
            runtime.shutdown_background();
        }
    }
}

async fn accept_clients(listener: tokio::net::TcpListener, context: Arc<Context>) {
    let connections = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    loop {
        let stream = match listener.accept().await {
            Ok((stream, _)) => stream,
            Err(err) => {
                warn!("Trace server: {}", err);
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let Ok(permit) = connections.clone().try_acquire_owned() else {
            warn!("Trace server: Too many connections");
            continue;
        };
        // Traces are small and shall be shown immediately.
        let _ = stream.set_nodelay(true);
        let context = context.clone();
        tokio::spawn(async move {
            if let Err(err) = serve_client(stream, &context).await {
                info!("Trace server: Connection ended: {}", err);
            }
            drop(permit);
        });
    }
}

async fn serve_client<S>(stream: S, context: &Context) -> Result<(), Error>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    #[allow(clippy::result_large_err)]
    let check_origin = |request: &Request, response: Response| {
        // Only browsers send the origin.
        match request.headers().get("origin") {
            Some(origin)
                if !context
                    .options
                    .allowed_origins
                    .iter()
                    .any(|allowed| origin == allowed.as_str()) =>
            {
                warn!("Trace server: Rejected origin {:?}", origin);
                let mut error = ErrorResponse::new(Some("Origin is not allowed".to_string()));
                *error.status_mut() = StatusCode::FORBIDDEN;
                Err(error)
            }
            _ => Ok(response),
        }
    };
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_REQUEST_SIZE))
        .max_frame_size(Some(MAX_REQUEST_SIZE));
    let handshake = accept_hdr_async_with_config(stream, check_origin, Some(config));
    let Ok(socket) = tokio::time::timeout(HANDSHAKE_TIMEOUT, handshake).await else {
        return Ok(());
    };
    let (mut sink, mut requests) = socket?.split();

    let mut changes = context.history.changes();
    let mut connection = TraceConnection::new(
        context.history.clone(),
        context.options.token.clone(),
        context.fsm_server.clone(),
    );
    sink.send(Message::text(connection.hello())).await?;
    loop {
        // Mark the changes as seen before the messages are read, so none can be missed.
        changes.borrow_and_update();
        if let Some(message) = connection.next_message() {
            sink.send(Message::text(message)).await?;
            // Without waiting, requests would be ignored as long as there are traces.
            match futures_util::FutureExt::now_or_never(requests.next()) {
                None => continue,
                Some(request) => {
                    if !answer(request, &mut connection, &mut sink).await? {
                        return Ok(());
                    }
                }
            }
            continue;
        }
        tokio::select! {
            request = requests.next() => {
                if !answer(request, &mut connection, &mut sink).await? {
                    return Ok(());
                }
            }
            changed = changes.changed() => {
                if changed.is_err() {
                    return Ok(());
                }
            }
        }
    }
}

/// Returns false if the connection was closed.
async fn answer<S>(
    request: Option<Result<Message, Error>>,
    connection: &mut TraceConnection,
    sink: &mut S,
) -> Result<bool, Error>
where
    S: SinkExt<Message, Error = Error> + Unpin,
{
    match request {
        None => Ok(false),
        Some(Err(Error::ConnectionClosed)) => Ok(false),
        Some(Err(err)) => Err(err),
        Some(Ok(Message::Text(text))) => {
            if let Some(response) = connection.handle(&text) {
                sink.send(Message::text(response)).await?;
            }
            Ok(true)
        }
        // Ping and close are answered by the library, but only sent with the next flush.
        Some(Ok(_)) => {
            sink.flush().await?;
            Ok(true)
        }
    }
}
