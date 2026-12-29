import { FsmRuntime, FsmWorker, loadFiles } from '../js/rufsm.js';

const W3C = new URL('../../tests/w3c/', import.meta.url);

const scxml = (content, datamodel = 'ecmascript') =>
  `<scxml xmlns="http://www.w3.org/2005/07/scxml" version="1.0" datamodel="${datamodel}">${content}</scxml>`;

const assertEquals = (value, expected, message = '') => {
  const [a, b] = [JSON.stringify(value), JSON.stringify(expected)];
  if (a !== b) throw new Error(`${message} ${a} instead of ${b}`);
};

const assertFails = async (promise, message = '') => {
  let result;
  try {
    result = await promise;
  } catch (error) {
    return error;
  }
  throw new Error(`${message} succeeded with ${JSON.stringify(result)}`);
};

const delay = time => new Promise(resolve => setTimeout(resolve, time));

/** Waits for the end of sessions. Older traces are used too. */
class Traces {
  #records = [];
  #waiting = [];

  constructor(fsm) {
    fsm.onTraces = records => {
      this.#records.push(...records);
      this.#waiting = this.#waiting.filter(check => !check());
    };
  }

  /** Gets the names of the states in the order they were entered. */
  finalStates(session) {
    return new Promise(resolve => {
      const check = () => {
        const records = this.#records.filter(record => record.session === session);
        if (!records.some(record => record.type === 'sessionEnded')) return false;
        resolve(records.filter(record => record.type === 'stateEntered').map(record => record.state));
        return true;
      };
      if (!check()) this.#waiting.push(check);
    });
  }
}

const ERROR = Symbol('error');

/** Executes scripts and expressions one after the other, each list in a new session with the variable "d". */
const SCRIPTS = {
  'variables': [['var a = 1'], ['a', 1], ['a = 5'], ['a', 5], ['var a; a', 5], ['var d; d', 1], ['var d = 3'], ['d', 3]],
  'let, const and class': [['let a = 1; const b = 2; class C { f() { return a; } }'], ['a = 7'], ['new C().f()', 7],
    ['b', 2], ['b = 3', ERROR], ['let a = 1', ERROR], ['var a', ERROR], ['a', 7], ['let d', ERROR], ['let größe = 2'],
    ['größe', 2]],
  'functions share the variables': [['let n = 0; function inc() { return ++n; }'], ['inc()', 1], ['n', 1],
    ['var other = inc'], ['other()', 2], ['n = 10'], ['inc()', 11]],
  'variables after let': [['var x = 5'], ['let y = 1'], ['var x; x', 5], ['var x = 6'], ['x + y', 7]],
  'functions': [['; function f() { return 1; }'], ['f()', 1], ['; function f() { return 2; }'], ['f()', 2], ['var f; f()', 2],
    ['var r = g(); function g() { return 3; }'], ['r', 3], ['var h = () => d'], ['d = 8'], ['h()', 8]],
  'inner declarations': [['for (let i = 0; i < 3; i++) { var s = i; }'], ['s', 2], ['i', ERROR],
    ['for (let i = 0; i < 5; i++) { var s = i; }'], ['s', 4], ['let i = 9'], ['i', 9],
    ['if (d) { function inner() { return 4; } }'], ['inner()', 4]],
  'missing declarations': [['u = 4'], ['u', 4], ['typeof v', 'undefined'], ['v', ERROR], ['globalThis.u === undefined', true]],
  'destructuring': [['const { p, q: [r] } = { p: 1, q: [2] }'], ['p + r', 3], ['var { m } = { m: 4 }, k = 5'], ['m + k', 9]],
  'use strict': [['"use strict"; var z = 1'], ['z', 1], ['"use strict"; zz = 1', ERROR], ['typeof zz', 'undefined'],
    ['"use strict"; let y = 1'], ['y', 1]],
  'system variables': [['_event = 1', ERROR], ['let _event', ERROR], ['var _sessionid = 1', ERROR],
    ['; function _name() {}', ERROR], ['_ioprocessors.scxml.location = "x"', ERROR], ['delete _sessionid', ERROR],
    ['typeof _sessionid', 'number'], ['_ioprocessors.scxml.location.startsWith("ws:///_scxml/")', true]],
  'comments and texts': [['var a = "let x = 1" // let y'], ['typeof x + typeof y', 'undefinedundefined'], ['a // text', 'let x = 1']],
  'values': [['({ a: [1, , 2.5], b: null, c: undefined, f() {} })', { a: [1, null, 2.5], b: null }],
    ['new Error("text").message', 'text'], ['12345678901234567890n', null], ['Symbol("s")', 'Symbol(s)'],
    ['JSON.parse(\'{"__proto__":1}\')', JSON.parse('{"__proto__":1}')]],
  'errors': [['a b', ERROR], ['throw new Error("x")', ERROR], ['null.x', ERROR], ['d', 1]]
};

const STRICT_SCRIPTS = {
  'strict mode': [['var a = 1; function f() { return a; }'], ['f()', 1], ['st = 1', ERROR], ['if (d) { st = 1; }', ERROR],
    ['typeof st', 'undefined'], ['let b = 2'], ['b', 2], ['b = 3'], ['a + b', 4], ['d = 5'], ['d', 5]]
};

async function runScripts(fsm, name, steps) {
  const { session } = await fsm.startXml(scxml('<datamodel><data id="d" expr="1"/></datamodel><state id="s"/>'));
  for (const [code, expected] of steps) {
    if (expected === ERROR) await assertFails(fsm.evaluate(session, code), code);
    else {
      const value = await fsm.evaluate(session, code);
      if (expected !== undefined) assertEquals(value, expected, code);
    }
  }
}

const COUNTER = {
  ecmascript: '<transition event="add"><assign location="n" expr="n + _event.data.by"/></transition>',
  'rfsm-expression': '<transition event="add"><assign location="n" expr="n + _event.data.by"/></transition>'
};

const TESTS = {
  async 'packages are started and controlled'(fsm) {
    for (const [datamodel, transition] of Object.entries(COUNTER)) {
      const main = scxml(`<datamodel><data id="n" expr="1"/></datamodel><state id="a">${transition}
        <transition event="end" target="b"/></state><final id="b"/>`, datamodel);
      assertEquals((await fsm.upload(datamodel, { 'a.scxml': main })).version, 1);
      const { run, session } = await fsm.start(datamodel, { name: 'bernd', data: { n: 5 } });
      await fsm.send(session, 'add', { by: 2 });
      assertEquals(await fsm.evaluate(session, 'n'), 7);
      await fsm.pause(session);
      for (const by of [10, 100]) await fsm.send(session, 'add', { by });
      await fsm.step(session);
      assertEquals(await fsm.evaluate(session, 'n'), 17);
      await fsm.resume(session);
      assertEquals(await fsm.evaluate(session, 'n'), 117);
      const restarted = await fsm.restart(run);
      assertEquals(restarted.name, 'bernd');
      assertEquals(await fsm.evaluate(restarted.session, 'n'), 1);
      const [status] = (await fsm.sessions()).filter(({ session }) => session === restarted.session);
      assertEquals(status.activeStates, ['a']);
      assertEquals((await fsm.model(restarted.session)).name !== undefined, true);
      await fsm.stop(restarted.run);
      await delay(20);
      assertEquals((await fsm.runs()).filter(({ phase }) => phase !== 'ended'), []);
    }
  },

  async 'errors are reported'(fsm) {
    const error = await assertFails(fsm.upload('p', { 'a.scxml': scxml('<state id="a"><transition target="x"/></state>') }));
    assertEquals(error.errors.length, 1);
    await assertFails(fsm.startXml(scxml('<state id="a"/>', 'unknown')));
    await assertFails(fsm.start('unknown'));
    await assertFails(fsm.send(4711, 'a'));
  },

  async 'invoked files of a package are used'(fsm, traces) {
    const main = scxml(`<state id="a"><invoke src="child/c.scxml"/><transition event="done.invoke" target="pass"/></state>
      <final id="pass"/>`);
    await fsm.upload('parent', { 'main.scxml': main, 'child/c.scxml': scxml('<final id="f"/>', 'rfsm-expression') });
    const { session } = await fsm.start('parent');
    assertEquals(await traces.finalStates(session), ['a', 'pass']);
  },

  async 'delayed events'(fsm, traces) {
    const start = performance.now();
    const { session } = await fsm.startXml(scxml(`<state id="a"><onentry><send event="b" delay="200ms"/>
      <send event="a" delay="100ms"/><send id="x" event="x" delay="50ms"/><cancel sendid="x"/></onentry>
      <transition event="a" target="a2"/><transition event="*" target="fail"/></state>
      <state id="a2"><transition event="b" target="pass"/></state><final id="pass"/><final id="fail"/>`));
    assertEquals(await traces.finalStates(session), ['a', 'a2', 'pass']);
    const time = performance.now() - start;
    if (time < 199 || time > 1000) throw new Error(`Took ${time} ms`);
  },

  async 'delayed events after a change of the system clock'(fsm, traces) {
    for (const offset of [-60000, 60000]) {
      const start = performance.now();
      const { session } = await fsm.startXml(scxml(`<state id="a"><onentry><send event="b" delay="200ms"/>
        <script>changeClock(${offset})</script></onentry><transition event="b" target="pass"/></state><final id="pass"/>`));
      const states = await Promise.race([traces.finalStates(session), delay(3000).then(() => ['timeout'])]);
      const time = performance.now() - start;
      await fsm.evaluate((await fsm.startXml(scxml('<state id="a"/>'))).session, 'changeClock(0)');
      assertEquals(states, ['a', 'pass'], `Offset ${offset}:`);
      if (time < 199 || time > 1000) throw new Error(`Offset ${offset}: Took ${time} ms`);
    }
  },

  async 'sessions have separate variables'(fsm) {
    const xml = scxml('<state id="a"/>');
    const [first, second] = [await fsm.startXml(xml), await fsm.startXml(xml)];
    await fsm.evaluate(first.session, 'x = 1; var y = 2; let z = 3');
    assertEquals(await fsm.evaluate(second.session, 'typeof x + typeof y + typeof z'), 'undefinedundefinedundefined');
  },

  async 'functions of the application'(fsm) {
    for (const datamodel of Object.keys(COUNTER)) {
      const { session } = await fsm.startXml(scxml('<state id="a"/>', datamodel));
      assertEquals(await fsm.evaluate(session, 'add(1, 2)'), 3);
      assertEquals(await fsm.evaluate(session, 'describe([1, {"a": "x"}])'), '[1,{"a":"x"}]');
      const error = await assertFails(fsm.evaluate(session, 'fail()'));
      if (!error.message.includes('Expected by the test')) throw error;
    }
  },

  async 'functions can send events'(fsm, traces) {
    for (const datamodel of Object.keys(COUNTER)) {
      const { session } = await fsm.startXml(scxml(`<state id="a"><onentry><script>answer(_sessionid, 5)</script></onentry>
        <transition event="answer" cond="_event.data == 5" target="b"/><transition event="*" target="fail"/></state>
        <state id="b"><onentry><script>loadLater(_sessionid)</script></onentry>
        <transition event="loaded" cond="_event.data.ok" target="pass"/><transition event="*" target="fail"/></state>
        <final id="pass"/><final id="fail"/>`, datamodel));
      assertEquals(await traces.finalStates(session), ['a', 'b', 'pass']);
    }
    // The session has ended before the event is sent.
    const { session } = await fsm.startXml(scxml('<final id="a"><onentry><script>loadLater(_sessionid)</script></onentry></final>'));
    assertEquals(await traces.finalStates(session), ['a']);
    await new Promise(resolve => setTimeout(resolve, 100));
    await fsm.runs();
  },

  async 'endless loops of transitions'(fsm) {
    const loop = await fsm.startXml(scxml('<state id="a"><transition target="b"/></state><state id="b"><transition target="a"/></state>'));
    const { session } = await fsm.startXml(scxml('<state id="a"/>'));
    assertEquals(await fsm.evaluate(session, '1 + 1'), 2);
    await fsm.stop(loop.run);
  },

  async 'foreach and assign use variables of scripts'(fsm, traces) {
    const { session } = await fsm.startXml(scxml(`<datamodel><data id="d">[1, 2, 3]</data><data id="t"> some  text </data></datamodel>
      <script>let sum = 0; let item; var index;</script>
      <state id="a"><onentry><foreach array="d" item="item" index="index"><assign location="sum" expr="sum + item"/></foreach></onentry>
      <transition cond="sum == 6 &amp;&amp; item == 3 &amp;&amp; index == 2 &amp;&amp; t == 'some text' &amp;&amp; In('a')" target="pass"/>
      <transition target="fail"/></state><final id="pass"/><final id="fail"/>`));
    assertEquals(await traces.finalStates(session), ['a', 'pass']);
  },

  async 'unreachable programs are reported'(fsm, traces) {
    const { session } = await fsm.startXml(scxml(`<state id="a"><onentry><send event="x" target="ws://127.0.0.1:1/x"/></onentry>
      <transition event="error.communication" target="pass"/></state><final id="pass"/>`));
    assertEquals(await traces.finalStates(session), ['a', 'pass']);
    await assertFails(fsm.connectTraceClient('ws://127.0.0.1:1'));
  }
};

/** An endless script can only be ended with the worker. */
async function closeEndlessScript() {
  const fsm = await FsmWorker.create({ logLevel: 'off' });
  const { session } = await fsm.startXml(scxml('<state id="a"/>'));
  const result = assertFails(fsm.evaluate(session, 'while (true) {}'));
  await delay(50);
  fsm.close();
  await result;
}

/** Functions of the page can use the runtime, although it is busy during the call. */
async function useWithoutWorker() {
  let fsm;
  const errors = [];
  const functions = {
    notify: session => { fsm.send(session, 'answer', 5).catch(error => errors.push(error)); },
    notifyByThis(session) { this.send(session, 'second', 6).catch(error => errors.push(error)); }
  };
  fsm = await FsmRuntime.create({ logLevel: 'off', functions });
  const traces = new Traces(fsm);
  await fsm.subscribe();
  const files = await loadFiles(new URL('data', new URL('../../tests/', import.meta.url)), ['simple.scxml']);
  assertEquals(Object.keys(files), ['simple.scxml']);
  const { session } = await fsm.startXml(scxml(`<state id="a"><onentry><script>notify(_sessionid)</script></onentry>
    <transition event="answer" cond="_event.data == 5" target="b"/></state>
    <state id="b"><onentry><script>notifyByThis(_sessionid)</script></onentry>
    <transition event="second" cond="_event.data == 6" target="pass"/></state><final id="pass"/>`));
  assertEquals(await traces.finalStates(session), ['a', 'b', 'pass']);
  assertEquals(errors.length, 0);
  await assertFails(FsmRuntime.create(), 'Second runtime');
  fsm.close();
  await assertFails(fsm.runs());
}

/** Gets the names of all files in a folder, if the web server has an index and the tests were downloaded. */
async function listFiles(folder) {
  const response = await fetch(new URL(folder, W3C)).catch(() => undefined);
  if (!response?.ok) return [];
  return [...(await response.text()).matchAll(/href="([\w.]+\.(?:scxml|txt))"/g)].map(match => match[1]);
}

const loadedFolders = new Map();

/** Loads all files of a folder once. Small web servers sometimes reject a connection, so failed downloads are repeated. */
async function load(folder) {
  if (!loadedFolders.has(folder)) {
    const files = {};
    const names = await listFiles(folder);
    for (let i = 0; i < names.length; i += 6) {
      const group = () => loadFiles(new URL(folder, W3C), names.slice(i, i + 6));
      Object.assign(files, await group().catch(() => delay(500).then(group)));
    }
    loadedFolders.set(folder, files);
  }
  return loadedFolders.get(folder);
}

async function runW3cTests(folder, dependencies, expected, strict) {
  // There is no HTTP server in a browser.
  const tests = Object.entries(await load(folder)).filter(
    ([name, content]) => name.endsWith('.scxml') && !content.includes('asicHTTP'));
  const count = tests.length;
  if (!count) return { skipped: 'not available' };
  const files = await load(dependencies);
  const fsm = await FsmWorker.create({ logLevel: 'off', strict });
  const traces = new Traces(fsm);
  await fsm.subscribe();
  const failed = [];
  await Promise.all(tests.map(async ([name, content]) => {
    try {
      await fsm.upload(name, { [name]: content, ...files }, name);
      const { session } = await fsm.start(name);
      const states = await Promise.race([traces.finalStates(session), delay(20000).then(() => ['timeout'])]);
      if (states.at(-1) !== 'pass') failed.push(name);
    } catch (error) {
      failed.push(`${name} (${error.message})`);
    }
  }));
  fsm.close();
  assertEquals(failed.sort(), expected);
  return { note: `${count} charts` };
}

/** report - Is called with the name of each test and the error if it failed. */
export async function runTests(report) {
  const result = { passed: 0, failed: 0 };
  const run = async (name, test) => {
    try {
      const { note, skipped } = await Promise.race([test(), delay(40000).then(() => { throw new Error('Timeout'); })]) ?? {};
      if (!skipped) result.passed++;
      report(note ?? skipped ? `${name} (${note ?? skipped})` : name);
    } catch (error) {
      result.failed++;
      report(name, error.message);
    }
  };
  const options = { logLevel: 'off', functionsUrl: new URL('functions.js', import.meta.url) };
  const fsm = await FsmWorker.create(options);
  fsm.onFatal = error => report('Worker', error.message);
  const traces = new Traces(fsm);
  await fsm.subscribe();
  for (const [name, test] of Object.entries(TESTS)) await run(name, () => test(fsm, traces));
  for (const [name, steps] of Object.entries(SCRIPTS)) await run(`Scripts: ${name}`, () => runScripts(fsm, name, steps));
  fsm.close();
  const strict = await FsmWorker.create({ ...options, strict: true });
  for (const [name, steps] of Object.entries(STRICT_SCRIPTS)) await run(`Scripts: ${name}`, () => runScripts(strict, name, steps));
  strict.close();
  await run('endless scripts', closeEndlessScript);
  await run('use without worker', useWithoutWorker);
  await run('W3C with ECMAScript', () => runW3cTests('scxml/', 'dependencies/scxml/', []));
  await run('W3C with ECMAScript in strict mode', () => runW3cTests('scxml/', 'dependencies/scxml/', [], true));
  await run('W3C with the expression language', () => runW3cTests('rfsm_expr/', 'dependencies/rfsm_expr/', []));
  return result;
}
