# payload

The DLL inside Phoenix. The root `CLAUDE.md` has the general invariants.

## Startup (`lib.rs`, `set_up`)

Phoenix is still suspended. Order matters: `tls`, `net`, `respawn`, `theme::apply`, `native::start`.
- `tls` and `net` are required; an error ends the setup. The others only log and go on.
- IAT hooks: `crypt32` (chain, policy), `ws2_32` (`connect`, `getaddrinfo`), `kernel32!CreateProcessW`.
- `respawn` injects the payload again when Phoenix restarts itself.
- `theme` rewrites Phoenix's colour JSON in `.rdata` before anything reads it.

## Native hooks (`native.rs`)

- Each feature module has `targets()`; `plan()` joins them. New hooks go there, not into `set_up`.
- `Target` = id, feature, `Strategy`, expected `Fingerprint` (size and address-free code hash), optional `Detour`.
  Without a detour, it is only called or read from.
- Every hit, cached ones too, must match its fingerprint, or else its shape in `shapes.txt` as far as its `Tolerance`
  allows. A feature goes in only if all its required targets are found.
- `Tolerance`: `Exact` for code whose stack frame or instructions we know places in (sidebar, `ui_button_message`);
  `SameLayout` (default) lets registers, stack frame and up to a fifth of the instructions change, but no structure
  offset or constant; `SameArguments` lets those change too, only for functions that get nothing whose layout we rely on.
- The search for shapes runs only for what the exact one did not find. Leaf functions have to be exact.
- After changing a target, write `shapes.txt` anew: the ignored test `the_shapes_are_up_to_date` with
  `PAWCORD_WRITE_SHAPES=1`. Only from a Phoenix in which every function is found as expected.
- Addresses come from `offsets-cache.json` (per build and per set of targets), else a 2 s search. If that times out, a
  120 s background search fills the cache for the next start. `complete` in it means that the search looked
  everywhere, so what is missing is not searched for again.
- In Safe Mode, only the features of `in_safe_mode` go in, but the search is for all. In `Mode::Bare`, nothing does.
- `page::prepare`, `sidebar::prepare` and `toasts::prepare` must run before `plan.install`.
- Detours are `extern "C-unwind"`. Own logic runs in `HookGuard::run`, which turns a hook off after its first panic;
  the original and all other Phoenix functions are called outside it.

## Targets: Phoenix 2.0.102170

All struct offsets, message ids and hashes are for this build. After an update, run the ignored test (root
`CLAUDE.md`). For a lost target, check signature and offsets again; never just replace the hash.

| Feature | Module | Targets |
|---|---|---|
| red deleted messages | `deleted.rs` | hooks `push_message_text`, `message_run_colour` |
| your own deleted messages stay | `deleted.rs` | hook `remove_message_now` |
| pawcord page in the settings | `page.rs` | 23: hooks `settings_page_allowed`, `settings_page_name`, `phoenix_page_render`, `phoenix_page_message`; 19 only called (`ui_*`, `app_redraw`, `allocate`) |
| pawcord section in the sidebar | `sidebar.rs` | 4: hook `sidebar_logout_row`; `sidebar_grow` is called; `sidebar_render`, `sidebar_page_row` guard the offsets |
| toasts | `toasts.rs` | 7: hook `app_flush`; `toast_new`, `toast_show`, `app_defer`, `toast_allocate` are called; `window_procedure`, `window_own_messages` are optional and vouch for `NUMBER` |

Small `ui_*` functions have identical copies, so most are found by call site in `phoenix_page_render` (`CalledBy`).

## Settings pages

- The page is Phoenix's hidden page 16. `allowed` always shows it, and remembers whether the account has it anyway.
- `tabs.rs` is plain data: `Tab`, `Block`, `Row`, `Act`. It never calls Phoenix. `page.rs` draws it and carries out clicks.
- Sidebar: Phoenix rebuilds the list for each drawing and adds the logout row last. `logout_row` then finds the row of
  page 16 and inserts the heading and one row per `Tab::ALL`. All rows share Phoenix's own click closure (`Rc<Original>`).
- Routing: a row's click calls `page::open(tab)`, then Phoenix's closure, then redraws both views. `None` is
  Phoenix's own page, which gets the row "Phoenix" if the account has it.
- If the list has no row of page 16 or no logout row, as in a search, it stays as Phoenix made it.
- Without the sidebar feature, the page starts with a button for each tab. The section needs the page feature too.
- A click sends one byte. Phoenix has the low numbers, ours start at `FIRST` (0x40): 192 at most, given out anew for
  each drawing and looked up in `Shown::acts`.
- Texts must live as long as the process (`keep`). Memory that Phoenix frees must come from `page::allocate`.
- Settings of a user plugin are a view inside the Plugins tab (`View::plugin`). `knobs.rs` works out the value after
  a click, starting from `config.toml`, not from `page-state.json`, which is up to a second behind.
- `ui_note` takes any colour: colour 10, with the value 0xRRGGBBAA.
- `switches.rs` flips lines of `config.toml`; other buttons send an `Action` to the launcher through `page-requests.txt`.

## Toasts

- A thread takes `toasts.jsonl` into `QUEUE`. `flush` sits in `App::flush_effects`, which ends every
  update of the app, takes the next toast and gives the app a closure (`app_defer`), which it calls in the same flush.
  The closure calls `toast_show`, which has all main windows show it. A toast without a window would be lost, so
  the first one waits until a window has been visible for 2 s.
- Windows are told by the procedure of their class: their own one is another, put before it at run time.
- With Debug Logging on, the General page has a button for a test toast (`toasts::test`).
- `flush` runs very often: it does nothing unless the thread has set `WANTED`.
- A toast is 0x80 bytes: the text at 0x48, an optional key at 0x60 (a second toast with the same key replaces the first;
  it is no body), the look at 0x7b: 0 plain, 1 success, 2 error.
- `Text::shared` is a text that Phoenix frees. It must be in memory from `allocate`.
- An idle Phoenix does not flush. `nudge` posts `gpui`'s message `WM_USER + 4` with the window's own number, read at
  `NUMBER` from its user data on the UI thread. Without it, toasts wait until something else happens.
