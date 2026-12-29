//! Connections to other programs for hosts that open the sockets themselves, e.g. web pages. Doesn't
//! depend on the kind of transport and needs no threads. See doc/EventProtocol.md.

use std::collections::VecDeque;
use std::fmt::{Debug, Formatter};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;

use crate::common::{info, monotonic_time};
use crate::datamodel::GlobalDataArc;
use crate::event_io_processor::remote_events::{
    create_failure_handler, deliver_event, EventConnection, FailureHandler, Received,
    RemoteAddress, RemoteEndpoint, RemoteEvent, RemoteServer, RemoteTarget, SendFailure,
    ServerCheck,
};
use crate::fsm::{Event, SessionId};
use crate::fsm_executor::{ExecutorState, ExecutorStateArc};

pub type ConnectionId = u32;

const MAX_CONNECTIONS: usize = 100;

#[derive(Debug, Clone)]
pub struct HostConnectionOptions {
    /// Random identification of this program, only letters and digits. It has to be a new one for
    /// each program start, as the ids of the sessions start again.
    pub program: String,
    /// Used for programs that need a token.
    pub token: Option<String>,
    /// Maximal time to connect to another program and to wait for a confirmation.
    pub timeout: Duration,
}

impl HostConnectionOptions {
    pub fn new(program: &str) -> HostConnectionOptions {
        HostConnectionOptions {
            program: program.to_string(),
            token: None,
            timeout: Duration::from_secs(10),
        }
    }
}

/// Something the host has to do with its sockets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectionRequest {
    /// Open a WebSocket. The other program sends the first message.
    Open { id: ConnectionId, url: String },
    /// Send a text message.
    Send { id: ConnectionId, message: String },
    /// Close the socket after all messages are sent. The id is not used anymore.
    Close { id: ConnectionId },
}

struct Connection {
    id: ConnectionId,
    server: RemoteServer,
    protocol: EventConnection,
    /// The event that waits for its confirmation. None as long as the connection is not open.
    awaited: Option<u64>,
    /// The time when the current waiting ends.
    end: Duration,
}

struct State {
    connections: Vec<Connection>,
    requests: VecDeque<ConnectionRequest>,
    last_id: ConnectionId,
    is_shut_down: bool,
}

/// Exchanges events with the sessions of other programs, see
/// [use_host_connections](crate::fsm_executor::FsmExecutor::use_host_connections).\
/// Other programs can't connect to this one, but they can answer and also send events to all sessions
/// whose address they know.\
/// The host executes all [requests](HostConnections::next_request) after each call of
/// [HostLoop::run](crate::host_loop::HostLoop::run) and reports what its sockets receive. The loop has
/// to be called again after that.
pub struct HostConnections {
    options: HostConnectionOptions,
    executor: Weak<Mutex<ExecutorState>>,
    /// No other lock must be requested while this one is held.
    state: Mutex<State>,
}

impl Debug for HostConnections {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostConnections").finish_non_exhaustive()
    }
}

impl State {
    /// Moves all messages of a connection to the requests.
    fn collect_messages(&mut self, index: usize) {
        let connection = &mut self.connections[index];
        while let Some(message) = connection.protocol.next_message() {
            self.requests.push_back(ConnectionRequest::Send {
                id: connection.id,
                message,
            });
        }
    }

    fn index_of(&self, id: ConnectionId) -> Option<usize> {
        self.connections.iter().position(|c| c.id == id)
    }

    /// Returns the handlers of all events that are possibly lost.
    fn remove(&mut self, index: usize) -> Vec<FailureHandler> {
        let mut connection = self.connections.remove(index);
        self.requests
            .push_back(ConnectionRequest::Close { id: connection.id });
        connection.protocol.close()
    }
}

/// The state must not be locked, as the handlers need the sessions.
fn report_failure(handlers: Vec<FailureHandler>, reason: &str) {
    info!("Connection for events ended: {}", reason);
    for handler in handlers {
        handler(reason);
    }
}

impl HostConnections {
    pub(crate) fn new(
        options: HostConnectionOptions,
        executor: &ExecutorStateArc,
    ) -> Result<HostConnections, String> {
        if options.program.is_empty() || !options.program.bytes().all(|c| c.is_ascii_alphanumeric())
        {
            return Err("The identification of the program needs letters or digits".to_string());
        }
        Ok(HostConnections {
            options,
            executor: Arc::downgrade(&executor.arc),
            state: Mutex::new(State {
                connections: Vec::new(),
                requests: VecDeque::new(),
                last_id: 0,
                is_shut_down: false,
            }),
        })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    /// Get the next request. The order has to be kept.
    pub fn next_request(&self) -> Option<ConnectionRequest> {
        self.state().requests.pop_front()
    }

    /// Has to be called for each text message a socket receives.
    pub fn on_message(&self, id: ConnectionId, message: &str) {
        let received = {
            let mut state = self.state();
            let Some(index) = state.index_of(id) else {
                return;
            };
            let received = state.connections[index].protocol.receive(message);
            if let Err(reason) = received {
                state.connections[index].protocol.fail(&reason);
                state.collect_messages(index);
                let handlers = state.remove(index);
                drop(state);
                report_failure(handlers, &reason);
                return;
            }
            state.collect_messages(index);
            received
        };
        match received {
            Ok(Received::Event {
                id: event_id,
                target,
                event,
            }) => {
                let result = deliver_event(&self.executor, &self.options.program, &target, event);
                let mut state = self.state();
                if let Some(index) = state.index_of(id) {
                    state.connections[index].protocol.answer(event_id, result);
                    state.collect_messages(index);
                }
            }
            Ok(Received::Failed(handler, message)) => handler(&message),
            _ => {}
        }
    }

    /// Has to be called if a socket was closed or couldn't be opened.
    pub fn on_closed(&self, id: ConnectionId, reason: &str) {
        let handlers = {
            let mut state = self.state();
            let Some(index) = state.index_of(id) else {
                return;
            };
            state.remove(index)
        };
        report_failure(handlers, reason);
    }

    /// Ends connections that don't answer in time. Returns the time until the next check is needed.
    pub fn check_timeouts(&self) -> Option<Duration> {
        let now = monotonic_time();
        let mut lost = Vec::new();
        let next = {
            let mut state = self.state();
            let mut index = 0;
            let mut next: Option<Duration> = None;
            while let Some(connection) = state.connections.get_mut(index) {
                let is_open = connection.protocol.is_open();
                let awaited = connection.protocol.oldest_unconfirmed().filter(|_| is_open);
                if awaited != connection.awaited {
                    connection.awaited = awaited;
                    connection.end = now.saturating_add(self.options.timeout);
                }
                if !is_open || awaited.is_some() {
                    if connection.end <= now {
                        lost.append(&mut state.remove(index));
                        continue;
                    }
                    next = Some(next.map_or(connection.end, |n| n.min(connection.end)));
                }
                index += 1;
            }
            next
        };
        if !lost.is_empty() {
            report_failure(lost, "Timeout");
        }
        next.map(|time| time.saturating_sub(now))
    }

    /// Get the index of the connection to use for an address, a new one is opened if needed.
    fn get_connection(
        &self,
        state: &mut State,
        address: &RemoteAddress,
        check_server: &ServerCheck,
    ) -> Result<usize, String> {
        if state.is_shut_down {
            return Err("The program ends".to_string());
        }
        if let RemoteTarget::Session { program, .. } = &address.target {
            let mut connections = state.connections.iter();
            if let Some(index) = connections.position(|c| c.protocol.peer() == Some(program)) {
                return Ok(index);
            }
        }
        let server = address
            .server
            .as_ref()
            .ok_or("The program is not connected anymore")?;
        check_server(server)?;
        if let Some(index) = state.connections.iter().position(|c| c.server == *server) {
            return Ok(index);
        }
        if matches!(server, RemoteServer::Unix(_)) {
            return Err("Domain sockets are not supported".to_string());
        }
        if state.connections.len() >= MAX_CONNECTIONS {
            return Err("Too many connections".to_string());
        }
        state.last_id += 1;
        let id = state.last_id;
        let url = format!("{}/", server);
        state
            .requests
            .push_back(ConnectionRequest::Open { id, url });
        state.connections.push(Connection {
            id,
            server: server.clone(),
            protocol: EventConnection::opened(
                self.options.program.clone(),
                self.options.token.clone(),
            ),
            awaited: None,
            end: monotonic_time().saturating_add(self.options.timeout),
        });
        Ok(state.connections.len() - 1)
    }
}

impl RemoteEndpoint for HostConnections {
    fn location(&self, session: SessionId) -> String {
        let target = RemoteTarget::Session {
            program: self.options.program.clone(),
            session,
        };
        RemoteAddress::of_session(None, &target)
    }

    fn is_local(&self, address: &RemoteAddress) -> bool {
        matches!(&address.target,
            RemoteTarget::Session { program, .. } if *program == self.options.program)
    }

    fn send(
        &self,
        address: &RemoteAddress,
        event: &Event,
        global: &GlobalDataArc,
        check_server: &ServerCheck,
    ) -> Result<(), String> {
        let remote_event = RemoteEvent::new(&address.target, event);
        let on_failure = create_failure_handler(event, global);
        let mut state = self.state();
        let index = self.get_connection(&mut state, address, check_server)?;
        // Ended connections are removed immediately, so there is always an usable one.
        match state.connections[index]
            .protocol
            .send(&remote_event, on_failure)
        {
            Ok(()) => {
                state.collect_messages(index);
                Ok(())
            }
            Err(SendFailure::Rejected(message)) => Err(message),
            Err(SendFailure::Closed(_)) => Err("The connection was closed".to_string()),
        }
    }

    fn shutdown(&self) {
        let mut state = self.state();
        state.is_shut_down = true;
        while !state.connections.is_empty() {
            state.remove(0);
        }
    }
}
