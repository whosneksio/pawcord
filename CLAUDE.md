# pawcord

Plugins for Discord Phoenix, the native (Rust, `gpui`) Windows client. Windows x64 only, Rust 1.88+, MSVC.

## Architecture

1. `pawcord.exe` (launcher) binds a local TLS proxy, starts Phoenix suspended, injects `pawcord_payload.dll`,
   calls its export `pawcord_init`, then lets Phoenix run.
2. The payload redirects the hosts in `plugin-api/src/hosts.rs` to the proxy, accepts the proxy's CA in this
   process only, recolours themes in memory, and hooks Phoenix functions for deleted messages and settings pages.
3. The proxy decrypts HTTP and gateway traffic, runs the plugins, and forwards to Discord.

Phoenix's files and Windows' certificate store are never changed.

| Crate | Job |
|---|---|
| `cert` | Local CA, limited to Discord's domains by name constraints, and its leaf certificates |
| `plugin-api` | `Plugin` trait, and everything launcher and payload agree on: hosts, bridge, page IPC, toasts, catalog, theme, Quick CSS parser |
| `proxy` | HTTPS and gateway WebSocket proxy, recompression, plugin registry |
| `builtin` | Built-in plugins: NoTrack, SilentTyping, MessageLogger, PhoenixAccess, CustomRPC |
| `scripting` | JavaScript plugins on QuickJS: manifest, sandbox, redaction, storage, fetch, hot reload |
| `scanner` | PE image reader; finds functions by fingerprint, pattern, text, call site or, if they changed a little, shape |
| `hooks` | IAT and inline (MinHook) hooks, `ResolutionPlan`, `OffsetCache`, `HookGuard`, injector |
| `payload` | The injected DLL; see `crates/payload/CLAUDE.md` |
| `launcher` | `pawcord.exe`: config, CA storage, process control, Safe Mode, console, the launcher's side of the pages |

`plugin-api`, `cert` and `scanner` depend on no other crate here. `payload` and `launcher` share code only
through `plugin-api` and `hooks`.

## Commands

Run from the workspace root.

| Task | Command |
|---|---|
| Release build | `cargo build --release --workspace` |
| All tests | `cargo test --workspace` |
| One crate / one test | `cargo test -p pawcord-proxy` / `cargo test -p pawcord-payload <name>` |
| Lint | `cargo clippy --workspace --all-targets` |
| Format | `cargo fmt --all` (check: `cargo fmt --all --check`) |
| Inspect a Phoenix build | `cargo run --release -p pawcord-scanner --example inspect -- <Discord.exe>` |
| Check all native targets | set env `PHOENIX` to `Discord.exe`, then `cargo test --release -p pawcord-payload --lib -- --ignored --nocapture` |

- `pawcord.exe` and `pawcord_payload.dll` must be in the same folder. Build the workspace, not one of them.
- The last two commands only read the file; Phoenix does not start.
- `launcher/tests/injection.rs` injects the real DLL into a pretend Phoenix. Its ignored test
  `pretend_phoenix` is a helper process: don't run it by itself.
- Running `pawcord.exe` ends and restarts the user's real Discord, and closing it ends that Discord. Don't do it unasked.

## Invariants

**Payload and hooks**
- `DllMain` runs under the loader lock. It only stores the module handle; all work belongs in `pawcord_init`.
- `payload` must never link `gpui`: a second copy has other type ids and layouts. Call Phoenix's own functions.
- Release keeps `panic = "unwind"`, because hook guards use `catch_unwind`.
- Never call Phoenix's functions inside `HookGuard::run`: catching a panic from its copy of std aborts.
- Hooks and the DLL are never unloaded.
- Native features fail closed, one by one. Proxy plugins must work with all native hooks out.

**Code rules**
- `undocumented_unsafe_blocks` and `unsafe_op_in_unsafe_fn` are denied: every `unsafe` block needs `// SAFETY:`.
- `builtin`, `cert`, `plugin-api`, `proxy` and `scripting` have `#![forbid(unsafe_code)]`.

**Network**
- `hosts.rs` is the only list of routed hosts, used by both sides. Voice and the updater are left out on purpose.
  Sentry isn't routed either: the payload blocks it while NoTrack is on (`payload/src/reports.rs`).
- `tls.rs` forgives only an unknown root and missing revocation data, only for our exact CA and routed hosts.
- `Hub` keeps the headers of Phoenix's last login in memory for one request only: `external_asset`, for the links to
  pictures of `CustomRPC`. No plugin gets to see them. Don't offer it to scripts.
- `Banner` answers `cdn.discordapp.com/pawcord/…` with the picture of `[general] banner`. Nothing below that path is ever
  sent to Discord.
- `CustomRPC` adds to Phoenix's own login (op 2) and presence (op 3). `Registry` keeps the last op 3 as it was before the
  plugins; `EventInjector::refresh_presence` sends it through them again, at most every 5 s.
- Plugins get only what `Interests` names. `on_dispatch` blocks the gateway; anything that waits uses `Defer`.
- The gateway handshake needs its header case preserved, and each direction is one continuous compressed stream.

**User plugins**
- `rquickjs` must stay without its `rust-alloc` feature, which turns `set_memory_limit` (32 MB) off.
- `secrets.rs` keeps logins from plugins: private paths, session ops 1/2/6, READY and RESUMED, and all headers
  not on its allowlist. Secret JSON values become `[redacted:N]`; an edit may keep or delete a marker, but a
  moved one is refused. New data for scripts must go through it.
- Timers live on the script's thread (`Worker::work`); the functions stay in `prelude.js`. A call that waits goes before
  the next timer.
- The page's Reload Plugins is `UserPlugins::reload_all`: it retires every `UserPlugin`, reads the folder anew, and the
  proxy swaps them with `Switches::replace`. Deferred events keep the list they started with (`Next`).
- `names.rs` is one hidden plugin in front of the user's, there only if a manifest has the permission `names`. `states.rs`
  is another, for `voice` and `presence`. It takes fields out one by one: activities and voice states have secrets.
- `commands.rs` knows which script has which command. A script lets go of them in `Engine::stop`, not when it is turned off
  after mistakes: `on_request` then drops a command, since sent as text it could give something away.
- `prelude.js` has `URL` and the like. Compare changes with Node's. Debug builds allow only 14 calls in each other there.
- `replay.rs` is for `pawcord dev` and `--record`. A recording is always redacted, also for unsafe plugins.
- `keep_numbers` restores integers that JavaScript rounded, such as snowflakes.
- Settings come from the manifest and from `defineSettings` in the script; for the same key the manifest counts. A
  plugin that is off never runs, so its script's settings are known only once it has run.
- Unsafe access needs all of: manifest `unsafe = true`, `enabled` and `allow_unsafe` under
  `[user-plugins.<id>]`, and `[general] allow_unsafe_plugins`. `allow_unsafe` has no switch in the UI on purpose.
- `types/pawcord.d.ts` is compiled in and written to the user's plugins folder. An API change touches it,
  `prelude.js`, `docs/writing-plugins.md` and `docs-site/`.

**Safe Mode** (`launcher/src/safe_mode.rs`)
- The launcher counts bad starts in a row in `unclean-starts`: +1 before each start, 0 after 60 s in which Phoenix's
  windows answer. Two hung polls in a row, 5 s apart, make a session bad again until it answers.
- Exit code 0, closing pawcord and a restart set it to 0, unless Phoenix was frozen. `--pid` starts don't count.
- Before a start: 2 = `Mode::Safe` (no user plugins; only the page and sidebar hooks), more = `Mode::Bare` (no inline
  hooks at all). The proxy, built-in plugins, themes and import hooks always stay. `--safe-mode` asks for `Safe`.
- `bridge::Settings::mode` tells the payload, also after Phoenix restarts itself. `UserPlugins::hold` keeps scripts out.
- The way back is the action `resume-normal`, from a button on the pages.

**Quick CSS** (`plugin-api/src/css.rs`, `payload/src/quick.rs`, `payload/src/editor.rs`)
- `css.rs` knows only colours: `--name: value` in `:root`, `.theme-dark`, `.theme-light` and
  `@media (prefers-color-scheme: …)`, with `var()`. Anything else is a `Mistake` with line and column, never a panic.
- All selectors count the same, so the last rule wins. Dark, Darker and Midnight are `.theme-dark`. The media query
  follows Discord's theme, not that of Windows.
- After a mistake, the last good colours stay. `[theme] quick_css` needs no restart: compare `Theme::before_start`.
- `[theme] css` names one file in the folder `themes`. `quick.rs` lists that folder, compiles the file over Phoenix's palettes and
  `quick.css` over the result. Only names from the listing are opened, so the setting can't lead out of the folder.
- Without the editor's functions, the button "Edit Quick CSS" is gone and settings of plugins open `config.toml`; the file is still followed.

**Toasts** (`plugin-api/src/toast.rs`, `payload/src/toasts.rs`)
- `Toast::tidy` is the only place with limits on text and time; both sides use it. The file stops at 32 KB.
- Phoenix's own toast layer shows them: one at a time, one text, three looks. Never read files on the UI thread.

## Runtime files

All in `%LocalAppData%\pawcord`, or the folder given with `--data`.

| File | Written by | Purpose |
|---|---|---|
| `config.toml` | launcher (template), page, user | All settings |
| `state\page-state.json` | launcher | User plugins, their problems, their settings with values, and links to the pictures of CustomRPC and the banner, for the page |
| `state\page-requests.txt` | payload | One `Action` word per line; launcher polls every 200 ms |
| `quick.css` | user, editor in Phoenix, launcher (template) | The user's own colours; payload looks at it every 250 ms |
| `themes\*.css` | user | Themes of the user's own; payload looks at them every 250 ms |
| `state\native-report.json` | payload | What was hooked, once per start; launcher takes it |
| `state\offsets-cache.json` | payload | Function addresses; only for the same build (hash of the PE headers) and the same targets (`ResolutionPlan::key`) |
| `state\unclean-starts` | launcher | Bad starts in a row, for Safe Mode |
| `state\toasts.jsonl` | launcher, user plugins | One `Toast` per line; payload polls every 250 ms and takes them |
| `state\pawcord.lock` | launcher | Held open while it runs; a second `pawcord.exe` only requests a restart |
| `logs\pawcord.log`, `logs\payload.log` | launcher, payload | Logs of the last run |
| `data\deleted-messages.bin` | launcher | MessageLogger, unless `persist = false`; encrypted with DPAPI |
| `data\ca.der`, `data\ca.key` | launcher | CA; the key is encrypted with DPAPI |
| `plugins\<id>\installed-from.toml` | `pawcord install` | Repository and commit |
| `plugins\<id>`, `data\plugin-data\<id>`, `backups\` | user, user plugins, launcher | Scripts, their storage, config copies |

- `plugin-api/src/folders.rs` has the folders. `launcher/src/layout.rs` moves the files of earlier versions, which had no `data`,
  `logs` and `state`, once at the start. Only `state` and `logs` may be deleted without losing anything.
- Requests are fixed words, so a line can never name a file or program. Keep it that way.
- Shared files are replaced in one step (`page::replace`), and taken by renaming them first.

`config.toml` holds `port`, `phoenix`, `[general]` (`debug`, `allow_unsafe_plugins`, `banner`), `[plugins.<Name>]`,
`[user-plugins.<id>]`, `[theme]` and `[theme.colors]`.
- Unknown keys are errors at the top level and in `[general]`. `TEMPLATE` in `launcher/src/config.rs` must match
  the defaults; a test checks it.
- Three readers: `launcher/src/config.rs`, `scripting/src/lib.rs`, and the payload (`switches.rs`, `theme.rs`, `quick.rs`).
- Built-in settings for the page are in `plugin-api/src/catalog.rs`; a test compares them with the plugin's own.
  `Plugin::configure` gets each change of the file, and only `CustomRPC` uses it.
- Plugin switches, `debug`, `banner`, `css`, `quick_css` and the settings of `CustomRPC` apply live. Other theme settings and PhoenixAccess need a Phoenix restart.
- The page edits it with `toml_edit`, so the user's comments and layout survive.

## Read when relevant

- `docs/writing-plugins.md`: user plugin manifest, hooks, limits, redaction, unsafe plugins. The only file in `docs/`.
- `docs-site/`: the same API as a Mintlify site; start at `docs.json`.
- `README.md`: user-facing behaviour, themes, checks after a Phoenix update.
- `examples/plugins/`: ten working user plugins.
