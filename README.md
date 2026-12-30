# Finite State Machine (FSM) Implementation in Rust

[![Test Status](https://github.com/BWeng20/rFSM/actions/workflows/rust.yml/badge.svg)](https://github.com/BWeng20/rFSM/actions/workflows/rust.yml) [![Rust-Clippy](https://github.com/BWeng20/rFSM/actions/workflows/rust-clippy.yml/badge.svg)](https://github.com/BWeng20/rFSM/actions/workflows/rust-clippy.yml)

![logo](logo.svg)

This project implements an embeddable and extensible Harel Statechart interpreter for _State Chart XML_ (SCXML), according to the
[W3C Recommendation](https://www.w3.org/TR/scxml/). Multiple state machines can be loaded and executed in parallel at runtime and
communicate internally or externally via events. A datamodel can be used to maintain data and execute business logic.

FSMs can also be executed inside a web page by WebAssembly, see [wasm](wasm/README.md). For details of the implementation, see [SW Design](SW_Design.md).

For a Java version of the same implementation see [javaFSM](https://github.com/BWeng20/javaFSM).<br>
Both versions have the same features and API and can in fact work together.\
The [Trace Client](#trace-client) of javaFSM, which also contains its editor, can be used with this project.


<!-- TOC -->
### Content
* [Installation](#installation)
* [Demonstration](#demonstration)
  * [Web Page](#web-page)
  * [Standalone with Trace Client](#standalone-with-trace-client)
* [Crate Features](#crate-features)
* [Event I/O Processors](#event-io-processors)
* [Program Arguments](#program-arguments)
* [About SCXML Files](#about-scxml-files)
* [Tracer](#tracer)
  * [Trace Server](#trace-server)
  * [Access of Uploaded FSMs](#access-of-uploaded-fsms)
  * [Trace Client](#trace-client)
* [How To Use](#how-to-use)
  * [Provided Datamodel Implementations](#provided-datamodel-implementations)
  * [Custom Actions](#custom-actions)
* [Tests](#tests)
<!-- TOC -->

## Installation

To use the library in your own program, add the [crate](https://crates.io/crates/ruFsm) to your project:

```
cargo add ruFsm
```

In the code, the library is called `rufsm`, see [How To Use](#how-to-use) and the [API documentation](https://docs.rs/ruFsm).
Optional parts are activated by [features](#crate-features).

To execute SCXML files without an own program, install the tool `rufsm`, here with the [trace server](#trace-server):

```
cargo install ruFsm --bin rufsm --features TraceServer
rufsm -trace:port 4711 light.scxml
```

All arguments and the other programs are described in [Program Arguments](#program-arguments).

## Demonstration

Both demos execute the same FSM, a traffic light: [light.scxml](wasm/demo/light.scxml). The event `switch` turns it on and off, `car` counts
the cars while it is on. The colors change by delayed events.

### Web Page

The [demo page](wasm/demo/index.html) executes the FSM inside the browser, by WebAssembly.

1. Install the needed tools once:
   ```
   rustup target add wasm32-unknown-unknown
   cargo install wasm-bindgen-cli --version 0.2.131
   ```
2. Build the WebAssembly module in the folder `wasm`. The result is written to `wasm/pkg`:
   ```
   cd wasm
   cargo build --release --target wasm32-unknown-unknown
   wasm-bindgen --target web --out-dir pkg target/wasm32-unknown-unknown/release/rufsm_web.wasm
   cd ..
   ```
3. Browsers don't load modules from the disk, so start a web server in the root folder of this project. Any one will do, e.g. the one of Python:
   ```
   python -m http.server 8000 --bind 127.0.0.1
   ```
4. Open http://127.0.0.1:8000/wasm/demo/ and press "Start".

The page shows the active states and the traces, and has a button for each event of the FSM. You can also evaluate expressions,
e.g. `cars + rounds`. To try your own FSM, change the SCXML text and press "Start" again.

The [Trace Client](#trace-client) can show the FSM of the page as diagram: [start it](#trace-client) without an address, press
"Wait for a browser", then "Connect" in the page.

### Standalone with Trace Client

Here the `rufsm` tool executes the FSM and the [Trace Client](#trace-client) shows and controls it. The client needs Java 21 or newer.

1. Start the FSM with the [trace server](#trace-server):
   ```
   cargo run --features TraceServer --bin rufsm -- -trace:port 4711 wasm/demo/light.scxml
   ```
2. Start the client in a second terminal, on Linux and macOS with
   ```
   tools/trace-client.sh 127.0.0.1:4711
   ```
   and on Windows with
   ```
   powershell -ExecutionPolicy Bypass -File tools/trace-client.ps1 127.0.0.1:4711
   ```
   The scripts download the client at the first start.
3. Enter `switch` as event and press "Send". The diagram shows how the active state changes.

"Pause" and "Step" execute the FSM step by step, and "Evaluate" shows the data, e.g. `cars`. With "Upload..." you can start your own FSMs.

## Crate Features

| Name                      | Description                                                                                             | Related Crates         | Impact on Size<br/>of Release Build [^1] |
|---------------------------|---------------------------------------------------------------------------------------------------------|------------------------|------------------------------------------|
| ECMAScriptModel           | Adds an ECMAScript datamodel implementation.                                                            | boa_engine, serde_json | + ~ 12.66 MiB                            |
| xml                       | Enables reading SCXML (XML) files.                                                                      | quick-xml, ureq, url   | + ~ 3.42 MiB                             |
| RfsmExpressionModel       | Adds a datamodel implementation based on the internal Expression Engine.                                | serde_json             | + ~ 0.31 MiB                             |
| serializer                | Support for reading/writing FSMs in a binary property format – as an alternative to XML.                |                        | + ~ 0.16 MiB                             |
| BasicHttpEventIOProcessor | Exchanges events by HTTP, see [Event I/O Processors](#event-io-processors).                              | rocket, ureq, url, serde_json | + ~ 6.11 MiB                             |
| WebSocketEventIOProcessor | Exchanges events with FSMs of other programs by WebSocket or Unix domain sockets, see [Event I/O Processors](#event-io-processors). | tokio-tungstenite, serde_json, hmac, sha2, socket2 | + ~ 1.08 MiB                             |
| json-config               | `rufsm-test` can read configurations in JSON.                                                          | serde_json             | ~ 0 MiB                                  |
| yaml-config               | `rufsm-test` can read configurations in YAML.                                                          | yaml-rust              | ~ 0 MiB                                  |
| EnvLog                    | Uses the `env_logger` crate as a logging backend. Otherwise, `std::println` is used.                    | env_logger             | + ~ 1.17 MiB                             |
| Trace_Method              | Only to debug the FSM runtime itself: traces its method calls. Has to be activated explicitly.          |                        | [^2]                                     |
| Trace_State               | Enables tracing of state changes in the FSM.                                                            |                        | [^2]                                     |
| Trace_Event               | Enables tracing of events in the FSM.                                                                   |                        | [^2]                                     |
| Trace_Records             | Adds structured traces for programs, see [Tracer](#tracer). Includes `Trace_State` and `Trace_Event`.   | serde, serde_json      | + ~ 0.04 MiB                             |
| TraceServer               | Adds a WebSocket server to monitor and control the sessions, started by `-trace:port`, see [Trace Server](#trace-server). Includes `Trace_Records` and `xml`. | tokio-tungstenite      | + ~ 4.46 MiB, ~ 1.03 MiB if `xml` is already used |
| Debug_Reader              | Enables extensive debug output for the SCXML reader. _Don't use it!_                                    |                        |                                          |
| Debug                     | Enables additional internal debug output. _Don't use it!_                                               |                        |                                          |

[^1]: Features share dependencies, so the resulting binary size of combined features is smaller than the sum of individual features.

[^2]: Each of these trace features increases the release binary size by 0.03 to 0.05 MiB.

The trace features must also be activated at runtime via the trace mode. If none of them is enabled, the tracer module is completely excluded from the build.

A minimal build with `RfsmExpressionModel` and `serializer` (reads FSMs from binary `.rfsm` files) has approximately **1.4 MiB**.

## Event I/O Processors

Event I/O Processors transport the events of `<send>` to other sessions or programs. These are supported:

| Processor            | `type` of `<send>`                                                   | Receivers                                                                                                                | Needed Feature              |
|----------------------|----------------------------------------------------------------------|--------------------------------------------------------------------------------------------------------------------------|-----------------------------|
| SCXML                | none, `scxml` or `http://www.w3.org/TR/scxml/#SCXMLEventProcessor`   | The own session, its parent, invoked sessions and other sessions of the same program                                     | always available            |
| SCXML with WebSocket | the same                                                             | Also FSMs of other programs, by WebSocket or [Unix domain socket](doc/EventProtocol.md#domain-sockets) (also on Windows) | `WebSocketEventIOProcessor` |
| Basic HTTP           | `basichttp` or `http://www.w3.org/TR/scxml/#BasicHTTPEventProcessor` | FSMs and all other programs with an HTTP server                                                                          | `BasicHttpEventIOProcessor` |

**Selection:** at runtime, the attribute `type` (or `typeexpr`) of each `<send>` selects the processor. Without it, the SCXML processor is used.
WebSocket has no own type, here the SCXML processor decides by the target:

```xml
<!-- SCXML: to the own session, to the parent and to an FSM of another program -->
<send event="next"/>
<send target="#_parent" event="next"/>
<send target="ws://127.0.0.1:5600/light" event="next"/>

<!-- Basic HTTP -->
<send type="basichttp" target="http://127.0.0.1:5555/scxml/1" event="next"/>
```

If the type is unknown or its feature is missing, the sender gets `error.execution`. The same happens for `ws:` targets without the feature.
If the event can't be delivered, the sender gets `error.communication`.

**Receiving:** the system variable `_ioprocessors` contains the available processors and the address of the session for each of them,
e.g. `_ioprocessors['basichttp'].location`.

+ **SCXML:** the receiver can answer with `targetexpr="_event.origin"`. In the FSM server, sessions of different [runs](SW_Design.md#packages-and-runs)
  can only reach each other by WebSocket or HTTP.
+ **WebSocket:** other programs can only send events first if the option `-ws:port` is set. In `ws://127.0.0.1:5600/light`, `light` is the file name
  without its extension, the name of a package of the FSM server or an own name, e.g. `rufsm -ws:port 5600 light=main.scxml`.
  [Unix domain sockets](doc/EventProtocol.md#domain-sockets) are faster, but only work on the same computer. They are also available on Windows.
  For details see [Event Protocol](doc/EventProtocol.md).
+ **Basic HTTP:** if the feature is active, the HTTP server is always started, by default at port 5555 (see `-http:port`). It only accepts connections of the
  same computer. The number in the address is the session id. There is no `_event.origin`.

**In your own programs,** the constructor of `FsmExecutor` decides which processors are available:

| Function                   | Processors                                                                              |
|----------------------------|-----------------------------------------------------------------------------------------|
| `new_without_io_processor` | Only SCXML                                                                              |
| `new_with_io_processor`    | All of the active features, with default options                                        |
| `new_with_options`         | All of the active features, with options like `"http:port"` and `"ws:port"`. Used by the `rufsm` tool. |

Own processors implement the trait [EventIOProcessor](src/event_io_processor/mod.rs) and are added by `FsmExecutor::add_processor` before the FSM is started.
Their `get_types` returns the values of `type` that select them. In [web pages](wasm/README.md), Basic HTTP is not available.

## Program Arguments

Arguments of the `rufsm` tool, which executes FSMs:

| Argument                    | Description                                                                                                                                                                                                                                                                                                                                                                                                                   | Default  | Needed Feature                                        |
|-----------------------------|-------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------|----------|-------------------------------------------------------|
| `[<name>=]<file> ...`       | The FSMs to start, optionally with an own name. Optional if `-trace:port` is used.                                                                                                                                                                                                                                                                                                                                            |          | `xml` for SCXML files, `serializer` for `.rfsm` files |
| `-trace <mode>`             | What is printed in traces: `states`, `events` or `all`. `methods` is only for debugging the FSM runtime itself and needs `Trace_Method`.                                                                                                                                                                                                                                                                                      | `states` | any `Trace_*`                                         |
| `-includePaths <paths>`     | Folders to search for included files, separated by `;` on Windows and `:` on other systems.                                                                                                                                                                                                                                                                                                                                   |          | `xml`                                                 |
| `-datamodel:ecma:strict`    | Executes ECMAScript in strict mode.                                                                                                                                                                                                                                                                                                                                                                                           | off      | `ECMAScriptModel`                                     |
| `-error:limit <number>`     | Maximal number of `error.execution` events that a session gets before it waits for the next external event. 0 means no limit. This stops endless loops, e.g. if an error handler fails itself. If the limit is exceeded, a warning is logged and further errors are ignored until the session handles an event from outside. In your own programs, use `FsmExecutor::set_global_options_from_arguments` with `"error:limit"`. | 10       |                                                       |
| `-http:port <number>`       | Port of the HTTP server. 0 means any free port. If the port is already in use, the tool stops with an error, so programs that run at the same time need different ports. In your own programs, use `FsmExecutor::new_with_options` with `"http:port"`.                                                                                                                                                                        | 5555     | `BasicHttpEventIOProcessor`                           |
| `-http:timeout <seconds>`   | Maximal time to send an event by HTTP, including the time to wait for the answer. 0 means no limit. If the time is exceeded, the sending session gets `error.communication`.                                                                                                                                                                                                                                                  | 10       | `BasicHttpEventIOProcessor`                           |
| `-ws:port <number or path>` | Receives events of other programs by WebSocket or a domain socket, see [Event Protocol](doc/EventProtocol.md).                                                                                                                                                                                                                                                                                                                | off      | `WebSocketEventIOProcessor`                           |
| `-ws:token <text>`          | Token for connections from and to other programs.                                                                                                                                                                                                                                                                                                                                                                             |          | `WebSocketEventIOProcessor`                           |
| `-trace:port <number>`      | Starts the [trace server](#trace-server). 0 means any free port.                                                                                                                                                                                                                                                                                                                                                              | off      | `TraceServer`                                         |
| `-trace:token <text>`       | Clients of the trace server have to log in with this token.                                                                                                                                                                                                                                                                                                                                                                   |          | `TraceServer`                                         |
| `-access:folders <paths>`   | Folders [uploaded FSMs](#access-of-uploaded-fsms) can use, separated like `-includePaths`, or `all`.                                                                                                                                                                                                                                                                                                                          | none     | `TraceServer`                                         |
| `-access:web <list>`        | Web addresses uploaded FSMs can load from, separated by commas, or `all`.                                                                                                                                                                                                                                                                                                                                                     | none     | `TraceServer`                                         |
| `-access:events <list>`     | Programs on other computers uploaded FSMs can send events to, separated by commas, or `all`.                                                                                                                                                                                                                                                                                                                                  | none     | `TraceServer`                                         |

The other programs:

| Program        | Description                                   | Arguments                                                               |
|----------------|-----------------------------------------------|-------------------------------------------------------------------------|
| `scxml_to_fsm` | Converts an SCXML file to a binary file. Needs `xml` and `serializer`.| `<scxml-file> <rfsm-file>`, `-includePaths`                             |
| `rufsm-test`   | Executes tests, see [Tests](#tests).           | Test files, `-trace`, `-includePaths`, `-withoutThreads` (uses a `HostLoop`) |
| `rufsm-eval`   | Evaluates expressions of the expression language. Needs `ExpressionEngine`. | `<expression> ...`, there are no options                            |

## About SCXML Files

FSMs typically remain small, but XML parsing is costly. As an alternative, this crate provides a platform-independent binary format with
zero dependencies and a small codebase, and it's much faster. Convert your SCXML files with the tool `scxml_to_fsm`, which needs the
features `xml` and `serializer`. Then you can build your program with `serializer` and without `xml`.
The same document always creates the same file, also with the converter of [javaFSM](https://github.com/BWeng20/javaFSM).

## Tracer

The Tracer module can be used to monitor the FSM. The default-tracer simply prints the traced actions, the enum
[TraceMode](src/tracer/mod.rs) controls which ones. With the feature `Trace_Records`, programs can get
[structured traces](SW_Design.md#structured-traces).

### Trace Server

With the trace server, clients can monitor and control running FSMs, see [Trace Protocol](doc/TraceProtocol.md). It is not active by default,
two things are needed:

1. **Build with the feature `TraceServer`.** It is not part of the default features. Without it, the tool reports `Unknown option '-trace:port'`.
2. **Start the `rufsm` tool with the option `-trace:port <number>`.** Without this option, no server is started.

```
cargo run --features TraceServer --bin rufsm -- -trace:port 4711 light.scxml
```

Now a client, e.g. the [Trace Client](#trace-client), can connect to `127.0.0.1:4711`. The option `-trace` is not needed, it only selects what is printed.

Clients can also upload and start FSMs. So without a file, the tool works as an FSM server and waits for clients:

```
cargo run --features TraceServer --bin rufsm -- -trace:port 4711
```

In your own programs, start it by `TraceServer::start`, see [SW Design](SW_Design.md#traceserver). To upload and start FSMs, it needs an
[FsmServer](src/fsm_server.rs).

### Access of Uploaded FSMs

FSMs that are specified as argument can use all files and web addresses. Uploaded FSMs, and all FSMs invoked by them, are limited:

| Access                                          | Allowed by default                                                  | Option to allow more                       |
|-------------------------------------------------|---------------------------------------------------------------------|--------------------------------------------|
| Files: scripts, data, includes and invoked FSMs | Files of the uploaded package and of the folders of `-includePaths` | `-access:folders <paths>`                  |
| The same from the web                           | None                                                                | `-access:web https://example.com/scripts/` |
| Events by [WebSocket or domain socket](doc/EventProtocol.md) | Programs on the same computer                          | `-access:events ws://example.com:5600`     |
| Events by HTTP                                  | Servers on the same computer                                        | `-access:events https://example.com/events/` |

Several addresses are separated by commas, use quotes in this case. An address of the web allows all addresses that start with it. All three
options accept `all`. Answers to an event received by WebSocket or domain socket are always possible as long as the other program is connected.

CPU time, memory and custom actions are not limited. In your own program, use `FsmServer::with_upload_limits` with
[AccessLimits](src/access_limits.rs). Own Event I/O Processors have to call `AccessLimits::check_event_target` themselves.
The FSMs of a [web page](wasm/README.md) have no limits, except those of the browser.

### Trace Client

The Trace Client of [javaFSM](https://github.com/BWeng20/javaFSM) provides a user interface for the [trace server](#trace-server).
It needs Java 21 or newer. Start it on Linux and macOS with

```
tools/trace-client.sh 127.0.0.1:4711
```

and on Windows with

```
powershell -ExecutionPolicy Bypass -File tools/trace-client.ps1 127.0.0.1:4711
```

The scripts check the Java version (`JAVA_HOME` first, then the path) and download the client from the release of javaFSM to the folder `tools`
if it is missing. You can also [download](https://github.com/BWeng20/javaFSM/releases/download/v1.0.0/fsm-trace-client.jar) it yourself and
start it with `java -jar fsm-trace-client.jar 127.0.0.1:4711`.

The address is optional, it can also be entered in the window, together with the token if the server needs one. The client

+ shows all sessions, their traces and a diagram with the active states,
+ sends events, evaluates expressions, pauses sessions, executes them step by step and cancels them,
+ uploads FSMs with all files they need, starts, stops and restarts them.

To use it for FSMs in a [web page](wasm/README.md), press "Wait for a browser" and connect the page to `ws://127.0.0.1:4712`.

To try a modified FSM, press "Upload..." again. The running FSM is then replaced by the new version. If the new version has errors,
they are shown and the old one continues.

The jar contains the client, its libraries (their licenses are in `META-INF/licenses`) and the converter of javaFSM for binary files.\
The sources are part of [javaFSM](https://github.com/BWeng20/javaFSM), subproject `javaFSM-traceClient` (folder `ui`).

## How To Use

FSMs are normally embedded inside other software to control a workflow: transitions and states trigger operations of the business logic.
In hard-coded FSMs, these are method calls that are linked at compile-time. This crate loads FSMs at runtime, so the binding has to be dynamic.
SCXML defines a _Datamodel_ for this purpose, which executes the scripts and expressions. You can bind your business logic

+ by [Custom Actions](#custom-actions), the simpler approach, or
+ by your own implementation of the trait `Datamodel`, e.g. to trigger the business logic of a huge project in some optimized way.
  Add it with the function `rufsm::fsm::register_datamodel`.

Each Datamodel has a unique identifier that is selected in the SCXML source. So one binary can contain multiple implementations and use them in
parallel in different FSMs. You can find some examples inside the folder [examples](examples).

Normally each session has its own thread. If your program can't use threads or shall not wait, see [Sessions without Threads](SW_Design.md#sessions-without-threads).

### Provided Datamodel Implementations

+ ECMAScript-Datamodel, use `datamodel="ecmascript"`. Available if feature _"ECMAScriptModel"_ is turned on.<br/>
  System variables like `_event` and their members are read-only, attempts to change them raise `error.execution`. Only the content of `_event.data` can be changed.
+ The Null-Datamodel, use `datamodel="null"`. Also used if there is no attribute `datamodel`.<br/>
  It has no data, scripts or expressions, conditions support only a single `In('stateId')`. Elements like `<raise>`, `<if>`, `<send>` and `<cancel>` work, `<log>` prints `expr` as it is written.
  `<script>`, `<assign>`, `<foreach>` and attributes with expressions, e.g. `eventexpr`, raise `error.execution`.
+ Internal Expression Engine Datamodel, use `datamodel="rfsm-expression"`. Available if feature _"RfsmExpressionModel"_ is turned on.

The ECMAScript-Datamodel is based on boa-engine and results in a huge binary. If you need only basic logic in your scripts, use
`rfsm-expression` instead, see [Expression-Engine-Readme](src/expression_engine/README.md).

### Custom Actions

You can use the trait `Action` to add custom functions to the FSM. They have full access to the data and states of the FSM.
Each FSM instance can have a different set of Actions, child-sessions inherit them.

With the ECMAScript- or RfsmExpression-Datamodel, Actions can be called like normal methods.
Arguments and return values are converted from and to script values, see enum `Data` for supported data-types.

## Tests

Basic functions are covered by unit tests, their current status is shown at the top of this page. More complex tests are done by scripts that
execute SCXML files provided by the W3C. Currently, the project passes all 160 mandatory automated tests of the W3C test-suite, see
[Test Readme](tests/w3c/README.md) and [Test Report](tests/w3c/REPORT.MD).

> [!NOTE]
> ### Not conformant or not implemented features of the W3C recommendation
>
> + XML inside &lt;content> is not handled according to _[content_and_namespaces](doc/W3C_SCXML_2024_07_13/index.html#content_and_namespaces)_. The content inside &lt;content> is not interpreted and send to the receiver unmodified.
> + The number of _error.execution_ events without waiting for an external event is limited (by default 10, see option `-error:limit`). According to W3C, errors that cause new errors are an endless loop.
> + BasicHTTP Event I/O processor doesn't set the '_event.raw' member, that is needed for optional tests 178, 509, 518, 519, 520 and 534.
