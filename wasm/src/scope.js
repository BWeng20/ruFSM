// Body of a function that is called once for each session. Returns the access to its variables.
//
// All scripts are executed by a direct "eval" inside of "with(scope)". So each session has its own
// variables, although all of them share the global object of the browser.

const GLOBAL = globalThis;
const MAX_CACHE = 1000;

// Variables of the session.
const vars = Object.create(null);
// Variables that scripts can't change.
const system = Object.create(null);
// Names declared by "let", "const" and "class". Their values belong to the scope of their script.
const lexical = new Set();
// Names that the current script used, but that didn't exist.
const missed = new Set();
let isHidden = false;
let strictMode = false;

const reject = () => { throw new TypeError('System variables are read-only'); };
const rejectName = name => { throw new SyntaxError(`Identifier '${name}' has already been declared`); };

const scope = new Proxy(vars, {
  has(_, name) {
    if (isHidden || typeof name !== 'string') return false;
    if (name in system || name in vars) return true;
    if (!(name in GLOBAL)) missed.add(name);
    return false;
  },
  get: (_, name) => typeof name !== 'string' ? undefined : name in system ? system[name] : vars[name],
  set(_, name, value) {
    if (name in system) reject();
    vars[name] = value;
    return true;
  },
  deleteProperty(_, name) {
    if (name in system) reject();
    return delete vars[name];
  }
});

// Executes the scripts one after the other. "var" belongs to the function and is moved to "vars".
const EXECUTOR = '(function*(){with($$scope){let $$result;for(;;){const $$code=yield $$result;'
  + 'try{$$result={value:eval($$code)}}catch($$error){$$result={error:$$error}}}}})()';

let executor;
const api = {
  // Later scripts are executed inside the scope of the current one.
  enter(newExecutor) {
    newExecutor.next();
    executor = newExecutor;
  },
  hide(value) { isHidden = value; },
  // Moves the variables and functions of a script to the session.
  declare(values) {
    for (const [name, value] of Object.entries(values)) {
      if (typeof value === 'function') vars[name] = value;
      else if (!(name in vars)) vars[name] = undefined;
    }
  }
};
api.enter(new Function('$$scope', '$$api', 'return ' + EXECUTOR)(scope, api));

// Executes a function. Variables that were created without declaration are moved from the global
// object to the session. Returns their names.
const watch = action => {
  missed.clear();
  try {
    return action();
  } finally {
    for (const name of missed) {
      if (name in GLOBAL) {
        vars[name] = GLOBAL[name];
        delete GLOBAL[name];
      } else missed.delete(name);
    }
  }
};

const run = code => watch(() => {
  const result = executor.next(code).value;
  if ('error' in result) throw result.error;
  return result.value;
});

const compiles = code => {
  try {
    new Function(code);
    return true;
  } catch {
    return false;
  }
};

const cached = (cache, key, create) => {
  let value = cache.get(key);
  if (value === undefined) {
    if (cache.size >= MAX_CACHE) cache.clear();
    value = create(key);
    cache.set(key, value);
  }
  return value;
};

const expressions = new Map();
const isExpression = source => cached(expressions, source, () => compiles(`return (${source}\n)`));

// Gets the names that can't be declared again behind the code.
const findConflicts = (code, keyword, names) => {
  if (!names.length || compiles(`${code}\n;${keyword} ${names.join()}`)) return [];
  if (names.length === 1) return names;
  const middle = names.length >> 1;
  return [...findConflicts(code, keyword, names.slice(0, middle)),
    ...findConflicts(code, keyword, names.slice(middle))];
};

// Finds the declarations at the top-level of a script.
const scripts = new Map();
const analyze = code => cached(scripts, code, () => {
  if (!/\b(?:var|function|let|const|class)\b/.test(code) || !compiles(code)) return { names: [], blockNames: [] };
  const words = [...new Set(code.match(/[\p{ID_Start}$_][\p{ID_Continue}$]*/gu))]
    .filter(word => compiles(`var ${word}`) && compiles(`let ${word}`));
  const all = findConflicts(code, 'let', words);
  const blockNames = findConflicts(code, 'var', all);
  return { names: all.filter(name => !blockNames.includes(name)), blockNames };
});

const runScript = code => {
  const { names, blockNames } = analyze(code);
  for (const name of [...names, ...blockNames]) {
    if (name in system) reject();
    if (lexical.has(name)) rejectName(name);
  }
  for (const name of blockNames) if (name in vars) rejectName(name);
  let text = code;
  if (names.length) {
    text = `$$api.hide(true);$$api.declare({${names.map(name => `${name}:${name}`)}});`
      + `${names.map(name => `delete ${name};`).join('')}$$api.hide(false);${text}`;
  }
  // The first ";" prevents that "use strict" is effective, "with" is not possible then.
  if (blockNames.length) text = `;${text}\n;$$api.enter(${EXECUTOR})`;
  const result = run(text);
  blockNames.forEach(name => lexical.add(name));
  if (missed.size && (strictMode || /^\s*(["'])use strict\1/.test(code))) {
    // The variables of "eval" are lost in strict mode, so the script was executed without it.
    missed.forEach(name => delete vars[name]);
    throw new ReferenceError(`${[...missed].join()} is not defined`);
  }
  return result;
};

const runExpression = source => run(`${strictMode ? '"use strict";' : ''}(${source}\n)`);
const evaluate = source => isExpression(source) ? runExpression(source) : runScript(source);

const createSetter = location => {
  // Without the inner brackets, "a +" would be a valid location.
  const setter = run(`(function($$value){(${location})=$$value})`);
  return value => watch(() => setter(value));
};

const isXml = text => text.trimStart().startsWith('<');
const normalize = text => isXml(text) ? text : text.trim().split(/[ \t\n\f\r]+/).join(' ');

const createReadOnly = object => new Proxy(object, {
  set: reject, defineProperty: reject, deleteProperty: reject, setPrototypeOf: reject, preventExtensions: reject
});

return {
  setStrict() { strictMode = true; },

  runScript,
  evaluate,

  assign(location, source, isDeclaration) {
    run(`${strictMode && !isDeclaration ? '"use strict";' : ''}${location}=${source}`);
  },

  isTrue: source => run(`${strictMode ? '"use strict";' : ''}(${source})?true:false`),

  set(name, value) {
    if (name in system) reject();
    if (lexical.has(name)) createSetter(name)(value);
    else vars[name] = value;
  },

  createSetter,

  // "log" and the functions of the application.
  addFunction(name, call) { vars[name] = (...args) => call(args); },

  setSystem(name, value) { system[name] = value; },

  setProcessors(locations) {
    const processors = {};
    for (const [name, location] of Object.entries(locations)) processors[name] = createReadOnly({ location });
    system._ioprocessors = createReadOnly(processors);
  },

  // The content of "data" can be changed.
  setEvent(event) { system._event = event && createReadOnly(event); },

  // W3C B.2.8.1: JSON is converted, other text is space-normalized. DOM structures are not supported.
  convertEventText(text) {
    try {
      return JSON.parse(text);
    } catch {
      return normalize(text);
    }
  },

  // Same for the text of a <data> element. Additionally, expressions are possible.
  convertDataText(text) {
    try {
      return JSON.parse(text);
    } catch {
      if (!isXml(text) && isExpression(text)) {
        try {
          return runExpression(text);
        } catch {
          // It's only text.
        }
      }
      return normalize(text);
    }
  },

  // Gets a shallow copy of the collection for <foreach>.
  getItems(source) {
    const collection = evaluate(source);
    if (collection === null || typeof collection !== 'object') throw new TypeError('Value is not a supported collection');
    return Array.isArray(collection) ? Array.from(collection)
      : Object.keys(collection).filter(key => String(key >>> 0) === key).map(key => collection[key]);
  }
};
