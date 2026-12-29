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
  const known = (kind, id) => {
    const found = host.known(kind, String(id));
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

  // URL, URLSearchParams, atob and btoa, as https://url.spec.whatwg.org and https://infra.spec.whatwg.org have
  // them. Left out are the letters of drives in file: URLs, and names with other letters than a-z are brought into
  // form by NFKC alone.

  const wellFormed = (value) => `${value}`.replace(/[\ud800-\udfff]/gu, "\ufffd");
  const CONTROL = /[\0-\x1f\x7f-\u{10ffff}]/gu;
  const IN_HASH = /[\0-\x20"<>`\x7f-\u{10ffff}]/gu;
  const IN_QUERY = /[\0-\x20"#<>\x7f-\u{10ffff}]/gu;
  const IN_SPECIAL_QUERY = /[\0-\x20"#'<>\x7f-\u{10ffff}]/gu;
  const IN_PATH = /[\0-\x20"#<>?^`{}\x7f-\u{10ffff}]/gu;
  const IN_USER = /[\0-\x20"#/:;<=>?@[\\\]^`{|}\x7f-\u{10ffff}]/gu;
  const IN_FORM = /[^\w*.-]/gu;
  const escaped = (value, wrong) =>
    value.replace(wrong, (char) =>
      char < "\x80" ? `%${char.charCodeAt(0).toString(16).toUpperCase().padStart(2, "0")}` : encodeURIComponent(char));

  /** UTF-8 in which something may be wrong. */
  const decoded = (bytes) => {
    let text = "";
    for (let at = 0; at < bytes.length; ) {
      const first = bytes[at++];
      let left = first < 0x80 ? 0 : first < 0xc2 ? -1 : first < 0xe0 ? 1 : first < 0xf0 ? 2 : first < 0xf5 ? 3 : -1;
      let code = left > 0 ? first & (0x3f >> left) : first;
      // Neither longer than needed, nor half of a pair, nor past the end of Unicode.
      let low = first === 0xe0 ? 0xa0 : first === 0xf0 ? 0x90 : 0x80;
      let high = first === 0xed ? 0x9f : first === 0xf4 ? 0x8f : 0xbf;
      while (left > 0 && bytes[at] >= low && bytes[at] <= high) {
        code = (code << 6) | (bytes[at++] & 0x3f);
        [low, high] = [0x80, 0xbf];
        left--;
      }
      text += left ? "\ufffd" : String.fromCodePoint(code);
    }
    return text;
  };
  const unescaped = (value) => {
    if (!value.includes("%")) return value;
    const valid = value.replace(/%(?![\da-f]{2})/gi, "%25");
    try {
      return decodeURIComponent(valid);
    } catch {
      return valid.replace(/(?:%[\da-f]{2})+/gi, (run) =>
        decoded(run.slice(1).split("%").map((byte) => parseInt(byte, 16))));
    }
  };

  const pairsOf = (query) =>
    query.split("&").filter(Boolean).map((pair) => {
      const [name, ...rest] = pair.replaceAll("+", " ").split("=");
      return [unescaped(name), unescaped(rest.join("="))];
    });
  const formText = (value) => (/[^\w*.-]/.test(value) ? escaped(value, IN_FORM).replaceAll("%20", "+") : value);

  /** Fills the parameters of a URL anew, and says whom to tell of changes. */
  let bind;
  class URLSearchParams {
    #pairs = [];
    #changed = () => {};
    static {
      bind = (params, query, changed) => {
        params.#pairs = pairsOf(query);
        params.#changed = changed;
      };
    }
    constructor(init = "") {
      if (init === null || (typeof init !== "object" && typeof init !== "function")) {
        this.#pairs = pairsOf(wellFormed(init).replace(/^\?/, ""));
      } else if (init[Symbol.iterator] != null) {
        for (const pair of init) {
          const both = [...pair];
          if (both.length !== 2) throw new TypeError("URLSearchParams needs pairs of a name and a value");
          this.#pairs.push(both.map(wellFormed));
        }
      } else {
        for (const name of Object.keys(init)) this.set(name, init[name]);
      }
    }
    get size() {
      return this.#pairs.length;
    }
    append(name, value) {
      this.#pairs.push([wellFormed(name), wellFormed(value)]);
      this.#changed();
    }
    delete(name, value) {
      [name, value] = [wellFormed(name), value === undefined ? undefined : wellFormed(value)];
      this.#pairs = this.#pairs.filter((pair) => pair[0] !== name || (value !== undefined && pair[1] !== value));
      this.#changed();
    }
    get(name) {
      name = wellFormed(name);
      return this.#pairs.find((pair) => pair[0] === name)?.[1] ?? null;
    }
    getAll(name) {
      name = wellFormed(name);
      return this.#pairs.filter((pair) => pair[0] === name).map((pair) => pair[1]);
    }
    has(name, value) {
      const all = this.getAll(name);
      return value === undefined ? all.length > 0 : all.includes(wellFormed(value));
    }
    set(name, value) {
      [name, value] = [wellFormed(name), wellFormed(value)];
      const first = this.#pairs.find((pair) => pair[0] === name);
      if (first) {
        first[1] = value;
        this.#pairs = this.#pairs.filter((pair) => pair === first || pair[0] !== name);
      } else {
        this.#pairs.push([name, value]);
      }
      this.#changed();
    }
    sort() {
      this.#pairs.sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0));
      this.#changed();
    }
    forEach(run, self) {
      for (const [name, value] of this) run.call(self, value, name, this);
    }
    *entries() {
      for (let at = 0; at < this.#pairs.length; at++) yield [...this.#pairs[at]];
    }
    *keys() {
      for (const [name] of this) yield name;
    }
    *values() {
      for (const [, value] of this) yield value;
    }
    toString() {
      // No functions in functions: the stack is small.
      const parts = [];
      for (const [name, value] of this.#pairs) parts.push(`${formText(name)}=${formText(value)}`);
      return parts.join("&");
    }
    get [Symbol.toStringTag]() {
      return "URLSearchParams";
    }
  }
  Object.defineProperty(URLSearchParams.prototype, Symbol.iterator, {
    value: URLSearchParams.prototype.entries,
    writable: true,
    configurable: true,
  });

  const wrong = () => {
    throw new TypeError("Invalid URL");
  };
  /** `null` for a wrong URL. Too deep a stack or a full memory is another matter. */
  const onlyWrong = (error) => {
    if (error instanceof TypeError) return null;
    throw error;
  };
  /** Those with a server, and the port that is left out. */
  const PORTS = { __proto__: null, http: "80", https: "443", ws: "80", wss: "443", ftp: "21", file: "" };
  const isSpecial = (url) => url.scheme in PORTS;

  const ipv4Part = (part) => {
    const [, hex, octal, decimal] = /^(?:0x([\da-f]*)|0([0-7]+)|(\d+))$/i.exec(part) ?? wrong();
    if (hex !== undefined) return hex ? parseInt(hex, 16) : 0;
    if (octal !== undefined) return parseInt(octal, 8);
    // Such as 08.
    return /^0./.test(decimal) ? wrong() : Number(decimal);
  };
  const ipv4 = (host) => {
    const parts = host.replace(/\.$/, "").split(".");
    if (parts.length > 4) wrong();
    const numbers = parts.map(ipv4Part);
    const last = numbers.pop();
    if (numbers.some((number) => number > 255) || last >= 256 ** (4 - numbers.length)) wrong();
    const address = numbers.reduce((sum, number, at) => sum + number * 256 ** (3 - at), last);
    return [24, 16, 8, 0].map((by) => Math.floor(address / 2 ** by) % 256).join(".");
  };
  const ipv6 = (text) => {
    // Two groups can be written as an IPv4 address.
    text = text.replace(/(^|:)(\d+)\.(\d+)\.(\d+)\.(\d+)$/, (_, before, ...rest) => {
      const bytes = rest.slice(0, 4).map((part) => (/^(?:0|[1-9]\d{0,2})$/.test(part) && part < 256 ? Number(part) : wrong()));
      return `${before}${(bytes[0] * 256 + bytes[1]).toString(16)}:${(bytes[2] * 256 + bytes[3]).toString(16)}`;
    });
    const halves = text.split("::").map((half) => (half ? half.split(":") : []));
    const count = halves.flat().length;
    if (halves.length > 2 || (halves.length === 2 ? count > 7 : count !== 8)) wrong();
    if (halves.flat().some((group) => !/^[\da-f]{1,4}$/i.test(group))) wrong();
    const zeros = Array(8 - count).fill("0");
    const groups = [...halves[0], ...zeros, ...(halves[1] ?? [])].map((group) => parseInt(group, 16).toString(16));
    // The first of the longest rows of zeros becomes "::".
    const longest = groups.join(":").match(/\b0(?::0)+\b/g)?.reduce((a, b) => (b.length > a.length ? b : a));
    const short = groups.join(":");
    if (!longest) return `[${short}]`;
    const at = `:${short}:`.indexOf(`:${longest}:`);
    return `[${short.slice(0, at).replace(/:$/, "")}::${short.slice(at + longest.length).replace(/^:/, "")}]`;
  };

  /** RFC 3492, for names with other letters than a-z. */
  const punycode = (label) => {
    const codes = Array.from(label, (char) => char.codePointAt(0));
    let out = codes.filter((code) => code < 0x80).map((code) => String.fromCharCode(code)).join("");
    let done = out.length;
    const plain = done;
    if (plain) out += "-";
    let [code, delta, bias] = [0x80, 0, 72];
    while (done < codes.length) {
      const next = Math.min(...codes.filter((other) => other >= code));
      delta += (next - code) * (done + 1);
      code = next;
      for (const other of codes) {
        if (other < code) delta++;
        if (other !== code) continue;
        let rest = delta;
        for (let at = 36; ; at += 36) {
          const least = Math.min(Math.max(at - bias, 1), 26);
          const digit = rest < least ? rest : least + ((rest - least) % (36 - least));
          out += digit.toString(36).replace(/./, () => String.fromCharCode(digit < 26 ? 97 + digit : 22 + digit));
          if (rest < least) break;
          rest = Math.floor((rest - least) / (36 - least));
        }
        delta = done === plain ? Math.floor(delta / 700) : delta >> 1;
        delta += Math.floor(delta / (done + 1));
        let steps = 0;
        for (; delta > 455; steps += 36) delta = Math.floor(delta / 35);
        bias = steps + Math.floor((36 * delta) / (delta + 38));
        delta = 0;
        done++;
      }
      delta++;
      code++;
    }
    return out;
  };
  const hostOf = (text, special) => {
    if (text.startsWith("[")) return text.endsWith("]") ? ipv6(text.slice(1, -1)) : wrong();
    if (!special) return /[\0\t\n\r #/:<>?@[\\\]^|]/.test(text) ? wrong() : escaped(text, CONTROL);
    let name = unescaped(text).toLowerCase();
    if (/[^\0-\x7f]/.test(name)) {
      name = name.replace(/[\xad\u200b\u2060\ufeff]/g, "").normalize("NFKC").toLowerCase().replaceAll("\u3002", ".");
      name = name.split(".").map((label) => (/[^\0-\x7f]/.test(label) ? `xn--${punycode(label)}` : label)).join(".");
    }
    if (!name || /[\0-\x20#%/:<>?@[\\\]^|\x7f]/.test(name)) wrong();
    return /(?:^|\.)(?:\d+|0x[\da-f]*)\.?$/.test(name) ? ipv4(name) : name;
  };

  /** Adds what the text says to the folders in `path`. */
  const walk = (text, special, path) => {
    const parts = text.split(special ? /[/\\]/ : "/");
    for (const [at, part] of parts.entries()) {
      const isLast = at === parts.length - 1;
      const plain = part.replace(/%2e/gi, ".");
      if (plain === "..") path.pop();
      if (plain !== "." && plain !== "..") path.push(escaped(part, IN_PATH));
      else if (isLast) path.push("");
    }
    return path;
  };
  const setPath = (url, text) => {
    const special = isSpecial(url);
    if (text || special) url.path = walk(text.replace(special ? /^[/\\]/ : /^\//, ""), special, []);
    else url.path = [];
  };
  const setPort = (url, text) => {
    if (!/^\d*$/.test(text) || Number(text) > 65535) wrong();
    url.port = text && String(Number(text)) !== PORTS[url.scheme] ? String(Number(text)) : "";
  };
  const setQuery = (url, text) => {
    url.query = text === undefined ? null : escaped(text, isSpecial(url) ? IN_SPECIAL_QUERY : IN_QUERY);
  };
  /** Before and from the first of these characters on. */
  const cut = (text, at) => {
    const index = text.search(at);
    return index < 0 ? [text, undefined] : [text.slice(0, index), text.slice(index)];
  };
  /** What follows `//`. */
  const setServer = (url, text) => {
    const special = isSpecial(url);
    const [server, path = ""] = cut(text, special ? /[/\\]/ : /\//);
    const at = server.lastIndexOf("@");
    if (at >= 0) {
      const [, user, password = ""] = /^([^:]*)(?::([^]*))?$/.exec(server.slice(0, at));
      url.username = escaped(user, IN_USER);
      url.password = escaped(password, IN_USER);
    }
    const [, host, port] = /^((?:\[[^\]]*\]|[^:])*)(?::([^]*))?$/.exec(server.slice(at + 1)) ?? wrong();
    if (!host && (special || at >= 0 || port !== undefined)) wrong();
    url.host = hostOf(host, special);
    setPort(url, port ?? "");
    setPath(url, path);
  };
  const setFile = (url, rest, base) => {
    if (/^[/\\]{2}/.test(rest)) {
      const [host, path = ""] = cut(rest.slice(2), /[/\\]/);
      url.host = host ? hostOf(host, true) : "";
      if (url.host === "localhost") url.host = "";
      return setPath(url, path);
    }
    url.host = base?.host ?? "";
    if (/^[/\\]/.test(rest) || !base) return setPath(url, rest);
    url.path = rest ? walk(rest, true, base.path.slice(0, -1)) : base.path;
  };

  const parseUrl = (input, base) => {
    const text = wellFormed(input).replace(/^[\0-\x20]+|[\0-\x20]+$/g, "").replace(/[\t\n\r]/g, "");
    const [address, hash] = cut(text, /#/);
    const [, name, tail = ""] = /^(?:([a-z][a-z\d+.-]*):)?([^]*)$/i.exec(address);
    let [rest, query] = cut(tail, /\?/);
    query = query?.slice(1);
    const scheme = name?.toLowerCase() ?? base?.scheme ?? wrong();
    const url = { scheme, username: "", password: "", host: null, port: "", path: [], query: null, hash: null };
    const special = isSpecial(url);
    // `https:x` is meant to go on from the base, but `foo:x` is not.
    const near = base && (name === undefined || (special && scheme === base.scheme)) ? base : undefined;
    if (near && typeof near.path === "string") {
      // Nothing goes on from `mailto:x` but a new hash.
      if (address || hash === undefined) wrong();
      Object.assign(url, near);
    } else if (scheme === "file") {
      setFile(url, rest, near);
      setQuery(url, near && !rest && !/^[/\\]/.test(rest) ? (query ?? near.query ?? undefined) : query);
    } else if (near ? /^\/\//.test(rest) || (special && /^[/\\]{2}/.test(rest)) : special || rest.startsWith("//")) {
      setServer(url, rest.replace(special ? /^[/\\]+/ : "//", ""));
      setQuery(url, query);
    } else if (near) {
      for (const key of ["username", "password", "host", "port"]) url[key] = near[key];
      if (special ? /^[/\\]/.test(rest) : rest.startsWith("/")) setPath(url, rest);
      else url.path = rest ? walk(rest, special, near.path.slice(0, -1)) : near.path;
      if (rest || query !== undefined) setQuery(url, query);
      else url.query = near.query;
    } else {
      if (rest.startsWith("/")) setPath(url, rest);
      else url.path = escaped(rest, CONTROL);
      setQuery(url, query);
    }
    url.hash = hash === undefined ? null : escaped(hash.slice(1), IN_HASH);
    return url;
  };
  const pathText = ({ path }) => (typeof path === "string" ? path : path.map((part) => `/${part}`).join(""));
  const hostText = ({ host, port }) => (host ?? "") + (port && `:${port}`);
  const hasNoLogin = ({ scheme, host }) => !host || scheme === "file";

  class URL {
    #url;
    #params = new URLSearchParams();
    constructor(url, base) {
      this.#url = parseUrl(url, base === undefined ? undefined : parseUrl(base));
      this.#bind();
    }
    static canParse(url, base) {
      return URL.parse(url, base) !== null;
    }
    static parse(url, base) {
      try {
        return new URL(url, base);
      } catch (error) {
        return onlyWrong(error);
      }
    }
    #bind() {
      bind(this.#params, this.#url.query ?? "", () => {
        this.#url.query = this.#params.toString() || null;
      });
    }
    /** Something wrong changes nothing. */
    #change(work) {
      const url = { ...this.#url };
      try {
        work(url);
        this.#url = url;
      } catch (error) {
        onlyWrong(error);
      }
    }
    get href() {
      const url = this.#url;
      const login = url.username || url.password ? `${url.username}${url.password && `:${url.password}`}@` : "";
      const path = pathText(url);
      // Or else the path would look like a server.
      const start = url.host !== null ? `//${login}${hostText(url)}` : Array.isArray(url.path) && path.startsWith("//") ? "/." : "";
      return `${url.scheme}:${start}${path}${url.query === null ? "" : `?${url.query}`}${url.hash === null ? "" : `#${url.hash}`}`;
    }
    set href(value) {
      this.#url = parseUrl(value);
      this.#bind();
    }
    get origin() {
      if (this.#url.scheme === "blob") {
        const inner = URL.parse(this.pathname);
        return inner && /^https?:$/.test(inner.protocol) ? inner.origin : "null";
      }
      return isSpecial(this.#url) && this.#url.scheme !== "file" ? `${this.protocol}//${this.host}` : "null";
    }
    get protocol() {
      return `${this.#url.scheme}:`;
    }
    set protocol(value) {
      const scheme = /^([a-z][a-z\d+.-]*)(?::|$)/i.exec(wellFormed(value))?.[1].toLowerCase();
      if (!scheme) return;
      this.#change((url) => {
        if (scheme in PORTS !== isSpecial(url)) return;
        if (scheme === "file" && (url.username || url.password || url.port)) return;
        if (url.scheme === "file" && !url.host) return;
        url.scheme = scheme;
        setPort(url, url.port);
      });
    }
    get username() {
      return this.#url.username;
    }
    set username(value) {
      if (!hasNoLogin(this.#url)) this.#url.username = escaped(wellFormed(value), IN_USER);
    }
    get password() {
      return this.#url.password;
    }
    set password(value) {
      if (!hasNoLogin(this.#url)) this.#url.password = escaped(wellFormed(value), IN_USER);
    }
    get host() {
      return hostText(this.#url);
    }
    set host(value) {
      this.#setHost(value, true);
    }
    get hostname() {
      return this.#url.host ?? "";
    }
    set hostname(value) {
      this.#setHost(value, false);
    }
    #setHost(value, withPort) {
      if (typeof this.#url.path === "string") return;
      this.#change((url) => {
        const special = isSpecial(url);
        const [text] = cut(wellFormed(value).replace(/[\t\n\r]/g, ""), special ? /[/\\?#]/ : /[/?#]/);
        const [, host, port] = /^((?:\[[^\]]*\]|[^:])*)(?::([^]*))?$/.exec(text) ?? wrong();
        if (port !== undefined && (!withPort || !host || url.scheme === "file")) wrong();
        if (!host && ((special && url.scheme !== "file") || url.username || url.password || url.port)) wrong();
        url.host = host ? hostOf(host, special) : "";
        if (url.scheme === "file" && url.host === "localhost") url.host = "";
        const digits = /^\d+/.exec(port ?? "")?.[0];
        if (digits && Number(digits) <= 65535) setPort(url, digits);
      });
    }
    get port() {
      return this.#url.port;
    }
    set port(value) {
      if (hasNoLogin(this.#url)) return;
      const text = wellFormed(value).replace(/[\t\n\r]/g, "");
      const digits = /^\d+/.exec(text)?.[0];
      if (digits || !text) this.#change((url) => setPort(url, digits ?? ""));
    }
    get pathname() {
      return pathText(this.#url);
    }
    set pathname(value) {
      if (typeof this.#url.path === "string") return;
      this.#change((url) => {
        setPath(url, wellFormed(value).replace(/[\t\n\r]/g, ""));
        if (url.host === null && !url.path.length) url.path = [""];
      });
    }
    get search() {
      return this.#url.query ? `?${this.#url.query}` : "";
    }
    set search(value) {
      const text = wellFormed(value).replace(/[\t\n\r]/g, "");
      setQuery(this.#url, text ? text.replace(/^\?/, "") : undefined);
      this.#bind();
    }
    get searchParams() {
      return this.#params;
    }
    get hash() {
      return this.#url.hash ? `#${this.#url.hash}` : "";
    }
    set hash(value) {
      const text = wellFormed(value).replace(/[\t\n\r]/g, "");
      this.#url.hash = text ? escaped(text.replace(/^#/, ""), IN_HASH) : null;
    }
    toString() {
      return this.href;
    }
    toJSON() {
      return this.href;
    }
    get [Symbol.toStringTag]() {
      return "URL";
    }
  }

  const BASE64 = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
  // There is no DOMException here, only its name.
  const invalid = (message) => Object.assign(new Error(message), { name: "InvalidCharacterError" });
  /** From the numbers of its characters. Texts of one character each would fill the memory. */
  const textOf = (codes) => {
    const parts = [];
    for (let at = 0; at < codes.length; at += 1024) {
      parts.push(String.fromCharCode.apply(null, codes.subarray(at, at + 1024)));
    }
    return parts.join("");
  };
  const btoa = (value) => {
    const text = `${value}`;
    if (/[^\0-\xff]/.test(text)) throw invalid("btoa takes characters up to U+00FF only");
    const codes = new Uint8Array(Math.ceil(text.length / 3) * 4);
    for (let at = 0, to = 0; at < text.length; at += 3) {
      const three = (text.charCodeAt(at) << 16) | (text.charCodeAt(at + 1) << 8) | text.charCodeAt(at + 2);
      codes[to++] = BASE64.charCodeAt(three >> 18);
      codes[to++] = BASE64.charCodeAt((three >> 12) & 63);
      codes[to++] = BASE64.charCodeAt((three >> 6) & 63);
      codes[to++] = BASE64.charCodeAt(three & 63);
    }
    const missing = (3 - (text.length % 3)) % 3;
    if (missing) codes.fill(61, codes.length - missing);
    return textOf(codes);
  };
  const atob = (value) => {
    let text = `${value}`.replace(/[\t\n\f\r ]+/g, "");
    if (text.length % 4 === 0) text = text.replace(/={1,2}$/, "");
    if (text.length % 4 === 1 || /[^A-Za-z\d+/]/.test(text)) throw invalid("atob needs valid Base64");
    const numbers = new Uint8Array(128);
    for (let at = 0; at < 64; at++) numbers[BASE64.charCodeAt(at)] = at;
    const codes = new Uint8Array(Math.floor((text.length * 3) / 4));
    // Past the end, a character is NaN and its number 0. What does not fit into `codes` is lost.
    const number = (at) => numbers[text.charCodeAt(at)];
    for (let at = 0, to = 0; at < text.length; at += 4) {
      const four = (number(at) << 18) | (number(at + 1) << 12) | (number(at + 2) << 6) | number(at + 3);
      codes[to++] = four >> 16;
      codes[to++] = four >> 8;
      codes[to++] = four;
    }
    return textOf(codes);
  };

  const EPHEMERAL = 1 << 6;
  const DISCORD_EPOCH = 1420070400000;
  const ACTIONS = ["allow", "modify", "respond", "drop"];
  /** What each does, by its name. Whose name it is, `host` knows. */
  const commands = new Map();
  let lastMessage = 0n;

  /** One that only this PC knows of. */
  const localMessage = (channel, content, more) => {
    const now = Date.now();
    const id = BigInt(now - DISCORD_EPOCH) << 22n;
    // An answer has to stand below what it answers.
    lastMessage = id > lastMessage ? id : lastMessage + 1n;
    return {
      id: String(lastMessage),
      channel_id: channel,
      type: 0,
      flags: EPHEMERAL,
      content,
      author: { id: "1", username: "pawcord", global_name: "pawcord", discriminator: "0000", avatar: null, bot: true },
      timestamp: new Date(now).toISOString(),
      edited_timestamp: null,
      tts: false,
      pinned: false,
      mention_everyone: false,
      mentions: [],
      mention_roles: [],
      attachments: [],
      embeds: [],
      ...more,
    };
  };
  const replyIn = (channel, name) => (value) => {
    const content = wellFormed(text(value).slice(0, 2000));
    if (!content.trim()) return false;
    let guild;
    try {
      guild = named("channel", channel)?.guildId ?? undefined;
    } catch {
      // Without the permission `names`, it goes without the server.
    }
    try {
      host.inject("MESSAGE_CREATE", stringify(localMessage(channel, content, { guild_id: guild })));
      return true;
    } catch {
      // No permission, or not connected, or too many.
    }
    try {
      return pawcord.ui.toast({ title: `/${name}`, body: content });
    } catch {
      return false;
    }
  };
  const addCommand = (name, description, isHelp, run) => {
    if (typeof name !== "string") throw new TypeError("a command needs a name");
    if (!host.claimCommand(name, description, isHelp)) return false;
    commands.set(name, run);
    return true;
  };

  /** The hook of the plugin gets only what is no command. `commands.rs` reads them the same way. */
  const onRequest = (req) => {
    const channel = req.method === "POST" ? /^\/channels\/([^/]+)\/messages$/.exec(req.path)?.[1] : undefined;
    const content = channel && req.json?.content;
    const [, typed, rest] = (typeof content === "string" && /^\/(\S+)\s*([^]*)$/.exec(content)) || [];
    const name = typed?.toLowerCase();
    const run = commands.get(name);
    if (!run) return hooks.onRequest?.(req);

    // Phoenix takes this for its own message having arrived, so it leaves the box and is not marked as failed.
    const arrived = globals.respond(200, localMessage(channel, content, { nonce: req.json.nonce }));
    const reply = replyIn(channel, name);
    const done = (value) => (ACTIONS.includes(value?.action) ? value : arrived);
    const failed = (error) => {
      host.fail(0, `/${name}: ${text(error)}`);
      reply(`/${name} failed: ${error?.message ?? text(error)}`);
      return arrived;
    };
    try {
      const value = run(Object.freeze({ name, args: rest.trim(), channelId: channel, req, reply }));
      return typeof value?.then === "function" ? value.then(done, failed) : done(value);
    } catch (error) {
      return failed(error);
    }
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
      voiceState: (id) => known("voiceState", id),
      voiceChannelUsers: (id) => known("voiceChannelUsers", id),
      presence: (id) => known("presence", id),
    },
    commands: {
      register(command) {
        if (!command || typeof command !== "object") throw new TypeError("commands.register needs an object");
        const { name, description = "", run } = command;
        if (typeof run !== "function") throw new TypeError("commands.register needs a function run");
        if (typeof description !== "string") throw new TypeError("the description of a command has to be a text");
        addCommand(name, description, false, run);
      },
      enableHelp(name = "pawcord") {
        return addCommand(name, "Shows this list", true, ({ reply }) => {
          const all = parse(host.commands());
          reply(all.map(({ name, description }) => `/${name}${description && `: ${description}`}`).join("\n"));
        });
      },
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
    URL,
    URLSearchParams,
    atob,
    btoa,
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
        if (name === "onRequest" && commands.size > 0) continue;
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
      const hook = name === "onRequest" ? onRequest : hooks[name];
      const value = hook?.(...parse(args));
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
