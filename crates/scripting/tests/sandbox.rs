//! What a user plugin can't do, and that its mistakes stay its own.

mod common;

use std::time::{Duration, Instant};

use common::{Bench, Folder, event, request};
use http::{Method, header};
use pawcord_plugin_api::toast::{Level, Toast};
use pawcord_plugin_api::{ClientOp, GatewayAction, HttpAction, Plugin};
use pawcord_scripting::Status;
use serde_json::json;

const EVENTS: &str = "[interests]\nevents = ['E']";
const REQUESTS: &str = "[interests]\nrequests = [{ path = '/**', body = true }]";

fn dispatch(plugin: &dyn Plugin) -> (GatewayAction, serde_json::Value) {
    let mut event = event("E", json!({ "n": 1 }));
    let action = plugin.on_dispatch(&mut event);
    (action, event.data)
}

#[tokio::test]
async fn off_until_turned_on() {
    let folder = Folder::new();
    folder.plugin("t", EVENTS, "export const onDispatch = () => drop();");
    let bench = Bench::start(folder, "").await;
    assert_eq!(bench.status("t"), Status::Off);
    assert!(matches!(
        dispatch(&*bench.plugins[0]).0,
        GatewayAction::Allow
    ));
    bench.folder.configure("[user-plugins.t]\nenabled = true");
    bench
        .until(|bench| bench.status("t") == Status::Running)
        .await;
    assert!(matches!(
        dispatch(&*bench.plugins[0]).0,
        GatewayAction::Drop
    ));
    bench.folder.configure("[user-plugins.t]\nenabled = false");
    bench.until(|bench| bench.status("t") == Status::Off).await;
}

#[tokio::test]
async fn none_runs_while_they_are_held() {
    let folder = Folder::new();
    folder.plugin("t", EVENTS, "export const onDispatch = () => drop();");
    let handle = folder.load("[user-plugins.t]\nenabled = true");
    handle.hold(true);
    let bench = Bench::run(folder, handle).await;
    assert_eq!(bench.status("t"), Status::Off);
    assert!(!bench.handle.starting());
    bench.handle.hold(false);
    bench
        .until(|bench| bench.status("t") == Status::Running)
        .await;
    bench.handle.hold(true);
    bench.until(|bench| bench.status("t") == Status::Off).await;
    assert!(matches!(
        dispatch(&*bench.plugins[0]).0,
        GatewayAction::Allow
    ));
}

#[tokio::test]
async fn toasts_have_limits() {
    let bench = Bench::one(
        EVENTS,
        "const wrong = [undefined, 'text', {}, { title: 1 }, { title: ' ' }, { title: 'a', body: 1 },
           { title: 'a', level: 'fatal' }, { title: 'a', durationMs: 'x' }, { title: 'a', durationMs: NaN }];
         const allowed = wrong.filter((toast) => {
           try { pawcord.ui.toast(toast); return true; } catch { return false; }
         });
         const sent = [pawcord.ui.toast({ title: 'Saved\\nit', level: 'success', durationMs: 1e12 }),
           pawcord.ui.toast({ title: 'x'.repeat(5000), body: 'b', file: 'C:/x' })];
         for (let n = 0; n < 5; n++) sent.push(pawcord.ui.toast({ title: 'more', body: null }));
         export const onDispatch = () => modify({ data: { allowed, sent } });",
    )
    .await;
    let (_, seen) = dispatch(&*bench.plugins[0]);
    // The wrong ones don't count.
    assert_eq!(
        seen,
        json!({ "allowed": [], "sent": [true, true, true, true, true, false, false] })
    );
    let toasts = Toast::take(&bench.folder.0);
    assert_eq!(toasts.len(), 5);
    assert_eq!(
        (toasts[0].title.as_str(), toasts[0].level),
        ("Saved it", Level::Success)
    );
    assert_eq!(toasts[0].duration_ms, 15_000);
    assert_eq!(toasts[1].title.chars().count(), 81);
    assert_eq!(toasts[1].body.as_deref(), Some("b"));
    assert_eq!(toasts[2], Toast::new(Level::Info, "more"));
}

#[tokio::test]
async fn timers_run_and_stop() {
    let bench = Bench::one(
        EVENTS,
        "const seen = [];
         setTimeout((a, b) => seen.push(a + b), 50, 'on', 'ce');
         const never = setTimeout(() => seen.push('never'), 60);
         clearTimeout(never);
         clearInterval(12345);
         let ticks = 0;
         const every = setInterval(() => { if (++ticks === 3) clearInterval(every); }, 1);
         let waited = false;
         export async function onStart() { await new Promise((go) => setTimeout(go, 70)); waited = true; }
         export const onDispatch = () => modify({ data: { seen, ticks, waited } });",
    )
    .await;
    let done = json!({ "seen": ["once"], "ticks": 3, "waited": true });
    bench
        .until(|bench| dispatch(&*bench.plugins[0]).1 == done)
        .await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(dispatch(&*bench.plugins[0]).1, done);
}

#[tokio::test]
async fn timers_have_limits() {
    let bench = Bench::one(
        EVENTS,
        "let set = 0;
         try { for (;;) { setTimeout(() => {}, 1e12); set++; } } catch {}
         let wrong = 0;
         try { setTimeout('code'); } catch { wrong++; }
         export const onDispatch = () => modify({ data: { set, wrong } });",
    )
    .await;
    assert_eq!(
        dispatch(&*bench.plugins[0]).1,
        json!({ "set": 50, "wrong": 1 })
    );
    // One that fails or never ends counts as any other mistake.
    for script in [
        "setInterval(() => { throw new Error('no') }, 1);",
        "setInterval(() => { for (;;) {} }, 1);",
        "setInterval(async () => { throw new Error('no') }, 1);",
    ] {
        let bench = Bench::one("", script).await;
        bench
            .until(|bench| matches!(bench.status("t"), Status::Failed(_)))
            .await;
    }
}

#[tokio::test]
async fn events_can_be_injected_together() {
    let bench = Bench::one(
        &format!("permissions = ['inject_events']\n{EVENTS}"),
        "const one = (event) => ({ event, data: { n: 1 } });
         const tries = [() => pawcord.gateway.injectAll([one('A'), one('READY')]),
           () => pawcord.gateway.injectAll(Array(101).fill(one('A'))),
           () => pawcord.gateway.injectAll([{ event: 'A' }]),
           () => pawcord.gateway.injectAll('A'),
           () => pawcord.gateway.injectAll(Array(100).fill(one('A'))),
           () => pawcord.gateway.injectAll([one('B')]),
           () => pawcord.gateway.injectAll([one('C')])];
         export const onDispatch = () => modify({ data: tries.map((go) => {
           try { go(); return true; } catch { return false; } }) });",
    )
    .await;
    assert_eq!(
        dispatch(&*bench.plugins[0]).1,
        json!([false, false, false, false, true, true, false])
    );
    // Of a list with a wrong one, none went out.
    assert_eq!(bench.injected.0.lock().unwrap().len(), 101);
}

#[tokio::test]
async fn names_need_a_permission() {
    let script = "export const onDispatch = () => { try {
           return modify({ data: [pawcord.state.channel('5'), pawcord.state.guild(4), pawcord.state.user('9')] });
         } catch { return drop(); } };";
    let bench = Bench::one(EVENTS, script).await;
    assert!(matches!(
        dispatch(&*bench.plugins[0]).0,
        GatewayAction::Drop
    ));
    let bench = Bench::one(&format!("permissions = ['names']\n{EVENTS}"), script).await;
    let [keeper, plugin] = &bench.plugins[..] else {
        panic!("the names are not kept")
    };
    let guild =
        json!({ "id": "4", "name": "G", "channels": [{ "id": "5", "name": "c", "type": 0 }] });
    keeper.on_dispatch(&mut event("GUILD_CREATE", guild));
    assert_eq!(
        dispatch(&**plugin).1,
        json!([
            { "id": "5", "name": "c", "type": 0, "guildId": "4" },
            { "id": "4", "name": "G" },
            null
        ])
    );
}

#[tokio::test]
async fn lists_are_settings_too() {
    let folder = Folder::new();
    folder.plugin(
        "t",
        &format!("{EVENTS}\n[settings.ids]\ntype = 'list'\nlabel = 'I'\ndefault = []"),
        "export const onDispatch = () => modify({ data: pawcord.settings.get('ids') });",
    );
    let on = "[user-plugins.t]\nenabled = true\n";
    let bench = Bench::start(folder, &format!("{on}ids = ['a', 1234567890123456789]")).await;
    assert_eq!(
        dispatch(&*bench.plugins[0]).1,
        json!(["a", "1234567890123456789"])
    );
}

#[tokio::test]
async fn no_way_out() {
    let bench = Bench::one(
        EVENTS,
        "const names = ['require', 'process', 'Deno', 'Bun', 'std', 'os', 'fetch', 'XMLHttpRequest',
           'WebSocket', 'setImmediate', 'load', 'host'];
         const found = names.filter((name) => name in globalThis);
         let block;
         try { Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0); block = 'waited'; }
         catch { block = 'refused'; }
         const tries = {
           inject: () => pawcord.gateway.inject('E', {}),
           user: () => pawcord.state.currentUserId(),
           setting: () => pawcord.settings.get('toString'),
           change: () => { 'use strict'; pawcord.log.info = 1; },
         };
         const allowed = Object.keys(tries).filter((name) => {
           try { tries[name](); return true; } catch { return false; }
         });
         let net = 'nothing', modules = 'nothing';
         pawcord.http.fetch('https://example.com/').then(() => net = 'open', () => net = 'refused');
         import('fs').then(() => modules = 'open', () => modules = 'refused');
         export const onDispatch = () => modify({ data: { found, block, allowed, net, modules } });",
    )
    .await;
    let (_, seen) = dispatch(&*bench.plugins[0]);
    assert_eq!(
        seen,
        json!({
            "found": [], "block": "refused", "allowed": [], "net": "refused", "modules": "refused"
        })
    );
}

#[tokio::test]
async fn the_token_is_out_of_sight_and_out_of_reach() {
    let bench = Bench::one(
        REQUESTS,
        "export function onRequest(req) {
           if (req.path === '/see') return respond(200, req);
           if (req.path === '/keep') return modify({ json: { ...req.json, content: 'new' } });
           if (req.path === '/leak') return modify({ json: { content: req.json.token } });
           if (req.path === '/url') return modify({ query: 'a b' });
           if (req.path.startsWith('/webhooks')) return respond(200, req.path);
           return modify({ headers: { [req.json.header]: 'x' } });
         }",
    )
    .await;
    let plugin = &bench.plugins[0];
    let body = json!({ "content": "hi", "token": "the-token", "n": 1 });

    let mut asked = request(Method::POST, "/see", &body);
    asked.query = Some("token=the-token".to_owned());
    let HttpAction::RespondLocally(answer) = plugin.on_request(&mut asked).await else {
        panic!("no answer")
    };
    let seen = String::from_utf8(answer.body().to_vec()).unwrap();
    assert!(
        !seen.contains("the-token") && !seen.contains("the-cookie"),
        "{seen}"
    );
    assert!(seen.contains("Phoenix") && seen.contains("hi"), "{seen}");

    let mut asked = request(Method::POST, "/keep", &body);
    assert!(matches!(
        plugin.on_request(&mut asked).await,
        HttpAction::Modify
    ));
    let sent: serde_json::Value = serde_json::from_slice(&asked.body).unwrap();
    assert_eq!(
        sent,
        json!({ "content": "new", "token": "the-token", "n": 1 })
    );
    assert_eq!(asked.headers[header::AUTHORIZATION], "the-token");

    let mut asked = request(Method::POST, "/webhooks/1/hook-token", &body);
    let HttpAction::RespondLocally(answer) = plugin.on_request(&mut asked).await else {
        panic!("no answer")
    };
    assert_eq!(answer.body(), "/webhooks/1/[redacted]");

    // Requests about logging in never get there, although the route matches.
    let mut asked = request(Method::POST, "/auth/login", &json!({ "header": "accept" }));
    assert!(matches!(
        plugin.on_request(&mut asked).await,
        HttpAction::Allow
    ));

    for (path, body) in [
        ("/leak", body.clone()),
        ("/url", body),
        ("/set", json!({ "header": "authorization" })),
        ("/set", json!({ "header": "Cookie" })),
    ] {
        let mut asked = request(Method::POST, path, &body);
        let before = asked.clone();
        assert!(
            matches!(plugin.on_request(&mut asked).await, HttpAction::Allow),
            "{path}"
        );
        assert_eq!(
            (asked.headers, asked.body),
            (before.headers, before.body),
            "{path}"
        );
        // Good calls between, or five mistakes in a row would turn it off.
        plugin
            .on_request(&mut request(Method::POST, "/see", &json!({})))
            .await;
    }
    assert_eq!(bench.status("t"), Status::Running);
}

#[tokio::test]
async fn endless_scripts_are_stopped() {
    for script in [
        "export const onDispatch = () => { for (;;) {} };",
        "export const onDispatch = () => { for (;;) { try { for (;;) {} } catch {} } };",
        "export const onDispatch = () => { (function f() { Promise.resolve().then(f); })(); };",
        "export const onDispatch = () => { /^(a+)+$/.test('a'.repeat(40) + 'b'); };",
    ] {
        let bench = Bench::one(EVENTS, script).await;
        for timeouts in 1..=3 {
            assert_eq!(bench.status("t"), Status::Running, "{script}");
            // While a script is slow to stop, calls are skipped, and don't count.
            bench
                .until(|bench| {
                    let start = Instant::now();
                    let (action, data) = dispatch(&*bench.plugins[0]);
                    // The limit is 25 ms; a busy PC may add some.
                    assert!(
                        start.elapsed() < Duration::from_millis(200),
                        "{:?}",
                        start.elapsed()
                    );
                    assert!(matches!(action, GatewayAction::Allow));
                    assert_eq!(data, json!({ "n": 1 }));
                    bench.handle.mistakes("t") == timeouts
                })
                .await;
        }
        assert!(bench.failure().contains("too many mistakes"), "{script}");
    }
}

/// QuickJS can't interrupt this search, which takes seconds.
#[tokio::test]
async fn a_stuck_builtin_holds_nobody_up() {
    let bench = Bench::one(
        EVENTS,
        "const long = 'a'.repeat(1e6), part = 'a'.repeat(5e5) + 'b';
         export const onDispatch = () => { long.indexOf(part); };",
    )
    .await;
    let start = Instant::now();
    for _ in 0..200 {
        dispatch(&*bench.plugins[0]);
    }
    // Only the first call waits; the others see that the plugin is stuck.
    assert!(
        start.elapsed() < Duration::from_millis(500),
        "{:?}",
        start.elapsed()
    );
}

#[tokio::test]
async fn memory_is_limited() {
    let bench = Bench::one(
        REQUESTS,
        "export function onRequest(req) {
           if (req.path === '/fine') return respond(200, 'fine');
           const all = [];
           for (;;) all.push(new Uint8Array(1 << 20).fill(1));
         }",
    )
    .await;
    let plugin = &bench.plugins[0];
    for _ in 0..3 {
        let mut asked = request(Method::POST, "/much", &json!({}));
        assert!(matches!(
            plugin.on_request(&mut asked).await,
            HttpAction::Allow
        ));
        // The memory is free again.
        let mut asked = request(Method::POST, "/fine", &json!({}));
        assert!(matches!(
            plugin.on_request(&mut asked).await,
            HttpAction::RespondLocally(_)
        ));
    }
    let bench = Bench::one(
        "",
        "const all = []; for (;;) all.push('x'.repeat(1e5) + all.length);",
    )
    .await;
    assert!(bench.failure().contains("memory"), "{}", bench.failure());
    let bench = Bench::one("", "(function f() { f(); })();").await;
    assert!(bench.failure().contains("stack"), "{}", bench.failure());
}

#[tokio::test]
async fn mistakes_stay_with_their_plugin() {
    let folder = Folder::new();
    folder.plugin("syntax", EVENTS, "export const onDispatch = () => {");
    folder.plugin(
        "throws",
        EVENTS,
        "export function onDispatch() { throw new Error('oops'); }",
    );
    folder.plugin("missing", EVENTS, "export const other = 1;");
    folder.plugin(
        "waits",
        EVENTS,
        "await new Promise(() => {}); export const onDispatch = () => {};",
    );
    folder.plugin("setting", EVENTS, "export const onDispatch = () => drop();");
    folder.plugin(
        "z-good",
        EVENTS,
        "export const onDispatch = () => modify({ data: 'good' });",
    );
    folder.plugin("no-manifest", "what = 1", "");
    std::fs::create_dir_all(folder.0.join("plugins/empty")).unwrap();
    let mut config = "[user-plugins.setting]\nenabled = true\nx = 1\n".to_owned();
    for id in ["syntax", "throws", "missing", "waits", "z-good", "gone"] {
        config += &format!("[user-plugins.{id}]\nenabled = true\n");
    }
    let bench = Bench::start(folder, &config).await;
    assert_eq!(bench.plugins.len(), 6);
    for (id, says) in [
        ("syntax", "index.js"),
        ("missing", "onDispatch"),
        ("waits", "await"),
        ("setting", "no setting x"),
    ] {
        let Status::Failed(why) = bench.status(id) else {
            panic!("{id}")
        };
        assert!(why.contains(says), "{id}: {why}");
    }
    for _ in 0..5 {
        let mut event = event("E", json!({}));
        for plugin in &bench.plugins {
            assert!(!matches!(
                plugin.on_dispatch(&mut event),
                GatewayAction::Drop
            ));
        }
        assert_eq!(event.data, "good");
    }
    assert!(matches!(bench.status("throws"), Status::Failed(_)));
    assert_eq!(bench.status("z-good"), Status::Running);
}

#[tokio::test]
async fn wrong_results_change_nothing() {
    let bench = Bench::one(
        "[interests]\nevents = ['E']\nclient_ops = [4]",
        "const results = [1, 'x', { action: 'what' }, modify({ dta: 1 })];
         let next = 0;
         export const onDispatch = () => results[next++];
         export const onClientOp = async () => drop();",
    )
    .await;
    for _ in 0..4 {
        let (action, data) = dispatch(&*bench.plugins[0]);
        assert!(matches!(action, GatewayAction::Allow));
        assert_eq!(data, json!({ "n": 1 }));
    }
    let mut op = ClientOp {
        op: 4,
        data: json!({}),
    };
    assert!(matches!(
        bench.plugins[0].on_client_op(&mut op),
        GatewayAction::Allow
    ));
}

#[tokio::test]
async fn wrong_results_in_a_row_turn_it_off() {
    let bench = Bench::one(
        EVENTS,
        "export const onDispatch = ({ data }) => data.good ? allow() : modify({ dta: 1 });",
    )
    .await;
    let send = |good: bool| {
        bench.plugins[0].on_dispatch(&mut event("E", json!({ "good": good })));
    };
    // A valid result between them starts the count anew.
    for good in [false, false, false, false, true, false, false, false, false] {
        send(good);
    }
    assert_eq!(bench.status("t"), Status::Running);
    send(false);
    assert!(bench.failure().contains("too many mistakes"));

    // The same for async hooks, whose result comes another way.
    let bench = Bench::one(
        REQUESTS,
        "export const onRequest = async (req) =>
           req.path === '/good' ? allow() : modify({ json: { content: req.json.token } });",
    )
    .await;
    let send = async |path: &str| {
        let mut asked = request(Method::POST, path, &json!({ "token": "T" }));
        bench.plugins[0].on_request(&mut asked).await;
    };
    for path in [
        "/bad", "/bad", "/bad", "/bad", "/good", "/bad", "/bad", "/bad", "/bad",
    ] {
        send(path).await;
    }
    assert_eq!(bench.status("t"), Status::Running);
    send("/bad").await;
    assert!(bench.failure().contains("too many mistakes"));
}

#[tokio::test]
async fn events_can_change_name_and_data_but_not_the_session() {
    let bench = Bench::one(
        EVENTS,
        "export const onDispatch = ({ data }) =>
           modify({ name: data.to, data: { ...data, big: data.big, session_id: data.session_id } });",
    )
    .await;
    let plugin = &bench.plugins[0];
    let data = json!({ "to": "F", "big": 9007199254740993_u64, "session_id": "S" });
    let mut changed = event("E", data.clone());
    assert!(matches!(
        plugin.on_dispatch(&mut changed),
        GatewayAction::Modify
    ));
    assert_eq!((changed.name.as_str(), changed.data), ("F", data));
    let mut changed = event("E", json!({ "to": "READY" }));
    assert!(matches!(
        plugin.on_dispatch(&mut changed),
        GatewayAction::Allow
    ));
    assert_eq!(changed.name, "E");
}

#[tokio::test]
async fn files_and_settings_are_followed() {
    const SETTING: &str = "[settings.word]\ntype = 'string'\nlabel = 'W'\ndefault = 'default'";
    let folder = Folder::new();
    let script = |version: u32| {
        format!(
            "let word = pawcord.settings.get('word');
             pawcord.settings.onChange('word', (now, before) => word = `${{before}} to ${{now}}`);
             export const onStop = () => pawcord.storage.set('stopped', {version});
             export const onDispatch = () =>
               modify({{ data: [{version}, word, pawcord.storage.get('stopped') ?? 0] }});"
        )
    };
    let more = format!("{EVENTS}\n{SETTING}");
    folder.plugin("t", &more, &script(1));
    let bench = Bench::start(folder, "[user-plugins.t]\nenabled = true").await;
    let sees = |bench: &Bench| dispatch(&*bench.plugins[0]).1;
    assert_eq!(sees(&bench), json!([1, "default", 0]));

    // The script goes on with new settings.
    bench
        .folder
        .configure("[user-plugins.t]\nenabled = true\nword = 'new'");
    bench
        .until(|bench| sees(bench) == json!([1, "default to new", 0]))
        .await;
    // Wrong ones are not taken over.
    bench
        .folder
        .configure("[user-plugins.t]\nenabled = true\nword = 5");
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(sees(&bench), json!([1, "default to new", 0]));
    bench
        .folder
        .configure("[user-plugins.t]\nenabled = true\nword = 'new'");
    tokio::time::sleep(Duration::from_millis(800)).await;

    // A changed script is a new one, and the old one has stopped.
    bench.folder.plugin("t", &more, &script(20));
    bench
        .until(|bench| sees(bench) == json!([20, "new", 1]))
        .await;
    bench.folder.plugin("t", &more, "export const");
    bench
        .until(|bench| matches!(bench.status("t"), Status::Failed(_)))
        .await;
    bench.folder.plugin("t", &more, &script(3));
    bench
        .until(|bench| sees(bench) == json!([3, "new", 20]))
        .await;
    assert!(bench.handle.reload("t"));
    assert_eq!(sees(&bench), json!([3, "new", 3]));
}

#[tokio::test]
async fn storage_survives_and_is_limited() {
    let folder = Folder::new();
    folder.plugin(
        "t",
        "",
        "export function onStart() {
           const { count = 0 } = pawcord.storage.get('state') ?? {};
           pawcord.storage.set('state', { count: count + 1, text: '\"ü\\n' });
           pawcord.storage.set('old', 1);
           pawcord.storage.delete('old');
           let full = false;
           try { pawcord.storage.set('big', 'x'.repeat(2e6)); } catch { full = true; }
           if (!full) throw new Error('no limit');
         }",
    );
    let bench = Bench::start(folder, "[user-plugins.t]\nenabled = true").await;
    bench.handle.reload("t");
    assert_eq!(bench.status("t"), Status::Running);
    let file = bench.folder.0.join("data/plugin-data/t/storage.json");
    let stored: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(stored, json!({ "state": { "count": 2, "text": "\"ü\n" } }));

    // A broken file is reported, not overwritten.
    std::fs::write(&file, "{").unwrap();
    bench.handle.reload("t");
    assert!(bench.failure().contains("storage.json"));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "{");
}

#[tokio::test]
async fn the_starters_and_the_guide_run() {
    // Git may have checked it out with the line ends of Windows.
    let guide = include_str!("../../../docs/writing-plugins.md").replace("\r\n", "\n");
    let code = |language: &str| {
        let start = format!("   ```{language}\n");
        let (_, rest) = guide.split_once(&start).unwrap();
        rest.split_once("   ```").unwrap().0
    };
    let folder = Folder::new();
    folder.plugin("no-shouting", "", code("js"));
    std::fs::write(
        folder.0.join("plugins/no-shouting/manifest.toml"),
        code("toml"),
    )
    .unwrap();
    let ids = [
        "clear-urls",
        "text-replace",
        "keyword-notify",
        "anonymise-filenames",
        "fake-deafen",
        "silent-read",
        "local-commands",
        "snippets",
        "hide-users",
        "translate",
    ];
    let mut config = "[user-plugins.no-shouting]\nenabled = true\n".to_owned();
    for id in ids {
        folder.starter(id);
        config += &format!("[user-plugins.{id}]\nenabled = true\n");
    }
    let bench = Bench::start(folder, &config).await;
    // The guide's, ten starters, and the names that one of them asks for.
    assert_eq!(bench.plugins.len(), 12);
    for (id, _, status) in bench.handle.list() {
        assert_eq!(status, Status::Running, "{id}");
    }
    let guide = bench
        .plugins
        .iter()
        .find(|plugin| plugin.name() == "no-shouting")
        .unwrap();
    let mut asked = request(
        Method::POST,
        "/channels/1/messages",
        &json!({ "content": "HELLO ALL" }),
    );
    assert!(matches!(
        guide.on_request(&mut asked).await,
        HttpAction::Modify
    ));
    assert_eq!(asked.body, r#"{"content":"hello all"}"#);
}

const DEFINE: &str = "export const settings = defineSettings({
       z: { type: 'number', label: 'Z', default: 5, min: 1, step: 2 },
       word: { type: 'string', label: 'script', default: 'script' },
     });
     let seen = pawcord.settings.get('z');
     pawcord.settings.onChange('z', (now, before) => seen = [before, now]);
     export const onDispatch = () => modify({ data: [seen, pawcord.settings.get('word')] });";

fn keys(bench: &Bench) -> (Vec<(String, serde_json::Value)>, bool) {
    let (settings, more) = bench.handle.settings("t");
    let settings = settings.into_iter().map(|info| (info.key, info.value));
    (settings.collect(), more)
}

#[tokio::test]
async fn scripts_define_settings() {
    let word = "[settings.word]\ntype = 'string'\nlabel = 'W'\ndefault = 'manifest'";
    let folder = Folder::new();
    folder.plugin("t", &format!("{EVENTS}\n{word}"), DEFINE);
    let on = "[user-plugins.t]\nenabled = true\n";
    let bench = Bench::start(folder, "").await;
    // Off, it does not run, so that only the manifest's are known.
    let word = ("word".to_owned(), json!("manifest"));
    assert_eq!(keys(&bench), (vec![word.clone()], true));

    bench.folder.configure(&format!("{on}z = 7"));
    let sees = |bench: &Bench| dispatch(&*bench.plugins[0]).1;
    bench
        .until(|bench| sees(bench) == json!([7, "manifest"]))
        .await;
    let z = |value: i32| ("z".to_owned(), json!(value));
    assert_eq!(keys(&bench), (vec![word.clone(), z(7)], false));

    bench.folder.configure(&format!("{on}z = 9"));
    bench
        .until(|bench| sees(bench) == json!([[7, 9], "manifest"]))
        .await;
    // They stay known once it is off again, with the user's values.
    bench.folder.configure("[user-plugins.t]\nz = 3");
    bench.until(|bench| bench.status("t") == Status::Off).await;
    assert_eq!(keys(&bench), (vec![word.clone(), z(3)], false));

    // Not with another script, which has not run.
    bench.folder.plugin("t", EVENTS, &format!("{DEFINE}\n\n"));
    bench.until(|bench| keys(bench) == (vec![], true)).await;
}

#[tokio::test]
async fn a_wrong_value_of_a_defined_setting_can_be_put_right() {
    let folder = Folder::new();
    folder.plugin("t", EVENTS, DEFINE);
    let on = "[user-plugins.t]\nenabled = true\n";
    let bench = Bench::start(folder, &format!("{on}z = 0")).await;
    assert!(bench.failure().contains("z is less than 1"));
    // The page has to know the setting to offer another value.
    let (settings, more) = keys(&bench);
    assert_eq!(settings[0], ("z".to_owned(), json!(5)));
    assert!(!more);
    bench.folder.configure(&format!("{on}y = 1"));
    bench
        .until(|bench| matches!(bench.status("t"), Status::Failed(why) if why.contains("no setting y")))
        .await;
    bench.folder.configure(on);
    bench
        .until(|bench| bench.status("t") == Status::Running)
        .await;
}

#[tokio::test]
async fn mistakes_in_defined_settings() {
    for (script, says) in [
        ("defineSettings({ x: { type: 'date' } })", "date"),
        (
            "defineSettings({ x: { type: 'bool', label: 'x', default: 1 } })",
            "settings.x",
        ),
        (
            "defineSettings({ enabled: { type: 'bool', label: 'x', default: true } })",
            "enabled",
        ),
        ("defineSettings({}); defineSettings({})", "only once"),
        ("defineSettings()", "needs an object"),
        // Caught, it still counts.
        (
            "try { defineSettings({ x: 1 }) } catch {}",
            "defineSettings",
        ),
        (
            "export const onStart = () => { defineSettings({}) }",
            "only once",
        ),
        ("pawcord.settings.get('x')", "there is no setting"),
    ] {
        let failure = Bench::one("", script).await.failure();
        assert!(failure.contains(says), "{script}: {failure}");
    }
    // Without the function, an object is only an object.
    let bench = Bench::one("", "export const settings = { x: 1 }").await;
    assert_eq!(bench.status("t"), Status::Running);
}
