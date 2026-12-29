//! ECMAScript datamodel that executes the scripts by the JavaScript engine of the browser.\
//! Has the same behaviour as the "ECMAScriptDatamodel" of ruFsm, but doesn't need an own engine.

use std::any::Any;
use std::collections::HashMap;
use std::ops::Deref;

use js_sys::{Array, BigInt, Function, JsString, Object, Reflect};
use log::{error, info};
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;

use rufsm::datamodel::{
    create_data_arc, str_to_source, Data, DataArc, Datamodel, DatamodelFactory, GlobalDataArc,
};
use rufsm::fsm::{CommonContent, Event, ExecutableContentId, Fsm, StateId};

/// The largest integer that a JavaScript number can represent safely.
const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;

const STRICT_OPTION: &str = "ecma:strict";

pub struct BrowserScriptFactory {}

impl DatamodelFactory for BrowserScriptFactory {
    fn create(
        &mut self,
        global_data: GlobalDataArc,
        options: &HashMap<String, String>,
    ) -> Box<dyn Datamodel> {
        let scope = Function::new_no_args(include_str!("scope.js"))
            .call0(&JsValue::NULL)
            .expect("The page has to allow \"eval\"");
        let datamodel = BrowserScriptDatamodel {
            global_data,
            scope,
            functions: HashMap::new(),
            closures: Vec::new(),
        };
        if options.contains_key(STRICT_OPTION) {
            datamodel.call_safe("setStrict", &[]);
        }
        // W3C: _event must not be bound until the first event is processed.
        datamodel.call_safe("setEvent", &[JsValue::UNDEFINED]);
        Box::new(datamodel)
    }
}

pub struct BrowserScriptDatamodel {
    global_data: GlobalDataArc,
    /// The object that is returned by "scope.js".
    scope: JsValue,
    /// The functions of the scope that were already used.
    functions: HashMap<&'static str, Function>,
    /// Functions that are used by the scripts.
    closures: Vec<Box<dyn Any>>,
}

/// Get the message of an exception.
fn to_message(value: &JsValue) -> String {
    let global = js_sys::global();
    Reflect::get(&global, &"String".into())
        .and_then(|string| {
            string
                .unchecked_into::<Function>()
                .call1(&JsValue::NULL, value)
        })
        .ok()
        .and_then(|text| text.dyn_into::<JsString>().ok())
        .map_or_else(|| "Unknown error".to_string(), String::from)
}

fn new_object<'a>(members: impl IntoIterator<Item = (&'a str, JsValue)>) -> JsValue {
    let object = Object::new();
    for (name, value) in members {
        // In contrast to "set" this also works for "__proto__".
        let descriptor = Object::new();
        for (key, value) in [
            ("value", value),
            ("writable", JsValue::TRUE),
            ("enumerable", JsValue::TRUE),
            ("configurable", JsValue::TRUE),
        ] {
            let _ = Reflect::set(&descriptor, &key.into(), &value);
        }
        let _ = Reflect::define_property(&object, &name.into(), &descriptor);
    }
    object.into()
}

pub fn data_to_js(data: &Data) -> JsValue {
    match data {
        Data::None() => JsValue::UNDEFINED,
        Data::Null() | Data::Error(_) => JsValue::NULL,
        Data::Integer(v) if v.unsigned_abs() <= MAX_SAFE_INTEGER => JsValue::from_f64(*v as f64),
        Data::Integer(v) => BigInt::from(*v).into(),
        Data::Double(v) => JsValue::from_f64(*v),
        Data::Boolean(v) => JsValue::from_bool(*v),
        Data::String(v) => JsValue::from_str(v),
        Data::Source(source) => JsValue::from_str(&source.source),
        Data::Array(items) => items
            .iter()
            .map(|item| data_to_js(&item.lock().unwrap()))
            .collect::<Array>()
            .into(),
        Data::Map(members) => new_object(
            members
                .iter()
                .map(|(name, value)| (name.as_str(), data_to_js(&value.lock().unwrap()))),
        ),
    }
}

/// Converts a value. Functions have no matching type and are converted to Data::None.\
/// Returns an error if a getter throws one.
pub fn js_to_data(value: &JsValue) -> Result<Data, JsValue> {
    Ok(convert_to_data(value, &mut Vec::new())?.unwrap_or(Data::None()))
}

/// Returns None for an object that contains itself, it can't be converted.\
/// parents - All objects that are currently converted.
fn convert_to_data(value: &JsValue, parents: &mut Vec<JsValue>) -> Result<Option<Data>, JsValue> {
    if let Some(number) = value.as_f64() {
        return Ok(Some(Data::Double(number)));
    }
    if let Some(text) = value.as_string() {
        return Ok(Some(Data::String(text)));
    }
    if let Some(value) = value.as_bool() {
        return Ok(Some(Data::Boolean(value)));
    }
    if value.is_null() {
        return Ok(Some(Data::Null()));
    }
    if value.is_undefined() || value.is_function() {
        return Ok(Some(Data::None()));
    }
    if value.is_symbol() {
        return Ok(Some(Data::String(to_message(value))));
    }
    if value.is_bigint() {
        return Ok(Some(
            i64::try_from(value.clone()).map_or(Data::None(), Data::Integer),
        ));
    }
    if parents.contains(value) {
        return Ok(None);
    }
    parents.push(value.clone());
    let data = if let Some(array) = value.dyn_ref::<Array>() {
        let mut items = Vec::with_capacity(array.length() as usize);
        for index in 0..array.length() {
            let item = convert_to_data(&Reflect::get_u32(value, index)?, parents)?;
            // Keep the index of the other elements if one can't be converted.
            items.push(create_data_arc(item.unwrap_or(Data::Null())));
        }
        Data::Array(items)
    } else {
        let mut members = HashMap::new();
        for key in Reflect::own_keys(value)? {
            let Some(name) = key.as_string() else {
                continue;
            };
            if let Some(data) = convert_to_data(&Reflect::get(value, &key)?, parents)? {
                members.insert(name, create_data_arc(data));
            }
        }
        Data::Map(members)
    };
    parents.pop();
    Ok(Some(data))
}

impl BrowserScriptDatamodel {
    fn get_function(&self, name: &'static str) -> Result<Function, JsValue> {
        match self.functions.get(name) {
            Some(function) => Ok(function.clone()),
            None => Reflect::get(&self.scope, &name.into())?.dyn_into(),
        }
    }

    /// Calls a function of "scope.js".
    fn call(&mut self, name: &'static str, args: &[JsValue]) -> Result<JsValue, JsValue> {
        let function = self.get_function(name)?;
        let result = match args {
            [a] => function.call1(&self.scope, a),
            [a, b] => function.call2(&self.scope, a, b),
            _ => function.apply(&self.scope, &args.iter().cloned().collect::<Array>()),
        };
        self.functions.entry(name).or_insert(function);
        result
    }

    /// For functions that throw no exceptions.
    fn call_safe(&self, name: &'static str, args: &[JsValue]) {
        let result = self
            .get_function(name)
            .and_then(|function| function.apply(&self.scope, &args.iter().cloned().collect()));
        if let Err(err) = result {
            error!("{} failed: {}", name, to_message(&err));
        }
    }

    fn raise_error(&mut self, message: &str) {
        error!("{}", message);
        self.internal_error_execution();
    }

    fn to_result(
        &self,
        script: &Data,
        result: Result<JsValue, JsValue>,
    ) -> Result<DataArc, String> {
        let data = result.and_then(|value| {
            if value.is_undefined() {
                Ok(Data::Null())
            } else {
                js_to_data(&value)
            }
        });
        match data {
            Ok(data) => Ok(create_data_arc(data)),
            Err(err) => {
                let message = format!("Script Error: {} => {}", script, to_message(&err));
                error!("{}", message);
                Err(message)
            }
        }
    }

    /// Sets a variable. If this isn't possible, "error.execution" is raised and false returned.
    fn set_variable(&mut self, name: &str, value: JsValue) -> bool {
        match self.call("set", &[name.into(), value]) {
            Ok(_) => true,
            Err(err) => {
                self.raise_error(&format!("Can't set '{}': {}", name, to_message(&err)));
                false
            }
        }
    }

    fn assign_internal(&mut self, location: &str, source: &str, is_declaration: bool) -> bool {
        let args = [location.into(), source.into(), is_declaration.into()];
        match self.call("assign", &args) {
            Ok(_) => true,
            Err(err) => {
                let message = to_message(&err);
                self.raise_error(&format!(
                    "Could not assign {}={}: {}",
                    location, source, message
                ));
                false
            }
        }
    }

    fn create_setter(&mut self, location: &str) -> Result<Function, JsValue> {
        self.call("createSetter", &[location.into()])?.dyn_into()
    }

    fn add_function(
        &mut self,
        name: &str,
        function: impl Fn(Array) -> Result<JsValue, JsValue> + 'static,
    ) {
        let closure = Closure::<dyn Fn(Array) -> Result<JsValue, JsValue>>::new(function);
        self.call_safe("addFunction", &[name.into(), closure.as_ref().clone()]);
        self.closures.push(Box::new(closure));
    }

    fn event_text_to_js(&mut self, text: &str) -> JsValue {
        self.call("convertEventText", &[text.into()])
            .unwrap_or_else(|_| text.into())
    }
}

impl Datamodel for BrowserScriptDatamodel {
    fn global(&mut self) -> &mut GlobalDataArc {
        &mut self.global_data
    }

    fn global_s(&self) -> &GlobalDataArc {
        &self.global_data
    }

    fn get_name(&self) -> &str {
        "ECMAScript"
    }

    fn add_functions(&mut self, fsm: &mut Fsm) {
        let actions: Vec<String> = {
            let global = self.global_data.lock().unwrap();
            let actions = global.actions.lock();
            actions.keys().cloned().collect()
        };
        for name in actions {
            let global = self.global_data.clone();
            let action = name.clone();
            self.add_function(&name, move |args| {
                let args: Result<Vec<Data>, JsValue> =
                    args.iter().map(|arg| js_to_data(&arg)).collect();
                let global = global.lock().unwrap();
                let result = global.actions.execute(&action, &args?, &global);
                result
                    .map(|data| data_to_js(&data))
                    .map_err(|message| js_sys::Error::new(&message).into())
            });
        }

        let states: HashMap<String, StateId> = fsm
            .states
            .iter()
            .map(|state| (state.name.clone(), state.id))
            .collect();
        let global = self.global_data.clone();
        self.add_function("In", move |args| {
            let state = states.get(&to_message(&args.get(0)));
            let is_active = |id: &StateId| global.lock().unwrap().configuration.isMember(id);
            Ok(state.is_some_and(is_active).into())
        });
        self.add_function("log", |args| {
            let text: String = args.iter().map(|arg| to_message(&arg)).collect();
            info!("{}", text);
            Ok(JsValue::NULL)
        });
    }

    fn set_ioprocessors(&mut self) {
        let locations = {
            let global = self.global_data.lock().unwrap();
            new_object(global.io_processors.iter().map(|(name, processor)| {
                let location = processor.lock().unwrap().get_location(global.session_id);
                (name.as_str(), location.into())
            }))
        };
        self.call_safe("setProcessors", &[locations]);
    }

    fn set_from_state_data(&mut self, data: &HashMap<String, DataArc>, set_data: bool) {
        for (name, value) in data {
            if !set_data {
                // If this fails, the error is raised later with the value.
                let _ = self.call("set", &[name.into(), JsValue::UNDEFINED]);
                continue;
            }
            let value = value.lock().unwrap();
            let js_value = match value.deref() {
                Data::Source(source) if source.is_empty() => Ok(JsValue::NULL),
                Data::Source(source) => {
                    let name = if source.is_text {
                        "convertDataText"
                    } else {
                        "evaluate"
                    };
                    self.call(name, &[value.as_script().into()])
                }
                data => Ok(data_to_js(data)),
            };
            // W3C: If the value is not legal, the Processor must raise "error.execution" and create
            // an empty data element.
            let js_value = js_value.unwrap_or_else(|err| {
                let message = to_message(&err);
                self.raise_error(&format!("Error on Initialize '{}': {}", name, message));
                JsValue::UNDEFINED
            });
            self.set_variable(name, js_value);
        }
    }

    fn initialize_read_only_arc(&mut self, name: &str, value: DataArc) {
        let value = data_to_js(&value.lock().unwrap());
        self.call_safe("setSystem", &[name.into(), value]);
    }

    fn set_arc(&mut self, name: &str, data: DataArc, allow_undefined: bool) {
        let value = data_to_js(&data.lock().unwrap());
        if !self.set_variable(name, value) {
            return;
        }
        let mut global = self.global_data.lock().unwrap();
        if allow_undefined {
            global.data.set_undefined_arc(name.to_string(), data);
        } else {
            global.data.set_arc(name.to_string(), data);
        }
    }

    fn set_by_location(&mut self, location: &str, data: Data) -> Result<(), String> {
        self.create_setter(location)
            .and_then(|setter| setter.call1(&JsValue::UNDEFINED, &data_to_js(&data)))
            .map(|_| ())
            .map_err(|err| to_message(&err))
    }

    fn set_event(&mut self, event: &Event) {
        let data = match (&event.param_values, &event.content) {
            (Some(params), _) => new_object(
                params
                    .iter()
                    .map(|p| (p.name.as_str(), data_to_js(&p.value))),
            ),
            (None, None) => JsValue::UNDEFINED,
            (None, Some(Data::String(text))) if event.content_is_text => {
                self.event_text_to_js(text)
            }
            (None, Some(content)) => data_to_js(content),
        };
        let optional = |text: &Option<String>| text.as_ref().map_or(JsValue::UNDEFINED, Into::into);
        let event = new_object([
            ("name", (&event.name).into()),
            ("type", event.etype.name().into()),
            ("sendid", optional(&event.sendid)),
            ("origin", optional(&event.origin)),
            ("origintype", optional(&event.origin_type)),
            ("invokeid", optional(&event.invoke_id)),
            ("data", data),
        ]);
        if let Err(err) = self.call("setEvent", &[event]) {
            error!("Can't set the event: {}", to_message(&err));
        }
    }

    fn assign(&mut self, left_expr: &Data, right_expr: &Data) -> bool {
        self.assign_internal(&left_expr.as_script(), &right_expr.as_script(), false)
    }

    fn get_by_location(&mut self, location: &str) -> Result<DataArc, String> {
        let result = self.execute_expression(&str_to_source(location));
        if result.is_err() {
            self.internal_error_execution();
        }
        result
    }

    fn clear(&mut self) {}

    fn execute(&mut self, script: &Data) -> Result<DataArc, String> {
        let result = self.call("runScript", &[script.as_script().into()]);
        let was_executed = result.is_ok();
        match self.to_result(script, result) {
            // The script itself was successful, only the result is not readable.
            Err(_) if was_executed => Ok(create_data_arc(Data::Null())),
            result => result,
        }
    }

    fn execute_expression(&mut self, expression: &Data) -> Result<DataArc, String> {
        let result = self.call("evaluate", &[expression.as_script().into()]);
        self.to_result(expression, result)
    }

    fn evaluate_event_content(&mut self, content: &Option<CommonContent>) -> Option<DataArc> {
        let value = self.evaluate_content(content)?;
        // The result of an expression is already a value and not converted.
        if content.as_ref().is_some_and(|c| c.content_expr.is_none()) {
            let mut guard = value.lock().unwrap();
            if let Data::String(text) = guard.deref() {
                let converted = js_to_data(&self.event_text_to_js(text));
                *guard = converted.unwrap_or(Data::Null());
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
        let items = match self.call("getItems", &[array_expression.as_script().into()]) {
            Ok(items) => Array::from(&items),
            Err(err) => {
                let message = to_message(&err);
                self.raise_error(&format!("ForEach: Illegal array: {}", message));
                return false;
            }
        };
        // Creates the item variable. Raises the error if the name is illegal.
        if !self.assign_internal(item_name, "null", true) {
            return false;
        }
        let setter = self.create_setter(item_name).ok();
        for (position, item) in items.iter().enumerate() {
            let is_set = setter
                .as_ref()
                .is_some_and(|setter| setter.call1(&JsValue::UNDEFINED, &item).is_ok());
            if !is_set {
                self.raise_error(&format!("ForEach: Can't set '{}'", item_name));
                return false;
            }
            if !index.is_empty() && !self.set_variable(index, JsValue::from_f64(position as f64)) {
                return false;
            }
            if !execute_body(self) {
                return false;
            }
        }
        true
    }

    fn execute_condition(&mut self, script: &Data) -> Result<bool, String> {
        match self.call("isTrue", &[script.as_script().into()]) {
            Ok(value) => Ok(value.is_truthy()),
            Err(err) => {
                let message = format!("Script Error: {} => {}", script, to_message(&err));
                error!("{}", message);
                Err(message)
            }
        }
    }

    fn executeContent(&mut self, fsm: &Fsm, content_id: ExecutableContentId) -> bool {
        let content = fsm.executableContent.get((content_id - 1) as usize);
        content
            .unwrap()
            .iter()
            .all(|element| element.execute(self, fsm))
    }
}
