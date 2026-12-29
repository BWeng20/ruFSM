# Event Protocol

Protocol to exchange events between FSMs of different programs, version 1. It is also supported by
[javaFSM](https://github.com/BWeng20/javaFSM), so FSMs of both projects can exchange events. The features and options below
are the ones of rFSM.

FSMs use a normal `<send>` with the default type and an address as target:

```xml
<send target="ws://127.0.0.1:5600/light" event="next">
  <param name="n" expr="1"/>
</send>
```

The receiver can answer with `targetexpr="_event.origin"`.

## Usage

The feature `WebSocketEventIOProcessor` is needed. With the `rufsm` tool:

```
cargo run --features WebSocketEventIOProcessor --bin rufsm -- -ws:port 5600 light.scxml
```

| Option             | Description                                                                              |
|--------------------|------------------------------------------------------------------------------------------|
| `-ws:port <number>`| Receives events on `127.0.0.1`. 0 means any free port.                                   |
| `-ws:port <path>`  | Receives events by a domain socket instead, see [below](#domain-sockets).                |
| `-ws:token <text>` | Programs that connect to this one need the same token. Also used to connect to programs that need a token. |

Without a port, FSMs can still send events and get answers, but other programs can't send them events first.

In your own programs, use `FsmExecutor::new_with_options` with `"ws:port"` and `"ws:token"` or, for more options,
`FsmExecutor::use_websocket`.

## Addresses

| Address                                       | Receiver                                                                   |
|-----------------------------------------------|----------------------------------------------------------------------------|
| `ws://<host>:<port>/<name>`                   | The active session with this name.                                         |
| `ws://<host>:<port>/_scxml/<program>/<id>`    | Exactly this session.                                                      |
| `ws+unix://<path>:/<name>`                    | The same by a [domain socket](#domain-sockets), also with `_scxml/<program>/<id>`. |
| `ws:///_scxml/<program>/<id>`                 | A session of a program without a port. It can only be reached by a connection that this program has opened. |

+ The **name** is the name of the package in the FSM server. For files it is the file name without the extension. Other names can
  be specified, see below. Invoked sessions have no name. The attribute `name` of `<scxml>` is not used,
  as it is not unique.
  A name stays the same if the FSM is started again. If several active sessions have the same name, it can't be used.
+ `<program>` is a random text that changes with each start of the program, because session ids start again with 1.
+ The forms with `_scxml` are the value of `location` in `_ioprocessors` and of `_event.origin`.
+ Other characters than letters and digits can be encoded, e.g. `%20` for a space. The default port is 80.
+ Use `127.0.0.1` instead of `localhost`: some systems try IPv6 first, this delays the first event.

Addresses of the own program are delivered directly. In contrast to `#_scxml_<id>`, they also reach sessions of other runs of the
FSM server.

### Own Names

To use the same FSM several times, give each session its own name:

```
rufsm -ws:port 5600 bernd=light.scxml anna=light.scxml
```

They have the addresses `ws://127.0.0.1:5600/bernd` and `ws://127.0.0.1:5600/anna`. A name can contain letters, digits, `_`, `-` and `.`.
It must not be used by another active session. The client of the [trace server](TraceProtocol.md) can also start FSMs with a name. In your
own programs, use `FsmServer::start_with_name` or `FsmExecutor::set_session_name`.

## Domain Sockets

Programs on the same computer can use domain sockets, they are faster than TCP. They are available on Linux, macOS and Windows 10 or newer.
The option `-ws:port` accepts a path if it contains a `/` or `\`:

```
rufsm -ws:port /run/user/1000/fsm.sock light.scxml
```

Other FSMs reach this one by the path of the socket, followed by `:/` and the name:

```xml
<send target="ws+unix:///run/user/1000/fsm.sock:/light" event="next"/>
```

+ On Windows, the path starts with the drive, e.g. `ws+unix:///C:/temp/fsm.sock:/light` for `C:\temp\fsm.sock`.
+ The path has to be absolute in addresses and can have about 100 bytes. Spaces and `%`, `?`, `#`, `@` have to be encoded.
+ The program creates the file and removes it at the end. If it was killed, the next start replaces the file. Other files are never replaced.
+ Only the same user (and the administrator) can connect. On Windows, the permissions of the folder decide this, so don't use a folder
  that is shared with other users.
+ In your own programs, `WebSocketOptions::socket_path` can be combined with a port.

## Delivery

+ Sending never blocks the FSM.
+ An event is confirmed as soon as it is in the external queue of the receiver. This doesn't mean that the FSM handles it.
+ The sending session gets `error.communication` with the `sendid` if there is no such session, if the program can't be reached or
  if there is no confirmation in time (10 seconds). In the last case and if the connection was lost, it's possible that
  the event was received.
+ No event is sent twice.
+ Events that are sent to the same address keep their order.
+ An event can have up to 1 MiB. Up to 1000 events and 16 MiB can wait for a confirmation per connection, all others
  result in `error.communication`.
+ An illegal address results in `error.execution`.

## Security

+ Other programs can only send events, in contrast to the [trace server](TraceProtocol.md).
+ Without a token, all programs on the same computer can send events. If other computers can connect, a token is mandatory.
+ Connections of web pages are rejected, except for pages of a web server on the same computer and the pages in `WebSocketOptions::allowed_origins`.
+ The events that are used internally to control a session (`error.platform.cancel` and `error.platform.wakeup`) are rejected.
+ Received data is never evaluated as script or expression.
+ The connection is not encrypted. So everybody who can read or change the network traffic can read and change events.

## Messages

All messages are JSON objects, sent as WebSocket text messages. Domain sockets don't use WebSocket frames: each message is sent as
its size in bytes (32 bit, highest byte first), followed by the text in UTF-8. The protocol doesn't depend on the transport,
see [remote_events.rs](../src/event_io_processor/remote_events.rs). Unknown members shall be ignored.

A program opens a connection with its first event for an address. Then both programs use it to send events:

| Message   | Sent by                             | Members                                                                             |
|-----------|-------------------------------------|-------------------------------------------------------------------------------------|
| `hello`   | the program that was connected      | `protocol` ("scxml-events"), `version`, `program`, optional `challenge` if a token is needed |
| `login`   | the program that connects           | `version`, `program` (only letters and digits), `proof` if there is a `challenge`   |
| `welcome` | the program that was connected      |                                                                                     |
| `event`   | both                                | `id`, `target`, `origin`, `name`, optional `sendId` and `data`                      |
| `ok`      | the receiver of an event            | `id` of the event                                                                   |
| `error`   | both                                | `message` and the `id` of the event. Without `id`, the connection is closed.        |

```json
{"type":"hello","protocol":"scxml-events","version":1,"program":"3dbef2a4de2239df"}
{"type":"login","version":1,"program":"a91985851329e4c2"}
{"type":"welcome"}
{"type":"event","id":1,"target":"light","origin":"ws:///_scxml/a91985851329e4c2/1","name":"next","data":{"n":1}}
{"type":"ok","id":1}
```

+ Each program counts the `id` of its events itself.
+ `target` is the decoded path of the address, without the first `/`.
+ `origin` is an address with `_scxml` and has to contain the `program` of the sender.
+ `data` is the content of `_event.data`.
+ `proof` is the hexadecimal HMAC-SHA256 with the token as key and the text `scxml-events\n<challenge>\n<program>`, with the `program`
  of the `login`. For the token `secret`, the challenge `00ff` and the program `a1` it is
  `b217bad0d6aa3153ccc9c4792061892579ef80d6e8bca88c3e2c7cb528328dab`.
