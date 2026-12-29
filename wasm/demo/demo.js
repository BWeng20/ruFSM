import { FsmWorker } from '../js/rufsm.js';

const MAX_TRACES = 200;
const get = id => document.getElementById(id);

let fsm;
/** The started run, undefined if there is none. */
let run;
let activeStates = [];

function show(text, isError = false) {
  get('status').textContent = text;
  get('status').classList.toggle('error', isError);
}

/** Shows the errors of an action. */
const handle = action => async event => {
  event?.preventDefault();
  try {
    await action();
  } catch (error) {
    show(error.message, true);
  }
};

const describeEvent = ({ name, data }) => data === undefined ? name : `${name} ${JSON.stringify(data)}`;

function describe(record) {
  switch (record.type) {
    case 'stateEntered': return `+ ${record.state}`;
    case 'stateExited': return `- ${record.state}`;
    case 'transitionTaken': return `${record.source} → ${record.targets.join(', ') || record.source}`;
    case 'externalEventReceived': return `event ${describeEvent(record.event)}`;
    case 'internalEventReceived': return `internal event ${describeEvent(record.event)}`;
    case 'sessionStarted': return 'session started';
    case 'sessionEnded': return 'session ended';
    default: return undefined;
  }
}

function showTraces(records) {
  const list = get('traces');
  for (const record of records) {
    if (record.session === run?.session) {
      if (record.type === 'stateEntered') activeStates.push(record.state);
      if (record.type === 'stateExited') activeStates = activeStates.filter(state => state !== record.state);
      if (record.type === 'sessionEnded') {
        run = undefined;
        activeStates = [];
        get('stop').disabled = true;
        show('The session has ended');
      }
    }
    const text = describe(record);
    if (text) list.appendChild(document.createElement('li')).textContent = `#${record.session} ${text}`;
  }
  while (list.children.length > MAX_TRACES) list.firstChild.remove();
  list.scrollTop = list.scrollHeight;
  get('states').replaceChildren(...activeStates.map(state => {
    const item = document.createElement('li');
    item.textContent = state;
    return item;
  }));
}

/** Creates a button for each event that is used by a transition. */
async function showEvents(session) {
  const events = new Set();
  const collect = states => states?.forEach(state => {
    state.transitions?.forEach(({ events: names }) => names?.forEach(name => events.add(name)));
    collect(state.states);
  });
  collect((await fsm.model(session)).states);
  get('events').replaceChildren(...[...events].filter(name => !name.includes('*')).map(name => {
    const button = document.createElement('button');
    button.textContent = name;
    button.onclick = handle(() => send(name));
    return button;
  }));
}

function getSession() {
  if (!run) throw new Error('Nothing is started');
  return run.session;
}

const send = (name, data) => fsm.send(getSession(), name, data);

async function start() {
  // Errors of a new version don't end the old one.
  const { version } = await fsm.upload('demo', { 'main.scxml': get('source').value });
  if (run) await fsm.stop(run.run);
  activeStates = [];
  run = undefined;
  run = await fsm.start('demo', { version });
  // The first traces can arrive before the result.
  const [session] = (await fsm.sessions()).filter(({ session }) => session === run.session);
  activeStates = [...session.activeStates];
  showTraces([]);
  await showEvents(run.session);
  get('stop').disabled = false;
  show(`Version ${version} is running as session ${run.session}`);
}

handle(async () => {
  get('source').value = await (await fetch('light.scxml')).text();
  fsm = await FsmWorker.create();
  fsm.onTraces = showTraces;
  fsm.onFatal = error => show(`Reload the page: ${error.message}`, true);
  await fsm.subscribe();
  get('start').disabled = false;
  show('Ready');
})();

get('start').onclick = handle(start);
get('stop').onclick = handle(async () => { if (run) await fsm.stop(run.run); });
get('send').onsubmit = handle(async () => {
  const data = get('data').value.trim();
  await send(get('event').value.trim(), data ? JSON.parse(data) : undefined);
});
get('evaluate').onsubmit = handle(async () => {
  get('result').textContent = JSON.stringify(await fsm.evaluate(getSession(), get('expression').value));
});
get('connect').onsubmit = handle(async () => {
  await fsm.connectTraceClient(get('url').value);
  show(`Connected to ${get('url').value}`);
});
