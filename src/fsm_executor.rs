//! Helper module to maintain FSM sessions.\

extern crate core;

use std::collections::HashMap;
use std::fmt::{Display, Formatter};
#[cfg(feature = "serializer")]
use std::fs::File;
#[cfg(feature = "serializer")]
use std::io::BufReader;
#[cfg(feature = "BasicHttpEventIOProcessor")]
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{SendError, Sender};
use std::sync::{Arc, Condvar, LockResult, Mutex, MutexGuard};
#[cfg(feature = "xml")]
use std::time::Duration;

#[cfg(feature = "xml")]
use crate::access_limits::AccessLimits;
use crate::actions::ActionWrapper;
#[cfg(feature = "Debug")]
use crate::common::debug;
#[cfg(all(feature = "WebSocketEventIOProcessor", not(target_arch = "wasm32")))]
use crate::common::error;
use crate::datamodel::DATAMODEL_OPTION_PREFIX;
#[cfg(feature = "WebSocketEventIOProcessor")]
use crate::datamodel::SCXML_EVENT_PROCESSOR;
#[cfg(feature = "WebSocketEventIOProcessor")]
use crate::event_io_processor::host_connections::{HostConnectionOptions, HostConnections};
#[cfg(feature = "BasicHttpEventIOProcessor")]
use crate::event_io_processor::http_event_io_processor::{
    parse_http_port, BasicHTTPEventIOProcessor, HTTP_DEFAULT_PORT, HTTP_PORT_OPTION,
};
#[cfg(feature = "WebSocketEventIOProcessor")]
use crate::event_io_processor::remote_events::RemoteEndpoint;
use crate::event_io_processor::scxml_event_io_processor::ScxmlEventIOProcessor;
#[cfg(all(feature = "WebSocketEventIOProcessor", not(target_arch = "wasm32")))]
use crate::event_io_processor::websocket::{
    WebSocketEndpoint, WebSocketOptions, WS_PORT_OPTION, WS_TOKEN_OPTION,
};
use crate::event_io_processor::EventIOProcessor;
use crate::fsm;
use crate::fsm::Fsm;
use crate::fsm::{
    check_datamodel, parse_error_limit, Event, FinishMode, InvokeId, ParamPair, ScxmlSession,
    SessionId, DEFAULT_ERROR_LIMIT, ERROR_LIMIT_OPTION,
};
use crate::host_loop::StartQueue;
#[cfg(feature = "xml")]
use crate::scxml_reader;
#[cfg(feature = "xml")]
use crate::scxml_reader::include_path_from_arguments;
#[cfg(feature = "serializer")]
use crate::serializer::default_protocol_reader::DefaultProtocolReader;
#[cfg(feature = "serializer")]
use crate::serializer::fsm_reader::FsmReader;
use crate::source_file::{name_of_file, SourceFile};
#[cfg(feature = "Trace")]
use crate::tracer::TraceMode;

/// Address of the HTTP server.
#[cfg(feature = "BasicHttpEventIOProcessor")]
const HTTP_ADDRESS: IpAddr = IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1));

/// Host name for the location of the HTTP server.\
/// Not "localhost", as clients possibly try IPv6 first. On Windows this delays each message by
/// about 2 seconds.
#[cfg(feature = "BasicHttpEventIOProcessor")]
const HTTP_LOCATION_NAME: &str = "127.0.0.1";

pub struct ExecutorState {
    pub processors: Vec<Arc<Mutex<Box<dyn EventIOProcessor>>>>,
    pub sessions: HashMap<SessionId, ScxmlSession>,
    pub datamodel_options: HashMap<String, String>,
    /// See [ERROR_LIMIT_OPTION].
    pub error_limit: u32,
    /// See [set_session_name](FsmExecutor::set_session_name).
    session_names: HashMap<SessionId, String>,
    /// Set if the sessions have no own threads.
    pub(crate) host_loop: Option<StartQueue>,
}

impl Default for ExecutorState {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone)]
pub struct ExecutorStateArc {
    pub arc: Arc<Mutex<ExecutorState>>,
    /// Is notified after a session was removed.
    session_removed: Arc<Condvar>,
}

pub type RunId = u32;

/// A session that was started by a server, with all sessions that are invoked by it.
#[derive(Debug)]
pub(crate) struct Run {
    pub id: RunId,
    /// Only modified while the executor state is locked.
    stopped: AtomicBool,
}

impl Run {
    #[cfg(feature = "xml")]
    pub fn new(id: RunId) -> Run {
        Run {
            id,
            stopped: AtomicBool::new(false),
        }
    }

    pub fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Relaxed)
    }
}

impl ExecutorStateArc {
    fn new() -> ExecutorStateArc {
        ExecutorStateArc {
            arc: Arc::new(Mutex::new(ExecutorState::new())),
            session_removed: Arc::default(),
        }
    }

    fn print(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self.arc.try_lock() {
            Ok(val) => {
                write!(f, "#{} Sessions", val.sessions.len())
            }
            Err(_) => {
                write!(f, "<locked arc>")
            }
        }
    }

    pub fn lock(&self) -> LockResult<MutexGuard<'_, ExecutorState>> {
        self.arc.lock()
    }

    /// Has to be called after the end of a session.
    pub(crate) fn remove_session(&self, session_id: SessionId) {
        // This is also called after a panic.
        let mut state = self.arc.lock().unwrap_or_else(|e| e.into_inner());
        state.sessions.remove(&session_id);
        state.session_names.remove(&session_id);
        self.session_removed.notify_all();
    }
}

impl Display for ExecutorStateArc {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        self.print(f)
    }
}

impl std::fmt::Debug for ExecutorStateArc {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        self.print(f)
    }
}

impl ExecutorState {
    pub fn new() -> ExecutorState {
        ExecutorState {
            processors: Vec::new(),
            sessions: HashMap::new(),
            datamodel_options: HashMap::new(),
            error_limit: DEFAULT_ERROR_LIMIT,
            session_names: HashMap::new(),
            // There are no threads in browsers. The sessions start as soon as there is a loop.
            host_loop: cfg!(target_arch = "wasm32").then(StartQueue::default),
        }
    }

    /// Finds the active session with this name.
    #[cfg(feature = "WebSocketEventIOProcessor")]
    pub(crate) fn session_by_name(&self, name: &str) -> Result<SessionId, String> {
        let mut sessions = self.sessions_by_name(name);
        match (sessions.next(), sessions.next()) {
            (Some(id), None) => Ok(id),
            (None, _) => Err(format!("There is no session with the name '{}'", name)),
            _ => Err(format!("Several sessions have the name '{}'", name)),
        }
    }

    /// Finds all active sessions with this name.
    #[cfg(any(feature = "WebSocketEventIOProcessor", feature = "xml"))]
    pub(crate) fn sessions_by_name<'a>(
        &'a self,
        name: &'a str,
    ) -> impl Iterator<Item = SessionId> + 'a {
        self.session_names
            .iter()
            .filter(move |(id, session_name)| {
                *session_name == name
                    && self
                        .sessions
                        .get(id)
                        .is_some_and(|session| !session.cancel_requested.load(Ordering::Relaxed))
            })
            .map(|(id, _)| *id)
    }
}

/// Checks a name that is chosen for a session by the user. It can be used in addresses without any
/// encoding.
pub fn check_session_name(name: &str) -> Result<(), String> {
    let is_legal = |c: char| c.is_alphanumeric() || "_-.".contains(c);
    if name.is_empty() || !name.chars().all(is_legal) {
        return Err(format!(
            "Illegal name '{}', only letters, digits, '_', '-' and '.' are possible",
            name
        ));
    }
    Ok(())
}

/// Splits an argument like "bernd=light.scxml" into the name of the session and the file.\
/// Returns no name if there is none, also if there is a file with exactly this name.
pub fn split_session_name(argument: &str) -> (Option<&str>, &str) {
    match argument.split_once('=') {
        Some((name, file))
            if !file.is_empty()
                && check_session_name(name).is_ok()
                && !Path::new(argument).exists() =>
        {
            (Some(name), file)
        }
        _ => (None, argument),
    }
}

/// Executes FSMs, by default in separate threads. For sessions without threads see
/// [HostLoop](crate::host_loop::HostLoop).\
/// This class maintains IO Processors used by the FSMs and running sessions.
#[derive(Clone)]
pub struct FsmExecutor {
    pub state: ExecutorStateArc,
    pub include_paths: Vec<PathBuf>,
    /// The file of the FSM that uses this executor. Relative paths of invoked FSMs start here.\
    /// None if no FSM uses it or if the file is unknown.
    pub(crate) source_file: Option<SourceFile>,
    /// Invoked FSMs are part of the same run.
    pub(crate) run: Option<Arc<Run>>,
    /// Invoked FSMs have the same limits.
    #[cfg(feature = "xml")]
    pub(crate) access_limits: AccessLimits,
}

impl FsmExecutor {
    pub fn add_processor(&mut self, processor: Box<dyn EventIOProcessor>) {
        self.state
            .lock()
            .unwrap()
            .processors
            .push(Arc::new(Mutex::new(processor)));
    }

    /// Creates an executor without any processor.
    fn new_empty() -> FsmExecutor {
        FsmExecutor {
            state: ExecutorStateArc::new(),
            include_paths: Vec::new(),
            source_file: None,
            run: None,
            #[cfg(feature = "xml")]
            access_limits: AccessLimits::unlimited(),
        }
    }

    /// What the FSMs of this executor can use.
    #[cfg(feature = "xml")]
    pub fn access_limits(&self) -> &AccessLimits {
        &self.access_limits
    }

    pub fn new_without_io_processor() -> FsmExecutor {
        let mut e = Self::new_empty();
        e.add_processor(Box::new(ScxmlEventIOProcessor::new()));
        e
    }

    /// Creates an executor with all Event I/O Processors of the active features.\
    /// The HTTP server uses the default port. If it can't be started, this is only logged. Use
    /// [new_with_options](Self::new_with_options) for another port or to get an error.\
    /// Other programs can only answer to events, see [use_websocket](Self::use_websocket).
    pub async fn new_with_io_processor() -> FsmExecutor {
        let mut e = Self::new_empty();
        #[cfg(feature = "BasicHttpEventIOProcessor")]
        {
            let processor = BasicHTTPEventIOProcessor::new(
                HTTP_ADDRESS,
                HTTP_LOCATION_NAME,
                HTTP_DEFAULT_PORT,
                e.state.clone(),
            );
            e.add_processor(Box::new(processor.await));
        }
        e.add_other_processors();
        #[cfg(all(feature = "WebSocketEventIOProcessor", not(target_arch = "wasm32")))]
        if let Err(message) = e.use_websocket(WebSocketOptions::default()) {
            error!("{}", message);
        }
        e
    }

    /// Creates an executor with all Event I/O Processors of the active features and sets the
    /// options, see [set_global_options_from_arguments](Self::set_global_options_from_arguments).
    /// With feature "BasicHttpEventIOProcessor", "http:port" is supported too. With feature
    /// "WebSocketEventIOProcessor" also "ws:port" and "ws:token".\
    /// Returns an error message if the value of an option is illegal or if a server can't be
    /// started, e.g. because the port is already in use.
    pub async fn new_with_options(
        named_arguments: &HashMap<&str, String>,
    ) -> Result<FsmExecutor, String> {
        let mut e = Self::new_empty();
        #[allow(unused_mut)]
        let mut options = named_arguments.clone();
        #[cfg(feature = "BasicHttpEventIOProcessor")]
        {
            // The server can't change the port later, so it's not a global option.
            let port = match options.remove(HTTP_PORT_OPTION) {
                None => HTTP_DEFAULT_PORT,
                Some(value) => parse_http_port(&value)?,
            };
            let processor = BasicHTTPEventIOProcessor::try_new(
                HTTP_ADDRESS,
                HTTP_LOCATION_NAME,
                port,
                e.state.clone(),
            );
            e.add_processor(Box::new(processor.await?));
        }
        e.add_other_processors();
        #[cfg(all(feature = "WebSocketEventIOProcessor", not(target_arch = "wasm32")))]
        {
            let result = WebSocketOptions::from_arguments(&options)
                .and_then(|options| e.use_websocket(options));
            if let Err(message) = result {
                e.shutdown();
                return Err(message);
            }
            options.remove(WS_PORT_OPTION);
            options.remove(WS_TOKEN_OPTION);
        }
        if let Err(message) = e.set_global_options(&options) {
            e.shutdown();
            return Err(message);
        }
        Ok(e)
    }

    /// Adds all processors except HTTP.
    fn add_other_processors(&mut self) {
        self.add_processor(Box::new(ScxmlEventIOProcessor::new()));
    }

    /// Sessions can exchange events with sessions of other programs, see doc/EventProtocol.md.\
    /// Has to be called before sessions are started. Sessions that are already active are not
    /// affected.\
    /// Returns the endpoint, e.g. to get the used port.
    #[cfg(all(feature = "WebSocketEventIOProcessor", not(target_arch = "wasm32")))]
    pub fn use_websocket(
        &mut self,
        options: WebSocketOptions,
    ) -> Result<Arc<WebSocketEndpoint>, String> {
        let endpoint = Arc::new(WebSocketEndpoint::start(options, &self.state)?);
        self.use_endpoint(endpoint.clone());
        Ok(endpoint)
    }

    /// Exchanges events with the sessions of other programs by sockets of the host, e.g. of a web
    /// page. Has to be called before the first session is started, running sessions are not
    /// affected.
    #[cfg(feature = "WebSocketEventIOProcessor")]
    pub fn use_host_connections(
        &mut self,
        options: HostConnectionOptions,
    ) -> Result<Arc<HostConnections>, String> {
        let connections = Arc::new(HostConnections::new(options, &self.state)?);
        self.use_endpoint(connections.clone());
        Ok(connections)
    }

    #[cfg(feature = "WebSocketEventIOProcessor")]
    fn use_endpoint(&mut self, endpoint: Arc<dyn RemoteEndpoint>) {
        let processor: Box<dyn EventIOProcessor> =
            Box::new(ScxmlEventIOProcessor::new_with_endpoint(endpoint));
        let processor = Arc::new(Mutex::new(processor));
        let mut processors = self.state.lock().unwrap().processors.clone();
        // The state must not be locked while a processor is locked.
        let is_scxml = |p: &Arc<Mutex<Box<dyn EventIOProcessor>>>| {
            p.lock()
                .unwrap()
                .get_types()
                .contains(&SCXML_EVENT_PROCESSOR)
        };
        match processors.iter().position(is_scxml) {
            Some(index) => processors[index] = processor,
            None => processors.push(processor),
        }
        self.state.lock().unwrap().processors = processors;
    }

    /// Sets the name that other programs can use to address a session, e.g. "light" for
    /// "ws://127.0.0.1:5600/light". If several active sessions have the same name, they can't be
    /// addressed by it.\
    /// By default, [execute](Self::execute) uses the file name without the extension. Invoked
    /// sessions have no name.
    pub fn set_session_name(&self, session_id: SessionId, name: &str) {
        let mut state = self.state.lock().unwrap();
        // Otherwise the session has already ended.
        if state.sessions.contains_key(&session_id) {
            state.session_names.insert(session_id, name.to_string());
        }
    }

    #[cfg(feature = "xml")]
    pub fn set_include_paths_from_arguments(
        &mut self,
        named_arguments: &HashMap<&'static str, String>,
    ) {
        self.set_include_paths(&include_path_from_arguments(named_arguments));
    }

    /// Sets the options for sessions, datamodels and Event I/O Processors. Ignores all other
    /// arguments.\
    /// Panics if the value of an option is illegal.
    pub fn set_global_options_from_arguments(&mut self, named_arguments: &HashMap<&str, String>) {
        if let Err(message) = self.set_global_options(named_arguments) {
            panic!("{}", message);
        }
    }

    fn set_global_options(
        &mut self,
        named_arguments: &HashMap<&str, String>,
    ) -> Result<(), String> {
        let error_limit = named_arguments
            .get(ERROR_LIMIT_OPTION)
            .map(|value| parse_error_limit(value))
            .transpose()?;
        let processors = {
            let mut guard = self.state.lock().unwrap();
            if let Some(error_limit) = error_limit {
                guard.error_limit = error_limit;
            }
            for (name, value) in named_arguments {
                if let Some(datamodel_option) = name.strip_prefix(DATAMODEL_OPTION_PREFIX) {
                    guard
                        .datamodel_options
                        .insert(datamodel_option.to_string(), value.clone());
                }
            }
            guard.processors.clone()
        };
        // The state must not be locked while a processor is locked.
        for processor in &processors {
            for (name, value) in named_arguments {
                processor.lock().unwrap().set_option(name, value)?;
            }
        }
        Ok(())
    }

    pub fn set_include_paths(&mut self, include_path: &Vec<PathBuf>) {
        for p in include_path {
            self.include_paths.push(p.clone());
        }
    }

    /// Cancels all sessions and stops the I/O-Processors. Doesn't wait for the end of the sessions.
    pub fn shutdown(&mut self) {
        let processors = {
            let mut state = self.state.lock().unwrap();
            for session in state.sessions.values() {
                session.cancel();
            }
            std::mem::take(&mut state.processors)
        };
        // Don't lock a processor while the state is locked, see "start_fsm".
        for pp in processors.iter().rev() {
            pp.lock().unwrap().shutdown();
        }
    }

    /// Loads and starts the specified FSM.
    pub fn execute(
        &mut self,
        uri: &str,
        actions: ActionWrapper,
        #[cfg(feature = "Trace")] trace: TraceMode,
    ) -> Result<ScxmlSession, String> {
        let session = self.execute_with_data(
            uri,
            actions,
            &Vec::new(),
            None,
            &"".to_string(),
            #[cfg(feature = "Trace")]
            trace,
        )?;
        self.set_session_name(session.session_id, name_of_file(uri));
        Ok(session)
    }

    /// Loads and starts the specified FSM with some data set.\
    /// Normally used if a child-FSM is started from a parent FSM.\
    /// invoke_id - Empty if the session is not started by an \<invoke\>.
    pub fn execute_with_data(
        &mut self,
        uri: &str,
        actions: ActionWrapper,
        data: &[ParamPair],
        parent: Option<SessionId>,
        invoke_id: &InvokeId,
        #[cfg(feature = "Trace")] trace: TraceMode,
    ) -> Result<ScxmlSession, String> {
        let mut fsm = self.load(uri)?;
        fsm.caller_invoke_id = Some(invoke_id.clone()).filter(|id| !id.is_empty());
        fsm.parent_session_id = parent;
        Ok(fsm::start_fsm_with_data(
            fsm,
            actions,
            Box::new(self.clone()),
            data,
            #[cfg(feature = "Trace")]
            trace,
        ))
    }

    /// The sessions that are started from now on have no own threads. Returns the queue for them.
    pub(crate) fn use_host_loop(&self) -> StartQueue {
        let mut state = self.state.lock().unwrap();
        state.host_loop.get_or_insert_default().clone()
    }

    /// True if the sessions have no own threads.
    #[cfg(feature = "xml")]
    pub(crate) fn has_host_loop(&self) -> bool {
        self.state.lock().unwrap().host_loop.is_some()
    }

    /// Loads an FSM without starting it.
    pub(crate) fn load(&self, uri: &str) -> Result<Box<Fsm>, String> {
        #[allow(unused_variables)]
        let extension = uri.rsplit('.').next().unwrap_or_default();

        #[allow(unused_mut)]
        let mut sm: Result<Box<Fsm>, String> = Err(format!(
            "Files of type '{}' are not supported, check the features \"xml\" and \"serializer\"",
            extension
        ));

        // Use reader to parse the scxml file:
        #[cfg(feature = "xml")]
        if extension.eq_ignore_ascii_case("scxml") || extension.eq_ignore_ascii_case("xml") {
            #[cfg(feature = "Debug")]
            debug!("Loading FSM from XML {}", uri);
            sm = scxml_reader::parse_for_session(
                uri,
                self.source_file.as_ref(),
                &self.include_paths,
                &self.access_limits,
            );
        }

        #[cfg(feature = "serializer")]
        if extension.eq_ignore_ascii_case("rfsm") {
            #[cfg(feature = "Debug")]
            debug!("Loading FSM from binary {}", uri);
            // @TODO: will not work for urls.
            sm = self.read_binary(uri);
        }

        sm = sm.and_then(|fsm| check_datamodel(&fsm.datamodel).map(|_| fsm));
        match &mut sm {
            Ok(fsm) => fsm.file = Some(uri.to_string()),
            #[allow(unused_variables)]
            Err(message) => {
                #[cfg(feature = "Debug")]
                debug!("Error: {}", message);
            }
        }
        sm
    }

    #[cfg(feature = "serializer")]
    fn read_binary(&self, path: &str) -> Result<Box<Fsm>, String> {
        #[cfg(feature = "xml")]
        let is_unlimited = self.access_limits == AccessLimits::unlimited();
        #[cfg(not(feature = "xml"))]
        let is_unlimited = true;
        let file = if self.source_file.is_none() && is_unlimited {
            PathBuf::from(path)
        } else {
            let containing_file = self.source_file.as_ref();
            #[cfg(feature = "xml")]
            let file =
                self.access_limits
                    .resolve(path, containing_file, true, &self.include_paths)?;
            #[cfg(not(feature = "xml"))]
            let file = SourceFile::resolve(path, containing_file, true, &self.include_paths)?;
            match file {
                SourceFile::Local(file) => file,
                SourceFile::Package(_, name) => {
                    return Err(format!("'{}': Packages can't contain binary FSMs", name))
                }
            }
        };
        let f = File::open(&file).map_err(|err| err.to_string())?;
        let protocol = DefaultProtocolReader::new(BufReader::new(f));
        let mut fsm = FsmReader::new(Box::new(protocol)).read()?;
        fsm.source_file = Some(SourceFile::Local(file));
        Ok(fsm)
    }

    /// Loads and starts the specified FSM with some data set.\
    /// Normally used if a child-FSM is started from a parent FSM, in this case via inline content.
    #[allow(clippy::too_many_arguments)]
    #[allow(unused_variables)]
    pub fn execute_with_data_from_xml(
        &mut self,
        xml: &str,
        actions: ActionWrapper,
        data: &[ParamPair],
        parent: Option<SessionId>,
        invoke_id: &InvokeId,
        finish_mode: FinishMode,
        #[cfg(feature = "Trace")] trace: TraceMode,
    ) -> Result<ScxmlSession, String> {
        #[cfg(feature = "Debug")]
        debug!("Loading FSM from XML");

        // Use reader to parse the XML:
        #[cfg(feature = "xml")]
        let sm = scxml_reader::parse_content(
            xml.to_string(),
            self.source_file.as_ref(),
            &self.include_paths,
            &self.access_limits,
        );
        #[cfg(not(feature = "xml"))]
        let sm: Result<Box<Fsm>, String> =
            Err("XML is not supported, check the feature \"xml\"".to_string());

        match sm.and_then(|fsm| check_datamodel(&fsm.datamodel).map(|_| fsm)) {
            Ok(mut fsm) => {
                fsm.caller_invoke_id = Some(invoke_id.clone()).filter(|id| !id.is_empty());
                fsm.parent_session_id = parent;
                let session = fsm::start_fsm_with_data_and_finish_mode(
                    fsm,
                    actions.get_copy(),
                    Box::new(self.clone()),
                    data,
                    finish_mode,
                    #[cfg(feature = "Trace")]
                    trace,
                );
                Ok(session)
            }
            Err(message) => Err(message),
        }
    }

    /// Called by FSM after session ends and FinishMode::DISPOSE.
    pub fn remove_session(&self, session_id: SessionId) {
        self.state.remove_session(session_id);
    }

    pub(crate) fn run_id(&self) -> Option<RunId> {
        self.run.as_ref().map(|run| run.id)
    }

    /// Sessions can only send events to sessions of the same run.
    pub(crate) fn is_accessible(&self, session_id: SessionId) -> bool {
        self.state
            .lock()
            .unwrap()
            .sessions
            .get(&session_id)
            .is_none_or(|session| session.run_id == self.run_id())
    }

    /// Cancels all sessions of the run, also if they are started later.\
    /// Returns false if the run is already stopped or ended.
    #[cfg(feature = "xml")]
    pub(crate) fn stop_run(&self, run: &Run) -> bool {
        let state = self.state.lock().unwrap();
        let mut sessions = state
            .sessions
            .values()
            .filter(|session| session.run_id == Some(run.id))
            .peekable();
        if sessions.peek().is_none() || run.stopped.swap(true, Ordering::Relaxed) {
            return false;
        }
        sessions.for_each(|session| session.cancel());
        true
    }

    /// Returns true if some session of the run is not ended.
    #[cfg(feature = "xml")]
    pub(crate) fn is_active(&self, run: RunId) -> bool {
        Self::has_session(&self.state.lock().unwrap(), run)
    }

    #[cfg(feature = "xml")]
    fn has_session(state: &ExecutorState, run: RunId) -> bool {
        state.sessions.values().any(|s| s.run_id == Some(run))
    }

    /// Returns false if the timeout is exceeded.
    #[cfg(feature = "xml")]
    pub(crate) fn wait_for_end(&self, run: RunId, timeout: Duration) -> bool {
        let state = self.state.lock().unwrap();
        let (_state, result) = self
            .state
            .session_removed
            .wait_timeout_while(state, timeout, |state| Self::has_session(state, run))
            .unwrap();
        !result.timed_out()
    }

    #[cfg(feature = "xml")]
    pub(crate) fn has_sessions(&self) -> bool {
        !self.state.lock().unwrap().sessions.is_empty()
    }

    /// Waits until all sessions are ended.
    #[cfg(feature = "xml")]
    pub(crate) fn wait_for_all(&self) {
        let state = self.state.lock().unwrap();
        let _state = self
            .state
            .session_removed
            .wait_while(state, |state| !state.sessions.is_empty())
            .unwrap();
    }

    /// Gets a clone of the event-sender of the session.
    pub fn get_session_sender(&self, session_id: SessionId) -> Option<Sender<Box<Event>>> {
        Some(
            self.state
                .lock()
                .unwrap()
                .sessions
                .get(&session_id)?
                .sender
                .clone(),
        )
    }

    /// Sends some event to a session.\
    /// Returns the event as error if the session is unknown or already finished.
    pub fn send_to_session(
        &self,
        session_id: SessionId,
        event: Event,
    ) -> Result<(), SendError<Box<Event>>> {
        match self.get_session_sender(session_id) {
            None => Err(SendError(Box::new(event))),
            Some(sender) => sender.send(Box::new(event)),
        }
    }
}

#[cfg(all(test, feature = "RfsmExpressionModel", feature = "xml"))]
mod tests {
    use std::collections::HashMap;
    #[cfg(all(feature = "RfsmExpressionModel", feature = "xml"))]
    use std::time::{Duration, Instant};

    use crate::actions::ActionWrapper;
    #[cfg(all(feature = "RfsmExpressionModel", feature = "xml"))]
    use crate::fsm::FinishMode;
    use crate::fsm::{parse_error_limit, ERROR_LIMIT_OPTION};
    use crate::fsm_executor::{split_session_name, FsmExecutor};
    use crate::scxml_reader;
    use crate::test::run_test_manual;
    #[cfg(feature = "Trace")]
    use crate::tracer::TraceMode;

    #[test]
    fn names_are_split_from_files() {
        for (argument, expected) in [
            ("bernd=light.scxml", (Some("bernd"), "light.scxml")),
            ("Größe_1.b-c=a=b.scxml", (Some("Größe_1.b-c"), "a=b.scxml")),
            ("light.scxml", (None, "light.scxml")),
            ("=light.scxml", (None, "=light.scxml")),
            ("bernd=", (None, "bernd=")),
            ("C:\\a=b.scxml", (None, "C:\\a=b.scxml")),
            ("sub/a=b.scxml", (None, "sub/a=b.scxml")),
            ("http://h/x.scxml?a=b", (None, "http://h/x.scxml?a=b")),
        ] {
            assert_eq!(split_session_name(argument), expected);
        }
    }

    #[test]
    fn unsupported_files_are_reported() {
        let mut executor = FsmExecutor::new_without_io_processor();
        let result = executor.execute(
            "tests/data/simple.unknown",
            ActionWrapper::new(),
            #[cfg(feature = "Trace")]
            TraceMode::NONE,
        );
        let Err(message) = result else {
            panic!("The file must be rejected");
        };
        assert!(message.contains("'unknown' are not supported"), "{message}");
    }

    /// The session and its child wait for an event that never comes.
    #[cfg(all(feature = "RfsmExpressionModel", feature = "xml"))]
    #[test]
    fn shutdown_cancels_all_sessions() {
        let mut executor = FsmExecutor::new_without_io_processor();
        executor
            .execute_with_data_from_xml(
                "<scxml xmlns='http://www.w3.org/2005/07/scxml' version='1.0' datamodel='rfsm-expression'>\
                 <state id='s'><invoke type='scxml'><content>\
                 <scxml xmlns='http://www.w3.org/2005/07/scxml' version='1.0' datamodel='rfsm-expression'>\
                 <state id='c'/></scxml></content></invoke></state></scxml>",
                ActionWrapper::new(),
                &[],
                None,
                &String::new(),
                FinishMode::DISPOSE,
                #[cfg(feature = "Trace")]
                TraceMode::NONE,
            )
            .unwrap();
        let wait_for = |count: usize| {
            let start = Instant::now();
            while executor.state.lock().unwrap().sessions.len() != count {
                assert!(
                    start.elapsed() < Duration::from_secs(10),
                    "{} sessions",
                    count
                );
                std::thread::sleep(Duration::from_millis(2));
            }
        };
        wait_for(2);
        executor.clone().shutdown();
        wait_for(0);
    }

    #[test]
    fn error_limit_is_an_option() {
        let mut executor = FsmExecutor::new_without_io_processor();
        assert_eq!(executor.state.lock().unwrap().error_limit, 10);
        for (value, expected) in [("0", 0), ("25", 25), (" 7 ", 7)] {
            let options = HashMap::from([(ERROR_LIMIT_OPTION, value.to_string())]);
            executor.set_global_options_from_arguments(&options);
            assert_eq!(executor.state.lock().unwrap().error_limit, expected);
        }
        // Other options don't change the limit.
        let options = HashMap::from([("trace", "all".to_string())]);
        executor.set_global_options_from_arguments(&options);
        assert_eq!(executor.state.lock().unwrap().error_limit, 7);

        for value in ["", "abc", "-1", "1.5", "99999999999"] {
            let result = parse_error_limit(value);
            assert!(result.is_err(), "'{}' results in {:?}", value, result);
        }
    }

    /// Invoked sessions send events while the parent is still starting other sessions and
    /// receives delayed events. This must not result in a deadlock.
    #[test]
    fn sessions_can_send_while_others_are_started() {
        const COUNT: usize = 50;
        let invoke = "<invoke type='scxml'><content>\
            <scxml initial='end' datamodel='rfsm-expression'><final id='end'/></scxml>\
            </content></invoke>";
        let delayed_sends: String = (1..=COUNT)
            .map(|delay| format!("<send event='tick' delay='{}ms'/>", delay))
            .collect();
        let fsm = scxml_reader::parse_from_xml(format!(
            "<scxml initial='main' datamodel='rfsm-expression'>
  <datamodel><data id='open' expr='{}'/></datamodel>
  <state id='main'>
    <onentry>{}</onentry>
    {}
    <transition event='done.invoke' cond='open == 1' target='pass'/>
    <transition event='done.invoke'><assign location='open' expr='open - 1'/></transition>
  </state>
  <final id='pass'/>
</scxml>",
            COUNT,
            delayed_sends,
            invoke.repeat(COUNT)
        ))
        .unwrap();
        assert!(run_test_manual(
            "sessions_can_send_while_others_are_started",
            &HashMap::new(),
            fsm,
            &Vec::new(),
            #[cfg(feature = "Trace")]
            TraceMode::NONE,
            10000,
            &vec!["pass".to_string()],
        ));
    }
}
