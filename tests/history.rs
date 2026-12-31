//! Tests history states without default transition.
#![cfg(all(feature = "RfsmExpressionModel", feature = "xml"))]

use rufsm::actions::ActionWrapper;
use rufsm::fsm::FinishMode;
use rufsm::fsm_executor::FsmExecutor;
#[cfg(feature = "Trace")]
use rufsm::tracer::TraceMode;

/// Returns the final states or the message of the panic that ended the session.
fn run(attributes: &str, content: &str) -> Result<Vec<String>, String> {
    let xml = format!(
        "<scxml xmlns='http://www.w3.org/2005/07/scxml' version='1.0' \
         datamodel='rfsm-expression' {}>{}</scxml>",
        attributes, content
    );
    let mut session = FsmExecutor::new_without_io_processor()
        .execute_with_data_from_xml(
            &xml,
            ActionWrapper::new(),
            &[],
            None,
            &String::new(),
            FinishMode::KEEP,
            #[cfg(feature = "Trace")]
            TraceMode::NONE,
        )
        .unwrap();
    match session.thread.take().unwrap().join() {
        Ok(()) => {
            let global = session.global_data.lock().unwrap();
            Ok(global.final_configuration.clone().unwrap())
        }
        Err(panic) => Err(match panic.downcast_ref::<String>() {
            Some(message) => message.clone(),
            None => panic.downcast_ref::<&str>().unwrap().to_string(),
        }),
    }
}

/// Such documents are illegal, but the author has to know which history is wrong.
#[test]
fn missing_default_is_reported() {
    let expected = Err(
        "History 'h' has no default transition, but state 'p' was not active before".to_string(),
    );
    let transition = "<state id='a'><transition target='h'/></state>\
                      <state id='p'><history id='h'/><state id='q'/></state>";
    assert_eq!(run("", transition), expected);
    let initial = "<state id='p' initial='h'><history id='h' type='deep'/><state id='q'/></state>";
    assert_eq!(run("initial='p'", initial), expected);
}

/// The default is only needed if the state was not active before.
#[test]
fn missing_default_is_not_needed_for_stored_states() {
    let content = "<datamodel><data id='n' expr='0'/></datamodel>\
         <state id='p' initial='q'><history id='h'/>\
           <state id='q'><transition cond='n == 1' target='fail'/><transition target='r'/></state>\
           <state id='r'><transition cond='n == 1' target='pass'/><transition target='b'/></state>\
         </state>\
         <state id='b'><onentry><assign location='n' expr='1'/></onentry><transition target='h'/></state>\
         <final id='pass'/><final id='fail'/>";
    assert_eq!(run("", content), Ok(vec!["pass".to_string()]));
}
