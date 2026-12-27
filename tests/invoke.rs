//! Tests the communication with invoked sessions.
#![cfg(all(feature = "RfsmExpressionModel", feature = "xml"))]

use rufsm::actions::ActionWrapper;
use rufsm::fsm::FinishMode;
use rufsm::fsm_executor::FsmExecutor;
#[cfg(feature = "Trace")]
use rufsm::tracer::TraceMode;

fn scxml(content: &str) -> String {
    format!(
        "<scxml xmlns='http://www.w3.org/2005/07/scxml' version='1.0' \
         datamodel='rfsm-expression'>{}</scxml>",
        content
    )
}

/// The executor starts the session without an invoke id.
fn assert_passes(content: &str) {
    let mut session = FsmExecutor::new_without_io_processor()
        .execute_with_data_from_xml(
            &scxml(content),
            ActionWrapper::new(),
            &[],
            None,
            &String::new(),
            FinishMode::KEEP,
            #[cfg(feature = "Trace")]
            TraceMode::NONE,
        )
        .unwrap();
    session.thread.take().unwrap().join().unwrap();
    let global = session.global_data.lock().unwrap();
    assert_eq!(global.final_configuration.clone().unwrap(), ["pass"]);
}

/// Invokes a child and exchanges events with it.
fn talk_to_child() -> String {
    format!(
        "<state id='s'><onentry><send event='timeout' delay='5s'/></onentry>\
           <invoke id='child' type='scxml'><content>{}</content></invoke>\
           <transition event='ready'><send target='#_child' event='ping'/></transition>\
           <transition event='done.invoke.child' target='pass'/>\
           <transition event='timeout' target='fail'/></state>\
         <final id='pass'/><final id='fail'><onentry>\
           <send target='#_parent' event='failed'/></onentry></final>",
        scxml(
            "<state id='c'><onentry><send target='#_parent' event='ready'/></onentry>\
               <transition event='ping' target='end'/></state><final id='end'/>"
        )
    )
}

#[test]
fn started_session_can_send_events_to_its_child() {
    assert_passes(&talk_to_child());
}

#[test]
fn invoked_session_can_send_events_to_its_child() {
    assert_passes(&format!(
        "<state id='top'><invoke id='middle' type='scxml'><content>{}</content></invoke>\
           <transition event='failed' target='fail'/>\
           <transition event='done.invoke.middle' target='pass'/></state>\
         <final id='pass'/><final id='fail'/>",
        scxml(&talk_to_child())
    ));
}

/// The child sends the event if it is cancelled, so always after the cancellation.
#[test]
fn events_of_cancelled_child_are_ignored() {
    assert_passes(&format!(
        "<state id='s'><invoke id='child' type='scxml'><content>{}</content></invoke>\
           <transition event='ready' target='cancelled'/></state>\
         <state id='cancelled'><onentry><send event='timeout' delay='300ms'/></onentry>\
           <transition event='late' target='fail'/>\
           <transition event='timeout' target='pass'/></state>\
         <final id='pass'/><final id='fail'/>",
        scxml(
            "<state id='c'><onentry><send target='#_parent' event='ready'/></onentry>\
             <onexit><send target='#_parent' event='late'/></onexit></state>"
        )
    ));
}
