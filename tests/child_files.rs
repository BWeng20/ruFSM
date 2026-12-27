//! Tests which files are used for invoked FSMs.
#![cfg(all(feature = "RfsmExpressionModel", feature = "xml"))]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use rufsm::actions::ActionWrapper;
use rufsm::fsm::{Fsm, ScxmlSession};
use rufsm::fsm_executor::FsmExecutor;
use rufsm::scxml_reader;
use rufsm::source_file::{FsmPackage, SourceFile};
#[cfg(feature = "Trace")]
use rufsm::tracer::TraceMode;

/// Starts the child. Ends in state "ok" if the child is the expected one.
fn parent(src: &str, expected: &str) -> String {
    format!(
        "<scxml xmlns='http://www.w3.org/2005/07/scxml' version='1.0' datamodel='rfsm-expression' initial='s'>
           <state id='s'>
             <invoke id='c' src='{src}'/>
             <transition event='child.{expected}' target='ok'/>
             <transition event='child.*' target='wrong'/>
             <transition event='error.*' target='failed'/>
           </state>
           <final id='ok'/><final id='wrong'/><final id='failed'/>
         </scxml>"
    )
}

fn child(name: &str) -> String {
    format!(
        "<scxml xmlns='http://www.w3.org/2005/07/scxml' version='1.0' datamodel='rfsm-expression' initial='e'>
           <state id='e'><onentry><send target='#_parent' event='child.{name}'/></onentry>
           <transition target='f'/></state><final id='f'/>
         </scxml>"
    )
}

/// Forwards the event of its own child.
fn child_with_child(src: &str) -> String {
    format!(
        "<scxml xmlns='http://www.w3.org/2005/07/scxml' version='1.0' datamodel='rfsm-expression' initial='s'>
           <state id='s'><invoke id='c' src='{src}'/>
             <transition event='child.*' target='f'>
               <send target='#_parent' eventexpr='_event.name'/>
             </transition>
             <transition event='error.*' target='f'>
               <send target='#_parent' event='child.failed'/>
             </transition>
           </state><final id='f'/>
         </scxml>"
    )
}

fn folder(name: &str, files: &[(&str, String)]) -> PathBuf {
    let folder = std::env::temp_dir().join(format!("rufsm_{}_{}", name, std::process::id()));
    for (name, content) in files {
        let file = folder.join(name);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, content).unwrap();
    }
    folder
}

/// Returns the final state.
fn finish(session: ScxmlSession) -> String {
    session.thread.unwrap().join().unwrap();
    let global = session.global_data.lock().unwrap();
    global.final_configuration.as_ref().unwrap().join(",")
}

fn run(fsm: Box<Fsm>, include_paths: &[PathBuf]) -> String {
    let mut executor = FsmExecutor::new_without_io_processor();
    executor.include_paths = include_paths.to_vec();
    finish(rufsm::fsm::start_fsm_with_data_and_finish_mode(
        fsm,
        ActionWrapper::new(),
        Box::new(executor),
        &[],
        rufsm::fsm::FinishMode::KEEP,
        #[cfg(feature = "Trace")]
        TraceMode::NONE,
    ))
}

fn run_file(file: &Path, include_paths: &[PathBuf]) -> String {
    run(
        scxml_reader::parse_from_xml_file(file, include_paths).unwrap(),
        include_paths,
    )
}

fn run_package(files: &[(&str, String)]) -> String {
    let files = files.iter().map(|(n, c)| (n.to_string(), c.clone()));
    let package = Arc::new(FsmPackage::new("main.scxml", files).unwrap());
    run(
        scxml_reader::parse_from_source_file(SourceFile::main_of(package), &[]).unwrap(),
        &[],
    )
}

#[test]
fn child_is_found_next_to_its_parent() {
    let folder = folder(
        "children",
        &[
            ("a/main.scxml", parent("file:child.scxml", "a")),
            ("a/child.scxml", child("a")),
            ("b/main.scxml", parent("child.scxml", "b")),
            ("b/child.scxml", child("b")),
            ("c/main.scxml", parent("child.scxml", "a")),
        ],
    );
    let include_paths = [folder.join("a")];
    let results =
        ["a", "b", "c"].map(|n| run_file(&folder.join(n).join("main.scxml"), &include_paths));
    let missing = run_file(&folder.join("c/main.scxml"), &[]);
    std::fs::remove_dir_all(&folder).unwrap();
    assert_eq!(results, ["ok", "ok", "ok"]);
    assert_eq!(missing, "failed");
}

#[test]
fn nested_child_is_found_next_to_its_own_parent() {
    let files = [
        ("main.scxml", parent("sub/middle.scxml", "sub")),
        ("sub/middle.scxml", child_with_child("child.scxml")),
        ("sub/child.scxml", child("sub")),
        ("child.scxml", child("main")),
    ];
    let folder = folder("nested", &files);
    let result = run_file(&folder.join("main.scxml"), &[]);
    std::fs::remove_dir_all(&folder).unwrap();
    assert_eq!(result, "ok");
    assert_eq!(run_package(&files), "ok");
}

/// The paths of inline FSMs start at the file that contains them.
#[test]
fn inline_child_uses_the_files_of_its_parent() {
    let main = parent("", "inline").replace(
        "<invoke id='c' src=''/>",
        &format!(
            "<invoke id='c'><content>{}</content></invoke>",
            child_with_child("child.scxml")
        ),
    );
    let files = [("main.scxml", main), ("child.scxml", child("inline"))];
    let folder = folder("inline", &files);
    let result = run_file(&folder.join("main.scxml"), &[]);
    std::fs::remove_dir_all(&folder).unwrap();
    assert_eq!(result, "ok");
    assert_eq!(run_package(&files), "ok");
}

/// FSMs of a package can also start local FSMs.
#[test]
fn package_can_use_other_files() {
    let folder = folder("outside", &[("child.scxml", child("outside"))]);
    let path = folder.join("child.scxml").display().to_string();
    let result = run_package(&[("main.scxml", parent(&path, "outside"))]);
    std::fs::remove_dir_all(&folder).unwrap();
    assert_eq!(result, "ok");
    assert_eq!(
        run_package(&[("main.scxml", parent("missing.scxml", "x"))]),
        "failed"
    );
}
