//! Connects ruFsm with JavaScript, see README.md. Should be used by the modules in the folder "js".\
//! All sessions are controlled by the protocol of the trace server, see doc/TraceProtocol.md.

mod browser_script;

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Duration;

use js_sys::{Array, Function, Object};
use log::{Level, LevelFilter, Log, Metadata, Record};
use wasm_bindgen::prelude::*;

use rufsm::access_limits::AccessLimits;
use rufsm::actions::{Action, ActionWrapper};
use rufsm::datamodel::Data;
use rufsm::event_io_processor::host_connections::{
    ConnectionRequest, HostConnectionOptions, HostConnections,
};
use rufsm::fsm::{register_datamodel, GlobalData};
use rufsm::fsm_executor::FsmExecutor;
use rufsm::fsm_server::FsmServer;
use rufsm::host_loop::HostLoop;
use rufsm::tracer::trace_connection::TraceConnection;
use rufsm::tracer::trace_records::{RecordTracerFactory, TraceHistory};
use rufsm::tracer::{set_tracer_factory, TraceMode};

use browser_script::{data_to_js, js_to_data, BrowserScriptFactory};

/// Number of traces that are kept for clients.
const HISTORY_SIZE: usize = 10_000;

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = console, js_name = error)]
    fn console_error(text: &str);
    #[wasm_bindgen(js_namespace = console, js_name = warn)]
    fn console_warn(text: &str);
    #[wasm_bindgen(js_namespace = console, js_name = info)]
    fn console_info(text: &str);
}

struct ConsoleLogger {}

impl Log for ConsoleLogger {
    fn enabled(&self, metadata: &Metadata) -> bool {
        metadata.level() <= log::max_level()
    }

    fn log(&self, record: &Record) {
        if self.enabled(record.metadata()) {
            let text = record.args().to_string();
            match record.level() {
                Level::Error => console_error(&text),
                Level::Warn => console_warn(&text),
                _ => console_info(&text),
            }
        }
    }

    fn flush(&self) {}
}

thread_local! {
    /// The functions of the application by name. An [Action] can't contain them, as it has to be
    /// usable by all threads.
    static FUNCTIONS: RefCell<HashMap<String, Function>> = RefCell::default();
    static LAST_PANIC: RefCell<Option<String>> = const { RefCell::new(None) };
    static HAS_RUNTIME: Cell<bool> = const { Cell::new(false) };
}

/// Calls a function of the application.
#[derive(Clone)]
struct FunctionAction {
    name: String,
}

impl Action for FunctionAction {
    fn execute(&self, arguments: &[Data], _global: &GlobalData) -> Result<Data, String> {
        // The function can start others, so the map must not be locked.
        let function = FUNCTIONS
            .with_borrow(|functions| functions.get(&self.name).cloned())
            .ok_or_else(|| format!("Unknown function '{}'", self.name))?;
        let arguments: Array = arguments.iter().map(data_to_js).collect();
        function
            .apply(&JsValue::UNDEFINED, &arguments)
            .and_then(|result| js_to_data(&result))
            .map_err(|err| Object::from(err).to_string().into())
    }

    fn get_copy(&self) -> Box<dyn Action> {
        Box::new(self.clone())
    }
}

/// The reason if the module can't be used anymore. Panics can't be caught in WebAssembly.
#[wasm_bindgen(js_name = lastPanic)]
pub fn last_panic() -> Option<String> {
    LAST_PANIC.with_borrow(Clone::clone)
}

/// Executes the sessions as often as "run" is called.
#[wasm_bindgen]
pub struct Runtime {
    host: RefCell<HostLoop>,
    server: Arc<FsmServer>,
    history: Arc<TraceHistory>,
    connections: Arc<HostConnections>,
    clients: RefCell<BTreeMap<u32, TraceConnection>>,
    last_client: Cell<u32>,
}

#[wasm_bindgen]
impl Runtime {
    /// program - Random letters and digits.\
    /// token - To send events to programs that need one.\
    /// strict - Use the strict mode for ECMAScript.\
    /// log_level - "off", "error", "warn" or "info".\
    /// functions - Functions by name that can be called by scripts and expressions.
    #[wasm_bindgen(constructor)]
    pub fn new(
        program: &str,
        token: Option<String>,
        strict: bool,
        log_level: &str,
        functions: &Object,
    ) -> Result<Runtime, String> {
        if HAS_RUNTIME.replace(true) {
            return Err("There can be only one runtime for each instance of the module".into());
        }
        std::panic::set_hook(Box::new(|info| {
            let message = info.to_string();
            console_error(&message);
            LAST_PANIC.with_borrow_mut(|panic| *panic = Some(message));
        }));
        let level: LevelFilter = log_level
            .parse()
            .map_err(|_| format!("Unknown log level '{}'", log_level))?;
        log::set_logger(&ConsoleLogger {}).map_err(|err| err.to_string())?;
        log::set_max_level(level);
        register_datamodel("ecmascript", Box::new(BrowserScriptFactory {}));

        let mut actions = ActionWrapper::new();
        for entry in Object::entries(functions) {
            let entry = Array::from(&entry);
            let name = entry.get(0).as_string().unwrap_or_default();
            let function = entry
                .get(1)
                .dyn_into::<Function>()
                .map_err(|_| format!("'{}' is no function", name))?;
            FUNCTIONS.with_borrow_mut(|functions| functions.insert(name.clone(), function));
            actions.add_action(&name, Box::new(FunctionAction { name: name.clone() }));
        }

        let history = Arc::new(TraceHistory::new(HISTORY_SIZE));
        set_tracer_factory(Box::new(RecordTracerFactory::new(history.clone())));
        let mut executor = FsmExecutor::new_without_io_processor();
        if strict {
            let options = HashMap::from([("datamodel:ecma:strict", String::new())]);
            executor.set_global_options_from_arguments(&options);
        }
        let mut options = HostConnectionOptions::new(program);
        options.token = token;
        let connections = executor.use_host_connections(options)?;
        Ok(Runtime {
            host: RefCell::new(HostLoop::new(&executor)),
            // The page itself uploads the FSMs, and the browser limits what it can access.
            server: Arc::new(
                FsmServer::new(executor, actions, TraceMode::ALL)
                    .with_upload_limits(AccessLimits::unlimited()),
            ),
            history,
            connections,
            clients: RefCell::default(),
            last_client: Cell::new(0),
        })
    }

    /// Executes the sessions for the given time in milliseconds.\
    /// Returns the time until the next call is needed or a negative number if there is nothing to
    /// wait for.
    pub fn run(&self, max_time: f64) -> f64 {
        let mut host = self.host.borrow_mut();
        [
            host.run(Duration::from_secs_f64(max_time / 1000.0)),
            self.server.continue_restarts(),
            self.connections.check_timeouts(),
        ]
        .into_iter()
        .flatten()
        .min()
        .map_or(-1.0, |time| time.as_secs_f64() * 1000.0)
    }

    /// Adds a client that monitors and controls the sessions. Returns its id.
    #[wasm_bindgen(js_name = addClient)]
    pub fn add_client(&self) -> u32 {
        let id = self.last_client.get() + 1;
        self.last_client.set(id);
        let connection =
            TraceConnection::new(self.history.clone(), None, Some(self.server.clone()));
        self.clients.borrow_mut().insert(id, connection);
        id
    }

    /// Sessions that are paused by this client continue.
    #[wasm_bindgen(js_name = removeClient)]
    pub fn remove_client(&self, client: u32) {
        self.clients.borrow_mut().remove(&client);
    }

    /// The first message for a client.
    pub fn hello(&self, client: u32) -> Option<String> {
        self.clients
            .borrow()
            .get(&client)
            .map(TraceConnection::hello)
    }

    /// Handles a request. Returns no response if it is not available yet.
    pub fn handle(&self, client: u32, request: &str) -> Option<String> {
        self.clients.borrow_mut().get_mut(&client)?.handle(request)
    }

    /// Get the next delayed response or the next traces for a client.
    #[wasm_bindgen(js_name = nextMessage)]
    pub fn next_message(&self, client: u32) -> Option<String> {
        self.clients.borrow_mut().get_mut(&client)?.next_message()
    }

    /// Get the next request to use a socket, an array with the name of the request, the id of the
    /// socket and the URL or the message.
    #[wasm_bindgen(js_name = nextSocketRequest)]
    pub fn next_socket_request(&self) -> Option<Array> {
        let (name, id, text) = match self.connections.next_request()? {
            ConnectionRequest::Open { id, url } => ("open", id, Some(url)),
            ConnectionRequest::Send { id, message } => ("send", id, Some(message)),
            ConnectionRequest::Close { id } => ("close", id, None),
        };
        Some(Array::of3(&name.into(), &id.into(), &text.into()))
    }

    #[wasm_bindgen(js_name = socketMessage)]
    pub fn socket_message(&self, id: u32, message: &str) {
        self.connections.on_message(id, message);
    }

    #[wasm_bindgen(js_name = socketClosed)]
    pub fn socket_closed(&self, id: u32, reason: &str) {
        self.connections.on_closed(id, reason);
    }
}
