//! Who is in which voice channel, and who is online with what, for plugins with the permissions `voice` and
//! `presence`.
//!
//! Kept once for all plugins, from what Discord tells Phoenix anyway, and only what a plugin has asked for. The
//! events have more in them, such as the session of each user. Only the fields named here are taken out.

use std::collections::{BTreeMap, HashMap};
use std::hash::Hash;
use std::sync::{Arc, Mutex, MutexGuard};

use pawcord_plugin_api::{DispatchEvent, GatewayAction, Interests, Plugin, Value};
use serde_json::json;

use crate::names::{id, list};
use crate::secrets;

/// Of each kind. Those that nothing was heard of for the longest time go first.
const USERS: usize = 10_000;
/// Of one user.
const ACTIVITIES: usize = 8;
/// Of a text in an activity, in characters. Discord's own limit is 128.
const TEXT: usize = 200;

const VOICE_EVENTS: [&str; 7] = [
    "READY",
    "READY_SUPPLEMENTAL",
    "GUILD_CREATE",
    "GUILD_DELETE",
    "VOICE_STATE_UPDATE",
    "PASSIVE_UPDATE_V2",
    "CALL_CREATE",
];
const PRESENCE_EVENTS: [&str; 4] = [
    "READY",
    "READY_SUPPLEMENTAL",
    "GUILD_CREATE",
    "PRESENCE_UPDATE",
];

pub type SharedStates = Arc<Mutex<States>>;

pub fn lock(states: &SharedStates) -> MutexGuard<'_, States> {
    states.lock().unwrap_or_else(|broken| broken.into_inner())
}

/// A map that forgets.
struct Recent<K, V> {
    all: HashMap<K, (u64, V)>,
    /// By when they were put in, oldest first.
    order: BTreeMap<u64, K>,
    next: u64,
}

impl<K, V> Default for Recent<K, V> {
    fn default() -> Self {
        Self {
            all: HashMap::new(),
            order: BTreeMap::new(),
            next: 0,
        }
    }
}

impl<K: Hash + Eq + Clone, V> Recent<K, V> {
    fn insert(&mut self, key: K, value: V) {
        self.next += 1;
        self.order.insert(self.next, key.clone());
        if let Some((before, _)) = self.all.insert(key, (self.next, value)) {
            self.order.remove(&before);
        }
        if self.all.len() > USERS
            && let Some((_, oldest)) = self.order.pop_first()
        {
            self.all.remove(&oldest);
        }
    }

    fn remove(&mut self, key: &K) {
        if let Some((number, _)) = self.all.remove(key) {
            self.order.remove(&number);
        }
    }

    fn retain(&mut self, keep: impl Fn(&K) -> bool) {
        self.all.retain(|key, _| keep(key));
        self.order.retain(|_, key| keep(key));
    }
}

/// The server and the user. A bot can be in a channel of several servers at once. A call has no server: "".
type Place = (String, String);

struct Voice {
    channel: String,
    /// The JSON that scripts get.
    shown: Value,
}

#[derive(Default)]
pub struct States {
    wants_voice: bool,
    wants_presence: bool,
    voice: Recent<Place, Voice>,
    /// The JSON that scripts get, by the user's id.
    presences: Recent<String, Value>,
}

/// The fields are chosen one by one, so nothing secret should be left. This is for the day someone adds one.
fn open(mut value: Value) -> Value {
    secrets::redact(&mut value);
    value
}

fn activity(activity: &Value) -> Value {
    let text = |key| {
        let text = activity.get(key)?.as_str()?;
        Some(text.chars().take(TEXT).collect::<String>())
    };
    json!({
        "type": activity.get("type").and_then(Value::as_u64).unwrap_or(0),
        "name": text("name").unwrap_or_default(),
        "details": text("details"),
        "state": text("state"),
    })
}

impl States {
    /// Says what to keep from now on. What no plugin asks for any more would only get old.
    pub fn want(&mut self, voice: bool, presence: bool) {
        (self.wants_voice, self.wants_presence) = (voice, presence);
        if !voice {
            self.voice = Recent::default();
        }
        if !presence {
            self.presences = Recent::default();
        }
    }

    /// `None` if no plugin wants anything.
    pub fn keeper(states: &SharedStates) -> Option<impl Plugin + use<>> {
        let now = lock(states);
        let mut events = Vec::new();
        if now.wants_voice {
            events.extend(VOICE_EVENTS);
        }
        if now.wants_presence {
            events.extend(PRESENCE_EVENTS);
        }
        events.sort_unstable();
        events.dedup();
        (!events.is_empty()).then(|| Keeper {
            states: states.clone(),
            events,
        })
    }

    /// Where the user is, or was last seen if that is several places.
    pub fn voice_state(&self, user: &str) -> Option<String> {
        let places = self.voice.all.iter().filter(|((_, own), _)| own == user);
        let (_, (_, voice)) = places.max_by_key(|(_, (number, _))| *number)?;
        Some(voice.shown.to_string())
    }

    /// A list of ids, the oldest account first.
    pub fn voice_channel_users(&self, channel: &str) -> String {
        let all = self.voice.all.iter();
        let mut users: Vec<&str> = all
            .filter(|(_, (_, voice))| voice.channel == channel)
            .map(|((_, user), _)| user.as_str())
            .collect();
        users.sort_unstable_by_key(|user| (user.len(), *user));
        json!(users).to_string()
    }

    pub fn presence(&self, user: &str) -> Option<String> {
        Some(self.presences.all.get(user)?.1.to_string())
    }

    fn voice(&mut self, state: &Value, guild: Option<&str>, channel: Option<&str>) {
        let Some(user) = id(state, "user_id") else {
            return;
        };
        let guild = guild.or_else(|| id(state, "guild_id"));
        let place = (guild.unwrap_or_default().to_owned(), user.to_owned());
        let Some(channel) = id(state, "channel_id").or(channel) else {
            return self.voice.remove(&place);
        };
        let is = |key| state.get(key).and_then(Value::as_bool) == Some(true);
        let shown = open(json!({
            "userId": user,
            "channelId": channel,
            "guildId": guild,
            "selfMute": is("self_mute"),
            "selfDeaf": is("self_deaf"),
            "serverMute": is("mute"),
            "serverDeaf": is("deaf"),
            "suppressed": is("suppress"),
            "video": is("self_video"),
            "streaming": is("self_stream"),
        }));
        let channel = channel.to_owned();
        self.voice.insert(place, Voice { channel, shown });
    }

    /// All of a server at once.
    fn guild_voice(&mut self, guild: &Value) {
        let Some(own) = id(guild, "id") else { return };
        if guild.get("voice_states").is_none() {
            return;
        }
        self.voice.retain(|(known, _)| known != own);
        for state in list(guild, "voice_states") {
            self.voice(state, Some(own), None);
        }
    }

    fn presence_of(&mut self, presence: &Value) {
        let user = presence.get("user").and_then(|user| id(user, "id"));
        // The lists that come with the login have only the id.
        let Some(user) = user.or_else(|| id(presence, "user_id")) else {
            return;
        };
        let status = match id(presence, "status") {
            Some(known @ ("online" | "idle" | "dnd")) => known,
            // Discord says "invisible" to nobody else.
            Some("offline" | "invisible") => "offline",
            _ => return,
        };
        let activities = list(presence, "activities").iter().take(ACTIVITIES);
        let shown = open(json!({
            "userId": user,
            "status": status,
            "activities": activities.map(activity).collect::<Vec<_>>(),
        }));
        self.presences.insert(user.to_owned(), shown);
    }

    fn take_in_voice(&mut self, name: &str, data: &Value) {
        match name {
            "READY" | "READY_SUPPLEMENTAL" => {
                for guild in list(data, "guilds") {
                    self.guild_voice(guild);
                }
            }
            "GUILD_CREATE" => self.guild_voice(data),
            // Also if it is only out of order: it comes back with all that are there then.
            "GUILD_DELETE" => {
                if let Some(guild) = id(data, "id") {
                    self.voice.retain(|(known, _)| known != guild);
                }
            }
            "VOICE_STATE_UPDATE" => self.voice(data, None, None),
            // Of servers that Phoenix does not look at, instead of single events.
            "PASSIVE_UPDATE_V2" => {
                let Some(guild) = id(data, "guild_id") else {
                    return;
                };
                for user in list(data, "removed_voice_states") {
                    if let Some(user) = user.as_str() {
                        self.voice.remove(&(guild.to_owned(), user.to_owned()));
                    }
                }
                for state in list(data, "updated_voice_states") {
                    self.voice(state, Some(guild), None);
                }
            }
            "CALL_CREATE" => {
                for state in list(data, "voice_states") {
                    self.voice(state, None, id(data, "channel_id"));
                }
            }
            _ => {}
        }
    }

    fn take_in_presence(&mut self, name: &str, data: &Value) {
        match name {
            "READY" | "READY_SUPPLEMENTAL" => {
                let merged = data.get("merged_presences").unwrap_or(&Value::Null);
                // One list for each server. The friends' come last, since theirs are complete.
                let guilds = list(merged, "guilds").iter().filter_map(Value::as_array);
                let old = list(data, "guilds")
                    .iter()
                    .flat_map(|guild| list(guild, "presences"));
                for presence in guilds
                    .flatten()
                    .chain(old)
                    .chain(list(data, "presences"))
                    .chain(list(merged, "friends"))
                {
                    self.presence_of(presence);
                }
            }
            "GUILD_CREATE" => {
                for presence in list(data, "presences") {
                    self.presence_of(presence);
                }
            }
            "PRESENCE_UPDATE" => self.presence_of(data),
            _ => {}
        }
    }

    pub fn take_in(&mut self, name: &str, data: &Value) {
        if name == "READY" {
            self.voice = Recent::default();
            self.presences = Recent::default();
        }
        if self.wants_voice {
            self.take_in_voice(name, data);
        }
        if self.wants_presence {
            self.take_in_presence(name, data);
        }
    }
}

struct Keeper {
    states: SharedStates,
    events: Vec<&'static str>,
}

impl Plugin for Keeper {
    /// No plugin of the user's can have a space in its id.
    fn name(&self) -> &'static str {
        "voice and presence for plugins"
    }

    fn interests(&self) -> Interests {
        Interests {
            events: self.events.clone(),
            ..Interests::default()
        }
    }

    fn on_dispatch(&self, event: &mut DispatchEvent) -> GatewayAction {
        lock(&self.states).take_in(&event.name, &event.data);
        GatewayAction::Allow
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all() -> States {
        let mut states = States::default();
        states.want(true, true);
        states
    }

    fn read(json: Option<String>) -> Value {
        json.map_or(Value::Null, |json| serde_json::from_str(&json).unwrap())
    }

    fn joined(guild: &str, user: &str, channel: Option<&str>) -> Value {
        json!({ "guild_id": guild, "user_id": user, "channel_id": channel, "session_id": "S" })
    }

    #[test]
    fn both_are_limited() {
        let mut states = all();
        for number in 0..=USERS {
            let user = number.to_string();
            states.take_in("VOICE_STATE_UPDATE", &joined("1", &user, Some("5")));
            let presence = json!({ "user": { "id": user }, "status": "idle" });
            states.take_in("PRESENCE_UPDATE", &presence);
            // Heard of all the time, so it stays.
            states.take_in("VOICE_STATE_UPDATE", &joined("1", "0", Some("5")));
        }
        assert_eq!(states.voice.all.len(), USERS);
        assert_eq!(states.voice.order.len(), USERS);
        assert_eq!(states.presences.all.len(), USERS);
        assert_eq!(states.presences.order.len(), USERS);
        assert!(states.presence("0").is_none());
        assert!(states.presence("1").is_some());
        assert!(states.voice_state("0").is_some());
        assert!(states.voice_state("1").is_none());
    }

    #[test]
    fn those_who_leave_are_forgotten() {
        let mut states = all();
        for user in 0..100 {
            let user = user.to_string();
            states.take_in("VOICE_STATE_UPDATE", &joined("1", &user, Some("5")));
            states.take_in("VOICE_STATE_UPDATE", &joined("1", &user, None));
        }
        assert!(states.voice.all.is_empty() && states.voice.order.is_empty());

        // The news about the new channel may come before that about the old one.
        states.take_in("VOICE_STATE_UPDATE", &joined("1", "9", Some("5")));
        states.take_in("VOICE_STATE_UPDATE", &joined("2", "9", Some("6")));
        states.take_in("VOICE_STATE_UPDATE", &joined("1", "9", None));
        assert_eq!(read(states.voice_state("9"))["channelId"], "6");
        states.take_in("GUILD_DELETE", &json!({ "id": "2", "unavailable": true }));
        assert_eq!(read(states.voice_state("9")), Value::Null);
    }

    #[test]
    fn the_login_tells_who_is_there() {
        let mut states = all();
        states.take_in("VOICE_STATE_UPDATE", &joined("8", "8", Some("8")));
        states.take_in("READY", &json!({ "guilds": [{ "id": "1" }] }));
        assert!(states.voice_state("8").is_none());
        let supplemental = json!({
            "guilds": [{ "id": "1", "voice_states": [
                { "user_id": "20", "channel_id": "5" }, { "user_id": "3", "channel_id": "5" },
            ] }],
            "merged_presences": {
                "friends": [{ "user_id": "2", "status": "dnd", "activities": [] }],
                "guilds": [[{ "user_id": "3", "status": "online" }]],
            },
        });
        states.take_in("READY_SUPPLEMENTAL", &supplemental);
        assert_eq!(states.voice_channel_users("5"), r#"["3","20"]"#);
        assert_eq!(read(states.voice_state("3"))["guildId"], "1");
        assert_eq!(read(states.presence("2"))["status"], "dnd");
        assert_eq!(read(states.presence("3"))["status"], "online");

        let passive = json!({
            "guild_id": "1",
            "removed_voice_states": ["3"],
            "updated_voice_states": [{ "user_id": "4", "channel_id": "5" }],
        });
        states.take_in("PASSIVE_UPDATE_V2", &passive);
        assert_eq!(states.voice_channel_users("5"), r#"["4","20"]"#);
        let call = json!({ "channel_id": "7", "voice_states": [{ "user_id": "6" }] });
        states.take_in("CALL_CREATE", &call);
        let known = read(states.voice_state("6"));
        assert_eq!(
            (&known["channelId"], &known["guildId"]),
            (&json!("7"), &Value::Null)
        );
    }

    #[test]
    fn nothing_is_kept_that_nobody_wants() {
        let mut states = States::default();
        states.want(false, true);
        states.take_in("VOICE_STATE_UPDATE", &joined("1", "2", Some("5")));
        assert!(states.voice.all.is_empty());
        let presence = json!({ "user": { "id": "2" }, "status": "online" });
        states.take_in("PRESENCE_UPDATE", &presence);
        assert!(states.presence("2").is_some());
        states.want(true, false);
        assert!(states.presence("2").is_none());
    }
}
