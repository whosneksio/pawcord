//! What channels, servers and users are called, for plugins with the permission `names`.
//!
//! Kept once for all plugins, from what Discord tells Phoenix anyway.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};

use pawcord_plugin_api::{DispatchEvent, GatewayAction, Interests, Plugin, Value};
use serde_json::json;

/// Of users, who come with each message. The oldest go first.
const USERS: usize = 10_000;

pub type SharedNames = Arc<Mutex<Names>>;

pub fn lock(names: &SharedNames) -> MutexGuard<'_, Names> {
    names.lock().unwrap_or_else(|broken| broken.into_inner())
}

/// Each is the JSON that scripts get, by its id.
#[derive(Default)]
pub struct Names {
    channels: HashMap<String, Value>,
    guilds: HashMap<String, Value>,
    users: HashMap<String, Value>,
    /// Oldest first.
    order: VecDeque<String>,
}

pub fn id<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key)?.as_str()
}

pub fn list<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value
        .get(key)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

impl Names {
    pub fn keeper(names: SharedNames) -> impl Plugin {
        Keeper(names)
    }

    pub fn find(&self, kind: &str, id: &str) -> Option<String> {
        let all = match kind {
            "channel" => &self.channels,
            "guild" => &self.guilds,
            _ => &self.users,
        };
        all.get(id).map(Value::to_string)
    }

    fn user(&mut self, user: &Value) {
        let Some(id) = id(user, "id") else { return };
        let Some(username) = user.get("username").filter(|name| name.is_string()) else {
            return;
        };
        let name = user.get("global_name").filter(|name| name.is_string());
        let known = json!({
            "id": id,
            "name": name.unwrap_or(username),
            "username": username,
            "bot": user.get("bot").and_then(Value::as_bool) == Some(true),
        });
        if self.users.insert(id.to_owned(), known).is_none() {
            self.order.push_back(id.to_owned());
            if self.order.len() > USERS
                && let Some(oldest) = self.order.pop_front()
            {
                self.users.remove(&oldest);
            }
        }
    }

    fn channel(&mut self, channel: &Value, guild: Option<&str>) {
        let Some(own) = id(channel, "id") else { return };
        for user in list(channel, "recipients") {
            self.user(user);
        }
        let known = json!({
            "id": own,
            // A direct message has none.
            "name": channel.get("name").filter(|name| name.is_string()),
            "type": channel.get("type").and_then(Value::as_u64).unwrap_or(0),
            "guildId": guild.or_else(|| id(channel, "guild_id")),
        });
        self.channels.insert(own.to_owned(), known);
    }

    fn guild(&mut self, guild: &Value) {
        let Some(own) = id(guild, "id") else { return };
        // Newer clients get it one level deeper.
        let name = guild
            .get("name")
            .or_else(|| guild.get("properties")?.get("name"))
            .filter(|name| name.is_string());
        if let Some(name) = name {
            let known = json!({ "id": own, "name": name });
            self.guilds.insert(own.to_owned(), known);
        }
        for channel in list(guild, "channels").iter().chain(list(guild, "threads")) {
            self.channel(channel, Some(own));
        }
    }

    fn forget_guild(&mut self, guild: &str) {
        self.guilds.remove(guild);
        self.channels
            .retain(|_, channel| id(channel, "guildId") != Some(guild));
    }

    pub fn take_in(&mut self, name: &str, data: &Value) {
        match name {
            "READY" => {
                *self = Self::default();
                for user in list(data, "users").iter().chain(data.get("user")) {
                    self.user(user);
                }
                for guild in list(data, "guilds") {
                    self.guild(guild);
                }
                for channel in list(data, "private_channels") {
                    self.channel(channel, None);
                }
            }
            "GUILD_CREATE" | "GUILD_UPDATE" => self.guild(data),
            // One that is only out of order for a while comes back.
            "GUILD_DELETE" if data.get("unavailable") != Some(&Value::Bool(true)) => {
                if let Some(guild) = id(data, "id") {
                    self.forget_guild(guild);
                }
            }
            "CHANNEL_CREATE" | "CHANNEL_UPDATE" | "THREAD_CREATE" | "THREAD_UPDATE" => {
                self.channel(data, None);
            }
            "CHANNEL_DELETE" | "THREAD_DELETE" => {
                if let Some(channel) = id(data, "id") {
                    self.channels.remove(channel);
                }
            }
            "MESSAGE_CREATE" => {
                for user in data.get("author").into_iter().chain(list(data, "mentions")) {
                    self.user(user);
                }
            }
            "USER_UPDATE" => self.user(data),
            _ => {}
        }
    }
}

struct Keeper(SharedNames);

impl Plugin for Keeper {
    /// No plugin of the user's can have a space in its id.
    fn name(&self) -> &'static str {
        "names for plugins"
    }

    fn interests(&self) -> Interests {
        Interests {
            events: vec![
                "READY",
                "GUILD_CREATE",
                "GUILD_UPDATE",
                "GUILD_DELETE",
                "CHANNEL_CREATE",
                "CHANNEL_UPDATE",
                "CHANNEL_DELETE",
                "THREAD_CREATE",
                "THREAD_UPDATE",
                "THREAD_DELETE",
                "MESSAGE_CREATE",
                "USER_UPDATE",
            ],
            ..Interests::default()
        }
    }

    fn on_dispatch(&self, event: &mut DispatchEvent) -> GatewayAction {
        lock(&self.0).take_in(&event.name, &event.data);
        GatewayAction::Allow
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_shapes_of_a_server_are_known() {
        let mut names = Names::default();
        let ready = json!({
            "user": { "id": "1", "username": "me", "global_name": null },
            "users": [{ "id": "2", "username": "ann", "global_name": "Ann" }],
            "guilds": [
                { "id": "10", "name": "Old", "channels": [{ "id": "11", "name": "general", "type": 0 }] },
                { "id": "20", "properties": { "name": "New" }, "threads": [{ "id": "21", "name": "t", "type": 11 }] },
            ],
            "private_channels": [{ "id": "30", "type": 1, "recipient_ids": ["2"] }],
        });
        names.take_in("READY", &ready);
        let find = |names: &Names, kind, id| {
            names
                .find(kind, id)
                .map(|json| serde_json::from_str::<Value>(&json).unwrap())
        };
        assert_eq!(find(&names, "user", "1").unwrap()["name"], "me");
        assert_eq!(find(&names, "user", "2").unwrap()["name"], "Ann");
        assert_eq!(find(&names, "guild", "20").unwrap()["name"], "New");
        assert_eq!(
            find(&names, "channel", "11").unwrap(),
            json!({ "id": "11", "name": "general", "type": 0, "guildId": "10" })
        );
        assert_eq!(find(&names, "channel", "30").unwrap()["name"], Value::Null);

        names.take_in("GUILD_DELETE", &json!({ "id": "10", "unavailable": true }));
        assert!(find(&names, "channel", "11").is_some());
        names.take_in("GUILD_DELETE", &json!({ "id": "10" }));
        assert!(find(&names, "channel", "11").is_none());
        names.take_in("CHANNEL_DELETE", &json!({ "id": "21" }));
        assert!(find(&names, "channel", "21").is_none());
    }

    #[test]
    fn users_are_limited() {
        let mut names = Names::default();
        for number in 0..=USERS {
            names.user(&json!({ "id": number.to_string(), "username": "x" }));
        }
        assert_eq!(names.users.len(), USERS);
        assert!(names.find("user", "0").is_none());
    }
}
