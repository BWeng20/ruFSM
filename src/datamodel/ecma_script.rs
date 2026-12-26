//! Implements the SCXML Data model for ECMA with Boa Engine.\
//! Included if feature "ECMAScriptModel" is enabled.\
//! See [W3C:The ECMAScript Data Model](/doc/W3C_SCXML_2024_07_13/index.html#ecma-profile).\
//! See [GitHub:Boa Engine](https://github.com/boa-dev/boa).

use std::collections::HashMap;
use std::ops::Deref;
use std::string::ToString;

use boa_engine::context::ContextBuilder;
use boa_engine::object::builtins::{JsArray, JsMap};
use boa_engine::object::ObjectInitializer;
use boa_engine::property::{Attribute, PropertyDescriptor, PropertyKey};
use boa_engine::value::Type;
use boa_engine::{
    js_string, native_function::NativeFunction, Context, JsBigInt, JsError, JsObject, JsValue,
    Script, Source,
};
use boa_engine::{JsArgs, JsData, JsResult};
use boa_gc::{empty_trace, Finalize, Trace};

#[cfg(feature = "Debug")]
use crate::common::debug;
use crate::common::ArgOption;
use crate::common::{error, info, warn};
use crate::datamodel::{
    create_data_arc, str_to_source, Data, DataArc, Datamodel, DatamodelFactory, GlobalDataArc,
    EVENT_VARIABLE_FIELD_DATA, EVENT_VARIABLE_FIELD_INVOKE_ID, EVENT_VARIABLE_FIELD_NAME,
    EVENT_VARIABLE_FIELD_ORIGIN, EVENT_VARIABLE_FIELD_ORIGIN_TYPE, EVENT_VARIABLE_FIELD_SEND_ID,
    EVENT_VARIABLE_FIELD_TYPE, EVENT_VARIABLE_NAME,
};
use crate::event_io_processor::SYS_IO_PROCESSORS;
use crate::executable_content::ExecutableContent;
use crate::fsm::CommonContent;
use crate::fsm::{ExecutableContentId, Fsm, StateId};

pub const ECMA_SCRIPT: &str = "ECMAScript";
pub const ECMA_SCRIPT_LC: &str = "ecmascript";

pub const ECMA_OPTION_INFIX: &str = "ecma:";
pub const ECMA_OPTION_STRICT_POSTFIX: &str = "strict";

pub const ECMA_STRICT_OPTION: &str = "datamodel:ecma:strict";

pub static ECMA_STRICT_ARGUMENT: ArgOption = ArgOption {
    name: ECMA_STRICT_OPTION,
    with_value: false,
    required: false,
};

pub struct ECMAScriptDatamodel {
    pub global_data: GlobalDataArc,
    pub context: Context,
    pub strict_mode: bool,
}

pub struct ECMAScriptDatamodelFactory {}

impl DatamodelFactory for ECMAScriptDatamodelFactory {
    fn create(
        &mut self,
        global_data: GlobalDataArc,
        options: &HashMap<String, String>,
    ) -> Box<dyn Datamodel> {
        let mut ecma = Box::new(ECMAScriptDatamodel::new(global_data));
        for (key, value) in options {
            ecma.set_option(key.as_str(), value.as_str());
        }
        ecma
    }
}

/// Converts a value to a string. Incomplete characters (one half of a surrogate pair) don't exist in
/// Rust strings and are replaced by U+FFFD.
fn js_to_string(jv: &JsValue, ctx: &mut Context) -> String {
    match jv.to_string(ctx) {
        Ok(s) => s.to_std_string_lossy(),
        Err(_e) => jv.display().to_string(),
    }
}

/// The largest integer that a JavaScript number can represent safely, see "Number.MAX_SAFE_INTEGER".
const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;

/// Converts a JSON value. Integers that JavaScript can't represent safely are rounded, as by
/// "JSON.parse".
fn json_to_data(value: serde_json::Value) -> Data {
    match value {
        serde_json::Value::Null => Data::Null(),
        serde_json::Value::Bool(b) => Data::Boolean(b),
        serde_json::Value::Number(n) => match n.as_i64() {
            Some(i) if i.unsigned_abs() <= MAX_SAFE_INTEGER => Data::Integer(i),
            _ => Data::Double(n.as_f64().unwrap_or(f64::NAN)),
        },
        serde_json::Value::String(s) => Data::String(s),
        serde_json::Value::Array(array) => Data::Array(
            array
                .into_iter()
                .map(|item| create_data_arc(json_to_data(item)))
                .collect(),
        ),
        serde_json::Value::Object(object) => Data::Map(
            object
                .into_iter()
                .map(|(key, item)| (key, create_data_arc(json_to_data(item))))
                .collect(),
        ),
    }
}

/// Converts text to data if it is JSON.
fn json_text_to_data(text: &str) -> Option<Data> {
    serde_json::from_str(text).ok().map(json_to_data)
}

/// W3C B.2.8.1: If the text can be interpreted as JSON, the matching ECMAScript object is created.
/// Otherwise the result is a space-normalized string.
fn event_text_to_data(text: &str) -> Data {
    json_text_to_data(text).unwrap_or_else(|| Data::String(text_to_string(text)))
}

fn is_xml(text: &str) -> bool {
    text.trim_start().starts_with('<')
}

/// Get the string for text that is no JSON.\
/// DOM structures are not supported, XML is used as it is. Other text is space-normalized.
fn text_to_string(text: &str) -> String {
    if is_xml(text) {
        text.to_string()
    } else {
        let words: Vec<&str> = text.split_ascii_whitespace().collect();
        words.join(" ")
    }
}

/// Converts data to a JavaScript value.
/// * Integers are converted to a number. Only integers that can't be represented safely by a number
///   are converted to a BigInt, as they would be rounded otherwise.
/// * Maps are converted to plain objects, the content can be accessed by "map.key".
fn data_value_to_js(data: &Data, context: &mut Context) -> JsValue {
    match data {
        Data::None() => JsValue::Undefined,
        Data::Null() => JsValue::Null,
        Data::Integer(v) if v.unsigned_abs() <= MAX_SAFE_INTEGER => JsValue::from(*v),
        Data::Integer(v) => JsValue::BigInt(JsBigInt::from(*v)),
        Data::Double(v) => JsValue::Rational(*v),
        Data::Boolean(v) => JsValue::Boolean(*v),
        Data::String(v) => JsValue::String(js_string!(v.clone())),
        Data::Array(v) => {
            let js_array = JsArray::new(context);
            for data in v {
                let djs = match data.lock() {
                    Ok(l) => data_value_to_js(l.deref(), context),
                    Err(_) => JsValue::Null,
                };
                let _ = js_array.push(djs, context);
            }
            JsValue::from(js_array)
        }
        Data::Map(v) => {
            let js_object = JsObject::with_object_proto(context.intrinsics());
            for (key, d) in v {
                let djs = data_value_to_js(&d.lock().unwrap(), context);
                let _ = js_object.create_data_property(js_string!(key.clone()), djs, context);
            }
            JsValue::from(js_object)
        }
        Data::Error(_error) => JsValue::Null,
        Data::Source(source) => JsValue::String(js_string!(source.source.clone())),
    }
}

fn option_to_js_value(val: &Option<String>) -> JsValue {
    match val {
        Some(s) => JsValue::from(js_string!(s.clone())),
        None => JsValue::Undefined,
    }
}

#[derive(JsData, Finalize)]
struct FsmJSWrapper {
    pub global_data: GlobalDataArc,
    pub state_name_to_id: HashMap<String, StateId>,
}

/// Dummy implementation for the Wrapper to enable us to add this class to the context.\
/// Safety: Nothing in this struct needs tracing, so this is safe.
unsafe impl Trace for FsmJSWrapper {
    empty_trace!();
}

impl FsmJSWrapper {
    fn new(gd: GlobalDataArc) -> FsmJSWrapper {
        FsmJSWrapper {
            global_data: gd,
            state_name_to_id: HashMap::new(),
        }
    }
}

impl ECMAScriptDatamodel {
    pub fn new(global_data: GlobalDataArc) -> ECMAScriptDatamodel {
        ECMAScriptDatamodel {
            global_data,
            context: ContextBuilder::new().build().unwrap(),
            strict_mode: false,
        }
    }

    /// Converts a value. Functions have no matching type and are converted to Data::None.
    pub fn js_to_data_value(value: &JsValue, ctx: &mut Context) -> Result<Data, String> {
        match Self::js_to_data_value_internal(value, ctx, &mut Vec::new()) {
            Ok(data) => Ok(data.unwrap_or(Data::None())),
            Err(err) => Err(err.to_string()),
        }
    }

    /// Returns None for an object that contains itself, it can't be converted.\
    /// Returns an error if the script throws one while a value is read, for example by a getter.\
    /// "parents" contains all objects that are currently converted, needed to detect cycles.
    fn js_to_data_value_internal(
        value: &JsValue,
        ctx: &mut Context,
        parents: &mut Vec<JsObject>,
    ) -> JsResult<Option<Data>> {
        #[cfg(feature = "Debug")]
        debug!("js2d {:?} -> {:?}", value, value.get_type());
        let data = match value.get_type() {
            Type::Undefined => Data::None(),
            Type::Null => Data::Null(),
            Type::Boolean => Data::Boolean(value.as_boolean().unwrap()),
            Type::Number => Data::Double(value.as_number().unwrap()),
            Type::Symbol | Type::String => Data::String(js_to_string(value, ctx)),
            Type::BigInt => match value.to_big_int64(ctx) {
                Ok(val) => Data::Integer(val),
                Err(err) => {
                    error!("Can't converted '{:?}' to Data::Integer: {}", value, err);
                    Data::None()
                }
            },
            Type::Object => match value.to_object(ctx)? {
                obj if obj.is_callable() => Data::None(),
                obj if parents.iter().any(|parent| JsObject::equals(parent, &obj)) => {
                    warn!("Can't convert an object that contains itself to Data");
                    return Ok(None);
                }
                obj => {
                    parents.push(obj.clone());
                    let result = if obj.is_array() {
                        let ar = JsArray::from_object(obj.clone())?;
                        let len = ar.length(ctx)? as usize;
                        #[cfg(feature = "Debug")]
                        debug!("js2d array #{} >>", len);
                        let mut dv = Vec::with_capacity(len);
                        for i in 0..len {
                            let v = ar.get(i, ctx)?;
                            // Keep the index of the other elements if one can't be converted.
                            let av = Self::js_to_data_value_internal(&v, ctx, parents)?
                                .unwrap_or(Data::Null());
                            dv.push(create_data_arc(av));
                        }
                        #[cfg(feature = "Debug")]
                        debug!("<< js2d array #{}", dv.len());
                        Data::Array(dv)
                    } else {
                        let keys = obj.own_property_keys(ctx)?;
                        #[cfg(feature = "Debug")]
                        debug!("js2d object #{} >>", keys.len());
                        let mut dvm = HashMap::with_capacity(keys.len());
                        for key in &keys {
                            let name = match key {
                                PropertyKey::String(ref name) => name.to_std_string_lossy(),
                                PropertyKey::Symbol(ref name) => {
                                    name.fn_name().to_std_string_lossy()
                                }
                                PropertyKey::Index(idx) => idx.get().to_string(),
                            };
                            #[cfg(feature = "Debug")]
                            debug!("key '{}'", key);
                            let js = obj.get(key.clone(), ctx)?;
                            if let Some(dt) = Self::js_to_data_value_internal(&js, ctx, parents)? {
                                dvm.insert(name, create_data_arc(dt));
                            }
                        }
                        #[cfg(feature = "Debug")]
                        debug!("<< js2d object #{}", dvm.len());
                        Data::Map(dvm)
                    };
                    parents.pop();
                    result
                }
            },
        };
        Ok(Some(data))
    }

    pub fn set_option(&mut self, name: &str, _value: &str) {
        if let Some(ecma_option) = name.strip_prefix(ECMA_OPTION_INFIX) {
            if ecma_option == ECMA_OPTION_STRICT_POSTFIX {
                #[cfg(feature = "Debug")]
                debug!("Running ECMA in strict mode");
                self.strict_mode = true;
                self.context.strict(true);
            }
        }
    }

    /// Converts the result of a script or an expression.
    fn handle_result(
        &mut self,
        script: &Data,
        result: JsResult<JsValue>,
    ) -> Result<DataArc, String> {
        match result {
            Ok(res) => {
                if res.is_undefined() {
                    #[cfg(feature = "Debug")]
                    debug!("Execute: {} => undefined", script);
                    Ok(create_data_arc(Data::Null()))
                } else {
                    #[cfg(feature = "Debug")]
                    debug!("Execute: {} => {:?}", script, res);
                    match Self::js_to_data_value(&res, &mut self.context) {
                        Ok(s) => Ok(create_data_arc(s)),
                        Err(err) => {
                            let msg = format!(
                                "Script Error - failed to convert result: {} => {}",
                                script, err
                            );
                            warn!("{}", msg);
                            Err(msg)
                        }
                    }
                }
            }
            Err(e) => {
                // Pretty print the error
                let msg = format!("Script Error:  {} => {} ", script, e);
                error!("{}", msg);
                Err(msg)
            }
        }
    }

    fn execute_content(&mut self, fsm: &Fsm, e: &dyn ExecutableContent) -> bool {
        e.execute(self, fsm)
    }

    fn eval(&mut self, source: &Data) -> JsResult<JsValue> {
        self.context.eval(Source::from_bytes(&source.as_script()))
    }

    /// W3C: The Processor must accept any ECMAScript expression as a value expression.\
    /// "{k:1}" or "function() {}" are only expressions inside parentheses, otherwise statements.
    fn eval_expression(&mut self, source: &Data) -> JsResult<JsValue> {
        match self.parse_expression(source) {
            Ok(script) => script.evaluate(&mut self.context),
            // Not an expression, possibly a list of statements. Also reports the error if illegal.
            Err(_) => self.eval(source),
        }
    }

    fn parse_expression(&mut self, source: &Data) -> JsResult<Script> {
        // The line feed is needed if the expression ends with a comment.
        let expression = format!("({}\n)", source.as_script());
        Script::parse(Source::from_bytes(&expression), None, &mut self.context)
    }

    /// Get the value for the text of a \<data> element.\
    /// W3C B.2.1: If the text is JSON, the matching ECMAScript object is created. Otherwise the text
    /// is a space-normalized string.\
    /// Additionally, JavaScript expressions are supported, for example "['a']" is not legal JSON.
    fn eval_text(&mut self, source: &Data) -> JsValue {
        let text = source.as_script();
        if let Some(json) = json_text_to_data(&text) {
            return self.data_value_to_js(&json);
        }
        if !is_xml(&text) {
            let result = self
                .parse_expression(source)
                .and_then(|script| script.evaluate(&mut self.context));
            if let Ok(value) = result {
                return value;
            }
        }
        JsValue::from(js_string!(text_to_string(&text)))
    }

    /// Get the items of the collection for \<foreach>.\
    /// W3C: The Processor must act as if it has made a shallow copy of the collection, so all items
    /// are read before the first iteration.
    fn eval_collection(&mut self, array_expression: &Data) -> JsResult<Vec<JsValue>> {
        let value = self.eval_expression(array_expression)?;
        let collection = value.as_object().ok_or_else(|| {
            JsError::from_opaque(js_string!("Value is not a supported collection").into())
        })?;
        let context = &mut self.context;
        let keys: Vec<PropertyKey> = if collection.is_array() {
            let length = JsArray::from_object(collection.clone())?.length(context)?;
            // Includes missing elements of sparse arrays, these are undefined.
            (0..length).map(PropertyKey::from).collect()
        } else {
            // W3C: Support of other types is optional. Use the elements with an index.
            let mut keys = collection.own_property_keys(context)?;
            keys.retain(|key| matches!(key, PropertyKey::Index(_)));
            keys
        };
        keys.into_iter()
            .map(|key| collection.get(key, context))
            .collect()
    }

    fn set_js_property<V>(&mut self, name: &str, value: V)
    where
        V: Into<JsValue>,
    {
        _ = self
            .context
            .global_object()
            .set(js_string!(name), value, false, &mut self.context);
    }

    fn assign_internal(
        &mut self,
        left_expr: &str,
        right_expr: &str,
        allow_undefined: bool,
    ) -> bool {
        let exp = format!("{}={}", left_expr, right_expr);
        if allow_undefined && self.strict_mode {
            self.context.strict(false);
        }
        let r = match self.eval(&str_to_source(exp.as_str())) {
            Ok(_) => true,
            Err(error) => {
                // W3C says:\
                // If the location expression does not denote a valid location in the data model or
                // if the value specified (by 'expr' or children) is not a legal value for the
                // location specified, the SCXML Processor must place the error 'error.execution'
                // in the internal event queue.
                self.log(
                    format!(
                        "Could not assign {}={}, '{}'.",
                        left_expr, right_expr, error
                    )
                    .as_str(),
                );

                self.internal_error_execution();
                false
            }
        };
        if allow_undefined && self.strict_mode {
            self.context.strict(true);
        }
        r
    }

    pub fn data_arc_to_js(&mut self, data: &DataArc) -> JsValue {
        match data.lock() {
            Ok(l) => self.data_value_to_js(l.deref()),
            Err(_) => JsValue::Null,
        }
    }

    pub fn data_value_to_js(&mut self, data: &Data) -> JsValue {
        data_value_to_js(data, &mut self.context)
    }

    fn call_action(_this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
        let mut arg_list = Vec::<Data>::with_capacity(0);
        let action_name = js_to_string(args.get_or_undefined(0), ctx);
        {
            let arguments = args.get_or_undefined(1);

            if let Some(obj) = arguments.as_object() {
                if obj.is_array() {
                    let ar = JsArray::from_object(obj.clone())?;
                    let len = ar.length(ctx)? as usize;
                    arg_list.reserve(len);
                    for i in 0..len {
                        let v = ar.get(i, ctx)?;
                        let av = Self::js_to_data_value_internal(&v, ctx, &mut Vec::new())?;
                        arg_list.push(av.unwrap_or(Data::None()));
                    }
                } else {
                    error!("Arguments must be specified as Array: {:?}", obj);
                }
            } else {
                error!("Arguments must be specified as Array: {:?}", arguments);
            }
        }
        let r = if let Some(fsm) = ctx.get_data::<FsmJSWrapper>() {
            let global_data = fsm.global_data.lock().unwrap();
            global_data
                .actions
                .execute(action_name.as_str(), &arg_list, &global_data)
        } else {
            Err("Failed".to_string())
        };
        match r {
            Ok(v) => Ok(data_value_to_js(&v, ctx)),
            Err(v) => Err(JsError::from_opaque(JsValue::from(js_string!(v)))),
        }
    }

    fn in_configuration(
        _this: &JsValue,
        args: &[JsValue],
        context: &mut Context,
    ) -> JsResult<JsValue> {
        let state = args.get_or_undefined(0);

        if let Ok(name) = state.to_string(context) {
            let fsm = context.get_data::<FsmJSWrapper>().unwrap();
            let loc = name
                .to_std_string()
                .ok()
                .and_then(|name| fsm.state_name_to_id.get(&name));
            match loc {
                None => {}
                Some(state_id) => {
                    if fsm
                        .global_data
                        .lock()
                        .unwrap()
                        .configuration
                        .data
                        .contains(state_id)
                    {
                        return Ok(JsValue::Boolean(true));
                    }
                }
            }
        }
        Ok(JsValue::Boolean(false))
    }

    fn log_js(_this: &JsValue, args: &[JsValue], ctx: &mut Context) -> Result<JsValue, JsError> {
        let mut msg = String::new();
        for arg in args {
            msg.push_str(js_to_string(arg, ctx).as_str());
        }
        info!("{}", msg);
        Ok(JsValue::Null)
    }
}

impl Datamodel for ECMAScriptDatamodel {
    fn global(&mut self) -> &mut GlobalDataArc {
        &mut self.global_data
    }
    fn global_s(&self) -> &GlobalDataArc {
        &self.global_data
    }

    fn get_name(&self) -> &str {
        ECMA_SCRIPT
    }

    fn add_functions(&mut self, fsm: &mut Fsm) {
        let mut functions = String::new();
        for name in self.global_s().lock().unwrap().actions.lock().keys() {
            functions.push_str(
                format!(
                    "function {}(){{ return __action('{}', Array.from(arguments)); }}\n",
                    name, name
                )
                .as_str(),
            );
        }

        let ctx = &mut self.context;

        // Implement "action" function.
        let _ = ctx.register_global_callable(
            js_string!("__action"),
            2,
            NativeFunction::from_copy_closure(Self::call_action),
        );

        let r = ctx.eval(Source::from_bytes(functions.as_str()));
        if let Err(err) = r {
            error!("Failed to add actions: {}", err);
        }

        // Implement "In" function.
        let _ = ctx.register_global_callable(
            js_string!("__In"),
            1,
            NativeFunction::from_copy_closure(Self::in_configuration),
        );

        let mut fw = FsmJSWrapper::new(self.global_data.clone());
        for state in fsm.states.as_slice() {
            fw.state_name_to_id.insert(state.name.clone(), state.id);
        }

        let _ = ctx.insert_data(fw);

        let _ = ctx.eval(Source::from_bytes(
            r##"
                function In(state) {
                   return __In( state );
                }
            "##,
        ));

        // Implement "log" function.
        let _ = ctx.register_global_callable(
            js_string!("log"),
            1,
            NativeFunction::from_copy_closure(Self::log_js),
        );
    }

    /// set system variable "_ioprocessors"
    fn set_ioprocessors(&mut self) {
        {
            let session_id = self.global_s().lock().unwrap().session_id;
            let ctx = &mut self.context;

            // Create I/O-Processor Objects.
            let io_processors_js = JsMap::new(ctx);
            for (name, processor) in &self.global_data.lock().unwrap().io_processors {
                let processor_js = JsMap::new(ctx);
                let location = js_string!(processor.lock().unwrap().get_location(session_id));
                _ = processor_js.create_data_property(js_string!("location"), location, ctx);
                _ = io_processors_js.create_data_property(
                    js_string!(name.as_str()),
                    processor_js,
                    ctx,
                );
            }
            let r = self.context.global_object().define_property_or_throw(
                js_string!(SYS_IO_PROCESSORS),
                PropertyDescriptor::builder()
                    .configurable(true)
                    .enumerable(false)
                    .writable(false)
                    .value(io_processors_js),
                &mut self.context,
            );
            if let Err(error) = r {
                error!("Failed to initialize {}: {}", SYS_IO_PROCESSORS, error);
            }
        }
    }

    fn set_from_state_data(&mut self, data: &HashMap<String, DataArc>, set_data: bool) {
        for (name, value) in data {
            if set_data {
                // The lock is held until the end of the "else" branch, so lock only once.
                let data_guard = value.lock().unwrap();
                if let Data::Source(src) = data_guard.deref() {
                    if !src.is_empty() {
                        // The data from state-data needs to be evaluated
                        let rs = if src.is_text {
                            Ok(self.eval_text(data_guard.deref()))
                        } else {
                            self.eval_expression(data_guard.deref())
                        };
                        match rs {
                            Ok(val) => {
                                self.set_js_property(name.as_str(), val);
                            }
                            Err(err) => {
                                error!("Error on Initialize '{}': {}", name, err);
                                // W3C says:
                                // If the value specified for a <data> element (by 'src', children, or
                                // the environment) is not a legal data value, the SCXML Processor MUST
                                // raise place error.execution in the internal event queue and MUST
                                // create an empty data element in the data model with the specified id.
                                self.set_js_property(name.as_str(), JsValue::Undefined);
                                self.internal_error_execution();
                            }
                        }
                    } else {
                        self.set_js_property(name.as_str(), JsValue::Null);
                    };
                } else {
                    let ds = self.data_value_to_js(data_guard.deref());
                    self.set_js_property(name.as_str(), ds);
                }
            } else {
                self.set_js_property(name.as_str(), JsValue::Undefined);
            }
        }
    }

    fn initialize_read_only_arc(&mut self, name: &str, value: DataArc) {
        let r = self.context.global_object().define_property_or_throw(
            js_string!(name),
            PropertyDescriptor::builder()
                .configurable(true)
                .enumerable(false)
                .writable(false)
                .value(self.data_arc_to_js(&value)),
            &mut self.context,
        );
        if let Err(error) = r {
            error!("Failed to initialize read only {}: {}", name, error);
        }
    }

    fn set_arc(&mut self, name: &str, data: DataArc, allow_undefined: bool) {
        let v = self.data_arc_to_js(&data);
        self.set_js_property(name, v);
        if allow_undefined {
            self.global_data
                .lock()
                .unwrap()
                .data
                .set_undefined_arc(name.to_string(), data);
        } else {
            self.global_data
                .lock()
                .unwrap()
                .data
                .set_arc(name.to_string(), data);
        }
    }

    fn set_event(&mut self, event: &crate::fsm::Event) {
        let data_value = match &event.param_values {
            None => match &event.content {
                None => JsValue::Undefined,
                Some(Data::String(text)) if event.content_is_text => {
                    self.data_value_to_js(&event_text_to_data(text))
                }
                Some(c) => self.data_value_to_js(c),
            },
            Some(pv) => {
                let mut data = Vec::with_capacity(pv.len());

                for pair in pv.iter() {
                    data.push((
                        js_string!(pair.name.clone()),
                        self.data_arc_to_js(&create_data_arc(pair.value.clone())),
                    ));
                }
                let ctx = &mut self.context;
                let mut data_object_initializer = ObjectInitializer::new(ctx);
                for (dn, dv) in data {
                    data_object_initializer.property(dn, dv, Attribute::all());
                }
                JsValue::Object(data_object_initializer.build())
            }
        };

        let mut event_object_initializer = ObjectInitializer::new(&mut self.context);

        event_object_initializer
            .property(
                js_string!(EVENT_VARIABLE_FIELD_NAME),
                js_string!(event.name.clone()),
                Attribute::READONLY,
            )
            .property(
                js_string!(EVENT_VARIABLE_FIELD_TYPE),
                js_string!(event.etype.name().to_string()),
                Attribute::READONLY,
            );
        event_object_initializer.property(
            js_string!(EVENT_VARIABLE_FIELD_SEND_ID),
            option_to_js_value(&event.sendid),
            Attribute::READONLY,
        );

        event_object_initializer.property(
            js_string!(EVENT_VARIABLE_FIELD_ORIGIN),
            option_to_js_value(&event.origin),
            Attribute::READONLY,
        );
        event_object_initializer.property(
            js_string!(EVENT_VARIABLE_FIELD_ORIGIN_TYPE),
            option_to_js_value(&event.origin_type),
            Attribute::READONLY,
        );
        event_object_initializer.property(
            js_string!(EVENT_VARIABLE_FIELD_INVOKE_ID),
            option_to_js_value(&event.invoke_id),
            Attribute::READONLY,
        );
        event_object_initializer.property(
            js_string!(EVENT_VARIABLE_FIELD_DATA),
            data_value,
            Attribute::READONLY,
        );

        let event_object = event_object_initializer.build();
        let r = self
            .context
            .global_object()
            .delete_property_or_throw(js_string!(EVENT_VARIABLE_NAME), &mut self.context);
        if let Err(error) = r {
            error!("Failed to delete exiting event: {}", error);
        }

        let r = self.context.global_object().define_property_or_throw(
            js_string!(EVENT_VARIABLE_NAME),
            PropertyDescriptor::builder()
                .configurable(true)
                .enumerable(false)
                .writable(false)
                .value(event_object),
            &mut self.context,
        );

        if let Err(error) = r {
            error!("Failed to set event: {}", error);
        }
    }

    fn assign(self: &mut ECMAScriptDatamodel, left_expr: &Data, right_expr: &Data) -> bool {
        self.assign_internal(
            left_expr.as_script().as_str(),
            right_expr.as_script().as_str(),
            false,
        )
    }

    fn get_by_location(self: &mut ECMAScriptDatamodel, location: &str) -> Result<DataArc, String> {
        match self.execute_expression(&str_to_source(location)) {
            Err(msg) => {
                self.internal_error_execution();
                Err(msg)
            }
            Ok(val) => Ok(val),
        }
    }

    fn clear(self: &mut ECMAScriptDatamodel) {}

    fn execute(&mut self, script: &Data) -> Result<DataArc, String> {
        let result = self.eval(script);
        let executed = result.is_ok();
        match self.handle_result(script, result) {
            // The script itself was successful, only the result is not readable.
            Err(_) if executed => Ok(create_data_arc(Data::Null())),
            result => result,
        }
    }

    fn execute_expression(&mut self, expression: &Data) -> Result<DataArc, String> {
        let result = self.eval_expression(expression);
        self.handle_result(expression, result)
    }

    /// Static content is converted by [event_text_to_data].\
    /// The result of an expression is already a value and not converted.
    fn evaluate_event_content(&mut self, content: &Option<CommonContent>) -> Option<DataArc> {
        let value = self.evaluate_content(content)?;
        if content.as_ref().is_some_and(|c| c.content_expr.is_none()) {
            let mut guard = value.lock().unwrap();
            if let Data::String(text) = guard.deref() {
                let converted = event_text_to_data(text);
                *guard = converted;
            }
        }
        Some(value)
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
        let items = match self.eval_collection(array_expression) {
            Ok(items) => items,
            Err(error) => {
                self.log(format!("ForEach: Illegal array: {}", error).as_str());
                self.internal_error_execution();
                return false;
            }
        };
        // Creates the item variable. Raises the error if the name is illegal.
        if !self.assign_internal(item_name, "null", true) {
            return false;
        }
        // Assigns the value itself, no conversion to source code is needed.
        let source = str_to_source(format!("(function(__$v){{{}=__$v}})", item_name).as_str());
        let set_item = self
            .eval(&source)
            .ok()
            .and_then(|f| f.as_callable().cloned());

        for (idx, item) in items.into_iter().enumerate() {
            #[cfg(feature = "Debug")]
            debug!("ForEach: #{} {}={:?}", idx, item_name, item);
            let is_set = set_item.as_ref().is_some_and(|function| {
                function
                    .call(&JsValue::undefined(), &[item], &mut self.context)
                    .is_ok()
            });
            if !is_set {
                self.log(format!("ForEach: Can't set '{}'", item_name).as_str());
                self.internal_error_execution();
                return false;
            }
            if !index.is_empty() {
                self.set_js_property(index, idx as i64);
            }
            if !execute_body(self) {
                return false;
            }
        }
        true
    }

    fn execute_condition(&mut self, script: &Data) -> Result<bool, String> {
        // W3C:
        // B.2.3 Conditional Expressions
        //   The Processor must convert ECMAScript expressions used in conditional expressions into their effective boolean value using the ToBoolean operator
        //   as described in Section 9.2 of [ECMASCRIPT-262].
        let to_boolean_expression = format!("({})?true:false", script.as_script());
        match self.execute(&str_to_source(to_boolean_expression.as_str())) {
            Ok(val) => match val.lock().unwrap().deref() {
                Data::Boolean(b) => Ok(*b),
                _ => Ok(false),
            },
            Err(msg) => Err(msg),
        }
    }

    #[allow(non_snake_case)]
    fn executeContent(&mut self, fsm: &Fsm, content_id: ExecutableContentId) -> bool {
        let ec = fsm.executableContent.get((content_id - 1) as usize);
        for e in ec.unwrap().iter() {
            if !self.execute_content(fsm, e.as_ref()) {
                return false;
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use crate::datamodel::ecma_script::ECMA_STRICT_OPTION;
    use std::collections::HashMap;

    use log::info;

    use super::{data_value_to_js, ECMAScriptDatamodel};
    use crate::actions::Action;
    use crate::datamodel::{
        create_data_arc, create_global_data_arc, str_to_source, Data, Datamodel,
    };
    use crate::fsm::{Event, Fsm, GlobalData};
    use crate::scxml_reader;
    use crate::test::run_test_manual;
    #[cfg(feature = "Trace")]
    use crate::tracer::TraceMode;

    /// W3C B.2.8.1: JSON is converted to objects, other text to a space-normalized string.
    #[test]
    fn received_text_is_converted() {
        let mut ec = ECMAScriptDatamodel::new(create_global_data_arc(
            #[cfg(feature = "Trace")]
            TraceMode::NONE,
        ));
        for (text, is_text, condition) in [
            (
                "{ \"k\" : {\"l\": [1, \"a\"]} }",
                true,
                "_event.data.k.l[1] === 'a'",
            ),
            (
                "[1,2]",
                true,
                "Array.isArray(_event.data) && _event.data.length === 2",
            ),
            ("1", true, "_event.data === 1"),
            ("\"a  b\"", true, "_event.data === 'a  b'"),
            ("null", true, "_event.data === null"),
            (" a\n text ", true, "_event.data === 'a text'"),
            ("<a>  </a>", true, "_event.data === '<a>  </a>'"),
            // Received text is never executed.
            ("1+1", true, "_event.data === '1+1'"),
            ("{'k':1}", true, "_event.data === \"{'k':1}\""),
            (
                "x='x'",
                true,
                "_event.data === \"x='x'\" && typeof x === 'undefined'",
            ),
            (
                "');x='x';('",
                true,
                "_event.data === \"');x='x';('\" && typeof x === 'undefined'",
            ),
            // Results of expressions are not converted.
            ("{ \"k\" : 1 }", false, "_event.data === '{ \"k\" : 1 }'"),
        ] {
            let mut event = Event::new_simple("test");
            event.content = Some(Data::String(text.to_string()));
            event.content_is_text = is_text;
            // The marker has to be kept if the event is forwarded.
            ec.set_event(&event.get_copy());
            assert_eq!(
                ec.execute_condition(&str_to_source(condition)),
                Ok(true),
                "{}",
                text
            );
        }
    }

    #[test]
    fn in_function() {
        info!("Creating The SM:");
        let sm = scxml_reader::parse_from_xml(
            r##"<scxml initial='Main' datamodel='ecmascript'>
              <state id='Main'>
                <onentry>
                   <if cond='In("Main")'>
                      <raise event='MainIsIn'/>
                   </if>
                </onentry>
                <transition event="MainIsIn" target="pass_1"/>
                <transition event="*" target="fail"/>
              </state>
              <state id='pass_1'>
                <onentry>
                   <if cond='In("Main")'>
                      <log expr='"Still in main?"'/>
                   <elseif cond='!In("Main")'/>
                      <raise event='MainIsNotIn'/>
                   </if>
                </onentry>
                <transition event="MainIsNotIn" target="pass"/>
                <transition event="*" target="fail"/>
              </state>
              <final id='pass'>
                <onentry>
                  <log label='Outcome' expr='"pass"'/>
                </onentry>
              </final>
              <final id="fail">
                <onentry>
                  <log label="Outcome" expr="'fail'"/>
                </onentry>
              </final>
            </scxml>"##
                .to_string(),
        );

        assert!(sm.is_ok(), "FSM shall be parsed");

        let fsm = sm.unwrap();
        let final_expected_configuration = vec!["pass".to_string()];

        assert!(run_test_manual(
            "In_function",
            &HashMap::new(),
            fsm,
            &Vec::new(),
            #[cfg(feature = "Trace")]
            TraceMode::STATES,
            2000u64,
            &final_expected_configuration,
        ));
    }

    fn new_datamodel() -> ECMAScriptDatamodel {
        ECMAScriptDatamodel::new(create_global_data_arc(
            #[cfg(feature = "Trace")]
            TraceMode::NONE,
        ))
    }

    /// Creates `{k: 1, inner: {a: [2,3]}}`
    fn create_test_map() -> Data {
        let array = Data::Array(vec![
            create_data_arc(Data::Integer(2)),
            create_data_arc(Data::Integer(3)),
        ]);
        let inner = HashMap::from([("a".to_string(), create_data_arc(array))]);
        Data::Map(HashMap::from([
            ("k".to_string(), create_data_arc(Data::Integer(1))),
            ("inner".to_string(), create_data_arc(Data::Map(inner))),
        ]))
    }

    fn assert_conditions(datamodel: &mut ECMAScriptDatamodel, conditions: &[&str]) {
        for condition in conditions {
            assert_eq!(
                datamodel.execute_condition(&str_to_source(condition)),
                Ok(true),
                "{}",
                condition
            );
        }
    }

    #[test]
    fn integers_are_numbers() {
        let mut datamodel = new_datamodel();
        datamodel.set("i", Data::Integer(1), true);
        datamodel.set("negative", Data::Integer(-5_000_000_000), true);
        datamodel.set("max", Data::Integer(9007199254740991), true);
        datamodel.set("min", Data::Integer(-9007199254740991), true);
        // Not exactly representable by a number.
        datamodel.set("big", Data::Integer(9007199254740993), true);
        datamodel.set("smallest", Data::Integer(i64::MIN), true);

        assert_conditions(
            &mut datamodel,
            &[
                "i === 1",
                "i + 1 === 2",
                "i / 2 === 0.5",
                "JSON.stringify([i]) === '[1]'",
                "negative === -5000000000",
                "max === Number.MAX_SAFE_INTEGER",
                "min === Number.MIN_SAFE_INTEGER",
                "big === 9007199254740993n",
                "smallest === -9223372036854775808n",
            ],
        );
    }

    #[test]
    fn maps_are_plain_objects() {
        let mut datamodel = new_datamodel();
        datamodel.set("o", create_test_map(), true);
        let special = HashMap::from([
            ("__proto__".to_string(), create_data_arc(Data::Integer(1))),
            ("7".to_string(), create_data_arc(Data::Integer(2))),
        ]);
        datamodel.set("special", Data::Map(special), true);

        assert_conditions(
            &mut datamodel,
            &[
                "o.k === 1",
                "o['inner'].a[1] === 3",
                "'k' in o && !('x' in o)",
                "Object.keys(o).sort().join() === 'inner,k'",
                "JSON.stringify(o.inner) === '{\"a\":[2,3]}'",
                "Object.keys(special).length === 2 && special[7] === 2",
                "Object.getPrototypeOf(special) === Object.prototype",
                // Members can be modified
                "(o.k = 5) === 5 && o.k === 5",
            ],
        );
    }

    #[test]
    fn maps_keep_content_if_converted_back() {
        let mut datamodel = new_datamodel();
        let context = &mut datamodel.context;
        let js = data_value_to_js(&create_test_map(), context);
        let data = ECMAScriptDatamodel::js_to_data_value(&js, context).unwrap();
        assert_eq!(data, create_test_map());
    }

    #[test]
    fn results_of_actions_can_be_used() {
        struct TestAction {}
        impl Action for TestAction {
            fn execute(&self, arguments: &[Data], _global: &GlobalData) -> Result<Data, String> {
                match arguments {
                    [] => Ok(Data::Integer(41)),
                    _ => Ok(create_test_map()),
                }
            }
            fn get_copy(&self) -> Box<dyn Action> {
                Box::new(TestAction {})
            }
        }

        let mut datamodel = new_datamodel();
        datamodel
            .global_data
            .lock()
            .unwrap()
            .actions
            .add_action("test", Box::new(TestAction {}));
        datamodel.add_functions(&mut Fsm::new());
        assert_conditions(
            &mut datamodel,
            &["test() + 1 === 42", "test('map').inner.a.length === 2"],
        );
    }

    /// Executes "\<foreach array='array' item='item' index='index'>" with the script as content.
    fn for_each(datamodel: &mut ECMAScriptDatamodel, array: &str, script: &str) -> bool {
        datamodel.execute_for_each(&str_to_source(array), "item", "index", &mut |datamodel| {
            datamodel.execute(&str_to_source(script)).is_ok()
        })
    }

    #[test]
    fn foreach_supports_all_types() {
        for (array, script, condition) in [
            ("['a','b']", "r += item", "r === 'ab'"),
            (
                r#"["it's", 'a"b', 'x;y', '', '1']"#,
                "r += item + '|'",
                r#"r === "it's|a\"b|x;y||1|""#,
            ),
            ("[{k:1},{k:2}]", "r += item.k", "r === '12'"),
            ("[[1,2],[3]]", "r += item.length", "r === '21'"),
            (
                "[1, '1', true, null, undefined, {}]",
                "r += typeof item + ' '",
                "r === 'number string boolean object undefined object '",
            ),
            (
                "[-1.5, 1e21, NaN]",
                "r += item + ' '",
                "r === '-1.5 1e+21 NaN '",
            ),
            ("['a','b','c']", "r += index", "r === '012'"),
            // W3C: equivalent to item = array[index], the value could be undefined.
            (
                "[1,,3]",
                "r += index + ':' + item + ' '",
                "r === '0:1 1:undefined 2:3 '",
            ),
            ("[]", "r += 'x'", "r === ''"),
        ] {
            for strict in [false, true] {
                let mut datamodel = new_datamodel();
                if strict {
                    datamodel.set_option("ecma:strict", "");
                }
                datamodel.set("r", Data::String("".to_string()), true);
                assert!(for_each(&mut datamodel, array, script), "{}", array);
                assert_conditions(&mut datamodel, &[condition]);
                assert!(datamodel
                    .global_data
                    .lock()
                    .unwrap()
                    .internalQueue
                    .isEmpty());
            }
        }
    }

    #[test]
    fn foreach_item_is_the_element_of_the_array() {
        let mut datamodel = new_datamodel();
        // The item can also be declared by a script.
        for declaration in ["var item, a = [{k:1}]", "let index_sum = 0"] {
            datamodel.execute(&str_to_source(declaration)).unwrap();
        }
        assert!(for_each(&mut datamodel, "a", "item.k = 5"));
        assert_conditions(&mut datamodel, &["a[0].k === 5", "item === a[0]"]);
        // An assignment to the item doesn't modify the array.
        assert!(for_each(&mut datamodel, "a", "item = 7"));
        assert_conditions(&mut datamodel, &["a[0].k === 5", "item === 7"]);

        let mut datamodel = new_datamodel();
        datamodel.execute(&str_to_source("let item = 0")).unwrap();
        datamodel.set("r", Data::String("".to_string()), true);
        assert!(for_each(&mut datamodel, "['a','b']", "r += item"));
        assert_conditions(&mut datamodel, &["r === 'ab'"]);
    }

    /// W3C: Modifications to the collection during the execution of \<foreach> must not affect the
    /// iteration behavior.
    #[test]
    fn foreach_array_can_be_modified_by_the_content() {
        for script in [
            "a.push(3)",
            "a.length = 0",
            "a.shift()",
            "a[1] = 7",
            "a = null",
            "a = [7,8,9]",
        ] {
            let mut datamodel = new_datamodel();
            datamodel.set("r", Data::String("".to_string()), true);
            datamodel.execute(&str_to_source("var a = [1,2]")).unwrap();
            let script = format!("r += item; if (index === 0) {{ {} }}", script);
            assert!(for_each(&mut datamodel, "a", script.as_str()), "{}", script);
            assert_eq!(
                datamodel.execute_condition(&str_to_source("r === '12'")),
                Ok(true),
                "{}",
                script
            );
        }
    }

    #[test]
    fn foreach_can_be_nested_and_stopped() {
        let mut datamodel = new_datamodel();
        datamodel.set("r", Data::String("".to_string()), true);
        datamodel
            .execute(&str_to_source("var a = ['x','y']"))
            .unwrap();
        assert!(
            datamodel.execute_for_each(&str_to_source("a"), "outer", "", &mut |datamodel| {
                datamodel.execute_for_each(&str_to_source("a"), "inner", "", &mut |datamodel| {
                    datamodel
                        .execute(&str_to_source("r += outer + inner + ' '"))
                        .is_ok()
                })
            })
        );
        assert_conditions(&mut datamodel, &["r === 'xx xy yx yy '"]);

        let mut count = 0;
        assert!(
            !datamodel.execute_for_each(&str_to_source("a"), "item", "", &mut |_| {
                count += 1;
                false
            })
        );
        assert_eq!(count, 1);

        // A value that can't be read
        let array = "Object.defineProperty([1], 0, {get() { throw 'failed'; }})";
        assert!(!for_each(&mut datamodel, array, "r = ''"));
        let mut guard = datamodel.global_data.lock().unwrap();
        assert_eq!(guard.internalQueue.dequeue().name, "error.execution");
        assert!(guard.internalQueue.isEmpty());
    }

    /// Runs a session in state "main" with the given data elements and content. The session has to
    /// reach state "pass".
    fn assert_passes(data: &str, content: &str) {
        for strict in [false, true] {
            let fsm = scxml_reader::parse_from_xml(format!(
                "<scxml initial='main' datamodel='ecmascript'><datamodel>{}</datamodel>\
                 <state id='main'>{}<transition event='*' target='fail'/></state>\
                 <final id='pass'/><final id='fail'/></scxml>",
                data, content
            ))
            .unwrap();
            let mut options = HashMap::new();
            if strict {
                options.insert(ECMA_STRICT_OPTION, "".to_string());
            }
            assert!(
                run_test_manual(
                    content,
                    &options,
                    fsm,
                    &Vec::new(),
                    #[cfg(feature = "Trace")]
                    TraceMode::NONE,
                    5000,
                    &vec!["pass".to_string()],
                ),
                "{} {}",
                data,
                content
            );
        }
    }

    /// W3C: The Processor must accept any ECMAScript expression as a value expression.
    #[test]
    fn data_supports_all_expressions() {
        for (expression, condition) in [
            ("function(a) {return a + 1;}", "x(2) === 3"),
            ("(a) => a + 1", "x(2) === 3"),
            ("{k:1}", "x.k === 1"),
            ("{k:1, l:{m:[2]}}", "x.k === 1 &amp;&amp; x.l.m[0] === 2"),
            ("{}", "typeof x === \"object\""),
            ("[1,2]", "x.length === 2"),
            ("1, 2", "x === 2"),
            ("5 // comment", "x === 5"),
            // Worked before, but are statements
            ("5;", "x === 5"),
            ("var y = 4; y + 1", "x === 5"),
        ] {
            assert_passes(
                &format!("<data id='x' expr='{}'/>", expression),
                &format!("<transition cond='{}' target='pass'/>", condition),
            );
        }
        // JSON as content
        assert_passes(
            "<data id='x'>{ \"k\" : 1, \"l\" : [2] }</data>",
            "<transition cond='x.k === 1 &amp;&amp; x.l[0] === 2' target='pass'/>",
        );
        // Illegal values are still undefined and raise the error.
        for expression in ["1 +", "nope", "{k:}", "function("] {
            assert_passes(
                &format!("<data id='x' expr='{}'/>", expression),
                "<transition event='error.execution' cond='x === undefined' target='pass'/>",
            );
        }
    }

    /// W3C: The content of data is JSON or a space-normalized string.
    #[test]
    fn text_of_data_is_converted() {
        for (text, condition) in [
            ("this  is \n a text", "x === \"this is a text\""),
            ("main", "x === \"main\""),
            ("5 +  ", "x === \"5 +\""),
            ("{k:  }", "x === \"{k: }\""),
            ("a &lt;  b", "x === \"a &lt; b\""),
            ("return  5;", "x === \"return 5;\""),
            ("{ \"k\" : 1 }", "x.k === 1"),
            ("[1, 2, 3]", "x instanceof Array &amp;&amp; x[2] === 3"),
            ("\"a  b\"", "x === \"a  b\""),
            ("123", "x === 123"),
            ("null", "x === null"),
            // XML is not supported and not modified.
            ("<a>b  c</a>", "x === \"&lt;a>b  c&lt;/a>\""),
            // JavaScript literals are not JSON, but were always supported.
            ("['a', 'b']", "x[1] === \"b\""),
            ("{k:1}", "x.k === 1"),
            ("'a  b'", "x === \"a  b\""),
            ("function(a) {return a + 1;}", "x(2) === 3"),
        ] {
            // An error would be the first event.
            assert_passes(
                &format!("<data id='x'>{}</data>", text),
                &format!(
                    "<onentry><raise event='e'/></onentry>
                     <transition event='e' cond='{}' target='pass'/>",
                    condition
                ),
            );
        }
    }

    #[test]
    fn value_expressions_can_be_objects() {
        for content in [
            "<onentry><send event='e'><param name='p' expr='{k:1}'/></send></onentry>
             <transition event='e' cond='_event.data.p.k === 1' target='pass'/>",
            "<onentry><send event='e'><content expr='{k:1}'/></send></onentry>
             <transition event='e' cond='_event.data.k === 1' target='pass'/>",
            "<onentry><log expr='{k:1, l:2}'/><raise event='e'/></onentry>
             <transition event='e' target='pass'/>",
        ] {
            assert_passes("", content);
        }
    }

    /// Functions and objects that contain itself can't be converted to Data.
    #[test]
    fn functions_and_cyclic_objects_can_be_used() {
        for script in [
            "f = function(a) {return a + 1;}",
            "f = function(a) {return a + 1;}; f",
            "f = (a) => a + 1",
            "f = (a) => a + 1; o = {f:f, k:1}",
            "f = (a) => a + 1; o = {k:1}; o.me = o",
            "f = (a) => a + 1; o = [1]; o.push(o); o",
            "f = class { constructor() {} }; f = (a) => a + 1; class C {}; C",
        ] {
            assert_passes(
                "<data id='f'/><data id='o'/>",
                &format!(
                    "<onentry><script>{}</script><log expr='f'/><log expr='o'/>
                       <raise event='e'/></onentry>
                     <transition event='e' cond='f(1) === 2' target='pass'/>",
                    script
                ),
            );
        }

        let mut datamodel = new_datamodel();
        for (script, expected) in [
            // The same object twice is no cycle.
            ("var s = {k:1}; [s, s]", "[{'k':1},{'k':1}]"),
            ("var c = {}; c.me = c; [1, c, 2]", "[1,{},2]"),
            ("var a = [1]; a.push(a, 2); a", "[1,null,2]"),
        ] {
            let result = datamodel.execute(&str_to_source(script)).unwrap();
            assert_eq!(result.lock().unwrap().to_string(), expected, "{}", script);
        }
    }

    /// JavaScript strings can contain one half of a surrogate pair, Rust strings can't.
    #[test]
    fn incomplete_characters_are_replaced() {
        let mut datamodel = new_datamodel();
        for (expression, expected) in [
            ("'\u{1F600} text'", "\u{1F600} text"),
            ("'\u{1F600} text'.charAt(0)", "\u{FFFD}"),
            ("'a \u{1F600}'.substring(0, 3)", "a \u{FFFD}"),
            ("['\u{1F600}'.charAt(1)]", "[\u{FFFD}]"),
            ("({['\u{1F600}'.charAt(0)]: 1})", "{'\u{FFFD}':1}"),
        ] {
            let result = datamodel.execute_expression(&str_to_source(expression));
            assert_eq!(result.unwrap().lock().unwrap().to_string(), expected);
        }
        assert_passes(
            "<data id='t' expr='\"\u{1F600}\".charAt(0)'/>",
            "<onentry>
               <log expr='t'/>
               <script>log(t)</script>
               <if cond='In(t)'><raise event='fail'/></if>
               <send event='e'><param name='p' expr='t'/></send>
             </onentry>
             <transition event='e' cond='_event.data.p === \"\u{FFFD}\"' target='pass'/>",
        );
    }

    /// Values that throw an error if they are read.
    #[test]
    fn unreadable_values_raise_an_error() {
        let data = "<data id='a' expr='[1]'/><data id='o' expr='{k:1}'/><data id='n'/>";
        let init = "<script>
              var getter = {enumerable: true, get: function() { throw new Error('failed'); }};
              n = [{o: Object.defineProperty(o, 'k', getter)}];
              Object.defineProperty(a, 0, getter);
            </script>";
        for value in ["a", "o", "n"] {
            for content in [
                format!("<log expr='{}'/>", value),
                format!("<send event='x'><param name='p' expr='{}'/></send>", value),
                format!("<send event='x' namelist='{}'/>", value),
                format!("<send event='x'><content expr='{}'/></send>", value),
            ] {
                // The script is executed without error, even if the result is not readable.
                assert_passes(
                    data,
                    &format!(
                        "<onentry>{}<script>{}</script><raise event='e'/></onentry>
                         <transition event='e' target='s1'/>
                         </state><state id='s1'><onentry>{}</onentry>
                         <transition event='error.execution' target='pass'/>",
                        init, value, content
                    ),
                );
            }
        }
    }

    /// W3C: Content is JSON or a space-normalized string.
    #[test]
    fn text_of_content_is_converted() {
        for (text, condition) in [
            (
                "{ \"productName\" : \"bar\", \"size\" : 27 }",
                "_event.data.productName === \"bar\" &amp;&amp; _event.data.size === 27",
            ),
            (
                "[1, \"a  b\", true, null, {\"k\":-1.5}]",
                "JSON.stringify(_event.data) === \"[1,\\\"a  b\\\",true,null,{\\\"k\\\":-1.5}]\"",
            ),
            ("[9007199254740993]", "typeof _event.data[0] === \"number\""),
            ("\"a  b\"", "_event.data === \"a  b\""),
            ("true", "_event.data === true"),
            ("123", "_event.data === 123"),
            (
                "\nthis is  a \t\n string\n",
                "_event.data === \"this is a string\"",
            ),
            // No JSON, must not be executed.
            ("main", "_event.data === \"main\""),
            ("x = 5", "_event.data === \"x = 5\" &amp;&amp; x === 1"),
            ("{k:  1}", "_event.data === \"{k: 1}\""),
            ("a\u{a0} b", "_event.data === \"a\u{a0} b\""),
            // XML is not supported and not modified.
            ("<a>b  c</a>", "_event.data === \"&lt;a>b  c&lt;/a>\""),
        ] {
            for target in ["", " target='#_internal'", " type='scxml'"] {
                assert_passes(
                    "<data id='x' expr='1'/>",
                    &format!(
                        "<onentry><send event='e'{}><content>{}</content></send></onentry>
                         <transition event='e' cond='{}' target='pass'/>",
                        target, text, condition
                    ),
                );
            }
            assert_passes(
                "<data id='x' expr='1'/>",
                &format!(
                    "<initial><transition target='s1'/></initial>
                     <final id='s1'><donedata><content>{}</content></donedata></final>
                     <transition event='done.state.main' cond='{}' target='pass'/>",
                    text, condition
                ),
            );
        }
    }

    /// The result of an expression is already a value.
    #[test]
    fn result_of_content_expression_is_not_converted() {
        for value in ["\"a  b\"", "\"123\"", "\"{}\"", "\" true \""] {
            assert_passes(
                "",
                &format!(
                    "<onentry><send event='e'><content expr='{}'/></send></onentry>
                     <transition event='e' cond='_event.data === {}' target='pass'/>",
                    value, value
                ),
            );
        }
    }

    /// Values passed by "namelist" or "param" replace the initial values of the invoked session.
    #[test]
    fn values_are_passed_to_invoked_session() {
        let fsm = scxml_reader::parse_from_xml(
            r##"<scxml initial='main' datamodel='ecmascript'>
              <datamodel><data id='n' expr='1'/><data id='s' expr='"text"'/></datamodel>
              <state id='main'>
                <invoke type='scxml' namelist='n s'>
                  <param name='b' expr='true'/>
                  <param name='j' expr='"[1]"'/>
                  <param name='z' expr='null'/>
                  <param name='a' expr='[2,3]'/>
                  <param name='o' expr='({k:1})'/>
                  <content>
                    <scxml initial='check' datamodel='ecmascript'>
                      <datamodel>
                        <data id='n' expr='0'/><data id='s'/><data id='b' expr='false'/>
                        <data id='z' expr='0'/><data id='a'/><data id='o'/>
                        <data id='unchanged' expr='5'/><data id='j'>text</data>
                      </datamodel>
                      <state id='check'>
                        <transition target='end' cond='[n === 1, s === "text", b === true,
                             z === null, a[1] === 3, o.k === 1, unchanged === 5,
                             j === "[1]"].every(Boolean)'>
                          <send target='#_parent' event='success'>
                            <param name='o' expr='o'/>
                          </send>
                        </transition>
                        <transition target='end'>
                          <send target='#_parent' event='failure'/>
                        </transition>
                      </state>
                      <final id='end'/>
                    </scxml>
                  </content>
                </invoke>
                <transition event='success' cond='_event.data.o.k === 1' target='pass'/>
                <transition event='*' target='fail'/>
              </state>
              <final id='pass'/>
              <final id='fail'/>
            </scxml>"##
                .to_string(),
        )
        .unwrap();

        assert!(run_test_manual(
            "values_are_passed_to_invoked_session",
            &HashMap::new(),
            fsm,
            &Vec::new(),
            #[cfg(feature = "Trace")]
            TraceMode::STATES,
            5000,
            &vec!["pass".to_string()],
        ));
    }
}
