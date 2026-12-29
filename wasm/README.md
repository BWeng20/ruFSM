![logo](../logo.svg)

# ruFsm in Web Pages

Executes FSMs inside a web page by WebAssembly. No server is needed for the FSMs, only a web server for the files.

+ Both datamodels are supported. The scripts of `ecmascript` are executed by the browser itself.
+ FSMs can exchange events with other programs that use rFSM or javaFSM.
+ The [Trace Client](../README.md#trace-client) can show and control the FSMs of a page.

## Build

Needs once:

```
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.131
```

Then in this folder:

```
cargo build --release --target wasm32-unknown-unknown
wasm-bindgen --target web --out-dir pkg target/wasm32-unknown-unknown/release/rufsm_web.wasm
```

Web pages need the folders `js` and `pkg` next to each other. The WebAssembly module has about 1.1 MB, 0.4 MB if the web server compresses it.

## Demo and Tests

Browsers don't load modules from the disk, so start a web server in the root folder of rFSM, e.g. `python -m http.server 8000`.

+ Demo: http://127.0.0.1:8000/wasm/demo/
+ Tests: http://127.0.0.1:8000/wasm/tests/. They include the W3C tests if these were downloaded, see [tests/w3c](../tests/w3c/README.md).

## Usage

```js
import { FsmWorker } from './js/rufsm.js';

const fsm = await FsmWorker.create();
fsm.onTraces = traces => traces.forEach(trace => console.log(trace));
await fsm.subscribe();

const { session } = await fsm.startXml(`
  <scxml datamodel="ecmascript">
    <datamodel><data id="n" expr="0"/></datamodel>
    <state id="off"><transition event="switch" target="on"/></state>
    <state id="on"><onentry><assign location="n" expr="n + _event.data.by"/></onentry></state>
  </scxml>`);
await fsm.send(session, 'switch', { by: 2 });
console.log(await fsm.evaluate(session, 'n')); // 2
```

`FsmWorker` executes the FSMs in a Web Worker, so they never block the page. `FsmRuntime` has the same functions, but uses the thread of
the page. All functions are described in [api.js](js/api.js), they match the requests of the [trace protocol](../doc/TraceProtocol.md).

### FSMs with several files

Upload all files that the FSM needs, e.g. scripts and invoked FSMs. Paths are relative to the file that uses them:

```js
import { loadFiles } from './js/rufsm.js';

await fsm.upload('light', await loadFiles('fsms', ['light.scxml', 'timer.scxml']));
const { run, session } = await fsm.start('light', { data: { n: 5 } });
```

An upload with the same name creates a new version. `fsm.restart(run)` replaces the running one by it.

### Functions of the application

Scripts and expressions can call JavaScript functions of the application. For `FsmWorker` they have to be exported by a module, as a worker
can't access the page:

```js
const fsm = await FsmWorker.create({ functionsUrl: 'my-functions.js' });
```

`FsmRuntime.create({ functions: { show: text => { ... } } })` can also use functions of the page.

An FSM doesn't wait for a `Promise`. If a result is available later, send it as event. `this` has the same methods as `fsm`:

```js
export async function load(session, url) {
  try {
    const response = await fetch(url);
    await this.send(session, 'loaded', await response.json());
  } catch (error) {
    await this.send(session, 'load.failed', error.message);
  }
}
```

```xml
<state id="loading">
  <onentry><script>load(_sessionid, 'https://example.com/data.json')</script></onentry>
  <transition event="loaded" target="ready"/>
  <transition event="load.failed" target="failed"/>
</state>
```

Arrow functions (`() => ...`) have no own `this`, so use `function` for this.

### Other programs

An FSM can send events to other programs and gets their answers, see [Event Protocol](../doc/EventProtocol.md):

```xml
<send target="ws://127.0.0.1:5600/light" event="next"/>
```

If the other program needs a token, use `FsmWorker.create({ token: '...' })`. Everybody who can read the page can also read a token that is part of it.

### Trace Client

Start the trace client, press "Wait for a browser" and connect the page: `await fsm.connectTraceClient('ws://127.0.0.1:4712')`.

## Limits

+ FSMs and scripts can't be loaded from web addresses, use `loadFiles`.
+ There is no Basic HTTP Event I/O Processor.
+ Other programs can't open a connection to a page. They can only use connections that were opened by an FSM of the page.
+ Pages that forbid `eval` by their Content Security Policy can't use the datamodel `ecmascript`.
+ Scripts can use the functions of the browser like `fetch`. So only execute FSMs you trust.
+ If a script uses a name that was not declared, but exists in the browser (e.g. `name`), it gets the one of the browser.
+ After an internal error of rFSM (`onFatal`), a new `FsmWorker` is needed.
+ Browsers slow down the timers of pages in the background. This affects delayed events, mainly for `FsmRuntime`.
