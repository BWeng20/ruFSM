//! Implements the SCXML Data model for rFSM Expressions.

use std::collections::HashMap;
use std::ops::Deref;
use std::rc::Rc;

use crate::actions::{Action, ActionWrapper};
#[cfg(feature = "Debug")]
use crate::common::debug;
use crate::common::{error, info};
use crate::datamodel::expression_functions::add_functions_to_wrapper;
use crate::datamodel::{
    create_data_arc, data_to_string, integer_overflow, str_to_source, Data, DataArc, Datamodel,
    DatamodelFactory, GlobalDataArc, SourceCode, EVENT_VARIABLE_FIELD_DATA,
    EVENT_VARIABLE_FIELD_INVOKE_ID, EVENT_VARIABLE_FIELD_NAME, EVENT_VARIABLE_FIELD_ORIGIN,
    EVENT_VARIABLE_FIELD_ORIGIN_TYPE, EVENT_VARIABLE_FIELD_SEND_ID, EVENT_VARIABLE_FIELD_TYPE,
    EVENT_VARIABLE_NAME,
};
use crate::event_io_processor::SYS_IO_PROCESSORS;
use crate::expression_engine::expressions::{
    Expression, ExpressionAssign, ExpressionAssignUndefined, ExpressionConstant,
};
use crate::expression_engine::parser::ExpressionParser;
use crate::fsm::{Event, ExecutableContentId, Fsm, GlobalData, StateId};

pub const RFSM_EXPRESSION_DATAMODEL: &str = "RFSM-EXPRESSION";
pub const RFSM_EXPRESSION_DATAMODEL_LC: &str = "rfsm-expression";

pub struct RFsmExpressionDatamodel {
    pub global_data: GlobalDataArc,
    null_data: DataArc,
    /// The parsed expressions, shared by all executions.
    compilations: HashMap<usize, Rc<dyn Expression>>,
}

impl RFsmExpressionDatamodel {
    pub fn new(global_data: GlobalDataArc) -> RFsmExpressionDatamodel {
        let mut datamodel = RFsmExpressionDatamodel {
            global_data,
            null_data: create_data_arc(Data::Null()),
            compilations: HashMap::new(),
        };
        // W3C: _event must not be bound until the first event is processed. It has no value until
        // then, but the name can't be used for something else.
        datamodel.initialize_read_only(EVENT_VARIABLE_NAME, Data::None());
        datamodel
    }

    /// Sets a variable. Returns false and raises "error.execution" for system variables.\
    /// *W3C says*:\
    /// The Processor MUST cause any attempt to change the value of a system variable to fail and MUST
    /// place the error 'error.execution' on the internal event queue when such an attempt is made.
    fn store(&mut self, name: &str, data: DataArc) -> bool {
        let stored = self
            .global_data
            .lock()
            .unwrap()
            .data
            .set_undefined_arc(name.to_string(), data);
        if !stored {
            self.log(format!("Can't set '{}': System variables are read-only", name).as_str());
            self.internal_error_execution();
        }
        stored
    }

    /// Get the expression for the source.\
    /// is_condition - True if the source is used as condition and must not contain assignments.
    fn compile(
        &mut self,
        source: &SourceCode,
        is_condition: bool,
    ) -> Result<Rc<dyn Expression>, String> {
        let parse = if is_condition {
            ExpressionParser::parse_condition
        } else {
            ExpressionParser::parse
        };
        if source.source_id == 0 {
            parse(source.source.clone()).map(Rc::from)
        } else {
            let compiled = self.compilations.get(&source.source_id);
            match compiled {
                None => {
                    let expression: Rc<dyn Expression> = parse(source.source.clone())?.into();
                    self.compilations
                        .insert(source.source_id, expression.clone());
                    Ok(expression)
                }
                Some(expression) => {
                    #[cfg(feature = "Debug")]
                    debug!(
                        "get expression from cache : #{} '{}' -> {:?} ",
                        source.source_id, source.source, expression
                    );
                    Ok(expression.clone())
                }
            }
        }
    }

    fn parse(&mut self, data: &Data) -> Result<Rc<dyn Expression>, String> {
        match data {
            Data::String(_)
            | Data::Boolean(_)
            | Data::Array(_)
            | Data::Map(_)
            | Data::Null()
            | Data::Integer(_)
            | Data::None()
            | Data::Double(_) => Ok(Rc::new(ExpressionConstant::new(data.clone()))),
            Data::Error(err) => Err(err.clone()),
            Data::Source(source) => self.compile(source, false),
        }
    }

    fn assign_internal(
        &mut self,
        left_expr: &Data,
        right_expr: &Data,
        allow_undefined: bool,
    ) -> bool {
        let r = match (self.parse(left_expr), self.parse(right_expr)) {
            (Ok(left_parsed), Ok(right_parsed)) => {
                let (left_parsed, right_parsed) = (Box::new(left_parsed), Box::new(right_parsed));
                let expression: Box<dyn Expression> = if allow_undefined {
                    Box::new(ExpressionAssignUndefined::new(left_parsed, right_parsed))
                } else {
                    Box::new(ExpressionAssign::new(left_parsed, right_parsed))
                };
                #[cfg(feature = "Debug")]
                debug!("assign_internal: {:?} ", expression);
                let ex = expression.execute(&mut self.global_data.lock().unwrap(), allow_undefined);
                let r = match ex {
                    Ok(_) => true,
                    Err(error) => {
                        self.log(
                            format!("Can't assign {}={}: {}", left_expr, right_expr, error)
                                .as_str(),
                        );
                        false
                    }
                };
                r
            }
            (Err(e1), _) => {
                self.log(format!("Can't assign {}={}: {}", left_expr, right_expr, e1).as_str());
                false
            }
            (_, Err(e2)) => {
                self.log(format!("Can't assign {}={}: {}", left_expr, right_expr, e2).as_str());
                false
            }
        };
        if !r {
            // W3C says:\
            // If the location expression does not denote a valid location in the data model or
            // if the value specified (by 'expr' or children) is not a legal value for the
            // location specified, the SCXML Processor must place the error 'error.execution'
            // in the internal event queue.
            self.internal_error_execution();
        }
        r
    }

    /// Executes the source. The result is always a copy, so that it can be stored and modified
    /// without affecting any variable.
    fn execute_internal_source(
        &mut self,
        source: &SourceCode,
        is_condition: bool,
    ) -> Result<DataArc, String> {
        let parser_result = self.compile(source, is_condition);
        match parser_result {
            Ok(expression) => {
                let result = expression.execute(&mut self.global_data.lock().unwrap(), false);
                match result {
                    Ok(val) => {
                        if let Data::Error(err) = val.lock().unwrap().deref() {
                            let msg = format!("Script Error: {} => {}", source, err);
                            error!("{}", msg);
                            return Err(msg);
                        }
                        Ok(val.deep_copy())
                    }
                    Err(e) => {
                        // Pretty print the error
                        let msg = format!("Script Error:  {} => {} ", source, e);
                        error!("{}", msg);
                        Err(msg)
                    }
                }
            }
            Err(err) => {
                let msg = format!("Script Error: {} => {}", source, err);
                error!("{}", msg);
                Err(msg)
            }
        }
    }

    fn execute_internal(&mut self, script: &Data, is_condition: bool) -> Result<DataArc, String> {
        if let Data::Source(source) = script {
            self.execute_internal_source(source, is_condition)
        } else {
            Ok(create_data_arc(script.clone()))
        }
    }

    pub fn add_internal_functions_to_wrapper(actions: &mut ActionWrapper) {
        actions.add_action("indexOf", Box::new(IndexOfAction {}));
        actions.add_action("length", Box::new(LengthAction {}));
        actions.add_action("isDefined", Box::new(IsDefinedAction {}));
        actions.add_action("abs", Box::new(AbsAction {}));
        actions.add_action("toString", Box::new(ToStringAction {}));
        actions.add_action("log", Box::new(LogAction {}));
        add_functions_to_wrapper(actions);
    }

    pub fn add_internal_fsm_functions(&mut self, fsm: &mut Fsm) {
        let mut guard = self.global_data.lock().unwrap();
        Self::add_internal_functions_to_wrapper(&mut guard.internal_functions);
        guard
            .internal_functions
            .add_action("In", Box::new(InAction::new(fsm)));
    }

    fn resolve_source_data(&mut self, data: &Data) -> Result<DataArc, String> {
        if let Data::Source(_) = &data {
            self.execute_internal(data, false)
        } else {
            Ok(create_data_arc(data.clone()))
        }
    }
}

pub struct RFsmExpressionDatamodelFactory {}

impl DatamodelFactory for RFsmExpressionDatamodelFactory {
    fn create(
        &mut self,
        global_data: GlobalDataArc,
        _options: &HashMap<String, String>,
    ) -> Box<dyn Datamodel> {
        Box::new(RFsmExpressionDatamodel::new(global_data))
    }
}

fn option_to_data_value(val: &Option<String>) -> Data {
    match val {
        Some(s) => Data::String(s.clone()),
        None => Data::Null(),
    }
}

/// Action to implement the mandatory SCXML-Datamodel function "In".
#[derive(Clone)]
pub struct InAction {
    pub state_name_to_id: HashMap<String, StateId>,
}

impl InAction {
    pub fn new(fsm: &mut Fsm) -> InAction {
        let mut state_name_to_id = HashMap::new();
        for state in fsm.states.as_slice() {
            state_name_to_id.insert(state.name.clone(), state.id);
        }

        InAction { state_name_to_id }
    }
}

impl Action for InAction {
    fn execute(&self, arguments: &[Data], global: &GlobalData) -> Result<Data, String> {
        if arguments.len() == 1 {
            match &arguments[0] {
                Data::String(state_name) => {
                    let r = match self.state_name_to_id.get(state_name) {
                        None => false,
                        Some(state_id) => global.configuration.data.contains(state_id),
                    };
                    #[cfg(feature = "Debug")]
                    debug!("In('{}') -> {}", state_name, r);
                    Ok(Data::Boolean(r))
                }
                _ => Err("Illegal argument type for 'In'".to_string()),
            }
        } else {
            Err("Wrong arguments for 'In'.".to_string())
        }
    }

    fn get_copy(&self) -> Box<dyn Action> {
        Box::new(self.clone())
    }
}

#[derive(Clone)]
pub struct ToStringAction {}

impl Action for ToStringAction {
    fn execute(&self, arguments: &[Data], _global: &GlobalData) -> Result<Data, String> {
        if arguments.len() == 1 {
            match data_to_string(&arguments[0]) {
                Ok(s) => Ok(Data::String(s)),
                Err(err) => Err(err),
            }
        } else {
            Err("Wrong number of arguments for 'toString'.".to_string())
        }
    }

    fn get_copy(&self) -> Box<dyn Action> {
        Box::new(self.clone())
    }
}

#[derive(Clone)]
pub struct IndexOfAction {}

impl Action for IndexOfAction {
    fn execute(&self, arguments: &[Data], _global: &GlobalData) -> Result<Data, String> {
        if arguments.len() == 2 {
            match (&arguments[0], &arguments[1]) {
                (Data::String(s1), Data::String(s2)) => {
                    let r = match s1.find(s2) {
                        None => -1,
                        // Convert the byte offset to the number of characters.
                        Some(idx) => s1[..idx].chars().count() as i64,
                    };
                    #[cfg(feature = "Debug")]
                    debug!("indexOf({},{}) -> {}", s1, s2, r);
                    Ok(Data::Integer(r))
                }
                (_, _) => Err("Illegal argument types for 'indexOf'".to_string()),
            }
        } else {
            Err("Wrong arguments for 'indexOf'.".to_string())
        }
    }

    fn get_copy(&self) -> Box<dyn Action> {
        Box::new(self.clone())
    }
}

#[derive(Clone)]
pub struct LengthAction {}

impl Action for LengthAction {
    fn execute(&self, arguments: &[Data], _global: &GlobalData) -> Result<Data, String> {
        if arguments.len() == 1 {
            let r = match &arguments[0] {
                Data::String(s) => s.chars().count(),
                Data::Array(a) => a.len(),
                Data::Map(m) => m.len(),
                Data::Source(s) => s.as_str().chars().count(),
                _ => {
                    return Err("Wrong argument type for 'length'.".to_string());
                }
            };
            Ok(Data::Integer(r as i64))
        } else {
            Err("Wrong number of arguments for 'length'.".to_string())
        }
    }

    fn get_copy(&self) -> Box<dyn Action> {
        Box::new(self.clone())
    }
}

#[derive(Clone)]
pub struct AbsAction {}

impl Action for AbsAction {
    fn execute(&self, arguments: &[Data], _global: &GlobalData) -> Result<Data, String> {
        if arguments.len() == 1 {
            match &arguments[0] {
                Data::Integer(value) => match value.checked_abs() {
                    Some(result) => Ok(Data::Integer(result)),
                    None => Err(integer_overflow("abs")),
                },
                Data::Double(value) => Ok(Data::Double(value.abs())),
                _ => Err("Wrong argument type for 'abs'.".to_string()),
            }
        } else {
            Err("Wrong number of arguments for 'abs'.".to_string())
        }
    }

    fn get_copy(&self) -> Box<dyn Action> {
        Box::new(self.clone())
    }
}

#[derive(Clone)]
pub struct IsDefinedAction {}

impl Action for IsDefinedAction {
    fn execute(&self, arguments: &[Data], _global: &GlobalData) -> Result<Data, String> {
        if arguments.len() == 1 {
            match &arguments[0] {
                Data::Error(_) | Data::None() => Ok(Data::Boolean(false)),
                _ => Ok(Data::Boolean(true)),
            }
        } else {
            Err("Wrong number of arguments for 'isDefined'.".to_string())
        }
    }

    fn get_copy(&self) -> Box<dyn Action> {
        Box::new(self.clone())
    }
}

#[derive(Clone)]
pub struct LogAction {}

impl Action for LogAction {
    fn execute(&self, arguments: &[Data], _global: &GlobalData) -> Result<Data, String> {
        if arguments.len() == 1 {
            match data_to_string(&arguments[0]) {
                Ok(message) => {
                    info!("{}", message);
                    Ok(Data::None())
                }
                Err(err) => Err(err),
            }
        } else {
            Err("Wrong number of arguments for 'log'.".to_string())
        }
    }

    fn get_copy(&self) -> Box<dyn Action> {
        Box::new(self.clone())
    }
}

impl Datamodel for RFsmExpressionDatamodel {
    fn global(&mut self) -> &mut GlobalDataArc {
        &mut self.global_data
    }
    fn global_s(&self) -> &GlobalDataArc {
        &self.global_data
    }

    fn get_name(&self) -> &str {
        RFSM_EXPRESSION_DATAMODEL
    }

    fn add_functions(&mut self, fsm: &mut Fsm) {
        self.add_internal_fsm_functions(fsm);
    }

    fn set_ioprocessors(&mut self) {
        let session_id = self.global_s().lock().unwrap().session_id;
        let mut io_processors_dings = HashMap::new();
        for (name, processor) in &self.global_data.lock().unwrap().io_processors {
            let mut processor_data = HashMap::new();
            let location = create_data_arc(Data::String(
                processor.lock().unwrap().get_location(session_id),
            ));
            processor_data.insert("location".to_string(), location);
            io_processors_dings.insert(name.clone(), create_data_arc(Data::Map(processor_data)));
        }
        self.initialize_read_only(SYS_IO_PROCESSORS, Data::Map(io_processors_dings));
    }

    fn set_from_state_data(&mut self, data: &HashMap<String, DataArc>, set_data: bool) {
        for (name, value) in data {
            if set_data {
                let new_value = match value.lock().unwrap().deref() {
                    Data::Source(src) if src.is_empty() => create_data_arc(Data::Null()),
                    // The data from state-data needs to be evaluated
                    Data::Source(src) => match self.execute_internal_source(src, false) {
                        Ok(val) => val,
                        Err(err) => {
                            error!("Error on Initialize '{}': {}", name, err);
                            // W3C says:
                            // If the value specified for a <data> element (by 'src', children, or
                            // the environment) is not a legal data value, the SCXML Processor MUST
                            // raise place error.execution in the internal event queue and MUST
                            // create an empty data element in the data model with the specified id.
                            self.internal_error_execution();
                            create_data_arc(Data::None())
                        }
                    },
                    _ => value.clone(),
                };
                self.store(name, new_value);
            } else {
                // For system variables, the error is raised later with the value.
                let global = &mut self.global_data.lock().unwrap();
                global.data.set_undefined(name.clone(), Data::None());
            }
        }
    }

    fn initialize_read_only_arc(&mut self, name: &str, mut value: DataArc) {
        value.set_readonly(true);
        self.global_data
            .lock()
            .unwrap()
            .data
            .set_undefined_arc(name.to_string(), value);
    }

    fn set_arc(&mut self, name: &str, data: DataArc, allow_undefined: bool) {
        if allow_undefined || self.global_data.lock().unwrap().data.get(name).is_some() {
            self.store(name, data);
        }
    }

    fn set_by_location(&mut self, location: &str, data: Data) -> Result<(), String> {
        let left = ExpressionParser::parse(location.to_string())?;
        let assignment =
            ExpressionAssignUndefined::new(left, Box::new(ExpressionConstant::new(data)));
        let mut global = self.global_data.lock().unwrap();
        assignment.execute(&mut global, true).map(|_| ())
    }

    fn set_event(&mut self, event: &Event) {
        let data_value = match &event.param_values {
            None => match &event.content {
                None => self.null_data.clone(),
                Some(cd) => match self.resolve_source_data(cd) {
                    Ok(val) => val,
                    Err(err) => {
                        // W3C: If the conversion is not possible, the Processor MUST leave the
                        // field blank and MUST place an error 'error.execution' in the internal
                        // event queue.
                        error!("Can't eval event content '{}': {}", cd, err);
                        self.internal_error_execution();
                        self.null_data.clone()
                    }
                },
            },
            Some(pv) => {
                let mut data = HashMap::with_capacity(pv.len());
                for pair in pv.iter() {
                    match self.resolve_source_data(&pair.value) {
                        Ok(val) => {
                            data.insert(pair.name.clone(), val);
                        }
                        Err(err) => {
                            error!(
                                "Can set event data '{} = {}': {}",
                                pair.name, pair.value, err
                            );
                            self.internal_error_execution();
                        }
                    }
                }
                create_data_arc(Data::Map(data))
            }
        };

        let mut event_props = HashMap::with_capacity(7);

        event_props.insert(
            EVENT_VARIABLE_FIELD_NAME.to_string(),
            create_data_arc(Data::String(event.name.clone())),
        );
        event_props.insert(
            EVENT_VARIABLE_FIELD_TYPE.to_string(),
            create_data_arc(Data::String(event.etype.name().to_string())),
        );
        event_props.insert(
            EVENT_VARIABLE_FIELD_SEND_ID.to_string(),
            create_data_arc(option_to_data_value(&event.sendid)),
        );
        event_props.insert(
            EVENT_VARIABLE_FIELD_ORIGIN.to_string(),
            create_data_arc(option_to_data_value(&event.origin)),
        );
        event_props.insert(
            EVENT_VARIABLE_FIELD_ORIGIN_TYPE.to_string(),
            create_data_arc(option_to_data_value(&event.origin_type)),
        );
        event_props.insert(
            EVENT_VARIABLE_FIELD_INVOKE_ID.to_string(),
            create_data_arc(option_to_data_value(&event.invoke_id)),
        );
        event_props.insert(EVENT_VARIABLE_FIELD_DATA.to_string(), data_value);

        let mut ds = self.global_data.lock().unwrap();
        let event_name = EVENT_VARIABLE_NAME.to_string();
        // READONLY
        let mut event_arc = create_data_arc(Data::Map(event_props));
        event_arc.set_readonly(true);
        ds.data.map.remove(&event_name);
        ds.data.set_undefined_arc(event_name, event_arc);
    }

    fn assign(&mut self, left_expr: &Data, right_expr: &Data) -> bool {
        self.assign_internal(left_expr, right_expr, false)
    }

    fn get_by_location(&mut self, location: &str) -> Result<DataArc, String> {
        match self.execute_internal(&str_to_source(location), false) {
            Err(msg) => {
                self.internal_error_execution();
                Err(msg)
            }
            Ok(val) => Ok(val),
        }
    }

    fn clear(&mut self) {}

    fn execute(&mut self, script: &Data) -> Result<DataArc, String> {
        let r = self.execute_internal(script, false)?;
        if let Data::Error(err) = r.lock().unwrap().deref() {
            return Err(err.clone());
        }
        Ok(r)
    }

    fn execute_for_each(
        &mut self,
        array_expression: &Data,
        item_name: &str,
        index: &str,
        execute_body: &mut dyn FnMut(&mut dyn Datamodel) -> bool,
    ) -> bool {
        #[cfg(feature = "Debug")]
        debug!("ForEach: array: {}", array_expression);
        let data = self.execute_internal(array_expression, false);
        match data {
            Ok(r) => {
                let items: Vec<DataArc> = match r.lock().unwrap().deref() {
                    Data::Map(map) => map.values().cloned().collect(),
                    Data::Array(array) => array.clone(),
                    _ => {
                        self.log("Resulting value is not a supported collection.");
                        self.internal_error_execution();
                        return false;
                    }
                };
                // Creates the item variable. Raises the error if the name is illegal.
                if !self.assign_internal(&str_to_source(item_name), &Data::Null(), true) {
                    return false;
                }
                for (idx, item) in items.into_iter().enumerate() {
                    #[cfg(feature = "Debug")]
                    debug!("ForEach: #{} {}={}", idx, item_name, item);
                    self.store(item_name, item);
                    if !index.is_empty()
                        && !self.store(index, create_data_arc(Data::Integer(idx as i64)))
                    {
                        return false;
                    }
                    if !execute_body(self) {
                        return false;
                    }
                }
                true
            }
            Err(e) => {
                self.log(&e.to_string());
                self.internal_error_execution();
                false
            }
        }
    }

    fn execute_condition(&mut self, script: &Data) -> Result<bool, String> {
        // W3C:
        // B.2.3 Conditional Expressions
        //   The Processor must convert ECMAScript expressions used in conditional expressions into their effective boolean
        //   value using the ToBoolean operator as described in Section 9.2 of [ECMASCRIPT-262].
        // EMCA says:
        //  1. If argument is a Boolean, return argument.
        //  2. If argument is one of undefined, null, +0𝔽, -0𝔽, NaN, 0ℤ, or the empty String, return false.
        //  3. If argument is an Object and argument has an [[IsHTMLDDA]] internal slot, return false.
        //     Remark: we have no such thing here.
        //  4. Return true.
        // W3C also says that conditions must not have side effects, so assignments are rejected.
        let r = match self.execute_internal(script, true) {
            Ok(val) => match val.arc.lock().unwrap().deref() {
                Data::Integer(v) => Ok(*v != 0),
                Data::Double(v) => Ok(!(v.is_nan() || *v == 0f64)),
                Data::Source(s) => Ok(!s.is_empty()),
                Data::String(s) => Ok(!s.is_empty()),
                Data::Boolean(b) => Ok(*b),
                Data::Array(_) => Ok(true),
                Data::Map(_) => Ok(true),
                Data::Null() => Ok(false),
                Data::None() => Ok(false),
                Data::Error(error) => Err(error.clone()),
            },
            Err(msg) => Err(msg),
        };
        #[cfg(feature = "Debug")]
        debug!("execute_condition: {} => {:?}", script, r);
        r
    }

    #[allow(non_snake_case)]
    fn executeContent(&mut self, fsm: &Fsm, content_id: ExecutableContentId) -> bool {
        let ec = fsm.executableContent.get((content_id - 1) as usize);
        for e in ec.unwrap().iter() {
            if !e.execute(self, fsm) {
                return false;
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::rc::Rc;

    use crate::actions::Action;
    use crate::common::init_logging;
    use crate::datamodel::expression_engine::RFsmExpressionDatamodel;
    use crate::datamodel::{
        create_data_arc, create_global_data_arc, str_to_source, Data, Datamodel, SourceCode,
    };
    use crate::expression_engine::expressions::ExpressionResult;
    use crate::expression_engine::parser::ExpressionParser;
    use crate::fsm::{CommonContent, Event, Fsm, GlobalData, ParamPair, Parameter};
    #[cfg(feature = "Trace")]
    use crate::tracer::TraceMode;

    #[test]
    fn index_of_works() {
        init_logging();
        let gd = create_global_data_arc(
            #[cfg(feature = "Trace")]
            TraceMode::ALL,
        );
        RFsmExpressionDatamodel::add_internal_functions_to_wrapper(&mut gd.lock().unwrap().actions);

        // As normal function.
        let rs =
            ExpressionParser::execute("indexOf('abc', 'bc')".to_string(), &mut gd.lock().unwrap());

        assert_eq!(rs, Ok(create_data_arc(Data::Integer(1i64))));

        // As Member function.
        let rs =
            ExpressionParser::execute("'abc'.indexOf('bc')".to_string(), &mut gd.lock().unwrap());

        assert_eq!(rs, Ok(create_data_arc(Data::Integer(1i64))));

        println!("{:?}", rs);
    }

    #[test]
    fn strings_are_counted_in_characters() {
        let mut ec = create_datamodel_with_map();
        for condition in [
            "length('\u{e4}\u{f6}') == 2",
            "'\u{20ac}uro'.length() == 4",
            "length('\u{1f600}') == 1",
            "length('') == 0",
            "indexOf('\u{e4}b', 'b') == 1",
            "'a\u{f6}\u{20ac}c'.indexOf('\u{20ac}c') == 2",
            "indexOf('\u{e4}b', '\u{e4}') == 0",
            "indexOf('\u{e4}b', 'x') == -1",
        ] {
            assert_conditions(&mut ec, "nothing", &[condition]);
        }
    }

    #[test]
    fn length_works() {
        init_logging();
        let gd = create_global_data_arc(
            #[cfg(feature = "Trace_Method")]
            TraceMode::ALL,
        );
        RFsmExpressionDatamodel::add_internal_functions_to_wrapper(&mut gd.lock().unwrap().actions);

        // As normal function.
        // On text
        let rs = ExpressionParser::execute("length('abc')".to_string(), &mut gd.lock().unwrap());
        assert_eq!(
            rs,
            ExpressionResult::Ok(create_data_arc(Data::Integer(3i64)))
        );

        // On an array
        let rs =
            ExpressionParser::execute("length([1,2,3,4])".to_string(), &mut gd.lock().unwrap());
        assert_eq!(
            rs,
            ExpressionResult::Ok(create_data_arc(Data::Integer(4i64)))
        );
        // On a map
        let mut m = HashMap::new();
        m.insert("a".to_string(), create_data_arc(Data::Integer(1i64)));
        m.insert("b".to_string(), create_data_arc(Data::Integer(5i64)));
        m.insert("c".to_string(), create_data_arc(Data::Integer(4i64)));
        m.insert("d".to_string(), create_data_arc(Data::Integer(3i64)));
        m.insert("e".to_string(), create_data_arc(Data::Integer(2i64)));
        gd.lock()
            .unwrap()
            .data
            .map
            .insert("v1".to_string(), create_data_arc(Data::Map(m)));
        let rs = ExpressionParser::execute("v1.length()".to_string(), &mut gd.lock().unwrap());
        assert_eq!(
            rs,
            ExpressionResult::Ok(create_data_arc(Data::Integer(5i64)))
        );

        // As Member function.
        let rs = ExpressionParser::execute("'abc'.length()".to_string(), &mut gd.lock().unwrap());
        assert_eq!(
            rs,
            ExpressionResult::Ok(create_data_arc(Data::Integer(3i64)))
        );

        println!("{:?}", rs);
    }

    #[test]
    fn abs_of_works() {
        init_logging();
        let gd = create_global_data_arc(
            #[cfg(feature = "Trace_Method")]
            TraceMode::ALL,
        );
        RFsmExpressionDatamodel::add_internal_functions_to_wrapper(&mut gd.lock().unwrap().actions);

        // As normal function.
        let rs = ExpressionParser::execute("abs(-102.111)".to_string(), &mut gd.lock().unwrap());

        assert_eq!(rs, Ok(create_data_arc(Data::Double(102.111))));

        // As Member function.
        let rs = ExpressionParser::execute_str("abs(-124)", &mut gd.lock().unwrap());

        assert_eq!(rs, Ok(create_data_arc(Data::Integer(124))));

        // The absolute value of the smallest integer is out of range.
        let rs =
            ExpressionParser::execute_str("abs(-9223372036854775808)", &mut gd.lock().unwrap());

        assert_eq!(rs, Err("Integer overflow in 'abs'".to_string()));
    }

    #[test]
    fn illegal_event_content_raises_error() {
        let mut ec = RFsmExpressionDatamodel::new(create_global_data_arc(
            #[cfg(feature = "Trace_Method")]
            TraceMode::ALL,
        ));
        let mut event = Event::new_simple("x");
        event.content = Some(str_to_source("nope"));
        ec.set_event(&event);

        let mut guard = ec.global_data.lock().unwrap();
        assert_eq!(guard.internalQueue.dequeue().name, "error.execution");
        assert!(guard.internalQueue.isEmpty());
        let rs = ExpressionParser::execute_str("_event.data", &mut guard);
        assert_eq!(rs, Ok(create_data_arc(Data::Null())));
    }

    #[test]
    fn received_text_is_not_executed() {
        let mut ec = RFsmExpressionDatamodel::new(create_global_data_arc(
            #[cfg(feature = "Trace_Method")]
            TraceMode::ALL,
        ));
        for text in ["1+1", "x ?= 1", "{\"k\":1}"] {
            let mut event = Event::new_simple("x");
            event.content = Some(Data::String(text.to_string()));
            event.content_is_text = true;
            ec.set_event(&event);

            let mut guard = ec.global_data.lock().unwrap();
            assert!(guard.internalQueue.isEmpty());
            let rs = ExpressionParser::execute_str("_event.data", &mut guard);
            assert_eq!(rs, Ok(create_data_arc(Data::String(text.to_string()))));
        }
    }

    /// Action to check which one is used.
    #[derive(Clone)]
    struct CustomAction {}

    impl Action for CustomAction {
        fn execute(&self, _arguments: &[Data], _global: &GlobalData) -> Result<Data, String> {
            Ok(Data::String("custom".to_string()))
        }

        fn get_copy(&self) -> Box<dyn Action> {
            Box::new(self.clone())
        }
    }

    #[test]
    fn custom_actions_replace_internal_functions() {
        let mut ec = create_datamodel_with_event();
        let mut actions = ec.global_data.lock().unwrap().actions.get_copy();
        for name in ["myAction", "length"] {
            actions.add_action(name, Box::new(CustomAction {}));
        }
        for condition in [
            "myAction() == 'custom'",
            "length('a') == 'custom'",
            "abs(-1) == 1",
            "In('unknown') == false",
        ] {
            let rs = ec.execute_condition(&str_to_source(condition));
            assert_eq!(rs, Ok(true), "{}", condition);
        }
        assert!(ec.execute(&str_to_source("unknownAction()")).is_err());
        // Invoked sessions use the same actions, but possibly some other datamodel.
        assert_eq!(actions.lock().len(), 2);
    }

    /// Each session has its own states.
    #[test]
    #[cfg(feature = "xml")]
    fn in_works_after_a_session_was_invoked() {
        let xml = "<scxml initial='a' datamodel='rfsm-expression'>
  <state id='a'>
    <invoke type='scxml'><content>
      <scxml initial='x' datamodel='rfsm-expression'>
        <state id='x'>
          <transition cond=\"In('x') and not In('a')\" target='y'/>
        </state>
        <state id='y'>
          <onentry><send event='ready' target='#_parent'/></onentry>
        </state>
      </scxml>
    </content></invoke>
    <transition event='ready' cond=\"In('a') and not In('y')\" target='pass'/>
    <transition event='ready' target='fail'/>
  </state>
  <final id='pass'/><final id='fail'/>
</scxml>";
        assert!(crate::test::run_test_manual(
            "in_works_after_a_session_was_invoked",
            &HashMap::new(),
            crate::scxml_reader::parse_from_xml(xml.to_string()).unwrap(),
            &Vec::new(),
            #[cfg(feature = "Trace")]
            TraceMode::STATES,
            2000,
            &vec!["pass".to_string()],
        ));
    }

    /// Creates a datamodel with system variables and the event data
    /// `{'m': {'k': 1}, 'list': [1,2]}`.
    fn create_datamodel_with_event() -> RFsmExpressionDatamodel {
        let mut ec = RFsmExpressionDatamodel::new(create_global_data_arc(
            #[cfg(feature = "Trace_Method")]
            TraceMode::ALL,
        ));
        ec.add_functions(&mut Fsm::new());
        ec.initialize_read_only("_sessionid", Data::Integer(1));
        let mut event = Event::new_simple("e");
        event.param_values = Some(vec![
            ParamPair::new_moved("m".to_string(), str_to_source("{'k':1}")),
            ParamPair::new_moved("list".to_string(), str_to_source("[1,2]")),
        ]);
        ec.set_event(&event);
        ec
    }

    #[test]
    fn conditions_reject_assignments() {
        let mut ec = create_datamodel_with_event();
        execute_all(&mut ec, "a ?= 5");
        for condition in [
            "a = 1",
            "a ?= 1",
            "b ?= 1",
            "a == 5 & (a = 1)",
            "a == 1 & (a = 1)",
            "length([a = 1]) == 1",
            "a = 1; true",
        ] {
            for source_id in [0, 4711] {
                let source = Data::Source(SourceCode::new(condition, source_id));
                // The second time the source could be in the cache.
                for _ in 0..2 {
                    let error = ec.execute_condition(&source).unwrap_err();
                    assert!(
                        error.contains("Illegal assignment in condition"),
                        "'{}' results in {}",
                        condition,
                        error
                    );
                }
            }
        }
        for condition in ["a == 5", "!isDefined(b)", "a <= 5 & a >= 5 & a != 4"] {
            let rs = ec.execute_condition(&str_to_source(condition));
            assert_eq!(rs, Ok(true), "{}", condition);
        }
        // Outside of conditions nothing changes.
        execute_all(&mut ec, "a = 1; b ?= (a = 2)");
    }

    #[test]
    fn syntax_errors_contain_source_and_reason() {
        let mut ec = create_datamodel_with_event();
        let expected = "Script Error: a b => Operator expected before 'b' at column 3";
        let source = str_to_source("a b");
        assert_eq!(ec.execute(&source).unwrap_err(), expected);
        assert_eq!(ec.execute_expression(&source).unwrap_err(), expected);
        assert_eq!(ec.execute_condition(&source).unwrap_err(), expected);
    }

    #[test]
    fn integer_overflow_is_an_error() {
        let mut ec = create_datamodel_with_event();
        execute_all(
            &mut ec,
            "max ?= 9223372036854775807; min ?= -9223372036854775808",
        );
        for (expression, operator) in [
            ("max + 1", "+"),
            ("min + -1", "+"),
            ("min - 1", "-"),
            ("0 - min", "-"),
            ("-min", "-"),
            ("max * 2", "*"),
            ("min * -1", "*"),
            ("min.abs()", "abs"),
        ] {
            let error = ec.execute(&str_to_source(expression)).unwrap_err();
            let expected = format!("Integer overflow in '{}'", operator);
            assert!(
                error.contains(&expected),
                "{} results in {}",
                expression,
                error
            );
        }
        for condition in [
            "max - 1 + 1 == max",
            "min + 1 - 1 == min",
            "-max - 1 == min",
            "max * -1 == min + 1",
            "min % -1 == 0",
            "abs(min + 1) == max",
            // Doubles have a larger range.
            "max * 2.0 > 1.8e19",
            "max + 1.0 > 9.2e18",
        ] {
            let rs = ec.execute_condition(&str_to_source(condition));
            assert_eq!(rs, Ok(true), "{}", condition);
        }
    }

    /// A failed operand must not be compared like a value.
    #[test]
    fn errors_of_operands_are_reported() {
        let mut ec = create_datamodel_with_event();
        for expression in [
            "9223372036854775807 + 1 == 5",
            "9223372036854775807 + 1 != 5",
            "5 != 9223372036854775807 * 2",
            "true + false == false",
            "5 / 0 == 1",
            "1 != 5 % 0",
            "'a' * 2 == null + 1",
            "!('a' < 1 == true)",
            "5 / 0 == 1 | true",
            "true & 5 / 0 != 1",
            "[5 / 0 == 1]",
            "result ?= 5 / 0",
        ] {
            let source = str_to_source(expression);
            let rs = ec.execute(&source);
            assert!(rs.is_err(), "{} results in {:?}", expression, rs);
            let rs = ec.execute_condition(&source);
            assert!(rs.is_err(), "Condition {} results in {:?}", expression, rs);
        }
        for condition in [
            "!isDefined(result)",
            "true | 5 / 0 == 1",
            "(false & 5 / 0 == 1) == false",
            "!isDefined(5 / 0 == 1)",
            "default(5 / 0 != 1, 'x') == 'x'",
        ] {
            let rs = ec.execute_condition(&str_to_source(condition));
            assert_eq!(rs, Ok(true), "{}", condition);
        }
    }

    #[test]
    fn booleans_can_not_be_added() {
        let mut ec = create_datamodel_with_event();
        for expression in ["true + false", "true + true", "true + 1", "1 + false"] {
            let error = ec.execute(&str_to_source(expression)).unwrap_err();
            assert!(
                error.contains("Wrong argument types for '+'"),
                "{} results in {}",
                expression,
                error
            );
        }
        for condition in ["'is ' + true == 'is true'", "[1] + true == [1,true]"] {
            let rs = ec.execute_condition(&str_to_source(condition));
            assert_eq!(rs, Ok(true), "{}", condition);
        }
    }

    #[test]
    fn errors_in_arrays_and_maps_are_reported() {
        let mut ec = create_datamodel_with_event();
        for script in [
            "[null + 1]",
            "[1, '5' * 2]",
            "[[1, [null + 1]]]",
            "{'k': null + 1}",
            "{(null + 1): 1}",
            "[{'k': [null + 1]}]",
            "x ?= [null + 1]",
            "[null + 1].length()",
        ] {
            let rs = ec.execute(&str_to_source(script));
            assert!(rs.is_err(), "'{}' results in {:?}", script, rs);
        }
        for condition in ["!isDefined(x)", "!isDefined([null + 1])"] {
            let rs = ec.execute_condition(&str_to_source(condition));
            assert_eq!(rs, Ok(true), "{}", condition);
        }
    }

    fn assert_system_variables_unchanged(ec: &mut RFsmExpressionDatamodel, hint: &str) {
        for condition in [
            "_sessionid == 1",
            "_event.name == 'e'",
            "length(_event) == 7",
            "length(_event.data) == 2",
            "_event.data.m == {'k':1}",
            "_event.data.list == [1,2]",
        ] {
            assert_eq!(
                ec.execute_condition(&str_to_source(condition)),
                Ok(true),
                "{} after '{}'",
                condition,
                hint
            );
        }
    }

    #[test]
    fn system_variables_are_read_only() {
        let mut ec = create_datamodel_with_event();
        // There is no session that handles the errors.
        ec.global_data.lock().unwrap().error_limit = 0;
        for location in [
            "_sessionid",
            "_event",
            "_event.name",
            "_event['name']",
            "_event.data",
            "_event.data.m",
            "_event.data.m.k",
            "_event['data'].m['k']",
            "_event.data.list[0]",
            "[_event.data.m][0].k",
            "{'m':_event.data.m}.m.k",
            // Not existing members must not be created.
            "_event.unknown",
            "_event['unknown']",
            "_event.data.m.unknown",
        ] {
            for operator in ["=", "?="] {
                let script = format!("{} {} 5", location, operator);
                let rs = ec.execute(&str_to_source(script.as_str()));
                assert!(rs.is_err(), "'{}' results in {:?}", script, rs);
                assert_system_variables_unchanged(&mut ec, script.as_str());
            }
            // <assign>
            assert!(!ec.assign(&str_to_source(location), &str_to_source("5")));
            assert_system_variables_unchanged(&mut ec, location);
            let mut guard = ec.global_data.lock().unwrap();
            assert_eq!(guard.internalQueue.dequeue().name, "error.execution");
            assert!(guard.internalQueue.isEmpty());
        }
    }

    /// "null" is no value, so it is neither less nor greater than a number.
    #[test]
    fn null_is_not_a_number() {
        let mut ec = RFsmExpressionDatamodel::new(create_global_data_arc(
            #[cfg(feature = "Trace")]
            TraceMode::NONE,
        ));
        ec.add_functions(&mut Fsm::new());
        // <data id="count"/>
        ec.set_from_state_data(
            &HashMap::from([("count".to_string(), create_data_arc(str_to_source("")))]),
            true,
        );
        for operator in ["<", "<=", ">", ">=", "+", "-", "*", "/", "%"] {
            for (left, right) in [
                ("null", "1"),
                ("1", "null"),
                ("null", "2.5"),
                ("null", "null"),
                ("count", "5"),
                ("5", "count"),
            ] {
                let script = format!("{left} {operator} {right}");
                assert!(ec.execute(&str_to_source(&script)).is_err(), "{}", script);
                let condition = str_to_source(&script);
                assert!(ec.execute_condition(&condition).is_err(), "{}", script);
            }
        }
        for condition in [
            "null == null",
            "count == null",
            "null != 0",
            "count != 0",
            "!(null == 0)",
            "[null] != [0]",
            "default(count, 0) < 5",
            "count == null or count < 5",
            "!(count != null and count < 5)",
        ] {
            let result = ec.execute_condition(&str_to_source(condition));
            assert_eq!(result, Ok(true), "{}", condition);
        }
    }

    /// Parsed expressions are shared, but the values are always copied.
    #[test]
    fn shared_expressions_have_independent_values() {
        let mut ec = RFsmExpressionDatamodel::new(create_global_data_arc(
            #[cfg(feature = "Trace")]
            TraceMode::NONE,
        ));
        let mut source_id = 0;
        let mut source = |script: &str| {
            source_id += 1;
            SourceCode::new(script, source_id)
        };
        let script = source("a ?= [1, {'k':'x'}]; a[0] = a[0] + 5; a[1].k = a[1].k + 'y'; a");
        let first = ec.compile(&script, false).unwrap();
        let second = ec.compile(&script, false).unwrap();
        assert!(Rc::ptr_eq(&first, &second));

        // All executions start with the original constants.
        let script = Data::Source(script);
        let reset = Data::Source(source("a = 0"));
        for _ in 0..3 {
            let result = ec.execute(&script).unwrap();
            assert_eq!(result.lock().unwrap().to_string(), "[6,{'k':xy}]");
            // The result doesn't belong to the variable or the expression.
            *result.lock().unwrap() = Data::Null();
            assert_eq!(ec.execute_condition(&str_to_source("a[0] == 6")), Ok(true));
            ec.execute(&reset).unwrap();
        }

        // <assign location="b" expr="a"/>
        ec.execute(&script).unwrap();
        ec.execute(&str_to_source("b ?= 0")).unwrap();
        let (location, expression) = (Data::Source(source("b")), Data::Source(source("a")));
        let modify = Data::Source(source("b[1].k = 5"));
        for _ in 0..3 {
            assert!(ec.assign(&location, &expression));
            assert_eq!(ec.execute_condition(&str_to_source("b == a")), Ok(true));
            ec.execute(&modify).unwrap();
            let condition = str_to_source("b[1].k == 5 and a[1].k == 'xy'");
            assert_eq!(ec.execute_condition(&condition), Ok(true));
        }
    }

    /// W3C 5.10: _event must not be bound until the first event is processed.
    #[test]
    fn event_is_reserved_before_the_first_event() {
        for (script, expected) in [
            ("isDefined(_event)", Some("false")),
            ("isDefined(_event.name)", Some("false")),
            ("default(_event, 1)", Some("1")),
            // Reading
            ("_event", None),
            ("_event.name", None),
            ("_event == null", None),
            ("_event + 'x'", None),
            ("[_event]", None),
            ("a ?= _event", None),
            // Writing
            ("_event = 5", None),
            ("_event ?= 5", None),
            ("_event.name = 5", None),
            ("_event.name ?= 5", None),
        ] {
            let mut ec = RFsmExpressionDatamodel::new(create_global_data_arc(
                #[cfg(feature = "Trace")]
                TraceMode::NONE,
            ));
            ec.add_functions(&mut Fsm::new());
            let result = ec.execute(&str_to_source(script)).ok();
            let result = result.map(|value| value.lock().unwrap().to_string());
            assert_eq!(result.as_deref(), expected, "{}", script);
            assert_eq!(
                ec.execute_condition(&str_to_source("isDefined(_event) or isDefined(a)")),
                Ok(false),
                "{}",
                script
            );

            ec.set_event(&Event::new_simple("first"));
            assert_eq!(
                ec.execute_condition(&str_to_source("_event.name == 'first'")),
                Ok(true),
                "{}",
                script
            );
        }
    }

    #[test]
    fn copies_of_system_variables_are_independent() {
        let mut ec = create_datamodel_with_event();
        // Results of operators are temporary data.
        let script = "([] + _event.data.list)[0] = 5";
        execute_all(&mut ec, script);
        assert_system_variables_unchanged(&mut ec, script);
        for (script, condition) in [
            ("a ?= _event.data; a.m.k = 5; a.x ?= 6", "a.m.k + a.x == 11"),
            ("b ?= 0; b = _event; b.name = 'x'", "b.name == 'x'"),
            ("c ?= [_sessionid]; c[0] = 5", "c == [5]"),
            ("d ?= [_event.data.m]; d[0].k = 5", "d[0].k == 5"),
            ("e ?= {'m':_event.data.m}; e.m.k = 5", "e.m.k == 5"),
            ("f ?= [] + _event.data.list; f[0] = 5", "f == [5,2]"),
        ] {
            let rs = ec.execute(&str_to_source(script));
            assert!(rs.is_ok(), "'{}' results in {:?}", script, rs);
            let rs = ec.execute_condition(&str_to_source(condition));
            assert_eq!(rs, Ok(true), "{}", condition);
            assert_system_variables_unchanged(&mut ec, script);
        }

        // <data id="id" expr="_sessionid"/><data id="list" expr="_event.data.list"/>
        let state_data = HashMap::from([
            (
                "id".to_string(),
                create_data_arc(str_to_source("_sessionid")),
            ),
            (
                "list".to_string(),
                create_data_arc(str_to_source("_event.data.list")),
            ),
        ]);
        ec.set_from_state_data(&state_data, true);
        for script in ["id = 5", "list[0] = 5"] {
            let rs = ec.execute(&str_to_source(script));
            assert!(rs.is_ok(), "'{}' results in {:?}", script, rs);
            assert_system_variables_unchanged(&mut ec, script);
        }

        // <foreach array="_event.data.list" item="item">
        let mut count = 0;
        assert!(ec.execute_for_each(
            &str_to_source("_event.data.list"),
            "item",
            "",
            &mut |datamodel| {
                count += 1;
                datamodel.execute(&str_to_source("item = 5")).is_ok()
            },
        ));
        assert_eq!(count, 2);
        assert_system_variables_unchanged(&mut ec, "foreach");
    }

    /// Creates a datamodel with `a = {'k': 1, 'm': {'k': 1}, 'list': [1,2]}`.
    fn create_datamodel_with_map() -> RFsmExpressionDatamodel {
        let mut ec = RFsmExpressionDatamodel::new(create_global_data_arc(
            #[cfg(feature = "Trace_Method")]
            TraceMode::ALL,
        ));
        ec.add_functions(&mut Fsm::new());
        execute_all(&mut ec, "a ?= {'k':1, 'm':{'k':1}, 'list':[1,2]}");
        ec
    }

    fn execute_all(ec: &mut RFsmExpressionDatamodel, script: &str) {
        let rs = ec.execute(&str_to_source(script));
        assert!(rs.is_ok(), "'{}' results in {:?}", script, rs);
    }

    fn assert_conditions(ec: &mut RFsmExpressionDatamodel, hint: &str, conditions: &[&str]) {
        for condition in conditions {
            let rs = ec.execute_condition(&str_to_source(condition));
            assert_eq!(rs, Ok(true), "{} after '{}'", condition, hint);
        }
    }

    const A_IS_UNCHANGED: &str = "a == {'k':1, 'm':{'k':1}, 'list':[1,2]}";

    #[test]
    fn assignments_copy_completely() {
        for (script, conditions) in [
            (
                "b ?= a; b.k = 5; b.m.k = 5; b.list[0] = 5; b.x ?= 5",
                &["b == {'k':5, 'm':{'k':5}, 'list':[5,2], 'x':5}"] as &[&str],
            ),
            ("b ?= 0; b = a; b.m.k = 5", &["b.m.k == 5"]),
            ("b ?= a.m; b.k = 5", &["b.k == 5"]),
            ("b ?= a.list; b[1] = 5", &["b == [1,5]"]),
            // Chained assignment
            (
                "b ?= 0; c ?= 0; b = c = a; b.m.k = 5",
                &["b.m.k == 5", "c.m.k == 1"],
            ),
            // Members of arrays and maps, also if used more than once
            ("b ?= [a, a]; b[0].k = 5", &["b[0].k == 5", "b[1].k == 1"]),
            (
                "b ?= {'x':a, 'y':a}; b.x.m.k = 5",
                &["b.x.m.k == 5", "b.y.m.k == 1"],
            ),
            ("b ?= [] + a.list; b[0] = 5", &["b == [5,2]"]),
            ("b ?= [0]; b[0] = a; b[0].m.k = 5", &["b[0].m.k == 5"]),
        ] {
            let mut ec = create_datamodel_with_map();
            execute_all(&mut ec, script);
            assert_conditions(&mut ec, script, conditions);
            assert_conditions(&mut ec, script, &[A_IS_UNCHANGED]);
        }

        // Modification of the original
        let mut ec = create_datamodel_with_map();
        let script = "b ?= a; a.k = 5; a.m.k = 5; a.list[0] = 5";
        execute_all(&mut ec, script);
        assert_conditions(
            &mut ec,
            script,
            &["b == {'k':1, 'm':{'k':1}, 'list':[1,2]}", "a.m.k == 5"],
        );

        // A copy of itself
        let script = "c ?= {'k':1}; c.me ?= c; c.me.k = 5";
        execute_all(&mut ec, script);
        assert_conditions(&mut ec, script, &["c == {'k':1, 'me':{'k':5}}"]);

        // <assign>
        let mut ec = create_datamodel_with_map();
        execute_all(&mut ec, "b ?= 0");
        assert!(ec.assign(&str_to_source("b"), &str_to_source("a")));
        execute_all(&mut ec, "b.m.k = 5");
        assert_conditions(&mut ec, "assign", &["b.m.k == 5", A_IS_UNCHANGED]);
    }

    #[test]
    fn data_elements_are_initialized_with_a_copy() {
        let mut ec = create_datamodel_with_map();
        let state_data = HashMap::from([
            ("b".to_string(), create_data_arc(str_to_source("a"))),
            ("c".to_string(), create_data_arc(str_to_source("a.m"))),
            ("d".to_string(), create_data_arc(str_to_source("a.k"))),
        ]);
        ec.set_from_state_data(&state_data, true);
        for script in ["c.k = 5", "d = 5", "b.m.k = 5", "b = 5"] {
            execute_all(&mut ec, script);
            assert_conditions(&mut ec, script, &[A_IS_UNCHANGED]);
        }
        assert_conditions(&mut ec, "data", &["b == 5", "c.k == 5", "d == 5"]);
    }

    #[test]
    fn foreach_works_on_a_copy() {
        for (array, script) in [
            ("a.list", "item = 5"),
            ("[a, a]", "item.k = item.k + 1; ok = ok & item.k == 2"),
            // Modification of the collection must not affect the iteration.
            ("a.list", "ok = ok & item < 3; list[0] = 5; list[1] = 5"),
            ("list", "ok = ok & item < 3; list[0] = 5; list[1] = 5"),
        ] {
            let mut ec = create_datamodel_with_map();
            execute_all(&mut ec, "ok ?= true; list ?= a.list");
            let mut count = 0;
            assert!(
                ec.execute_for_each(&str_to_source(array), "item", "", &mut |datamodel| {
                    count += 1;
                    datamodel.execute(&str_to_source(script)).is_ok()
                })
            );
            assert_eq!(count, 2);
            assert_conditions(&mut ec, script, &["ok", A_IS_UNCHANGED]);
        }
    }

    /// W3C: The arguments must be evaluated when the \<send> element is evaluated, and not when the
    /// message is actually dispatched.
    #[test]
    fn values_of_events_are_copied() {
        let mut ec = create_datamodel_with_map();
        let expected = ec
            .execute(&str_to_source("{'k':1, 'm':{'k':1}, 'list':[1,2]}"))
            .unwrap();

        let mut values = Vec::new();
        let params =
            [("expr", "a", ""), ("location", "", "a")].map(|(name, expr, location)| Parameter {
                name: name.to_string(),
                expr: expr.to_string(),
                location: location.to_string(),
            });
        ec.evaluate_params(&Some(params.to_vec()), &mut values);
        let content = ec
            .evaluate_content(&Some(CommonContent {
                content: Data::None(),
                content_expr: Some("a".to_string()),
            }))
            .unwrap();
        let from_name_list = ec.get_by_location("a").unwrap();

        execute_all(&mut ec, "a.k = 5; a.m.k = 5; a.list[0] = 5");
        assert_eq!(values.len(), 2);
        for value in values {
            assert_eq!(create_data_arc(value.value), expected, "{}", value.name);
        }
        assert_eq!(content, expected);
        assert_eq!(from_name_list, expected);
    }

    /// The event data of an event without data must stay empty for all following events.
    #[test]
    fn empty_event_data_stays_empty() {
        let mut ec = create_datamodel_with_event();
        for script in ["_event.data = 5", "x ?= [_event.data]; x[0] = 5"] {
            ec.set_event(&Event::new_simple("empty"));
            let _ = ec.execute(&str_to_source(script));
            ec.set_event(&Event::new_simple("empty"));
            let rs = ec.execute(&str_to_source("_event.data"));
            assert_eq!(rs, Ok(create_data_arc(Data::Null())), "after '{}'", script);
        }
    }

    #[test]
    fn system_variable_that_contains_itself_can_be_copied() {
        let mut ec = create_datamodel_with_event();
        let loop_arc = create_data_arc(Data::Null());
        *loop_arc.lock().unwrap() = Data::Map(HashMap::from([
            ("me".to_string(), loop_arc.clone()),
            ("k".to_string(), create_data_arc(Data::Integer(1))),
        ]));
        ec.initialize_read_only_arc("_loop", loop_arc);

        let rs = ec.execute(&str_to_source("x ?= _loop"));
        assert!(rs.is_ok(), "{:?}", rs);
        let rs = ec.execute_condition(&str_to_source("x == _loop"));
        assert_eq!(rs, Ok(true));
        let rs = ec.execute(&str_to_source("x.me.me.k = 5"));
        assert!(rs.is_ok(), "{:?}", rs);
        for condition in ["x.me.k == 5", "_loop.k == 1", "_loop.me.k == 1"] {
            let rs = ec.execute_condition(&str_to_source(condition));
            assert_eq!(rs, Ok(true), "{}", condition);
        }
    }

    #[test]
    fn condition_accepts_smallest_integer() {
        let mut ec = RFsmExpressionDatamodel::new(create_global_data_arc(
            #[cfg(feature = "Trace_Method")]
            TraceMode::ALL,
        ));
        assert_eq!(
            ec.execute_condition(&str_to_source("-9223372036854775808")),
            Ok(true)
        );
        assert_eq!(ec.execute_condition(&str_to_source("0")), Ok(false));
    }

    #[test]
    fn to_string_works() {
        init_logging();
        let gd = create_global_data_arc(
            #[cfg(feature = "Trace_Method")]
            TraceMode::ALL,
        );
        RFsmExpressionDatamodel::add_internal_functions_to_wrapper(&mut gd.lock().unwrap().actions);

        let rs = ExpressionParser::execute("toString(-102)".to_string(), &mut gd.lock().unwrap());
        assert_eq!(rs, Ok(create_data_arc(Data::String("-102".to_string()))));

        let rs = ExpressionParser::execute(
            "[1,2,'abc',[1.2]].toString()".to_string(),
            &mut gd.lock().unwrap(),
        );
        assert_eq!(
            rs,
            Ok(create_data_arc(Data::String("1,2,abc,1.2".to_string())))
        );

        let rs =
            ExpressionParser::execute("'abcdef'.toString()".to_string(), &mut gd.lock().unwrap());
        assert_eq!(rs, Ok(create_data_arc(Data::String("abcdef".to_string()))));
    }
}
