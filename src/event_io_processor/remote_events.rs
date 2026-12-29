//! Addresses and protocol to exchange events with sessions of other programs, see
//! doc/EventProtocol.md.\
//! Doesn't depend on the kind of transport and needs no threads.

// Browsers can't accept connections.
#![cfg_attr(target_arch = "wasm32", allow(dead_code))]

use std::collections::{BTreeMap, VecDeque};
use std::fmt::{Debug, Display, Formatter, Write};
#[cfg(not(target_arch = "wasm32"))]
use std::path::Path;
use std::sync::{Arc, Mutex, Weak};

use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::Sha256;

use crate::common::warn;
use crate::datamodel::{data_to_json, json_to_data, GlobalDataArc, SCXML_EVENT_PROCESSOR};
use crate::fsm::{is_platform_signal, Event, SessionId};
use crate::fsm_executor::ExecutorState;

/// Sent with the first message to detect other kinds of servers.
const PROTOCOL_NAME: &str = "scxml-events";

/// Changed if the protocol gets incompatible.
const PROTOCOL_VERSION: u32 = 1;

const TCP_SCHEME: &str = "ws://";
/// Scheme for domain sockets.
const UNIX_SCHEME: &str = "ws+unix://";

/// Separates the path of a domain socket from the path of the session.
const UNIX_PATH_END: &str = ":/";

/// Start of the path of all addresses that belong to exactly one session.
const SESSION_PATH: &str = "_scxml/";

const DEFAULT_PORT: u16 = 80;

pub(crate) const MAX_MESSAGE_SIZE: usize = 1024 * 1024;

/// Limits for events that are not confirmed by the receiver.
const MAX_UNCONFIRMED: usize = 1000;
const MAX_UNCONFIRMED_SIZE: usize = 16 * 1024 * 1024;

/// Maximal number of waiting answers if the other program doesn't read them.
const MAX_ANSWERS: usize = 10_000;

/// Receiver of an event inside a program.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RemoteTarget {
    /// Name of a package or a name that was set by the program.
    Name(String),
    Session {
        /// Random identification of the program.
        program: String,
        session: SessionId,
    },
}

impl RemoteTarget {
    fn parse(path: &str) -> Result<RemoteTarget, String> {
        let Some(session_path) = path.strip_prefix(SESSION_PATH) else {
            return if path.is_empty() {
                Err("The address contains no session or package".to_string())
            } else {
                Ok(RemoteTarget::Name(path.to_string()))
            };
        };
        session_path
            .split_once('/')
            .filter(|(program, _)| !program.is_empty())
            .and_then(|(program, session)| {
                Some(RemoteTarget::Session {
                    program: program.to_string(),
                    session: session.parse().ok()?,
                })
            })
            .ok_or_else(|| format!("Illegal session address '{}'", path))
    }
}

impl Display for RemoteTarget {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            RemoteTarget::Name(name) => f.write_str(name),
            RemoteTarget::Session { program, session } => {
                write!(f, "{}{}/{}", SESSION_PATH, program, session)
            }
        }
    }
}

/// The place where a program accepts connections.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RemoteServer {
    /// Host and port.
    Tcp(String),
    /// The absolute path of a domain socket, always with "/" as separator.
    Unix(String),
}

#[cfg(not(target_arch = "wasm32"))]
impl RemoteServer {
    pub fn unix(path: &Path) -> Result<RemoteServer, String> {
        let illegal = |reason: &str| format!("Illegal path '{}': {}", path.display(), reason);
        let absolute = std::path::absolute(path).map_err(|err| illegal(&err.to_string()))?;
        let text = absolute
            .to_str()
            .ok_or_else(|| illegal("only Unicode characters are supported"))?;
        Ok(RemoteServer::Unix(if cfg!(windows) {
            text.replace('\\', "/")
        } else {
            text.to_string()
        }))
    }
}

/// Shows the address without the path of the session.
impl Display for RemoteServer {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            RemoteServer::Tcp(server) => write!(f, "{}{}", TCP_SCHEME, server),
            RemoteServer::Unix(path) => {
                f.write_str(UNIX_SCHEME)?;
                if !path.starts_with('/') {
                    f.write_char('/')?;
                }
                for c in path.chars() {
                    if "%?#@".contains(c) || c.is_whitespace() {
                        let mut buffer = [0; 4];
                        for byte in c.encode_utf8(&mut buffer).bytes() {
                            write!(f, "%{:02X}", byte)?;
                        }
                    } else {
                        f.write_char(c)?;
                    }
                }
                f.write_char(':')
            }
        }
    }
}

/// Address of a session, e.g. "ws://127.0.0.1:5600/light" or "ws+unix:///run/fsm.sock:/light".
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RemoteAddress {
    /// None if the program accepts no connections, it can only be reached by a
    /// connection that it has opened itself.
    pub server: Option<RemoteServer>,
    pub target: RemoteTarget,
}

impl RemoteAddress {
    pub fn is_remote(target: &str) -> bool {
        strip_scheme(target, TCP_SCHEME)
            .or_else(|| strip_scheme(target, UNIX_SCHEME))
            .is_some()
    }

    /// The address of a session. Without a server, it can only be used by programs that are
    /// already connected.
    pub fn of_session(server: Option<&RemoteServer>, target: &RemoteTarget) -> String {
        match server {
            Some(server) => format!("{}/{}", server, target),
            None => format!("{}/{}", TCP_SCHEME, target),
        }
    }

    pub fn parse(address: &str) -> Result<RemoteAddress, String> {
        let illegal = |reason: &str| format!("Illegal address '{}': {}", address, reason);
        let unix_rest = strip_scheme(address, UNIX_SCHEME);
        let rest = unix_rest
            .or_else(|| strip_scheme(address, TCP_SCHEME))
            .ok_or_else(|| illegal("'ws://' or 'ws+unix://' is expected"))?;
        if rest.contains(['?', '#', '@']) || rest.contains(char::is_whitespace) {
            return Err(illegal("only host, port and path are supported"));
        }
        let decode =
            |path| decode_path(path).ok_or_else(|| illegal("the path has a wrong encoding"));
        let parse_target =
            |path| RemoteTarget::parse(&decode(path)?).map_err(|message| illegal(&message));
        if unix_rest.is_some() {
            // The path can contain a drive, so it's the last one.
            let (path, target) = rest
                .rsplit_once(UNIX_PATH_END)
                .ok_or_else(|| illegal("':/' is expected after the path of the socket"))?;
            let path = decode(path)?;
            if path.len() < 2 || !path.starts_with('/') {
                return Err(illegal("the path of the socket has to be absolute"));
            }
            let has_drive = path[1..].starts_with(|c: char| c.is_ascii_alphabetic())
                && path[2..].starts_with(":/");
            return Ok(RemoteAddress {
                server: Some(RemoteServer::Unix(if has_drive {
                    path[1..].to_string()
                } else {
                    path
                })),
                target: parse_target(target)?,
            });
        }
        let (server, path) = rest.split_once('/').unwrap_or((rest, ""));
        let target = parse_target(path)?;
        if server.is_empty() {
            return match target {
                RemoteTarget::Session { .. } => Ok(RemoteAddress {
                    server: None,
                    target,
                }),
                RemoteTarget::Name(_) => Err(illegal("the host is missing")),
            };
        }
        let server = normalize_server(server).ok_or_else(|| illegal("wrong host or port"))?;
        Ok(RemoteAddress {
            server: Some(RemoteServer::Tcp(server)),
            target,
        })
    }
}

fn strip_scheme<'a>(address: &'a str, scheme: &str) -> Option<&'a str> {
    let (start, rest) = address.split_at_checked(scheme.len())?;
    start.eq_ignore_ascii_case(scheme).then_some(rest)
}

/// Converts the host to lower case and adds the port if it is missing.
fn normalize_server(server: &str) -> Option<String> {
    let host_end = if server.starts_with('[') {
        // IPv6
        server.find(']')? + 1
    } else {
        server.find(':').unwrap_or(server.len())
    };
    let (host, port) = server.split_at(host_end);
    if host.is_empty() {
        return None;
    }
    let port = match port.strip_prefix(':') {
        Some(port) if port.bytes().all(|c| c.is_ascii_digit()) => port.parse::<u16>().ok()?,
        None if port.is_empty() => DEFAULT_PORT,
        _ => return None,
    };
    Some(format!("{}:{}", host.to_ascii_lowercase(), port))
}

/// Replaces "%XX".
fn decode_path(path: &str) -> Option<String> {
    let mut decoded = Vec::with_capacity(path.len());
    let mut bytes = path.bytes();
    while let Some(byte) = bytes.next() {
        decoded.push(if byte == b'%' {
            let mut digit = || char::from(bytes.next()?).to_digit(16);
            (digit()? * 16 + digit()?) as u8
        } else {
            byte
        });
    }
    String::from_utf8(decoded).ok()
}

/// Get random bytes as hexadecimal text.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn random_text(size: usize) -> Result<String, String> {
    let mut bytes = vec![0; size];
    getrandom::fill(&mut bytes).map_err(|err| format!("No random numbers available: {}", err))?;
    Ok(to_hex(&bytes))
}

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{:02x}", b)).collect()
}

fn from_hex(text: &str) -> Option<Vec<u8>> {
    let digits: Option<Vec<u32>> = text.chars().map(|c| c.to_digit(16)).collect();
    let digits = digits.filter(|d| d.len() % 2 == 0)?;
    Some(digits.chunks(2).map(|d| (d[0] * 16 + d[1]) as u8).collect())
}

/// The proof to know the token. The token itself is never sent.
fn create_proof(token: &str, challenge: &str, program: &str) -> Hmac<Sha256> {
    let mut proof =
        Hmac::<Sha256>::new_from_slice(token.as_bytes()).expect("Keys can have any length");
    for text in [PROTOCOL_NAME, "\n", challenge, "\n", program] {
        proof.update(text.as_bytes());
    }
    proof
}

/// An event as it is sent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RemoteEvent {
    /// The path of the address.
    target: String,
    /// The address of the sender.
    origin: String,
    name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    send_id: Option<String>,
    /// The content of "_event.data".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    data: Option<Value>,
}

impl RemoteEvent {
    pub fn new(target: &RemoteTarget, event: &Event) -> RemoteEvent {
        let data = match (&event.param_values, &event.content) {
            (Some(params), _) => Some(Value::Object(
                params
                    .iter()
                    .map(|p| (p.name.clone(), data_to_json(&p.value, true)))
                    .collect::<Map<String, Value>>(),
            )),
            (None, Some(content)) => Some(data_to_json(content, true)),
            (None, None) => None,
        };
        RemoteEvent {
            target: target.to_string(),
            origin: event.origin.clone().unwrap_or_default(),
            name: event.name.clone(),
            send_id: event.sendid.clone(),
            data,
        }
    }

    /// sender - The program that has sent the event.
    fn into_event(self, sender: &str) -> Result<(RemoteTarget, Event), String> {
        let target = RemoteTarget::parse(&self.target)?;
        if self.name.is_empty() || self.name.contains(char::is_whitespace) {
            return Err(format!("Illegal event name '{}'", self.name));
        }
        if is_platform_signal(&self.name) {
            return Err(format!("The event '{}' is reserved", self.name));
        }
        // Answers are sent to the origin, so it must not be the address of somebody else.
        match RemoteAddress::parse(&self.origin)?.target {
            RemoteTarget::Session { program, .. } if program == sender => {}
            _ => {
                return Err(format!(
                    "The origin '{}' doesn't belong to the sender",
                    self.origin
                ))
            }
        }
        let mut event = Event::new_simple(&self.name);
        event.sendid = self.send_id;
        event.origin = Some(self.origin);
        event.origin_type = Some(SCXML_EVENT_PROCESSOR.to_string());
        // Strings are never evaluated, as the content is no source code.
        event.content = self.data.map(|value| json_to_data(value, i64::MAX as u64));
        Ok((target, event))
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
enum Message {
    /// The first message, sent by the program that accepted the connection.
    Hello {
        protocol: String,
        version: u32,
        program: String,
        /// Set if a proof is needed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        challenge: Option<String>,
    },
    /// The answer of the program that opened the connection.
    Login {
        version: u32,
        program: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        proof: Option<String>,
    },
    /// The login was successful. Now both programs can send events.
    Welcome,
    Event {
        id: u64,
        #[serde(flatten)]
        event: RemoteEvent,
    },
    /// The event is in the queue of the session.
    Ok { id: u64 },
    Error {
        /// None if the connection can't be used anymore.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<u64>,
        message: String,
    },
}

impl Message {
    fn to_json(&self) -> String {
        serde_json::to_string(self).expect("Messages can always be converted")
    }
}

/// Is called if an event was possibly not delivered, with the reason.
pub(crate) type FailureHandler = Box<dyn FnOnce(&str) + Send>;

/// Result of a received message.
pub(crate) enum Received {
    Nothing,
    /// The event was sent to a local session, the result has to be passed to
    /// [answer](EventConnection::answer).
    Event {
        id: u64,
        target: RemoteTarget,
        event: Box<Event>,
    },
    /// The other program rejected an event. The handler needs other locks, so it must not be called
    /// as long as the connection is locked.
    Failed(FailureHandler, String),
}

pub(crate) enum SendFailure {
    /// The event was not sent, another connection can be used.
    Closed(FailureHandler),
    /// The event can't be sent by any connection.
    Rejected(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// This program accepted the connection.
    WaitForLogin,
    /// This program opened the connection.
    WaitForHello,
    WaitForWelcome,
    Open,
    /// Only the remaining answers are sent.
    Failed,
    Closed,
}

struct Unconfirmed {
    size: usize,
    on_failure: FailureHandler,
}

/// The connection to another program. Both programs can send events.
pub(crate) struct EventConnection {
    /// Identification of this program.
    program: String,
    /// The program that accepts the connection expects a proof for its token.
    token: Option<String>,
    challenge: Option<String>,
    phase: Phase,
    failure: Option<String>,
    peer: Option<String>,
    /// Messages with higher priority than events.
    answers: VecDeque<String>,
    /// Events that are not sent yet.
    events: VecDeque<String>,
    unconfirmed: BTreeMap<u64, Unconfirmed>,
    unconfirmed_size: usize,
    last_id: u64,
}

impl Debug for EventConnection {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EventConnection")
            .field("peer", &self.peer)
            .field("phase", &self.phase)
            .field("unconfirmed", &self.unconfirmed.len())
            .finish_non_exhaustive()
    }
}

impl EventConnection {
    fn new(program: String, token: Option<String>, phase: Phase) -> EventConnection {
        EventConnection {
            program,
            token,
            challenge: None,
            phase,
            failure: None,
            peer: None,
            answers: VecDeque::new(),
            events: VecDeque::new(),
            unconfirmed: BTreeMap::new(),
            unconfirmed_size: 0,
            last_id: 0,
        }
    }

    /// A connection that was opened by this program.
    pub fn opened(program: String, token: Option<String>) -> EventConnection {
        Self::new(program, token, Phase::WaitForHello)
    }

    /// A connection that was opened by the other program. Not possible in browsers.\
    /// token - If set, the other program needs to know it.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn accepted(program: String, token: Option<String>) -> Result<EventConnection, String> {
        let mut connection = Self::new(program, token, Phase::WaitForLogin);
        if connection.token.is_some() {
            connection.challenge = Some(random_text(32)?);
        }
        connection.answers.push_back(
            Message::Hello {
                protocol: PROTOCOL_NAME.to_string(),
                version: PROTOCOL_VERSION,
                program: connection.program.clone(),
                challenge: connection.challenge.clone(),
            }
            .to_json(),
        );
        Ok(connection)
    }

    /// Identification of the other program. None if it is not known yet or not known anymore.
    pub fn peer(&self) -> Option<&str> {
        self.peer.as_deref().filter(|_| self.is_open())
    }

    pub fn is_open(&self) -> bool {
        self.phase == Phase::Open
    }

    /// The reason if the connection has to be closed after the remaining messages are sent.
    pub fn failure(&self) -> Option<&str> {
        self.failure.as_deref()
    }

    pub fn is_closed(&self) -> bool {
        self.phase == Phase::Closed
    }

    /// The event that waits longest for its confirmation.
    pub fn oldest_unconfirmed(&self) -> Option<u64> {
        self.unconfirmed.keys().next().copied()
    }

    /// Returns true if events are not confirmed yet or if some answer is not sent yet.
    pub fn is_busy(&self) -> bool {
        !self.unconfirmed.is_empty() || !self.answers.is_empty()
    }

    /// Get the next message to send.
    pub fn next_message(&mut self) -> Option<String> {
        self.answers.pop_front().or_else(|| {
            if self.is_open() {
                self.events.pop_front()
            } else {
                None
            }
        })
    }

    /// Adds an event. If the connection is not open yet, it waits.
    pub fn send(
        &mut self,
        event: &RemoteEvent,
        on_failure: FailureHandler,
    ) -> Result<(), SendFailure> {
        if matches!(self.phase, Phase::Failed | Phase::Closed) {
            return Err(SendFailure::Closed(on_failure));
        }
        let id = self.last_id + 1;
        let message = Message::Event {
            id,
            event: event.clone(),
        }
        .to_json();
        let size = message.len();
        if size > MAX_MESSAGE_SIZE {
            return Err(SendFailure::Rejected(format!(
                "The event is too large ({} bytes, maximum is {})",
                size, MAX_MESSAGE_SIZE
            )));
        }
        if self.unconfirmed.len() >= MAX_UNCONFIRMED
            || self.unconfirmed_size + size > MAX_UNCONFIRMED_SIZE
        {
            return Err(SendFailure::Rejected(
                "Too many events are not confirmed yet".to_string(),
            ));
        }
        self.last_id = id;
        self.unconfirmed_size += size;
        self.unconfirmed
            .insert(id, Unconfirmed { size, on_failure });
        self.events.push_back(message);
        Ok(())
    }

    /// Handles a message of the other program.\
    /// An error means that the connection can't be used anymore.
    pub fn receive(&mut self, message: &str) -> Result<Received, String> {
        let message: Message =
            serde_json::from_str(message).map_err(|err| format!("Illegal message: {}", err))?;
        match (self.phase, message) {
            (_, Message::Error { id: None, message }) => Err(message),
            (
                Phase::WaitForHello,
                Message::Hello {
                    protocol,
                    version,
                    program,
                    challenge,
                },
            ) => {
                if protocol != PROTOCOL_NAME {
                    return Err(format!("Unknown protocol '{}'", protocol));
                }
                check_version(version)?;
                let proof = match (challenge, &self.token) {
                    (None, _) => None,
                    (Some(_), None) => return Err("The program needs a token".to_string()),
                    (Some(challenge), Some(token)) => {
                        let proof = create_proof(token, &challenge, &self.program);
                        Some(to_hex(&proof.finalize().into_bytes()))
                    }
                };
                self.peer = Some(program);
                self.phase = Phase::WaitForWelcome;
                self.answers.push_back(
                    Message::Login {
                        version: PROTOCOL_VERSION,
                        program: self.program.clone(),
                        proof,
                    }
                    .to_json(),
                );
                Ok(Received::Nothing)
            }
            (
                Phase::WaitForLogin,
                Message::Login {
                    version,
                    program,
                    proof,
                },
            ) => {
                check_version(version)?;
                if program.is_empty() || !program.bytes().all(|c| c.is_ascii_alphanumeric()) {
                    return Err("Illegal identification of the program".to_string());
                }
                if let (Some(token), Some(challenge)) = (&self.token, &self.challenge) {
                    let proof = proof.and_then(|p| from_hex(&p)).unwrap_or_default();
                    create_proof(token, challenge, &program)
                        .verify_slice(&proof)
                        .map_err(|_| "Wrong token".to_string())?;
                }
                self.peer = Some(program);
                self.phase = Phase::Open;
                self.answers.push_back(Message::Welcome.to_json());
                Ok(Received::Nothing)
            }
            (Phase::WaitForWelcome, Message::Welcome) => {
                self.phase = Phase::Open;
                Ok(Received::Nothing)
            }
            (Phase::Open, Message::Event { id, event }) => {
                if self.answers.len() >= MAX_ANSWERS {
                    return Err("The confirmations are not read".to_string());
                }
                match event.into_event(self.peer.as_deref().unwrap_or_default()) {
                    Ok((target, event)) => Ok(Received::Event {
                        id,
                        target,
                        event: Box::new(event),
                    }),
                    Err(message) => {
                        self.answer(id, Err(message));
                        Ok(Received::Nothing)
                    }
                }
            }
            (Phase::Open, Message::Ok { id }) => {
                self.remove_unconfirmed(id);
                Ok(Received::Nothing)
            }
            (
                Phase::Open,
                Message::Error {
                    id: Some(id),
                    message,
                },
            ) => Ok(match self.remove_unconfirmed(id) {
                None => Received::Nothing,
                Some(on_failure) => Received::Failed(on_failure, message),
            }),
            (phase, _) => Err(format!("Unexpected message in phase {:?}", phase)),
        }
    }

    fn remove_unconfirmed(&mut self, id: u64) -> Option<FailureHandler> {
        let unconfirmed = self.unconfirmed.remove(&id)?;
        self.unconfirmed_size -= unconfirmed.size;
        Some(unconfirmed.on_failure)
    }

    /// Tells the other program whether a session got the event.
    pub fn answer(&mut self, id: u64, result: Result<(), String>) {
        let answer = match result {
            Ok(()) => Message::Ok { id },
            Err(message) => Message::Error {
                id: Some(id),
                message,
            },
        };
        self.answers.push_back(answer.to_json());
    }

    /// Informs the other program that the connection can't be used anymore.
    pub fn fail(&mut self, message: &str) {
        if !self.is_closed() {
            self.phase = Phase::Failed;
            self.failure = Some(message.to_string());
            self.answers.push_back(
                Message::Error {
                    id: None,
                    message: message.to_string(),
                }
                .to_json(),
            );
        }
    }

    /// Has to be called at the end of the connection.\
    /// Returns the handlers of all events that are not confirmed.
    pub fn close(&mut self) -> Vec<FailureHandler> {
        self.phase = Phase::Closed;
        self.answers.clear();
        self.events.clear();
        self.unconfirmed_size = 0;
        std::mem::take(&mut self.unconfirmed)
            .into_values()
            .map(|unconfirmed| unconfirmed.on_failure)
            .collect()
    }
}

pub(crate) type ServerCheck<'a> = dyn Fn(&RemoteServer) -> Result<(), String> + 'a;

/// Exchanges events with other programs.
pub(crate) trait RemoteEndpoint: Debug + Send + Sync {
    /// The address of a session for other programs.
    fn location(&self, session: SessionId) -> String;

    /// Returns true if the address belongs to this program.
    fn is_local(&self, address: &RemoteAddress) -> bool;

    /// Sends an event to another program. This never waits for the other program.\
    /// global - Belongs to the sending session. It gets "error.communication" if the event was
    /// possibly not delivered. The data is possibly locked, so it must not be used here.\
    /// check_server - Returns an error if the server must not be contacted. Not used for connected
    /// programs that are addressed by their identification, so answers are always possible.\
    /// Returns an error if the event can't be sent.
    fn send(
        &self,
        address: &RemoteAddress,
        event: &Event,
        global: &GlobalDataArc,
        check_server: &ServerCheck,
    ) -> Result<(), String>;

    /// Closes all connections.
    fn shutdown(&self);
}

/// Creates the handler for an event that was possibly not delivered. The session gets
/// "error.communication".
pub(crate) fn create_failure_handler(event: &Event, global: &GlobalDataArc) -> FailureHandler {
    let global = Arc::downgrade(global);
    let name = event.name.clone();
    let error = Event::error_communication(event);
    Box::new(move |message| {
        warn!("Event '{}' was possibly not delivered: {}", name, message);
        // Otherwise the session has ended.
        if let Some(global) = global.upgrade() {
            // The session possibly had a panic.
            let mut global = global.lock().unwrap_or_else(|e| e.into_inner());
            global.enqueue_internal(error);
            global.wake_up();
        }
    })
}

/// Adds a received event to the queue of the session.\
/// own_program - Identification of this program.
pub(crate) fn deliver_event(
    executor: &Weak<Mutex<ExecutorState>>,
    own_program: &str,
    target: &RemoteTarget,
    event: Box<Event>,
) -> Result<(), String> {
    let executor = executor.upgrade().ok_or("The program ends")?;
    let sender = {
        let state = executor.lock().unwrap_or_else(|e| e.into_inner());
        let session = match target {
            RemoteTarget::Name(name) => state.session_by_name(name)?,
            RemoteTarget::Session { program, session } if program == own_program => *session,
            RemoteTarget::Session { .. } => {
                return Err("The program was started again, the session is gone".to_string())
            }
        };
        state
            .sessions
            .get(&session)
            .map(|session| session.sender.clone())
    };
    sender
        .and_then(|sender| sender.send(event).ok())
        .ok_or_else(|| format!("The session '{}' doesn't exist", target))
}

fn check_version(version: u32) -> Result<(), String> {
    if version == PROTOCOL_VERSION {
        Ok(())
    } else {
        Err(format!(
            "Version {} of the protocol is not supported, {} is expected",
            version, PROTOCOL_VERSION
        ))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use serde_json::json;

    use super::*;
    use crate::datamodel::Data;
    use crate::fsm::ParamPair;

    #[test]
    fn addresses_are_parsed() {
        let name = |name: &str| RemoteTarget::Name(name.to_string());
        for (address, server, target) in [
            ("ws://127.0.0.1:5600/light", "127.0.0.1:5600", name("light")),
            ("WS://LocalHost/light", "localhost:80", name("light")),
            ("ws://[::1]:5600/a/b", "[::1]:5600", name("a/b")),
            ("ws://[::1]/a", "[::1]:80", name("a")),
            ("ws://h:1/gr%C3%B6%C3%9Fe%201", "h:1", name("größe 1")),
            ("ws://h:1/größe", "h:1", name("größe")),
            (
                "ws://h:1/_scxml/k7/12",
                "h:1",
                RemoteTarget::Session {
                    program: "k7".to_string(),
                    session: 12,
                },
            ),
        ] {
            let server = Some(RemoteServer::Tcp(server.to_string()));
            let expected = Ok(RemoteAddress { server, target });
            assert_eq!(RemoteAddress::parse(address), expected, "{}", address);
        }
        let address = RemoteAddress::parse("ws:///_scxml/k7/12").unwrap();
        assert_eq!(address.server, None);
        assert_eq!(address.target.to_string(), "_scxml/k7/12");

        for (address, path, target) in [
            ("ws+unix:///run/fsm.sock:/light", "/run/fsm.sock", "light"),
            ("WS+Unix:///C:/a%20b/x:/li%3A/ght", "C:/a b/x", "li:/ght"),
            ("ws+unix:///x:/_scxml/k7/12", "/x", "_scxml/k7/12"),
        ] {
            assert!(RemoteAddress::is_remote(address));
            let parsed = RemoteAddress::parse(address).unwrap();
            assert_eq!(parsed.server, Some(RemoteServer::Unix(path.to_string())));
            assert_eq!(parsed.target.to_string(), target);
        }
        let path = std::env::temp_dir().join("a 1%#?@ö.sock");
        let server = RemoteServer::unix(&path).unwrap();
        let session = RemoteTarget::parse("_scxml/k7/12").unwrap();
        let text = RemoteAddress::of_session(Some(&server), &session);
        let parsed = RemoteAddress::parse(&text).unwrap();
        assert_eq!((parsed.server, parsed.target), (Some(server), session));

        for address in [
            "ws://",
            "ws://h",
            "ws://h/",
            "ws:///light",
            "ws://:80/light",
            "ws://h:x/light",
            "ws://h:/light",
            "ws://h:+1/light",
            "ws://h:99999/light",
            "ws://[::1/light",
            "ws://[::1]x/light",
            "ws://user@h/light",
            "ws://h/light?x=1",
            "ws://h/li ght",
            "ws://h/light%2",
            "ws://h/light%zz",
            "ws://h/%ff",
            "ws://h/_scxml/12",
            "ws://h/_scxml//12",
            "ws://h/_scxml/k7/x",
            "wss://h/light",
            "ws+unix:///run/fsm.sock",
            "ws+unix:///run/fsm.sock:/",
            "ws+unix://run/fsm.sock:/light",
            "ws+unix://:/light",
            "ws+unix:///:/light",
            "ws+unix:///a b:/light",
            "ws+unix:///a%2:/light",
        ] {
            assert!(RemoteAddress::parse(address).is_err(), "{}", address);
        }
        assert!(!RemoteAddress::is_remote("wß://h"));
    }

    /// Exchanges messages until there are none left. Returns the received events.
    fn exchange(a: &mut EventConnection, b: &mut EventConnection) -> Result<Vec<Event>, String> {
        let mut events = Vec::new();
        loop {
            let mut is_idle = true;
            for from_a in [true, false] {
                let (from, to) = if from_a {
                    (&mut *a, &mut *b)
                } else {
                    (&mut *b, &mut *a)
                };
                while let Some(message) = from.next_message() {
                    is_idle = false;
                    match to.receive(&message)? {
                        Received::Nothing => {}
                        Received::Event { id, target, event } => {
                            let result = if target.to_string() == "light" {
                                events.push(*event);
                                Ok(())
                            } else {
                                Err("unknown".to_string())
                            };
                            to.answer(id, result);
                        }
                        Received::Failed(on_failure, message) => on_failure(&message),
                    }
                }
            }
            if is_idle {
                return Ok(events);
            }
        }
    }

    fn pair(token_a: Option<&str>, token_b: Option<&str>) -> (EventConnection, EventConnection) {
        let token = |t: Option<&str>| t.map(str::to_string);
        (
            EventConnection::opened("a1".to_string(), token(token_a)),
            EventConnection::accepted("b1".to_string(), token(token_b)).unwrap(),
        )
    }

    fn event(name: &str, target: &str, program: &str) -> RemoteEvent {
        let mut event = Event::new_simple(name);
        event.origin = Some(format!("ws:///_scxml/{}/7", program));
        RemoteEvent::new(&RemoteTarget::parse(target).unwrap(), &event)
    }

    #[test]
    fn numbers_are_not_changed() {
        for number in [
            0.1 + 0.2,
            9007199254740991.0,
            1.7976931348623157e308,
            5e-324,
            -123456.789e-30,
        ] {
            let mut sent = Event::new_simple("e");
            sent.origin = Some("ws:///_scxml/a1/7".to_string());
            sent.content = Some(Data::Double(number));
            let event = RemoteEvent::new(&RemoteTarget::Name("x".to_string()), &sent);
            let text = Message::Event { id: 1, event }.to_json();
            let Ok(Message::Event { event, .. }) = serde_json::from_str(&text) else {
                panic!("{}", text);
            };
            let (_, received) = event.into_event("a1").unwrap();
            assert_eq!(received.content, sent.content, "{}", text);
        }
    }

    type Failures = Arc<Mutex<Vec<String>>>;

    fn handler(failures: &Failures, name: &str) -> FailureHandler {
        let (failures, name) = (failures.clone(), name.to_string());
        Box::new(move |message| {
            let text = format!("{}: {}", name, message);
            failures.lock().unwrap().push(text)
        })
    }

    fn send(
        connection: &mut EventConnection,
        event: &RemoteEvent,
        failures: &Failures,
    ) -> Result<(), String> {
        match connection.send(event, handler(failures, &event.name)) {
            Ok(()) => Ok(()),
            Err(SendFailure::Closed(_)) => Err("closed".to_string()),
            Err(SendFailure::Rejected(message)) => Err(message),
        }
    }

    #[test]
    fn events_are_sent_in_both_directions() {
        let failures = Failures::default();
        let (mut a, mut b) = pair(None, None);
        // Before the connection is open.
        send(&mut a, &event("e1", "light", "a1"), &failures).unwrap();
        send(&mut a, &event("e2", "other", "a1"), &failures).unwrap();
        send(&mut a, &event("e3", "light", "a1"), &failures).unwrap();
        let events = exchange(&mut a, &mut b).unwrap();
        let names: Vec<&str> = events.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["e1", "e3"]);
        assert_eq!(events[0].origin.as_deref(), Some("ws:///_scxml/a1/7"));
        assert_eq!(*failures.lock().unwrap(), ["e2: unknown"]);
        assert_eq!((a.peer(), b.peer()), (Some("b1"), Some("a1")));

        send(&mut b, &event("e4", "light", "b1"), &failures).unwrap();
        assert_eq!(exchange(&mut a, &mut b).unwrap()[0].name, "e4");
        assert_eq!(
            (a.oldest_unconfirmed(), b.oldest_unconfirmed()),
            (None, None)
        );
        assert_eq!((a.unconfirmed_size, b.unconfirmed_size), (0, 0));
    }

    #[test]
    fn data_is_kept_and_never_evaluated() {
        let mut event = Event::new_simple("e");
        event.sendid = Some("s1".to_string());
        event.origin = Some("ws:///_scxml/a1/7".to_string());
        event.content = Some(Data::String("1+1".to_string()));
        let target = RemoteTarget::Name("light".to_string());
        let (_, received) = RemoteEvent::new(&target, &event).into_event("a1").unwrap();
        assert_eq!(received.sendid, event.sendid);
        assert_eq!(received.content, event.content);
        assert_eq!(received.origin_type.as_deref(), Some(SCXML_EVENT_PROCESSOR));

        event.param_values = Some(vec![
            ParamPair::new("n", &Data::Integer(i64::MAX)),
            ParamPair::new("t", &Data::String("x".to_string())),
        ]);
        let json = serde_json::to_value(RemoteEvent::new(&target, &event)).unwrap();
        assert_eq!(
            json,
            json!({"target": "light", "origin": "ws:///_scxml/a1/7", "name": "e", "sendId": "s1",
                "data": {"n": i64::MAX, "t": "x"}})
        );
    }

    #[test]
    fn illegal_events_are_rejected() {
        let failures = Failures::default();
        let (mut a, mut b) = pair(None, None);
        for (name, program) in [
            ("error.platform.cancel", "a1"),
            ("error.platform.wakeup", "a1"),
            ("a b", "a1"),
            ("", "a1"),
            // The address of another program.
            ("e", "c1"),
        ] {
            send(&mut a, &event(name, "light", program), &failures).unwrap();
        }
        assert!(exchange(&mut a, &mut b).unwrap().is_empty());
        assert_eq!(failures.lock().unwrap().len(), 5);
        assert!(a.is_open() && b.is_open());
    }

    #[test]
    fn token_is_checked_but_never_sent() {
        for (token_a, token_b, expected) in [
            (Some("secret"), Some("secret"), Ok(())),
            (Some("secret"), None, Ok(())),
            (Some("other"), Some("secret"), Err("Wrong token")),
            (None, Some("secret"), Err("The program needs a token")),
        ] {
            let (mut a, mut b) = pair(token_a, token_b);
            let result = exchange(&mut a, &mut b).map(|_| ());
            assert_eq!(result, expected.map_err(str::to_string));
            assert_eq!(b.is_open(), result.is_ok());
        }

        let (mut a, mut b) = pair(Some("secret"), Some("secret"));
        a.receive(&b.next_message().unwrap()).unwrap();
        let login = a.next_message().unwrap();
        assert!(!login.contains("secret"));
        // The proof is only valid for a single connection and for a single program.
        let (_, mut other) = pair(None, Some("secret"));
        assert!(other.receive(&login).is_err());
        assert!(b.receive(&login.replace("a1", "c1")).is_err());
    }

    /// The same values are used by other implementations.
    #[test]
    fn proof_has_the_documented_value() {
        let proof = create_proof("secret", "00ff", "a1");
        assert_eq!(
            to_hex(&proof.finalize().into_bytes()),
            "b217bad0d6aa3153ccc9c4792061892579ef80d6e8bca88c3e2c7cb528328dab"
        );
    }

    #[test]
    fn nothing_is_accepted_without_login() {
        let failures = Failures::default();
        let (_, mut b) = pair(None, Some("secret"));
        let event = Message::Event {
            id: 1,
            event: event("e", "light", "a1"),
        };
        assert!(b.receive(&event.to_json()).is_err());
        assert_eq!(b.peer(), None);

        // The trace server uses another protocol.
        let (mut a, _) = pair(None, None);
        send(&mut a, &self::event("e", "light", "a1"), &failures).unwrap();
        assert!(a
            .receive(r#"{"type":"hello","protocol":1,"program":"ruFsm","version":"1"}"#)
            .is_err());
        assert_eq!(a.next_message(), None);
    }

    #[test]
    fn unconfirmed_events_are_limited_and_fail_at_the_end() {
        let failures = Failures::default();
        let (mut a, _) = pair(None, None);
        let event = event("e", "light", "a1");
        for _ in 0..MAX_UNCONFIRMED {
            send(&mut a, &event, &failures).unwrap();
        }
        assert!(send(&mut a, &event, &failures).is_err());
        for on_failure in a.close() {
            on_failure("closed");
        }
        assert_eq!(failures.lock().unwrap().len(), MAX_UNCONFIRMED);
        assert_eq!(send(&mut a, &event, &failures), Err("closed".to_string()));

        let (mut a, _) = pair(None, None);
        let mut large = event.clone();
        large.data = Some(Value::from("x".repeat(MAX_MESSAGE_SIZE)));
        assert!(send(&mut a, &large, &failures).is_err());
        large.data = Some(Value::from("x".repeat(MAX_MESSAGE_SIZE - 1000)));
        let sent = (0..100)
            .take_while(|_| send(&mut a, &large, &failures).is_ok())
            .count();
        assert_eq!(sent, 16);
    }
}
