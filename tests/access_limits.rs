//! Tests what uploaded FSMs can access.
#![cfg(all(feature = "RfsmExpressionModel", feature = "Trace", feature = "xml"))]

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rufsm::access_limits::AccessLimits;
use rufsm::actions::{Action, ActionWrapper};
use rufsm::datamodel::Data;
use rufsm::fsm::GlobalData;
use rufsm::fsm_executor::FsmExecutor;
use rufsm::fsm_server::FsmServer;
use rufsm::source_file::FsmPackage;
use rufsm::tracer::TraceMode;

/// Some files, removed at the end of the test.
struct Files {
    folder: PathBuf,
    allowed: PathBuf,
    secret: PathBuf,
}

impl Files {
    fn new() -> Files {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let name = format!(
            "rfsm_access_{}_{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        );
        let folder = std::env::temp_dir().join(name);
        let allowed = folder.join("allowed");
        // The name starts with the one of the allowed folder.
        let other = folder.join("allowed2");
        std::fs::create_dir_all(&allowed).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(allowed.join("lib.txt"), "1").unwrap();
        let secret = other.join("secret.txt");
        std::fs::write(&secret, "1").unwrap();
        Files {
            folder,
            allowed,
            secret,
        }
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

fn scxml(content: &str) -> String {
    format!(
        "<scxml xmlns='http://www.w3.org/2005/07/scxml' version='1.0' datamodel='rfsm-expression'>{}</scxml>",
        content
    )
}

fn data(src: impl AsRef<Path>) -> String {
    scxml(&format!(
        "<datamodel><data id='d' src='{}'/></datamodel><state id='s'/>",
        src.as_ref().display()
    ))
}

fn file_url(file: &Path) -> String {
    let path = file.to_str().unwrap().replace('\\', "/");
    format!("file:///{}", path.trim_start_matches('/'))
}

fn server(limits: &AccessLimits, include_paths: &[&Path]) -> FsmServer {
    let mut executor = FsmExecutor::new_without_io_processor();
    executor.include_paths = include_paths.iter().map(|p| p.to_path_buf()).collect();
    FsmServer::new(executor, ActionWrapper::new(), TraceMode::NONE)
        .with_upload_limits(limits.clone())
}

fn upload(server: &FsmServer, xml: String) -> Result<u32, String> {
    let files = [("main.scxml", xml), ("own.txt", "1".to_string())];
    let files = files.map(|(name, content)| (name.to_string(), content));
    server
        .upload("p", FsmPackage::new("main.scxml", files).unwrap())
        .map_err(|errors| errors.join("\n"))
}

fn assert_accepted(limits: &AccessLimits, xml: String) {
    let result = upload(&server(limits, &[]), xml.clone());
    assert_eq!(result, Ok(1), "{}", xml);
}

fn assert_rejected(limits: &AccessLimits, xml: String) -> String {
    match upload(&server(limits, &[]), xml.clone()) {
        Ok(_) => panic!("Accepted: {}", xml),
        Err(message) => message,
    }
}

fn folders(folders: &[&Path]) -> AccessLimits {
    let folders = folders.iter().map(|p| p.to_path_buf()).collect();
    AccessLimits::new(Some(folders), Some(&[]), Some(&[])).unwrap()
}

fn web(address: &str) -> AccessLimits {
    AccessLimits::new(Some(Vec::new()), Some(&[address]), Some(&[])).unwrap()
}

#[test]
fn files_of_uploaded_fsms_are_limited() {
    let files = Files::new();
    let strict = AccessLimits::strict();
    let (secret, lib) = (&files.secret, &files.allowed.join("lib.txt"));
    assert_accepted(&strict, data("own.txt"));
    let sources = [
        secret.display().to_string(),
        file_url(secret),
        lib.display().to_string(),
        // Exists in the working directory.
        "Cargo.toml".to_string(),
        "src/../Cargo.toml".to_string(),
    ];
    for src in sources {
        let message = assert_rejected(&strict, data(&src));
        assert!(message.contains("-access:folders"), "{}", message);
        assert_accepted(&AccessLimits::unlimited(), data(&src));
    }
    // The message doesn't tell which files exist.
    let missing = secret.with_file_name("missing.txt");
    assert_eq!(
        assert_rejected(&strict, data(secret)).replace("secret", "missing"),
        assert_rejected(&strict, data(missing))
    );

    let limits = folders(&[&files.allowed]);
    assert_accepted(&limits, data(lib));
    assert_accepted(&limits, data(files.allowed.join("../allowed/lib.txt")));
    if cfg!(windows) {
        let upper = lib.to_str().unwrap().to_uppercase();
        assert_accepted(&limits, data(upper));
    }
    assert_rejected(&limits, data(secret));
    assert_rejected(&limits, data(files.allowed.join("../allowed2/secret.txt")));

    // Invoked FSMs are checked too.
    let child = files.allowed.join("child.scxml");
    std::fs::write(&child, data(secret)).unwrap();
    let invoke = scxml(&format!(
        "<state id='s'><invoke src='{}'/></state>",
        child.display()
    ));
    assert_rejected(&strict, invoke.clone());
    assert_rejected(&limits, invoke.clone());
    assert_accepted(&AccessLimits::unlimited(), invoke);
}

#[test]
fn include_paths_are_allowed() {
    let files = Files::new();
    let server = server(&AccessLimits::strict(), &[&files.allowed]);
    assert_eq!(upload(&server, data("lib.txt")), Ok(1));
    assert!(upload(&server, data("../allowed2/secret.txt")).is_err());
}

#[test]
fn links_are_resolved() {
    let files = Files::new();
    let target = files.secret.parent().unwrap();
    let link = files.allowed.join("link");
    #[cfg(windows)]
    {
        // Normal links need special rights on Windows.
        let status = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([&link, target])
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());
    }
    #[cfg(not(windows))]
    std::os::unix::fs::symlink(target, &link).unwrap();

    let file = link.join("secret.txt");
    assert_accepted(&AccessLimits::unlimited(), data(&file));
    assert_rejected(&folders(&[&files.allowed]), data(&file));
    assert_accepted(&folders(&[&files.allowed, target]), data(&file));
    #[cfg(windows)]
    std::fs::remove_dir(&link).unwrap();
    #[cfg(not(windows))]
    std::fs::remove_file(&link).unwrap();
}

#[derive(Clone, Default)]
struct Reports(Arc<Mutex<Vec<String>>>);

impl Action for Reports {
    fn execute(&self, arguments: &[Data], _global: &GlobalData) -> Result<Data, String> {
        self.0.lock().unwrap().push(arguments[0].to_string());
        Ok(Data::Null())
    }

    fn get_copy(&self) -> Box<dyn Action> {
        Box::new(self.clone())
    }
}

impl Reports {
    fn wait_for_first(&self) -> String {
        let start = Instant::now();
        loop {
            if let Some(report) = self.0.lock().unwrap().first() {
                return report.clone();
            }
            assert!(start.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

/// Starts the FSM as package or as document and returns the first report.
fn run(limits: AccessLimits, xml: String, document: Option<&Path>) -> String {
    let reports = Reports::default();
    let mut actions = ActionWrapper::new();
    actions.add_action("report", reports.get_copy());
    let executor = FsmExecutor::new_without_io_processor();
    let server = FsmServer::new(executor, actions, TraceMode::NONE).with_upload_limits(limits);
    let name = match document {
        None => {
            upload(&server, xml).unwrap();
            "p"
        }
        Some(file) => {
            std::fs::write(file, xml).unwrap();
            server.add_document(file.to_str().unwrap());
            file.to_str().unwrap()
        }
    };
    let run = server.start(name, None, &[]).unwrap();
    let report = reports.wait_for_first();
    let _ = server.stop(run.id);
    report
}

/// The paths are only known at runtime.
#[test]
fn invoked_fsms_have_the_same_limits() {
    let files = Files::new();
    let child = |name: &str, src: &str| {
        let content = format!(
            "<datamodel><data id='d' src='{}'/></datamodel>\
             <state id='s'><onentry><script>report('started')</script></onentry></state>",
            src
        );
        let file = files.allowed.join(name);
        std::fs::write(&file, scxml(&content)).unwrap();
        file.to_str().unwrap().replace('\\', "/")
    };
    let invoke = |path: &str| {
        format!(
            "<datamodel><data id='p' expr=\"'{}'\"/></datamodel>\
             <state id='s'><invoke srcexpr='p'/><transition event='error' target='failed'/></state>\
             <state id='failed'><onentry><script>report('failed')</script></onentry></state>",
            path
        )
    };
    let good = child("good.scxml", "lib.txt");
    let bad = child("bad.scxml", files.secret.to_str().unwrap());
    let nested = files.allowed.join("nested.scxml");
    std::fs::write(&nested, scxml(&invoke(&bad))).unwrap();
    let nested = nested.to_str().unwrap().replace('\\', "/");
    // Without a file of its own, but part of the same run.
    let inline = format!(
        "<state id='s'><invoke><content>{}</content></invoke></state>",
        scxml(&invoke(&bad))
    );

    let strict = AccessLimits::strict;
    let limits = || folders(&[&files.allowed]);
    let unlimited = AccessLimits::unlimited;
    for (limits, content, expected) in [
        (strict(), invoke(&good), "failed"),
        (limits(), invoke(&good), "started"),
        (limits(), invoke(&bad), "failed"),
        (limits(), invoke(&nested), "failed"),
        (limits(), inline.clone(), "failed"),
        (unlimited(), invoke(&bad), "started"),
        (unlimited(), invoke(&nested), "started"),
        (unlimited(), inline, "started"),
    ] {
        assert_eq!(run(limits, scxml(&content), None), expected, "{}", content);
    }

    // Files that were specified by the user of the program can use everything.
    let document = files.folder.join("main.scxml");
    assert_eq!(
        run(strict(), scxml(&invoke(&bad)), Some(&document)),
        "started"
    );
}

/// Binary files are only read at runtime.
#[cfg(feature = "serializer")]
#[test]
fn binary_files_are_limited() {
    let files = Files::new();
    let file = files.allowed.join("child.rfsm");
    std::fs::copy("tests/data/binary/structure.rfsm", &file).unwrap();
    let main = scxml(&format!(
        "<state id='s'><invoke src='{}'/><onentry><send event='timeout' delay='500ms'/></onentry>\
         <transition event='error' target='failed'/><transition event='timeout' target='started'/></state>\
         <state id='started'><onentry><script>report('started')</script></onentry></state>\
         <state id='failed'><onentry><script>report('failed')</script></onentry></state>",
        file.display()
    ));
    assert_eq!(
        run(folders(&[&files.allowed]), main.clone(), None),
        "started"
    );
    let strict = AccessLimits::strict();
    assert!(assert_rejected(&strict, main.clone()).contains("-access:folders"));
    // The path is only known at runtime.
    let main = main
        .replace("invoke src='", "invoke srcexpr='\"")
        .replace(".rfsm'", ".rfsm\"'");
    let main = main.replace('\\', "/");
    assert_eq!(run(strict, main.clone(), None), "failed");
    assert_eq!(run(folders(&[&files.allowed]), main, None), "started");
}

/// Answers with a redirection or with "1". Returns the address and the requested paths.
fn start_web_server(secret: &Path) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let start = format!("http://{}", listener.local_addr().unwrap());
    let requests: Arc<Mutex<Vec<String>>> = Arc::default();
    let (address, paths, secret) = (start.clone(), requests.clone(), file_url(secret));
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut request = Vec::new();
            let mut buffer = [0; 1024];
            while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                match stream.read(&mut buffer) {
                    Ok(size) if size > 0 => request.extend_from_slice(&buffer[..size]),
                    _ => break,
                }
            }
            let request = String::from_utf8(request).unwrap();
            let path = request.split(' ').nth(1).unwrap_or_default().to_string();
            let target = match path.as_str() {
                "/a/to_a" => Some("x.txt".to_string()),
                "/a/to_b" => Some(format!("{}/b/x.txt", address)),
                "/a/to_file" => Some(secret.clone()),
                "/a/loop" => Some("/a/loop".to_string()),
                _ => None,
            };
            paths.lock().unwrap().push(path);
            let status = match target {
                Some(target) => format!("302 Found\r\nLocation: {}", target),
                None => "200 OK".to_string(),
            };
            let _ = write!(
                stream,
                "HTTP/1.1 {}\r\nContent-Length: 1\r\nConnection: close\r\n\r\n1",
                status
            );
        }
    });
    (start, requests)
}

#[test]
fn web_addresses_of_uploaded_fsms_are_limited() {
    let files = Files::new();
    let (start, requests) = start_web_server(&files.secret);
    let url = |path: &str| data(format!("{}{}", start, path));

    let strict = AccessLimits::strict();
    let message = assert_rejected(&strict, url("/a/x.txt"));
    assert!(message.contains("-access:web"), "{}", message);
    assert!(requests.lock().unwrap().is_empty());
    assert_accepted(&AccessLimits::unlimited(), url("/a/to_b"));

    for limits in [web(&format!("{}/a/", start)), web(&format!("{}/a", start))] {
        assert_accepted(&limits, url("/a/x.txt"));
        assert_accepted(&limits, url("/a/to_a"));
        requests.lock().unwrap().clear();
        for path in [
            "/b/x.txt",
            "/ab/x.txt",
            "/a/../b/x.txt",
            "/a/%2e%2e/b/x.txt",
            "/a/..%2fb/x.txt",
            "/a/..\\b/x.txt",
        ] {
            assert_rejected(&limits, url(path));
        }
        for address in [
            start.replace("http:", "https:") + "/a/x.txt",
            "http://127.0.0.1:1/a/x.txt".to_string(),
            start.replace("127.0.0.1", "u@127.0.0.1") + "/a/x.txt",
            "ftp://127.0.0.1/a/x.txt".to_string(),
        ] {
            let message = assert_rejected(&limits, data(address));
            assert!(message.contains("not allowed"), "{}", message);
        }
        assert!(requests.lock().unwrap().is_empty());
        assert_rejected(&limits, url("/a/to_b"));
        assert_rejected(&limits, url("/a/to_file"));
        assert_eq!(*requests.lock().unwrap(), ["/a/to_b", "/a/to_file"]);
        assert!(assert_rejected(&limits, url("/a/loop")).contains("too many"));
    }
    assert_accepted(&web(&start), url("/a/to_b"));
}

#[test]
fn external_entities_are_not_loaded() {
    let files = Files::new();
    std::fs::write(&files.secret, "report('loaded')").unwrap();
    let document = |entity: &str| {
        format!(
            "<!DOCTYPE scxml [<!ENTITY e {}>]>{}",
            entity,
            scxml(
                "<state id='s'><onentry><script>&e;</script><script>report('end')</script>\
                 </onentry><transition event='error' target='failed'/></state>\
                 <state id='failed'><onentry><script>report('failed')</script></onentry></state>"
            )
        )
    };
    let external = document(&format!("SYSTEM '{}'", file_url(&files.secret)));
    assert_ne!(run(AccessLimits::unlimited(), external, None), "loaded");
}

#[test]
fn event_targets_are_limited() {
    let strict = AccessLimits::strict();
    for address in [
        "ws://localhost:80/x",
        "ws://127.0.0.1:5600",
        "ws://[::1]:5600/x",
        "ws+unix:///run/x.sock:/light",
        "ws+unix:///C:/x.sock:/light",
        "http://127.0.0.1:5555/scxml/1",
        "https://localhost/x",
        "http://[::1]:1/",
    ] {
        assert_eq!(strict.check_event_target(address), Ok(()), "{}", address);
    }
    let others = [
        "ws://example.com:80/x",
        "ws://10.0.0.1:80",
        "ws://127.0.0.1.example.com:80",
        "ws://localhost.example.com:80",
        "http://example.com/",
        "http://127.0.0.1@example.com/",
        "http://127.0.0.1.example.com/",
        "ftp://localhost/",
        "x",
    ];
    for address in others {
        let message = strict.check_event_target(address).unwrap_err();
        assert!(message.contains("-access:events"), "{}", message);
        let unlimited = AccessLimits::unlimited();
        assert_eq!(unlimited.check_event_target(address), Ok(()));
    }
    // Would contact another computer.
    if cfg!(windows) {
        for path in ["//host/share/x.sock", "/\\host/share/x.sock"] {
            let address = format!("ws+unix://{}:/light", path);
            assert!(strict.check_event_target(&address).is_err(), "{}", address);
        }
    }

    let events = ["ws://Example.com:5600/", "https://example.com/events/"];
    let limits = AccessLimits::new(None, None, Some(&events)).unwrap();
    for address in [
        "ws://example.com:5600/light",
        "https://example.com/events/x?a=b",
    ] {
        assert_eq!(limits.check_event_target(address), Ok(()), "{}", address);
    }
    for address in [
        "ws://example.com/light",
        "http://example.com/events/x",
        "https://example.com/events/../x",
        "https://example.com:5600/",
    ] {
        assert!(limits.check_event_target(address).is_err(), "{}", address);
    }
}

#[test]
fn limits_are_read_from_arguments() {
    let files = Files::new();
    let read = |options: &[(&'static str, &str)]| {
        let options = options
            .iter()
            .map(|(name, value)| (*name, value.to_string()));
        AccessLimits::from_arguments(&options.collect::<HashMap<_, _>>())
    };
    assert_eq!(read(&[]), Ok(AccessLimits::strict()));
    let all = [
        ("access:folders", "all"),
        ("access:web", "all"),
        ("access:events", "all"),
    ];
    assert_eq!(read(&all), Ok(AccessLimits::unlimited()));

    let paths = [files.folder.join("missing"), files.allowed.clone()];
    let paths = std::env::join_paths(paths).unwrap();
    let limits = read(&[
        ("access:folders", paths.to_str().unwrap()),
        ("access:web", "http://a, https://b/x"),
        ("access:events", "ws://a:1,ws://b:2"),
    ])
    .unwrap();
    assert_accepted(&limits, data(files.allowed.join("lib.txt")));
    assert_rejected(&limits, data(&files.secret));
    assert_eq!(limits.check_event_target("ws://b:2/x"), Ok(()));
    assert!(limits.check_event_target("ws://b:1/x").is_err());

    for (name, value) in [
        ("access:web", "example.com"),
        ("access:web", "file:///x"),
        ("access:events", "ftp://h"),
        ("access:events", "ws://h/name"),
        ("access:events", "ws+unix:///x.sock"),
    ] {
        let message = read(&[(name, value)]).unwrap_err();
        assert!(message.starts_with("Illegal"), "{}", message);
    }
}
