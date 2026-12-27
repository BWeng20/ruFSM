//! Implementation of "executable content" elements.\
//! See [W3C:Executable Content](/doc/W3C_SCXML_2024_07_13/index.html#executable).

use std::collections::HashMap;
use std::fmt;
use std::fmt::{Debug, Display, Formatter};
use std::sync::atomic::Ordering;

#[cfg(feature = "Debug")]
use crate::common::debug;
use crate::common::{error, warn};
use crate::datamodel::{str_to_source, Data, Datamodel, ToAny, SCXML_EVENT_PROCESSOR};
use crate::event_io_processor::scxml_event_io_processor::{
    SCXML_EVENT_PROCESSOR_SHORT_TYPE, SCXML_TARGET_INTERNAL,
};
use crate::event_io_processor::send_by_shared_processor;
use crate::expression_engine::lexer::ExpressionLexer;
use crate::fsm::{
    vec_to_string, CommonContent, Event, EventType, ExecutableContentId, Fsm, ParamPair, Parameter,
    PLATFORM_ID_COUNTER,
};

pub const TARGET_SCXML_EVENT_PROCESSOR: &str = "http://www.w3.org/TR/scxml/#SCXMLEventProcessor";

pub const TYPE_IF: u8 = 0;
pub const TYPE_EXPRESSION: u8 = 1;
/// No longer used:
/// pub const TYPE_SCRIPT: u8 = 2;
pub const TYPE_LOG: u8 = 3;
pub const TYPE_FOREACH: u8 = 4;
pub const TYPE_SEND: u8 = 5;
pub const TYPE_RAISE: u8 = 6;
pub const TYPE_CANCEL: u8 = 7;
pub const TYPE_ASSIGN: u8 = 8;

pub const TYPE_NAMES: [&str; 9] = [
    "if",
    "expression",
    "unused",
    "log",
    "foreach",
    "send",
    "raise",
    "cancel",
    "assign",
];

/// Gets the global data store from datamodel.
macro_rules! get_global {
    ($x:expr) => {
        $x.global().lock().unwrap()
    };
}

pub trait ExecutableContent: ToAny + Debug + Send {
    fn execute(&self, datamodel: &mut dyn Datamodel, fsm: &Fsm) -> bool;
    fn get_type(&self) -> u8;

    fn get_trace(&self) -> HashMap<&str, Data>;
}

pub fn get_safe_executable_content_as<T: 'static>(ec: &mut dyn ExecutableContent) -> &mut T {
    let va = ec.as_any_mut();
    va.downcast_mut::<T>()
        .unwrap_or_else(|| panic!("Failed to cast executable content"))
}

pub fn get_executable_content_as<T: 'static>(ec: &mut dyn ExecutableContent) -> Option<&mut T> {
    let va = ec.as_any_mut();
    match va.downcast_mut::<T>() {
        Some(v) => Some(v),
        None => None,
    }
}

pub fn get_opt_executable_content_as<T: 'static>(
    ec_opt: Option<&mut dyn ExecutableContent>,
) -> Option<&mut T> {
    match ec_opt {
        Some(ec) => get_executable_content_as::<T>(ec),
        None => None,
    }
}

#[derive(Default)]
pub struct Cancel {
    pub send_id: String,
    pub send_id_expr: Data,
}

/// Holds all parameters of a \<send\> call.
#[derive(Default)]
pub struct SendParameters {
    /// SCXML \<send\> attribute 'idlocation'
    pub name_location: String,
    /// SCXML \<send\> attribute 'id'.
    pub name: String,
    /// In case the id is generated, the parent state of the send.
    pub parent_state_name: String,
    /// SCXML \<send\> attribute 'event'.
    pub event: Data,
    /// SCXML \<send\> attribute 'eventexpr'.
    pub event_expr: Data,
    /// SCXML \<send\> attribute 'target'.
    pub target: Data,
    /// SCXML \<send\> attribute 'targetexpr'.
    pub target_expr: Data,
    /// SCXML \<send\> attribute 'type'.
    pub type_value: Data,
    /// SCXML \<send\> attribute 'typeexpr'.
    pub type_expr: Data,
    /// SCXML \<send\> attribute 'delay' in milliseconds.
    pub delay_ms: u64,
    /// SCXML \<send\> attribute 'delayexpr'.
    pub delay_expr: Data,
    /// SCXML \<send\> attribute 'namelist'. Must not be specified in conjunction with 'content'.
    pub name_list: Vec<String>,
    /// \<param\> children
    pub params: Option<Vec<Parameter>>,
    pub content: Option<CommonContent>,
}

impl SendParameters {
    pub fn new() -> SendParameters {
        SendParameters {
            name_location: "".to_string(),
            name: "".to_string(),
            parent_state_name: "".to_string(),
            event: Data::None(),
            event_expr: Data::None(),
            target: Data::None(),
            target_expr: Data::None(),
            type_value: Data::None(),
            type_expr: Data::None(),
            delay_ms: 0,
            delay_expr: Data::None(),
            name_list: Vec::new(),
            params: None,
            content: None,
        }
    }
}

impl Debug for SendParameters {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("Send").field("name", &self.name).finish()
    }
}

impl Cancel {
    pub fn new() -> Cancel {
        Cancel {
            send_id: String::new(),
            send_id_expr: Data::None(),
        }
    }
}

impl Debug for Cancel {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("Cancel")
            .field("send_id", &self.send_id)
            .field("send_id_expr", &self.send_id_expr)
            .finish()
    }
}

#[derive(Debug, Default)]
pub struct Expression {
    pub content: Data,
}

#[derive(Debug, Default)]
pub struct Log {
    pub label: String,
    pub expression: Data,
}

#[derive(Debug, Default)]
pub struct If {
    pub condition: Data,
    pub content: ExecutableContentId,
    pub else_content: ExecutableContentId,
}

#[derive(Debug, Default)]
pub struct ForEach {
    pub array: Data,
    pub item: String,
    pub index: String,
    pub content: ExecutableContentId,
}

#[derive(Default)]
pub struct Assign {
    pub location: Data,
    pub expr: Data,
}

impl Assign {
    pub fn new() -> Assign {
        Assign {
            location: Data::None(),
            expr: Data::None(),
        }
    }
}

impl Debug for Assign {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("Assign")
            .field("location", &self.location)
            .field("expr", &self.expr)
            .finish()
    }
}

impl ExecutableContent for Assign {
    fn execute(&self, datamodel: &mut dyn Datamodel, _fsm: &Fsm) -> bool {
        datamodel.assign(&self.location, &self.expr)
    }

    fn get_type(&self) -> u8 {
        TYPE_ASSIGN
    }

    fn get_trace(&self) -> HashMap<&str, Data> {
        let mut d = HashMap::new();
        d.insert("location", self.location.clone());
        d.insert("expr", self.expr.clone());
        d
    }
}

/// *W3C says*:
/// The \<raise\> element raises an event in the current SCXML session.\
/// Note that the event will not be processed until the current block of executable content has completed
/// and all events that are already in the internal event queue have been processed. For example, suppose
/// the \<raise\> element occurs first in the \<onentry\> handler of state S followed by executable content
/// elements ec1 and ec2. If event e1 is already in the internal event queue when S is entered, the event
/// generated by \<raise\> will not be processed until ec1 and ec2 have finished execution and e1 has been
/// processed.
///
#[derive(Default)]
pub struct Raise {
    pub event: String,
}

impl Raise {
    pub fn new() -> Raise {
        Raise {
            event: String::new(),
        }
    }
}

impl Debug for Raise {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("Raise").field("event", &self.event).finish()
    }
}

impl ExecutableContent for Raise {
    fn execute(&self, datamodel: &mut dyn Datamodel, _fsm: &Fsm) -> bool {
        let event = Event::new("", &self.event, None, None, EventType::internal);
        get_global!(datamodel).enqueue_internal(event);
        true
    }

    fn get_type(&self) -> u8 {
        TYPE_RAISE
    }

    fn get_trace(&self) -> HashMap<&str, Data> {
        let mut d = HashMap::new();
        d.insert("event", Data::String(self.event.clone()));
        d
    }
}

impl Expression {
    pub fn new() -> Expression {
        Expression {
            content: str_to_source(""),
        }
    }
}

impl ExecutableContent for Expression {
    fn execute(&self, datamodel: &mut dyn Datamodel, _fsm: &Fsm) -> bool {
        if self.content.is_empty() {
            return true;
        }
        match datamodel.execute(&self.content) {
            Ok(_) => true,
            Err(_msg) => {
                datamodel.internal_error_execution();
                false
            }
        }
    }

    fn get_type(&self) -> u8 {
        TYPE_EXPRESSION
    }

    fn get_trace(&self) -> HashMap<&str, Data> {
        let mut d = HashMap::new();
        d.insert("content", self.content.clone());
        d
    }
}

impl Log {
    pub fn new(label: &Option<&String>, expression: Data) -> Log {
        Log {
            label: label.unwrap_or(&"".to_string()).clone(),
            expression,
        }
    }

    /// Get the label followed by the value, e.g. "label: value".
    fn get_message(&self, datamodel: &mut dyn Datamodel) -> Result<String, String> {
        let label = self.label.trim();
        if self.expression.is_empty() && !label.is_empty() {
            // There is no value to log.
            return Ok(label.to_string());
        }
        let value = datamodel.execute_log_expression(&self.expression)?;
        let value = value.lock().unwrap().to_string();
        if label.is_empty() {
            Ok(value)
        } else {
            // The label possibly already ends with a ':'.
            let label = label.strip_suffix(':').unwrap_or(label).trim_end();
            Ok(format!("{}: {}", label, value))
        }
    }
}

impl ExecutableContent for Log {
    fn execute(&self, datamodel: &mut dyn Datamodel, _fsm: &Fsm) -> bool {
        match self.get_message(datamodel) {
            Ok(message) => {
                datamodel.log(message.as_str());
                true
            }
            Err(_msg) => {
                datamodel.internal_error_execution();
                false
            }
        }
    }

    fn get_type(&self) -> u8 {
        TYPE_LOG
    }

    fn get_trace(&self) -> HashMap<&str, Data> {
        let mut d = HashMap::new();
        d.insert("expression", self.expression.clone());
        d
    }
}

impl If {
    pub fn new(condition: Data) -> If {
        If {
            condition,
            content: 0,
            else_content: 0,
        }
    }
}

impl ExecutableContent for If {
    fn execute(&self, datamodel: &mut dyn Datamodel, fsm: &Fsm) -> bool {
        let r = match datamodel.execute_condition(&self.condition) {
            Ok(r) => r,
            Err(e) => {
                // W3C: If the evaluation causes an error, the SCXML Processor MUST treat the
                // expression as if it evaluated to 'false' and MUST place the error
                // 'error.execution' in the internal event queue.
                warn!("Condition {} can't be evaluated. {}", self.condition, e);
                datamodel.internal_error_execution();
                false
            }
        };
        if r {
            if self.content != 0 {
                for e in fsm
                    .executableContent
                    .get((self.content - 1) as usize)
                    .unwrap()
                {
                    if !e.execute(datamodel, fsm) {
                        return false;
                    }
                }
            }
        } else if self.else_content != 0 {
            for e in fsm
                .executableContent
                .get((self.else_content - 1) as usize)
                .unwrap()
            {
                if !e.execute(datamodel, fsm) {
                    return false;
                }
            }
        }
        true
    }

    fn get_type(&self) -> u8 {
        TYPE_IF
    }

    fn get_trace(&self) -> HashMap<&str, Data> {
        let mut d = HashMap::new();
        d.insert("condition", self.condition.clone());
        d.insert("then", Data::Integer(self.content as i64));
        d.insert("else", Data::Integer(self.else_content as i64));
        d
    }
}

pub const INDEX_TEMP: &str = "__$index";

impl ForEach {
    pub fn new() -> ForEach {
        ForEach {
            array: Data::None(),
            item: String::new(),
            index: String::new(),
            content: 0,
        }
    }
}

impl ExecutableContent for ForEach {
    fn execute(&self, datamodel: &mut dyn Datamodel, fsm: &Fsm) -> bool {
        let idx = if self.index.is_empty() {
            INDEX_TEMP.to_string()
        } else {
            self.index.clone()
        };
        datamodel.execute_for_each(&self.array, &self.item, &idx, &mut |datamodel| -> bool {
            if self.content != 0 {
                for e in fsm
                    .executableContent
                    .get((self.content - 1) as usize)
                    .unwrap()
                {
                    if !e.execute(datamodel, fsm) {
                        return false;
                    }
                }
            }
            true
        })
    }

    fn get_type(&self) -> u8 {
        TYPE_FOREACH
    }

    fn get_trace(&self) -> HashMap<&str, Data> {
        let mut d = HashMap::new();
        d.insert("array", self.array.clone());
        d.insert("item", Data::String(self.item.clone()));
        d.insert("else", Data::String(self.index.clone()));
        d
    }
}

impl Parameter {
    pub fn new() -> Parameter {
        Parameter {
            name: "".to_string(),
            expr: "".to_string(),
            location: "".to_string(),
        }
    }
}

impl Display for Parameter {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Parameter{{name:{} expr:{} location:{}}}",
            self.name, self.expr, self.location
        )
    }
}

impl ExecutableContent for Cancel {
    /// W3c says:\
    /// The \<cancel> element is used to cancel a delayed \<send> event.\
    /// The SCXML Processor MUST NOT allow \<cancel> to affect events that were not raised in the
    /// same session. The Processor SHOULD make its best attempt to cancel all delayed events with
    /// the specified id. Note, however, that it can not be guaranteed to succeed, for example if
    /// the event has already been delivered by the time the \<cancel> tag executes.
    fn execute(&self, datamodel: &mut dyn Datamodel, _fsm: &Fsm) -> bool {
        match datamodel.get_expression_alternative_value(
            &str_to_source(self.send_id.as_str()),
            &self.send_id_expr,
        ) {
            Ok(send_id) => {
                get_global!(datamodel)
                    .delayed_send
                    .remove(&send_id.lock().unwrap().to_string());
                true
            }
            Err(_msg) => {
                datamodel.internal_error_execution();
                false
            }
        }
    }

    fn get_type(&self) -> u8 {
        TYPE_CANCEL
    }

    fn get_trace(&self) -> HashMap<&str, Data> {
        let mut d = HashMap::new();
        d.insert("sendid", Data::String(self.send_id.clone()));
        d.insert("sendidexpr", self.send_id_expr.clone());
        d
    }
}

/// Implements the execution of \<send\> element.
impl ExecutableContent for SendParameters {
    /// If unable to dispatch, place "error.communication" in internal queue
    /// If target is not supported, place "error.execution" in internal queue
    fn execute(&self, datamodel: &mut dyn Datamodel, fsm: &Fsm) -> bool {
        // The id is needed first, as all errors have to contain it.
        let send_id = if self.name_location.is_empty() {
            if self.name.is_empty() {
                None
            } else {
                Some(self.name.clone())
            }
        } else {
            // W3c says:
            // If 'idlocation' is present, the SCXML Processor MUST generate an id when the parent
            // <send> element is evaluated and store it in this location.
            // note that the automatically generated id for <invoke> has a special format.
            // See 6.4.1 Attribute Details for details.
            // The SCXML processor MAY generate all other ids in any format, as long as they are unique.
            //
            // Implementation: we do it the same as for invoke

            let generated_id = format!(
                "{}.{}",
                &self.parent_state_name,
                PLATFORM_ID_COUNTER.fetch_add(1, Ordering::Relaxed)
            );

            let id = Data::String(generated_id.clone());
            let result = datamodel.set_by_location(self.name_location.as_str(), id);
            let send_id = Some(generated_id);
            if let Err(err) = result {
                // W3C: If the evaluation of the arguments produces an error, the message is discarded.
                error!("Can't set 'idlocation' of <send>: {}", err);
                datamodel.internal_error_execution_for_event(&send_id, &fsm.caller_invoke_id);
                return false;
            }
            send_id
        };

        let target =
            match datamodel.get_expression_alternative_value(&self.target, &self.target_expr) {
                Ok(value) => value,
                Err(_) => {
                    // Error -> abort
                    datamodel.internal_error_execution_for_event(&send_id, &fsm.caller_invoke_id);
                    return false;
                }
            };

        let event_name =
            match datamodel.get_expression_alternative_value(&self.event, &self.event_expr) {
                Ok(value) => value,
                Err(_) => {
                    // Error -> abort
                    datamodel.internal_error_execution_for_event(&send_id, &fsm.caller_invoke_id);
                    return false;
                }
            };

        let type_val_string =
            match datamodel.get_expression_alternative_value(&self.type_value, &self.type_expr) {
                Ok(type_val) => {
                    let type_guard = type_val.lock().unwrap();
                    if type_guard.is_empty() {
                        SCXML_EVENT_PROCESSOR.to_string()
                    } else {
                        type_guard.to_string()
                    }
                }
                Err(err) => {
                    error!("Failed to evaluate send type: {}", err);
                    datamodel.internal_error_execution_for_event(&send_id, &fsm.caller_invoke_id);
                    return false;
                }
            };
        let type_val_str = type_val_string.as_str();

        let mut data_vec = Vec::new();

        let mut content = None;

        // A conformant document MUST NOT specify "namelist" or <param> with <content>.
        if self.content.is_some() {
            // The interpretation of the content depends on the processor. Others get the plain text.
            let content_data = if type_val_str == SCXML_EVENT_PROCESSOR
                || type_val_str == SCXML_EVENT_PROCESSOR_SHORT_TYPE
            {
                datamodel.evaluate_event_content(&self.content)
            } else {
                datamodel.evaluate_content(&self.content)
            };
            if let Some(content_data) = content_data {
                content = Some(content_data.lock().unwrap().clone())
            }
        } else {
            datamodel.evaluate_params(&self.params, &mut data_vec);
            for name in self.name_list.as_slice() {
                match datamodel.get_by_location(name) {
                    Err(_msg) => {
                        // Error -> Abort. "get_by_location" already added "error.execution"
                        return false;
                    }
                    Ok(value) => {
                        data_vec.push(ParamPair::new(name.as_str(), &value.lock().unwrap()));
                    }
                }
            }
        }

        let delay_ms = if !self.delay_expr.is_empty() {
            match datamodel.execute_expression(&self.delay_expr) {
                Err(_msg) => {
                    // Error -> Abort
                    datamodel.internal_error_execution_for_event(&send_id, &fsm.caller_invoke_id);
                    return false;
                }
                Ok(delay) => parse_duration_to_milliseconds(&delay.lock().unwrap().to_string()),
            }
        } else {
            self.delay_ms as i64
        };

        if delay_ms < 0 {
            // Delay is invalid -> Abort
            error!("Send: delay {} is negative", self.delay_expr);
            datamodel.internal_error_execution_for_event(&send_id, &fsm.caller_invoke_id);
            return false;
        }

        let target_guard = target.lock().unwrap();
        if delay_ms > 0 && target_guard.to_string().eq(SCXML_TARGET_INTERNAL) {
            // Can't send via internal queue
            error!("Send: illegal delay for target {}", target_guard);
            datamodel.internal_error_execution_for_event(&send_id, &fsm.caller_invoke_id);
            return false;
        }

        let Some(iop) = datamodel.get_io_processor(type_val_str) else {
            // W3C:  If the SCXML Processor does not support the type that is specified,
            // it must place the event error.execution on the internal event queue.
            error!("Unknown io-processor {}", type_val_str);
            datamodel.internal_error_execution_for_event(&send_id, &fsm.caller_invoke_id);
            return false;
        };

        let event = Event {
            name: event_name.lock().unwrap().to_string(),
            etype: EventType::external,
            sendid: send_id.clone(),
            origin: None,
            origin_type: None,
            invoke_id: fsm.caller_invoke_id.clone(),
            param_values: if data_vec.is_empty() {
                None
            } else {
                Some(data_vec.clone())
            },
            content,
            content_is_text: false,
        };

        if delay_ms > 0 {
            #[cfg(feature = "Debug")]
            debug!("schedule '{}' for {}", event, delay_ms);
            let global_clone = datamodel.global_s().clone();
            let send_id_clone = send_id.clone();
            let target_str = target_guard.to_string();
            let tg = fsm.schedule(delay_ms, move || {
                if let Some(sid) = &send_id_clone {
                    global_clone.lock().unwrap().delayed_send.remove(sid);
                }
                send_by_shared_processor(&iop, &global_clone, target_str.as_str(), event.clone());
                // If this failed, the processor added an error to the internal queue.
                global_clone.lock().unwrap().wake_up();
            });
            if let Some(g) = tg {
                if let Some(sid) = &send_id {
                    datamodel
                        .global()
                        .lock()
                        .unwrap()
                        .delayed_send
                        .insert(sid.clone(), g);
                } else {
                    g.ignore();
                }
            };
            true
        } else {
            #[cfg(feature = "Debug")]
            debug!("send '{}' to '{}'", event, target_guard);
            // If this fails, the processor already added the matching error.
            datamodel.send(type_val_str, &target_guard, event)
        }
    }

    fn get_type(&self) -> u8 {
        TYPE_SEND
    }

    fn get_trace(&self) -> HashMap<&str, Data> {
        let mut d = HashMap::new();
        d.insert("name_location", Data::String(self.name_location.clone()));
        d.insert("name", Data::String(self.name.clone()));
        d.insert(
            "parent_state_name",
            Data::String(self.parent_state_name.clone()),
        );
        d.insert("event", self.event.clone());
        d.insert("event_expr", self.event_expr.clone());
        d.insert("target", self.target.clone());
        d.insert("target_expr", self.target_expr.clone());
        d.insert("type_value", self.type_value.clone());
        d.insert("type_expr", self.type_expr.clone());
        d.insert("delay_ms", Data::Integer(self.delay_ms as i64));
        d.insert("delay_expr", self.delay_expr.clone());
        d.insert("name_list", Data::String(vec_to_string(&self.name_list)));
        d.insert(
            "params",
            match &self.params {
                Some(s) => Data::String(vec_to_string(s)),
                None => Data::None(),
            },
        );
        d.insert(
            "content",
            match &self.content {
                Some(s) => Data::String(format!("{:?}", s)),
                None => Data::None(),
            },
        );
        d
    }
}

/// a duration.
/// RegExp: "\\d*(\\.\\d+)?(ms|s|m|h|d))").
pub fn parse_duration_to_milliseconds(d: &str) -> i64 {
    if d.is_empty() {
        0
    } else {
        let mut exp = ExpressionLexer::new(d.to_string());
        let value_result = exp.next_number();
        if value_result.is_err() {
            return -1;
        }
        let Ok(unit) = exp.next_name() else {
            return 0;
        };

        let mut v = value_result.unwrap().as_double();
        match unit.as_str() {
            "D" | "d" => {
                v *= 24.0 * 60.0 * 60.0 * 1000.0;
            }
            "H" | "h" => {
                v *= 60.0 * 60.0 * 1000.0;
            }
            "M" | "m" => {
                v *= 60000.0;
            }
            "S" | "s" => {
                v *= 1000.0;
            }
            "MS" | "ms" => {}
            _ => {
                return -1;
            }
        }
        v.round() as i64
    }
}

#[cfg(test)]
mod tests {
    use crate::executable_content::parse_duration_to_milliseconds;

    #[test]
    fn delay_parse() {
        assert_eq!(parse_duration_to_milliseconds("6.7s"), 6700);
        assert_eq!(parse_duration_to_milliseconds("0.5d"), 12 * 60 * 60 * 1000);
        assert_eq!(parse_duration_to_milliseconds("1m"), 60 * 1000);
        assert_eq!(parse_duration_to_milliseconds("0.001s"), 1);
        assert_eq!(parse_duration_to_milliseconds("6.7S"), 6700);
        assert_eq!(parse_duration_to_milliseconds("0.5D"), 12 * 60 * 60 * 1000);
        assert_eq!(parse_duration_to_milliseconds("1M"), 60 * 1000);
        assert_eq!(parse_duration_to_milliseconds("0.001S"), 1);

        assert_eq!(parse_duration_to_milliseconds("x1S"), -1);
        assert_eq!(parse_duration_to_milliseconds("1Sx"), -1);
    }

    #[cfg(feature = "xml")]
    mod errors {
        use std::collections::HashMap;

        use crate::datamodel::{create_global_data_arc, str_to_source};
        use crate::executable_content::Log;
        use crate::fsm::{create_datamodel, Event, ERROR_LIMIT_OPTION};
        use crate::scxml_reader;
        use crate::test::{run_test_manual, run_test_manual_with_send};
        #[cfg(feature = "Trace")]
        use crate::tracer::TraceMode;

        const DATAMODELS: &[&str] = &[
            #[cfg(feature = "RfsmExpressionModel")]
            "rfsm-expression",
            #[cfg(feature = "ECMAScriptModel")]
            "ecmascript",
        ];

        /// Runs the content in "onentry" and the invoke in a state and checks the result:
        /// * aborted - The expected error was raised once, the remaining block was skipped.
        /// * continued - The expected error was raised once, the remaining block was executed.
        /// * noError - The expected error was not raised.
        /// * wrongError - The error was raised, but doesn't match the condition.
        /// * tooManyErrors - More than one error was raised.
        fn check(content: &str, invoke: &str, error: &str, cond: &str, expected: &str) {
            check_with(DATAMODELS, content, invoke, error, cond, expected);
        }

        /// The same as "check" for the specified datamodels.
        fn check_with(
            datamodels: &[&str],
            content: &str,
            invoke: &str,
            error: &str,
            cond: &str,
            expected: &str,
        ) {
            for datamodel in datamodels {
                let xml = format!(
                    r##"<scxml initial="s0" datamodel="{datamodel}">
  <datamodel><data id="v" expr="1"/></datamodel>
  <state id="s0">
    <onentry>{content}<raise event="blockContinued"/></onentry>
    <onentry><raise event="end"/></onentry>
    <transition event="{error}" cond="{cond}" target="gotError"/>
    <transition event="{error}" target="wrongError"/>
    <transition event="*" target="noError"/>
  </state>
  <state id="gotError">
    <transition event="error" target="tooManyErrors"/>
    <transition event="blockContinued" target="continued"/>
    <transition event="end" target="aborted"/>
  </state>
  <state id="invoking">{invoke}
    <transition event="{error}" target="gotErrorOfInvoke"/>
    <transition event="*" target="noError"/>
  </state>
  <state id="gotErrorOfInvoke">
    <onentry><raise event="end"/></onentry>
    <transition event="error" target="tooManyErrors"/>
    <transition event="end" target="aborted"/>
  </state>
  <final id="aborted"/><final id="continued"/><final id="noError"/>
  <final id="wrongError"/><final id="tooManyErrors"/>
</scxml>"##
                );
                let xml = if invoke.is_empty() {
                    xml
                } else {
                    xml.replace(r#"initial="s0""#, r#"initial="invoking""#)
                };
                let fsm = scxml_reader::parse_from_xml(xml).unwrap();
                assert!(
                    run_test_manual(
                        content,
                        &HashMap::new(),
                        fsm,
                        &Vec::new(),
                        #[cfg(feature = "Trace")]
                        TraceMode::STATES,
                        5000,
                        &vec![expected.to_string()],
                    ),
                    "{}: '{}{}' shall result in '{}'",
                    datamodel,
                    content,
                    invoke,
                    expected
                );
            }
        }

        #[test]
        fn failing_expressions_raise_one_error() {
            for content in [
                "<script>v = nope</script>",
                "<script>v = nope; v = 2</script>",
                "<log expr='nope'/>",
                "<assign location='v' expr='nope'/>",
                "<foreach array='nope' item='i'><log expr='i'/></foreach>",
                // Not a collection
                "<foreach array='v' item='i'><log expr='i'/></foreach>",
                "<foreach array='true' item='i'/>",
                // Illegal variable name
                "<foreach array='[1]' item='1'/>",
                "<cancel sendidexpr='nope'/>",
            ] {
                check(content, "", "error.execution", "true", "aborted");
            }
        }

        #[test]
        fn null_datamodel_executes_content() {
            // Without the attribute the null datamodel is used.
            for datamodel in ["", r#"datamodel="null""#] {
                let xml = format!(
                    r##"<scxml initial="s0" {datamodel}>
  <state id="s0">
    <onentry>
      <log label="Entered"/><log label="State" expr="'s0'"/>
      <if cond="In('s1')"><raise event="fail"/>
      <elseif cond="In('s0')"/><raise event="raised"/>
      <else/><raise event="fail"/></if>
    </onentry>
    <onexit><raise event="exited"/></onexit>
    <transition event="raised" target="s1"/>
    <transition event="*" target="fail"/>
  </state>
  <state id="s1">
    <transition event="exited" target="s2"><raise event="moved"/></transition>
    <transition event="*" target="fail"/>
  </state>
  <state id="s2">
    <transition event="moved" target="s3"/>
    <transition event="*" target="fail"/>
  </state>
  <state id="s3">
    <onentry>
      <send event="fail" id="canceled" delay="20ms"/>
      <send event="delayed" delay="100ms"/>
      <cancel sendid="canceled"/>
    </onentry>
    <transition event="delayed" target="s4"/>
    <transition event="*" target="fail"/>
  </state>
  <state id="s4">
    <invoke><content><scxml initial="c" {datamodel}>
      <final id="c"><onentry><send target="#_parent" event="fromChild"/></onentry></final>
    </scxml></content></invoke>
    <transition event="fromChild" target="pass"/>
    <transition event="*" target="fail"/>
  </state>
  <final id="pass"/><final id="fail"/>
</scxml>"##
                );
                let fsm = scxml_reader::parse_from_xml(xml).unwrap();
                assert!(
                    run_test_manual(
                        "null_datamodel_executes_content",
                        &HashMap::new(),
                        fsm,
                        &Vec::new(),
                        #[cfg(feature = "Trace")]
                        TraceMode::STATES,
                        5000,
                        &vec!["pass".to_string()],
                    ),
                    "'{}' shall execute the content",
                    datamodel
                );
            }
        }

        #[test]
        fn null_datamodel_reports_unsupported_content() {
            for content in [
                "<script>v = 1</script>",
                "<assign location='v' expr='1'/>",
                "<foreach array='[1]' item='i'><raise event='end'/></foreach>",
                "<cancel sendidexpr='1'/>",
                "<send eventexpr='1'/>",
                "<send event='e' delayexpr='1'/>",
                "<send event='e' namelist='v'/>",
                "<send event='e' idlocation='v'/>",
            ] {
                check_with(&["null"], content, "", "error.execution", "", "aborted");
            }
            for content in [
                // Only "In" is supported. The condition is handled as "false".
                "<if cond='true'><raise event='end'/></if>",
                // Only the parameter is ignored.
                "<send event='e'><param name='p' expr='1'/></send>",
                "<send event='e'><param name='p' location='v'/></send>",
            ] {
                check_with(&["null"], content, "", "error.execution", "", "continued");
            }
        }

        #[test]
        fn null_datamodel_supports_only_a_single_in() {
            for (cond, state) in [
                // Active and inactive states
                ("In('invoking')", "aborted"),
                (" In( invoking ) ", "aborted"),
                ("In('s0')", "noError"),
            ] {
                let content = format!(
                    r#"<onentry><if cond="{cond}"><raise event="error.execution"/>
                    <else/><raise event="inactive"/></if></onentry>"#
                );
                check_with(&["null"], "", &content, "error.execution", "", state);
            }
            for cond in [
                "In('invoking') and In('s0')",
                "In('invoking') and In('invoking')",
                "In('invoking') || In('s0')",
                "In('invoking') == false",
                "In('invoking') In('invoking')",
                "In('invoking'))",
                "In('invoking')'",
                "not In('s0')",
                "In('invoking'",
                "In('unknown')",
            ] {
                // The condition is handled as "false".
                for content in [
                    format!(r#"<transition cond="{cond}" target="noError"/>"#),
                    format!(r#"<onentry><if cond="{cond}"><raise event="active"/></if></onentry>"#),
                ] {
                    check_with(&["null"], "", &content, "error.execution", "", "aborted");
                }
            }
        }

        #[test]
        fn failing_conditions_raise_one_error() {
            // The condition is handled as "false".
            for content in [
                "<if cond='nope'><raise event='end'/></if>",
                "<if cond='false'><raise event='end'/>\
                 <elseif cond='nope'/><raise event='end'/>\
                 <else/><log expr='v'/></if>",
            ] {
                check(content, "", "error.execution", "true", "continued");
            }
        }

        #[test]
        fn failing_send_raises_one_error_with_send_id() {
            let id = "_event.sendid == 'sid'";
            for content in [
                "<send id='sid' event='x' targetexpr='nope'/>",
                "<send id='sid' eventexpr='nope'/>",
                "<send id='sid' event='x' typeexpr='nope'/>",
                "<send id='sid' event='x' delayexpr='nope'/>",
                "<send id='sid' event='x' type='unknown-type'/>",
                "<send id='sid' event='x' type='unknown-type' delay='1s'/>",
                "<send id='sid' event='x' target='illegal target'/>",
            ] {
                check(content, "", "error.execution", id, "aborted");
            }
        }

        #[test]
        fn failing_parameters_raise_one_error() {
            // W3C: The parameter is ignored, the event is sent without it.
            let content = "<send event='end' target='#_internal'>\
                <param name='p' expr='nope'/></send>";
            check(content, "", "error.execution", "true", "aborted");
        }

        #[test]
        fn send_to_unknown_session_raises_one_communication_error() {
            let id = "_event.sendid == 'sid'";
            for target in [
                // Session doesn't exist
                "#_scxml_4711000",
                // No session was invoked with this id
                "#_unknownInvokeId",
                // This session was not invoked and has no parent.
                "#_parent",
            ] {
                let content = format!("<send id='sid' event='x' target='{}'/>", target);
                check(&content, "", "error.communication", id, "aborted");
            }
        }

        #[test]
        fn failing_invoke_raises_one_error() {
            for invoke in [
                "<invoke type='scxml' srcexpr='nope'/>",
                "<invoke typeexpr='nope'/>",
                "<invoke type='scxml'><content expr='nope'/></invoke>",
                // Unsupported type
                "<invoke type='unknown-type' src='file:tests/data/simple.scxml'/>",
                "<invoke typeexpr='\"unknown-type\"'/>",
                // Nothing to invoke
                "<invoke type='scxml'/>",
            ] {
                check("", invoke, "error.execution", "true", "aborted");
            }
        }

        #[test]
        fn not_startable_invoke_raises_one_communication_error() {
            for invoke in [
                "<invoke type='scxml' src='file:doesNotExist.scxml'/>",
                "<invoke type='scxml' src='doesNotExist.scxml'/>",
                "<invoke type='scxml' src='unknown.extension'/>",
                "<invoke type='scxml'><content>No SCXML</content></invoke>",
                // Unknown state
                "<invoke type='scxml'><content><scxml initial='nowhere'><final id='f'/></scxml></content></invoke>",
                "<invoke type='scxml'><content><scxml><state id='s'><transition event='x' target='nowhere'/></state></scxml></content></invoke>",
            ] {
                check("", invoke, "error.communication", "true", "aborted");
            }
        }

        /// Runs the states inside a parent state. The event "check" is sent after 60 ms.
        /// It has to be handled and the condition has to be true.\
        /// The number of handled "error.execution" is available as "n".\
        /// "$DATAMODEL" is replaced by the name of the datamodel.
        fn check_errors(name: &str, limit: Option<&str>, states: &str, condition: &str) {
            check_errors_with_events(name, limit, &[], states, condition);
        }

        /// events - Events that are sent from outside.
        fn check_errors_with_events(
            name: &str,
            limit: Option<&str>,
            events: &[&str],
            states: &str,
            condition: &str,
        ) {
            let options: HashMap<&str, String> = limit
                .iter()
                .map(|limit| (ERROR_LIMIT_OPTION, limit.to_string()))
                .collect();
            for datamodel in DATAMODELS {
                let states = states.replace("$DATAMODEL", datamodel);
                let xml = format!(
                    r##"<scxml initial="p" datamodel="{datamodel}">
  <datamodel><data id="n" expr="0"/><data id="x" expr="0"/></datamodel>
  <state id="p" initial="s0">
    <onentry><send event="check" id="check" delay="60ms"/></onentry>
    <transition event="check" cond="{condition}" target="pass"/>
    <transition event="check" target="fail"/>
    {states}
  </state>
  <final id="pass"/><final id="fail"/>
</scxml>"##
                );
                assert!(
                    run_test_manual_with_send(
                        name,
                        &options,
                        scxml_reader::parse_from_xml(xml).unwrap(),
                        &Vec::new(),
                        #[cfg(feature = "Trace")]
                        TraceMode::STATES,
                        2000,
                        &vec!["pass".to_string()],
                        |sender| {
                            for event in events {
                                sender.send(Box::new(Event::new_simple(event))).unwrap();
                            }
                        },
                    ),
                    "{}: {}, limit {:?}",
                    datamodel,
                    name,
                    limit
                );
            }
        }

        const COUNT: &str =
            r##"<transition event="error.execution"><assign location="n" expr="n + 1"/>"##;

        /// Errors that cause new errors must not block the session.
        #[test]
        fn endless_errors_are_stopped() {
            for (name, states) in [
                (
                    "condition without event",
                    format!(
                        r##"<state id="s0">
      <transition cond="unknown == 1" target="fail"/>
      {COUNT}</transition>
    </state>"##
                    ),
                ),
                (
                    "condition is checked for the error",
                    format!(
                        r##"<state id="s0">
      <onentry><raise event="start"/></onentry>
      <transition event="start error" cond="unknown == 1" target="fail"/>
      {COUNT}</transition>
    </state>"##
                    ),
                ),
                (
                    "error handler raises an event",
                    format!(
                        r##"<state id="s0">
      <onentry><raise event="a"/></onentry>
      <transition event="a" cond="unknown == 1" target="fail"/>
      {COUNT}<raise event="a"/></transition>
    </state>"##
                    ),
                ),
                (
                    "states are changed",
                    format!(
                        r##"<state id="s0">
      <transition cond="unknown == 1" target="fail"/>
      {}</transition>
    </state>
    <state id="s1"><transition target="s0"/></state>"##,
                        COUNT.replace("<transition ", "<transition target=\"s1\" ")
                    ),
                ),
                (
                    "error handler fails",
                    format!(
                        r##"<state id="s0">
      <onentry><script>unknown + 1</script></onentry>
      {COUNT}<if cond="unknown == 1"/></transition>
    </state>"##
                    ),
                ),
                (
                    "onentry fails",
                    format!(
                        r##"<state id="s0">
      <onentry><script>unknown + 1</script></onentry>
      {}</transition>
    </state>"##,
                        COUNT.replace("<transition ", "<transition target=\"s0\" ")
                    ),
                ),
                (
                    "error handler sends an event",
                    format!(
                        r##"<state id="s0">
      <transition cond="unknown == 1" target="fail"/>
      {COUNT}<send event="a"/></transition>
    </state>"##
                    ),
                ),
                (
                    "error handler sends an event later",
                    format!(
                        r##"<state id="s0">
      <transition cond="unknown == 1" target="fail"/>
      {COUNT}<send event="a" delay="2ms"/></transition>
    </state>"##
                    ),
                ),
            ] {
                check_errors(name, None, &states, "n == 10");
                check_errors(name, Some("3"), &states, "n == 3");
            }
        }

        #[test]
        fn only_errors_without_external_events_are_limited() {
            let failing = "<onentry><script>unknown + 1</script></onentry>";
            let many_errors = |count: usize| {
                format!(
                    r##"<state id="s0">{}{COUNT}</transition></state>"##,
                    failing.repeat(count)
                )
            };
            check_errors("less than the limit", None, &many_errors(9), "n == 9");
            check_errors("the limit", None, &many_errors(10), "n == 10");
            check_errors("more than the limit", None, &many_errors(25), "n == 10");
            check_errors("no limit", Some("0"), &many_errors(25), "n == 25");
            check_errors("higher limit", Some("20"), &many_errors(25), "n == 20");

            // The count starts again with each event from outside.
            let endless = format!(
                r##"<state id="s0">
      <transition cond="unknown == 1" target="fail"/>
      {COUNT}</transition>
    </state>"##
            );
            check_errors_with_events("outside", None, &["a", "b"], &endless, "n == 30");

            // Without an endless loop it also starts again if the session waits.
            // The errors are caused by a delayed send or by an event of the session itself.
            for send in [
                r##"<send event="e" target="illegal" delay="1ms"/>"##,
                r##"<send event="a" delay="1ms"/>"##,
            ] {
                let repeated = format!(
                    r##"<state id="s0">
      <onentry><cancel sendid="check"/>{send}</onentry>
      <transition event="a"><script>unknown + 1</script></transition>
      {COUNT}<if cond="n == 12"><send event="check"/><else/>{send}</if></transition>
    </state>"##
                );
                check_errors(send, Some("4"), &repeated, "n == 12");
            }

            // Other events are not limited, even if they have the same name.
            let raised = r##"<raise event="error.execution"/><raise event="b"/>"##.repeat(25);
            let raised_events = format!(
                r##"<state id="s0"><onentry>{raised}</onentry>
      {COUNT}</transition>
      <transition event="b"><assign location="x" expr="x + 1"/></transition>
    </state>"##
            );
            let condition = "n == 25 &amp;&amp; x == 25";
            check_errors("raised events", None, &raised_events, condition);
        }

        /// Invoked sessions have the same limit.
        #[test]
        fn error_limit_is_used_by_invoked_sessions() {
            let invoke = format!(
                r##"<state id="s0">
      <onentry><cancel sendid="check"/></onentry>
      <invoke type="scxml"><content>
        <scxml initial="c" datamodel="$DATAMODEL">
          <datamodel><data id="n" expr="0"/></datamodel>
          <state id="c">
            <onentry><send event="end" delay="10ms"/></onentry>
            <transition cond="unknown == 1" target="end"/>
            {COUNT}</transition>
            <transition event="end" target="end"/>
          </state>
          <final id="end"><donedata><param name="n" expr="n"/></donedata></final>
        </scxml>
      </content></invoke>
      <transition event="done.invoke">
        <assign location="x" expr="_event.data.n"/><send event="check"/>
      </transition>
    </state>"##
            );
            check_errors("invoked session", Some("4"), &invoke, "x == 4");
        }

        /// The error of a delayed send has to be handled immediately, even if the session waits for
        /// an external event. No other event must be visible.
        #[test]
        fn failing_delayed_send_raises_one_error() {
            for datamodel in DATAMODELS {
                for (target, error) in [
                    ("#_scxml_4711000", "error.communication"),
                    ("#_parent", "error.communication"),
                    ("#_unknownInvoke", "error.communication"),
                    ("illegal", "error.execution"),
                ] {
                    let xml = format!(
                        r##"<scxml initial="s0" datamodel="{datamodel}">
  <state id="s0">
    <onentry><send event="x" id="sid" target="{target}" delay="20ms"/></onentry>
    <transition event="{error}" cond="_event.sendid == 'sid'" target="s1"/>
    <transition event="*" target="fail"/>
  </state>
  <state id="s1">
    <onentry><send event="end" delay="50ms"/></onentry>
    <transition event="end" target="pass"/>
    <transition event="*" target="fail"/>
  </state>
  <final id="pass"/><final id="fail"/>
</scxml>"##
                    );
                    assert!(
                        run_test_manual(
                            target,
                            &HashMap::new(),
                            scxml_reader::parse_from_xml(xml).unwrap(),
                            &Vec::new(),
                            #[cfg(feature = "Trace")]
                            TraceMode::STATES,
                            3000,
                            &vec!["pass".to_string()],
                        ),
                        "{}: {}",
                        datamodel,
                        target
                    );
                }
            }
        }

        #[test]
        fn log_contains_label_and_value() {
            for name in DATAMODELS {
                let global_data = create_global_data_arc(
                    #[cfg(feature = "Trace")]
                    TraceMode::NONE,
                );
                let mut datamodel = create_datamodel(name, global_data, &HashMap::new());
                for (label, expression, expected) in [
                    ("", "'pass'", "pass"),
                    ("Outcome", "'pass'", "Outcome: pass"),
                    ("Outcome", "3 + 4", "Outcome: 7"),
                    // Labels of the W3C tests.
                    ("type is ", "'x'", "type is: x"),
                    ("value of Var 1 is: ", "1", "value of Var 1 is: 1"),
                    ("a:b", "1", "a:b: 1"),
                    ("Outcome", "''", "Outcome: "),
                    ("only label ", "", "only label"),
                    ("only label:", "", "only label:"),
                ] {
                    let log = Log::new(&Some(&label.to_string()), str_to_source(expression));
                    let message = log.get_message(datamodel.as_mut());
                    assert_eq!(message, Ok(expected.to_string()), "{}", name);
                }
                let log = Log::new(&Some(&"label".to_string()), str_to_source("unknown"));
                assert!(log.get_message(datamodel.as_mut()).is_err(), "{}", name);
            }
        }

        /// Runs the document in all datamodels, with and without strict mode.
        fn check_pass(name: &str, xml: &str) {
            for datamodel in DATAMODELS {
                for strict in [false, true] {
                    let mut options = HashMap::new();
                    if strict {
                        options.insert("datamodel:ecma:strict", "".to_string());
                    }
                    let xml = xml.replace("$DATAMODEL", datamodel);
                    assert!(
                        run_test_manual(
                            name,
                            &options,
                            scxml_reader::parse_from_xml(xml).unwrap(),
                            &Vec::new(),
                            #[cfg(feature = "Trace")]
                            TraceMode::STATES,
                            2000,
                            &vec!["pass".to_string()],
                        ),
                        "{datamodel}, strict {strict}: {name}"
                    );
                }
            }
        }

        /// The data of \<scxml> gets its value once at the start, with and without "initial".
        #[test]
        fn top_level_data_is_initialized_with_all_bindings() {
            // The data of states is evaluated before the script or if the state is entered.
            for (binding, m) in [("early", 4), ("late", 11)] {
                for initial in ["", "initial='s0'"] {
                    let xml = format!(
                        r##"<scxml datamodel="$DATAMODEL" binding="{binding}" {initial}>
  <datamodel><data id="n" expr="3"/><data id="x" expr="0"/><data id="empty"/></datamodel>
  <script>x = n + 1; n = 10</script>
  <state id="s0">
    <transition event="error" target="fail"/>
    <transition cond="n == 10 &amp;&amp; x == 4" target="s1"/>
    <transition target="fail"/>
  </state>
  <state id="s1">
    <datamodel><data id="m" expr="n + 1"/></datamodel>
    <onentry><assign location="x" expr="m"/><assign location="m" expr="0"/></onentry>
    <transition event="error" target="fail"/>
    <transition cond="x == {m}" target="s2"/>
    <transition target="fail"/>
  </state>
  <state id="s2">
    <onentry><raise event="back"/></onentry>
    <transition event="back" cond="n == 10 &amp;&amp; m == 0" target="pass"/>
    <transition event="*" target="fail"/>
  </state>
  <final id="pass"/><final id="fail"/>
</scxml>"##
                    );
                    check_pass(format!("{binding} {initial}").as_str(), xml.as_str());
                }
            }
        }

        /// The id can be stored at all locations that can be used by \<assign>.
        #[test]
        fn idlocation_supports_all_locations() {
            for location in [
                "v",
                "unknown",
                "m.id",
                "m['id']",
                "m.other",
                "m.list[1]",
                "list[1]",
            ] {
                for (content, invoke, event, id) in [
                    ("<send event='y' idlocation=\"$L\"/>", "", "y", "sendid"),
                    (
                        "",
                        "<invoke type='scxml' idlocation=\"$L\"><content><scxml><final/></scxml></content></invoke>",
                        "done.invoke",
                        "invokeid",
                    ),
                ] {
                    let (content, invoke) =
                        (content.replace("$L", location), invoke.replace("$L", location));
                    // The generated id contains the name of the state.
                    let xml = format!(
                        r##"<scxml datamodel="$DATAMODEL">
  <datamodel>
    <data id="v" expr="0"/><data id="list" expr="[1,2,3]"/><data id="m" expr="{{'id':0,'list':[1,2]}}"/>
  </datamodel>
  <state id="it's">
    <onentry><send event="timeout" delay="500ms"/>{content}</onentry>{invoke}
    <transition event="{event}" cond="_event.{id} == {location} &amp;&amp; _event.{id} != 0" target="pass"/>
    <transition event="*" target="fail"/>
  </state>
  <final id="pass"/><final id="fail"/>
</scxml>"##
                    );
                    check_pass(format!("{content}{invoke}").as_str(), xml.as_str());
                }
            }
        }

        /// W3C: If the evaluation of the arguments fails, the message has to be discarded and the
        /// external service must not be started.
        #[test]
        fn failed_idlocation_stops_send_and_invoke() {
            for location in [
                "unknown.id",
                "5",
                "v +",
                "_sessionid",
                "_event",
                "_ioprocessors.id",
            ] {
                for (content, invoke, id) in [
                    ("<send event='y' idlocation='$L'/><raise event='continued'/>", "", "sendid"),
                    (
                        "",
                        "<invoke type='scxml' idlocation='$L'><content><scxml><final/></scxml></content></invoke>",
                        "",
                    ),
                ] {
                    let (content, invoke) =
                        (content.replace("$L", location), invoke.replace("$L", location));
                    // The errors of <send> contain the id.
                    let condition = if id.is_empty() {
                        "v == 0".to_string()
                    } else {
                        format!("v == 0 &amp;&amp; _event.{id} &gt; 's0.'")
                    };
                    let xml = format!(
                        r##"<scxml datamodel="$DATAMODEL">
  <datamodel><data id="v" expr="0"/></datamodel>
  <state id="s0">
    <onentry><send event="end" delay="60ms"/>{content}</onentry>{invoke}
    <transition event="error.execution" cond="{condition}"><assign location="v" expr="1"/></transition>
    <transition event="end" cond="v == 1" target="pass"/>
    <transition event="*" target="fail"/>
  </state>
  <final id="pass"/><final id="fail"/>
</scxml>"##
                    );
                    check_pass(format!("{content}{invoke}").as_str(), xml.as_str());
                }
            }
        }

        /// W3C 5.10: Any attempt to change the value of a system variable has to fail with an error.
        #[test]
        fn elements_can_not_change_system_variables() {
            for (data, content, invoke) in [
                ("<data id='_sessionid' expr='-77'/>", "", ""),
                ("<data id='_sessionid'>-77</data>", "", ""),
                ("<data id='_sessionid'/>", "", ""),
                ("<data id='_ioprocessors' expr='-77'/>", "", ""),
                // The name is protected before the first event is processed.
                ("<data id='_event' expr='-77'/>", "", ""),
                ("", "<assign location='_sessionid' expr='-77'/>", ""),
                ("", "<foreach array='[-77]' item='_sessionid'/>", ""),
                ("", "<foreach array='[1,2]' item='x' index='_sessionid'/>", ""),
                ("", "<foreach array='[1,2]' item='x' index='_event'/>", ""),
                ("", "<send event='y' idlocation='_sessionid'/>", ""),
                ("", "<send event='y' idlocation='_event'/>", ""),
                (
                    "",
                    "",
                    "<invoke type='scxml' idlocation='_sessionid'><content><scxml><final/></scxml></content></invoke>",
                ),
            ] {
                for binding in ["early", "late"] {
                    for datamodel in DATAMODELS {
                        // Real session ids are never negative.
                        let xml = format!(
                            r##"<scxml datamodel="{datamodel}" binding="{binding}">
  <datamodel><data id="n" expr="0"/><data id="x" expr="0"/></datamodel>
  <state id="s0">
    <datamodel>{data}</datamodel>
    <onentry><send event="check" delay="60ms"/>{content}</onentry>{invoke}
    <transition event="error.execution" cond="_event.name == 'error.execution'"><assign location="n" expr="n + 1"/></transition>
    <transition event="check" cond="n == 1 &amp;&amp; _sessionid != -77 &amp;&amp; _sessionid &gt; 1 &amp;&amp; _ioprocessors.scxml.location != ''" target="pass"/>
    <transition event="check" target="fail"/>
  </state>
  <final id="pass"/><final id="fail"/>
</scxml>"##
                        );
                        assert!(
                            run_test_manual(
                                "system_variables",
                                &HashMap::new(),
                                scxml_reader::parse_from_xml(xml).unwrap(),
                                &Vec::new(),
                                #[cfg(feature = "Trace")]
                                TraceMode::STATES,
                                2000,
                                &vec!["pass".to_string()],
                            ),
                            "{datamodel}, {binding}: {data}{content}{invoke}"
                        );
                    }
                }
            }
        }

        #[test]
        fn legal_content_raises_no_error() {
            for content in [
                "<script/>",
                "<script>v = [1,2,3,4]</script>",
                "<log expr='[1,2]'/>",
                "<log label='only label'/>",
                "<log label='only label' expr=''/>",
                "<foreach array='[]' item='i'/>",
                "<foreach array='[1,2]' item='i' index='n'><log expr='i + n'/></foreach>",
                "<script>v = {'a':1}</script><log expr='v'/>",
                "<send event='x' delay='10s' id='sid'/><cancel sendid='sid'/>",
            ] {
                check(content, "", "error", "true", "noError");
            }
        }
    }
}
