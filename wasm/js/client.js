import { FsmApi } from './api.js';

/**
 * Executes FSMs in a Web Worker. So the page is never blocked by an FSM, and close also ends scripts that never finish.
 * Several instances are possible, each one is a separate program.
 */
export class FsmWorker extends FsmApi {

  #worker = new Worker(new URL('worker.js', import.meta.url), { type: 'module' });
  #calls = new Map();
  #lastCall = 0;
  #error;

  /**
   * @param {object} [options] Same as for FsmRuntime.create, but functions of the page can't be called by the worker.
   * @param {string|URL} [options.functionsUrl] A JavaScript module. The functions it exports can be called by scripts
   *   and expressions. "this" has the same methods as this class, e.g. to send an event later. Arrow functions can't
   *   use it.
   */
  static async create({ functionsUrl, ...options } = {}) {
    const client = new FsmWorker();
    try {
      const url = functionsUrl && new URL(functionsUrl, document.baseURI).href;
      await client.#call('create', { ...options, functionsUrl: url });
      return client;
    } catch (error) {
      client.close();
      throw error;
    }
  }

  /** Use create. */
  constructor() {
    super();
    this.#worker.onmessage = ({ data }) => {
      if (data.traces) this.onTraces(data.traces);
      else if (data.fatal) this.#stop(new Error(data.fatal), true);
      else {
        const { resolve, reject } = this.#calls.get(data.id);
        this.#calls.delete(data.id);
        if (data.error === undefined) resolve(data.result);
        else reject(Object.assign(new Error(data.error), { errors: data.errors ?? [] }));
      }
    };
    this.#worker.onerror = event => {
      if (this.#lastCall <= 1) this.#stop(new Error(event.message ?? "Can't load the worker"), false);
    };
  }

  #call(method, ...args) {
    return new Promise((resolve, reject) => {
      if (this.#error) {
        reject(this.#error);
        return;
      }
      const id = ++this.#lastCall;
      this.#worker.postMessage({ id, method, args });
      this.#calls.set(id, { resolve, reject });
    });
  }

  #stop(error, isFatal) {
    if (this.#error) return;
    this.#error = error;
    this.#worker.terminate();
    for (const { reject } of this.#calls.values()) reject(error);
    this.#calls.clear();
    if (isFatal) this.onFatal(error);
  }

  request(name, members) { return this.#call('request', name, members); }

  connectTraceClient(url) { return this.#call('connectTraceClient', url); }

  close() { this.#stop(new Error('The worker was closed'), false); }
}
