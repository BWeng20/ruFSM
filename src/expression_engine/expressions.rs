//! Implementation of logic behind the expression language.

use std::collections::HashMap;
use std::fmt::Debug;
use std::ops::{Deref, DerefMut};
use std::rc::Rc;

#[cfg(feature = "Debug")]
use crate::common::debug;
use crate::datamodel::{
    create_data_arc, data_to_string, integer_overflow, numeric_to_integer, operation_and,
    operation_divide, operation_equal, operation_greater, operation_greater_equal, operation_less,
    operation_less_equal, operation_minus, operation_modulus, operation_multiply,
    operation_not_equal, operation_or, operation_plus, Data, DataArc, GlobalDataLock, ToAny,
};
use crate::expression_engine::lexer::Operator;

pub type ExpressionResult = Result<DataArc, String>;

pub trait Expression: ToAny + Debug {
    fn execute(&self, context: &mut GlobalDataLock, allow_undefined: bool) -> ExpressionResult;
    fn is_assignable(&self) -> bool;
    fn get_copy(&self) -> Box<dyn Expression>;
}

/// Expressions are not modified by the execution, so they can be shared.
impl Expression for Rc<dyn Expression> {
    fn execute(&self, context: &mut GlobalDataLock, allow_undefined: bool) -> ExpressionResult {
        self.as_ref().execute(context, allow_undefined)
    }

    fn is_assignable(&self) -> bool {
        self.as_ref().is_assignable()
    }

    fn get_copy(&self) -> Box<dyn Expression> {
        self.as_ref().get_copy()
    }
}

pub fn get_expression_as<T: 'static>(ec: &dyn Expression) -> Option<&T> {
    let va = ec.as_any();
    va.downcast_ref::<T>()
}

/// Get the data to process it.\
/// Read-only data is copied completely, as the elements can become part of a writable result.
fn take_data(value: DataArc) -> Data {
    let value = if value.is_readonly() {
        value.deep_copy()
    } else {
        value
    };
    let data = value.lock().unwrap().clone();
    data
}

/// Executes a part of an expression. Errors must not become part of the result.
fn execute_part(
    expression: &dyn Expression,
    context: &mut GlobalDataLock,
    allow_undefined: bool,
) -> ExpressionResult {
    let result = expression.execute(context, allow_undefined)?;
    if let Data::Error(err) = result.lock().unwrap().deref() {
        return Err(err.clone());
    }
    Ok(result)
}

/// Get a complete copy of the data to store it.
fn copy_data(value: &DataArc) -> Data {
    let copy = value.deep_copy();
    let data = copy.lock().unwrap().clone();
    data
}

#[derive(Debug)]
pub struct ExpressionArray {
    pub array: Vec<Box<dyn Expression>>,
}

impl ExpressionArray {
    pub fn new(array: Vec<Box<dyn Expression>>) -> ExpressionArray {
        ExpressionArray { array }
    }
}

impl Expression for ExpressionArray {
    fn execute(&self, context: &mut GlobalDataLock, allow_undefined: bool) -> ExpressionResult {
        let mut v = Vec::with_capacity(self.array.len());
        for item in &self.array {
            v.push(execute_part(item.deref(), context, allow_undefined)?);
        }
        Ok(create_data_arc(Data::Array(v)))
    }

    fn is_assignable(&self) -> bool {
        false
    }

    fn get_copy(&self) -> Box<dyn Expression> {
        let mut ac = Vec::with_capacity(self.array.len());
        for e in &self.array {
            ac.push(e.get_copy())
        }
        Box::new(ExpressionArray::new(ac))
    }
}

/// Expression that represents a map or object like structure.
/// Keys and Values are expressions.
#[derive(Debug)]
pub struct ExpressionMap {
    pub map: Vec<(Box<dyn Expression>, Box<dyn Expression>)>,
}

impl ExpressionMap {
    pub fn new(map: Vec<(Box<dyn Expression>, Box<dyn Expression>)>) -> ExpressionMap {
        ExpressionMap { map }
    }
}

impl Expression for ExpressionMap {
    fn execute(&self, context: &mut GlobalDataLock, allow_undefined: bool) -> ExpressionResult {
        let mut v = HashMap::with_capacity(self.map.len());
        for (key, item) in &self.map {
            let key_val = execute_part(key.deref(), context, allow_undefined)?;
            let val = execute_part(item.deref(), context, allow_undefined)?;
            v.insert(key_val.to_string(), val);
        }
        Ok(create_data_arc(Data::Map(v)))
    }

    fn is_assignable(&self) -> bool {
        false
    }

    fn get_copy(&self) -> Box<dyn Expression> {
        let mut mc = Vec::with_capacity(self.map.len());
        for (key, val) in &self.map {
            mc.push((key.get_copy(), val.get_copy()));
        }
        Box::new(ExpressionMap::new(mc))
    }
}

#[derive(Debug)]
pub struct ExpressionMethod {
    pub arguments: Vec<Box<dyn Expression>>,
    pub method: String,
}

impl ExpressionMethod {
    pub fn new(method: &str, arguments: Vec<Box<dyn Expression>>) -> ExpressionMethod {
        ExpressionMethod {
            arguments,
            method: method.to_string(),
        }
    }

    pub fn execute_with_arguments(
        &self,
        arguments: &[Data],
        context: &mut GlobalDataLock,
    ) -> ExpressionResult {
        match context.execute_action(self.method.as_str(), arguments) {
            Ok(rdata) => Ok(create_data_arc(rdata)),
            Err(err) => Err(err),
        }
    }

    fn eval_arguments(
        &self,
        v: &mut Vec<Data>,
        context: &mut GlobalDataLock,
    ) -> Result<(), String> {
        for arg in &self.arguments {
            v.push(match arg.execute(context, false) {
                Ok(data_arc) => take_data(data_arc),
                Err(err) => Data::Error(err),
            });
        }
        Ok(())
    }

    pub fn get_copy(&self) -> Box<ExpressionMethod> {
        let mut av = Vec::with_capacity(self.arguments.len());
        for a in &self.arguments {
            av.push(a.get_copy());
        }
        Box::new(ExpressionMethod::new(self.method.as_str(), av))
    }
}

impl Expression for ExpressionMethod {
    fn execute(&self, context: &mut GlobalDataLock, _: bool) -> ExpressionResult {
        let mut v = Vec::with_capacity(self.arguments.len());
        self.eval_arguments(&mut v, context)?;
        self.execute_with_arguments(v.as_slice(), context)
    }

    fn is_assignable(&self) -> bool {
        false
    }

    fn get_copy(&self) -> Box<dyn Expression> {
        self.get_copy()
    }
}

#[derive(Debug)]
pub struct ExpressionConstant {
    pub data: Data,
}

impl ExpressionConstant {
    pub fn new(d: Data) -> ExpressionConstant {
        ExpressionConstant { data: d }
    }
}

impl Expression for ExpressionConstant {
    fn execute(&self, _context: &mut GlobalDataLock, _allow_undefined: bool) -> ExpressionResult {
        Ok(create_data_arc(self.data.clone()))
    }

    fn is_assignable(&self) -> bool {
        false
    }

    fn get_copy(&self) -> Box<dyn Expression> {
        Box::new(ExpressionConstant::new(self.data.clone()))
    }
}

#[derive(Debug)]
pub struct ExpressionVariable {
    pub name: String,
}

impl ExpressionVariable {
    pub fn new(name: &str) -> ExpressionVariable {
        ExpressionVariable {
            name: name.to_string(),
        }
    }
}

impl Expression for ExpressionVariable {
    fn execute(&self, context: &mut GlobalDataLock, allow_undefined: bool) -> ExpressionResult {
        match context.data.get(&self.name) {
            // A system variable without a value is not bound yet.
            Some(value)
                if !allow_undefined
                    && value.is_readonly()
                    && matches!(*value.lock().unwrap(), Data::None()) =>
            {
                Err(format!("Variable '{}' not found", self.name))
            }
            Some(value) => Ok(value.clone()),
            None => {
                if allow_undefined {
                    context.data.set_undefined(self.name.clone(), Data::None());
                    Ok(context.data.get(&self.name).unwrap())
                } else {
                    Err(format!("Variable '{}' not found", self.name))
                }
            }
        }
    }

    fn is_assignable(&self) -> bool {
        true
    }

    fn get_copy(&self) -> Box<dyn Expression> {
        Box::new(ExpressionVariable::new(self.name.as_str()))
    }
}

#[derive(Debug)]
pub struct ExpressionIndex {
    pub left: Box<dyn Expression>,
    pub index: Box<dyn Expression>,
}

impl ExpressionIndex {
    pub fn new(left: Box<dyn Expression>, index: Box<dyn Expression>) -> ExpressionIndex {
        ExpressionIndex { left, index }
    }
}

impl Expression for ExpressionIndex {
    fn execute(&self, context: &mut GlobalDataLock, allow_undefined: bool) -> ExpressionResult {
        let left_result = self.left.execute(context, allow_undefined);
        let index_result = self.index.execute(context, allow_undefined);
        match (left_result, index_result) {
            (Err(err), _) => Err(err),
            (_, Err(err)) => Err(err),
            (Ok(left_value), Ok(index_value)) => {
                // Both sides can be the same object, never lock both at once.
                let index_data = index_value.lock().unwrap().clone();
                let mut data_ref = left_value.lock().unwrap();
                let data = data_ref.deref_mut();
                match data {
                    Data::Integer(_)
                    | Data::Double(_)
                    | Data::String(_)
                    | Data::Boolean(_)
                    | Data::Source(_)
                    | Data::Null()
                    | Data::None() => Err(format!("Can't apply index on '{}'", data)),
                    Data::Map(m) => match data_to_string(&index_data) {
                        Ok(key) => match m.get(&key) {
                            None => {
                                if left_value.is_readonly() {
                                    Err(format!("Index '{}' not found in read-only data", key))
                                } else if allow_undefined {
                                    let data_arc = create_data_arc(Data::None());
                                    m.insert(key, data_arc.clone());
                                    Ok(data_arc)
                                } else {
                                    Err(format!("Index '{}' not found", key))
                                }
                            }
                            Some(member) => Ok(member.as_member_of(&left_value)),
                        },
                        Err(err) => Err(err),
                    },
                    Data::Array(m) => match numeric_to_integer(&index_data) {
                        Some(index) => match m.get(index as usize) {
                            None => Err(format!("Index not found: {} (len={})", index, m.len())),
                            Some(value) => Ok(value.as_member_of(&left_value)),
                        },
                        None => Err(format!("Illegal index type '{}'", index_data)),
                    },
                    Data::Error(err) => Err(err.clone()),
                }
            }
        }
    }

    fn is_assignable(&self) -> bool {
        true
    }

    fn get_copy(&self) -> Box<dyn Expression> {
        Box::new(ExpressionIndex::new(
            self.left.get_copy(),
            self.index.get_copy(),
        ))
    }
}

#[derive(Debug)]
pub struct ExpressionMemberAccess {
    pub left: Box<dyn Expression>,
    pub member_name: String,
}

impl ExpressionMemberAccess {
    pub fn new(left: Box<dyn Expression>, member_name: String) -> ExpressionMemberAccess {
        ExpressionMemberAccess { left, member_name }
    }
}

impl Expression for ExpressionMemberAccess {
    fn execute(&self, context: &mut GlobalDataLock, allow_undefined: bool) -> ExpressionResult {
        match self.left.execute(context, allow_undefined) {
            Err(err) => Err(err),
            Ok(val) => {
                let mut data_ref = val.lock().unwrap();
                let data = data_ref.deref_mut();
                match data {
                    Data::Integer(_)
                    | Data::Double(_)
                    | Data::String(_)
                    | Data::Boolean(_)
                    | Data::Array(_)
                    | Data::Source(_)
                    | Data::Null()
                    | Data::None() => Err(format!("Value '{}' has no members", data)),
                    Data::Map(m) => match m.get(&self.member_name) {
                        None => {
                            if val.is_readonly() {
                                Err(format!(
                                    "Member {} not found in read-only data",
                                    self.member_name
                                ))
                            } else if allow_undefined {
                                m.insert(self.member_name.clone(), create_data_arc(Data::None()));
                                Ok(m.get(&self.member_name).unwrap().clone())
                            } else {
                                Err(format!("Member {} not found", self.member_name))
                            }
                        }
                        Some(member) => Ok(member.as_member_of(&val)),
                    },
                    Data::Error(err) => Err(err.clone()),
                }
            }
        }
    }

    fn is_assignable(&self) -> bool {
        true
    }

    fn get_copy(&self) -> Box<dyn Expression> {
        Box::new(ExpressionMemberAccess::new(
            self.left.get_copy(),
            self.member_name.clone(),
        ))
    }
}

#[derive(Debug)]
pub struct ExpressionAssign {
    pub left: Box<dyn Expression>,
    pub right: Box<dyn Expression>,
}

impl ExpressionAssign {
    pub fn new(left: Box<dyn Expression>, right: Box<dyn Expression>) -> ExpressionAssign {
        ExpressionAssign { left, right }
    }
}

impl Expression for ExpressionAssign {
    fn execute(&self, context: &mut GlobalDataLock, allow_undefined: bool) -> ExpressionResult {
        if self.left.is_assignable() {
            let right_result = self.right.execute(context, false);
            let left_result = self.left.execute(context, allow_undefined);

            match left_result {
                Err(err) => Err(err),
                Ok(v) => match right_result {
                    Err(err) => Err(err),
                    Ok(right_arc) => {
                        // Both sides can be the same object, never lock both at once.
                        let right_data = copy_data(&right_arc);
                        match right_data {
                            Data::Integer(_)
                            | Data::Double(_)
                            | Data::String(_)
                            | Data::Boolean(_)
                            | Data::Array(_)
                            | Data::Map(_)
                            | Data::Null()
                            | Data::Source(_) => {
                                if v.is_readonly() {
                                    Err(format!("Can't set read-only {v}"))
                                } else {
                                    *v.lock().unwrap() = right_data;
                                    Ok(v)
                                }
                            }
                            Data::Error(_) | Data::None() => {
                                Err(format!("Can't assign from '{}'", right_data))
                            }
                        }
                    }
                },
            }
        } else {
            Err("Can't assign to that".to_string())
        }
    }

    fn is_assignable(&self) -> bool {
        false
    }

    fn get_copy(&self) -> Box<dyn Expression> {
        Box::new(ExpressionAssign::new(
            self.left.get_copy(),
            self.right.get_copy(),
        ))
    }
}

#[derive(Debug)]
pub struct ExpressionAssignUndefined {
    pub left: Box<dyn Expression>,
    pub right: Box<dyn Expression>,
}

impl ExpressionAssignUndefined {
    pub fn new(left: Box<dyn Expression>, right: Box<dyn Expression>) -> ExpressionAssignUndefined {
        ExpressionAssignUndefined { left, right }
    }
}

impl Expression for ExpressionAssignUndefined {
    fn execute(&self, context: &mut GlobalDataLock, allow_undefined: bool) -> ExpressionResult {
        if self.left.is_assignable() {
            // Copy before the left side is created, as it can be a new member of the right side.
            let right_data = match self.right.execute(context, allow_undefined) {
                Err(err) => {
                    return Err(err);
                }
                Ok(val) => copy_data(&val),
            };
            let left_result = self.left.execute(context, true);
            match left_result {
                Err(err) => Err(err),
                Ok(left_value) => {
                    if left_value.is_readonly() {
                        Err(format!("Can't set read-only {left_value}"))
                    } else {
                        *left_value.lock().unwrap() = right_data;
                        Ok(left_value)
                    }
                }
            }
        } else {
            Err(format!("Can't assign to {:?}", self.left))
        }
    }

    fn is_assignable(&self) -> bool {
        false
    }

    fn get_copy(&self) -> Box<dyn Expression> {
        Box::new(ExpressionAssignUndefined::new(
            self.left.get_copy(),
            self.right.get_copy(),
        ))
    }
}

#[derive(Debug)]
pub struct ExpressionOperator {
    pub operator: Operator,
    pub left: Box<dyn Expression>,
    pub right: Box<dyn Expression>,
}

impl ExpressionOperator {
    pub fn new(
        op: Operator,
        left: Box<dyn Expression>,
        right: Box<dyn Expression>,
    ) -> ExpressionOperator {
        ExpressionOperator {
            left,
            right,
            operator: op,
        }
    }

    pub fn operation(left: &Data, op: &Operator, right: &Data) -> Data {
        match op {
            Operator::Multiply => operation_multiply(left, right),
            Operator::Divide => operation_divide(left, right),
            Operator::Plus => operation_plus(left, right),
            Operator::Minus => operation_minus(left, right),
            Operator::Less => operation_less(left, right),
            Operator::LessEqual => operation_less_equal(left, right),
            Operator::Greater => operation_greater(left, right),
            Operator::GreaterEqual => operation_greater_equal(left, right),
            Operator::And => operation_and(left, right),
            Operator::Or => operation_or(left, right),
            Operator::Equal => operation_equal(left, right),
            Operator::NotEqual => operation_not_equal(left, right),
            Operator::Modulus => operation_modulus(left, right),
            Operator::Assign
            | Operator::AssignUndefined
            | Operator::Not
            | Operator::NotWord
            | Operator::Negate => {
                // These "operation" are handled by explicit Expression-implementations
                // and this line should never be reached.
                Data::Error("Internal Error".to_string())
            }
        }
    }
}

impl Expression for ExpressionOperator {
    fn execute(&self, context: &mut GlobalDataLock, allow_undefined: bool) -> ExpressionResult {
        let left_result = execute_part(self.left.as_ref(), context, allow_undefined)?;
        // Skip the right side if the left side already defines the result.
        let is_decided = match (&self.operator, left_result.lock().unwrap().deref()) {
            (Operator::And, Data::Boolean(left)) => !*left,
            (Operator::Or, Data::Boolean(left)) => *left,
            _ => false,
        };
        if is_decided {
            return Ok(create_data_arc(Data::Boolean(
                self.operator == Operator::Or,
            )));
        }
        let right_result = execute_part(self.right.as_ref(), context, allow_undefined)?;
        #[cfg(feature = "Debug")]
        debug!(
            "ExpressionOperator::execute: <{:?}={}> {:?} <{:?}={}>",
            self.left, left_result, self.operator, self.right, right_result
        );
        // Both sides can be the same object or one can contain the other.
        // The operation has to work without any lock to avoid deadlocks.
        let left_data = take_data(left_result);
        let right_data = take_data(right_result);
        Ok(create_data_arc(Self::operation(
            &left_data,
            &self.operator,
            &right_data,
        )))
    }

    fn is_assignable(&self) -> bool {
        false
    }

    fn get_copy(&self) -> Box<dyn Expression> {
        Box::new(ExpressionOperator::new(
            self.operator.clone(),
            self.left.get_copy(),
            self.right.get_copy(),
        ))
    }
}

#[derive(Debug)]
pub struct ExpressionNot {
    pub right: Box<dyn Expression>,
}

impl ExpressionNot {
    pub fn new(right: Box<dyn Expression>) -> ExpressionNot {
        ExpressionNot { right }
    }
}

impl Expression for ExpressionNot {
    fn execute(&self, context: &mut GlobalDataLock, allow_undefined: bool) -> ExpressionResult {
        match self.right.execute(context, allow_undefined) {
            Err(err) => Err(err),
            Ok(val) => match val.lock() {
                Ok(val_guard) => match val_guard.deref() {
                    Data::Boolean(bool_val) => Ok(create_data_arc(Data::Boolean(!bool_val))),
                    _ => Err("'!' can only be applied on boolean expressions.".to_string()),
                },
                Err(err) => Err(err.to_string()),
            },
        }
    }

    fn is_assignable(&self) -> bool {
        false
    }

    fn get_copy(&self) -> Box<dyn Expression> {
        Box::new(ExpressionNot::new(self.right.get_copy()))
    }
}

/// Unary minus.
#[derive(Debug)]
pub struct ExpressionNegate {
    pub right: Box<dyn Expression>,
}

impl ExpressionNegate {
    pub fn new(right: Box<dyn Expression>) -> ExpressionNegate {
        ExpressionNegate { right }
    }
}

impl Expression for ExpressionNegate {
    fn execute(&self, context: &mut GlobalDataLock, allow_undefined: bool) -> ExpressionResult {
        let value = self.right.execute(context, allow_undefined)?;
        let data = value.lock().unwrap().clone();
        match data {
            Data::Integer(v) => match v.checked_neg() {
                Some(result) => Ok(create_data_arc(Data::Integer(result))),
                None => Err(integer_overflow("-")),
            },
            Data::Double(v) => Ok(create_data_arc(Data::Double(-v))),
            Data::Error(err) => Err(err),
            _ => Err("'-' can only be applied on numeric expressions.".to_string()),
        }
    }

    fn is_assignable(&self) -> bool {
        false
    }

    fn get_copy(&self) -> Box<dyn Expression> {
        Box::new(ExpressionNegate::new(self.right.get_copy()))
    }
}

#[derive(Debug)]
pub struct ExpressionSequence {
    pub expressions: Vec<Box<dyn Expression>>,
}

impl ExpressionSequence {
    pub fn new(expressions: Vec<Box<dyn Expression>>) -> ExpressionSequence {
        ExpressionSequence { expressions }
    }
}

impl Expression for ExpressionSequence {
    fn execute(&self, context: &mut GlobalDataLock, allow_undefined: bool) -> ExpressionResult {
        let mut r = create_data_arc(Data::None());
        for exp in &self.expressions {
            // The result of the remaining expressions must not hide an error.
            r = execute_part(exp.deref(), context, allow_undefined)?;
        }
        Ok(r)
    }

    fn is_assignable(&self) -> bool {
        false
    }

    fn get_copy(&self) -> Box<dyn Expression> {
        let mut v = Vec::with_capacity(self.expressions.len());
        for e in &self.expressions {
            v.push(e.get_copy());
        }
        Box::new(ExpressionSequence::new(v))
    }
}

#[cfg(test)]
mod tests {
    use std::ops::Deref;

    use std::collections::HashMap;

    use crate::common::init_logging;
    use crate::datamodel::expression_engine::RFsmExpressionDatamodel;
    use crate::datamodel::{create_data_arc, create_global_data_arc, Data};
    use crate::expression_engine::expressions::ExpressionResult;
    use crate::expression_engine::parser::ExpressionParser;
    #[cfg(feature = "Trace")]
    use crate::tracer::TraceMode;

    #[test]
    fn can_assign_members() {
        let ec = RFsmExpressionDatamodel::new(create_global_data_arc(
            #[cfg(feature = "Trace_Method")]
            TraceMode::ALL,
        ));
        let mut data_members = HashMap::new();
        data_members.insert("_b".to_string(), create_data_arc(Data::Null()));
        let mut gdata = ec.global_data.lock().unwrap();
        gdata
            .data
            .set_undefined("a".to_string(), Data::Map(data_members));
        let rs = ExpressionParser::execute_str("a._b = 2", &mut gdata);

        println!("{:?}", rs);
        assert_eq!(rs, Ok(create_data_arc(Data::Integer(2))));
    }

    #[test]
    fn can_assign_variable() {
        let ec = RFsmExpressionDatamodel::new(create_global_data_arc(
            #[cfg(feature = "Trace_Method")]
            TraceMode::ALL,
        ));
        let rs = ExpressionParser::execute_str("a = 2", &mut ec.global_data.lock().unwrap());

        println!("{:?}", rs);
    }

    #[test]
    fn arrays_work() {
        init_logging();
        let ec = RFsmExpressionDatamodel::new(create_global_data_arc(
            #[cfg(feature = "Trace_Method")]
            TraceMode::ALL,
        ));
        let context = &mut ec.global_data.lock().unwrap();

        let _ =
            ExpressionParser::execute("v1 ?= [1,2,4, 'abc', ['a', 'b', 'c']]".to_string(), context);

        let rs = ExpressionParser::execute_str("v1[1]", context);
        assert_eq!(rs, Ok(create_data_arc(Data::Integer(2))));

        // Cascaded []
        let rs = ExpressionParser::execute_str("v1[v1[1]]", context);
        assert_eq!(rs, Ok(create_data_arc(Data::Integer(4))));

        // Use sub-expression inside []
        let rs = ExpressionParser::execute_str("v1[1+2]", context);
        assert_eq!(rs, Ok(create_data_arc(Data::String("abc".to_string()))));

        // Use [] outside []
        let rs = ExpressionParser::execute_str("v1[4][1]", context);
        assert_eq!(rs, Ok(create_data_arc(Data::String("b".to_string()))));

        let abc_array = vec![
            create_data_arc(Data::String("a".to_string())),
            create_data_arc(Data::String("b".to_string())),
            create_data_arc(Data::String("c".to_string())),
        ];

        // Add an element (as standalone element)
        let rs = ExpressionParser::execute_str("['a','b'] + 'c'", context);
        assert_eq!(rs, Ok(create_data_arc(Data::Array(abc_array.clone()))));

        // Add an element (as element inside an array)
        let rs = ExpressionParser::execute_str("['a','b'] + ['c']", context);
        assert_eq!(rs, Ok(create_data_arc(Data::Array(abc_array.clone()))));

        // as part of some compare
        let rs = ExpressionParser::execute_str("['a']+['b']+'c' == ['a','b'] + ['c']", context);
        assert_eq!(rs, Ok(create_data_arc(Data::Boolean(true))));

        // Test if the missing char is detected
        let rs = ExpressionParser::execute_str("['a'] + ['b'] == ['a','b'] + ['c']", context);
        assert_eq!(rs, Ok(create_data_arc(Data::Boolean(false))));
    }

    #[test]
    fn maps_work() {
        init_logging();
        let ec = RFsmExpressionDatamodel::new(create_global_data_arc(
            #[cfg(feature = "Trace_Method")]
            TraceMode::ALL,
        ));

        let data_true = Ok(create_data_arc(Data::Boolean(true)));
        let data_false = Ok(create_data_arc(Data::Boolean(false)));

        let context = &mut ec.global_data.lock().unwrap();

        let _ = ExpressionParser::execute_str("v1 ?= {'m1':'abc'}", context);
        let _ = ExpressionParser::execute_str("v2 ?= {'m2': 123}", context);

        let _ = ExpressionParser::execute_str("v3 ?= {'m2': 123, 'm1': 'abc'}", context);

        let rs = ExpressionParser::execute_str("v1.m1", context);
        assert_eq!(rs, Ok(create_data_arc(Data::String("abc".to_string()))));

        let rs = ExpressionParser::execute_str("v1 + v2 == v3", context);
        assert_eq!(rs, data_true);

        // Assign a new value to field
        let rs = ExpressionParser::execute_str("v3.m1 = 10", context);
        assert_eq!(rs, Ok(create_data_arc(Data::Integer(10))));

        // Now the compare shall return false
        let rs = ExpressionParser::execute_str("v1 + v2 == v3", context);
        assert_eq!(rs, data_false);

        // Compare with constants on both sides (also testing an empty map).
        let rs = ExpressionParser::execute_str(
            "{} + {'b':'abc'} + {'a':123}== {'a':123, 'b':'abc'}",
            context,
        );
        assert_eq!(rs, data_true);

        // Compare with Empty on both sides
        let rs = ExpressionParser::execute_str("{} == {} ", context);
        assert_eq!(rs, data_true);

        // Compare with Empty on one side (shall fail)
        let rs = ExpressionParser::execute_str("{} == {'a':1} ", context);
        assert_eq!(rs, data_false);

        // Check that compare fails for additional elements
        let rs = ExpressionParser::execute_str("{'a':1} == {'a':1, 'b':1} ", context);
        assert_eq!(rs, data_false);
        let rs = ExpressionParser::execute_str("{'a':1} == {'b':1,'a':1} ", context);
        assert_eq!(rs, data_false);

        // Check that identical fields are overwritten by merge
        let rs = ExpressionParser::execute_str("{'a':1} == {'a':null} + {'a':1} ", context);
        assert_eq!(rs, data_true);
    }

    #[test]
    fn operators_work() {
        init_logging();

        let data_true = Ok(create_data_arc(Data::Boolean(true)));
        let data_false = Ok(create_data_arc(Data::Boolean(false)));

        let ec = RFsmExpressionDatamodel::new(create_global_data_arc(
            #[cfg(feature = "Trace_Method")]
            TraceMode::ALL,
        ));
        let context = &mut ec.global_data.lock().unwrap();

        let rs = ExpressionParser::execute_str("2 + 1", context);
        println!("{:?}", rs);
        assert_eq!(rs, ExpressionResult::Ok(create_data_arc(Data::Integer(3))));

        let rs = ExpressionParser::execute_str("true | false", context);
        println!("{:?}", rs);
        assert_eq!(rs, data_true);

        let rs = ExpressionParser::execute_str("true & false", context);
        println!("{:?}", rs);
        assert_eq!(rs, data_false);

        let rs = ExpressionParser::execute_str("true & !false", context);
        println!("{:?}", rs);
        assert_eq!(rs, data_true);

        let rs = ExpressionParser::execute_str("!!true & !false", context);
        println!("{:?}", rs);
        assert_eq!(rs, data_true);

        let rs = ExpressionParser::execute_str("1.0e1 <= 11", context);
        println!("{:?}", rs);
        assert_eq!(rs, data_true);
    }

    /// Executes the statements in a separate thread and returns the result of the last one.\
    /// Fails if the statements don't terminate.
    fn execute_with_timeout(statements: &'static [&'static str]) -> Result<String, String> {
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let ec = RFsmExpressionDatamodel::new(create_global_data_arc(
                #[cfg(feature = "Trace_Method")]
                TraceMode::ALL,
            ));
            let context = &mut ec.global_data.lock().unwrap();
            let mut result = Err("No statement".to_string());
            for statement in statements {
                result = ExpressionParser::execute_str(statement, context).map(|r| r.to_string());
            }
            let _ = sender.send(result);
        });
        receiver
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap_or_else(|err| panic!("{:?} failed: {}", statements, err))
    }

    #[test]
    fn same_object_on_both_sides_does_not_block() {
        let ok = |s: &str| Ok(s.to_string());

        // Assignments
        assert_eq!(execute_with_timeout(&["a ?= 1", "a = a"]), ok("1"));
        assert_eq!(execute_with_timeout(&["a ?= 1", "a ?= a"]), ok("1"));
        assert_eq!(
            execute_with_timeout(&["a ?= {'b':2}", "a = a.b", "a"]),
            ok("2")
        );

        // Operators
        assert_eq!(execute_with_timeout(&["a ?= 1", "a + a"]), ok("2"));
        assert_eq!(
            execute_with_timeout(&["a ?= {'b':{'b':1}}", "a == a.b"]),
            ok("false")
        );
        assert_eq!(
            execute_with_timeout(&["a ?= {'b':{'b':1}}", "a.b == a"]),
            ok("false")
        );
        assert_eq!(execute_with_timeout(&["a ?= [1]", "a == [a]"]), ok("false"));
        assert_eq!(execute_with_timeout(&["a ?= [1]", "a == a"]), ok("true"));

        // Objects that contain themselves
        assert_eq!(
            execute_with_timeout(&[
                "a ?= {'x':1}",
                "a.x = a",
                "b ?= {'x':1}",
                "b.x = b",
                "a == b"
            ]),
            ok("true")
        );

        // Index
        assert_eq!(
            execute_with_timeout(&["a ?= [1]", "a[a]"]),
            Err("Illegal index type '[1]'".to_string())
        );
        assert!(execute_with_timeout(&["a ?= {'b':1}", "a[a]"]).is_err());
    }

    #[test]
    fn modulus_by_zero_is_an_error() {
        let ec = RFsmExpressionDatamodel::new(create_global_data_arc(
            #[cfg(feature = "Trace_Method")]
            TraceMode::ALL,
        ));
        let context = &mut ec.global_data.lock().unwrap();

        for expression in ["5 % 0", "5.0 % 0", "5 % 0.0"] {
            let rs = ExpressionParser::execute_str(expression, context).unwrap();
            assert!(
                matches!(&*rs.lock().unwrap(), Data::Error(_)),
                "{} results in {}",
                expression,
                rs
            );
        }
        let rs = ExpressionParser::execute_str("-7 % 4", context);
        assert_eq!(rs, Ok(create_data_arc(Data::Integer(-3))));
        let rs = ExpressionParser::execute_str("-9223372036854775808 % -1", context);
        assert_eq!(rs, Ok(create_data_arc(Data::Integer(0))));
    }

    #[test]
    fn sequence_work() {
        init_logging();

        let ec = RFsmExpressionDatamodel::new(create_global_data_arc(
            #[cfg(feature = "Trace_Method")]
            TraceMode::ALL,
        ));
        let rs = ExpressionParser::execute_str("1+1;2+2;3*3", &mut ec.global_data.lock().unwrap());
        println!("{:?}", rs);
        assert_eq!(rs, ExpressionResult::Ok(create_data_arc(Data::Integer(9))));
    }

    #[test]
    fn sequence_stops_at_first_error() {
        let ec = RFsmExpressionDatamodel::new(create_global_data_arc(
            #[cfg(feature = "Trace_Method")]
            TraceMode::ALL,
        ));
        let context = &mut ec.global_data.lock().unwrap();
        let _ = ExpressionParser::execute_str("v ?= 1", context);

        for expression in ["nope = 1; v = 2", "1 + true; v = 2", "5 % 0; v = 2"] {
            let rs = ExpressionParser::execute_str(expression, context);
            assert!(rs.is_err(), "{} results in {:?}", expression, rs);
        }
        let rs = ExpressionParser::execute_str("v", context);
        assert_eq!(rs, Ok(create_data_arc(Data::Integer(1))));
    }

    /// Executes the expressions, all of them have to fail or to result in Data::Error.
    fn assert_error_results(expressions: &[&str], expected_message: &str) {
        let ec = RFsmExpressionDatamodel::new(create_global_data_arc(
            #[cfg(feature = "Trace_Method")]
            TraceMode::ALL,
        ));
        let context = &mut ec.global_data.lock().unwrap();
        for expression in expressions {
            let message = match ExpressionParser::execute_str(expression, context) {
                Err(message) => message,
                Ok(value) => match value.lock().unwrap().deref() {
                    Data::Error(message) => message.clone(),
                    data => panic!("{} results in {}", expression, data),
                },
            };
            assert!(
                message.contains(expected_message),
                "{}: {}",
                expression,
                message
            );
        }
    }

    fn assert_results(expressions: &[(&str, Data)]) {
        let ec = RFsmExpressionDatamodel::new(create_global_data_arc(
            #[cfg(feature = "Trace_Method")]
            TraceMode::ALL,
        ));
        let context = &mut ec.global_data.lock().unwrap();
        for (expression, expected) in expressions {
            let rs = ExpressionParser::execute_str(expression, context);
            assert_eq!(rs, Ok(create_data_arc(expected.clone())), "{}", expression);
        }
    }

    #[test]
    fn division_by_zero_is_an_error() {
        assert_error_results(
            &["1 / 0", "-1 / 0", "0 / 0", "1 / 0.0", "1.5 : 0"],
            "Division by 0",
        );
        assert_results(&[
            ("1 / 2", Data::Double(0.5)),
            ("0 / 5", Data::Double(0.0)),
            ("-6 : 4", Data::Double(-1.5)),
        ]);
    }

    #[test]
    fn arithmetic_with_null_names_the_operator() {
        for (expression, operator) in [
            ("null + 1", "'+'"),
            ("1 + null", "'+'"),
            ("null - 1", "'-'"),
            ("null * 2", "'*'"),
            ("2 / null", "'/'"),
            ("null % 2", "'%'"),
        ] {
            let message = format!("Wrong argument types for {}", operator);
            assert_error_results(&[expression], message.as_str());
        }
    }

    #[test]
    fn only_matching_types_can_be_compared() {
        for operator in ["<", "<=", ">", ">="] {
            let message = format!("'{}' supports only", operator);
            for (left, right) in [
                ("'a'", "1"),
                ("1", "'a'"),
                ("'1'", "1"),
                ("null", "'a'"),
                ("true", "false"),
                ("true", "1"),
                ("[1]", "[2]"),
                ("{'a':1}", "1"),
            ] {
                let expression = format!("{} {} {}", left, operator, right);
                assert_error_results(&[expression.as_str()], message.as_str());
            }
            // Errors of the operands are not hidden.
            let expression = format!("1 / 0 {} 1", operator);
            assert_error_results(&[expression.as_str()], "Division by 0");
        }
        let results = |expression, expected| (expression, Data::Boolean(expected));
        assert_results(&[
            results("1 < 2", true),
            results("2 < 2", false),
            results("2 <= 2", true),
            results("3 <= 2.5", false),
            results("3 > 2.5", true),
            results("2 > 2", false),
            results("2 >= 2", true),
            results("1 >= 2", false),
            results("'a' < 'b'", true),
            results("'b' <= 'a'", false),
            results("'b' > 'a'", true),
            results("'a' >= 'a'", true),
            // Can always be checked for equality
            results("'a' == 1", false),
            results("'a' != 1", true),
        ]);
    }

    #[test]
    fn and_or_skip_right_side_if_result_is_known() {
        let ec = RFsmExpressionDatamodel::new(create_global_data_arc(
            #[cfg(feature = "Trace_Method")]
            TraceMode::ALL,
        ));
        let context = &mut ec.global_data.lock().unwrap();
        RFsmExpressionDatamodel::add_internal_functions_to_wrapper(&mut context.actions);
        let _ = ExpressionParser::execute_str("v ?= 1", context);

        for (expression, expected) in [
            // "u" is not defined
            ("isDefined(u) & u == 1", false),
            ("isDefined(u) & u.a & u.b == 1", false),
            ("!isDefined(u) | u == 1", true),
            ("true | false & u", true),
            // "v" is defined
            ("isDefined(v) & v == 1", true),
            ("isDefined(v) & v == 2", false),
            ("!isDefined(v) | v == 1", true),
            ("!isDefined(v) | v == 2", false),
            // The assignment must not be executed
            ("false & (v = 2) == 2", false),
            ("true | (v = 2) == 2", true),
            ("v == 1", true),
        ] {
            let rs = ExpressionParser::execute_str(expression, context);
            assert_eq!(
                rs,
                Ok(create_data_arc(Data::Boolean(expected))),
                "{}",
                expression
            );
        }

        // The right side is needed or the left side is illegal.
        for expression in ["true & u", "false | u", "u & false", "u | true"] {
            let rs = ExpressionParser::execute_str(expression, context);
            assert!(rs.is_err(), "{} results in {:?}", expression, rs);
        }
        for expression in ["true & 1", "false | 1", "1 & false", "1 | true"] {
            let rs = ExpressionParser::execute_str(expression, context).unwrap();
            assert!(
                matches!(&*rs.lock().unwrap(), Data::Error(_)),
                "{} results in {}",
                expression,
                rs
            );
        }
    }
}
