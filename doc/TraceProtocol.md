# Trace Protocol

Protocol to monitor and control the sessions of a program, version 1.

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

Each client that is connected (and logged in, if there is a token) can use all requests, so it can also control the
sessions. Without a token this is possible for all programs on the same computer.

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
| `{"id":6, "request":"sendEvent", "session":1, "event":"next", "data":{"x":1}}` | `ok`. The event is in the external event queue of the session. |
| `{"id":7, "request":"cancelSession", "session":1}`     | `ok`. The session will be cancelled.                         |
| `{"id":8, "request":"pauseSession", "session":1}`      | `ok`. The session finishes the current event and handles no more. |
| `{"id":9, "request":"stepSession", "session":1}`       | `ok`. The paused session handles one event.                  |
| `{"id":10, "request":"resumeSession", "session":1}`    | `ok`. The session continues.                                 |
| `{"id":11, "request":"evaluate", "session":1, "expression":"x + 1"}` | `result`, as soon as the session has evaluated the expression. |

`data` is optional and can be any JSON value, it is available as `_event.data`. Strings are never evaluated.

A cancelled session leaves all active states, including their `onexit`, and cancels the sessions it has invoked. Events
that are already in its queue are handled before, except if the session is paused. If the session was invoked itself, its parent gets no event.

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

## Messages of the Server

| Type       | Description                                                                                          |
|------------|------------------------------------------------------------------------------------------------------|
| `hello`    | Always the first message, with `protocol`, `program`, `version` and `loginRequired`.                 |
| `ok`       | The request was successful.                                                                          |
| `error`    | The request failed, see `message`.                                                                   |
| `snapshot` | The `sessions` and the `sequence` number of the last trace that is considered.                       |
| `model`    | States and transitions of the FSM of a session.                                                      |
| `result`   | The `value` of an evaluated expression. Responses to later requests can arrive before.               |
| `traces`   | New `records`. If `lost` is true, the client was too slow and older traces were removed.             |

To get a consistent view, a client requests a `snapshot` and subscribes with its `sequence`.
If traces were lost, it does the same again.

### Sessions

```json
{"session":2, "name":"light", "file":"light.scxml", "parent":1, "invokeId":"i",
 "phase":"running", "activeStates":["on", "red"]}
```

`phase` is `running`, `paused`, `ended` or `failed`. `parent` and `invokeId` are only set for invoked sessions.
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
| `sessionPaused`         |                                                                                 |
| `sessionResumed`        |                                                                                 |
| `stateEntered`          | `state`                                                                         |
| `stateExited`           | `state`                                                                         |
| `transitionTaken`       | `source`, `index` (zero based position in the transitions of the source state), `targets`, `events` |
| `internalEventSent`     | `event`                                                                         |
| `internalEventReceived` | `event`                                                                         |
| `externalEventSent`     | `event`, `to` (the receiving session)                                           |
| `externalEventReceived` | `event`                                                                         |

An `event` contains `name`, `eventType` and optionally `sendId`, `invokeId`, `origin` and `data`.
