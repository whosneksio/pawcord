# Writing a plugin

User plugins are sandboxed JavaScript modules running on **QuickJS** (`rquickjs`), one folder per plugin under `%LocalAppData%\pawcord\plugins\<id>\`. Types are auto-generated at `%LocalAppData%\pawcord\plugins\pawcord.d.ts` (source: [`types/pawcord.d.ts`](../types/pawcord.d.ts)). Reference examples live in [`examples/plugins/`](../examples/plugins).

## Quick Start

1. Create `%LocalAppData%\pawcord\plugins\no-shouting\manifest.toml`:

   ```toml
   id = "no-shouting"            # matches folder name; a-z, 0-9, -
   name = "No Shouting"
   version = "1.0.0"
   author = "you"
   description = "Lowercases ALL-CAPS messages."

   [interests]
   requests = [{ method = "POST", path = "/channels/*/messages", body = true }]

   [settings.shortest]
   type = "number"
   label = "Leave messages shorter than this alone"
   default = 5
   ```

2. Create `%LocalAppData%\pawcord\plugins\no-shouting\index.js`:

   ```js
   /// <reference path="../pawcord.d.ts" />

   /** @type {Pawcord.OnRequest} */
   export function onRequest(req) {
     const content = req.json?.content;
     if (typeof content !== "string") return allow();
     if (content.length < pawcord.settings.get("shortest")) return allow();
     if (!/[A-Z]/.test(content) || content !== content.toUpperCase()) return allow();
     return modify({ json: { ...req.json, content: content.toLowerCase() } });
   }
   ```

3. Enable it in `%LocalAppData%\pawcord\config.toml` (or via **Plugins** in Phoenix's settings once discovered):

   ```toml
   [user-plugins.no-shouting]
   enabled = true
   shortest = 3
   ```

4. Start `pawcord.exe`. The console logs `user plugin runs` (or the load error).

## Hot Reload vs. Restart

Script, setting, and most manifest edits reload within ~1 s (`onStop` runs first, then the script reloads from scratch).

Choose **Reload Plugins** on the page Plugins of pawcord's settings after:

- adding a new plugin folder,
- fixing a manifest that failed to parse, or removing a plugin folder,
- expanding `[interests]`, or
- adding the `current_user`, `names`, `voice` or `presence` permission. If no plugin had it before, restart Discord too: what they show comes with the login.

It stops all user plugins and starts them again. pawcord and Discord keep running.

## Manifest (`manifest.toml`)

| Key | Required | Notes |
|---|---|---|
| `id`, `name`, `version`, `author`, `description` | ✅ | `id` must match folder name (`a-z`, `0-9`, `-`) |
| `entry` | ❌ | Entry script path; defaults to `index.js` |
| `permissions` | ❌ | See [Permissions](#permissions) |
| `unsafe` | ❌ | `true` requests [unsafe access](#unsafe-plugins); defaults to `false` |
| `allowed_hosts` | ❌ | Outbound hosts for `pawcord.http.fetch` (e.g. `["api.example.com"]`); Discord hosts disallowed |
| `[interests]` | ❌ | Hook routing filters |
| `[settings.*]` | ❌ | User-configurable settings schema |

### Interests

| Key | Hook | Example |
|---|---|---|
| `requests` | `onRequest` | `{ method = "POST", path = "/channels/*/messages", body = true }` |
| `responses` | `onResponse` | `{ method = "GET", path = "/users/@me" }` |
| `events` | `onDispatch` | `"MESSAGE_CREATE"` |
| `client_ops` | `onClientOp` | `4` |

- Paths omit `/api/v9`. `*` matches one segment; trailing `**` matches any number of segments.
- Omitting `method` matches all HTTP methods.
- Omitting `body = true` passes `req.json === null`.
- Unmatched traffic never crosses into QuickJS.

### Permissions

| Permission | Grants |
|---|---|
| `inject_events` | `pawcord.gateway.inject`, `pawcord.gateway.injectAll` |
| `current_user` | `pawcord.state.currentUserId` |
| `names` | `pawcord.state.channel`, `.guild`, `.user` |
| `voice` | `pawcord.state.voiceState`, `.voiceChannelUsers` |
| `presence` | `pawcord.state.presence` |

### Settings

| `type` | Extra keys | JS type | Settings UI control |
|---|---|---|---|
| `bool` | - | `boolean` | Toggle switch |
| `string` | `multiline` | `string` | Text field; with `multiline`, text preview + **Edit** |
| `number` | `min`, `max`, `step` | `number` | Text field; a whole `step` allows whole numbers only |
| `select` | `options` (required) | `string` | Option buttons, or `<` / `>` if > 4 or long |
| `color` | `options` | `string` (`"#1b1420"`) | Swatch + `<` / `>` (`options` or 10 defaults) + **Edit** for any other (`#rrggbb` or `#rgb`) |
| `list` | - | `string[]` | Text preview + **Edit**, one item per line |

Every setting requires `label` and `default` (`description` is optional). Keys `enabled` and `allow_unsafe` are reserved. In a `list`, whole numbers such as unquoted ids become strings.

Settings can also be declared in JS with the same schema:

```js
export const settings = defineSettings({
  shortest: { type: "number", label: "Shortest message", default: 5, min: 1, max: 50 },
  alert: { type: "select", label: "Alert", default: "message", options: ["message", "log"] },
});
```

- Call `defineSettings` once at top level before the first `pawcord.settings.get`. `export` is optional; exporting a plain object without `defineSettings` has no effect (logged).
- If a key exists in both `manifest.toml` and `defineSettings`, the manifest wins (with a warning log).
- Disabled plugins do not execute, so `defineSettings` entries only appear in the UI after the plugin has run at least once since `pawcord.exe` started. Manifest settings always show.
- **Edit** opens the value in Discord and writes it on **Save**. Without that editor, as in Safe Mode, the button opens `config.toml` instead.
- UI edits write straight to `config.toml` and fire `onChange` within ~1 s. **Reset to defaults** clears plugin keys while preserving `enabled` and `allow_unsafe`.

## Hooks & Actions

Export the hooks you need. Module `import` and top-level `await` are disabled (single-file scripts only). User plugins run after built-in plugins in folder-name order; each sees the previous plugin's modifications.

| Hook | Trigger | Time limit | Async |
|---|---|---|---|
| `onStart()` | Script loaded (runs first) | 1 s (to first `await`) | ✅ |
| `onStop()` | Disable / reload (may not run on exit) | 250 ms | Not awaited |
| `onRequest(req)` | Matching API request | 250 ms run / 2 s total | ✅ |
| `onResponse(req, body)` | HTTP 200 JSON response | 250 ms run / 2 s total | ✅ |
| `onDispatch(event)` | Matching gateway event | 25 ms | ❌ |
| `onClientOp(op)` | Matching outgoing gateway op | 25 ms | ❌ |

Returning `undefined` is equivalent to `allow()`.

| Action | `onRequest` | `onResponse` | `onDispatch` | `onClientOp` | Notes |
|---|---|---|---|---|---|
| `allow()` | ✅ | ✅ | ✅ | ✅ | Pass unchanged |
| `modify({ ... })` | `json`, `query`, `headers` | `body` | `name`, `data` | `data` | Replaces full `json`/`body`/`data`; copy untouched fields (`{ ...req.json, content }`) |
| `respond(status, body?, headers?)` | ✅ | ✅ | ❌ | ❌ | Short-circuits with synthetic response |
| `drop()` | ✅ | ✅ | ✅ | ✅ | Fails request or discards gateway message |

Mutating `req`, `body`, or `event` in place has no effect without `modify(...)`.

## Runtime API (`pawcord`)

```js
pawcord.settings.get("key");
pawcord.settings.onChange("key", (now, before) => {});

pawcord.storage.set("key", { any: "JSON" });     // persisted, 1 MB cap
pawcord.storage.get("key");                      // undefined if missing
pawcord.storage.delete("key");

pawcord.gateway.inject("MESSAGE_CREATE", data);  // local only (requires `inject_events`)
pawcord.gateway.injectAll([{ event, data }]);    // up to 100 in order, all or none
pawcord.state.currentUserId();                   // null pre-login (requires `current_user`)
pawcord.state.channel(id);                       // { id, name, type, guildId } or null (requires `names`)
pawcord.state.guild(id);                         // { id, name } or null
pawcord.state.user(id);                          // { id, name, username, bot } or null
pawcord.state.voiceState(userId);                // { channelId, guildId, selfMute, ... } or null (requires `voice`)
pawcord.state.voiceChannelUsers(channelId);      // ["id", ...]
pawcord.state.presence(userId);                  // { status, activities, ... } or null (requires `presence`)

pawcord.commands.register({ name: "note", description: "Keeps a text", run({ args, reply }) {} });
pawcord.commands.enableHelp();                   // /pawcord lists the commands of all plugins

const timer = setTimeout(() => {}, 5000);        // also setInterval, clearTimeout, clearInterval

pawcord.ui.toast({ title: "Saved", body: "3 rules", level: "success", durationMs: 4000 });

const res = await pawcord.http.fetch("https://api.example.com/x");
res.status; res.text; res.json();

pawcord.log.info("text", { or: "objects" });     // debug, info, warn, error; console.* aliases
```

### Timers

- Delays run from 50 ms to about 25 days; shorter ones become 50 ms. Each callback may run for 250 ms.
- Timers end when the script stops or reloads. To survive a restart, keep the due time in `pawcord.storage` and set the timer again in `onStart` (see `local-commands`).

### Names

`names` covers what Discord has told Phoenix since login: servers, channels, and up to 10,000 users. Direct messages have no channel name.

### Voice and Presence

- `voiceState`: `userId`, `channelId`, `guildId` (`null` in a call), `selfMute`, `selfDeaf`, `serverMute`, `serverDeaf`, `suppressed`, `video`, `streaming`.
- `presence`: `userId`, `status` (`online`, `idle`, `dnd`, `offline`), and up to 8 `activities` with `type`, `name`, `details`, `state`. `null` means that Discord has not told Phoenix about this user; in large servers it tells only about some.
- pawcord keeps 10,000 voice states and 10,000 presences, and forgets those it has not heard of for the longest time. Nothing is kept while no plugin has the permission.
- Session ids, join secrets, parties and links are never part of it, not even for unsafe plugins.

### Commands

```js
pawcord.commands.register({
  name: "roll",
  description: "Throws a die, such as /roll 20",
  run({ args, reply }) {
    reply(`You threw ${1 + Math.floor(Math.random() * (Number(args) || 6))}.`);
  },
});
```

- Needs `requests = [{ method = "POST", path = "/channels/*/messages", body = true }]` below `[interests]`. `onRequest` is optional then, and only sees messages that are no command of the plugin. Without it, at least one command has to be registered outside of functions.
- `run` gets `{ name, args, channelId, req, reply }`. It has the limits of `onRequest`; for anything longer, return and call `reply` later.
- The command is never sent, also if `run` throws or takes too long, or if the plugin was turned off after too many mistakes. To send something, return `allow()` or `modify({ json: { ...req.json, content } })`. A plugin that the user turns off has no commands: `/note ...` then goes out as text.
- What was typed stays in the channel as a message that only you see, until Phoenix loads the channel again.
- `reply(text)` shows a message like that with the permission `inject_events`, 2,000 characters at most. Without it, or while Phoenix is not connected, it is a toast. Returns `false` if neither worked.
- Names have `a-z`, `0-9`, `-`, `_`, 32 characters at most, and belong to one plugin. A second `register` with the same name throws, so that a plugin with a name that is taken does not start and the page Plugins says why. A plugin can have 100.
- pawcord does not know the commands of Phoenix itself and of bots. Choose names that they don't have.
- `enableHelp(name = "pawcord")` adds a list of the commands of all plugins. If another plugin has the same list, it returns `false`.

### Logging

- Writes to the page Console in Discord's settings, to pawcord's window, and to `%LocalAppData%\pawcord\logs\pawcord.log` (ANSI stripped in file):
  `17:04:12  INFO [plugin:no-shouting] text {"or":"objects"}`
- `console.debug/info/warn/error` map to `pawcord.log.*`; `console.log` maps to `pawcord.log.info`. All levels print, including `debug`.
- Colour escape codes (e.g. `\x1b[32mgreen\x1b[0m`) work in the window; other terminal control codes and line breaks are stripped.

### Toasts

- Only `title` is required; no permission needed.
- `level`: `info` | `success` | `warn` | `error`. `durationMs`: `1000` to `15000` (default `5000`).
- Title is truncated at 80 chars, body at 200 chars; rendered on one line (`warn` prefixes `"Warning:"`).
- Single toast displayed at a time. Throws on invalid arguments; returns `false` when rate-limited. Queue holds 5 (oldest evicted on overflow); entries unshown for 60 s are dropped.

## Sandbox & Limits

`URL`, `URLSearchParams`, `atob`, and `btoa` work as in a browser, except that `file:` URLs don't know the letters of drives and that errors are plain `Error`s with the name of the `DOMException`. There is no `fetch` global and there are no other browser APIs, Node APIs, or module imports.

| Constraint | Limit |
|---|---|
| Heap memory per plugin | 32 MB |
| Max script / request body / event / storage size | 1 MB |
| Injected gateway events | 20 / s, plus 2 `injectAll` calls / s of 100 events each |
| Timers at once | 50 |
| Commands per plugin | 100 |
| Log lines | 50 / s |
| Toasts | 5 / 10 s |
| Concurrent `pawcord.http.fetch` calls | 4 |
| Circuit breaker | Disabled after **3 timeouts** (total) or **5 consecutive errors** until files/settings change |
| Safe Mode | No user plugins run (triggered after 2 consecutive crashes/freezes or `--safe-mode`) |

Failed or timed-out hook calls pass traffic through unchanged and log the reason.

### Default Redaction

Without unsafe access, plugins cannot see or modify:

- Tokens, cookies, and login-capable headers.
- Auth/login/billing/MFA/OAuth requests and gateway `IDENTIFY`, `RESUME`, `READY`.
- Secret JSON values (passwords, tokens, session IDs), which become `[redacted:0]`. Keep in place or delete; moving a marker fails the `modify(...)`.
- Request method, host, or path (always fixed, even in unsafe mode).
- Local files, processes, or hosts outside `allowed_hosts`.

## Unsafe Plugins

> [!CAUTION]
> Unsafe plugins can read your Discord token and exfiltrate it if granted `allowed_hosts`. Only enable code you wrote or audited line by line.

Request unsafe access at the top of `manifest.toml` (before the first `[table]`):

```toml
id = "my-inspector"
# name, version, author, description
unsafe = true

[interests]
events = ["READY"]
client_ops = [2]
requests = [{ path = "/auth/**", body = true }]
```

All four conditions must be true or the plugin does **not** run at all (no fallback to sandboxed mode):

| Location | Required value |
|---|---|
| `manifest.toml` | `unsafe = true` |
| `config.toml` `[user-plugins.<id>]` | `enabled = true` |
| `config.toml` `[user-plugins.<id>]` | `allow_unsafe = true` (no UI switch by design) |
| `config.toml` `[general]` | `allow_unsafe_plugins = true` (or **Unsafe Plugins** toggle in **General**) |

```toml
[general]
allow_unsafe_plugins = true

[user-plugins.my-inspector]
enabled = true
allow_unsafe = true
```

Changes apply within ~1 s; removing any flag stops the plugin. The UI marks unsafe plugins `[UNSAFE]` and logs a warning on each start.

With unsafe access:

- `[interests]` accepts any path (including `**` over auth routes), `READY` / `READY_SUPPLEMENTAL` / `RESUMED`, and ops `1`, `2`, `6`.
- `req.headers` exposes and permits editing all headers (repeated headers are joined into one string).
- `req.path`, `req.query`, bodies, events, and gateway ops are passed raw without `[redacted]`.
- `modify` and `pawcord.gateway.inject` may emit `READY`.

Unchanged guarantees: method/host/path remain fixed, `allowed_hosts` still rejects Discord hosts, large integers stay exact, and all [limits](#sandbox--limits) apply (note: `READY` over 1 MB is skipped and logged). Never write tokens to `pawcord.log` or `pawcord.storage`.

## Trying a Plugin Without Phoenix

```powershell
pawcord.exe dev C:\path\to\my-plugin
```

Plays requests and events to the plugin and prints what it makes of them, again after each change of its files. It uses `replay.jsonl` in the plugin's folder, or made-up samples if there is none.

| Option | |
|---|---|
| `--events <file>` | Another recording |
| `--set <key=value>` | A setting, as in `config.toml`; repeatable |
| `--allow-unsafe` | Lets a plugin with `unsafe = true` run |
| `--once` | Ends after one run, with an error if the plugin made a mistake |

`pawcord.exe --record C:\path\to\my-plugin` starts Phoenix as always and appends everything that plugin's `[interests]` match to its `replay.jsonl`, up to 10 MB. Logins and tokens are redacted, also for unsafe plugins.

> [!WARNING]
> A recording has other people's messages in it. Look through it before you share or commit it.

## Installing From Git

```powershell
pawcord.exe install https://example.com/someone/plugin.git --commit 0123abc
```

Shows the plugin's permissions, hosts, and interests, and asks before it writes anything. It needs `git`, reads only the manifest and the script, and takes one fixed commit: the one given, or the newest at that moment. `--path` names the plugin's folder if it is not at the top of the repository. A new plugin stays off. One that is replaced moves to `backups\`; if it was on, the new version runs at once.

## Auditing Third-Party Plugins

Plugins see every message/request matching `[interests]` and can exfiltrate data to `allowed_hosts`. `pawcord.log` prints each plugin's permissions and `allowed_hosts` while it is disabled. Read the script before enabling it.
