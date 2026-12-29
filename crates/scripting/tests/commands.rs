//! `pawcord.commands`: commands that stay on this PC.

mod common;

use common::{Bench, Folder, event, request};
use http::Method;
use pawcord_plugin_api::toast::Toast;
use pawcord_plugin_api::{HttpAction, Plugin, Value};
use pawcord_scripting::Status;
use serde_json::json;

const MESSAGES: &str =
    "[interests]\nrequests = [{ method = 'POST', path = '/channels/*/messages', body = true }]";

#[derive(Debug, PartialEq)]
enum Sent {
    /// Discord gets this text.
    Out(String),
    /// Phoenix gets this message as an answer.
    Kept(Value),
    Failed,
}

async fn say(plugin: &dyn Plugin, content: &str) -> Sent {
    let body = json!({ "content": content, "nonce": "5", "token": "the-token" });
    let mut asked = request(Method::POST, "/channels/7/messages", &body);
    match plugin.on_request(&mut asked).await {
        HttpAction::RespondLocally(response) => {
            assert_eq!(response.status(), 200);
            Sent::Kept(serde_json::from_slice(response.body()).unwrap())
        }
        HttpAction::Drop => Sent::Failed,
        HttpAction::Allow | HttpAction::Modify => {
            let body: Value = serde_json::from_slice(&asked.body).unwrap();
            assert_eq!(body["token"], "the-token");
            Sent::Out(body["content"].as_str().unwrap().to_owned())
        }
    }
}

fn out(text: &str) -> Sent {
    Sent::Out(text.to_owned())
}

fn replies(bench: &Bench) -> Vec<(String, Value)> {
    std::mem::take(&mut *bench.injected.0.lock().unwrap())
}

#[tokio::test]
async fn a_command_stays_here() {
    let bench = Bench::one(
        &format!("permissions = ['inject_events']\n{MESSAGES}"),
        "pawcord.commands.register({ name: 'echo', description: 'e',
           run: (ctx) => { ctx.reply([ctx.name, ctx.args, ctx.channelId, ctx.req.json.token]); } });
         export const onRequest = (req) => modify({ json: { ...req.json, content: 'hook' } });",
    )
    .await;
    let plugin = &*bench.plugins[0];
    let Sent::Kept(answer) = say(plugin, "/Echo  a\nb ").await else {
        panic!("it went out")
    };
    assert_eq!(
        (&answer["nonce"], &answer["channel_id"], &answer["flags"]),
        (&json!("5"), &json!("7"), &json!(64))
    );
    assert_eq!(answer["content"], "/Echo  a\nb ");
    let [(name, reply)] = &replies(&bench)[..] else {
        panic!("not one reply")
    };
    assert_eq!(name, "MESSAGE_CREATE");
    assert_eq!(reply["content"], r#"["echo","a\nb","7","[redacted:0]"]"#);
    let id = |message: &Value| message["id"].as_str().unwrap().parse::<u64>().unwrap();
    assert!(id(reply) > id(&answer), "the reply has to be below");

    // The plugin's own hook gets everything else.
    for text in [
        "hello",
        "/echoes",
        "/",
        "/ echo",
        "echo",
        "//echo",
        "/toString",
    ] {
        assert_eq!(say(plugin, text).await, out("hook"), "{text}");
    }
    let mut edit = request(
        Method::PATCH,
        "/channels/7/messages/1",
        &json!({ "content": "/echo" }),
    );
    assert!(matches!(
        plugin.on_request(&mut edit).await,
        HttpAction::Allow
    ));
}

#[tokio::test]
async fn without_the_permission_a_reply_is_a_toast() {
    let bench = Bench::one(
        MESSAGES,
        "pawcord.commands.register({ name: 'hi', async run({ reply }) { await null; reply('there'); reply(''); } });",
    )
    .await;
    assert!(matches!(
        say(&*bench.plugins[0], "/hi").await,
        Sent::Kept(_)
    ));
    assert!(replies(&bench).is_empty());
    let [toast] = &Toast::take(&bench.folder.0)[..] else {
        panic!("not one toast")
    };
    assert_eq!(
        (toast.title.as_str(), toast.body.as_deref()),
        ("/hi", Some("there"))
    );
}

#[tokio::test]
async fn a_command_can_answer_like_a_hook() {
    let bench = Bench::one(
        MESSAGES,
        "const on = (name, run) => pawcord.commands.register({ name, run });
         on('all', () => allow());
         on('none', async () => drop());
         on('more', ({ args, req }) => modify({ json: { ...req.json, content: args + '!' } }));",
    )
    .await;
    let plugin = &*bench.plugins[0];
    assert_eq!(say(plugin, "/all x").await, out("/all x"));
    assert_eq!(say(plugin, "/none").await, Sent::Failed);
    assert_eq!(say(plugin, "/more x").await, out("x!"));
}

#[tokio::test]
async fn a_command_that_fails_is_not_sent_as_text() {
    let bench = Bench::one(
        MESSAGES,
        "const on = (name, run) => pawcord.commands.register({ name, run });
         on('throws', () => { throw new Error('oops') });
         on('rejects', async () => { throw new Error('oops') });
         on('wrong', () => modify({ what: 1 }));
         on('endless', () => { for (;;) {} });",
    )
    .await;
    let plugin = &*bench.plugins[0];
    for text in ["/throws a", "/rejects a"] {
        assert!(matches!(say(plugin, text).await, Sent::Kept(_)), "{text}");
        let [toast] = &Toast::take(&bench.folder.0)[..] else {
            panic!("not one toast")
        };
        assert!(toast.body.as_deref().unwrap().contains("failed: oops"));
    }
    assert_eq!(bench.handle.mistakes("t"), 2);
    assert_eq!(say(plugin, "/wrong secret").await, Sent::Failed);
    for _ in 0..3 {
        assert_eq!(say(plugin, "/endless secret").await, Sent::Failed);
    }
    // Turned off, it still has them. Everything else goes out.
    assert!(bench.failure().contains("too many mistakes"));
    assert_eq!(say(plugin, "/throws secret").await, Sent::Failed);
    assert_eq!(say(plugin, "hello").await, out("hello"));
}

#[tokio::test]
async fn mistakes_in_commands() {
    let run = "run() {}";
    for (more, script, says) in [
        (
            "",
            format!("pawcord.commands.register({{ name: 'a', {run} }})"),
            "[interests]",
        ),
        (
            "[interests]\nrequests = [{ path = '/channels/*/messages' }]",
            format!("pawcord.commands.register({{ name: 'a', {run} }})"),
            "body = true",
        ),
        (
            MESSAGES,
            format!("for (const name of ['a', 'a']) pawcord.commands.register({{ name, {run} }})"),
            "there twice",
        ),
        (
            MESSAGES,
            format!(
                "pawcord.commands.register({{ name: 'pawcord', {run} }}); pawcord.commands.enableHelp()"
            ),
            "there twice",
        ),
        (
            MESSAGES,
            format!("pawcord.commands.register({{ name: 'A b', {run} }})"),
            "a-z",
        ),
        (
            MESSAGES,
            format!(
                "for (let n = 0; n < 101; n++) pawcord.commands.register({{ name: 'a' + n, {run} }})"
            ),
            "too many commands",
        ),
        (
            MESSAGES,
            "pawcord.commands.register({ name: 'a' })".to_owned(),
            "function run",
        ),
        (
            MESSAGES,
            "pawcord.commands.register()".to_owned(),
            "needs an object",
        ),
        (MESSAGES, String::new(), "onRequest"),
    ] {
        let failure = Bench::one(more, &script).await.failure();
        assert!(failure.contains(says), "{script}: {failure}");
    }
}

#[tokio::test]
async fn two_plugins_can_not_have_the_same_command() {
    let script = |name: &str, says: &str| {
        format!(
            "pawcord.commands.register({{ name: '{name}', description: '{says}', run: ({{ reply }}) => {{ reply('{says}') }} }});
             pawcord.commands.enableHelp();"
        )
    };
    let folder = Folder::new();
    folder.plugin("a", MESSAGES, &script("note", "first"));
    folder.plugin("b", MESSAGES, &script("note", "second"));
    folder.plugin("c", MESSAGES, &script("other", "third"));
    let on = |id: &str| format!("[user-plugins.{id}]\nenabled = true\n");
    let bench = Bench::start(folder, &[on("a"), on("b"), on("c")].concat()).await;
    let Status::Failed(why) = bench.status("b") else {
        panic!("nobody noticed")
    };
    assert!(why.contains("/note belongs to the plugin a"), "{why}");
    // One list is enough for all of them.
    assert_eq!(bench.status("c"), Status::Running);
    assert_eq!(say(&*bench.plugins[2], "/pawcord").await, out("/pawcord"));
    say(&*bench.plugins[0], "/pawcord").await;
    let toasts = Toast::take(&bench.folder.0);
    let list = toasts[0].body.as_deref().unwrap();
    for part in ["/note: first", "/other: third", "/pawcord"] {
        assert!(list.contains(part), "{list}");
    }

    // Loaded again, a plugin still has its own. Gone, it leaves them to others.
    assert!(bench.handle.reload("a"));
    assert_eq!(bench.status("a"), Status::Running);
    bench.folder.configure(&[on("b"), on("c")].concat());
    bench.until(|bench| bench.status("a") == Status::Off).await;
    assert!(bench.handle.reload("b"));
    assert_eq!(bench.status("b"), Status::Running);
    assert_eq!(say(&*bench.plugins[0], "/note").await, out("/note"));
    assert!(matches!(
        say(&*bench.plugins[1], "/note").await,
        Sent::Kept(_)
    ));
}

#[tokio::test]
async fn a_reply_can_come_later_and_knows_its_server() {
    let bench = Bench::one(
        &format!("permissions = ['inject_events', 'names']\n{MESSAGES}"),
        "pawcord.commands.register({ name: 'later', run({ reply }) { setTimeout(() => reply('now'), 50); } });",
    )
    .await;
    let channels = json!([{ "id": "7", "name": "c", "type": 0 }]);
    let guild = json!({ "id": "4", "name": "G", "channels": channels });
    bench.plugins[0].on_dispatch(&mut event("GUILD_CREATE", guild));
    assert!(matches!(
        say(&*bench.plugins[1], "/later").await,
        Sent::Kept(_)
    ));
    assert!(replies(&bench).is_empty());
    bench
        .until(|bench| !bench.injected.0.lock().unwrap().is_empty())
        .await;
    let (_, reply) = &replies(&bench)[0];
    assert_eq!(
        (&reply["content"], &reply["guild_id"]),
        (&json!("now"), &json!("4"))
    );
}
