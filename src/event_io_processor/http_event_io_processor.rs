//! I/O Processor implementation for type <http://www.w3.org/TR/scxml/#BasicHTTPEventProcessor>.\
//! See [W3C:SCXML - Basic HTTP Event I/O Processor](/doc/W3C_SCXML_2024_07_13/index.html#BasicHTTPEventProcessor).\
//! Included if feature "BasicHttpEventIOProcessor" is enabled.\
//! This implementation is based on Rocket, but can be used as template for implementations based on other frameworks.\
//! The event input form is only added for test & de debugging and should not be used in production.

use std::collections::HashMap;
use std::fmt::Debug;
use std::net::IpAddr;
use std::time::Duration;

use rocket::data::{FromData, Limits};
use rocket::fairing::AdHoc;
use rocket::figment::Figment;
use rocket::form::Form;
use rocket::http::ContentType;
use rocket::outcome::Outcome;
use rocket::response::content::RawHtml;
use rocket::response::Responder;
use rocket::tokio::sync::oneshot;
use rocket::{post, Build, Rocket, Shutdown};
use rocket::{route, Request, Response};
use rocket::{routes, Config};
use url::Url;

#[cfg(feature = "xml")]
use crate::access_limits::AccessLimits;
use crate::common::{debug, error, info, ArgOption};
use crate::datamodel::{data_to_json, Data, GlobalDataArc, BASIC_HTTP_EVENT_PROCESSOR};
use crate::event_io_processor::EventIOProcessor;
use crate::fsm::{is_platform_signal, Event, ParamPair, SessionId};
use crate::fsm_executor::ExecutorStateArc;

pub const SCXML_EVENT_NAME: &str = "_scxmleventname";

/// Form parameter for the content of an event. Not used for sending anymore, but older versions do.
pub const SCXML_EVENT_CONTENT: &str = "_content";

/// Name of received events without "_scxmleventname".
pub const DEFAULT_EVENT_NAME: &str = "HTTP.POST";

/// Option for the maximum time in seconds to send an event, including the time to wait for the answer.
/// Fractions are possible, 0 means no limit.\
/// If the time is exceeded, the sending session gets "error.communication".
pub const HTTP_TIMEOUT_OPTION: &str = "http:timeout";

pub static HTTP_TIMEOUT_ARGUMENT: ArgOption = ArgOption {
    name: HTTP_TIMEOUT_OPTION,
    with_value: true,
    required: false,
};

/// Used if [HTTP_TIMEOUT_OPTION] is not set.
pub const HTTP_DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);

/// Option for the port of the HTTP server, 0 means any free port.\
/// The port can't be changed after the start of the server. So this option is only supported by
/// [FsmExecutor::new_with_options](crate::fsm_executor::FsmExecutor::new_with_options).
pub const HTTP_PORT_OPTION: &str = "http:port";

pub static HTTP_PORT_ARGUMENT: ArgOption = ArgOption {
    name: HTTP_PORT_OPTION,
    with_value: true,
    required: false,
};

/// Used if [HTTP_PORT_OPTION] is not set.
pub const HTTP_DEFAULT_PORT: u16 = 5555;

/// Parses the value of [HTTP_PORT_OPTION].
pub fn parse_http_port(value: &str) -> Result<u16, String> {
    value.trim().parse::<u16>().map_err(|_| {
        format!(
            "Illegal value '{}' for option '{}', a port number is expected",
            value, HTTP_PORT_OPTION
        )
    })
}

/// IO Processor to server basic http request. \
/// See /doc/W3C_SCXML_2024_07_13/index.html#BasicHTTPEventProcessor \
/// If the feature is active, this IO Processor is automatically added by FsmExecutor.
#[derive(Debug, Clone)]
pub struct BasicHTTPEventIOProcessor {
    pub shutdown_guard: Shutdown,
    pub location: String,
    pub executor_state: ExecutorStateArc,
    /// Maximum time to send an event. None if there is no limit. See [HTTP_TIMEOUT_OPTION].
    pub timeout: Option<Duration>,
}

/// The parsed payload of a http request
#[derive(Debug, Clone)]
#[allow(unused)]
struct Message {
    pub event: String,
    pub session: SessionId,
}

/// The body of a received message.
enum Payload {
    /// The parameters of a form.
    Form(HashMap<String, String>),
    /// The unmodified body for all other content types.
    Text(String),
}

#[rocket::async_trait]
impl<'r> FromData<'r> for Payload {
    type Error = String;

    async fn from_data(
        req: &'r Request<'_>,
        data: rocket::Data<'r>,
    ) -> rocket::data::Outcome<'r, Self> {
        if req
            .content_type()
            .is_some_and(|c| c.is_form() || c.is_form_data())
        {
            return match Form::<HashMap<String, String>>::from_data(req, data).await {
                Outcome::Success(form) => Outcome::Success(Payload::Form(form.into_inner())),
                Outcome::Error((status, errors)) => Outcome::Error((status, errors.to_string())),
                Outcome::Forward(forward) => Outcome::Forward(forward),
            };
        }
        // Same limit as for forms.
        let limit = req.limits().get("form").unwrap_or(Limits::FORM);
        match data.open(limit).into_string().await {
            Ok(text) if text.is_complete() => Outcome::Success(Payload::Text(text.into_inner())),
            Ok(_) => Outcome::Error((
                rocket::http::Status::PayloadTooLarge,
                "Message is too large".to_string(),
            )),
            Err(err) => Outcome::Error((rocket::http::Status::BadRequest, err.to_string())),
        }
    }
}

/// *W3C says*:\
/// C.2.1 Receiving Events
/// * If a single instance of the parameter '_scxmleventname' is present, the SCXML Processor MUST use its value as the
///   name of the SCXML event that it raises.
/// * If the parameter '_scxmleventname' is not present, the SCXML Processor MUST use the name of the HTTP method that
///   was used to deliver the message as the name of the event that it raises.
/// * The processor MUST use any message content other than '_scxmleventname' to populate _event.data.
///
/// If the body is not a form, the name of the event can be specified in the query part of the uri.
#[post("/scxml/<sessionid>?<_scxmleventname>", data = "<payload>")]
fn rocket_receive_event(
    sessionid: u32,
    _scxmleventname: Option<String>,
    payload: Payload,
    executor_state: &rocket::State<ExecutorStateArc>,
) -> (rocket::http::Status, String) {
    match executor_state.arc.lock() {
        Ok(state) => match state.sessions.get(&sessionid) {
            None => (
                rocket::http::Status::BadRequest,
                format!("Session {} not found", sessionid),
            ),
            Some(scxml_session) => {
                let mut event = Event::new_external();

                let mut event_name = _scxmleventname;

                match payload {
                    Payload::Text(text) => {
                        if !text.is_empty() {
                            event.content = Some(Data::String(text));
                            event.content_is_text = true;
                        }
                    }
                    Payload::Form(form_data) => {
                        for (name, value) in form_data {
                            match name.as_str() {
                                SCXML_EVENT_NAME => {
                                    event_name = Some(value);
                                }
                                SCXML_EVENT_CONTENT => {
                                    event.content = Some(Data::String(value));
                                    event.content_is_text = true;
                                }
                                _ => {
                                    let pair = ParamPair {
                                        name,
                                        value: Data::String(value),
                                    };
                                    event.param_values.get_or_insert_with(Vec::new).push(pair);
                                }
                            }
                        }
                    }
                }
                // Older versions send an empty name if the event has no name.
                event.name = event_name
                    .filter(|name| !name.is_empty())
                    .unwrap_or_else(|| DEFAULT_EVENT_NAME.to_string());
                if is_platform_signal(&event.name) {
                    return (
                        rocket::http::Status::BadRequest,
                        format!("Illegal event name '{}'", event.name),
                    );
                }

                debug!("Sending HTTP Event '{}' [{:?}]", event, event.param_values);
                match scxml_session.sender.send(Box::new(event)) {
                    Ok(_) => (rocket::http::Status::Ok, "Event send".to_string()),
                    Err(err) => {
                        error!("Failed to Send Event: {}", err);
                        (
                            rocket::http::Status::InternalServerError,
                            "Can't send".to_string(),
                        )
                    }
                }
            }
        },
        Err(_) => {
            error!("Can't send event because lock failed.");
            (
                rocket::http::Status::InternalServerError,
                "Can't lock".to_string(),
            )
        }
    }
}

/// Get the text to transmit and true if it is JSON.\
/// Only arrays and maps are converted, other values are sent as plain text.
fn serialize_data(data: &Data) -> (String, bool) {
    match data {
        Data::Array(_) | Data::Map(_) => (data_to_json(data, true).to_string(), true),
        _ => (data.to_string(), false),
    }
}

fn escape_html(text: &str) -> String {
    // Possibly not the optimized way, but easy to understand and without any dependencies

    let mut etxt = String::with_capacity(text.len() * 2);

    for c in text.chars() {
        match c {
            '&' => etxt.push_str("&amp;"),
            '>' => etxt.push_str("&gt;"),
            '<' => etxt.push_str("&lt;"),
            // Additional for attribute content:
            '"' => etxt.push_str("&quot"),
            '\'' => etxt.push_str("&#39;"),
            _ => etxt.push(c),
        };
    }
    etxt
}

struct ImageResponse {
    content_type: ContentType,
    data: &'static [u8],
}

impl<'r> Responder<'r, 'static> for ImageResponse {
    fn respond_to(self, _r: &'r Request<'_>) -> rocket::response::Result<'static> {
        Response::build()
            .header(self.content_type)
            .sized_body(self.data.len(), std::io::Cursor::new(self.data))
            .ok()
    }
}

#[route(GET, uri = "/favicon.svg")]
fn rocket_get_favicon() -> ImageResponse {
    let facicon = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"no\"?>
<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"64\" height=\"64\" version=\"1.1\">
<rect x=\"0\" y=\"0\" width=\"64\" height=\"64\" fill=\"#F2E292\"/>
<g><text font-family=\"Arial\" font-size=\"37\" x=\"3\" y=\"38\" stroke=\"lightgray\" fill=\"#60605D\" \
stroke-width=\"0.2\">fsm</text></g></svg>";
    ImageResponse {
        content_type: ContentType::SVG,
        data: facicon.as_bytes(),
    }
}

#[route(GET, uri = "/")]
fn rocket_welcome(execute_state: &rocket::State<ExecutorStateArc>) -> RawHtml<String> {
    let mut sessions = String::with_capacity(100);

    if let Ok(es) = execute_state.lock() {
        for k in es.sessions.keys() {
            sessions.push_str("<option value='");
            sessions.push_str(&k.to_string());
            sessions.push_str("'>");
            match es.sessions.get(k).unwrap().global_data.try_lock() {
                Ok(gd) => {
                    if let Some(s) = &gd.source {
                        sessions.push_str(&escape_html(s.as_str()));
                        sessions.push_str("</option>");
                    }
                }
                Err(_) => {
                    // Ignore
                }
            };
        }
    }

    let mut page_source = String::new();

    page_source.push_str("\
  <html><head>
  <title>Finite State Machine - Basic HTTP IO Processor</title>
  <link rel='shortcut icon' href='/favicon.svg' type='image/svg+xml'>
  </head>
  <style>body{font-family:Helvetica;}.x{ font-size: 1.2em;}</style>
  <script>
    async function submitEvent(event)
    {
        event.preventDefault();
        const formData = new URLSearchParams();
        const eventName = document.getElementById('eventName').value.trim();
        if (eventName.length == 0) {
           document.getElementById('eventName').style.backgroundColor = '#AA0000';
        }
        const sessionId = document.getElementById('sessionId').value.trim();
        if (sessionId.length == 0) {
           document.getElementById('sessionId').style.backgroundColor = '#AA0000';
        }

        if (sessionId.length > 0 && eventName.length > 0) {
            document.getElementById('eventName').style.backgroundColor = null;
            document.getElementById('sessionId').style.backgroundColor = null;
            formData.append('_scxmleventname', eventName );
            const url = '/scxml/' + encodeURIComponent(sessionId);
            try {
                let response = await fetch( url, {
                   method: 'POST',
                   headers: { 'Content-Type': 'application/x-www-form-urlencoded' },
                   body: formData.toString() }
                );
                let result = await response.text();
                document.getElementById('responseField').value = result;
            } catch (error) {
               document.getElementById('responseField').value = 'Error: '+error;
            }
        }
    };
  </script>
  <body>
    <h3>I am a BasicHTTPEventIOProcessor</h3>
    <p class='x'>Please send some event to my FSMs!</p>
    <form onsubmit='submitEvent(event)'><table>
     <tr><td><label for='eventName'>Name of Event</label></td><td><input class='x' type='text' id='eventName' name='eventName' value='leave'><br/></td></tr>
     <tr><td><label for='sessionId'>Id of FSM-Session</label></td>
       <td><input class='x' type='text' list='sessions' id='sessionId' name='sessionId'><datalist id='sessions'>");

    page_source.push_str(sessions.as_str());
    page_source.push_str(
        "</datalist></td></tr>
      <tr><td colspan='2'><br><button type='submit'>Send Event</button></td></tr>
    </table></form>
    <h3>Response from BasicHTTPEventIOProcessor:</h3>
    <textarea id='responseField' rows='10' cols='50'></textarea>
    </body></html>",
    );

    RawHtml(page_source)
}

fn create_server(config: Figment, executor_state: ExecutorStateArc) -> Rocket<Build> {
    rocket::custom(config).manage(executor_state).mount(
        "/",
        routes![rocket_welcome, rocket_receive_event, rocket_get_favicon],
    )
}

/// Creates the message for a server that could not be started.
fn get_start_error(port: u16, error: &rocket::Error) -> String {
    // Rocket panics if the kind of the error isn't checked.
    match error.kind() {
        rocket::error::ErrorKind::Bind(err) if err.kind() == std::io::ErrorKind::AddrInUse => {
            format!(
                "The HTTP port {} is already in use. Use the option '{}' to set another one",
                port, HTTP_PORT_OPTION
            )
        }
        rocket::error::ErrorKind::Bind(err) => {
            format!("The HTTP port {} can't be used: {}", port, err)
        }
        kind => format!("The HTTP server can't be started: {}", kind),
    }
}

impl BasicHTTPEventIOProcessor {
    /// Starts the HTTP server and creates the processor.\
    /// If the server can't be started, this is only logged and the processor can only send events.
    /// See also [try_new](Self::try_new).
    pub async fn new(
        ip_addr: IpAddr,
        location_name: &str,
        port: u16,
        execute_state: ExecutorStateArc,
    ) -> BasicHTTPEventIOProcessor {
        let (processor, result) = Self::start(ip_addr, location_name, port, execute_state).await;
        if let Err(message) = result {
            error!("{}", message);
        }
        processor
    }

    /// Starts the HTTP server and creates the processor.\
    /// Returns an error message if the server can't be started, e.g. if the port is already in use.
    pub async fn try_new(
        ip_addr: IpAddr,
        location_name: &str,
        port: u16,
        execute_state: ExecutorStateArc,
    ) -> Result<BasicHTTPEventIOProcessor, String> {
        let (processor, result) = Self::start(ip_addr, location_name, port, execute_state).await;
        result.map(|_| processor)
    }

    /// Starts the server in the background and waits until it is reachable or has failed.
    async fn start(
        ip_addr: IpAddr,
        location_name: &str,
        port: u16,
        execute_state: ExecutorStateArc,
    ) -> (BasicHTTPEventIOProcessor, Result<(), String>) {
        let es_clone = execute_state.clone();

        let figment = rocket::Config::figment();
        #[cfg(feature = "Debug")]
        let figment = figment.merge(Config::debug_default());
        #[cfg(not(feature = "Debug"))]
        let figment = figment.merge(Config::release_default());

        let figment = figment
            .merge(("address", ip_addr))
            .merge(("port", port))
            .merge(("shutdown.ctrlc", false));

        let (started_sender, started_receiver) = oneshot::channel();
        let server = create_server(figment, es_clone)
            .attach(AdHoc::on_liftoff("Started", |server| {
                // The real port, needed for port 0.
                let port = server.config().port;
                Box::pin(async move {
                    let _ = started_sender.send(port);
                })
            }))
            .ignite()
            .await
            .expect("server to launch");
        let shutdown = server.shutdown();

        let mut launch = tokio::spawn(async move { server.launch().await });
        let result = tokio::select! {
            Ok(port) = started_receiver => Ok(port),
            launched = &mut launch => Err(match launched {
                Ok(Err(err)) => get_start_error(port, &err),
                Ok(Ok(_)) => "The HTTP server has stopped".to_string(),
                Err(err) => format!("The HTTP server can't be started: {}", err),
            }),
        };
        let port = *result.as_ref().unwrap_or(&port);

        let processor = BasicHTTPEventIOProcessor {
            shutdown_guard: shutdown,
            // The base uri for requests.
            location: format!("http://{}:{}/scxml/", location_name, port),
            executor_state: execute_state,
            timeout: Some(HTTP_DEFAULT_TIMEOUT),
        };
        let result = result.map(|port| info!("HTTP server started at {}:{}", ip_addr, port));
        (processor, result)
    }
}

const TYPES: &[&str] = &[BASIC_HTTP_EVENT_PROCESSOR, "basichttp"];

impl EventIOProcessor for BasicHTTPEventIOProcessor {
    fn get_location(&self, id: SessionId) -> String {
        format!("{}{}", self.location, id)
    }

    /// Returns the type of this processor.
    fn get_types(&self) -> &[&str] {
        TYPES
    }

    fn get_copy(&self) -> Box<dyn EventIOProcessor> {
        let b = BasicHTTPEventIOProcessor {
            shutdown_guard: self.shutdown_guard.clone(),
            location: self.location.clone(),
            executor_state: self.executor_state.clone(),
            timeout: self.timeout,
        };
        Box::new(b)
    }

    fn set_option(&mut self, name: &str, value: &str) -> Result<(), String> {
        if name == HTTP_TIMEOUT_OPTION {
            let timeout = value
                .trim()
                .parse::<f64>()
                .ok()
                .and_then(|seconds| Duration::try_from_secs_f64(seconds).ok())
                .ok_or_else(|| {
                    format!(
                        "Illegal value '{}' for option '{}', a number of seconds is expected",
                        value, name
                    )
                })?;
            self.timeout = Some(timeout).filter(|timeout| !timeout.is_zero());
        } else if name == HTTP_PORT_OPTION {
            return Err(format!(
                "Option '{}' can't be changed after the start of the HTTP server",
                name
            ));
        }
        Ok(())
    }

    /// *W3C says*:\
    /// B.2.9 Serialization\
    /// In certain circumstances, e.g. when including data in events sent via the BasicHTTP Event I/O Processor,
    /// the SCXML Processor is required to serialize data from the ECMAScript data model for transmission to a remote entity.
    /// In such cases, if the Processor supports JSON, and is able to serialize the data in sufficient detail to allow its
    /// reconstruction, the Processor MUST serialize the data to JSON. Otherwise, the Processor MAY use platform-specific
    /// methods (including JSON despite the loss of information) to serialize the data.\
    /// The Processor SHOULD provide a warning if the serialization entails loss of information or if it is unable to serialize at all.
    ///
    /// C.2.2 Sending Events\
    /// If neither the 'target' nor the 'targetexpr' attribute is specified, the SCXML Processor MUST add the event
    /// error.communication to the internal event queue of the sending session.\
    /// If the 'event' parameter of \<send> is defined, the SCXML Processor MUST use its value as the value of the HTTP
    /// POST parameter _scxmleventname. [namelist and \<param>] MUST be mapped to HTTP POST parameters.\
    /// If a \<content> child is present, the SCXML Processor MUST use its value as the body of the message.
    ///
    /// With \<content> there is no form, in this case _scxmleventname is added to the query part of the uri.
    ///
    /// 6.2.4 The Target of Send\
    /// If the value of the 'target' or 'targetexpr' attribute is not supported or invalid, the Processor MUST place the
    /// error error.execution on the internal event queue. If it is unable to dispatch the message, the Processor MUST
    /// place the error error.communication on the internal event queue.
    fn send(&mut self, global: &GlobalDataArc, target: &str, event: Event) -> bool {
        #[cfg(feature = "Debug")]
        debug!("Send HTTP Event {}", event.name);

        if target.is_empty() {
            error!("Send: No target for HTTP event '{}'", event.name);
            global
                .lock()
                .unwrap()
                .enqueue_internal(Event::error_communication(&event));
            return false;
        }

        // Normalizes the address, for example spaces are encoded.
        let url = match Url::parse(target) {
            Ok(url) => url,
            Err(err) => {
                error!("Failed to send to {}. {}", target, err);
                global
                    .lock()
                    .unwrap()
                    .enqueue_internal(Event::error_execution(&event.sendid, &event.invoke_id));
                return false;
            }
        };

        #[allow(unused_mut)]
        let mut config = ureq::config::Config::builder()
            .timeout_global(self.timeout)
            .proxy(None);
        #[cfg(feature = "xml")]
        {
            let limits = {
                let global = global.lock().unwrap();
                let executor = global.executor.as_ref();
                executor.map(|executor| executor.access_limits().clone())
            };
            if let Some(limits) = limits.filter(AccessLimits::has_event_limits) {
                if let Err(message) = limits.check_event_target(url.as_str()) {
                    error!("Can't send to '{}'. {}", target, message);
                    global
                        .lock()
                        .unwrap()
                        .enqueue_internal(Event::error_communication(&event));
                    return false;
                }
                // They could lead to a forbidden address.
                config = config.max_redirects(0);
            }
        }
        let agent: ureq::Agent = config.build().into();
        let mut request = agent.post(url.as_str());
        let r = if let Some(content) = &event.content {
            if !event.name.is_empty() {
                request = request.query(SCXML_EVENT_NAME, event.name.as_str());
            }
            let (body, is_json) = serialize_data(content);
            let content_type = if is_json {
                "application/json"
            } else {
                "text/plain; charset=utf-8"
            };
            request.content_type(content_type).send(body.as_str())
        } else {
            let mut data = Vec::new();
            if !event.name.is_empty() {
                data.push((SCXML_EVENT_NAME, event.name.clone()));
            }
            if let Some(parameters) = &event.param_values {
                for e in parameters {
                    data.push((e.name.as_str(), serialize_data(&e.value).0));
                }
            }
            request.send_form(data)
        };

        match r {
            // These ask to send the event to another address.
            Ok(response) if matches!(response.status().as_u16(), 307 | 308) => {
                error!("Failed to send to {}. It was redirected", target);
                global
                    .lock()
                    .unwrap()
                    .enqueue_internal(Event::error_communication(&event));
                false
            }
            Ok(_) => true,
            Err(err) => {
                error!("Failed to send to {}. {}", target, err);
                let error_event = match err {
                    ureq::Error::BadUri(_) | ureq::Error::Http(_) => {
                        Event::error_execution(&event.sendid, &event.invoke_id)
                    }
                    // Not reachable or the receiver rejected the event
                    _ => Event::error_communication(&event),
                };
                global.lock().unwrap().enqueue_internal(error_event);
                false
            }
        }
    }

    /// "send" waits for the answer of the server.
    fn is_send_blocking(&self) -> bool {
        true
    }

    fn shutdown(&mut self) {
        info!("HTTP Event IO Processor shutdown...");
        self.shutdown_guard.clone().notify();
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::{Ipv4Addr, TcpListener};
    use std::sync::mpsc::{channel, Receiver};
    use std::sync::{Arc, Mutex};
    use std::time::Instant;

    use serde_json::json;

    use rocket::http::{RawStr, Status};
    use rocket::local::blocking::Client;

    use super::*;
    #[cfg(all(feature = "xml", feature = "RfsmExpressionModel"))]
    use crate::actions::ActionWrapper;
    use crate::datamodel::{create_data_arc, create_global_data_arc};
    #[cfg(all(feature = "xml", feature = "RfsmExpressionModel"))]
    use crate::fsm::FinishMode;
    use crate::fsm::{ScxmlSession, ERROR_LIMIT_OPTION, EVENT_CANCEL_SESSION, EVENT_WAKE_UP};
    use crate::fsm_executor::FsmExecutor;
    #[cfg(feature = "Trace")]
    use crate::tracer::TraceMode;

    fn new_global_data() -> GlobalDataArc {
        create_global_data_arc(
            #[cfg(feature = "Trace")]
            TraceMode::NONE,
        )
    }

    /// Creates a state with session #1. The events of the session can be read from the receiver.
    fn new_state_with_session() -> (ExecutorStateArc, Receiver<Box<Event>>) {
        let state = FsmExecutor::new_without_io_processor().state;
        let (sender, receiver) = channel();
        let session = ScxmlSession::new_without_join_handle(
            1,
            sender,
            #[cfg(feature = "Trace")]
            TraceMode::NONE,
        );
        state.lock().unwrap().sessions.insert(1, session);
        (state, receiver)
    }

    fn get_params(event: &Event) -> Vec<(String, String)> {
        let mut params: Vec<(String, String)> = event
            .param_values
            .iter()
            .flatten()
            .map(|p| (p.name.clone(), p.value.to_string()))
            .collect();
        params.sort();
        params
    }

    /// Creates a processor without starting the server.
    fn new_processor() -> BasicHTTPEventIOProcessor {
        let server = tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(rocket::custom(Config::figment()).ignite())
            .unwrap();
        BasicHTTPEventIOProcessor {
            shutdown_guard: server.shutdown(),
            location: String::new(),
            executor_state: FsmExecutor::new_without_io_processor().state,
            timeout: Some(HTTP_DEFAULT_TIMEOUT),
        }
    }

    /// Starts a server that answers one request. Returns the uri and a receiver for the header and
    /// the body of the request.
    fn start_server(status: &'static str) -> (String, Receiver<(String, String)>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let uri = format!("http://{}/", listener.local_addr().unwrap());
        let (sender, receiver) = channel();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut buffer = [0; 1024];
            let (header, body) = loop {
                let size = stream.read(&mut buffer).unwrap();
                assert!(size > 0, "Request is not complete");
                request.extend_from_slice(&buffer[..size]);
                let text = String::from_utf8_lossy(&request).to_string();
                if let Some((header, body)) = text.split_once("\r\n\r\n") {
                    let header = header.to_lowercase();
                    let length: usize = header
                        .lines()
                        .find_map(|line| line.strip_prefix("content-length:"))
                        .map_or(0, |length| length.trim().parse().unwrap());
                    if body.len() >= length {
                        break (header, body.to_string());
                    }
                }
            };
            let _ = sender.send((header, body));
            write!(
                stream,
                "HTTP/1.1 {}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                status
            )
            .unwrap();
        });
        (uri, receiver)
    }

    #[test]
    fn messages_are_sent_as_required() {
        let form = "application/x-www-form-urlencoded";
        let text = "text/plain; charset=utf-8";
        let param = Some(("k", "a b"));
        for (name, param, content, request_line, content_type, body) in [
            (
                "test",
                param,
                None,
                "post / ",
                form,
                "_scxmleventname=test&k=a+b",
            ),
            ("test", None, None, "post / ", form, "_scxmleventname=test"),
            // Without event name
            ("", param, None, "post / ", form, "k=a+b"),
            (
                "",
                Some((SCXML_EVENT_NAME, "x")),
                None,
                "post / ",
                form,
                "_scxmleventname=x",
            ),
            // The content is the body.
            (
                "",
                None,
                Some("a & b = \u{e4}\n"),
                "post / ",
                text,
                "a & b = \u{e4}\n",
            ),
            (
                "my event",
                None,
                Some("{ \"k\" : 1 }"),
                "post /?_scxmleventname=my%20event ",
                text,
                "{ \"k\" : 1 }",
            ),
        ] {
            let (uri, receiver) = start_server("200 OK");
            let mut event = Event::new_simple(name);
            event.content = content.map(|c| Data::String(c.to_string()));
            event.param_values = param.map(|(name, value): (&str, &str)| {
                vec![ParamPair::new_moved(
                    name.to_string(),
                    Data::String(value.to_string()),
                )]
            });

            assert!(new_processor().send(&new_global_data(), uri.as_str(), event));

            let (header, sent_body) = receiver.recv_timeout(Duration::from_secs(5)).unwrap();
            assert!(header.starts_with(request_line), "{}", header);
            assert!(
                header.contains(&format!("content-type: {}", content_type)),
                "{}",
                header
            );
            assert_eq!(sent_body, body);
        }
    }

    #[test]
    fn target_address_is_normalized() {
        for (path, request_line) in [
            ("", "post / "),
            ("a b", "post /a%20b "),
            ("\u{e4}?x=\u{e4} 1", "post /%c3%a4?x=%c3%a4%201 "),
            ("a%20b?x=a+b", "post /a%20b?x=a+b "),
        ] {
            let (uri, receiver) = start_server("200 OK");
            let target = format!("{}{}", uri, path);
            let event = Event::new_simple("test");
            assert!(new_processor().send(&new_global_data(), &target, event));
            let (header, _) = receiver.recv_timeout(Duration::from_secs(5)).unwrap();
            assert!(header.starts_with(request_line), "{}", header);
        }
    }

    /// W3C B.2.9: Data has to be serialized to JSON.
    #[test]
    fn objects_are_sent_as_json() {
        let array =
            |items: Vec<Data>| Data::Array(items.into_iter().map(create_data_arc).collect());
        let map = |items: Vec<(&str, Data)>| {
            Data::Map(
                items
                    .into_iter()
                    .map(|(name, value)| (name.to_string(), create_data_arc(value)))
                    .collect(),
            )
        };
        for (data, expected) in [
            (
                map(vec![("k", Data::String("a".to_string()))]),
                json!({"k": "a"}),
            ),
            (
                map(vec![
                    (
                        "text \"1\"",
                        Data::String("\u{e4} 'x' \"y\"\n\\".to_string()),
                    ),
                    (
                        "list",
                        array(vec![
                            Data::Integer(1),
                            map(vec![("b", Data::Boolean(true))]),
                        ]),
                    ),
                    ("null", Data::Null()),
                    ("undefined", Data::None()),
                ]),
                json!({"text \"1\"": "\u{e4} 'x' \"y\"\n\\", "list": [1, {"b": true}], "null": null}),
            ),
            // Same results as "JSON.stringify"
            (
                array(vec![
                    Data::Double(1.0),
                    Data::Double(-0.0),
                    Data::Double(1.5),
                    Data::Double(1e300),
                    Data::Double(f64::NAN),
                    Data::Double(f64::INFINITY),
                    Data::None(),
                    Data::Integer(i64::MAX),
                ]),
                json!([1, 0, 1.5, 1e300, null, null, null, i64::MAX]),
            ),
            (map(vec![]), json!({})),
            (array(vec![]), json!([])),
        ] {
            let (uri, receiver) = start_server("200 OK");
            let mut event = Event::new_simple("test");
            event.content = Some(data.clone());
            assert!(new_processor().send(&new_global_data(), uri.as_str(), event));
            let (header, body) = receiver.recv_timeout(Duration::from_secs(5)).unwrap();
            assert!(
                header.contains("content-type: application/json"),
                "{}",
                header
            );
            assert!(
                header.starts_with("post /?_scxmleventname=test "),
                "{}",
                header
            );
            let sent: Option<serde_json::Value> = serde_json::from_str(&body).ok();
            assert_eq!(sent, Some(expected.clone()), "{}", body);

            // As parameter
            let (uri, receiver) = start_server("200 OK");
            let mut event = Event::new_simple("");
            event.param_values = Some(vec![ParamPair::new_moved("p".to_string(), data)]);
            assert!(new_processor().send(&new_global_data(), uri.as_str(), event));
            let (_, body) = receiver.recv_timeout(Duration::from_secs(5)).unwrap();
            let params: HashMap<String, String> = Form::parse_encoded(RawStr::new(&body)).unwrap();
            let sent: Option<serde_json::Value> = serde_json::from_str(&params["p"]).ok();
            assert_eq!(sent, Some(expected), "{}", body);
        }
    }

    #[test]
    fn received_messages_are_converted_to_events() {
        let (state, receiver) = new_state_with_session();
        let client = Client::untracked(create_server(Config::figment(), state)).unwrap();
        let multipart = ContentType::parse_flexible("multipart/form-data; boundary=X").unwrap();
        let multipart_body =
            "--X\r\nContent-Disposition: form-data; name=\"_scxmleventname\"\r\n\r\n\
             test\r\n--X\r\nContent-Disposition: form-data; name=\"k\"\r\n\r\n1\r\n--X--\r\n";

        for (query, content_type, body, name, content, params) in [
            (
                "",
                Some(ContentType::Form),
                "_scxmleventname=test&k=a+b&l=%C3%A4",
                "test",
                None,
                vec![("k", "a b"), ("l", "\u{e4}")],
            ),
            (
                "",
                Some(multipart),
                multipart_body,
                "test",
                None,
                vec![("k", "1")],
            ),
            // W3C: Without name, the HTTP method is used.
            (
                "",
                Some(ContentType::Form),
                "k=1",
                "HTTP.POST",
                None,
                vec![("k", "1")],
            ),
            ("", None, "", "HTTP.POST", None, vec![]),
            // Sent by older versions
            (
                "",
                Some(ContentType::Form),
                "_scxmleventname=",
                "HTTP.POST",
                None,
                vec![],
            ),
            (
                "",
                Some(ContentType::Form),
                "_scxmleventname=test&_content=some+text",
                "test",
                Some("some text"),
                vec![],
            ),
            // Other types are not modified.
            (
                "?_scxmleventname=my+event",
                Some(ContentType::Plain),
                "a+b & c = \u{e4}\n",
                "my event",
                Some("a+b & c = \u{e4}\n"),
                vec![],
            ),
            (
                "",
                Some(ContentType::JSON),
                "{ \"k\" : 1 }",
                "HTTP.POST",
                Some("{ \"k\" : 1 }"),
                vec![],
            ),
        ] {
            let mut request = client.post(format!("/scxml/1{}", query)).body(body);
            if let Some(content_type) = content_type {
                request = request.header(content_type);
            }
            assert_eq!(request.dispatch().status(), Status::Ok, "{}", body);
            let event = receiver.recv_timeout(Duration::from_secs(5)).unwrap();
            assert_eq!(event.name, name, "{}", body);
            assert_eq!(event.content_is_text, content.is_some(), "{}", body);
            assert_eq!(
                event.content.as_ref().map(|c| c.to_string()),
                content.map(|c| c.to_string()),
                "{}",
                body
            );
            let params: Vec<(String, String)> = params
                .iter()
                .map(|(name, value)| (name.to_string(), value.to_string()))
                .collect();
            assert_eq!(get_params(&event), params, "{}", body);
        }

        // W3C: If the message can't be formed into an event, an error code has to be returned.
        let too_large = "x".repeat(100_000);
        for (uri, body, status) in [
            ("/scxml/2", "text", Status::BadRequest),
            ("/scxml/1", too_large.as_str(), Status::PayloadTooLarge),
        ] {
            let request = client.post(uri).header(ContentType::Plain).body(body);
            assert_eq!(request.dispatch().status(), status);
        }

        // The name can be part of the query or of the form.
        for name in [EVENT_CANCEL_SESSION, EVENT_WAKE_UP] {
            let parameter = format!("{}={}", SCXML_EVENT_NAME, name);
            for (uri, content_type, body) in [
                (
                    format!("/scxml/1?{}", parameter),
                    ContentType::Plain,
                    "text",
                ),
                (
                    "/scxml/1".to_string(),
                    ContentType::Form,
                    parameter.as_str(),
                ),
            ] {
                let request = client.post(uri).header(content_type).body(body);
                assert_eq!(request.dispatch().status(), Status::BadRequest, "{}", name);
            }
        }
        assert!(receiver.try_recv().is_err());
    }

    /// Two servers in parallel, the messages have to reach the matching one.
    #[test]
    fn server_uses_the_given_port() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        // Both listeners have to exist at the same time to get different ports.
        let listeners = [0, 1].map(|_| TcpListener::bind("127.0.0.1:0").unwrap());
        let ports = listeners.map(|listener| listener.local_addr().unwrap().port());
        let mut servers = ports.map(|port| {
            let (state, receiver) = new_state_with_session();
            let address = IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1));
            let processor = runtime.block_on(BasicHTTPEventIOProcessor::new(
                address,
                "127.0.0.1",
                port,
                state,
            ));
            assert_eq!(
                processor.get_location(1),
                format!("http://127.0.0.1:{}/scxml/1", port)
            );
            (processor, receiver)
        });
        for (index, (processor, receiver)) in servers.iter_mut().enumerate() {
            let content = format!("to server {}", index);
            // The server is started in the background.
            let start = Instant::now();
            let mut sent = false;
            while !sent && start.elapsed() < Duration::from_secs(10) {
                let mut event = Event::new_simple("test");
                event.content = Some(Data::String(content.clone()));
                let target = processor.get_location(1);
                sent = processor.send(&new_global_data(), target.as_str(), event);
                if !sent {
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
            assert!(sent, "Server {} is not reachable", index);
            let event = receiver.recv_timeout(Duration::from_secs(5)).unwrap();
            assert_eq!(event.name, "test");
            assert_eq!(event.content.unwrap().to_string(), content);
        }
        for (processor, _) in &mut servers {
            processor.shutdown();
        }
    }

    /// The option has to be passed from the executor to the processor.
    #[test]
    fn redirected_events_are_not_lost() {
        let (uri, _requests) =
            start_server("307 Temporary Redirect\r\nLocation: http://127.0.0.1:1/");
        let global = new_global_data();
        let event = Event::new_simple("test");
        assert!(!new_processor().send(&global, &uri, event));
        let error = global.lock().unwrap().internalQueue.dequeue();
        assert_eq!(error.name, "error.communication");
    }

    #[cfg(feature = "xml")]
    #[test]
    fn targets_are_limited() {
        let send = |limits: AccessLimits, target: &str| {
            let mut executor = FsmExecutor::new_without_io_processor();
            executor.access_limits = limits;
            let global = new_global_data();
            global.lock().unwrap().executor = Some(Box::new(executor));
            let event = Event::new_simple("test");
            let is_sent = new_processor().send(&global, target, event);
            let mut guard = global.lock().unwrap();
            assert_eq!(guard.internalQueue.isEmpty(), is_sent);
            if !is_sent {
                let error = guard.internalQueue.dequeue();
                assert_eq!(error.name, "error.communication");
            }
            is_sent
        };
        assert!(!send(AccessLimits::strict(), "http://example.invalid/"));

        // The event was received, but the redirection is only followed without limits.
        for (limits, is_followed) in [
            (AccessLimits::strict(), false),
            (AccessLimits::unlimited(), true),
        ] {
            let (other, other_requests) = start_server("200 OK");
            let status: &'static str = format!("303 See Other\r\nLocation: {}", other).leak();
            let (uri, requests) = start_server(status);
            assert!(send(limits, &uri));
            assert!(requests.try_recv().is_ok());
            assert_eq!(other_requests.try_recv().is_ok(), is_followed);
        }
    }

    #[test]
    fn send_stops_after_the_timeout() {
        let mut executor = FsmExecutor::new_without_io_processor();
        executor.add_processor(Box::new(new_processor()));
        let options = HashMap::from([(HTTP_TIMEOUT_OPTION, "0.4".to_string())]);
        executor.set_global_options_from_arguments(&options);
        let processors = executor.state.lock().unwrap().processors.clone();
        let processor = processors.last().unwrap();
        let copy = processor.lock().unwrap().get_copy();

        // Accepts the connection, but never answers.
        let silent = TcpListener::bind("127.0.0.1:0").unwrap();
        // Windows needs 2 seconds to reject a connection.
        let closed = TcpListener::bind("127.0.0.1:0").unwrap();
        let [silent_uri, closed_uri] =
            [&silent, &closed].map(|l| format!("http://{}/", l.local_addr().unwrap()));
        drop(closed);

        for processor in [processor, &Arc::new(Mutex::new(copy))] {
            for uri in [&silent_uri, &closed_uri] {
                let global = new_global_data();
                let start = Instant::now();
                let event = Event::new_simple("test");
                assert!(!processor.lock().unwrap().send(&global, uri, event));
                let duration = start.elapsed();
                assert!(duration < Duration::from_millis(1800), "{:?}", duration);
                if *uri == silent_uri {
                    assert!(duration >= Duration::from_millis(300), "{:?}", duration);
                }
                let mut guard = global.lock().unwrap();
                assert_eq!(guard.internalQueue.dequeue().name, "error.communication");
                assert!(guard.internalQueue.isEmpty());
            }
        }
    }

    /// Sessions share the processor, but only the sending session has to wait for a slow server.
    #[test]
    #[cfg(all(feature = "xml", feature = "RfsmExpressionModel"))]
    fn slow_server_does_not_block_other_sessions() {
        let mut processor = new_processor();
        processor.timeout = Some(Duration::from_secs(3));
        let mut executor = FsmExecutor::new_without_io_processor();
        executor.add_processor(Box::new(processor));
        let mut start_session = |uri: &str, delay: &str| {
            let xml = format!(
                "<scxml initial='s0' datamodel='rfsm-expression'><state id='s0'>
                   <onentry><send event='e' type='basichttp' target='{}' {}/></onentry>
                   <transition event='error.communication' target='end'/>
                 </state><final id='end'/></scxml>",
                uri, delay
            );
            let session = executor.execute_with_data_from_xml(
                &xml,
                ActionWrapper::new(),
                &[],
                None,
                &String::new(),
                FinishMode::DISPOSE,
                #[cfg(feature = "Trace")]
                TraceMode::NONE,
            );
            session.unwrap().thread.unwrap()
        };

        // Accepts the connections, but never answers.
        let silent = TcpListener::bind("127.0.0.1:0").unwrap();
        let silent_uri = format!("http://{}/", silent.local_addr().unwrap());
        let (sender, connected) = channel();
        std::thread::spawn(move || {
            for stream in silent.incoming() {
                let _ = sender.send(stream);
            }
        });
        let start = Instant::now();
        let waiting_session = start_session(&silent_uri, "");
        let connection1 = connected.recv_timeout(Duration::from_secs(10)).unwrap();
        start_session(&silent_uri, "delay='1ms'");
        let connection2 = connected.recv_timeout(Duration::from_secs(10)).unwrap();

        let (uri, receiver) = start_server("200 OK");
        start_session(&uri, "");
        receiver.recv_timeout(Duration::from_secs(10)).unwrap();
        let duration = start.elapsed();
        assert!(duration < Duration::from_millis(2500), "{:?}", duration);

        // The sending session waits and gets the error.
        waiting_session.join().unwrap();
        assert!(start.elapsed() >= Duration::from_millis(2500));
        drop((connection1, connection2));
    }

    /// Creates an executor with the options and returns the location of session #1.
    fn new_executor(
        runtime: &tokio::runtime::Runtime,
        options: &[(&'static str, &str)],
    ) -> Result<(FsmExecutor, String), String> {
        let options: HashMap<&str, String> = options
            .iter()
            .map(|(name, value)| (*name, value.to_string()))
            .collect();
        let executor = runtime.block_on(FsmExecutor::new_with_options(&options))?;
        let processor = executor.state.lock().unwrap().processors[0].clone();
        let location = processor.lock().unwrap().get_location(1);
        Ok((executor, location))
    }

    #[test]
    fn port_is_an_option() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let free_port = |listener: TcpListener| listener.local_addr().unwrap().port();
        let port = free_port(TcpListener::bind("127.0.0.1:0").unwrap());

        let (mut executor, location) = new_executor(
            &runtime,
            &[
                (HTTP_PORT_OPTION, &port.to_string()),
                (HTTP_TIMEOUT_OPTION, "2"),
                (ERROR_LIMIT_OPTION, "3"),
            ],
        )
        .unwrap();
        assert_eq!(location, format!("http://127.0.0.1:{}/scxml/1", port));
        assert_eq!(executor.state.lock().unwrap().error_limit, 3);
        // The server is reachable at once.
        std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();

        // The port is in use now.
        let in_use = format!("The HTTP port {} is already in use", port);
        let message = new_executor(&runtime, &[(HTTP_PORT_OPTION, &port.to_string())])
            .err()
            .unwrap();
        assert!(message.starts_with(&in_use), "{}", message);

        // Without options for the executor, this is only logged.
        let address = IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1));
        let state = FsmExecutor::new_without_io_processor().state;
        let mut processor = runtime.block_on(BasicHTTPEventIOProcessor::new(
            address,
            "127.0.0.1",
            port,
            state,
        ));
        assert_eq!(processor.get_location(1), location);
        processor.shutdown();
        executor.shutdown();

        // Any free port
        let (mut executor, location) = new_executor(&runtime, &[(HTTP_PORT_OPTION, "0")]).unwrap();
        let port = location
            .strip_prefix("http://127.0.0.1:")
            .and_then(|location| location.strip_suffix("/scxml/1"))
            .map(|port| port.parse::<u16>().unwrap())
            .unwrap();
        std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        executor.shutdown();
    }

    #[test]
    fn port_option_is_checked() {
        for (value, port) in [("5556", 5556), (" 80 ", 80), ("0", 0), ("65535", 65535)] {
            assert_eq!(parse_http_port(value), Ok(port));
        }
        let runtime = tokio::runtime::Runtime::new().unwrap();
        for value in ["", "abc", "-1", "65536", "55.5", "127.0.0.1:80"] {
            let message = new_executor(&runtime, &[(HTTP_PORT_OPTION, value)])
                .err()
                .unwrap();
            assert!(message.contains(HTTP_PORT_OPTION), "{}", message);
        }
        // The other options are checked too.
        for option in [HTTP_TIMEOUT_OPTION, ERROR_LIMIT_OPTION] {
            let message = new_executor(&runtime, &[(HTTP_PORT_OPTION, "0"), (option, "abc")])
                .err()
                .unwrap();
            assert!(message.contains(option), "{}", message);
        }
        // Too late
        assert!(new_processor()
            .set_option(HTTP_PORT_OPTION, "5556")
            .is_err());
    }

    #[test]
    fn timeout_option_is_checked() {
        let mut processor = new_processor();
        for (value, expected) in [
            ("5", Some(Duration::from_secs(5))),
            (" 0.25 ", Some(Duration::from_millis(250))),
            ("0", None),
        ] {
            assert_eq!(processor.set_option(HTTP_TIMEOUT_OPTION, value), Ok(()));
            assert_eq!(processor.timeout, expected);
        }
        processor.timeout = Some(HTTP_DEFAULT_TIMEOUT);
        for value in ["", "abc", "10s", "-1", "NaN", "inf", "1e30"] {
            let result = processor.set_option(HTTP_TIMEOUT_OPTION, value);
            assert!(result.is_err(), "{}", value);
            assert_eq!(processor.timeout, Some(HTTP_DEFAULT_TIMEOUT));
        }
        // Options of others
        assert_eq!(processor.set_option("trace", "all"), Ok(()));
    }

    #[test]
    fn failed_send_raises_one_error() {
        let mut processor = new_processor();
        // Nobody listens at this port after the listener was dropped.
        let closed = format!(
            "http://{}/",
            TcpListener::bind("127.0.0.1:0")
                .unwrap()
                .local_addr()
                .unwrap()
        );
        for (target, expected_error) in [
            (start_server("200 OK").0, None),
            (start_server("204 No Content").0, None),
            (String::new(), Some("error.communication")),
            (closed, Some("error.communication")),
            (
                start_server("400 Bad Request").0,
                Some("error.communication"),
            ),
            (
                start_server("500 Internal Server Error").0,
                Some("error.communication"),
            ),
            // W3C: Illegal targets result in "error.execution".
            ("no uri".to_string(), Some("error.execution")),
            ("ftp://localhost/".to_string(), Some("error.execution")),
        ] {
            let global = new_global_data();
            let mut event = Event::new_simple("test");
            event.sendid = Some("id1".to_string());

            let result = processor.send(&global, target.as_str(), event);

            assert_eq!(result, expected_error.is_none(), "{}", target);
            let mut guard = global.lock().unwrap();
            if let Some(name) = expected_error {
                assert!(!guard.internalQueue.isEmpty(), "No error for '{}'", target);
                let error = guard.internalQueue.dequeue();
                assert_eq!(error.name, name, "{}", target);
                assert_eq!(error.sendid, Some("id1".to_string()), "{}", target);
            }
            assert!(guard.internalQueue.isEmpty(), "{}", target);
        }
    }
}
