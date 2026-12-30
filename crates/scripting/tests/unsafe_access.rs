//! Plugins with `unsafe = true`: only with both approvals, and then with nothing hidden.

mod common;

use std::time::Duration;

use common::{Bench, Folder, event, request};
use http::{HeaderValue, Method, header};
use pawcord_plugin_api::{ClientOp, GatewayAction, HttpAction, Value};
use pawcord_scripting::Status;
use serde_json::json;

const APPROVED: &str = "[general]\nallow_unsafe_plugins = true\n\
                        [user-plugins.t]\nenabled = true\nallow_unsafe = true";
const ALL: &str = "unsafe = true\n[interests]\n\
                   requests = [{ path = '/**', body = true }]\n\
                   responses = [{ path = '/**' }]\n\
                   events = ['READY', 'READY_SUPPLEMENTAL', 'RESUMED', 'E']\n\
                   client_ops = [1, 2, 6]";
/// Hands back what it sees.
const MIRROR: &str = "export const onRequest = (req) => respond(200, req);
    export const onResponse = (req, body) => respond(200, { req, body });
    export const onDispatch = (event) => modify({ data: { saw: event } });
    export const onClientOp = (op) => modify({ data: { saw: op } });";

async fn approved(script: &str) -> Bench {
    let folder = Folder::new();
    folder.plugin("t", ALL, script);
    let bench = Bench::start(folder, APPROVED).await;
    assert_eq!(bench.status("t"), Status::Running);
    bench
}

fn blocked(bench: &Bench) -> String {
    match bench.status("t") {
        Status::Blocked(why) => why,
        other => panic!("{other:?}"),
    }
}

fn answer(action: HttpAction) -> Value {
    let HttpAction::RespondLocally(response) = action else {
        panic!("no answer")
    };
    serde_json::from_slice(response.body()).unwrap()
}

#[tokio::test]
async fn refused_unless_both_places_allow_it() {
    const SWITCH: &str = "[general]\nallow_unsafe_plugins = true\n";
    const ON: &str = "[user-plugins.t]\nenabled = true\n";
    let own = "write allow_unsafe = true below [user-plugins.t]";
    let all = "turn on Unsafe Plugins";
    for (config, says, silent) in [
        (ON.to_owned(), vec![own, all], None),
        (format!("{SWITCH}{ON}"), vec![own], Some(all)),
        (format!("{ON}allow_unsafe = true"), vec![all], Some(own)),
        (
            format!("{SWITCH}{ON}allow_unsafe = 'true'"),
            vec![own],
            Some(all),
        ),
        (
            format!("{SWITCH}{ON}allow_unsafe = false"),
            vec![own],
            Some(all),
        ),
    ] {
        let folder = Folder::new();
        // The script would leave a trace if it ran at all.
        folder.plugin(
            "t",
            ALL,
            &format!("pawcord.storage.set('ran', true);\n{MIRROR}"),
        );
        let bench = Bench::start(folder, &config).await;
        let why = blocked(&bench);
        assert!(says.iter().all(|part| why.contains(part)), "{why}");
        assert!(silent.is_none_or(|part| !why.contains(part)), "{why}");
        assert!(bench.handle.is_unsafe("t"));

        let plugin = &bench.plugins[0];
        let mut ready = event("READY", json!({ "session_id": "S" }));
        assert!(matches!(
            plugin.on_dispatch(&mut ready),
            GatewayAction::Allow
        ));
        let mut asked = request(Method::POST, "/x", &json!({}));
        assert!(matches!(
            plugin.on_request(&mut asked).await,
            HttpAction::Allow
        ));
        assert!(
            !bench
                .folder
                .0
                .join("data/plugin-data/t/storage.json")
                .exists()
        );
    }

    // Approved, but not on.
    let folder = Folder::new();
    folder.plugin("t", ALL, MIRROR);
    let off = APPROVED.replace("enabled = true", "enabled = false");
    assert_eq!(Bench::start(folder, &off).await.status("t"), Status::Off);
}

#[tokio::test]
async fn approval_counts_at_once_in_both_directions() {
    let folder = Folder::new();
    folder.plugin("t", ALL, MIRROR);
    let bench = Bench::start(folder, "[user-plugins.t]\nenabled = true").await;
    blocked(&bench);
    // The reason follows the settings.
    bench
        .folder
        .configure("[general]\nallow_unsafe_plugins = true\n[user-plugins.t]\nenabled = true");
    bench
        .until(|bench| !blocked(bench).contains("turn on"))
        .await;
    for taken in ["allow_unsafe = true", "allow_unsafe_plugins = true"] {
        bench.folder.configure(APPROVED);
        bench
            .until(|bench| bench.status("t") == Status::Running)
            .await;
        bench.folder.configure(&APPROVED.replace(taken, ""));
        bench
            .until(|bench| matches!(bench.status("t"), Status::Blocked(_)))
            .await;
        let mut ready = event("READY", json!({}));
        assert!(matches!(
            bench.plugins[0].on_dispatch(&mut ready),
            GatewayAction::Allow
        ));
    }
}

#[tokio::test]
async fn a_safe_plugin_that_becomes_unsafe_is_stopped() {
    const SAFE: &str = "[interests]\nevents = ['E']";
    let folder = Folder::new();
    folder.plugin("t", SAFE, MIRROR);
    let bench = Bench::start(folder, "[user-plugins.t]\nenabled = true").await;
    assert_eq!(bench.status("t"), Status::Running);
    assert!(!bench.handle.is_unsafe("t"));
    bench
        .folder
        .plugin("t", &format!("unsafe = true\n{SAFE}"), MIRROR);
    bench
        .until(|bench| matches!(bench.status("t"), Status::Blocked(_)))
        .await;
    assert!(bench.handle.is_unsafe("t"));
}

#[tokio::test]
async fn approval_alone_opens_nothing_for_a_safe_plugin() {
    let folder = Folder::new();
    folder.plugin(
        "t",
        "[interests]\nrequests = [{ path = '/**', body = true }]\nevents = ['E']",
        "export const onRequest = (req) => respond(200, req);
         export const onDispatch = ({ data }) => modify({ data: { length: data.session_id.length } });",
    );
    let bench = Bench::start(folder, APPROVED).await;
    assert_eq!(bench.status("t"), Status::Running);
    let plugin = &bench.plugins[0];
    let body = json!({ "token": "the-token" });
    let mut asked = request(Method::POST, "/webhooks/1/hook-token", &body);
    let seen = answer(plugin.on_request(&mut asked).await).to_string();
    for secret in ["the-token", "the-cookie", "hook-token"] {
        assert!(!seen.contains(secret), "{seen}");
    }
    let mut asked = request(Method::POST, "/auth/login", &body);
    assert!(matches!(
        plugin.on_request(&mut asked).await,
        HttpAction::Allow
    ));
    let mut ready = event("READY", json!({}));
    assert!(matches!(
        plugin.on_dispatch(&mut ready),
        GatewayAction::Allow
    ));
    let mut changed = event("E", json!({ "session_id": "S" }));
    plugin.on_dispatch(&mut changed);
    assert_eq!(changed.data["length"], "[redacted:0]".len());
}

#[tokio::test]
async fn with_approval_nothing_is_hidden() {
    let bench = approved(MIRROR).await;
    let plugin = &bench.plugins[0];
    let body = json!({ "password": "P", "captcha_key": "C", "nested": { "token": "T" } });

    // A login, with a token in the path and one in the query.
    for path in ["/auth/login", "/webhooks/1/hook-token"] {
        let mut asked = request(Method::POST, path, &body);
        asked.query = Some("token=Q".to_owned());
        asked
            .headers
            .insert("x-super-properties", HeaderValue::from_static("props"));
        asked
            .headers
            .append(header::COOKIE, HeaderValue::from_static("second=2"));
        let seen = answer(plugin.on_request(&mut asked).await);
        assert_eq!(seen["path"], path);
        assert_eq!(seen["query"], "token=Q");
        assert_eq!(seen["json"], body);
        assert_eq!(seen["headers"]["authorization"], "the-token");
        assert_eq!(seen["headers"]["cookie"], "the-cookie; second=2");
        assert_eq!(seen["headers"]["x-super-properties"], "props");

        let mut answered = body.clone();
        let seen = answer(plugin.on_response(&asked, &mut answered).await);
        assert_eq!(seen["body"], body);
        assert_eq!(seen["req"]["headers"]["authorization"], "the-token");
    }

    let data = json!({ "session_id": "S", "user": { "id": "1" }, "auth": { "token": "T" } });
    for name in ["READY", "READY_SUPPLEMENTAL", "RESUMED"] {
        let mut seen = event(name, data.clone());
        assert!(matches!(
            plugin.on_dispatch(&mut seen),
            GatewayAction::Modify
        ));
        assert_eq!(seen.data["saw"], json!({ "name": name, "data": data }));
    }
    for number in [1, 2, 6] {
        let mut op = ClientOp {
            op: number,
            data: json!({ "token": "T" }),
        };
        assert!(matches!(
            plugin.on_client_op(&mut op),
            GatewayAction::Modify
        ));
        assert_eq!(
            op.data["saw"],
            json!({ "op": number, "data": { "token": "T" } })
        );
    }
}

#[tokio::test]
async fn with_approval_all_can_be_changed_and_numbers_stay_exact() {
    let bench = approved(
        "export const onRequest = (req) => modify({
           headers: { 'x-super-properties': 'new', authorization: 'other', cookie: null },
           query: 'token=new',
           json: { ...req.json, content: req.json.token },
         });
         export const onResponse = (req, body) => modify({ body: { ...body, token: 'new' } });
         export const onDispatch = ({ data }) =>
           modify({ name: 'READY', data: { ...data, session_id: 'new' } });
         export const onClientOp = ({ data }) => modify({ data: { ...data, token: 'new' } });",
    )
    .await;
    let plugin = &bench.plugins[0];
    let big = 9007199254740993_u64;

    let mut asked = request(Method::POST, "/x", &json!({ "token": "T", "big": big }));
    asked.query = Some("token=old".to_owned());
    assert!(matches!(
        plugin.on_request(&mut asked).await,
        HttpAction::Modify
    ));
    assert_eq!(asked.headers["x-super-properties"], "new");
    assert_eq!(asked.headers[header::AUTHORIZATION], "other");
    assert!(!asked.headers.contains_key(header::COOKIE));
    assert_eq!(asked.query.as_deref(), Some("token=new"));
    let sent: Value = serde_json::from_slice(&asked.body).unwrap();
    assert_eq!(sent, json!({ "token": "T", "big": big, "content": "T" }));

    let mut body = json!({ "token": "T", "big": big });
    plugin.on_response(&asked, &mut body).await;
    assert_eq!(body, json!({ "token": "new", "big": big }));

    let mut changed = event("E", json!({ "session_id": "S", "big": big }));
    plugin.on_dispatch(&mut changed);
    assert_eq!(changed.name, "READY");
    assert_eq!(changed.data, json!({ "session_id": "new", "big": big }));

    let mut op = ClientOp {
        op: 2,
        data: json!({ "token": "T", "big": big }),
    };
    plugin.on_client_op(&mut op);
    assert_eq!(op.data, json!({ "token": "new", "big": big }));
}

#[tokio::test]
async fn the_limits_stay() {
    for hook in ["() => { for (;;) {} }", "() => { throw new Error('x'); }"] {
        let bench =
            approved(&MIRROR.replace("(event) => modify({ data: { saw: event } })", hook)).await;
        for _ in 0..5 {
            let start = std::time::Instant::now();
            let mut ready = event("READY", json!({ "n": 1 }));
            assert!(matches!(
                bench.plugins[0].on_dispatch(&mut ready),
                GatewayAction::Allow
            ));
            assert_eq!(ready.data, json!({ "n": 1 }));
            assert!(start.elapsed() < Duration::from_millis(200));
        }
        assert!(bench.failure().contains("too many mistakes"), "{hook}");
    }

    let folder = Folder::new();
    folder.plugin(
        "t",
        "unsafe = true",
        "const all = []; for (;;) all.push('x'.repeat(1e5) + all.length);",
    );
    let bench = Bench::start(folder, APPROVED).await;
    assert!(bench.failure().contains("memory"), "{}", bench.failure());

    // Too large for any plugin, so it passes as it was.
    let bench = approved(MIRROR).await;
    let mut ready = event("READY", json!({ "long": "x".repeat(2 << 20) }));
    assert!(matches!(
        bench.plugins[0].on_dispatch(&mut ready),
        GatewayAction::Allow
    ));
    assert_eq!(bench.status("t"), Status::Running);
}
