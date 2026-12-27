# Expression Datamodel

This module implements a fast and simple W3C-SCXML Datamodel.
It an expression-like, non-Turing-complete language.

It is available if feature _"RfsmExpressionModel"_ is turned on.

### Selection of Datamodel

To select this model in SCXML use `datamodel="rfsm-expression"`.

### Syntax (_DRAFT_)

```
  <expression-list>  ::= [<expression>] {";" [<expression>]}
  <expression>       ::= <sub-expression> [<operator> <expression>]
  <sub-expression>   ::= {"!" | "-" | "not"}( <data> | "(" <expression> ")" ){ "." <method> | "." <identifier> | <index-expression> }
  <data>             ::= <method> | <identifier> | <constant>
  <method>           ::= <identifier> "(" <arguments> ")"
  <index-expression> ::= "[" <expression> "]"
  <constant>         ::= "null" | <map> | <array> | <boolean> | <string> | <number>
  <map>              ::= "{" [<map-field>{ "," <map-field> } ] "}"
  <map-field>        ::= <expression> ":" <expression>
  <array>            ::= "[" <arguments> "]"
  <boolean>          ::= "true" | "false"
  
  <number>           ::= <integer> <fraction> <exponent>
  <integer>          ::= ["-"]( <digit_wo_zero>{<digit>} | <digit> ) 
  <fraction>         ::= "" | "."<digit>{<digit>}
  <exponent>         ::= "" | ("E"|"e")[+|-]<digit>{<digit>}
  <digit_wo_zero>    ::= "1" .. "9"  
  <digit>            ::= "0" | <digit_wo_zero>  

  <string>           ::= '"' { <character> } '"' | "'" { <character> } "'"
  <character>        ::= As specified in JSON: unicode character. '"', "'", '\' and control characters escaped. 
  <arguments>        ::= [ <expression>{"," <expression>} ]
  <identifier>       ::= <letter>{<letter>|<digit>}
  <operator>         ::= "?=" | "=" | "==" | "!=" | ">=" | "<=" | ">" | "<" | "*" | "%" | "+" | "-" | ":" | "/"
                         | "&" | "&&" | "and" | "|" | "||" | "or"
  <letter>           ::= "A" .. "Z" | "a" .. "z" | "_" | "$" | none-ASCII letters
```

Numbers are represented as specified in JSON.

The words `and`, `or` and `not` are operators, but they can still be used as names of members, e.g. `a.not`.
A variable can't have the name `not`.

### Usage in XML

Expressions are part of an XML document. In attributes the characters `&` and `<` have to be written as `&amp;` and
`&lt;`, otherwise the document is rejected or not valid. The words `and`, `or` and `not` avoid this:

```xml
  <transition cond="a == 1 and not In('s2')" target="s3"/>
  <transition cond="a == 1 &amp; !In('s2')" target="s3"/>
```

All examples below show the expressions without this XML encoding.

### Encoding

Expression are authored as part of the SCXML document, so the source-encoding is the same as the XML document is using.
The XML parser converts all expressions into the encoding of the RUST-runtime. We expect RUST will stick to utf-8,
so the effective structure of a string in the runtime will be utf-8-encoded.<br/>
The structure of strings is therefore not always identical to the XML source.
In particular, the length and the individual characters can be different.
Keep this in mind when performing string operations.

### Operators

The available operators and their meaning

| Operator             | Name           | Description                                                                                                          |
|----------------------|----------------|----------------------------------------------------------------------------------------------------------------------|
| `=`                  | Assignment     | The result of the right side is assigned to the left side. Left side must specify an existing writable variable.     |
| `?=`                 | Initialisation | The left side is created and initialized with the result of the right side. Left side specifies a writable variable. |                                                 |
| `==`                 | Equal          | Results to `true` if the left side is equal to the right side.                                                       |
| `!=`                 | Not Equal      | Results to `true` if the left side is _not_ equal to the right side.                                                 |
| `>=`, `<=`, `>`, `<` | Comparison     | Results to `true` if left and right satisfies the condition. Works only on two numeric or two string types, not on `null`. |
| `/`, `:`             | Division       | Works only on numeric types. Returns a Data::Double. Division by 0 is an error.                                      |
| `*`                  | Multiplication | Works only on numeric types. Returns a Data::Double if at least one operant is Double, otherwise Data::Integer.      |
| `+`                  | Aggregation    | Computes the sum for Data::Integer or Data::Double and the aggregation for Data::Map, Data::Array and Data::String.  |
| `-`                  | Minus          | Computes the difference of left and right. Works only on numeric types.                                              |
| `%`                  | Modulus        | Computes the remainder of dividing left by right. Works only on numeric types. Modulus by 0 is an error.             |
| `&`, `&&`, `and`     | And            | Results to `true` if both sides are `true`. Works only on boolean types. See note below.                             |
| `\|`, `\|\|`, `or`   | Or             | Results to `true` if at least one side is `true`. Works only on boolean types. See note below.                       |
| `!`, `not` (prefix)  | Not            | Negates the boolean expression on the right side. `not` binds weaker, see precedence below.                          |
| `-` (prefix)         | Sign           | Negates the numeric expression on the right side.                                                                    |

The result of integer operations must be in the range of a 64-bit signed integer, everything else is an error. Use a
`Data::Double` for larger numbers, e.g. `a * 2.0` instead of `a * 2`.

The right side of _And_ and _Or_ is only evaluated if the left side doesn't already define the result. So it's safe to write
`isDefined(a) & a == 1`. Assignments, methods and errors on a skipped right side have no effect.

`null` is no value and not the number 0. It can be compared with `==` and `!=`, but `<`, `<=`, `>`, `>=` and calculations
with numbers result in an error. A `<data>` without a value is `null`, use `default(count, 0) < 5` if it shall count as 0.

The precedence of the operators, starting with the strongest binding. Use brackets to force a different order.

| Operators                 | Grouping      |
|---------------------------|---------------|
| `.`, `[]`, `()`           | left to right |
| `!`, `-` (as prefix)      | right to left |
| `*`, `/`, `:`, `%`        | left to right |
| `+`, `-`                  | left to right |
| `<`, `<=`, `>`, `>=`      | left to right |
| `==`, `!=`                | left to right |
| `not`                     | right to left |
| `&`, `&&`, `and`          | left to right |
| `\|`, `\|\|`, `or`        | left to right |
| `=`, `?=`                 | right to left |

The following expression will return _true_:

```
    10 - 3 - 2 == 5 & 1 + 2 * 3 == 7
```

So `not a == b` is the same as `!(a == b)`, while `!a == b` is the same as `(!a) == b`.

As mentioned above, the "+" operator aggregates strings, arrays and maps.

If one operant is a `Data::String`, the other one is converted to a string and appended.
The following expression will return _true_:

```
    'Count: ' + 5 == 'Count: 5'
```

If the first operant is an `Data::Array` the second operant will be added to the resulting array.
If the second operant is also some array, both will be merged. <br/>
The following expression will return _true_:

```
    ['a'] + ['b'] + 'c' == ['a','b'] + ['c']
```

If the first operant is an `Data::Map` (which represents objects),
the second operant must be also a `Data::Map`, as we can't add elements without a name.<br/>
The following expression will return _true_:

```
    {'b':'abc'} + {'a':123} == {'a':123, 'b':'abc'}
```

Due to the nature of maps, identical fields are overwritten by a merge:

```
    {'a':1} == {'a':2} + {'a':1}
```

SCXML requires that only declared variables can be written. An `=` to an undefined variable will return an error.
Nevertheless, it should be possible to declare variables in the global &lt;script&gt; element.<br/>
In the ECMA-datamodel (in which the ECMA-interpreter is executed in strict mode) this is done via a _"var"_
declaration. <br/>
This expression language is not a script languages and thus has no such declaration syntax. Instead, you can use the "
Initialisation" assignment operator `?=`
to create and initialize a variable.<br/>

```
  myVar ?= [1,2,3,4]
```

SCXML also requires that system variables are read-only. To support this, the Datamodel has a "readonly" flag in each
data-element.
Assignments with `=` or `?=` to a read-only marked data or to one of its members will fail. New members can't be added.
Elements that use the name of a system variable, like `<data id="_event">` or `<foreach index="_sessionid">`, raise `error.execution`.
<br/>
There is currently no way to set this flag from the expression language.

Assignments always copy the complete content, including all elements of arrays and maps. A modification of the copy has no
influence on the original and vice versa. The following expression will return _1_:

```
  a ?= {'value':1}; b ?= a; b.value = 2; a.value
```

The same applies to all other places where a value is stored: &lt;data&gt;, the item of &lt;foreach&gt; and the values
of &lt;param&gt;, &lt;content&gt; and _namelist_.

#### Conditional (ternary) operator

The language has no ternary operator, but you can simulate it with a map. Both values are always evaluated, so both
have to be valid. For values that are possibly missing use the function `default`, see below.

```
  {true:'this is correct', false:'this is wrong'}[ condition ]
```

Example:

```
  {true:'is One', false:'is not 1'}[ A == 1 ]
```

Will return "_is not 1_" if "_A_" is not 1.

#### Expression lists

The result of an expression list is the result of the last expression. The execution stops at the first expression
that fails and the complete list results in this error. According to SCXML, the event _"error.execution"_ is placed in the
internal event queue if an expression fails.

#### Conditions

SCXML requires that conditions have no side effects. Assignments with `=` or `?=` are therefore rejected in _cond_ and
the condition fails. Use `==` to compare values.

#### Errors

If an expression fails, the expression and the reason are written to the log. For syntax errors the reason also contains
the position, for expressions with multiple lines together with the line:

```
  Script Error: a b => Operator expected before 'b' at column 3
```

An error inside an array, a map or an operand is also an error of the complete expression. So `5 / 0 == 1` is not
_false_, but an error.

### Custom Actions

Custom actions via the trait "Action" can be called like methods.

_You can call them like global functions_

```
  length("a string")
```

_Or you can call them like member-functions_<br/>
In this case, the value on which this action is called is given as first argument.
This works for all actions with at least one argument.

```
  "a string".length()
```

There are several pre-defined Actions:

| Action    | Arguments                                                                                                                                                                                          | Return Type   | Description                                                                                         |
|-----------|----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------|---------------|-----------------------------------------------------------------------------------------------------|
| abs       | One argument of type <ul><li>Data::Double</li><li>Data::Integer</li></ul>                                                                                                                          | Same as input | Computes the absolute value.                                                                        |
| length    | One argument of type <ul><li>Data::String - number of characters</li><li>Data::Array - number of items</li><li>Data::Map - number of entries</li><li>Data::Source - number of characters</li></ul> | Data::Integer | Get the length of the argument.                                                                     |
| isDefined | One argument of any kind.                                                                                                                                                                          | Data::Boolean | Technical, this checks if the argument is not `Data::Error` or `Data::None`.                        |
| indexOf   | Two arguments of type Data::String.                                                                                                                                                                | Data::Integer | Get the character index of the second string in the first one. -1, if the string was not found.     |
| toString  | One argument of any type except Data::Error                                                                                                                                                        | Data::String  | Calculates the textual representation of the argument.                                              |
| In        | One argument of type Data::String.                                                                                                                                                                 | Data::Boolean | Implements SCXML "In" function. Returns _true_, if the given state is in the current configuration. |
| log       | One argument of any type except Data::Error                                                                                                                                                        | Data::None    | Writes the textual representation of the argument to the log.                                       |
| default | Two arguments of any type | Same as one of the arguments | Returns the first argument. If it is undefined, `null` or its evaluation fails, the second one is returned. |
| toNumber | One argument of type Data::String, Data::Integer or Data::Double | Data::Integer or Data::Double | Converts text to a number, spaces at the start and end are ignored. Any other text is an error. |
| parseJson | One argument of type Data::String | Depends on the text | Converts JSON to the matching value. The text is never executed. Illegal JSON is an error. |
| keys | One argument of type Data::Map | Data::Array | Get the names of all entries, in alphabetical order. |
| contains | Two arguments. The first one is of type <ul><li>Data::String - searches for some text</li><li>Data::Array - searches for an item</li><li>Data::Map - searches for the name of an entry</li></ul> | Data::Boolean | Returns _true_, if the first argument contains the second one. |
| substring | One argument of type Data::String and one or two positions | Data::String | Get the characters from the first position up to, but not including, the second one or the end of the text. Positions start with 0, negative ones are an error. |
| split | Two arguments of type Data::String | Data::Array | Splits the first text at each occurrence of the second one. If the second one is empty, the result contains the single characters. |
| round | One argument of type <ul><li>Data::Double</li><li>Data::Integer</li></ul> | Data::Integer | Get the nearest integer, `2.5` results in `3` and `-2.5` in `-3`. |
| floor | One argument of type <ul><li>Data::Double</li><li>Data::Integer</li></ul> | Data::Integer | Get the largest integer that is not greater than the argument, `-2.1` results in `-3`. |
| min, max | Any number of arguments of type Data::Integer or Data::Double, or one Data::Array with such items | Same as the selected number | Get the smallest or largest number. |

Custom actions with the same name replace the pre-defined ones.

#### Missing values and conversions

Use `default` for values that are possibly missing:

```
  default(_event.data.count, 0) + 1
```

Values of &lt;param&gt; that are received by HTTP are always text, and JSON inside &lt;content&gt; is not converted.
Use `toNumber` and `parseJson` to convert them. A failed conversion is an error, with `default` you can replace it:

```
  toNumber(_event.data.count) * 2
  default(toNumber(_event.data.count), 0)
  parseJson(_event.data).list[0]
```

A &lt;foreach&gt; on a map provides only the values. Use `keys` to get the names in a well-defined order:

```xml
  <foreach array="keys(m)" item="name">
    <log expr="name + ' = ' + m[name]"/>
  </foreach>
```

### Control Structures

This Expression Language has no control-structures like a script language.<br/>
For If/For/While constructs use the SCXML Executable Content elements with this functionality.
