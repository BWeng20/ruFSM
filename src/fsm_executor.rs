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
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{SendError, Sender};
use std::sync::{Arc, Condvar, LockResult, Mutex, MutexGuard};
#[cfg(feature = "xml")]
use std::time::Duration;

use crate::actions::ActionWrapper;
#[cfg(feature = "Debug")]
use crate::common::debug;
use crate::datamodel::DATAMODEL_OPTION_PREFIX;
#[cfg(feature = "BasicHttpEventIOProcessor")]
use crate::event_io_processor::http_event_io_processor::{
    parse_http_port, BasicHTTPEventIOProcessor, HTTP_DEFAULT_PORT, HTTP_PORT_OPTION,
};
use crate::event_io_processor::scxml_event_io_processor::ScxmlEventIOProcessor;
use crate::event_io_processor::EventIOProcessor;
use crate::fsm;
use crate::fsm::Fsm;
use crate::fsm::{
    parse_error_limit, Event, FinishMode, InvokeId, ParamPair, ScxmlSession, SessionId,
    DEFAULT_ERROR_LIMIT, ERROR_LIMIT_OPTION,
};
#[cfg(feature = "xml")]
use crate::scxml_reader;
#[cfg(feature = "xml")]
use crate::scxml_reader::include_path_from_arguments;
#[cfg(feature = "serializer")]
use crate::serializer::default_protocol_reader::DefaultProtocolReader;
#[cfg(feature = "serializer")]
use crate::serializer::fsm_reader::FsmReader;
use crate::source_file::SourceFile;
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
        }
    }
}

/// Executed FSM in separate threads.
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
        }
    }

    pub fn new_without_io_processor() -> FsmExecutor {
        let mut e = Self::new_empty();
        e.add_processor(Box::new(ScxmlEventIOProcessor::new()));
        e
    }

    /// Creates an executor with all Event I/O Processors of the active features.\
    /// The HTTP server uses the default port. If it can't be started, this is only logged. Use
    /// [new_with_options](Self::new_with_options) for another port or to get an error.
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
        e
    }

    /// Creates an executor with all Event I/O Processors of the active features and sets the
    /// options, see [set_global_options_from_arguments](Self::set_global_options_from_arguments).
    /// With feature "BasicHttpEventIOProcessor", "http:port" is supported too.\
    /// Returns an error message if the value of an option is illegal or if the HTTP server can't be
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

    /// Shutdown of all FSMs and IO-Processors.
    pub fn shutdown(&mut self) {
        // Don't lock a processor while the state is locked, see "start_fsm".
        let processors = std::mem::take(&mut self.state.lock().unwrap().processors);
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
        self.execute_with_data(
            uri,
            actions,
            &Vec::new(),
            None,
            &"".to_string(),
            #[cfg(feature = "Trace")]
            trace,
        )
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
            );
        }

        #[cfg(feature = "serializer")]
        if extension.eq_ignore_ascii_case("rfsm") {
            #[cfg(feature = "Debug")]
            debug!("Loading FSM from binary {}", uri);
            // @TODO: will not work for urls.
            sm = self.read_binary(uri);
        }

        if let Ok(ref mut fsm) = &mut sm {
            fsm.file = Some(uri.to_string());
        }

        match sm {
            Ok(mut fsm) => {
                fsm.caller_invoke_id = Some(invoke_id.clone()).filter(|id| !id.is_empty());
                fsm.parent_session_id = parent;
                let session = fsm::start_fsm_with_data(
                    fsm,
                    actions,
                    Box::new(self.clone()),
                    data,
                    #[cfg(feature = "Trace")]
                    trace,
                );
                Ok(session)
            }
            Err(message) => {
                #[cfg(feature = "Debug")]
                debug!("Error: {}", message);
                Err(message)
            }
        }
    }

    #[cfg(feature = "serializer")]
    fn read_binary(&self, path: &str) -> Result<Box<Fsm>, String> {
        let file = if self.source_file.is_none() {
            PathBuf::from(path)
        } else {
            match SourceFile::resolve(path, self.source_file.as_ref(), true, &self.include_paths)? {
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
        );
        #[cfg(not(feature = "xml"))]
        let sm: Result<Box<Fsm>, String> =
            Err("XML is not supported, check the feature \"xml\"".to_string());

        match sm {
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

    use crate::actions::ActionWrapper;
    use crate::fsm::{parse_error_limit, ERROR_LIMIT_OPTION};
    use crate::fsm_executor::FsmExecutor;
    use crate::scxml_reader;
    use crate::test::run_test_manual;
    #[cfg(feature = "Trace")]
    use crate::tracer::TraceMode;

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
