//! `pawcord.state` for voice and presence, and who may see them.

mod common;

use common::{Bench, Folder, event};
use pawcord_plugin_api::{Plugin, Value};
use serde_json::json;

const LOOK: &str = "const look = (name, id) => {
       try { return pawcord.state[name](id); } catch (error) { return error.message; }
     };
     export const onDispatch = ({ data }) => modify({ data: {
       voice: look('voiceState', data.user), users: look('voiceChannelUsers', data.channel),
       presence: look('presence', data.user) } });";

fn seen(plugin: &dyn Plugin, user: &str) -> Value {
    let mut event = event("E", json!({ "user": user, "channel": "5" }));
    plugin.on_dispatch(&mut event);
    event.data
}

async fn with(permissions: &str) -> Bench {
    let more = format!("permissions = [{permissions}]\n[interests]\nevents = ['E']");
    Bench::one(&more, LOOK).await
}

/// With everything in it that a plugin must not get.
fn guild() -> Value {
    json!({
        "id": "4",
        "voice_states": [{
            "user_id": "9", "channel_id": "5", "session_id": "the-session", "self_mute": true,
            "member": { "user": { "id": "9", "email": "the-mail" } }, "token": "the-token",
        }],
        "presences": [{
            "user": { "id": "9" }, "status": "dnd", "client_status": { "desktop": "dnd" },
            "activities": [{
                "type": 0, "name": "Game", "state": "In a party", "details": "x".repeat(500),
                "session_id": "the-session", "secrets": { "join": "the-secret" }, "sync_id": "the-sync",
                "party": { "id": "the-party" }, "url": "https://the-url",
            }],
        }],
    })
}

#[tokio::test]
async fn each_needs_its_permission() {
    // Nothing is kept for a plugin that does not ask.
    let bench = with("").await;
    assert_eq!(bench.plugins.len(), 1);
    let none = seen(&*bench.plugins[0], "9");
    assert!(none["voice"].as_str().unwrap().contains("permission voice"));
    assert!(none["users"].as_str().unwrap().contains("permission voice"));
    assert!(
        none["presence"]
            .as_str()
            .unwrap()
            .contains("permission presence")
    );

    let bench = with("'voice'").await;
    let events = bench.plugins[0].interests().events;
    assert!(events.contains(&"VOICE_STATE_UPDATE") && !events.contains(&"PRESENCE_UPDATE"));
    bench.plugins[0].on_dispatch(&mut event("GUILD_CREATE", guild()));
    let voice = seen(&*bench.plugins[1], "9");
    assert_eq!(voice["users"], json!(["9"]));
    assert!(
        voice["presence"]
            .as_str()
            .unwrap()
            .contains("permission presence")
    );

    let bench = with("'presence'").await;
    let events = bench.plugins[0].interests().events;
    assert!(!events.contains(&"VOICE_STATE_UPDATE") && events.contains(&"PRESENCE_UPDATE"));
    let unknown = seen(&*bench.plugins[1], "9");
    assert_eq!(unknown["presence"], Value::Null);
}

#[tokio::test]
async fn only_harmless_parts_are_seen() {
    let bench = with("'voice', 'presence'").await;
    let [keeper, plugin] = &bench.plugins[..] else {
        panic!("nothing is kept")
    };
    let mut created = event("GUILD_CREATE", guild());
    keeper.on_dispatch(&mut created);
    // What Phoenix gets stays as it was.
    assert_eq!(created.data, guild());
    let all = seen(&**plugin, "9");
    assert!(!all.to_string().contains("the-"), "{all}");
    assert_eq!(
        all["voice"],
        json!({
            "userId": "9", "channelId": "5", "guildId": "4", "selfMute": true, "selfDeaf": false,
            "serverMute": false, "serverDeaf": false, "suppressed": false, "video": false, "streaming": false,
        })
    );
    assert_eq!(
        all["presence"],
        json!({
            "userId": "9", "status": "dnd",
            "activities": [{ "type": 0, "name": "Game", "state": "In a party", "details": "x".repeat(200) }],
        })
    );

    let left = json!({ "guild_id": "4", "user_id": "9", "channel_id": null });
    keeper.on_dispatch(&mut event("VOICE_STATE_UPDATE", left));
    let offline = json!({ "user": { "id": "9" }, "status": "offline", "activities": [] });
    keeper.on_dispatch(&mut event("PRESENCE_UPDATE", offline));
    let all = seen(&**plugin, "9");
    assert_eq!((&all["voice"], &all["users"]), (&Value::Null, &json!([])));
    assert_eq!(all["presence"]["status"], "offline");
}

#[tokio::test]
async fn a_new_permission_needs_a_login() {
    const SCRIPT: &str = "";
    let folder = Folder::new();
    folder.plugin("t", "", SCRIPT);
    let handle = folder.load("[user-plugins.t]\nenabled = true");
    folder.plugin("t", "permissions = ['voice']", SCRIPT);
    let found = handle.reload_all().unwrap();
    assert!(found.needs_login);
    assert_eq!(found.plugins.len(), 2);
    assert!(!handle.reload_all().unwrap().needs_login);
}
