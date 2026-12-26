# Expression Datamodel

This module implements a fast and simple W3C-SCXML Datamodel.
It an expression-like, non-Turing-complete language.

It is available if feature _"RfsmExpressionModel"_ is turned on.

### Selection of Datamodel

To select this model in SCXML use `datamodel="rfsm-expression"`.

### Syntax (_DRAFT_)

```
  <expression-list>  ::= <expression> {";" <expression>}
  <expression>       ::= <sub-expression> [<operator> <expression>]
  <sub-expression>   ::= {"!" | "-"}( <data> | "(" <expression> ")" ){ "." <method> | "." <identifier> | <index-expression> }
  <data>             ::= <method> | <identifier> | <constant>
  <method>           ::= <identifier> "(" <arguments> ")"
  <index-expression> ::= "[" <sub-expression> "]"
  <constant>         ::= "null" | <map> | <array> | <boolean> | <string> | <number>
  <map>              ::= "{" [<map-field>{ "," <map-field> } ] "}"
  <map-field>        ::= <sub-expression> ":" <sub-expression>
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
  <arguments>        ::= [ <sub-expression>{"," <sub-expression>} ]
  <identifier>       ::= <letter>{<letter>|<digit>}
  <operator>         ::= "?=" | "=" | "==" | "!=" | ">=" | "<=" | ">" | "<" | "*" | "%" | "+" | "-" | ":" | "/" | "&" | "|"
  <letter>           ::= "A" .. "Z" | "a" .. "z" | "_"  
```

Numbers are represented as specified in JSON.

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
| `>=`, `<=`, `>`, `<` | Comparison     | Results to `true` if left and right satisfies the condition. Works only on two numeric or two string types.          |
| `/`, `:`             | Division       | Works only on numeric types. Returns a Data::Double. Division by 0 is an error.                                      |
| `*`                  | Multiplication | Works only on numeric types. Returns a Data::Double if at least one operant is Double, otherwise Data::Integer.      |
| `+`                  | Aggregation    | Computes the sum for Data::Integer or Data::Double and the aggregation for Data::Map and Data::Array.                |
| `-`                  | Minus          | Computes the difference of left and right. Works only on numeric types.                                              |
| `%`                  | Modulus        | Computes the remainder of dividing left by right. Works only on numeric types. Modulus by 0 is an error.             |
| `&`                  | And            | Results to `true` if both sides are `true`. Works only on boolean types. See note below.                             |
| `\|`                 | Or             | Results to `true` if at least one side is `true`. Works only on boolean types. See note below.                       |
| `!` (prefix)         | Not            | Negates the boolean expression on the right side.                                                                    |
| `-` (prefix)         | Sign           | Negates the numeric expression on the right side.                                                                    |

The right side of `&` and `|` is only evaluated if the left side doesn't already define the result. So it's safe to write
`isDefined(a) & a == 1`. Assignments, methods and errors on a skipped right side have no effect.

The precedence of the operators, starting with the strongest binding. Use brackets to force a different order.

| Operators                 | Grouping      |
|---------------------------|---------------|
| `.`, `[]`, `()`           | left to right |
| `!`, `-` (as prefix)      | right to left |
| `*`, `/`, `:`, `%`        | left to right |
| `+`, `-`                  | left to right |
| `<`, `<=`, `>`, `>=`      | left to right |
| `==`, `!=`                | left to right |
| `&`                       | left to right |
| `\|`                      | left to right |
| `=`, `?=`                 | right to left |

The following expression will return _true_:

```
    10 - 3 - 2 == 5 & 1 + 2 * 3 == 7
```

As mentioned above, the "+" operator aggregates arrays and maps.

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

The language has no ternary operator, but you can simulate it with a map:

```
  {true:'this is correct', false:'this is wrong'}[ condition ]
```

Example:

```
  {true:'is One', false:'is not 1'}[ A == 1 ]
```

Will return "_is not One_" if "_A_" is not 1.

#### Expression lists

The result of an expression list is the result of the last expression. The execution stops at the first expression
that fails and the complete list results in this error. According to SCXML, the event _"error.execution"_ is placed in the
internal event queue if an expression fails.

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

### Control Structures

This Expression Language has no control-structures like a script language.<br/>
For If/For/While constructs use the SCXML Executable Content elements with this functionality.
