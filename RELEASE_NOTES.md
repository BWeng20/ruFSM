# Release Notes

## 1.0.1

+ The README describes the [installation](README.md#installation) from crates.io.
+ If a history without default transition is entered and its state was not active before, the message of the panic names the history.

## 1.0.0

The first release of ruFSM, an interpreter for SCXML state machines (Harel statecharts) in Rust.

### Runtime

+ Executes SCXML files according to the [W3C Recommendation](https://www.w3.org/TR/scxml/). All 160 mandatory automated tests of the W3C succeed,
  see the [Test Report](tests/w3c/REPORT.MD).
+ Datamodels: ECMAScript (by boa), a small expression language without additional libraries and the null datamodel. Applications can add their own.
+ [Custom Actions](README.md#custom-actions): scripts can call functions of the application.
+ A platform-independent binary format as alternative to XML, with a converter, see [About SCXML Files](README.md#about-scxml-files). javaFSM creates
  identical files.
+ FSMs can exchange events with FSMs of other programs, also with javaFSM, by WebSocket, Unix domain sockets or HTTP, see
  [Event I/O Processors](README.md#event-io-processors).
+ Sessions can also run without own threads.
+ Most parts are optional [crate features](README.md#crate-features). A minimal build has about 1.4 MiB.

### Web Pages

+ FSMs can be executed [inside a web page](wasm/README.md) by WebAssembly, with a [demo page](README.md#demonstration).

### Tools

+ `rufsm` executes FSMs. With the [Trace Server](README.md#trace-server), clients can monitor and control them. Files, web addresses and other programs
  that uploaded FSMs can use are limited.
+ `scxml_to_fsm` converts SCXML files to the binary format.
+ The [Trace Client](README.md#trace-client) of javaFSM shows and controls the FSMs, it is a separate download. It needs Java 21 or newer.

### Known Limits

+ The trace server and the exchange of events by WebSocket, Unix domain sockets and HTTP are not part of the default features.
+ XML inside of `<content>` is sent to the receiver without interpretation.
+ The Basic HTTP Event I/O Processor doesn't set `_event.raw`, some optional W3C tests need this.
+ A session gets at most 10 `error.execution` events before it waits for the next external event, so errors can't cause endless loops.
  The option `-error:limit` changes this.
+ CPU time and memory of uploaded FSMs are not limited.
+ Web pages have some more limits, see [wasm](wasm/README.md#limits).
