# Trace Protocol

Protocol to monitor the sessions of a program, version 1.

All messages are JSON objects, sent as WebSocket text messages. The protocol doesn't depend on the transport,
see [trace_connection.rs](../src/tracer/trace_connection.rs).
Clients shall ignore unknown members and unknown types of traces.

## Start the Server

The server needs the feature `TraceServer`. With the `fsm` tool:

```
cargo run --features TraceServer --bin fsm -- -trace:port 4711 <scxml-file>
```

| Option                | Description                                               |
|-----------------------|-----------------------------------------------------------|
| `-trace:port <number>`| Starts the server on `127.0.0.1`. 0 means any free port.  |
| `-trace:token <text>` | Clients have to log in with this token.                   |

In your own programs, use `TraceServer::start`. A server that can be reached by other computers needs a token.
The connection is not encrypted.

Browsers permit all web pages to connect to local servers. So connections of web pages are rejected, except for the
pages in `TraceServerOptions::allowed_origins`.

## Requests

The optional number `id` is returned with the response.

| Request                                                | Response                                                     |
|--------------------------------------------------------|--------------------------------------------------------------|
| `{"id":1, "request":"login", "token":"..."}`           | `ok`. Needed if `hello` contains `"loginRequired":true`.     |
| `{"id":2, "request":"snapshot"}`                       | `snapshot`                                                   |
| `{"id":3, "request":"model", "session":1}`             | `model`                                                      |
| `{"id":4, "request":"subscribe", "after":17}`          | `ok`, then `traces` with all traces after this sequence number. 0 means all kept traces. |
| `{"id":5, "request":"unsubscribe"}`                    | `ok`                                                         |

## Messages of the Server

| Type       | Description                                                                                          |
|------------|------------------------------------------------------------------------------------------------------|
| `hello`    | Always the first message, with `protocol`, `program`, `version` and `loginRequired`.                 |
| `ok`       | The request was successful.                                                                          |
| `error`    | The request failed, see `message`.                                                                   |
| `snapshot` | The `sessions` and the `sequence` number of the last trace that is considered.                       |
| `model`    | States and transitions of the FSM of a session.                                                      |
| `traces`   | New `records`. If `lost` is true, the client was too slow and older traces were removed.             |

To get a consistent view, a client requests a `snapshot` and subscribes with its `sequence`.
If traces were lost, it does the same again.

### Sessions

```json
{"session":2, "name":"light", "file":"light.scxml", "parent":1, "invokeId":"i",
 "phase":"running", "activeStates":["on", "red"]}
```

`phase` is `running`, `ended` or `failed`. `parent` and `invokeId` are only set for invoked sessions.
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
| `sessionStarted`        | `name`, `file`, `datamodel`, `parent`, `invokeId`                               |
| `sessionEnded`          | `failed`                                                                        |
| `stateEntered`          | `state`                                                                         |
| `stateExited`           | `state`                                                                         |
| `transitionTaken`       | `source`, `index` (zero based position in the transitions of the source state), `targets`, `events` |
| `internalEventSent`     | `event`                                                                         |
| `internalEventReceived` | `event`                                                                         |
| `externalEventSent`     | `event`, `to` (the receiving session)                                           |
| `externalEventReceived` | `event`                                                                         |

An `event` contains `name`, `eventType` and optionally `sendId`, `invokeId`, `origin` and `data`.
