import init, { Runtime, lastPanic } from '../pkg/rufsm_web.js';
import { FsmApi, createError } from './api.js';

/** Maximal time in milliseconds to execute sessions before the browser can do something else. */
const MAX_TURN = 10;
/** Maximal delay of a timer. */
const MAX_DELAY = 0x7fffffff;
/** Traces are not sent as long as so many bytes wait. */
const MAX_BUFFERED = 1024 * 1024;

function createProgramId() {
  const bytes = crypto.getRandomValues(new Uint8Array(8));
  return Array.from(bytes, byte => byte.toString(16).padStart(2, '0')).join('');
}

/**
 * Executes FSMs in the current thread. Scripts that need much time block the page, so FsmWorker is the better choice for
 * most pages. Only one instance is possible for each page or worker.
 */
export class FsmRuntime extends FsmApi {

  #wasm;
  #client;
  #requests = new Map();
  #lastRequest = 0;
  #sockets = new Map();
  #traceClients = new Map();
  #timer;
  #channel = new MessageChannel();
  #isPlanned = false;
  #isRunning = false;
  /** Set if the runtime can't be used anymore. */
  #error;

  /**
   * @param {object} [options]
   * @param {Object<string, function>} [options.functions] Functions that can be called by scripts and expressions.
   *   "this" is the runtime, e.g. to send an event later. Arrow functions can't use it.
   * @param {string} [options.token] Needed to send events to programs with a token.
   * @param {boolean} [options.strict] Use the strict mode for ECMAScript.
   * @param {string} [options.logLevel] "off", "error" (default), "warn" or "info".
   */
  static async create(options = {}) {
    await init();
    return new FsmRuntime(options);
  }

  /** Use create. */
  constructor({ functions = {}, token, strict = false, logLevel = 'error' }) {
    super();
    const boundFunctions = Object.fromEntries(Object.entries(functions).map(
      ([name, value]) => [name, typeof value === 'function' ? value.bind(this) : value]));
    this.#wasm = new Runtime(createProgramId(), token, strict, logLevel, boundFunctions);
    this.#client = this.#wasm.addClient();
    this.#channel.port1.onmessage = () => {
      this.#isPlanned = false;
      this.#turn();
    };
  }

  request(name, members = {}) {
    return new Promise((resolve, reject) => {
      if (this.#error) {
        reject(this.#error);
        return;
      }
      const id = ++this.#lastRequest;
      this.#requests.set(id, { resolve, reject });
      const text = JSON.stringify({ ...members, request: name, id });
      this.#use(() => {
        const response = this.#wasm.handle(this.#client, text);
        if (response !== undefined) this.#receive(response);
      });
    });
  }

  connectTraceClient(url) {
    return new Promise((resolve, reject) => {
      if (this.#error) {
        reject(this.#error);
        return;
      }
      const socket = new WebSocket(url);
      let client;
      socket.onopen = () => this.#use(() => {
        client = this.#wasm.addClient();
        this.#traceClients.set(client, socket);
        socket.send(this.#wasm.hello(client));
        resolve();
      });
      socket.onmessage = ({ data }) => this.#use(() => {
        const response = this.#wasm.handle(client, String(data));
        if (response !== undefined) socket.send(response);
      });
      socket.onclose = () => {
        reject(new Error(`Can't connect to ${url}`));
        if (client !== undefined) {
          this.#use(() => {
            this.#traceClients.delete(client);
            this.#wasm.removeClient(client);
          });
        }
      };
    });
  }

  close() {
    this.#stop(new Error('The runtime was closed'));
  }

  #stop(error) {
    if (this.#error) return;
    this.#error = error;
    clearTimeout(this.#timer);
    this.#channel.port1.close();
    for (const socket of [...this.#sockets.values(), ...this.#traceClients.values()]) socket?.close();
    for (const { reject } of this.#requests.values()) reject(error);
    this.#requests.clear();
  }

  /**
   * Executes an action that uses the module. Returns false if this isn't possible anymore.
   * If a function that is called by an FSM uses the runtime, it has to wait until the FSM is ready.
   */
  #execute(action) {
    if (this.#error) return false;
    this.#isRunning = true;
    try {
      action();
      return true;
    } catch (error) {
      const reason = lastPanic();
      if (reason === undefined && !(error instanceof WebAssembly.RuntimeError)) throw error;
      this.#stop(new Error(reason ?? String(error)));
      this.onFatal(this.#error);
      return false;
    } finally {
      this.#isRunning = false;
    }
  }

  /** Executes an action and then the sessions. */
  #use(action) {
    if (this.#isRunning) queueMicrotask(() => this.#use(action));
    else if (this.#execute(action)) this.#plan(0);
  }

  #plan(delay) {
    if (this.#error || this.#isPlanned) return;
    clearTimeout(this.#timer);
    if (delay > 0) {
      // Rounded up, otherwise there is possibly nothing to do yet.
      this.#timer = setTimeout(() => this.#turn(), Math.min(Math.ceil(delay), MAX_DELAY));
    } else {
      // In contrast to a timer, this has no minimal delay.
      this.#isPlanned = true;
      this.#channel.port2.postMessage(null);
    }
  }

  #turn() {
    let next = -1;
    this.#execute(() => {
      next = this.#wasm.run(MAX_TURN);
      this.#useSockets();
      let message;
      while ((message = this.#wasm.nextMessage(this.#client)) !== undefined) this.#receive(message);
      for (const [client, socket] of this.#traceClients) {
        while (socket.bufferedAmount < MAX_BUFFERED
            && (message = this.#wasm.nextMessage(client)) !== undefined) socket.send(message);
        if (socket.bufferedAmount >= MAX_BUFFERED) next = next < 0 ? 50 : Math.min(next, 50);
      }
    });
    if (next >= 0) this.#plan(next);
  }

  /** Handles a message for the client of this page. */
  #receive(text) {
    const message = JSON.parse(text);
    if (message.type === 'traces') {
      // The page can use the runtime here and its errors must not end the turn.
      queueMicrotask(() => this.onTraces(message.records));
      return;
    }
    const request = this.#requests.get(message.id);
    this.#requests.delete(message.id);
    if (message.type === 'error') request?.reject(createError(message));
    else request?.resolve(message);
  }

  /** Opens and uses the sockets to exchange events with other programs. */
  #useSockets() {
    let request;
    while ((request = this.#wasm.nextSocketRequest()) !== undefined) {
      const [name, id, text] = request;
      if (name === 'open') this.#openSocket(id, text);
      else if (name === 'send') this.#sockets.get(id)?.send(text);
      else {
        const socket = this.#sockets.get(id);
        this.#sockets.delete(id);
        socket?.close();
      }
    }
  }

  #openSocket(id, url) {
    const close = reason => {
      // Otherwise it was closed by the FSM.
      if (this.#sockets.delete(id)) this.#use(() => this.#wasm.socketClosed(id, reason));
    };
    let socket;
    try {
      socket = new WebSocket(url);
    } catch (error) {
      // E.g. secure pages can't use an unencrypted connection to other computers.
      this.#sockets.set(id, null);
      queueMicrotask(() => close(String(error)));
      return;
    }
    this.#sockets.set(id, socket);
    socket.onmessage = ({ data }) => this.#use(() => this.#wasm.socketMessage(id, String(data)));
    socket.onclose = ({ code, reason }) => close(`Connection to ${url} ended: ${reason || code}`);
  }
}
