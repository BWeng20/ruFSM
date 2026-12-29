//! Demonstration and Test application.
//! Usage:
//!    rufsm \[\<name\>=\]\<scxml-file\> \[-trace flag\] \[-error:limit number\] \[-http:port number\] \[-http:timeout seconds\]
//!         \[-ws:port number or path of a domain socket\] \[-ws:token text\] \[-trace:port number\] \[-trace:token text\]
//!
//! With a name, e.g. "bernd=light.scxml", the same file can be used several times.
//!
//! With "-trace:port" clients can upload and start other FSMs. In this case the file is optional.
extern crate core;

use std::collections::HashSet;
use std::io::{stdout, BufRead, Write};
use std::sync::mpsc::Sender;
#[cfg(feature = "TraceServer")]
use std::sync::Arc;
use std::{io, process, thread, time};

#[cfg(feature = "TraceServer")]
use rufsm::access_limits::{
    AccessLimits, ACCESS_EVENTS_ARGUMENT, ACCESS_FOLDERS_ARGUMENT, ACCESS_WEB_ARGUMENT,
};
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
#[cfg(feature = "WebSocketEventIOProcessor")]
use rufsm::event_io_processor::websocket::{WS_PORT_ARGUMENT, WS_TOKEN_ARGUMENT};
use rufsm::fsm::{Event, EventType, ERROR_LIMIT_ARGUMENT};
use rufsm::fsm_executor::{split_session_name, FsmExecutor};
#[cfg(feature = "TraceServer")]
use rufsm::fsm_server::FsmServer;
#[cfg(feature = "xml")]
use rufsm::scxml_reader::INCLUDE_PATH_ARGUMENT_OPTION;
#[cfg(feature = "TraceServer")]
use rufsm::tracer::trace_server::{
    start_from_arguments, TRACE_PORT_ARGUMENT, TRACE_TOKEN_ARGUMENT,
};
#[cfg(feature = "Trace")]
use rufsm::tracer::{TraceMode, TRACE_ARGUMENT_OPTION};

/// Reads events until the input is closed.\
/// get_sender - Returns None if the session has ended.
fn input_loop(mut input: impl BufRead, get_sender: impl Fn() -> Option<Sender<Box<Event>>>) {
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
                    if let Some(mut sender) = get_sender() {
                        handle_trace(&mut sender, &line_lc[5..], true);
                    }
                } else if line_lc.starts_with("troff") && line_lc.len() > 6 {
                    #[cfg(feature = "Trace")]
                    if let Some(mut sender) = get_sender() {
                        handle_trace(&mut sender, &line_lc[6..], false);
                    }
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
                    let is_sent = get_sender().is_some_and(|sender| sender.send(event).is_ok());
                    if !is_sent {
                        eprintln!("The session has ended, the event was not sent.");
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
        #[cfg(feature = "WebSocketEventIOProcessor")]
        &WS_PORT_ARGUMENT,
        #[cfg(feature = "WebSocketEventIOProcessor")]
        &WS_TOKEN_ARGUMENT,
        #[cfg(feature = "TraceServer")]
        &TRACE_PORT_ARGUMENT,
        #[cfg(feature = "TraceServer")]
        &TRACE_TOKEN_ARGUMENT,
        #[cfg(feature = "TraceServer")]
        &ACCESS_FOLDERS_ARGUMENT,
        #[cfg(feature = "TraceServer")]
        &ACCESS_WEB_ARGUMENT,
        #[cfg(feature = "TraceServer")]
        &ACCESS_EVENTS_ARGUMENT,
    ]);

    #[cfg(feature = "Trace")]
    let trace = {
        let trace = TraceMode::from_arguments(&named_opt);
        debug!("TraceMode {}", trace);
        trace
    };

    #[cfg(feature = "TraceServer")]
    let is_server = named_opt.contains_key(TRACE_PORT_ARGUMENT.name);
    #[cfg(not(feature = "TraceServer"))]
    let is_server = false;
    if final_args.is_empty() && !is_server {
        println!("Missing argument. Please specify one or more scxml file");
        #[cfg(feature = "TraceServer")]
        println!("or use -trace:port to wait for clients that upload FSMs.");
        process::exit(1);
    }

    let mut executor = match FsmExecutor::new_with_options(&named_opt).await {
        Ok(executor) => executor,
        Err(message) => {
            error!("{}", message);
            process::exit(1);
        }
    };
    #[cfg(feature = "xml")]
    executor.set_include_paths_from_arguments(&named_opt);

    #[cfg(feature = "TraceServer")]
    {
        let upload_limits = match AccessLimits::from_arguments(&named_opt) {
            Ok(limits) => limits,
            Err(message) => {
                error!("{}", message);
                process::exit(1);
            }
        };
        let fsm_server = Arc::new(
            FsmServer::new(executor.clone(), ActionWrapper::new(), trace)
                .with_upload_limits(upload_limits),
        );
        // Has to be started before the sessions, otherwise they are not traced.
        match start_from_arguments(&named_opt, fsm_server.clone()) {
            Ok(None) => {}
            Ok(Some(_trace_server)) => {
                run_server(fsm_server, final_args);
                shutdown(executor);
            }
            Err(message) => {
                error!("{}", message);
                process::exit(1);
            }
        }
    }

    let mut names = HashSet::new();
    for name in final_args.iter().filter_map(|a| split_session_name(a).0) {
        if !names.insert(name) {
            error!("The name '{}' is already used", name);
            process::exit(1);
        }
    }

    #[allow(unused_mut)]
    let mut session;

    let (name, file) = split_session_name(&final_args[0]);
    match executor.execute(
        file,
        ActionWrapper::new(),
        #[cfg(feature = "Trace")]
        trace,
    ) {
        Ok(s) => {
            if let Some(name) = name {
                executor.set_session_name(s.session_id, name);
            }
            session = s;
        }
        Err(err) => {
            error!("Failed to execute {}: {}", file, err);
            process::exit(1);
        }
    };

    if let Some(first_thread) = session.thread {
        let mut threads = vec![first_thread];
        for fi in &final_args[1..final_args.len()] {
            let (name, file) = split_session_name(fi);
            let session = executor.execute(
                file,
                ActionWrapper::new(),
                #[cfg(feature = "Trace")]
                trace,
            );
            match session {
                Ok(session) => {
                    if let Some(name) = name {
                        executor.set_session_name(session.session_id, name);
                    }
                    threads.extend(session.thread);
                }
                Err(err) => {
                    error!("Failed to execute {}: {}", file, err);
                    process::exit(1);
                }
            }
        }

        let sender = session.sender.clone();

        // let the FSM some time to process.
        // only needed to ensure that the prompt will be printed after normal FSM output.
        thread::sleep(time::Duration::from_millis(200));

        match thread::Builder::new()
            .name("input".to_string())
            .spawn(move || input_loop(io::stdin().lock(), || Some(sender.clone())))
        {
            Ok(_) => {
                // The first FSM is not more important than the others.
                for thread in threads {
                    let _ = thread.join();
                }
                shutdown(executor);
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

fn shutdown(mut executor: FsmExecutor) -> ! {
    println!("\nSM finished!");
    executor.shutdown();
    // TODO: dump data from the "finish"
    thread::sleep(time::Duration::from_millis(200));
    process::exit(0);
}

/// Starts the files and waits until all runs are ended, also the ones that are started by clients.\
/// If there is no file, it never ends.
#[cfg(feature = "TraceServer")]
fn run_server(server: Arc<FsmServer>, files: Vec<String>) {
    let Some(first_file) = files.first().cloned() else {
        println!("Waiting for clients that upload and start FSMs.");
        loop {
            thread::park();
        }
    };
    for argument in &files {
        let (name, file) = split_session_name(argument);
        server.add_document(file);
        if let Err(err) = server.start_with_name(name, file, None, &[]) {
            error!("Failed to execute {}: {}", file, err);
            process::exit(1);
        }
    }
    // Only needed to ensure that the prompt will be printed after normal FSM output.
    thread::sleep(time::Duration::from_millis(200));
    let input_server = server.clone();
    let input = move || {
        // The file is possibly started again by a client.
        input_loop(io::stdin().lock(), || {
            let (name, file) = split_session_name(&first_file);
            input_server.event_sender(file, name)
        })
    };
    if let Err(error) = thread::Builder::new()
        .name("input".to_string())
        .spawn(input)
    {
        error!("Failed to spawn input loop {}", error);
        process::exit(1);
    }
    server.wait_for_all();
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
            input_loop(Cursor::new(input), || Some(sender.clone()));
            drop(sender);
            let events: Vec<String> = receiver.iter().map(|event| event.name).collect();
            assert_eq!(events, expected, "{:?}", input);
        }
    }
}
