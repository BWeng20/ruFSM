//! Implementation of a simple expression parser.

use std::fmt;
use std::fmt::{Debug, Display, Formatter};
use std::ops::Deref;

#[cfg(feature = "Debug")]
use crate::common::debug;
use crate::datamodel::{Data, GlobalDataLock};
use crate::expression_engine::expressions::{
    get_expression_as, Expression, ExpressionArray, ExpressionAssign, ExpressionAssignUndefined,
    ExpressionConstant, ExpressionIndex, ExpressionMap, ExpressionMemberAccess, ExpressionMethod,
    ExpressionNegate, ExpressionNot, ExpressionOperator, ExpressionResult, ExpressionSequence,
    ExpressionVariable,
};
use crate::expression_engine::lexer::{
    ExpressionLexer, NumericToken, Operator, Token, TokenLocation,
};
#[cfg(feature = "Debug")]
use crate::fsm::vec_to_string;

/// Static tool struct to process expressions.
pub struct ExpressionParser {}

/// Internal item for the parser stack, with the location of its first token.
enum ExpressionParserItem {
    SToken(Token, TokenLocation),
    SExpression(Box<dyn Expression>, TokenLocation),
}

impl ExpressionParserItem {
    /// Checks if the item is a value, in contrast to operators and separators.
    fn is_operand(&self) -> bool {
        matches!(
            self,
            ExpressionParserItem::SExpression(_, _)
                | ExpressionParserItem::SToken(Token::Identifier(_), _)
        )
    }

    fn is_expression(&self) -> bool {
        matches!(self, ExpressionParserItem::SExpression(_, _))
    }

    fn location(&self) -> TokenLocation {
        match self {
            ExpressionParserItem::SToken(_, location)
            | ExpressionParserItem::SExpression(_, location) => *location,
        }
    }

    /// Converts an operand to an expression. Remaining identifiers are variables.
    fn into_expression(self) -> Result<Box<dyn Expression>, String> {
        match self {
            ExpressionParserItem::SExpression(expression, _) => Ok(expression),
            ExpressionParserItem::SToken(Token::Identifier(name), _) => {
                Ok(Box::new(ExpressionVariable::new(name.as_str())))
            }
            ExpressionParserItem::SToken(token, _) => Err(format!("Unexpected '{}'", token)),
        }
    }
}

impl Display for ExpressionParserItem {
    fn fmt(&self, f: &mut Formatter) -> fmt::Result {
        match self {
            ExpressionParserItem::SToken(t, _) => Debug::fmt(t, f),
            ExpressionParserItem::SExpression(e, _) => Debug::fmt(e, f),
        }
    }
}

impl ExpressionParser {
    /// Error for the token at the location.
    fn unexpected(lexer: &ExpressionLexer, location: TokenLocation) -> String {
        lexer.error_at(
            format!("Unexpected {}", lexer.quoted_text_at(location)).as_str(),
            location,
        )
    }

    /// Error if something is missing before the token at the location.
    fn expected_before(lexer: &ExpressionLexer, what: &str, location: TokenLocation) -> String {
        lexer.error_at(
            format!(
                "{} expected before {}",
                what,
                lexer.quoted_text_at(location)
            )
            .as_str(),
            location,
        )
    }

    /// Error if something is missing after the token at the location.
    fn expected_after(lexer: &ExpressionLexer, what: &str, location: TokenLocation) -> String {
        lexer.error_at(
            format!("{} expected after {}", what, lexer.quoted_text_at(location)).as_str(),
            location,
        )
    }

    /// Error if the bracket at the location is not closed.
    fn missing_stop(lexer: &ExpressionLexer, stop: char, open: TokenLocation) -> String {
        lexer.error_at(
            format!("Missing '{}' for {}", stop, lexer.quoted_text_at(open)).as_str(),
            open,
        )
    }

    /// Parse a member list, stops at the matching stop char.\
    /// open - Location of the opening bracket, that is already consumed.
    #[allow(clippy::type_complexity)]
    fn parse_member_list(
        lexer: &mut ExpressionLexer,
        stop: char,
        open: TokenLocation,
    ) -> Result<Vec<(Box<dyn Expression>, Box<dyn Expression>)>, String> {
        let mut r = Vec::new();
        loop {
            let key_expression = match Self::parse_sub_expression(lexer, &[':', stop])? {
                ('\0', _) => return Err(Self::missing_stop(lexer, stop, open)),
                // Special case: empty member list
                (stop_key, None) if r.is_empty() && stop_key == stop => break,
                (_, None) => {
                    return Err(Self::expected_before(
                        lexer,
                        "Expression",
                        lexer.token_location(),
                    ))
                }
                (':', Some(key_expression)) => key_expression,
                (_, Some(_)) => {
                    return Err(Self::expected_before(lexer, "':'", lexer.token_location()))
                }
            };
            match Self::parse_sub_expression(lexer, &[',', stop])? {
                ('\0', _) => return Err(Self::missing_stop(lexer, stop, open)),
                (_, None) => {
                    return Err(Self::expected_before(
                        lexer,
                        "Expression",
                        lexer.token_location(),
                    ))
                }
                (stop_value, Some(value_expression)) => {
                    r.push((key_expression, value_expression));
                    if stop_value == stop {
                        break;
                    }
                }
            }
        }
        Ok(r)
    }

    /// Parse an argument list, stops at the matching stop char.\
    /// open - Location of the opening bracket, that is already consumed.
    fn parse_argument_list(
        lexer: &mut ExpressionLexer,
        stop: char,
        open: TokenLocation,
    ) -> Result<Vec<Box<dyn Expression>>, String> {
        let mut r = Vec::new();
        loop {
            match Self::parse_sub_expression(lexer, &[',', stop])? {
                ('\0', _) => return Err(Self::missing_stop(lexer, stop, open)),
                // Special case: empty argument list
                (stopc, None) if r.is_empty() && stopc == stop => break,
                (_, None) => {
                    return Err(Self::expected_before(
                        lexer,
                        "Expression",
                        lexer.token_location(),
                    ))
                }
                (stopc, Some(e)) => {
                    r.push(e);
                    if stopc == stop {
                        break;
                    }
                }
            }
        }
        Ok(r)
    }

    /// Parse the content of round brackets.\
    /// open - Location of the opening bracket, that is already consumed.
    fn parse_group(
        lexer: &mut ExpressionLexer,
        open: TokenLocation,
    ) -> Result<Box<dyn Expression>, String> {
        match Self::parse_sub_expression(lexer, &[')'])? {
            (')', Some(expression)) => Ok(expression),
            (')', None) => Err(Self::expected_before(
                lexer,
                "Expression",
                lexer.token_location(),
            )),
            _ => Err(Self::missing_stop(lexer, ')', open)),
        }
    }

    /// Parse an expression, returning a re-usable expression.
    pub fn parse(text: String) -> Result<Box<dyn Expression>, String> {
        Self::parse_all(ExpressionLexer::new(text))
    }

    /// Parse a condition, returning a re-usable expression.\
    /// Conditions must not have side effects, so assignments are rejected.
    pub fn parse_condition(text: String) -> Result<Box<dyn Expression>, String> {
        Self::parse_all(ExpressionLexer::new_condition(text))
    }

    fn parse_all(mut lexer: ExpressionLexer) -> Result<Box<dyn Expression>, String> {
        let (_, expression) = Self::parse_sub_expression(&mut lexer, &['\0'])?;
        match expression {
            None => Err("The expression is empty".to_string()),
            Some(e) => Ok(e),
        }
    }

    /// Parses and executes an expression.\
    /// If possible, please use "parse" and re-use the parsed expressions.
    pub fn execute_str(source: &str, context: &mut GlobalDataLock) -> ExpressionResult {
        Self::execute(source.to_string(), context)
    }

    /// Parses and executes an expression.\
    /// If possible, please use "parse" and re-use the parsed expressions.
    pub fn execute(source: String, context: &mut GlobalDataLock) -> ExpressionResult {
        #[cfg(feature = "Debug")]
        debug!("ExpressionParser::execute: {}", source);
        let parser_result = Self::parse(source);
        let r = match parser_result {
            Ok(v) => v.execute(context, false),
            Err(err) => ExpressionResult::Err(err),
        };
        #[cfg(feature = "Debug")]
        debug!("ExpressionParser::execute: result {:?}", r);
        r
    }

    /// Get the operator if the name is used as one.\
    /// "and", "or" and "not" are also legal names for members, the first two also for variables.
    fn name_to_operator(name: &str, previous: Option<&ExpressionParserItem>) -> Option<Operator> {
        let after_operand = previous.is_some_and(|item| item.is_operand());
        let after_dot = matches!(
            previous,
            Some(ExpressionParserItem::SToken(Token::Separator('.'), _))
        );
        match name {
            "and" if after_operand => Some(Operator::And),
            "or" if after_operand => Some(Operator::Or),
            "not" if !after_operand && !after_dot => Some(Operator::NotWord),
            _ => None,
        }
    }

    fn parse_sub_expression(
        lexer: &mut ExpressionLexer,
        stops: &[char],
    ) -> Result<(char, Option<Box<dyn Expression>>), String> {
        // Translate the lexer tokens and put them to the stack. Resolve method calls and sub-expressions.
        // The result will be a stack sequence of identifier / operators / expressions.
        // All remaining "Identifier" are variables.
        let mut expressions = Vec::new();
        let mut stack: Vec<ExpressionParserItem> = Vec::new();
        let mut stop = '\0';
        loop {
            let after_operand = stack.last().is_some_and(|item| item.is_operand());
            let mut t = lexer.next_token_in_context(stops, after_operand);
            let location = lexer.token_location();
            if let Token::Identifier(name) = &t {
                if let Some(operator) = Self::name_to_operator(name, stack.last()) {
                    t = Token::Operator(operator);
                }
            }
            match &t {
                Token::EOE => {
                    break;
                }
                Token::Null() => {
                    stack.push(ExpressionParserItem::SExpression(
                        Box::new(ExpressionConstant::new(Data::Null())),
                        location,
                    ));
                }
                Token::TString(text) => {
                    stack.push(ExpressionParserItem::SExpression(
                        Box::new(ExpressionConstant::new(Data::String(text.clone()))),
                        location,
                    ));
                }
                Token::Boolean(v) => {
                    stack.push(ExpressionParserItem::SExpression(
                        Box::new(ExpressionConstant::new(Data::Boolean(*v))),
                        location,
                    ));
                }
                Token::Number(v) => {
                    stack.push(ExpressionParserItem::SExpression(
                        Box::new(ExpressionConstant::new(match v {
                            NumericToken::Integer(i) => Data::Integer(*i),
                            NumericToken::Double(i) => Data::Double(*i),
                        })),
                        location,
                    ));
                }
                Token::Identifier(_) => {
                    stack.push(ExpressionParserItem::SToken(t, location));
                }
                Token::Operator(Operator::Minus) if !after_operand => {
                    stack.push(ExpressionParserItem::SToken(
                        Token::Operator(Operator::Negate),
                        location,
                    ));
                }
                Token::Operator(_) => {
                    stack.push(ExpressionParserItem::SToken(t, location));
                }
                Token::Bracket(br) => match br {
                    '(' => match stack.pop() {
                        None => {
                            stack.push(ExpressionParserItem::SExpression(
                                Self::parse_group(lexer, location)?,
                                location,
                            ));
                        }
                        Some(ExpressionParserItem::SToken(Token::Identifier(id), id_location)) => {
                            let v = Self::parse_argument_list(lexer, ')', location)?;
                            stack.push(ExpressionParserItem::SExpression(
                                Box::new(ExpressionMethod::new(id.as_str(), v)),
                                id_location,
                            ));
                        }
                        Some(operator @ ExpressionParserItem::SToken(Token::Operator(_), _)) => {
                            // Put operator back on stack.
                            stack.push(operator);
                            stack.push(ExpressionParserItem::SExpression(
                                Self::parse_group(lexer, location)?,
                                location,
                            ));
                        }
                        Some(_) => return Err(Self::unexpected(lexer, location)),
                    },
                    '[' => {
                        // In "a.b[0]" the index belongs to "a.b", not to "b".
                        Self::fold_trailing_member_access(&mut stack, lexer)?;
                        // Without an operand it's an array.
                        let operand = match stack.pop() {
                            None => None,
                            Some(
                                operator @ ExpressionParserItem::SToken(Token::Operator(_), _),
                            ) => {
                                // Put operator back on stack.
                                stack.push(operator);
                                None
                            }
                            Some(item) if item.is_operand() => Some(item),
                            Some(_) => return Err(Self::unexpected(lexer, location)),
                        };
                        let mut v = Self::parse_argument_list(lexer, ']', location)?;
                        stack.push(match operand {
                            None => ExpressionParserItem::SExpression(
                                Box::new(ExpressionArray::new(v)),
                                location,
                            ),
                            Some(item) => {
                                if v.len() != 1 {
                                    return Err(lexer.error_at(
                                        "Index operator '[]' needs exactly one argument",
                                        location,
                                    ));
                                }
                                let item_location = item.location();
                                ExpressionParserItem::SExpression(
                                    Box::new(ExpressionIndex::new(
                                        item.into_expression()?,
                                        v.remove(0),
                                    )),
                                    item_location,
                                )
                            }
                        });
                    }
                    '{' => {
                        let v = Self::parse_member_list(lexer, '}', location)?;
                        stack.push(ExpressionParserItem::SExpression(
                            Box::new(ExpressionMap::new(v)),
                            location,
                        ));
                    }
                    _ => {
                        if stops.contains(br) {
                            stop = *br;
                            break;
                        } else {
                            return Err(Self::unexpected(lexer, location));
                        }
                    }
                },
                Token::Separator(sep) => {
                    if stops.contains(sep) {
                        stop = *sep;
                        break;
                    } else if *sep == '.' {
                        // Resolve "a.b" in "a.b.c", so that at most one '.' is pending.
                        Self::fold_trailing_member_access(&mut stack, lexer)?;
                        stack.push(ExpressionParserItem::SToken(t, location));
                    } else {
                        return Err(Self::unexpected(lexer, location));
                    }
                }
                Token::ExpressionSeparator() => {
                    if let Some(e) = Self::take_expression(&mut stack, lexer)? {
                        expressions.push(e);
                    }
                }
                Token::Error(err) => {
                    return Err(lexer.error_at(err, location));
                }
            }
        }
        if let Some(e) = Self::take_expression(&mut stack, lexer)? {
            expressions.push(e);
        }
        if expressions.is_empty() {
            Ok((stop, None))
        } else if expressions.len() == 1 {
            Ok((stop, expressions.pop()))
        } else {
            Ok((stop, Some(Box::new(ExpressionSequence::new(expressions)))))
        }
    }

    /// Converts the complete stack to one expression.
    fn take_expression(
        stack: &mut Vec<ExpressionParserItem>,
        lexer: &ExpressionLexer,
    ) -> Result<Option<Box<dyn Expression>>, String> {
        let expression = Self::stack_to_expression(stack, lexer)?;
        match stack.first() {
            None => Ok(expression),
            Some(item) => Err(Self::expected_before(lexer, "Operator", item.location())),
        }
    }

    /// Creates the expression for "left.right".
    /// The right side has to be a field name or a method.
    /// Returns None if this is not the case.
    fn create_member_access(
        left: Box<dyn Expression>,
        right: Box<dyn Expression>,
    ) -> Option<Box<dyn Expression>> {
        if let Some(variable) = get_expression_as::<ExpressionVariable>(right.deref()) {
            Some(Box::new(ExpressionMemberAccess::new(
                left,
                variable.name.clone(),
            )))
        } else if let Some(method) = get_expression_as::<ExpressionMethod>(right.deref()) {
            let mut method_copy = method.get_copy();
            method_copy.arguments.insert(0, left);
            Some(method_copy)
        } else {
            None
        }
    }

    /// If the stack ends with "left.right", both are replaced by the matching expression.
    fn fold_trailing_member_access(
        stack: &mut Vec<ExpressionParserItem>,
        lexer: &ExpressionLexer,
    ) -> Result<(), String> {
        if let [.., left, ExpressionParserItem::SToken(Token::Separator('.'), dot), right] =
            stack.as_slice()
        {
            let dot = *dot;
            if left.is_operand() && right.is_operand() {
                let mut items = stack.split_off(stack.len() - 3).into_iter();
                if let (Some(left), Some(_), Some(right)) =
                    (items.next(), items.next(), items.next())
                {
                    let location = left.location();
                    let expression = Self::create_member_access(
                        left.into_expression()?,
                        right.into_expression()?,
                    )
                    .ok_or_else(|| Self::expected_after(lexer, "Name", dot))?;
                    stack.push(ExpressionParserItem::SExpression(expression, location));
                }
            }
        }
        Ok(())
    }

    /// Replaces the item at the index and both neighbours with the result of the function.\
    /// The function is called with the neighbours, they must be ExpressionParserItem::SExpression.
    /// If it returns None, the right one is illegal.\
    /// right_name - Description of the right neighbour for errors.
    fn fold_stack_at<F>(
        stack: &mut Vec<ExpressionParserItem>,
        idx: usize,
        lexer: &ExpressionLexer,
        right_name: &str,
        f: F,
    ) -> Result<(), String>
    where
        F: Fn(Box<dyn Expression>, Box<dyn Expression>) -> Option<Box<dyn Expression>>,
    {
        let location = stack[idx].location();
        if idx == 0 || !stack[idx - 1].is_expression() {
            return Err(Self::expected_before(lexer, "Operand", location));
        }
        let missing_right = || Self::expected_after(lexer, right_name, location);
        if !stack.get(idx + 1).is_some_and(|item| item.is_expression()) {
            return Err(missing_right());
        }
        let right = stack.remove(idx + 1).into_expression()?;
        stack.remove(idx);
        let left = stack.remove(idx - 1);
        let left_location = left.location();
        let expression = f(left.into_expression()?, right).ok_or_else(missing_right)?;
        stack.insert(
            idx - 1,
            ExpressionParserItem::SExpression(expression, left_location),
        );
        Ok(())
    }

    /// Replaces the unary operator at the index and its operand with the result of the function.
    fn fold_unary_at<F>(
        stack: &mut Vec<ExpressionParserItem>,
        idx: usize,
        lexer: &ExpressionLexer,
        f: F,
    ) -> Result<(), String>
    where
        F: Fn(Box<dyn Expression>) -> Box<dyn Expression>,
    {
        let location = stack[idx].location();
        if !stack.get(idx + 1).is_some_and(|item| item.is_expression()) {
            return Err(Self::expected_after(lexer, "Operand", location));
        }
        let operand = stack.remove(idx + 1).into_expression()?;
        stack[idx] = ExpressionParserItem::SExpression(f(operand), location);
        Ok(())
    }

    /// Tries to create an expression from the current contents of the parser-stack.
    fn stack_to_expression(
        stack: &mut Vec<ExpressionParserItem>,
        lexer: &ExpressionLexer,
    ) -> Result<Option<Box<dyn Expression>>, String> {
        #[cfg(feature = "Debug")]
        debug!(
            "ExpressionParser.stack_to_expression: stack={:?}",
            vec_to_string(stack)
        );
        if stack.is_empty() {
            return Result::Ok(None);
        }
        // Handle operators and identifier
        let mut best_idx = 0usize;
        let mut best_idx_prio = 0xffu8;
        // Fold Methods on variables. Currently, this will not work with the logic below.
        let mut si = 0;
        while si < stack.len() {
            match &stack[si] {
                ExpressionParserItem::SToken(token, location) => match token {
                    Token::Identifier(identifier) => {
                        let ex = Box::new(ExpressionVariable::new(identifier));
                        stack[si] = ExpressionParserItem::SExpression(ex, *location);
                    }
                    Token::Separator('.') => {
                        if 2 < best_idx_prio {
                            best_idx = si;
                            best_idx_prio = 2;
                        }
                    }
                    Token::Operator(operator) => {
                        let prio = match operator {
                            Operator::Not => 3u8,
                            Operator::Negate => 3,
                            Operator::Multiply => 5,
                            Operator::Divide => 5,
                            Operator::Modulus => 5,
                            Operator::Plus => 6,
                            Operator::Minus => 6,
                            Operator::Less => 9,
                            Operator::LessEqual => 9,
                            Operator::Greater => 9,
                            Operator::GreaterEqual => 9,
                            Operator::Equal => 10,
                            Operator::NotEqual => 10,
                            Operator::NotWord => 12,
                            Operator::And => 14,
                            Operator::Or => 15,
                            Operator::Assign => 16,
                            Operator::AssignUndefined => 16,
                        };
                        // Unary operators and assignments are grouped from right to left,
                        // all others from left to right: "10 - 3 - 2" is "(10 - 3) - 2".
                        let right_to_left = matches!(
                            operator,
                            Operator::Not
                                | Operator::NotWord
                                | Operator::Negate
                                | Operator::Assign
                                | Operator::AssignUndefined
                        );
                        if prio < best_idx_prio || (right_to_left && prio == best_idx_prio) {
                            best_idx = si;
                            best_idx_prio = prio;
                        }
                    }
                    _ => return Err(Self::unexpected(lexer, *location)),
                },
                ExpressionParserItem::SExpression(_, _) => {}
            }
            si += 1;
        }
        if best_idx_prio == 0xffu8 {
            // No operator? Return first one.
            return Ok(Some(stack.remove(0).into_expression()?));
        }
        let operator = match &stack[best_idx] {
            ExpressionParserItem::SToken(Token::Operator(operator), _) => Some(operator.clone()),
            _ => None,
        };
        match operator {
            None => {
                Self::fold_stack_at(stack, best_idx, lexer, "Name", Self::create_member_access)?;
            }
            Some(Operator::Not | Operator::NotWord) => {
                Self::fold_unary_at(stack, best_idx, lexer, |operand| {
                    Box::new(ExpressionNot::new(operand))
                })?;
            }
            Some(Operator::Negate) => {
                Self::fold_unary_at(stack, best_idx, lexer, |operand| {
                    Box::new(ExpressionNegate::new(operand))
                })?;
            }
            Some(operator) => {
                Self::fold_stack_at(stack, best_idx, lexer, "Operand", |le, re| {
                    Some(match operator {
                        Operator::Assign => Box::new(ExpressionAssign::new(le, re)),
                        Operator::AssignUndefined => {
                            Box::new(ExpressionAssignUndefined::new(le, re))
                        }
                        _ => Box::new(ExpressionOperator::new(operator.clone(), le, re)),
                    })
                })?;
            }
        }
        Self::stack_to_expression(stack, lexer)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::ops::Deref;

    use crate::datamodel::{create_data_arc, create_global_data_arc, Data};
    use crate::expression_engine::expressions::{
        get_expression_as, ExpressionIndex, ExpressionResult,
    };
    use crate::expression_engine::parser::ExpressionParser;
    #[cfg(feature = "Trace")]
    use crate::tracer::TraceMode;

    #[test]
    fn parser_can_parse_a_simple_expression_without_identifiers() {
        let global_data = create_global_data_arc(
            #[cfg(feature = "Trace_Method")]
            TraceMode::ALL,
        );

        let r = ExpressionParser::parse("12 * 3.4".to_string()).unwrap();
        print!("Parsed: {:?}", r);
        let result_data = r.execute(&mut global_data.lock().unwrap(), true);
        println!(" => {:?}", result_data);
        assert!(
            result_data.eq(&ExpressionResult::Ok(create_data_arc(Data::Double(
                12f64 * 3.4f64
            ))))
        );

        let r = ExpressionParser::parse("(12 * 2)".to_string()).unwrap();
        print!("Parsed: {:?}", r);
        let result_data = r.execute(&mut global_data.lock().unwrap(), true);
        println!(" => {:?}", result_data);
        assert!(result_data.eq(&ExpressionResult::Ok(create_data_arc(Data::Integer(24)))));

        let r = ExpressionParser::parse("(1 * 2) + (12 * 2)".to_string()).unwrap();
        print!("Parsed: {:?}", r);
        let result_data = r.execute(&mut global_data.lock().unwrap(), true);
        println!(" => {:?}", result_data);
        assert!(result_data.eq(&ExpressionResult::Ok(create_data_arc(Data::Integer(26)))));
    }

    #[test]
    fn expressions_prioritize_multiplication_division_operations() {
        let global_data = create_global_data_arc(
            #[cfg(feature = "Trace_Method")]
            TraceMode::ALL,
        );

        let r = ExpressionParser::parse("12 + 2 * 4".to_string()).unwrap();
        print!("Parsed: {:?}", r);
        let result_data = r.execute(&mut global_data.lock().unwrap(), true);
        println!(" => {:?}", result_data);
        assert!(
            result_data.eq(&ExpressionResult::Ok(create_data_arc(Data::Integer(
                12 + (2 * 4)
            ))))
        );

        // Check that forced "()" work
        let r = ExpressionParser::parse("(12 + 2) * 4".to_string()).unwrap();
        print!("Parsed: {:?}", r);
        let result_data = r.execute(&mut global_data.lock().unwrap(), true);
        println!(" => {:?}", result_data);
        assert!(
            result_data.eq(&ExpressionResult::Ok(create_data_arc(Data::Integer(
                (12 + 2) * 4
            ))))
        );
    }

    #[test]
    fn can_parse_methods() {
        // let mut data = GlobalData::new();

        let r = ExpressionParser::parse("method(1,2,3,4)".to_string()).unwrap();
        println!("Parsed: {:?}", r);
    }

    #[test]
    fn can_parse_members() {
        let r1 = ExpressionParser::parse("A.b".to_string()).unwrap();
        println!("Parsed: {:?}", r1);

        let r2 = ExpressionParser::parse("A.b.c".to_string()).unwrap();
        println!("Parsed: {:?}", r2);

        let global_data = create_global_data_arc(
            #[cfg(feature = "Trace_Method")]
            TraceMode::ALL,
        );
        let mut hs1 = HashMap::new();
        let mut hs2 = HashMap::new();
        hs2.insert(
            "c".to_string(),
            create_data_arc(Data::String("hello".to_string())),
        );
        hs1.insert("b".to_string(), create_data_arc(Data::Map(hs2)));

        global_data
            .lock()
            .unwrap()
            .data
            .set_undefined("A".to_string(), Data::Map(hs1));
        let rs1 = r1.execute(&mut global_data.lock().unwrap(), true);
        println!("==> {:?}", rs1);
        assert!(matches!(rs1, ExpressionResult::Ok(_)));

        let rs2 = r2.execute(&mut global_data.lock().unwrap(), true);
        println!("==> {:?}", rs2);
        assert_eq!(
            rs2,
            ExpressionResult::Ok(create_data_arc(Data::String("hello".to_string())))
        )
    }

    #[test]
    fn can_parse_assignment() {
        let r1 = ExpressionParser::parse("A=2*6".to_string()).unwrap();
        println!("Parsed: {:?}", r1);

        let global_data = create_global_data_arc(
            #[cfg(feature = "Trace_Method")]
            TraceMode::ALL,
        );

        let rs1 = r1.execute(&mut global_data.lock().unwrap(), true);
        println!("==> {:?}", rs1);
        assert_eq!(
            rs1,
            ExpressionResult::Ok(create_data_arc(Data::Integer(12)))
        );
        assert_eq!(
            global_data
                .lock()
                .unwrap()
                .data
                .get("A")
                .unwrap()
                .lock()
                .unwrap()
                .deref(),
            &Data::Integer(12)
        );
    }

    #[test]
    fn can_parse_multiple_expressions() {
        let r1 = ExpressionParser::parse("X?=2;A=X*6".to_string()).unwrap();
        println!("Parsed: {:?}", r1);

        let global_data = create_global_data_arc(
            #[cfg(feature = "Trace_Method")]
            TraceMode::ALL,
        );
        let rs1 = r1.execute(&mut global_data.lock().unwrap(), true);
        println!("==> {:?}", rs1);
        assert_eq!(
            rs1,
            ExpressionResult::Ok(create_data_arc(Data::Integer(12)))
        );
        assert_eq!(
            global_data
                .lock()
                .unwrap()
                .data
                .get("A")
                .unwrap()
                .lock()
                .unwrap()
                .deref(),
            &Data::Integer(12)
        );
    }

    #[test]
    fn can_parse_array_index() {
        let r = ExpressionParser::parse("[1,2,3,4][1]".to_string()).unwrap();
        println!("Parsed: {:?}", r);
        assert!(get_expression_as::<ExpressionIndex>(r.deref()).is_some());
    }

    /// Executes the statements in the same context and checks the result of the last one.
    fn assert_result(statements: &[&str], expected: Data) {
        let global_data = create_global_data_arc(
            #[cfg(feature = "Trace_Method")]
            TraceMode::ALL,
        );
        let mut guard = global_data.lock().unwrap();
        let mut result = Err("No statement".to_string());
        for statement in statements {
            result = ExpressionParser::execute_str(statement, &mut guard);
        }
        assert_eq!(result, Ok(create_data_arc(expected)), "{:?}", statements);
    }

    #[test]
    fn operators_are_grouped_from_left_to_right() {
        assert_result(&["10 - 3 - 2"], Data::Integer(5));
        assert_result(&["10 - 3 + 2"], Data::Integer(9));
        assert_result(&["100 / 10 / 2"], Data::Double(5f64));
        assert_result(&["20 / 2 * 5"], Data::Double(50f64));
        assert_result(&["2 + 3 * 4 - 5"], Data::Integer(9));
        assert_result(&["10 - (3 - 2)"], Data::Integer(9));
        // Assignments are grouped from right to left.
        assert_result(
            &["a ?= 0", "b ?= 0", "a = b = 3", "a + b"],
            Data::Integer(6),
        );
    }

    #[test]
    fn logical_operators_bind_weaker_than_comparisons() {
        let init = ["x ?= 1", "y ?= 2"];
        for (expression, expected) in [
            ("x == 1 & y == 2", true),
            ("x == 1 & y == 3", false),
            ("x == 1 | y == 3", true),
            ("x == 2 | y == 3", false),
            ("x < 5 & y < 5", true),
            ("x + 1 == 2 & y * 2 == 4", true),
            // '&' binds stronger than '|'
            ("true | false & false", true),
            ("false & false | true", true),
            ("(true | false) & false", false),
            ("!false & x == 1", true),
        ] {
            assert_result(&[init[0], init[1], expression], Data::Boolean(expected));
        }
    }

    #[test]
    fn minus_works_without_spaces() {
        assert_result(&["10-3"], Data::Integer(7));
        assert_result(&["10-3-2"], Data::Integer(5));
        assert_result(&["10 -3"], Data::Integer(7));
        assert_result(&["10--3"], Data::Integer(13));
        assert_result(&["10-0"], Data::Integer(10));
        assert_result(&["10-2*3"], Data::Integer(4));
        assert_result(&["x ?= 5", "x-1"], Data::Integer(4));
        assert_result(&["x ?= [5]", "x[0]-1"], Data::Integer(4));
        assert_result(&["(1+2)-1.5"], Data::Double(1.5));
        assert_result(&["e1 ?= 2", "5 -e1"], Data::Integer(3));
    }

    #[test]
    fn minus_works_as_sign() {
        assert_result(&["-5"], Data::Integer(-5));
        assert_result(&["2*-3"], Data::Integer(-6));
        assert_result(&["[1,-2][1]"], Data::Integer(-2));
        assert_result(&["x ?= 5", "-x"], Data::Integer(-5));
        assert_result(&["x ?= 5", "2 * -x + 1"], Data::Integer(-9));
        assert_result(&["x ?= 5", "- -x"], Data::Integer(5));
        assert_result(&["x ?= {'a':1.5}", "-x.a"], Data::Double(-1.5));
        assert_result(&["x ?= 5", "-(x + 1)"], Data::Integer(-6));
        assert_result(&["-9223372036854775808"], Data::Integer(i64::MIN));
    }

    #[test]
    fn members_can_have_any_name() {
        assert_result(&["m ?= {'enabled':1}", "m.enabled"], Data::Integer(1));
        assert_result(&["m ?= {'E1':{'e':2}}", "m.E1.e"], Data::Integer(2));
    }

    #[test]
    fn index_works_on_members() {
        let init = "m ?= {'a':[1,{'b':[2,3]}]}";
        assert_result(&[init, "m.a[0]"], Data::Integer(1));
        assert_result(&[init, "m.a[1].b[1]"], Data::Integer(3));
        assert_result(&[init, "m['a'][1]['b'][0]"], Data::Integer(2));
        assert_result(&[init, "10 + m.a[1].b[1] * 2"], Data::Integer(16));
        assert_result(&[init, "m.a[0] = 7", "m.a[0]"], Data::Integer(7));
    }

    #[test]
    fn syntax_errors_name_the_position() {
        for (expression, message) in [
            // Missing operators
            ("a b", "Operator expected before 'b' at column 3"),
            ("a @ 1", "Operator expected before '@' at column 3"),
            ("1 2", "Operator expected before '2' at column 3"),
            ("a 'text'", "Operator expected before 'text' at column 3"),
            ("1 {}", "Operator expected before '{' at column 3"),
            ("a not b", "Operator expected before 'not' at column 3"),
            ("a[1 2]", "Operator expected before '2' at column 5"),
            // Missing operands
            ("a &", "Operand expected after '&' at column 3"),
            ("a && ", "Operand expected after '&&' at column 3"),
            ("a and", "Operand expected after 'and' at column 3"),
            ("not", "Operand expected after 'not' at column 1"),
            ("!", "Operand expected after '!' at column 1"),
            ("a + * 1", "Operand expected before '*' at column 5"),
            ("a = = 1", "Operand expected before '=' at column 5"),
            ("a === 1", "Operand expected after '==' at column 3"),
            ("a += 1", "Operand expected after '+' at column 3"),
            ("// text", "Operand expected before '/' at column 1"),
            ("a.", "Name expected after '.' at column 2"),
            ("a.1", "Name expected after '.' at column 2"),
            // Brackets and lists
            ("(1 + 2", "Missing ')' for '(' at column 1"),
            ("abs(1", "Missing ')' for '(' at column 4"),
            ("[1, 2", "Missing ']' for '[' at column 1"),
            ("{'a':1", "Missing '}' for '{' at column 1"),
            ("()", "Expression expected before ')' at column 2"),
            ("[1,]", "Expression expected before ']' at column 4"),
            ("{1:}", "Expression expected before '}' at column 4"),
            ("{:1}", "Expression expected before ':' at column 2"),
            ("{1}", "':' expected before '}' at column 3"),
            ("1 + 2)", "Unexpected ')' at column 6"),
            ("(1, 2)", "Unexpected ',' at column 3"),
            ("1 (2)", "Unexpected '(' at column 3"),
            (
                "a[1,2]",
                "Index operator '[]' needs exactly one argument at column 2",
            ),
            // Illegal tokens
            ("a ? 1 : 2", "Unexpected '?' at column 3"),
            ("1 + 'abc", "Missing string delimiter at column 5"),
            ("1 + 1e", "missing exponent in number at column 5"),
            // Positions are counted in characters, starting with 1.
            (
                "'\u{e4}\u{f6}' 1",
                "Operator expected before '1' at column 6",
            ),
            (
                "a = 1;\n b = * 2",
                "Operand expected before '*' at line 2, column 6",
            ),
            ("", "The expression is empty"),
            (" ; ", "The expression is empty"),
        ] {
            assert_eq!(
                ExpressionParser::parse(expression.to_string()).err(),
                Some(message.to_string()),
                "{}",
                expression
            );
        }
    }

    #[test]
    fn logical_operators_have_alternative_names() {
        for (expression, expected) in [
            ("true && false", false),
            ("true || false", true),
            ("true and false", false),
            ("true or false", true),
            ("not true", false),
            ("not not true", true),
            ("not(1 == 2)", true),
            ("(true)and(false)", false),
            // The precedence is the same as for '&' and '|'
            ("true or false and false", true),
            ("true || false && false", true),
            // "not" binds weaker than comparisons but stronger than "and"
            ("not 1 == 2", true),
            ("not false and false", false),
            ("1 == 1 and not 2 == 3", true),
            // The right side is skipped if the result is known
            ("false and unknown == 1", false),
            ("true or unknown == 1", true),
            ("false && unknown == 1", false),
        ] {
            assert_result(&[expression], Data::Boolean(expected));
        }
    }

    #[test]
    fn names_can_match_logical_operators() {
        assert_result(
            &["m ?= {'and':1, 'or':2, 'not':3}", "m.and + m.or + m.not"],
            Data::Integer(6),
        );
        assert_result(
            &["and ?= 1", "or ?= 2", "and == 1 and or == 2"],
            Data::Boolean(true),
        );
        assert_result(
            &["android ?= 1", "notes ?= 2", "android + notes"],
            Data::Integer(3),
        );
    }

    #[test]
    fn incomplete_expressions_are_rejected() {
        for expression in [
            "(1 + 2", "()", "1 + ()", "abs(", "abs(1", "[", "[1", "[1,", "[,1]", "[1,]", "{",
            "{'a'", "{'a'}", "{'a':", "{'a':1", "{'a':1,", "{:1}", "1,", ",1", "1)", "1]", "1 2",
            "a =", "1 <", "1 >", "!", "-", "a.", ".a", "a.[0]", "a..b", "1::2",
        ] {
            let r = ExpressionParser::parse(expression.to_string());
            assert!(r.is_err(), "'{}' was parsed as {:?}", expression, r);
        }
        // Empty lists and maps are still possible.
        assert_result(&["[]"], Data::Array(Vec::new()));
        assert_result(&["{}"], Data::Map(HashMap::new()));
    }
}
