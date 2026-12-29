//! Common functions.
//!

use std::collections::HashMap;
use std::env;
#[cfg(feature = "EnvLog")]
use std::io::Write;
#[cfg(feature = "Trace")]
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(feature = "Trace")]
use std::sync::mpsc::Sender;
use std::time::Duration;
#[cfg(any(test, not(feature = "EnvLog")))]
pub use std::{println as info, println as error, println as warn};

#[cfg(any(test, not(feature = "EnvLog")))]
pub use crate::print_debug as debug;

#[cfg(feature = "EnvLog")]
use chrono::Local;
#[cfg(all(not(test), feature = "EnvLog"))]
pub use log::{debug, error, info, warn};

#[cfg(feature = "Trace")]
use crate::fsm::Event;
#[cfg(feature = "Trace")]
use crate::tracer::TraceMode;

#[cfg(feature = "Trace")]
pub fn handle_trace(sender: &mut Sender<Box<Event>>, opt: &str, enable: bool) {
    match TraceMode::from_str(opt) {
        Ok(t) => {
            let event = Box::new(Event::trace(t, enable));
            match sender.send(event) {
                Ok(_r) => {
                    // ok
                }
                Err(e) => {
                    error!("Error sending trace event: {}", e);
                }
            }
        }
        Err(_e) => {
            eprintln!("Unknown trace option. Use one of:\n methods\n states\n events\n arguments\n results\n all\n");
        }
    }
}

/// Time since some fixed point in the past, only to be used for differences.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn monotonic_time() -> Duration {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed()
}

/// Time since some fixed point in the past, only to be used for differences.\
/// "Instant" is not available in browsers. In contrast to "Date", this clock doesn't change with the
/// system time.
#[cfg(target_arch = "wasm32")]
pub(crate) fn monotonic_time() -> Duration {
    use wasm_bindgen::prelude::*;

    #[wasm_bindgen]
    extern "C" {
        /// Milliseconds since the start of the page or worker.
        #[wasm_bindgen(js_namespace = performance, js_name = now)]
        fn performance_now() -> f64;
    }
    Duration::try_from_secs_f64(performance_now() / 1000.0).unwrap_or_default()
}

/// Descriptor a program argument option
pub struct ArgOption {
    pub name: &'static str,
    pub required: bool,
    pub with_value: bool,
}

impl ArgOption {
    /// Creates a new option with the specified name.
    pub fn new(name: &'static str) -> ArgOption {
        ArgOption {
            name,
            required: false,
            with_value: false,
        }
    }

    /// Defines this option as "required".
    pub fn required(mut self) -> Self {
        self.required = true;
        self
    }

    /// Defines that this option needs a value.
    pub fn with_value(mut self) -> Self {
        self.with_value = true;
        self
    }
}

static DEBUG_OUTPUT: AtomicBool = AtomicBool::new(true);

/// Turns the output of "debug!" on or off for the complete program. By default, it is on.\
/// Not used if feature "EnvLog" is turned on, as the logger has its own configuration.
pub fn set_debug_output(enabled: bool) {
    DEBUG_OUTPUT.store(enabled, Ordering::Relaxed);
}

/// See [set_debug_output].
pub fn is_debug_output_enabled() -> bool {
    DEBUG_OUTPUT.load(Ordering::Relaxed)
}

/// Implementation of "debug!" without feature "EnvLog", see [set_debug_output].
#[macro_export]
macro_rules! print_debug {
    ($($arg:tt)*) => {
        if $crate::common::is_debug_output_enabled() {
            println!($($arg)*);
        }
    };
}

/// Parse program arguments.
pub fn get_arguments(arguments: &[&ArgOption]) -> (HashMap<&'static str, String>, Vec<String>) {
    let args: Vec<String> = env::args().skip(1).collect();
    parse_arguments(&args, arguments)
}

fn parse_arguments(
    args: &[String],
    arguments: &[&ArgOption],
) -> (HashMap<&'static str, String>, Vec<String>) {
    let mut final_args = Vec::<String>::new();
    let mut idx = 0;
    let mut map = HashMap::new();

    // Don't use clap to parse arguments for now to reduce dependencies.
    while idx < args.len() {
        let arg = &args[idx];
        idx += 1;

        if arg.starts_with('-') {
            let mut sarg = arg.trim_start_matches('-').to_string();
            // After a "--" (e.g. "cargo run -- -trace:port 1"), PowerShell splits "-trace:port" into "-trace:" and "port".
            if sarg.ends_with(':') && idx < args.len() {
                let joined = format!("{}{}", sarg, args[idx]);
                if arguments.iter().any(|opt| opt.name == joined) {
                    sarg = joined;
                    idx += 1;
                }
            }
            let mut match_found = false;
            for opt in arguments {
                match_found = opt.name == sarg;
                if match_found {
                    if opt.with_value {
                        if idx >= args.len() {
                            panic!("Missing value for argument '{}'", opt.name);
                        }
                        map.insert(opt.name, args[idx].clone());
                        idx += 1;
                    } else {
                        map.insert(opt.name, "".to_string());
                    }
                    break;
                }
            }
            if !match_found {
                panic!("Unknown option '{}'", arg);
            }
        } else {
            final_args.push(arg.clone());
        }
    }
    (map, final_args)
}

pub fn init_logging() {
    #[cfg(feature = "EnvLog")]
    {
        let _ = env_logger::builder()
            .format(|buf, record| {
                let thread_name = {
                    if let Some(n) = std::thread::current().name() {
                        n.to_string()
                    } else {
                        format!("{:?}", std::thread::current().id())
                    }
                };
                writeln!(
                    buf,
                    "{} [{:8}] {:5} {}",
                    Local::now().format("%m-%d %H:%M:%S%.3f"),
                    thread_name,
                    record.level(),
                    record.args()
                )
            })
            .try_init();
    }
}

/// Get active project features.
pub fn get_features() -> Vec<&'static str> {
    // TODO: Any generic way to do this?
    vec![
        #[cfg(feature = "ECMAScriptModel")]
        "ECMAScriptModel",
        #[cfg(feature = "RfsmExpressionModel")]
        "RfsmExpressionModel",
        #[cfg(feature = "ExpressionEngine")]
        "ExpressionEngine",
        #[cfg(feature = "BasicHttpEventIOProcessor")]
        "BasicHttpEventIOProcessor",
        #[cfg(feature = "WebSocketEventIOProcessor")]
        "WebSocketEventIOProcessor",
        #[cfg(feature = "yaml-config")]
        "yaml-config",
        #[cfg(feature = "json-config")]
        "json-config",
        #[cfg(feature = "serializer")]
        "serializer",
        #[cfg(feature = "xml")]
        "xml",
        #[cfg(feature = "Trace")]
        "Trace",
        #[cfg(feature = "Debug_Reader")]
        "Debug_Reader",
        #[cfg(feature = "Debug_Serializer")]
        "Debug_Serializer",
        #[cfg(feature = "EnvLog")]
        "EnvLog",
        #[cfg(feature = "Trace_Method")]
        "Trace_Method",
        #[cfg(feature = "Trace_State")]
        "Trace_State",
        #[cfg(feature = "Trace_Event")]
        "Trace_Event",
        #[cfg(feature = "Trace_Records")]
        "Trace_Records",
        #[cfg(feature = "TraceServer")]
        "TraceServer",
        #[cfg(feature = "Debug")]
        "Debug",
    ]
}

#[cfg(test)]
mod tests {
    use super::{parse_arguments, ArgOption};

    static PORT: ArgOption = ArgOption {
        name: "trace:port",
        required: false,
        with_value: true,
    };
    static FLAG: ArgOption = ArgOption {
        name: "trace",
        required: false,
        with_value: false,
    };

    fn parse(args: &[&str]) -> (Vec<(&'static str, String)>, Vec<String>) {
        let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
        let (options, files) = parse_arguments(&args, &[&FLAG, &PORT]);
        let mut options: Vec<(&'static str, String)> = options.into_iter().collect();
        options.sort();
        (options, files)
    }

    #[test]
    fn options_split_by_the_shell_are_joined() {
        let expected = (
            vec![
                ("trace", "".to_string()),
                ("trace:port", "4711".to_string()),
            ],
            vec!["a.scxml".to_string()],
        );
        assert_eq!(
            parse(&["-trace", "-trace:port", "4711", "a.scxml"]),
            expected
        );
        assert_eq!(
            parse(&["-trace", "-trace:", "port", "4711", "a.scxml"]),
            expected
        );
    }

    #[test]
    #[should_panic(expected = "Unknown option '-trace:'")]
    fn unknown_options_are_not_joined() {
        parse(&["-trace:", "other", "4711"]);
    }
}
