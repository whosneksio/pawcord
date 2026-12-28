// Runs before a plugin and gives it its API. `host` is reachable from here only. Nothing here protects
// anything: the checks are on the other side of `host`.
(host) => {
  "use strict";
  const { parse, stringify } = JSON;
  const freeze = (value) => {
    if (value && typeof value === "object") {
      Object.values(value).forEach(freeze);
      Object.freeze(value);
    }
    return value;
  };

  let settings = {};
  let defined = false;
  const listeners = [];
  const hooks = {};
  const fetches = new Map();
  const timers = new Map();
  let lastTimer = 0;

  const knownSetting = (key) => {
    if (!Object.hasOwn(settings, key)) throw new Error(`there is no setting "${key}" in the manifest, or before this in defineSettings`);
  };
  const text = (value) => {
    if (typeof value === "string") return value;
    if (value instanceof Error) return `${value}\n${value.stack}`;
    try {
      return stringify(value) ?? String(value);
    } catch {
      // One that contains itself, or a BigInt. No reason for a log line to fail.
      return String(value);
    }
  };
  const logger = (level) => (...parts) => host.log(level, parts.map(text).join(" "));

  const named = (kind, id) => {
    const found = host.name(kind, String(id));
    return found === undefined || found === null ? null : parse(found);
  };
  const timer = (name, repeats) => (run, delay = 0, ...args) => {
    if (typeof run !== "function") throw new TypeError(`${name} needs a function`);
    const wait = Number(delay) || 0;
    const id = ++lastTimer;
    host.setTimer(id, wait);
    timers.set(id, { run, args, wait, repeats });
    return id;
  };
  const clearTimer = (id) => {
    if (timers.delete(id)) host.clearTimer(id);
  };

  const pawcord = {
    settings: {
      get(key) {
        knownSetting(key);
        return settings[key];
      },
      onChange(key, listener) {
        knownSetting(key);
        if (typeof listener !== "function") throw new TypeError("onChange needs a function");
        listeners.push({ key, listener });
      },
    },
    storage: {
      get(key) {
        const value = host.storageGet(String(key));
        return value === undefined ? undefined : parse(value);
      },
      set(key, value) {
        const json = stringify(value);
        if (json === undefined) throw new TypeError("this value can't be stored");
        host.storageSet(String(key), json);
      },
      delete(key) {
        host.storageDelete(String(key));
      },
    },
    gateway: {
      inject(event, data) {
        host.inject(String(event), stringify(data) ?? "null");
      },
      injectAll(events) {
        if (!Array.isArray(events)) throw new TypeError("gateway.injectAll needs a list of { event, data }");
        host.injectAll(stringify(events));
      },
    },
    http: {
      fetch(url, options = {}) {
        return new Promise((resolve, reject) => {
          const { method = "GET", headers = {}, body = null } = options;
          const id = host.fetch(stringify({ url: String(url), method, headers, body }));
          fetches.set(id, { resolve, reject });
        });
      },
    },
    ui: {
      toast(toast) {
        if (!toast || typeof toast !== "object") throw new TypeError("ui.toast needs an object");
        const { title, body, level, durationMs } = toast;
        if (typeof title !== "string") throw new TypeError("ui.toast needs a title");
        if (body != null && typeof body !== "string") throw new TypeError("the body of a toast has to be a text");
        if (durationMs !== undefined && !(Number.isFinite(durationMs) && durationMs >= 0)) {
          throw new TypeError("durationMs has to be a number of milliseconds");
        }
        // The limits are on the other side. This only keeps the number one that fits there.
        const duration = durationMs === undefined ? undefined : Math.min(Math.round(durationMs), 1e6);
        return host.toast(stringify({ title, body: body ?? undefined, level, durationMs: duration }));
      },
    },
    state: {
      currentUserId: () => host.currentUser() ?? null,
      channel: (id) => named("channel", id),
      guild: (id) => named("guild", id),
      user: (id) => named("user", id),
    },
    log: {
      debug: logger("debug"),
      info: logger("info"),
      warn: logger("warn"),
      error: logger("error"),
    },
  };

  const globals = {
    pawcord: freeze(pawcord),
    console: freeze({ ...pawcord.log, log: pawcord.log.info }),
    defineSettings: (wanted) => {
      if (!wanted || typeof wanted !== "object") throw new TypeError("defineSettings needs an object");
      defined = true;
      settings = freeze(parse(host.defineSettings(stringify(wanted))));
      return freeze(wanted);
    },
    setTimeout: timer("setTimeout", false),
    setInterval: timer("setInterval", true),
    clearTimeout: clearTimer,
    clearInterval: clearTimer,
    allow: () => ({ action: "allow" }),
    drop: () => ({ action: "drop" }),
    modify: (changes) => ({ action: "modify", changes }),
    respond: (status, body = null, headers = {}) => ({ action: "respond", status, body, headers }),
  };
  for (const [name, value] of Object.entries(globals)) {
    Object.defineProperty(globalThis, name, { value, enumerable: true });
  }

  const result = (value) => stringify(value ?? { action: "allow" }) ?? "null";

  return {
    load(module, names, needed) {
      if (!defined && module.settings && typeof module.settings === "object") {
        host.log("warn", "the exported settings have no effect without defineSettings({ ... })");
      }
      for (const name of names) {
        if (typeof module[name] === "function") hooks[name] = module[name];
      }
      for (const name of needed) {
        if (!hooks[name]) throw new Error(`the manifest needs an exported function ${name}`);
      }
    },
    settings(json) {
      const before = settings;
      settings = freeze(parse(json));
      for (const { key, listener } of listeners) {
        if (stringify(before[key]) !== stringify(settings[key])) listener(settings[key], before[key]);
      }
    },
    // Gives the result, or nothing if `host.done` or `host.fail` will.
    call(id, name, args, mayWait) {
      const value = hooks[name]?.(...parse(args));
      if (typeof value?.then !== "function") return result(value);
      if (!mayWait) throw new Error(`${name} can't be async`);
      value.then(
        (value) => host.done(id, result(value)),
        (error) => host.fail(id, text(error)),
      );
    },
    timer(id) {
      const found = timers.get(id);
      if (!found) return;
      // Before the function runs, so that it can stop its own interval, and goes on after an error.
      if (found.repeats) host.setTimer(id, found.wait);
      else timers.delete(id);
      const value = found.run(...found.args);
      if (typeof value?.then === "function") value.then(undefined, (error) => host.fail(0, text(error)));
    },
    fetched(id, error, json) {
      const { resolve, reject } = fetches.get(id);
      fetches.delete(id);
      if (error !== undefined) return reject(new Error(error));
      const response = parse(json);
      response.json = () => parse(response.text);
      resolve(response);
    },
  };
};
