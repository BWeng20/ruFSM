//! Functions of the expression language to convert, search and round values.\
//! See the table of actions in /src/expression_engine/README.md.

use std::cmp::Ordering;
use std::ops::RangeInclusive;

use crate::actions::{Action, ActionWrapper};
use crate::datamodel::{create_data_arc, data_to_string, json_to_data, numeric_to_integer, Data};
use crate::fsm::GlobalData;

type FunctionResult = Result<Data, String>;
type Function = fn(&[Data]) -> FunctionResult;

/// An action that depends only on its arguments.
#[derive(Clone)]
struct FunctionAction {
    name: &'static str,
    number_of_arguments: RangeInclusive<usize>,
    /// If false, the function is not called if the evaluation of an argument failed.
    accepts_errors: bool,
    function: Function,
}

impl Action for FunctionAction {
    fn execute(&self, arguments: &[Data], _global: &GlobalData) -> FunctionResult {
        if !self.number_of_arguments.contains(&arguments.len()) {
            return Err(format!("Wrong number of arguments for '{}'.", self.name));
        }
        if !self.accepts_errors {
            for argument in arguments {
                if let Data::Error(err) = argument {
                    return Err(err.clone());
                }
            }
        }
        match (self.function)(arguments) {
            Ok(Data::Error(err)) => Err(err),
            Ok(result) => Ok(result),
            Err(reason) => Err(format!("{} for '{}'.", reason, self.name)),
        }
    }

    fn get_copy(&self) -> Box<dyn Action> {
        Box::new(self.clone())
    }
}

/// Adds all functions of this module.
pub fn add_functions_to_wrapper(actions: &mut ActionWrapper) {
    let functions: [(&'static str, RangeInclusive<usize>, bool, Function); 11] = [
        ("default", 2..=2, true, default_value),
        ("toNumber", 1..=1, false, to_number),
        ("parseJson", 1..=1, false, parse_json),
        ("keys", 1..=1, false, keys),
        ("contains", 2..=2, false, contains),
        ("substring", 2..=3, false, substring),
        ("split", 2..=2, false, split),
        ("round", 1..=1, false, round),
        ("floor", 1..=1, false, floor),
        ("min", 1..=usize::MAX, false, min),
        ("max", 1..=usize::MAX, false, max),
    ];
    for (name, number_of_arguments, accepts_errors, function) in functions {
        let action = FunctionAction {
            name,
            number_of_arguments,
            accepts_errors,
            function,
        };
        actions.add_action(name, Box::new(action));
    }
}

const WRONG_TYPE: &str = "Wrong argument type";

fn wrong_type() -> FunctionResult {
    Err(WRONG_TYPE.to_string())
}

/// Returns the first argument or, if it is missing, null or can't be evaluated, the second one.
fn default_value(arguments: &[Data]) -> FunctionResult {
    let result = match &arguments[0] {
        Data::Error(_) | Data::None() | Data::Null() => &arguments[1],
        value => value,
    };
    Ok(result.clone())
}

fn to_number(arguments: &[Data]) -> FunctionResult {
    match &arguments[0] {
        Data::Integer(_) | Data::Double(_) => Ok(arguments[0].clone()),
        Data::String(text) => {
            let number = text.trim();
            if let Ok(value) = number.parse::<i64>() {
                return Ok(Data::Integer(value));
            }
            match number.parse::<f64>() {
                // "parse" also accepts "inf" and "nan".
                Ok(value) if value.is_finite() => Ok(Data::Double(value)),
                _ => Err(format!("'{}' is not a legal number", text)),
            }
        }
        _ => wrong_type(),
    }
}

fn parse_json(arguments: &[Data]) -> FunctionResult {
    match &arguments[0] {
        Data::String(text) => serde_json::from_str(text)
            .map(|value| json_to_data(value, u64::MAX))
            .map_err(|err| format!("Illegal JSON ({})", err)),
        _ => wrong_type(),
    }
}

/// The keys are sorted, as the order inside the map is random.
fn keys(arguments: &[Data]) -> FunctionResult {
    match &arguments[0] {
        Data::Map(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            Ok(to_array(keys.into_iter().cloned()))
        }
        _ => wrong_type(),
    }
}

fn to_array(items: impl Iterator<Item = String>) -> Data {
    Data::Array(
        items
            .map(|item| create_data_arc(Data::String(item)))
            .collect(),
    )
}

fn contains(arguments: &[Data]) -> FunctionResult {
    let result = match (&arguments[0], &arguments[1]) {
        (Data::String(text), Data::String(part)) => text.contains(part.as_str()),
        (Data::Array(items), value) => items.contains(&create_data_arc(value.clone())),
        // Same conversion of the key as for "map[key]".
        (Data::Map(map), key) => map.contains_key(&data_to_string(key)?),
        _ => return wrong_type(),
    };
    Ok(Data::Boolean(result))
}

/// Same meaning of the positions as in JavaScript, but negative ones are an error, as they are
/// normally the result of a failed "indexOf".
fn substring(arguments: &[Data]) -> FunctionResult {
    let Data::String(text) = &arguments[0] else {
        return wrong_type();
    };
    let position = |argument: &Data| match numeric_to_integer(argument) {
        Some(position) => {
            usize::try_from(position).map_err(|_| format!("Illegal position {}", position))
        }
        None => Err(WRONG_TYPE.to_string()),
    };
    let start = position(&arguments[1])?;
    let end = arguments.get(2).map_or(Ok(usize::MAX), position)?;
    let part = text.chars().skip(start).take(end.saturating_sub(start));
    Ok(Data::String(part.collect()))
}

fn split(arguments: &[Data]) -> FunctionResult {
    match (&arguments[0], &arguments[1]) {
        (Data::String(text), Data::String(separator)) if separator.is_empty() => {
            Ok(to_array(text.chars().map(String::from)))
        }
        (Data::String(text), Data::String(separator)) => {
            Ok(to_array(text.split(separator.as_str()).map(String::from)))
        }
        _ => wrong_type(),
    }
}

fn round(arguments: &[Data]) -> FunctionResult {
    round_with(&arguments[0], f64::round)
}

fn floor(arguments: &[Data]) -> FunctionResult {
    round_with(&arguments[0], f64::floor)
}

fn round_with(argument: &Data, function: fn(f64) -> f64) -> FunctionResult {
    // Doubles above are not representable as integer, but have no fraction anyway.
    const LIMIT: f64 = 9_223_372_036_854_775_808.0;
    match argument {
        Data::Integer(value) => Ok(Data::Integer(*value)),
        Data::Double(value) => {
            let result = function(*value);
            if result.abs() < LIMIT {
                Ok(Data::Integer(result as i64))
            } else {
                Ok(Data::Double(result))
            }
        }
        _ => wrong_type(),
    }
}

fn min(arguments: &[Data]) -> FunctionResult {
    select(arguments, Ordering::Less)
}

fn max(arguments: &[Data]) -> FunctionResult {
    select(arguments, Ordering::Greater)
}

/// Selects one of the numbers. They are given as arguments or as one array.\
/// wanted - Order of the selected number compared to the other ones.
fn select(arguments: &[Data], wanted: Ordering) -> FunctionResult {
    let numbers: Vec<Data> = match arguments {
        [Data::Array(items)] => items
            .iter()
            .map(|item| item.lock().unwrap().clone())
            .collect(),
        _ => arguments.to_vec(),
    };
    let mut selected: Option<Data> = None;
    for number in numbers {
        let ordering = match (&number, &selected) {
            (Data::Integer(_) | Data::Double(_), None) => Some(wanted),
            // Not all integers can be represented by a double.
            (Data::Integer(value), Some(Data::Integer(best))) => Some(value.cmp(best)),
            (Data::Integer(_) | Data::Double(_), Some(best)) => {
                number.as_number().partial_cmp(&best.as_number())
            }
            _ => return wrong_type(),
        };
        if ordering == Some(wanted) {
            selected = Some(number);
        }
    }
    selected.ok_or_else(|| "At least one number is needed".to_string())
}

#[cfg(test)]
mod tests {
    use crate::datamodel::expression_engine::RFsmExpressionDatamodel;
    use crate::datamodel::{create_global_data_arc, str_to_source, Data, Datamodel};
    use crate::fsm::{Event, Fsm, ParamPair};
    #[cfg(feature = "Trace")]
    use crate::tracer::TraceMode;

    /// The event contains values as they are received by HTTP.
    fn create_datamodel() -> RFsmExpressionDatamodel {
        let mut ec = RFsmExpressionDatamodel::new(create_global_data_arc(
            #[cfg(feature = "Trace")]
            TraceMode::NONE,
        ));
        ec.add_functions(&mut Fsm::new());
        let mut event = Event::new_simple("e");
        let text = |text: &str| Data::String(text.to_string());
        event.param_values = Some(vec![
            ParamPair::new_moved("count".to_string(), text("5")),
            ParamPair::new_moved("json".to_string(), text(r#"{"k":[1,{"l":"x"}]}"#)),
        ]);
        ec.set_event(&event);
        let script = "n ?= null; m ?= {'b':2,'a':1,'c':null}; list ?= [3,1.5,'x',[1,2]]";
        assert!(ec.execute(&str_to_source(script)).is_ok());
        ec
    }

    /// Each condition has to be true.
    fn assert_all(conditions: &[&str]) {
        let mut ec = create_datamodel();
        for condition in conditions {
            let rs = ec.execute_condition(&str_to_source(condition));
            assert_eq!(rs, Ok(true), "{}", condition);
        }
    }

    /// Each expression has to fail with a message that contains the text.
    fn assert_errors(expressions: &[(&str, &str)]) {
        let mut ec = create_datamodel();
        for (expression, expected) in expressions {
            match ec.execute(&str_to_source(expression)) {
                Ok(value) => panic!("'{}' results in {}", expression, value),
                Err(error) => assert!(
                    error.contains(expected),
                    "'{}' results in '{}'",
                    expression,
                    error
                ),
            }
        }
    }

    #[test]
    fn default_replaces_missing_values() {
        assert_all(&[
            "default(unknown, 5) == 5",
            "unknown.default(5) == 5",
            "default(m.unknown, 5) == 5",
            "default(m.unknown.k, 5) == 5",
            "default(list[9], 5) == 5",
            "default(_event.data.unknown, 5) == 5",
            "default(_event.sendid, 'none') == 'none'",
            "default(n, 0) + 1 == 1",
            "default(m.c, 0) == 0",
            "default(toNumber('x'), -1) == -1",
            "default(unknown, default(m.unknown, 7)) == 7",
            // Existing values are never replaced.
            "default(m.b, 5) == 2",
            "default(false, true) == false",
            "default(0, 5) == 0",
            "default('', 'x') == ''",
            "default([], 5) == []",
            "default(m.b, unknown) == 2",
            // Nothing is created.
            "!isDefined(unknown) & !isDefined(m.unknown) & length(m) == 3",
        ]);
        assert_errors(&[
            ("default(unknown, other)", "=> Variable 'other' not found"),
            (
                "default(unknown)",
                "Wrong number of arguments for 'default'",
            ),
        ]);
    }

    #[test]
    fn to_number_converts_text() {
        assert_all(&[
            "toNumber('5') * 2 == 10",
            "toNumber(_event.data.count) + 1 == 6",
            "_event.data.count.toNumber() == 5",
            "toNumber(' -12 ') == -12",
            "toNumber('+3') == 3",
            "toNumber('2.50') == 2.5",
            "toNumber('1e3') == 1000",
            "toNumber(7) == 7",
            "toNumber(7.5) == 7.5",
            "toString(toNumber('9223372036854775807')) == '9223372036854775807'",
        ]);
        for text in [
            "", " ", "abc", "5 6", "1,5", "0x10", "inf", "NaN", "infinity", "1e999",
        ] {
            let expected = format!("'{}' is not a legal number for 'toNumber'", text);
            assert_errors(&[(&format!("toNumber('{}')", text), &expected)]);
        }
        assert_errors(&[
            ("toNumber(null)", "Wrong argument type for 'toNumber'"),
            ("toNumber(true)", "Wrong argument type for 'toNumber'"),
            ("toNumber([1])", "Wrong argument type for 'toNumber'"),
            ("toNumber(unknown)", "=> Variable 'unknown' not found"),
            ("toNumber()", "Wrong number of arguments for 'toNumber'"),
        ]);
    }

    #[test]
    fn parse_json_creates_data() {
        assert_all(&[
            "parseJson(_event.data.json).k[1].l == 'x'",
            "parseJson(_event.data.json) == {'k':[1,{'l':'x'}]}",
            "parseJson('[1, 2.5, true, null]') == [1, 2.5, true, null]",
            "parseJson(' 5 ') + 1 == 6",
            r##"parseJson('"\u00e4"') == '\u00e4'"##,
            "parseJson('9223372036854775807') - 1 == 9223372036854775806",
            "parseJson('-9223372036854775808') + 1 == -9223372036854775807",
        ]);
        // Received text must never be executed.
        for text in [
            "",
            "abc",
            "1 + 1",
            "m",
            "[1",
            "{k:1}",
            "[length(list)]",
            "1; 2",
        ] {
            assert_errors(&[(&format!("parseJson('{}')", text), "Illegal JSON (")]);
        }
        let deep = format!("parseJson('{}')", "[".repeat(100_000));
        assert_errors(&[
            (&deep, "Illegal JSON ("),
            ("parseJson(5)", "Wrong argument type for 'parseJson'"),
            ("parseJson(null)", "Wrong argument type for 'parseJson'"),
        ]);
    }

    #[test]
    fn keys_are_sorted() {
        assert_all(&[
            "keys(m) == ['a','b','c']",
            "m.keys().length() == 3",
            "m[keys(m)[1]] == 2",
            "keys({}) == []",
        ]);
        assert_errors(&[("keys(list)", "Wrong argument type for 'keys'")]);
    }

    #[test]
    fn contains_searches_in_text_arrays_and_maps() {
        assert_all(&[
            "contains('abc', 'bc')",
            "'abc'.contains('')",
            "!contains('abc', 'cb')",
            "list.contains('x')",
            "contains(list, 3.0)",
            "contains(list, [1,2])",
            "!contains(list, '3')",
            "!contains([], null)",
            "contains(list, list) == false",
            "contains(m, 'a')",
            "contains(m, 'c')",
            "!contains(m, 1)",
            "contains({5:'x'}, 5)",
        ]);
        assert_errors(&[
            ("contains('a5', 5)", "Wrong argument type for 'contains'"),
            ("contains(5, 5)", "Wrong argument type for 'contains'"),
            ("contains(list, unknown)", "=> Variable 'unknown' not found"),
        ]);
    }

    #[test]
    fn substring_and_split_work() {
        assert_all(&[
            "substring('abcdef', 2) == 'cdef'",
            "'abcdef'.substring(1, 3) == 'bc'",
            "substring('\u{e4}\u{f6}\u{1f600}x', 1, 3) == '\u{f6}\u{1f600}'",
            "substring('abc', 1, 99) == 'bc'",
            "substring('abc', 3) == ''",
            "substring('abc', 99) == ''",
            "substring('abc', 2, 1) == ''",
            "split('a,b,,c', ',') == ['a','b','','c']",
            "'k=v'.split('=')[1] == 'v'",
            "split('abc', ',') == ['abc']",
            "split('', ',') == ['']",
            "split('a\u{f6}', '') == ['a','\u{f6}']",
            "split('', '') == []",
        ]);
        assert_errors(&[
            (
                "substring('abc', -1)",
                "Illegal position -1 for 'substring'",
            ),
            (
                "substring('abc', 'abc'.indexOf('x'))",
                "Illegal position -1",
            ),
            (
                "substring('abc', 1.5)",
                "Wrong argument type for 'substring'",
            ),
            ("substring(123, 1)", "Wrong argument type for 'substring'"),
            ("substring('abc')", "Wrong number of arguments"),
            ("split('abc', 1)", "Wrong argument type for 'split'"),
        ]);
    }

    #[test]
    fn numbers_are_rounded() {
        assert_all(&[
            "round(2.5) == 3 & round(2.4) == 2 & round(-2.5) == -3",
            "floor(2.9) == 2 & floor(-2.1) == -3 & floor(4) == 4",
            // The result is an integer.
            "toString(round(2.0)) == '2'",
            "[1,2,3][floor(7 / 4)] == 2",
            "round(9223372036854775807) == 9223372036854775807",
            "round(1e300) == 1e300 & floor(-1e300) == -1e300",
        ]);
        assert_errors(&[
            ("round('2.5')", "Wrong argument type for 'round'"),
            ("floor(null)", "Wrong argument type for 'floor'"),
        ]);
    }

    #[test]
    fn min_and_max_select_a_number() {
        assert_all(&[
            "min(3, 1, 2) == 1 & max(3, 1, 2) == 3",
            "min(1.5, 2) == 1.5 & max(1.5, 2) == 2",
            "max(-1, -2.5) == -1 & min(5) == 5",
            "[4, 9, 2].min() == 2 & max([4, 9, 2]) == 9",
            "max(9223372036854775806, 9223372036854775807) == 9223372036854775807",
            "min(9223372036854775807, 9223372036854775806) == 9223372036854775806",
        ]);
        assert_errors(&[
            ("max('a', 'b')", "Wrong argument type for 'max'"),
            ("min(1, null)", "Wrong argument type for 'min'"),
            ("min(1, [2])", "Wrong argument type for 'min'"),
            ("max([])", "At least one number is needed for 'max'"),
            ("max()", "Wrong number of arguments for 'max'"),
        ]);
    }
}
