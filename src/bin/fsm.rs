//! Demonstration and Test application.
//! Usage:
//!    rfsm \<scxml-file\> \[-trace flag\] \[-error:limit number\] \[-http:port number\] \[-http:timeout seconds\]
//!         \[-trace:port number\] \[-trace:token text\]
extern crate core;

use std::io::{stdout, BufRead, Write};
use std::sync::mpsc::Sender;
use std::{io, process, thread, time};

use rufsm::actions::ActionWrapper;
#[cfg(feature = "Trace")]
use rufsm::common::{debug, handle_trace};
use rufsm::common::{error, init_logging};
#[cfg(feature = "ECMAScriptModel")]
use rufsm::datamodel::ecma_script::ECMA_STRICT_ARGUMENT;
#[cfg(feature = "BasicHttpEventIOProcessor")]
use rufsm::event_io_processor::http_event_io_processor::{
    HTTP_PORT_ARGUMENT, HTTP_TIMEOUT_ARGUMENT,
};
use rufsm::fsm::{Event, EventType, ERROR_LIMIT_ARGUMENT};
use rufsm::fsm_executor::FsmExecutor;
#[cfg(feature = "xml")]
use rufsm::scxml_reader::INCLUDE_PATH_ARGUMENT_OPTION;
#[cfg(feature = "TraceServer")]
use rufsm::tracer::trace_server::{
    start_from_arguments, TRACE_PORT_ARGUMENT, TRACE_TOKEN_ARGUMENT,
};
#[cfg(feature = "Trace")]
use rufsm::tracer::{TraceMode, TRACE_ARGUMENT_OPTION};

/// Reads events until the input is closed.
#[allow(unused_mut)]
fn input_loop(mut input: impl BufRead, mut sender: Sender<Box<Event>>) {
    let mut line = String::new();
    loop {
        print!("\nEnter Event >>");
        let _ = stdout().flush();
        line.clear();
        match input.read_line(&mut line) {
            Ok(0) => {
                // E.g. if started as background service. The FSM can still get events in other ways.
                println!("\nThe input is closed, no more events can be entered.");
                return;
            }
            Ok(_s) => {
                if line.ends_with('\n') {
                    line.pop();
                    if line.ends_with('\r') {
                        line.pop();
                    }
                }
                let line_lc = line.to_lowercase();
                if line_lc.starts_with("tron") && line.len() > 5 {
                    #[cfg(feature = "Trace")]
                    handle_trace(&mut sender, &line_lc[5..], true);
                } else if line_lc.starts_with("troff") && line_lc.len() > 6 {
                    #[cfg(feature = "Trace")]
                    handle_trace(&mut sender, &line_lc[6..], false);
                } else if !line_lc.eq("help") && !line.is_empty() {
                    let event = Box::new(Event {
                        name: line.clone(),
                        etype: EventType::platform,
                        sendid: None,
                        origin: None,
                        origin_type: None,
                        invoke_id: None,
                        param_values: None,
                        content: None,
                        content_is_text: false,
                    });
                    match sender.send(event) {
                        Ok(_r) => {
                            // ok
                        }
                        Err(e) => {
                            eprintln!("Error sending event: {}", e);
                            eprintln!("Aborting...");
                            process::exit(-2);
                        }
                    }
                } else {
                    println!(
                        r#"Usage:
Use 'Tron <flag>' or 'Troff <flag>' to control trace-levels.
E.g. enter: tron all
To send events, type the name of the event and press enter.
Remind that Events are case sensitive.
To print this information enter 'help' or an empty line.
"#
                    );
                }
            }

            Err(e) => {
                eprintln!("Error: {}. aborting...", e);
                process::exit(-1);
            }
        }
    }
}

#[cfg(not(feature = "rocket"))]
#[tokio::main(flavor = "multi_thread")]
async fn main() {
    main_internal().await;
}

// If using rocket, we need to initialize tokio the rocket way
#[cfg(feature = "rocket")]
#[rocket::main]
async fn main() {
    main_internal().await;
}

/// Loads the specified FSM and prompts for Events.
async fn main_internal() {
    init_logging();

    let (named_opt, final_args) = rufsm::common::get_arguments(&[
        #[cfg(feature = "Trace")]
        &TRACE_ARGUMENT_OPTION,
        #[cfg(feature = "xml")]
        &INCLUDE_PATH_ARGUMENT_OPTION,
        #[cfg(feature = "ECMAScriptModel")]
        &ECMA_STRICT_ARGUMENT,
        &ERROR_LIMIT_ARGUMENT,
        #[cfg(feature = "BasicHttpEventIOProcessor")]
        &HTTP_PORT_ARGUMENT,
        #[cfg(feature = "BasicHttpEventIOProcessor")]
        &HTTP_TIMEOUT_ARGUMENT,
        #[cfg(feature = "TraceServer")]
        &TRACE_PORT_ARGUMENT,
        #[cfg(feature = "TraceServer")]
        &TRACE_TOKEN_ARGUMENT,
    ]);

    #[cfg(feature = "Trace")]
    let trace = {
        let trace = TraceMode::from_arguments(&named_opt);
        debug!("TraceMode {}", trace);
        trace
    };

    if final_args.is_empty() {
        println!("Missing argument. Please specify one or more scxml file");
        process::exit(1);
    }

    // Has to be started before the sessions, otherwise they are not traced.
    #[cfg(feature = "TraceServer")]
    let _trace_server = match start_from_arguments(&named_opt) {
        Ok(server) => server,
        Err(message) => {
            error!("{}", message);
            process::exit(1);
        }
    };

    let mut executor = match FsmExecutor::new_with_options(&named_opt).await {
        Ok(executor) => executor,
        Err(message) => {
            error!("{}", message);
            process::exit(1);
        }
    };
    #[cfg(feature = "xml")]
    executor.set_include_paths_from_arguments(&named_opt);

    #[allow(unused_mut)]
    let mut session;

    match executor.execute(
        final_args[0].as_str(),
        ActionWrapper::new(),
        #[cfg(feature = "Trace")]
        trace,
    ) {
        Ok(s) => {
            session = s;
        }
        Err(err) => {
            error!("Failed to execute {}: {}", final_args[0], err);
            process::exit(1);
        }
    };

    if let Some(session_thread_join_handle) = session.thread {
        for fi in &final_args[1..final_args.len()] {
            let _ = executor
                .execute(
                    fi.as_str(),
                    ActionWrapper::new(),
                    #[cfg(feature = "Trace")]
                    trace,
                )
                .unwrap();
        }

        let sender_clone = session.sender.clone();

        // let the FSM some time to process.
        // only needed to ensure that the prompt will be printed after normal FSM output.
        thread::sleep(time::Duration::from_millis(200));

        match thread::Builder::new()
            .name("input".to_string())
            .spawn(move || input_loop(io::stdin().lock(), sender_clone))
        {
            Ok(_) => {
                let _ = session_thread_join_handle.join();
                println!("\nSM finished!");
                executor.shutdown();
                // TODO: dump data from the "finish"
                thread::sleep(time::Duration::from_millis(200));
                process::exit(0);
            }
            Err(error) => {
                error!("Failed to spawn input loop {}", error);
                process::exit(1);
            }
        }
    } else {
        error!("Failed to spawn FSM");
        process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::sync::mpsc::channel;

    use super::input_loop;

    #[test]
    fn input_loop_ends_with_the_input() {
        for (input, expected) in [
            ("", vec![]),
            ("\n", vec![]),
            ("help\ngo\r\nstop\n", vec!["go", "stop"]),
            // The last line has no end.
            ("go\nstop", vec!["go", "stop"]),
        ] {
            let (sender, receiver) = channel();
            input_loop(Cursor::new(input), sender);
            let events: Vec<String> = receiver.iter().map(|event| event.name).collect();
            assert_eq!(events, expected, "{:?}", input);
        }
    }
}
