//! Tests the communication with invoked sessions.
#![cfg(all(feature = "RfsmExpressionModel", feature = "xml"))]

use rufsm::actions::ActionWrapper;
use rufsm::fsm::FinishMode;
use rufsm::fsm_executor::FsmExecutor;
#[cfg(feature = "Trace")]
use rufsm::tracer::TraceMode;

/// The executor starts the session without an invoke id.
#[test]
fn started_session_can_send_events_to_its_child() {
    let xml = "<scxml xmlns='http://www.w3.org/2005/07/scxml' version='1.0' initial='s' \
         datamodel='rfsm-expression'>\
         <state id='s'><onentry><send event='timeout' delay='5s'/></onentry>\
           <invoke id='child' type='scxml'><content>\
             <scxml xmlns='http://www.w3.org/2005/07/scxml' version='1.0' initial='c' \
               datamodel='rfsm-expression'>\
               <state id='c'><onentry><send target='#_parent' event='ready'/></onentry>\
                 <transition event='ping' target='end'/></state>\
               <final id='end'/></scxml></content></invoke>\
           <transition event='ready'><send target='#_child' event='ping'/></transition>\
           <transition event='done.invoke.child' target='pass'/>\
           <transition event='timeout' target='fail'/></state>\
         <final id='pass'/><final id='fail'/></scxml>";
    let mut session = FsmExecutor::new_without_io_processor()
        .execute_with_data_from_xml(
            xml,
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
