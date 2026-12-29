# Trace Protocol

Protocol to monitor and control the sessions of a program and to upload and start FSMs, version 1.

All messages are JSON objects, sent as WebSocket text messages. The protocol doesn't depend on the transport,
see [trace_connection.rs](../src/tracer/trace_connection.rs).
Clients shall ignore unknown members and unknown types of traces.

The trace server of [javaFSM](https://github.com/BWeng20/javaFSM) uses the same protocol. The texts of errors can differ.

## Start the Server

The server needs the feature `TraceServer`, which is not part of the default features, and is only started if the option `-trace:port` is given.
With the `rufsm` tool:

```
cargo run --features TraceServer --bin rufsm -- -trace:port 4711 [[<name>=]<scxml-file> ...]
```

Without a file, the tool waits for clients that upload and start FSMs, and runs until it is stopped. With a file, it
starts it immediately and ends if all runs have ended.

| Option                | Description                                               |
|-----------------------|-----------------------------------------------------------|
| `-trace:port <number>`| Starts the server on `127.0.0.1`. 0 means any free port.  |
| `-trace:token <text>` | Clients have to log in with this token.                   |

Each client that is connected (and logged in, if there is a token) can use all requests, so it can also control the
sessions. Without a token this is possible for all programs on the same computer.

In your own programs, use `TraceServer::start`. A server that can be reached by other computers needs a token.
The connection is not encrypted.

Browsers permit all web pages to connect to local servers. So connections of web pages are rejected, except for the
pages in `TraceServerOptions::allowed_origins`.

## FSMs in Web Pages

A [web page](../wasm/README.md) can't accept connections. So it connects to the client, e.g. to `ws://127.0.0.1:4712`, the
default of the [Trace Client](../README.md#trace-client). Everything else is the same: the page sends `hello` first and then
answers the requests of the client. The client should reject pages with an unknown `Origin`, as they could show wrong data.

## Requests

The optional number `id` is returned with the response.

| Request                                                | Response                                                     |
|--------------------------------------------------------|--------------------------------------------------------------|
| `{"id":1, "request":"login", "token":"..."}`           | `ok`. Needed if `hello` contains `"loginRequired":true`.     |
| `{"id":2, "request":"snapshot"}`                       | `snapshot`                                                   |
| `{"id":3, "request":"model", "session":1}`             | `model`                                                      |
| `{"id":4, "request":"subscribe", "after":17}`          | `ok`, then `traces` with all traces after this sequence number. 0 means all kept traces. |
| `{"id":5, "request":"unsubscribe"}`                    | `ok`                                                         |
| `{"id":6, "request":"sendEvent", "session":1, "event":"next", "data":{"x":1}}` | `ok`. The event is in the external event queue of the session. |
| `{"id":7, "request":"cancelSession", "session":1}`     | `ok`. The session will be cancelled.                         |
| `{"id":8, "request":"pauseSession", "session":1}`      | `ok`. The session finishes the current event and handles no more. |
| `{"id":9, "request":"stepSession", "session":1}`       | `ok`. The paused session handles one event.                  |
| `{"id":10, "request":"resumeSession", "session":1}`    | `ok`. The session continues.                                 |
| `{"id":11, "request":"evaluate", "session":1, "expression":"x + 1"}` | `result`, as soon as the session has evaluated the expression. |
| `{"id":12, "request":"upload", "package":"light", "main":"main.scxml", "files":{"main.scxml":"<scxml ...", "sub/child.scxml":"<scxml ..."}}` | `uploaded`, or `error` with all `errors` of the package. |
| `{"id":13, "request":"packages"}`                      | `packages`                                                   |
| `{"id":14, "request":"start", "name":"bernd", "package":"light", "version":2, "data":{"x":1}}` | `run`. All members except `package` are optional. |
| `{"id":15, "request":"runs"}`                          | `runs`                                                       |
| `{"id":16, "request":"stop", "run":1}`                 | `ok`. All sessions of the run will be cancelled.             |
| `{"id":17, "request":"restart", "run":1, "version":2, "data":{"x":1}}` | `run`, after the old run has ended.           |

`data` is optional and can be any JSON value, it is available as `_event.data`. Strings are never evaluated.

A cancelled session finishes its current transition, leaves all active states, including their `onexit`, and cancels the
sessions it has invoked. Events that are still in its queue are not handled. If the session was invoked itself, its parent gets no event.

A request can have up to 16 MiB. The server closes the connection if it is larger.

`ok` only means that the session has got the event. The traces show what happens with it.

#### Pause and Step

* A session is only paused between two events. All transitions that follow from an event, also by internal events, are
  finished before. So an endless loop can't be paused.
* Events that arrive during the pause are kept, delayed events are not stopped.
* A step without a waiting event handles the next one that arrives. Each request permits one more event.
* If the client that has paused a session disconnects, the session continues. If several clients have paused it, it
  continues if the last of them disconnects. `resumeSession` continues it in any case.
* Invoked sessions are not paused with their parent.

#### Evaluate

The expression is evaluated in the datamodel of the session, between two events and also during a pause. It can change
data. Errors are only returned to the client, the session gets no `error.execution`. An expression that doesn't end blocks
the session. `value` is any JSON value, functions and undefined values are `null`.

### Packages and Runs

These requests are possible if `hello` contains `"fsmServer":true`. They are handled one after the other, responses to
other requests can arrive before.

* A **package** contains an FSM with all text files it needs, e.g. scripts and the documents of invoked FSMs. Each upload
  adds a new version, starting with 1. Packages are kept in memory until the server ends. Paths are relative to the
  file that contains them. Files that are not part of the package are searched on the computer of the server or in the web,
  but only if the server allows it, see [Access of Uploaded FSMs](../README.md#access-of-uploaded-fsms).
* Uploads are checked, including all FSMs that are invoked with a fixed `src`. Calculated paths, documents from the web
  and inline FSMs are only checked if they are used.
* The files the server was started with are also packages, named by their path. They are read again with each start.
* A run can have a **name**, so the same package can be used several times. No other active run can have the same name.
  A restart keeps it. Other programs can use it to send events, see [Event Protocol](EventProtocol.md).
* A **run** is a started session with all sessions that are invoked by it. The same package can run several times. A run
  always uses the files of its own version. It continues if the client disconnects.
* `version` is optional, by default the newest one is used. `data` is optional, it contains initial values for the
  top-level `<data>` elements of the FSM.
* A restart uses fresh data. If the new version can't be read, the old run continues. If the old run doesn't end
  within 5 seconds, nothing is started.
* Sessions can't send events to sessions of other runs with `#_scxml_<sessionid>`, they get `error.communication`.

## Messages of the Server

| Type       | Description                                                                                          |
|------------|------------------------------------------------------------------------------------------------------|
| `hello`    | Always the first message, with `protocol`, `program`, `version`, `loginRequired` and `fsmServer`.    |
| `ok`       | The request was successful.                                                                          |
| `error`    | The request failed, see `message`. A rejected package has also a list with all `errors`.             |
| `snapshot` | The `sessions` and the `sequence` number of the last trace that is considered.                       |
| `model`    | States and transitions of the FSM of a session.                                                      |
| `result`   | The `value` of an evaluated expression. Responses to later requests can arrive before.               |
| `uploaded` | The `package` and its new `version`.                                                                 |
| `packages` | List `packages` with `name` and the newest `version`.                                                |
| `run`      | The new run: `run` (its number), `name` (if it has one), `package`, `version`, `session` (the started one) and `phase`.      |
| `runs`     | List `runs` with the same members. The last 100 ended runs are kept.                                 |
| `traces`   | New `records`. If `lost` is true, the client was too slow and older traces were removed.             |

To get a consistent view, a client requests a `snapshot` and subscribes with its `sequence`.
If traces were lost, it does the same again.

### Sessions

```json
{"session":2, "name":"light", "file":"light.scxml", "parent":1, "invokeId":"i",
 "phase":"running", "activeStates":["on", "red"]}
```

`phase` is `running`, `paused`, `ended` or `failed`. `parent` and `invokeId` are only set for invoked sessions.
`run` is only set if the session belongs to a run. The `phase` of a run is `running`, `stopping` or `ended`.
The last 100 ended sessions are kept.

### Model

```json
{"name":"light", "datamodel":"rfsm-expression", "initial":["red"], "states":[
  {"name":"red", "kind":"state", "transitions":[
    {"events":["next"], "condition":"x<2", "targets":["green"], "internal":false}]},
  {"name":"green", "kind":"state"}]}
```

`kind` is `state`, `parallel`, `final`, `shallowHistory` or `deepHistory`.
States can contain `initial`, `states`, `transitions` and `invokes` (with `id` and `source`), empty ones are omitted.

### Traces

Each trace has a `sequence` number, `timeMs` (milliseconds since 1970-01-01 UTC), the `session` and a `type`:

| Type                    | Members                                                                         |
|-------------------------|---------------------------------------------------------------------------------|
| `sessionStarted`        | `name`, `file`, `datamodel`, `parent`, `invokeId`, `run`                        |
| `sessionEnded`          | `failed`                                                                        |
| `sessionPaused`         |                                                                                 |
| `sessionResumed`        |                                                                                 |
| `stateEntered`          | `state`                                                                         |
| `stateExited`           | `state`                                                                         |
| `transitionTaken`       | `source`, `index` (zero based position in the transitions of the source state), `targets`, `events` |
| `internalEventSent`     | `event`                                                                         |
| `internalEventReceived` | `event`                                                                         |
| `externalEventSent`     | `event`, `to` (the receiving session)                                           |
| `remoteEventSent`       | `event`, `target` (the address of a session of another program, see [Event Protocol](EventProtocol.md)) |
| `externalEventReceived` | `event`                                                                         |

An `event` contains `name`, `eventType` and optionally `sendId`, `invokeId`, `origin` and `data`.
