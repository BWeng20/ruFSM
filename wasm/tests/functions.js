/** Functions that are called by the FSMs of the tests. */
export const add = (a, b) => a + b;
export const describe = value => JSON.stringify(value);
/** Sends an event before the FSM has finished the current step. */
export function answer(session, value) {
  this.send(session, 'answer', value);
}
/** Sends an event as soon as a file is loaded. */
export async function loadLater(session) {
  const response = await fetch(import.meta.url);
  await this.send(session, 'loaded', { ok: response.ok });
}
const SystemDate = Date;
/** Simulates that the system clock was changed by some milliseconds. */
export function changeClock(offset) {
  globalThis.Date = offset === 0 ? SystemDate : class extends SystemDate {
    constructor(...args) { super(...(args.length ? args : [SystemDate.now() + offset])); }
    static now() { return SystemDate.now() + offset; }
  };
}
export const fail = () => { throw new Error('Expected by the test'); };
