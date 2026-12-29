//! The protocol to monitor and control sessions, see doc/TraceProtocol.md.\
//! Doesn't depend on the kind of transport and needs no threads.

use std::collections::{BTreeMap, VecDeque};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::thread;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::datamodel::{data_to_json, json_to_data, DataArc};
use crate::fsm::{Event, ParamPair, SessionId};
use crate::fsm_executor::RunId;
use crate::fsm_server::{FsmServer, PackageInfo, RunInfo};
use crate::source_file::FsmPackage;
use crate::tracer::fsm_model::FsmModel;
use crate::tracer::trace_records::{SessionStatus, TraceHistory, TraceRecord};

/// Changed if the protocol gets incompatible.
pub const TRACE_PROTOCOL_VERSION: u32 = 1;

/// Maximal number of traces in a single message.
const MAX_TRACES_PER_MESSAGE: usize = 500;

#[derive(Deserialize)]
struct Request {
    /// Returned with the response.
    #[serde(default)]
    id: Option<u64>,
    #[serde(flatten)]
    content: RequestContent,
}

#[derive(Deserialize)]
#[serde(tag = "request", rename_all = "camelCase")]
enum RequestContent {
    Login {
        token: String,
    },
    Snapshot,
    Model {
        session: SessionId,
    },
    Subscribe {
        /// The traces after this sequence number are sent.
        #[serde(default)]
        after: u64,
    },
    Unsubscribe,
    SendEvent {
        session: SessionId,
        event: String,
        /// The content of "_event.data".
        #[serde(default)]
        data: Option<Value>,
    },
    CancelSession {
        session: SessionId,
    },
    PauseSession {
        session: SessionId,
    },
    ResumeSession {
        session: SessionId,
    },
    /// Handles one event of a paused session.
    StepSession {
        session: SessionId,
    },
    Evaluate {
        session: SessionId,
        expression: String,
    },
    /// Adds a new version of a package.
    Upload {
        package: String,
        /// Name of the file with the FSM to start.
        main: String,
        /// Content of all files by name.
        files: BTreeMap<String, String>,
    },
    Packages,
    Runs,
    Start {
        /// Name of the started session, used in addresses.
        #[serde(default)]
        name: Option<String>,
        package: String,
        /// The newest version if missing.
        #[serde(default)]
        version: Option<u32>,
        /// Initial values for the top-level data.
        #[serde(default)]
        data: Map<String, Value>,
    },
    Stop {
        run: RunId,
    },
    /// Stops a run and starts the same package again.
    Restart {
        run: RunId,
        #[serde(default)]
        version: Option<u32>,
        #[serde(default)]
        data: Map<String, Value>,
    },
}

impl RequestContent {
    /// True if the [FsmServer] is needed.
    fn is_server_request(&self) -> bool {
        matches!(
            self,
            RequestContent::Upload { .. }
                | RequestContent::Packages
                | RequestContent::Runs
                | RequestContent::Start { .. }
                | RequestContent::Stop { .. }
                | RequestContent::Restart { .. }
        )
    }
}

/// Used to answer requests that are not valid.
#[derive(Deserialize)]
struct RequestId {
    id: Option<u64>,
}

#[derive(Serialize)]
struct Message<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<u64>,
    #[serde(flatten)]
    content: MessageContent<'a>,
}

#[derive(Serialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
enum MessageContent<'a> {
    Hello {
        protocol: u32,
        program: &'a str,
        version: &'a str,
        login_required: bool,
        /// True if packages can be uploaded and started.
        fsm_server: bool,
    },
    Ok,
    Error {
        message: String,
        /// All errors of an uploaded package.
        #[serde(skip_serializing_if = "Vec::is_empty")]
        errors: Vec<String>,
    },
    Uploaded {
        package: String,
        version: u32,
    },
    Packages {
        packages: Vec<PackageInfo>,
    },
    Runs {
        runs: Vec<RunInfo>,
    },
    /// Response to a start or restart.
    Run(RunInfo),
    Snapshot {
        /// The last trace that is considered.
        sequence: u64,
        sessions: Vec<SessionStatus>,
    },
    Model {
        session: SessionId,
        model: &'a FsmModel,
    },
    /// Result of an evaluation.
    Result {
        value: Value,
    },
    Traces {
        /// True if older traces were removed before they could be sent.
        lost: bool,
        records: Vec<&'a TraceRecord>,
    },
}

impl MessageContent<'_> {
    fn error(message: String) -> Self {
        MessageContent::Error {
            message,
            errors: Vec::new(),
        }
    }

    fn into_json(self, id: Option<u64>) -> String {
        serde_json::to_string(&Message { id, content: self })
            .expect("Messages can always be converted")
    }
}

/// State of the connection to a single client.
#[derive(Debug)]
pub struct TraceConnection {
    history: Arc<TraceHistory>,
    token: Option<String>,
    logged_in: bool,
    /// The last sent trace. None if the client has no subscription.
    position: Option<u64>,
    /// Unique number, used as owner of paused sessions.
    client: u64,
    /// Responses that were not available immediately.
    results: Results,
    fsm_server: Option<Arc<FsmServer>>,
    /// Requests for the thread that uses the [FsmServer]. The thread is started if needed.
    server_requests: Option<Sender<(RequestContent, Option<u64>)>>,
}

static CLIENT_COUNTER: AtomicU64 = AtomicU64::new(1);

impl Drop for TraceConnection {
    /// A session must not stay paused if the client is gone.
    fn drop(&mut self) {
        self.history.release_sessions(self.client);
    }
}

impl TraceConnection {
    /// token - If set, the client has to log in with this token.\
    /// fsm_server - Used to upload and start packages.
    pub fn new(
        history: Arc<TraceHistory>,
        token: Option<String>,
        fsm_server: Option<Arc<FsmServer>>,
    ) -> TraceConnection {
        TraceConnection {
            history,
            logged_in: token.is_none(),
            token,
            position: None,
            client: CLIENT_COUNTER.fetch_add(1, Ordering::Relaxed),
            results: Arc::default(),
            fsm_server,
            server_requests: None,
        }
    }

    /// The first message, has to be sent without a request.
    pub fn hello(&self) -> String {
        MessageContent::Hello {
            protocol: TRACE_PROTOCOL_VERSION,
            program: env!("CARGO_PKG_NAME"),
            version: env!("CARGO_PKG_VERSION"),
            login_required: !self.logged_in,
            fsm_server: self.fsm_server.is_some(),
        }
        .into_json(None)
    }

    /// Handles a request and returns the response.\
    /// Returns None if the response is not available yet, see
    /// [next_message](TraceConnection::next_message).
    pub fn handle(&mut self, request: &str) -> Option<String> {
        let request: Request = match serde_json::from_str(request) {
            Ok(request) => request,
            Err(err) => {
                let id = serde_json::from_str::<RequestId>(request).map_or(None, |r| r.id);
                let message = format!("Illegal request: {}", err);
                return Some(MessageContent::error(message).into_json(id));
            }
        };
        match request.content {
            RequestContent::Evaluate {
                session,
                expression,
            } if self.logged_in => self
                .evaluate(session, expression, request.id)
                .err()
                .map(|message| MessageContent::error(message).into_json(request.id)),
            content if self.logged_in && content.is_server_request() => self
                .use_server(content, request.id)
                .err()
                .map(|message| MessageContent::error(message).into_json(request.id)),
            content => Some(self.respond(content, request.id)),
        }
    }

    /// The result is added to the [results](TraceConnection::results).
    fn evaluate(
        &self,
        session: SessionId,
        expression: String,
        id: Option<u64>,
    ) -> Result<(), String> {
        let results = self.results.clone();
        // The history contains the callback, so it must not be owned by the callback.
        let history = Arc::downgrade(&self.history);
        let callback = move |result: Result<DataArc, String>| {
            let content = match result {
                Ok(data) => MessageContent::Result {
                    value: data_to_json(&data.lock().unwrap(), false),
                },
                Err(message) => MessageContent::error(message),
            };
            results.lock().unwrap().push_back(content.into_json(id));
            if let Some(history) = history.upgrade() {
                history.notify();
            }
        };
        self.history
            .evaluate(session, expression, Box::new(callback))
    }

    /// Reading documents and waiting for the end of a run needs some time. So a thread handles the
    /// requests of this client one after the other and adds the responses to the
    /// [results](TraceConnection::results).\
    /// If the sessions have no own threads, there is none for the requests too. The caller has to use
    /// [continue_restarts](FsmServer::continue_restarts) in this case.
    fn use_server(&mut self, request: RequestContent, id: Option<u64>) -> Result<(), String> {
        let server = self
            .fsm_server
            .as_ref()
            .ok_or("This program can't start uploaded FSMs")?;
        if server.is_host_driven() {
            return use_server_without_thread(server, request, id, &self.results);
        }
        let requests = match &self.server_requests {
            Some(requests) => requests,
            None => {
                let (sender, receiver) = channel::<(RequestContent, Option<u64>)>();
                let server = server.clone();
                let results = self.results.clone();
                let history = Arc::downgrade(&self.history);
                thread::Builder::new()
                    .name("trace_requests".to_string())
                    .spawn(move || {
                        // Ends with the connection.
                        for (request, id) in receiver {
                            let handle =
                                AssertUnwindSafe(|| handle_server_request(&server, request));
                            let content = catch_unwind(handle).unwrap_or_else(|_| {
                                MessageContent::error("Internal error".to_string())
                            });
                            results.lock().unwrap().push_back(content.into_json(id));
                            if let Some(history) = history.upgrade() {
                                history.notify();
                            }
                        }
                    })
                    .map_err(|err| err.to_string())?;
                self.server_requests.insert(sender)
            }
        };
        requests.send((request, id)).map_err(|err| err.to_string())
    }

    fn respond(&mut self, content: RequestContent, id: Option<u64>) -> String {
        let error = |message: String| MessageContent::error(message).into_json(id);
        if let RequestContent::Login { token } = &content {
            self.logged_in = match &self.token {
                None => true,
                Some(expected) => is_same_token(expected, token),
            };
            return if self.logged_in {
                MessageContent::Ok.into_json(id)
            } else {
                self.position = None;
                error("Wrong token".to_string())
            };
        }
        if !self.logged_in {
            return error("Login required".to_string());
        }
        let to_response = |result: Result<(), String>| match result {
            Ok(()) => MessageContent::Ok.into_json(id),
            Err(message) => error(message),
        };
        match content {
            RequestContent::Snapshot => {
                let (sequence, sessions) = self.history.snapshot();
                MessageContent::Snapshot { sequence, sessions }.into_json(id)
            }
            RequestContent::Model { session } => match self.history.model(session) {
                Some(model) => MessageContent::Model {
                    session,
                    model: &model,
                }
                .into_json(id),
                None => error(format!("Unknown session {}", session)),
            },
            RequestContent::Subscribe { after } => {
                if after > self.history.last_sequence() {
                    // E.g. the number of another run of the program.
                    return error(format!("Unknown sequence {}", after));
                }
                self.position = Some(after);
                MessageContent::Ok.into_json(id)
            }
            RequestContent::Unsubscribe => {
                self.position = None;
                MessageContent::Ok.into_json(id)
            }
            RequestContent::SendEvent {
                session,
                event,
                data,
            } => to_response(
                create_event(&event, data)
                    .and_then(|event| self.history.send_event(session, event)),
            ),
            RequestContent::CancelSession { session } => {
                to_response(self.history.cancel_session(session))
            }
            RequestContent::PauseSession { session } => {
                to_response(self.history.pause_session(session, self.client))
            }
            RequestContent::ResumeSession { session } => {
                to_response(self.history.resume_session(session))
            }
            RequestContent::StepSession { session } => {
                to_response(self.history.step_session(session))
            }
            _ => unreachable!("Already handled"),
        }
    }

    /// Returns the next delayed response or the next message with traces. None if there are
    /// currently none to send.
    pub fn next_message(&mut self) -> Option<String> {
        let result = self.results.lock().unwrap().pop_front();
        if result.is_some() {
            return result;
        }
        let position = self.position?;
        let records = self
            .history
            .read_some_after(position, MAX_TRACES_PER_MESSAGE);
        let first = records.first()?.sequence;
        self.position = records.last().map(|r| r.sequence);
        let content = MessageContent::Traces {
            lost: first > position + 1,
            records: records.iter().map(Arc::as_ref).collect(),
        };
        Some(content.into_json(None))
    }
}

/// Responses that are not sent yet.
type Results = Arc<Mutex<VecDeque<String>>>;

fn use_server_without_thread(
    server: &FsmServer,
    request: RequestContent,
    id: Option<u64>,
    results: &Results,
) -> Result<(), String> {
    if let RequestContent::Restart { run, version, data } = request {
        let results = results.clone();
        let callback = move |result: Result<RunInfo, String>| {
            let content = result.map_or_else(MessageContent::error, MessageContent::Run);
            results.lock().unwrap().push_back(content.into_json(id));
        };
        return server.begin_restart(run, version, create_parameters(data), Box::new(callback));
    }
    let content = handle_server_request(server, request);
    results.lock().unwrap().push_back(content.into_json(id));
    Ok(())
}

fn handle_server_request(server: &FsmServer, request: RequestContent) -> MessageContent<'static> {
    let to_response = |result: Result<RunInfo, String>| {
        result.map_or_else(MessageContent::error, MessageContent::Run)
    };
    match request {
        RequestContent::Upload {
            package,
            main,
            files,
        } => {
            let result = FsmPackage::new(&main, files)
                .map_err(|message| vec![message])
                .and_then(|content| server.upload(&package, content));
            match result {
                Ok(version) => MessageContent::Uploaded { package, version },
                Err(errors) => MessageContent::Error {
                    message: format!("Package '{}' was rejected", package),
                    errors,
                },
            }
        }
        RequestContent::Packages => MessageContent::Packages {
            packages: server.packages(),
        },
        RequestContent::Runs => MessageContent::Runs {
            runs: server.runs(),
        },
        RequestContent::Start {
            name,
            package,
            version,
            data,
        } => to_response(server.start_with_name(
            name.as_deref(),
            &package,
            version,
            &create_parameters(data),
        )),
        RequestContent::Stop { run } => match server.stop(run) {
            Ok(()) => MessageContent::Ok,
            Err(message) => MessageContent::error(message),
        },
        RequestContent::Restart { run, version, data } => {
            to_response(server.restart(run, version, &create_parameters(data)))
        }
        _ => unreachable!("Not for the server"),
    }
}

fn create_parameters(data: Map<String, Value>) -> Vec<ParamPair> {
    data.into_iter()
        .map(|(name, value)| ParamPair::new_moved(name, json_to_data(value, i64::MAX as u64)))
        .collect()
}

fn create_event(name: &str, data: Option<Value>) -> Result<Event, String> {
    if name.is_empty() || name.contains(char::is_whitespace) {
        return Err(format!("Illegal event name '{}'", name));
    }
    let mut event = Event::new_simple(name);
    // Strings are never evaluated, as the content is no source code.
    event.content = data.map(|value| json_to_data(value, i64::MAX as u64));
    Ok(event)
}

/// The duration doesn't depend on the number of matching characters.
fn is_same_token(expected: &str, token: &str) -> bool {
    let differences = expected
        .bytes()
        .zip(token.bytes())
        .fold(0, |all, (a, b)| all | (a ^ b));
    expected.len() == token.len() && differences == 0
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::*;
    use crate::tracer::trace_records::TraceContent;

    fn connection(count: u32, capacity: usize, token: Option<&str>) -> TraceConnection {
        let history = TraceHistory::new(capacity);
        for i in 0..count {
            let state = format!("s{}", i + 1);
            history.add(1, TraceContent::StateEntered { state });
        }
        TraceConnection::new(Arc::new(history), token.map(str::to_string), None)
    }

    fn handle(connection: &mut TraceConnection, request: Value) -> Value {
        serde_json::from_str(&connection.handle(&request.to_string()).unwrap()).unwrap()
    }

    /// Returns "lost" and the sequence numbers.
    fn next(connection: &mut TraceConnection) -> Option<(bool, Vec<u64>)> {
        let message: Value = serde_json::from_str(&connection.next_message()?).unwrap();
        assert_eq!(message["type"], "traces");
        let records = message["records"].as_array().unwrap();
        Some((
            message["lost"].as_bool().unwrap(),
            records
                .iter()
                .map(|r| r["sequence"].as_u64().unwrap())
                .collect(),
        ))
    }

    #[test]
    fn nothing_is_possible_without_login() {
        let mut c = connection(1, 10, Some("secret"));
        assert!(c.hello().contains(r#""loginRequired":true"#));
        for request in [
            json!({"id": 1, "request": "snapshot"}),
            json!({"id": 1, "request": "model", "session": 1}),
            json!({"id": 1, "request": "subscribe"}),
            json!({"id": 1, "request": "sendEvent", "session": 1, "event": "e"}),
            json!({"id": 1, "request": "cancelSession", "session": 1}),
            json!({"id": 1, "request": "pauseSession", "session": 1}),
            json!({"id": 1, "request": "evaluate", "session": 1, "expression": "1"}),
            json!({"id": 1, "request": "upload", "package": "p", "main": "m", "files": {}}),
            json!({"id": 1, "request": "start", "package": "p"}),
            json!({"id": 1, "request": "runs"}),
        ] {
            let response = json!({"id": 1, "type": "error", "message": "Login required"});
            assert_eq!(handle(&mut c, request), response);
        }
        for token in ["", "secre", "secrets", "Secret"] {
            let response = handle(&mut c, json!({"request": "login", "token": token}));
            assert_eq!(response["type"], "error", "{}", token);
        }
        assert!(c.next_message().is_none());
        let response = handle(&mut c, json!({"request": "login", "token": "secret"}));
        assert_eq!(response, json!({"type": "ok"}));
        let response = handle(&mut c, json!({"request": "snapshot"}));
        assert_eq!(response["sequence"], 1);
    }

    #[test]
    fn traces_are_sent_after_subscription() {
        let mut c = connection(3, 10, None);
        assert_eq!(next(&mut c), None);
        handle(&mut c, json!({"request": "subscribe", "after": 1}));
        assert_eq!(next(&mut c), Some((false, vec![2, 3])));
        assert_eq!(next(&mut c), None);
        handle(&mut c, json!({"request": "subscribe"}));
        assert_eq!(next(&mut c), Some((false, vec![1, 2, 3])));
        handle(&mut c, json!({"request": "subscribe"}));
        handle(&mut c, json!({"request": "unsubscribe"}));
        assert_eq!(next(&mut c), None);
    }

    #[test]
    fn lost_traces_are_reported() {
        let mut c = connection(5, 2, None);
        handle(&mut c, json!({"request": "subscribe", "after": 2}));
        assert_eq!(next(&mut c), Some((true, vec![4, 5])));
    }

    #[test]
    fn many_traces_are_split() {
        let count = MAX_TRACES_PER_MESSAGE as u32 + 1;
        let mut c = connection(count, 10_000, None);
        handle(&mut c, json!({"request": "subscribe"}));
        assert_eq!(next(&mut c).unwrap().1.len(), MAX_TRACES_PER_MESSAGE);
        assert_eq!(next(&mut c), Some((false, vec![count as u64])));
    }

    #[test]
    fn illegal_requests_are_reported() {
        let mut c = connection(1, 10, None);
        for request in ["", "{", "[]", "{}", r#"{"request":"unknown"}"#] {
            assert!(c.handle(request).unwrap().contains(r#""type":"error""#));
        }
        for request in [
            json!({"id": 7, "request": "model", "session": 99}),
            json!({"id": 7, "request": "subscribe", "after": 2}),
            json!({"id": 7, "request": "sendEvent", "session": 1}),
            json!({"id": 7, "request": "sendEvent", "session": 1, "event": ""}),
            json!({"id": 7, "request": "sendEvent", "session": 1, "event": "a b"}),
            json!({"id": 7, "request": "sendEvent", "session": 99, "event": "e"}),
            json!({"id": 7, "request": "cancelSession", "session": 99}),
            json!({"id": 7, "request": "pauseSession", "session": 99}),
            json!({"id": 7, "request": "resumeSession", "session": 99}),
            json!({"id": 7, "request": "stepSession", "session": 99}),
            json!({"id": 7, "request": "evaluate", "session": 99, "expression": "1"}),
            json!({"id": 7, "request": "unknown"}),
            // There is no FSM server.
            json!({"id": 7, "request": "packages"}),
            json!({"id": 7, "request": "stop", "run": 1}),
            json!({"id": 7, "request": "stop"}),
        ] {
            let response = handle(&mut c, request);
            assert_eq!(
                (&response["id"], &response["type"]),
                (&json!(7), &json!("error"))
            );
        }
    }
}
