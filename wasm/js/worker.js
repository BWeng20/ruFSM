/** Executes FSMs in a Web Worker, is started by FsmWorker. */
import { FsmRuntime } from './runtime.js';

let runtime;

async function create({ functionsUrl, ...options }) {
  const functions = {};
  if (functionsUrl) {
    for (const [name, value] of Object.entries(await import(functionsUrl))) {
      if (typeof value === 'function') functions[name] = value;
    }
  }
  runtime = await FsmRuntime.create({ ...options, functions });
  runtime.onTraces = traces => postMessage({ traces });
  runtime.onFatal = error => postMessage({ fatal: error.message });
}

onmessage = async ({ data: { id, method, args } }) => {
  try {
    const result = await (method === 'create' ? create(...args) : runtime[method](...args));
    postMessage({ id, result });
  } catch (error) {
    postMessage({ id, error: error.message ?? String(error), errors: error.errors });
  }
};
