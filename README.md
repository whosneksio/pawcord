# pawcord

Plugins and themes for **Discord Phoenix** (Discord's native `gpui` Windows client), written in Rust. Windows x64 only, Rust 1.88+ (MSVC).

> [!WARNING]
> Proof of concept / personal playground. Phoenix updates can break native hooks. Client mods violate Discord's ToS.

## Built-in Features

- **NoTrack**: drops telemetry and tracking requests, and keeps crash reports from Sentry.
- **SilentTyping**: suppresses outgoing typing indicators.
- **MessageLogger**: keeps deleted messages in red and tracks edits, also after a restart.
- **PhoenixAccess**: spoofs the Phoenix feature flag (off by default; requires Phoenix restart).
- **CustomRPC**: shows an activity of your own on your profile, with timer, party, pictures and buttons (off by default).
- **Themes**: dark theme recolouring in `.rdata` (`black`, `moss`, `plum`, `abyss`, `ember`, tint, accent, per-colour overrides).
- **CSS themes**: your own `.css` files in the folder `themes`, picked in the settings and reloaded live.
- **Quick CSS**: your own colours in `quick.css`, applied live in dark and light themes, with an editor inside Phoenix.
- **Settings UI**: injected pawcord section inside Phoenix's settings (General, Plugins, Themes, Backup & Diagnostics).
- **User plugins**: sandboxed JavaScript plugins running on QuickJS with hot reload.

## Build & Run

Requires Windows x64 and Rust 1.88+ with MSVC build tools (`aws-lc-rs` uses `prebuilt-nasm`, so NASM is not required).

```powershell
cargo build --release --workspace
.\target\release\pawcord.exe
```

`pawcord.exe` and `pawcord_payload.dll` must stay in the same directory. Use `--help` for flags (`--data`, `--safe-mode`, `--pid`, etc.).

> Running `pawcord.exe` terminates and restarts any running Discord instance. Closing its window closes Discord. It logs to a console window, which stays open after a failed start so that you can read why. The page **Console** in Discord's settings has the same log.

Tests and post-update native target verification (read-only, does not launch Phoenix):

```powershell
cargo test --workspace

$env:PHOENIX = "<path to Discord.exe>"
cargo test --release -p pawcord-payload --lib -- --ignored --nocapture
```

### Configuration

Settings live in `%LocalAppData%\pawcord\config.toml` (editable directly or via the pawcord settings section in Phoenix). Logs are `pawcord.log` and `payload.log` in its folder `logs`. `data` has the CA, saved messages and what plugins keep; `state` can be deleted while pawcord is closed.

```toml
# [plugins.*] configures built-in Rust plugins.
[plugins.SilentTyping]
enabled = false

# [user-plugins.<id>] configures QuickJS plugins in %LocalAppData%\pawcord\plugins\<id>.
[user-plugins.no-shouting]
enabled = true

[theme]
preset = "plum"        # black, moss, plum, abyss, ember
accent = "#ff7a59"
```

Plugin switches, `debug`, `banner`, `css`, `quick_css` and the settings of `CustomRPC` apply live; other theme settings and `PhoenixAccess` require a Phoenix restart.

### Your own banner

The head of the pawcord page can show a picture of yours (PNG, JPEG, GIF or WebP, up to 16 MB). It fills the banner, so a wide one fits best:

```toml
[general]
banner = 'C:\Users\me\Pictures\banner.png'
```

Use single quotes, so that the backslashes stay as they are. A name without a folder is looked for next to `config.toml`. Without a picture that can be read, and in Safe Mode, the banner is purple.

### CustomRPC

```toml
[plugins.CustomRPC]
enabled = true
type = "playing"               # playing, streaming, listening, watching, competing
name = "Trolley Surfer"        # required
details = "Tryharding"
state = "In a party"
party_size = 1
party_max = 99999999
timer = "now"                  # none, now, clock (time of day), custom (start and end, ms since 1970)
application_id = "1108588077900898414"
large_image = "lastfm-large"   # name of an asset of that application, or a link
button1_text = "Click dis"
button1_url = "https://example.com"
```

- Also: `details_url`, `state_url`, `stream_url`, `large_text`, `large_url`, `small_image`, `small_text`, `small_url`, `button2_text`, `button2_url`. The gear of CustomRPC under **Plugins** opens a window with all of them and a preview.
- Pictures are links, or assets that you upload to an application of your own at [discord.com/developers](https://discord.com/developers/applications). Both need its `application_id`. For a link, pawcord asks Discord with your login to take the picture in, as Discord itself does for games. The login goes nowhere else and is not saved. The preview shows them while the plugin is on.
- Changes reach Discord within 5 seconds, once Phoenix has said whether you are online. Otherwise they come with its next presence update.
- If nothing shows, look into `pawcord.log`, and whether Discord shares your activity (Activity Privacy).

### CSS Themes

Put `.css` files into `%LocalAppData%\pawcord\themes` (**Themes Folder** under Themes in the settings opens it) and turn one on there, or with `css = "ocean.css"` in `[theme]`. New files show up by themselves, and a change counts as soon as you save it. One is on at a time; it goes over the built-in theme, and Quick CSS goes over it. What may be in them is the same as for Quick CSS.

### Quick CSS

Turn on **Enable Quick CSS** under Themes in the settings (`quick_css = true` in `[theme]`), then use **Edit Quick CSS** there or any editor on `%LocalAppData%\pawcord\quick.css`:

```css
:root {
    --my-accent: #c45ca4;
    --background-brand: var(--my-accent);
}
.theme-dark {
    --background-base-low: #16181d;
}
```

- Only colours can be set, by Phoenix's own names. Selectors are `:root`, `.theme-dark` (also Darker and Midnight), `.theme-light` and `@media (prefers-color-scheme: dark | light)`, which follows Discord's theme.
- Values are hex, `rgb()`, `hsl()`, `transparent` and `var(--name, fallback)`. The last rule wins.
- A mistake is shown with its line and column, and the colours from before stay.
- Gradient themes may keep some of their colours until Discord restarts.

## Architecture

```mermaid
flowchart TD
    A["pawcord.exe (launcher)"] --> B["Bind local TLS proxy (127.0.0.1:port)"]
    A --> C["Spawn Discord Phoenix (suspended)"]
    C --> D["Inject pawcord_payload.dll"]
    D --> E["Call pawcord_init"]
    E --> F["1. crypt32 IAT hooks (in-process CA trust)"]
    F --> G["2. ws2_32 IAT hooks (hosts -> 127.77.0.1 -> proxy)"]
    G --> H["3. CreateProcessW IAT hook (re-inject on respawn)"]
    H --> I["4. Theme patch (.rdata colour JSON)"]
    I --> J["5. MinHook inline hooks (deleted msgs, settings UI, toasts)"]
    J --> K["Resume Phoenix"]
    K --> L["Routed HTTP / CDN / Gateway traffic"]
    L --> M["Local TLS proxy"]
    M --> N["Built-in Rust plugins"]
    N --> O["QuickJS user plugins"]
    O --> P["Discord upstream"]
    K -. "voice (*.discord.media) / updater" .-> P
```

1. `pawcord.exe` starts a local TLS proxy, spawns Phoenix suspended, injects `pawcord_payload.dll`, calls `pawcord_init`, then resumes Phoenix.
2. `pawcord_payload.dll` installs IAT hooks (`ws2_32`, `crypt32`, `kernel32`), redirects Discord hosts via sentinel `127.77.0.1` to `127.0.0.1:<port>`, trusts the local DPAPI-protected CA in-process only, rewrites theme JSON in `.rdata`, and installs MinHook inline hooks.
3. The proxy terminates TLS, preserves gateway header casing and continuous per-direction compression streams, executes built-in and QuickJS user plugins, and forwards upstream.

Phoenix's binaries on disk and the Windows certificate store are never modified.

## Technical Matrix

### Network & Proxy

| Capability | Support | Details |
|---|---|---|
| HTTP API proxy | ✅ | `discord.com`, `ptb.discord.com`, `canary.discord.com` |
| CDN proxy | ✅ | `cdn.discordapp.com` |
| Gateway WebSocket proxy | ✅ | `gateway*.discord.gg` (no extra `.` in subdomain); header case preserved; continuous per-direction stream recompression |
| Voice / RTC traffic | ❌ | `*.discord.media` intentionally unrouted |
| Updater traffic | ❌ | `updates.discord.com` intentionally unrouted |
| In-process TLS trust | ✅ | `crypt32` IAT hooks relax unknown root / missing revocation only for pawcord's name-constrained CA on routed hosts |
| IPv6 bypass prevention | ✅ | `getaddrinfo` returns `WSAHOST_NOT_FOUND` for `AF_INET6` on routed hosts |

### Injection, Lifecycle & Themes

| Capability | Support | Details |
|---|---|---|
| Process spawn & inject | ✅ | Spawns suspended, injects DLL, invokes `pawcord_init` |
| Respawn survival | ✅ | `kernel32!CreateProcessW` IAT hook re-injects on self-restart |
| Safe Mode / Bare Mode | ✅ | `unclean-starts` counter: 2 = `Safe` (no user plugins; only page + sidebar inline hooks), 3+ = `Bare` (no inline hooks); `--safe-mode` forces `Safe` |
| Unloading hooks / DLL | ❌ | Hooks and DLL stay resident for process lifetime |
| Panic isolation | ✅ | `HookGuard` catches panics (`panic = "unwind"`), disables offending hook after first panic |
| Dark theme recolouring | ✅ | Rewrites `.rdata` colour JSON before first read |
| Live colours, light theme (Quick CSS) | ✅ | Rewrites Phoenix's colour tables in memory; colours only, no layout or fonts |
| MessageLogger persistence | ✅ | On by default; keeps deleted and edited messages for `persist_days` (30) in `deleted-messages.bin`, encrypted with DPAPI. `persist = false` turns it off |

### User Plugins (QuickJS Sandbox)

| Capability | Support | Details |
|---|---|---|
| Sandboxed JS runtime | ✅ | Per-plugin `rquickjs` thread (32 MB heap, 256 KB stack; `rust-alloc` disabled) |
| Script / setting hot reload | ✅ | Reloads within ~1 s. **Reload Plugins** also finds new folders and changed manifests, without a restart |
| Adding a new plugin folder | 🚧 | Requires restarting `pawcord.exe` |
| Secret redaction | ✅ | Blocks auth/billing/MFA/OAuth paths, allowlists headers, redacts secret JSON keys as `[redacted:N]`, restores rounded ints (`keep_numbers`) |
| Unsafe plugins | ✅ | Requires manifest `unsafe = true`, `[general] allow_unsafe_plugins`, and `[user-plugins.<id>] allow_unsafe` (no UI toggle) |
| `pawcord.storage` / `fetch` / `inject` | ✅ | 1 MB storage, 4 concurrent fetches (10 s / 1 MB), 20 injected events/s (1 MB), `injectAll` for 100 at once |
| `pawcord.ui.toast` | 🚧 | Queued via `toasts.jsonl` (polled 250 ms, 32 KB cap, 5 / 10 s rate limit) |
| Timers | ✅ | `setTimeout`, `setInterval`; 50 at once, from 50 ms |
| Names of channels, servers, users | ✅ | `pawcord.state`, permission `names` |
| Voice states and presences | ✅ | `pawcord.state`, permissions `voice` and `presence`; 10,000 of each |
| Local slash commands | ✅ | `pawcord.commands`; never sent to Discord unless the command says so |
| Dev mode | ✅ | `pawcord.exe dev <folder>` plays recorded or made-up events; `--record <folder>` makes a recording |
| Web APIs / Imports | 🚧 | `URL`, `URLSearchParams`, `atob`, `btoa`; no `crypto`, `Intl`, `WebAssembly`, or module imports |
| Custom plugin UI | ❌ | Settings UI supports text fields, toggles, numbers, choices, colours, lists, and long texts |
| Install from Git | ✅ | `pawcord.exe install <url>`; pinned to one commit, asks first |
| Plugin browser / store | ❌ | By hand in `%LocalAppData%\pawcord\plugins\`, or with `install` |

<details>
<summary>Native hook targets (Phoenix 2.0.102170)</summary>

Offsets are cached in `offsets-cache.json` keyed by PE header hash + `ResolutionPlan::key` (2 s sync scan, 120 s background scan fallback). Shape matching (`Exact`, `SameLayout`, `SameArguments`) allows limited update tolerance; features fail closed individually.

| Feature | Module | Support | Targets |
|---|---|---|---|
| Red deleted messages | `deleted.rs` | ✅ | Inline hooks: `push_message_text`, `message_run_colour`, `remove_message_now` |
| Settings page (hidden page 16) | `page.rs` | ✅ | 24 targets: 4 hooked (`settings_page_allowed`, `settings_page_name`, `phoenix_page_render`, `phoenix_page_message`), 20 called; `ui_picture`, for your own banner, is optional |
| Settings sidebar section | `sidebar.rs` | ✅ | 4 targets: `sidebar_logout_row` hooked; `sidebar_grow` called; 2 offset guards |
| Native toasts | `toasts.rs` | 🚧 | 7 targets: `app_flush` hooked; `toast_new`, `toast_show`, `app_defer`, `toast_allocate` called; 2 optional window proc guards |

</details>

## Plugin Hooks

| Hook | Trigger | Time limit | Async | Actions |
|---|---|---|---|---|
| `onStart` | Script loaded | 1 s (to first `await`) | ✅ | - |
| `onStop` | Disable / reload | 250 ms | Not awaited | - |
| `onRequest` | Matching API request | 250 ms run / 2 s total | ✅ | `allow`, `modify({ json, query, headers })`, `respond`, `drop` |
| `onResponse` | HTTP 200 JSON response | 250 ms run / 2 s total | ✅ | `allow`, `modify({ body })`, `respond`, `drop` |
| `onDispatch` | Matching gateway event | 25 ms | ❌ | `allow`, `modify({ name, data })`, `drop` |
| `onClientOp` | Matching outgoing gateway op | 25 ms | ❌ | `allow`, `modify({ data })`, `drop` |

Circuit breaker disables a plugin after **3 timeouts** (total since load) or **5 consecutive errors**. Full types live in [`types/pawcord.d.ts`](types/pawcord.d.ts); docs are in [`docs/writing-plugins.md`](docs/writing-plugins.md)

### Minimal Plugin Example

Create `%LocalAppData%\pawcord\plugins\no-shouting\`:

`manifest.toml`:

```toml
id = "no-shouting"
name = "No Shouting"
version = "1.0.0"
author = "you"
description = "Lowercases ALL-CAPS messages."

[interests]
requests = [{ method = "POST", path = "/channels/*/messages", body = true }]
```

`index.js`:

```js
export function onRequest(req) {
  const content = req.json?.content;
  if (typeof content !== "string" || !/[A-Z]/.test(content) || content !== content.toUpperCase()) {
    return allow();
  }
  return modify({ json: { ...req.json, content: content.toLowerCase() } });
}
```

Restart `pawcord.exe` and enable it under Plugins in Phoenix's settings.

## Workspace Crates

| Crate | Responsibility |
|---|---|
| [`launcher`](crates/launcher) | `pawcord.exe`: config, DPAPI CA storage, process injection, Safe Mode, console, page IPC |
| [`payload`](crates/payload) | `pawcord_payload.dll`: IAT hooks, respawn, `.rdata` theming, native inline hooks |
| [`proxy`](crates/proxy) | HTTPS + gateway WebSocket proxy, recompression, plugin registry |
| [`builtin`](crates/builtin) | Built-in Rust plugins (`NoTrack`, `SilentTyping`, `MessageLogger`, `PhoenixAccess`, `CustomRPC`) |
| [`scripting`](crates/scripting) | QuickJS runtime, manifest, sandbox, redaction, storage, `fetch`, hot reload |
| [`plugin-api`](crates/plugin-api) | Shared `Plugin` trait, `hosts`, bridge, page IPC, toasts, catalog, theme |
| [`hooks`](crates/hooks) | IAT/MinHook inline hooks, `ResolutionPlan`, `OffsetCache`, `HookGuard`, injector |
| [`scanner`](crates/scanner) | PE reader and signature/pattern/shape function finder |
| [`cert`](crates/cert) | Name-constrained local CA and leaf cert generation |

## Not affiliated

Not affiliated with Discord Inc. "Discord" is a trademark of Discord Inc.
