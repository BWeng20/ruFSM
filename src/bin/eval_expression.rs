//! Demonstration and Test of ruFsm-Expressions.
//! Usage:
//!    rufsm-eval \<expressions\>
//!
//! Each argument is an expression, there are no options. So expressions can start with "-".

use std::ops::Deref;
use std::{env, process};

use rufsm::common::{info, init_logging, set_debug_output};
use rufsm::datamodel::expression_engine::RFsmExpressionDatamodel;
use rufsm::datamodel::{create_global_data_arc, Data};
use rufsm::expression_engine::parser::ExpressionParser;
#[cfg(feature = "Trace")]
use rufsm::tracer::TraceMode;

fn main() {
    init_logging();
    // Print only the results.
    set_debug_output(false);

    let expressions: Vec<String> = env::args().skip(1).collect();

    if expressions.is_empty() {
        info!("Missing argument. Please specify one ruFsm Expression");
        process::exit(1);
    }

    let ec = RFsmExpressionDatamodel::new(create_global_data_arc(
        #[cfg(feature = "Trace")]
        TraceMode::ALL,
    ));

    RFsmExpressionDatamodel::add_internal_functions_to_wrapper(
        &mut ec.global_data.lock().unwrap().actions,
    );

    for s in expressions {
        let rs = ExpressionParser::execute_str(s.as_str(), &mut ec.global_data.lock().unwrap());

        match rs {
            Ok(r) => match r.lock().unwrap().deref() {
                Data::Error(err) => println!("Error {}", err),
                value => println!("Result: {}", value),
            },
            Err(err) => {
                println!("Error {}", err);
            }
        }
    }
}
