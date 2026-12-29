/**
 * The functions to use FSMs, implemented by FsmRuntime and FsmWorker.
 * They are named after the requests of the trace protocol, see doc/TraceProtocol.md.
 */
export class FsmApi {

  /** Is called with an array of traces, see subscribe. */
  onTraces = () => {};

  /** Is called with an error if the module can't be used anymore. A new instance has to be created. */
  onFatal = error => console.error(error);

  /**
   * Sends a request.
   * @param {string} name Name of the request in the trace protocol.
   * @param {object} [members] The other members of the request.
   * @returns {Promise<object>} The response. Rejected with an Error if the request failed.
   */
  request(name, members) {
    throw new Error('Not implemented');
  }

  /**
   * Checks a package and adds it as new version. Nothing is started.
   * @param {string} name Name of the package.
   * @param {Object<string, string>} files The content of all files by name.
   * @param {string} [main] Name of the file with the FSM to start. The first one if missing.
   * @returns {Promise<{package: string, version: number}>} If it is rejected, "errors" of the error contains the details.
   */
  upload(name, files, main = Object.keys(files)[0]) {
    return this.request('upload', { package: name, main, files });
  }

  /**
   * Starts a package.
   * @param {string} name Name of the package.
   * @param {{name?: string, version?: number, data?: object}} [options] "data" contains initial values.
   * @returns {Promise<{run: number, session: number, version: number}>} "session" is needed to use the FSM.
   */
  start(name, options = {}) {
    return this.request('start', { ...options, package: name });
  }

  /** Uploads and starts a single SCXML document. */
  async startXml(xml, options = {}) {
    const name = options.name ?? 'main';
    const { version } = await this.upload(name, { 'main.scxml': xml });
    return this.start(name, { ...options, version });
  }

  /** Stops a started package with all its sessions. */
  stop(run) { return this.request('stop', { run }); }

  /** Stops a started package and starts the newest or the given version with new data. */
  restart(run, options = {}) { return this.request('restart', { ...options, run }); }

  /** Gets the names and the newest versions of all packages. */
  async packages() { return (await this.request('packages')).packages; }

  async runs() { return (await this.request('runs')).runs; }

  /** Gets all sessions with their active states. */
  async sessions() { return (await this.request('snapshot')).sessions; }

  /** Gets states and transitions of a session. */
  async model(session) { return (await this.request('model', { session })).model; }

  /**
   * Sends an event to a session.
   * @param {number} session
   * @param {string} event Name of the event.
   * @param {*} [data] The content of "_event.data", as it can be represented by JSON.
   */
  send(session, event, data) { return this.request('sendEvent', { session, event, data }); }

  /** Evaluates an expression in the datamodel of a session. */
  async evaluate(session, expression) {
    return (await this.request('evaluate', { session, expression })).value;
  }

  cancel(session) { return this.request('cancelSession', { session }); }

  pause(session) { return this.request('pauseSession', { session }); }

  resume(session) { return this.request('resumeSession', { session }); }

  /** Handles one event of a paused session. */
  step(session) { return this.request('stepSession', { session }); }

  /** Calls onTraces for all traces. The last 10000 older ones are delivered too. */
  subscribe() { return this.request('subscribe', { after: 0 }); }

  /**
   * Connects to a program that shows and controls the sessions, e.g. the trace client of javaFSM.
   * @param {string} url E.g. "ws://127.0.0.1:4712".
   * @returns {Promise<void>} Resolved as soon as the connection is open.
   */
  connectTraceClient(url) {
    throw new Error('Not implemented');
  }

  /** Ends all sessions and connections. */
  close() {
    throw new Error('Not implemented');
  }
}

/** Creates the error for a failed request. */
export function createError({ message, errors }) {
  const error = new Error(errors?.length ? `${message}: ${errors.join('; ')}` : message);
  error.errors = errors ?? [];
  return error;
}

/**
 * Loads files from the web server of the page.
 * @param {string|URL} base Address of the folder.
 * @param {string[]} names Names of the files, relative to the folder.
 * @returns {Promise<Object<string, string>>} The content by name, can be used for an upload.
 */
export async function loadFiles(base, names) {
  const folder = new URL(base, globalThis.document?.baseURI ?? globalThis.location.href);
  if (!folder.pathname.endsWith('/')) folder.pathname += '/';
  const contents = await Promise.all(names.map(async name => {
    const response = await fetch(new URL(name, folder));
    if (!response.ok) throw new Error(`Can't load ${name}: ${response.status}`);
    return [name, await response.text()];
  }));
  return Object.fromEntries(contents);
}
