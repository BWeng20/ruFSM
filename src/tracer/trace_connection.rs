//! The protocol to monitor sessions, see doc/TraceProtocol.md.\
//! Doesn't depend on the kind of transport and needs no threads.

use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::fsm::SessionId;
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
    },
    Ok,
    Error {
        message: String,
    },
    Snapshot {
        /// The last trace that is considered.
        sequence: u64,
        sessions: Vec<SessionStatus>,
    },
    Model {
        session: SessionId,
        model: &'a FsmModel,
    },
    Traces {
        /// True if older traces were removed before they could be sent.
        lost: bool,
        records: Vec<&'a TraceRecord>,
    },
}

impl MessageContent<'_> {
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
}

impl TraceConnection {
    /// token - If set, the client has to log in with this token.
    pub fn new(history: Arc<TraceHistory>, token: Option<String>) -> TraceConnection {
        TraceConnection {
            history,
            logged_in: token.is_none(),
            token,
            position: None,
        }
    }

    /// The first message, has to be sent without a request.
    pub fn hello(&self) -> String {
        MessageContent::Hello {
            protocol: TRACE_PROTOCOL_VERSION,
            program: env!("CARGO_PKG_NAME"),
            version: env!("CARGO_PKG_VERSION"),
            login_required: !self.logged_in,
        }
        .into_json(None)
    }

    /// Handles a request and returns the response.
    pub fn handle(&mut self, request: &str) -> String {
        let request: Request = match serde_json::from_str(request) {
            Ok(request) => request,
            Err(err) => {
                return MessageContent::Error {
                    message: format!("Illegal request: {}", err),
                }
                .into_json(None)
            }
        };
        let id = request.id;
        let error = |message: String| MessageContent::Error { message }.into_json(id);
        if let RequestContent::Login { token } = &request.content {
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
        match request.content {
            RequestContent::Login { .. } => unreachable!("Already handled"),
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
        }
    }

    /// Returns the next message with traces. None if there are currently none to send.
    pub fn next_traces(&mut self) -> Option<String> {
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
        TraceConnection::new(Arc::new(history), token.map(str::to_string))
    }

    fn handle(connection: &mut TraceConnection, request: Value) -> Value {
        serde_json::from_str(&connection.handle(&request.to_string())).unwrap()
    }

    /// Returns "lost" and the sequence numbers.
    fn next(connection: &mut TraceConnection) -> Option<(bool, Vec<u64>)> {
        let message: Value = serde_json::from_str(&connection.next_traces()?).unwrap();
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
        ] {
            let response = json!({"id": 1, "type": "error", "message": "Login required"});
            assert_eq!(handle(&mut c, request), response);
        }
        for token in ["", "secre", "secrets", "Secret"] {
            let response = handle(&mut c, json!({"request": "login", "token": token}));
            assert_eq!(response["type"], "error", "{}", token);
        }
        assert!(c.next_traces().is_none());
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
            assert!(c.handle(request).contains(r#""type":"error""#));
        }
        for request in [
            json!({"id": 7, "request": "model", "session": 99}),
            json!({"id": 7, "request": "subscribe", "after": 2}),
        ] {
            let response = handle(&mut c, request);
            assert_eq!(
                (&response["id"], &response["type"]),
                (&json!(7), &json!("error"))
            );
        }
    }
}
