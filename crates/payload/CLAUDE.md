# payload

The DLL inside Phoenix. The root `CLAUDE.md` has the general invariants.

## Startup (`lib.rs`, `set_up`)

Phoenix is still suspended. Order matters: `tls`, `net`, `respawn`, `theme::apply`, `native::start`.
- `tls` and `net` are required; an error ends the setup. The others only log and go on.
- IAT hooks: `crypt32` (chain, policy), `ws2_32` (`connect`, `getaddrinfo`), `kernel32!CreateProcessW`.
- `respawn` injects the payload again when Phoenix restarts itself.
- `reports` keeps crash reports from Sentry while NoTrack is on: `getaddrinfo` doesn't find `hosts::is_sentry`, and
  `CreateProcessW` changes Sentry's address in a helper's environment (`SENTRY_DSN`, `HOOK_SENTRY_DSN`). The helper has it
  until Phoenix restarts. `discord_clips.exe` has an address of its own inside, which is not covered.
- `theme` rewrites Phoenix's colour JSON in `.rdata` before anything reads it.

## Native hooks (`native.rs`)

- Each feature module has `targets()`; `plan()` joins them. New hooks go there, not into `set_up`.
- `Target` = id, feature, `Strategy`, expected `Fingerprint` (size and address-free code hash), optional `Detour`.
  Without a detour, it is only called or read from.
- Every hit, cached ones too, must match its fingerprint, or else its shape in `shapes.txt` as far as its `Tolerance`
  allows. A feature goes in only if all its required targets are found.
- `Tolerance`: `Exact` for code whose stack frame or instructions we know places in (sidebar, `ui_button_message`), and
  for small functions of `quick.rs` and `editor.rs`, which have lookalikes;
  `SameLayout` (default) lets registers, stack frame and up to a fifth of the instructions change, but no structure
  offset or constant; `SameArguments` lets those change too, only for functions that get nothing whose layout we rely on.
- The search for shapes runs only for what the exact one did not find. Leaf functions have to be exact.
- After changing a target, write `shapes.txt` anew: the ignored test `the_shapes_are_up_to_date` with
  `PAWCORD_WRITE_SHAPES=1`. Only from a Phoenix in which every function is found as expected.
- Addresses come from `offsets-cache.json` (per build and per set of targets), else a 2 s search. If that times out, a
  120 s background search fills the cache for the next start. `complete` in it means that the search looked
  everywhere, so what is missing is not searched for again.
- In Safe Mode, only the features of `in_safe_mode` go in, but the search is for all. In `Mode::Bare`, nothing does.
- `prepare` of `page`, `sidebar`, `toasts`, `quick`, `editor`, `editor::dialog` and `editor::form` must run before `plan.install`.
- Detours are `extern "C-unwind"`. Own logic runs in `HookGuard::run`, which turns a hook off after its first panic;
  the original and all other Phoenix functions are called outside it.

## Targets: Phoenix 2.0.102170

All struct offsets, message ids and hashes are for this build. After an update, run the ignored test (root
`CLAUDE.md`). For a lost target, check signature and offsets again; never just replace the hash.

| Feature | Module | Targets |
|---|---|---|
| red deleted messages | `deleted.rs` | hooks `push_message_text`, `message_run_colour` |
| your own deleted messages stay | `deleted.rs` | hook `remove_message_now` |
| pawcord page in the settings | `page.rs` | 24: hooks `settings_page_allowed`, `settings_page_name`, `phoenix_page_render`, `phoenix_page_message`; 20 only called (`ui_*`, `app_redraw`, `allocate`); `ui_picture` is optional |
| pawcord section in the sidebar | `sidebar.rs` | 4: hook `sidebar_logout_row`; `sidebar_grow` is called; `sidebar_render`, `sidebar_page_row` guard the offsets |
| toasts | `toasts.rs` | 7: hook `app_flush`; `toast_new`, `toast_show`, `app_defer`, `toast_allocate` are called; `window_procedure`, `window_own_messages` are optional and vouch for `NUMBER` |
| quick css | `quick.rs` | 8, only called: `quick_table`, `quick_theme`, `quick_derive`, `quick_drop_derived`, `quick_set_theme`, `quick_tell_parts`, `quick_tell_windows`, `quick_redraw`. Needs toasts |
| quick css editor | `editor.rs` | 16, only called: `editor_*`. Needs the page and quick css |
| plugin settings in a window | `editor/dialog.rs` | 2, only called: `dialog_tree`, `dialog_mount`. Needs the editor |
| text fields in the settings window | `editor/form.rs` | 10, only called: `form_*`; the 3 `form_picture*` are optional. Needs the window |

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
- A plugin with something to set has a gear before its switch (`plugin_row`). It opens a modal (`editor/dialog.rs`) with
  `Content::of_plugin`. Without the modal, as in Safe Mode, they are a view inside the
  Plugins tab (`View::plugin`). A modal scrolls by itself when it is taller than the window. Page and modal have their own `View` and list of acts, see `Place` in `page.rs`.
- Elements of the page (`Node`) are not those that a modal's list takes (`Element`): never mix them. `dialog_tree` and
  `dialog_mount` turn one into the other, and pass the clicks on as the same bytes.
- `editor/form.rs` has the text fields (`Block::Inputs`), for one-line texts and numbers. They stand in `gpui`'s `Div`, whose
  style has the places of `page::style`. Without them, texts have `editor/value.rs`, and numbers the button "Edit in config.toml".
- `form::collect` compares the fields with `Form::held` for each drawing. Changes wait in `TYPED` until the user pauses
  or the window is closed; `Switches::type_in` writes them, but not a wrong number, which the label tells (`judge`).
- `editor/value.rs` edits one string, list or colour (`Act::EditHere`), with the functions of `editor.rs` only. In the window, it takes
  the place of the settings (`is_in_dialog`), so there is never a modal over another; for the page, it is a modal of its own.
  It reads and writes `config.toml` through `quick::off_ui_thread`; `settle` then does the rest on the UI thread. Escape
  loses the draft, a mistake does not. Without the editor or live Quick CSS, the button is "Edit in config.toml" (`has_editor`).
- `fill` puts values into the fields: when the window opens and after a reset, never while the user types.
- `Column::add_card` lays the pictures of the preview over the card, whose picture is always at `CARD_EDGE`. The links come from
  the launcher (`PageState::pictures`), since only it knows the ids; Phoenix loads them by itself.
- `CUSTOM_RPC` in `tabs.rs` says which settings of CustomRPC stand next to each other; a test checks that none is missing.
- `knobs.rs` works out the value after
  a click, starting from `config.toml`, not from `page-state.json`, which is up to a second behind.
- `ui_note` takes any colour: colour 10, with the value 0xRRGGBBAA.
- `find_style` reads the function for an element's style out of `ui_gap`; its offsets are in `mod style`. With it, `Parts::banner` draws the
  head of the General page from plain boxes, and `Parts::grid` gives buttons the same width. Without it, both are plainer.
- The user's own banner is a `RawPicture`, which we fill as Phoenix's own function would: that one is too small to be found.
  Its link leads to our proxy (`PageState::banner`). Safe Mode leaves it out.
- `Button::icon` is one of Phoenix's icon numbers. Take one from a button of Phoenix's; the gear is 0x22a.
- After the banner, the General page has a status: `Tone` gives notes and squares their colour. Red is for what does not work,
  yellow for a restart that is needed and Safe Mode. Its restart button takes two clicks (`Act::AskRestart`).
- `switches.rs` flips lines of `config.toml`, always with `put`: `insert` of `toml_edit` loses the comment above a key. `refill`
  keeps the comments in a list; other buttons send an `Action` to the launcher through `page-requests.txt`.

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

## Quick CSS

- No hook. Phoenix has four tables with 752 colours each in its own writable memory (`quick_table`, from 0x60 on, in
  the order of the names). `quick.rs` writes over them on the UI thread, then does what Phoenix does for a new theme.
- Before the first write, every table must equal one of the themes in the JSON. Else nothing is written (`refused`).
- A thread reads, checks and writes the files. The UI thread only gets finished colours (`PENDING`) and `STATE`.
- `toasts::on_ui_thread(job)` runs a function with the app, soon, through the hook of toasts. Jobs must not panic.
- Known limits: colours that Phoenix has already mixed into something of its own, such as gradient themes, may stay
  until a restart.
- The editor is a modal in Phoenix's own layer (`WindowModalHost`, found by `editor_layer` from window and app).
  Phoenix calls `build` for each drawing, and frees the `Rc`s that we give it (`handler`: two counts and one number).
- The text field is made once per window and kept, so a draft survives closing the modal. `Editor::next` decides
  between the draft and the file.
- `set_text` replaces the text; its neighbour with almost the same arguments inserts at the cursor.
- What the UI thread wants done with the file goes through `quick::save` and `quick::open_file`.
