![logo](logo.svg)

# The Software Design

This project executes state machines (FSMs) that are written in SCXML, the W3C format for Harel statecharts. It is a library that is
embedded in an application. How to use it is described in the [README](README.md), this document explains how it is built.

The application uses it in three steps:

1. **Load:** a file with the FSM is read and converted to a model of states and transitions.
2. **Start:** the FSM is started as a _session_. Each session has its own data and its own active states, so the same file can be started
   several times. Sessions run in parallel and can start other ones by `<invoke>`.
3. **Exchange events:** the session waits for events, from the application, from other sessions or from other programs. An event can trigger
   transitions, and these can execute scripts, change data or send events. The session ends if it reaches a final state or is cancelled.

The FSM itself only implements the algorithm of the W3C. Everything else is connected by interfaces, so an application can also add
its own implementations:

+ **[Datamodel](#datamodel):** keeps the data of a session and executes its scripts and conditions, e.g. in ECMAScript.
+ **Event I/O Processor:** transports events to other sessions or programs.
+ **[Tracer](#traces):** is informed about everything that happens in a session. Tools use it to monitor and control sessions.
+ **[Custom Actions](README.md#custom-actions):** functions of the application that can be called by scripts.

Each session is executed by [its own thread](#sessions-with-threads). Alternatively, the thread of the application
[executes all sessions](#sessions-without-threads), as in [web pages](#web-pages).

<!-- TOC -->
* [Structure of the Main Crate](#structure-of-the-main-crate)
* [Details](#details)
  * [Datamodel](#datamodel-)
  * [Sessions with Threads](#sessions-with-threads)
  * [Sessions without Threads](#sessions-without-threads)
  * [Timers](#timers)
  * [Packages and Runs](#packages-and-runs)
  * [Traces](#traces)
    * [Features](#features)
    * [Printed Traces](#printed-traces)
    * [Structured Traces](#structured-traces)
    * [TraceServer](#traceserver)
  * [Web Pages](#web-pages)
  * [Internal FSM Data Management](#internal-fsm-data-management)
  * [Logging](#logging)
  * [Manual Tests](#manual-tests)
  * [Automated Testing](#automated-testing)
<!-- TOC -->

## Structure of the Main Crate

The parts of the Rust crate `ruFsm` and their relations. The same crate is used by native programs and, inside the WebAssembly module, by
[web pages](#web-pages).

```mermaid
---
title: Structure of the Main Crate ruFsm
config:
  layout: elk
  look: handDrawn
  theme: neutral
---
erDiagram
    XML }o--|| Reader : "parsed by"
    RFSM }o--|| Reader : "parsed by"
    Reader ||--o{ Fsm : creates

    FsmServer ||--|| FsmExecutor : "starts FSMs by"
    FsmExecutor ||--o{ Fsm : manages
    HostLoop |o--|| FsmExecutor : "executes sessions of"
    FsmExecutor ||..o{ EventIOProcessor : manages

    Fsm ||..|| Datamodel : calls
    Fsm }o..o{ EventIOProcessor : "sends events by"
    Datamodel }o..o{ EventIOProcessor : references
    Fsm ||..|| Tracer : "reports to"

    Tracer }o--o| TraceHistory : "adds traces to"
    TraceServer ||--o{ TraceConnection : "creates for each client"
    TraceConnection }o--|| TraceHistory : "reads traces of"
    TraceConnection }o--o| FsmServer : controls
```

| Part                 | Description                                                                                                                                                                     |
|----------------------|---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------|
| `XML`, `RFSM`        | The files with the FSMs: SCXML or the binary format.                                                                                                                            |
| `Reader`             | Creates the model of the FSM from a file. SCXML is parsed by a SAX parser (crate `quick-xml`), see [scxml_reader](src/scxml_reader.rs) and [serializer](src/serializer/mod.rs). |
| `Fsm`                | The model of one FSM and the algorithm that executes it, see [fsm](src/fsm.rs).                                                                                                 |
| `Datamodel`          | The data of a session and the engine for its scripts, see [Datamodel](#datamodel).                                                                                              |
| `FsmExecutor`        | Starts and manages all active sessions, see [fsm_executor](src/fsm_executor.rs).                                                                                                |
| `FsmServer`          | Optional. Keeps uploaded packages, starts, stops and restarts them, see [Packages and Runs](#packages-and-runs).                                                                |
| `HostLoop`           | Optional. Replaces the threads of the sessions, see [Sessions without Threads](#sessions-without-threads).                                                                      |
| `EventIOProcessor`   | Sends and receives events: between sessions (SCXML), by HTTP or WebSocket.                                                                                                      |
| `Tracer`, `Trace...` | Optional. Monitor and control the sessions, see [Traces](#traces).                                                                                                              |

## Details

The Fsm implements the algorithm described in the W3C Recommendation.

Names from the W3C pseudo-code-algorithm are kept were feasible and not converted to Rust-like snake case.
These methods are marked with "_#[allow(non_snake_case)]_" to suppress warnings.

### Datamodel 

All scripts and conditional expressions are executed by the Datamodel. W3C defines that implementations may freely choose the script language to support.

SCXML defines an API to _"storing, reading, and modifying a set of data that is internal to the state machine"_.
See the [Datamodel trait](src/datamodel/mod.rs) for details.

The crate contains these Datamodel implementations:
+ [ECMAScript-Datamodel](src/datamodel/ecma_script.rs)</br>
  Integrated if feature "ECMAScriptModel" is active. It uses [boa-engine](https://boajs.dev/). Boa claims to have a ~75% conformance to the
  Standard. So don't expect to have 100% JavaScript here. You can check the requirements for ECMA in SCXML [here](https://www.w3.org/TR/scxml/#ecma-profile)
+ [Expression-Engine-Datamodel](src/datamodel/expression_engine.rs)
  A datamodel based on a fast expression like language. 
+ The _"Nulldatamodel"_</br>
  The mandatory Null-Datamodel is a dummy implementation with no real functionality.
  It's only here because W3C requires it.

In [web pages](#web-pages) (WebAssembly), the crate [wasm](wasm/README.md) replaces the ECMAScript-Datamodel by [its own one](wasm/src/browser_script.rs).
It doesn't contain boa-engine, instead the JavaScript engine of the browser executes the scripts and expressions:
+ The crate registers its factory for `ecmascript` by `register_datamodel`, so the same SCXML files can be used. The FSM itself only knows the trait `Datamodel`.
+ Each session has its own variables. They stay JavaScript values and are only converted to `Data` if they leave the scripts, e.g. in events.
+ The scripts are executed by `eval` inside a [scope](wasm/src/scope.js) that finds the variables of the session first, then the ones of the browser.
  So scripts can use all functions of the browser, see [Limits](wasm/README.md#limits).

The other Datamodels are the same in web pages.

### Sessions with Threads

By default, each session is executed by its own worker thread. The model of the FSM is moved to this thread.
Events are sent to the external event-queue of the session, a `BlockingQueue` that uses a channel. The thread sleeps until an event arrives.

The main loop is [Fsm::execute_turn](src/fsm.rs). It is the same with and without threads: it either waits for events or returns as soon as there
is nothing to do.

### Sessions without Threads

If your program can't use threads or shall not wait, e.g. in a [web page](#web-pages), use a [HostLoop](src/host_loop.rs).
It executes all sessions of an executor inside your own thread, each time you call `run`:

```rust
let mut executor = FsmExecutor::new_without_io_processor();
let mut host = HostLoop::new(&executor);
let session = executor.execute("light.scxml", ActionWrapper::new(), TraceMode::NONE)?;
session.sender.send(Box::new(Event::new_simple("next")))?;
// Works for at most 10ms. Returns the time until the next delayed event.
let next_call = host.run(Duration::from_millis(10));
```

Call `run` again after the returned time and after each event you send. An endless loop of transitions doesn't block the other sessions,
but an endless script does.

### Timers

Delayed events (`<send>` with a delay) are managed by the [Timers](src/timers.rs) of the session: a list of actions, sorted by the time they are due.
`<cancel>` removes the action from the list. If the session ends, the whole list is discarded. Changes of the system clock don't affect the delays.

Who waits for the next action depends on how the session is executed:

+ **With threads:** each session has its own timer thread, started with the first delayed event. It sleeps until the next action is due and executes it.
+ **[Without threads](#sessions-without-threads):** no timer thread is started and rFSM never waits. Instead, `HostLoop::run`
  1. executes all due actions of all sessions, in the order of their time. This puts the events into the queues of the sessions,
  2. executes the sessions,
  3. returns the time until the next action of all sessions is due, or `None` if there is none.

  So your program needs only one timer for all sessions. It has to call `run` again after the returned time, otherwise the events are late. In a
  [web page](#web-pages), this is one `setTimeout` of the browser.

### Packages and Runs

The [FsmServer](src/fsm_server.rs) keeps uploaded FSMs ("packages") in memory and starts them as "runs". A run consists of the
started session and all sessions that are invoked by it. Sessions of different runs can't send events to each other, except by other I/O processors.
See [Trace Protocol](doc/TraceProtocol.md#packages-and-runs) for the details.

Uploaded FSMs can only access what is allowed by the [AccessLimits](src/access_limits.rs) of the server. The limits belong to the run: each session
has its own `FsmExecutor`, which passes them to the reader of all invoked FSMs. `AccessLimits` checks files, web addresses with all their redirections and
the targets of events. The I/O processors ask it before they contact another program.

### Traces

For test and debugging the crate provides a _trace_ interface. 

A _trace_ is the message that something has happened inside a session, e.g. "state `red` was entered" or "event `next` was received".
The FSM reports this to its [Tracer](src/tracer/mod.rs). There are two kinds of traces:

|                | Printed Traces                                   | Structured Traces                                                               |
|----------------|--------------------------------------------------|---------------------------------------------------------------------------------|
| Made for       | People, as text in the log                       | Programs, as [TraceRecord](src/tracer/trace_records.rs), also available as JSON |
| Content        | Selected by the trace mode, e.g. `-trace events` | Always all sessions, states, transitions and events                             |
| Feature        | `Trace_State`, `Trace_Event`                     | `Trace_Records`                                                                 |
| Implemented by | `DefaultTracer`                                  | `RecordTracer`, it stores the traces in a `TraceHistory`                        |

#### Features

All parts are selected at compile time. Without these features, the FSM contains no calls for traces, so they cost nothing:

| Feature         | Content                                                                                                                                       |
|-----------------|-----------------------------------------------------------------------------------------------------------------------------------------------|
| `Trace`         | The base: the FSM calls its Tracer and sessions can be controlled. Activated by all other trace features, it creates no traces itself.        |
| `Trace_State`   | Traces of sessions, states and transitions.                                                                                                   |
| `Trace_Event`   | Traces of events.                                                                                                                             |
| `Trace_Method`  | Traces of the method calls of the FSM runtime, only to debug the runtime itself. Not part of any other feature or the default ones.           |
| `Trace_Records` | Structured traces. Contains `Trace_State` and `Trace_Event`.                                                                                  |
| `TraceServer`   | The server for clients. Contains `Trace_Records` and `xml`.                                                                                   |

If `Trace` is active, functions that start an FSM have an additional parameter with the trace mode, e.g. `FsmExecutor::execute`.

The method traces are not useful for users of the crate: they show the internal steps of the W3C algorithm, not the ones of your FSM.
So they are only available if `Trace_Method` is given explicitly, and they are never part of the structured traces.

#### Printed Traces

The [TraceMode](src/tracer/mod.rs) selects at runtime what a session prints. The matching feature is needed too:

| Mode                   | Needed Feature | Printed                                                                             |
|------------------------|----------------|-------------------------------------------------------------------------------------|
| `states`               | `Trace_State`  | Start and end of the session, transitions, entered and left states.                 |
| `events`               | `Trace_Event`  | Sent and received events, internal and external ones.                               |
| `methods`              | `Trace_Method` | Only for debugging the runtime: method calls (`>>>`) with arguments, their end (`<<<`) with results. |
| `all`                  |                | Everything the active features support.                                             |
| `arguments`, `results` |                | Reserved, currently without effect.                                                 |

The mode can be set

+ for the tools by the option `-trace <mode>`, the default is `states`,
+ in your own programs by the parameter of the function that starts the FSM. `TraceMode::NONE` prints only the results of conditions, these are printed in all modes,
+ for a running session by an external event `trace.<mode>.on` or `trace.<mode>.off`, e.g. `trace.events.on`. So several modes can be combined.
  The FSM also handles this event like any other.

Example with the mode `states`, the number is the id of the session:

```
Trace 1> Session started <light>
Trace 1> Enter <red> #2
Trace 1> Transition <red> -> <green>
Trace 1> Exit <red> #2
Trace 1> Enter <green> #3
```

The traces are written to the log with the level "info", see [Logging](#logging).

To do something else with the traces, implement the trait `Tracer` and a `TracerFactory`, and call `set_tracer_factory` before the FSMs are
loaded. Each session gets its own Tracer.

#### Structured Traces

The `RecordTracer` adds the traces of all sessions to a common `TraceHistory`, independent of the trace mode. They are also printed as usual.
Each record has a consecutive number, the time, the session and the content, e.g. as JSON:

```json
{"sequence":4, "timeMs":1798467080021, "session":1, "type":"transitionTaken",
 "source":"red", "index":0, "targets":["green"], "events":["next"]}
```

The history keeps a fixed number of records. A slow reader never blocks the FSM, instead it misses the oldest records and can see this by the
numbers. Besides the records, the history knows the active states and the model of each session.

**Activation:** the feature `Trace_Records` alone records nothing. Your program has to create a history and set the factory that creates the Tracers:

```rust
let history = Arc::new(TraceHistory::new(10_000));
set_tracer_factory(Box::new(RecordTracerFactory::new(history.clone())));
// Start some sessions, then read the traces:
let records = history.wait_after(0, Duration::from_secs(1));
```

+ **Set the factory before the first session is started.** Each session gets its Tracer at its start and keeps it. Sessions that are already
  running are not recorded and are not visible for clients.
+ The factory is used for all sessions of the program, also for invoked ones. If it is set again, only sessions that are started later use the new one.
+ The trace mode has no influence. With `TraceMode::NONE`, everything is recorded, but nearly nothing is printed.
+ No server is needed to read the history.
+ The `rufsm` tool only records if the option `-trace:port` is given. In [web pages](#web-pages), recording is always active.

#### TraceServer

The _TraceServer_ creates no traces. It makes the structured ones available for other programs, e.g. the
[Trace Client](README.md#trace-client), and also works in the other direction:

+ **Monitor:** the server sends the traces of the `TraceHistory` to its clients by WebSocket. A client that connects later can also get the older
  traces that are still kept. With the model of the FSM and the traces, the client can show the active states in a diagram.
+ **Control:** clients send requests to the server, e.g. to send an event to a session, to pause it or to start an uploaded FSM. The effect is
  visible in the traces.

**Activation:** the server is only available with the feature `TraceServer`, and it has to be started: the `rufsm` tool does this if the option
`-trace:port` is given, see [README](README.md#trace-server). In your own programs, activate the [structured traces](#structured-traces) first and
start the server with the same history. Without the factory, the server runs, but its clients see no sessions:

```rust
let history = Arc::new(TraceHistory::new(10_000));
set_tracer_factory(Box::new(RecordTracerFactory::new(history.clone())));
let server = TraceServer::start(history, TraceServerOptions::local(4711), None)?;
```

+ The last argument is an optional `FsmServer`, needed to upload and start FSMs.
+ The server runs until it is dropped, so keep the variable.
+ The server itself can also be started later. Its clients can also get the older traces that are still kept.
+ `TraceServerOptions::local` only accepts connections from the same computer. For other addresses, a token is mandatory.

The messages are described in [Trace Protocol](doc/TraceProtocol.md). They are handled by [TraceConnection](src/tracer/trace_connection.rs), which
doesn't depend on the network. The [TraceServer](src/tracer/trace_server.rs) only adds the WebSocket.

### Web Pages

The separate crate [wasm](wasm/README.md) executes FSMs inside a web page by WebAssembly. It connects the main crate with JavaScript:

```mermaid
flowchart LR
    Page["Web page<br>(HTML, JavaScript)"] -- calls --> FsmWorker["FsmWorker<br>(JavaScript)"]
    subgraph Worker["Web Worker"]
        FsmRuntime["FsmRuntime<br>(JavaScript)"]
        subgraph Module["WebAssembly module, compiled from Rust"]
            Runtime["Runtime<br>(Rust, crate wasm)"]
            subgraph Core["Main crate ruFsm (Rust)"]
                TraceConnection
                HostLoop -- executes --> Fsm
            end
            Datamodel["BrowserScriptDatamodel<br>(Rust, crate wasm)"]
        end
        Engine["Script engine of the browser<br>(executes JavaScript)"]
    end
    FsmWorker -- messages --> FsmRuntime
    FsmRuntime -- "JSON requests, run" --> Runtime
    Runtime -- requests --> TraceConnection
    Runtime -- run --> HostLoop
    Fsm -- calls --> Datamodel
    Datamodel -- scripts --> Engine
    FsmRuntime -- WebSocket --> Other["Other programs<br>(Rust, Java),<br>Trace Client (Java)"]
```

The box "Main crate ruFsm" contains the parts of the diagram in [Structure of the Main Crate](#structure-of-the-main-crate), only the ones that are
used directly are shown. `BrowserScriptDatamodel` is the `Datamodel` there.

+ [FsmWorker](wasm/js/client.js) starts a Web Worker and forwards all calls to the [FsmRuntime](wasm/js/runtime.js) inside of it. So FSMs never block the page.
  `FsmRuntime` can also be used directly, it then uses the thread of the page.
+ **Requests:** the functions for JavaScript use the requests of the [Trace Protocol](doc/TraceProtocol.md), but without a network: they are
  handled by a `TraceConnection` inside the module. So a page and a Trace Client can do the same.
+ **Execution:** there are no threads. [Runtime](wasm/src/lib.rs) contains a [HostLoop](#sessions-without-threads) that is called if something
  arrives or a delayed event is due. Each call works for at most about 10ms, then the browser can handle other messages.
+ **Network:** the module can't open sockets. [HostConnections](src/event_io_processor/host_connections.rs) only tells what has to be opened or sent,
  `FsmRuntime` does this with the WebSockets of the browser and returns the received messages.
+ **Scripts:** ECMAScript is executed by the browser, see [Datamodel](#datamodel).

### Internal FSM Data Management

The FSM has - conceptually - a lot of cross-references between states, transitions and other stuff. Such relationships are not easy to implement with Rust. The usual way is to NOT
refer to the entities directly and use IDs instead. The IDs reference the entities in a common memory area (see structure "GlobalData"). With that Rust doesn't have any issues with
the child/parent relationships in the model.

### Logging

If the feature "EnvLog" is active, the crate "env_logger" with `log::info/warn/debug/error` is used. 
If "env_logger" is not active, `std::println` is used instead.  

The used log level of crate "log" can be controlled by environment variable "RUST_LOG", e.g. "RUST_LOG=debug".

### Manual Tests

For manual testing your scxml you can use the "rufsm" binary of the project.

`rufsm MySM.scxml`

The scxml will be parsed and the resulting FSM will be executed. The app prompts for events that are send via the external-event-queue. Enter 'help' to display some usage
information.

Remind that Tracer uses "log" for any output, to see it on console, you will need to set the log level before starting any of the binaries. E.g. by a`export RUST_LOG=debug`
or depending on your OS, `set RUST_LOG=debug`.

### Automated Testing

For automated tests the binary `rufsm-test` can be used. The schema for the configuration files is _[schema/test_specification_schema.json](schema/test_specification_schema.json)_.

For a practical application of automated testing see how the W3C tests are applied: [tests/w3c/README.md](tests/w3c/README.md).
