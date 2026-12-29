//! Which plugin has which command, such as `/note`. A name belongs to one plugin only.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use http::Method;
use pawcord_plugin_api::{Route, Value};
use serde_json::json;

const MESSAGES: &str = "/channels/*/messages";
/// Of one plugin.
const COMMANDS: usize = 100;
/// Of a name, in letters.
const NAME: usize = 32;
/// Of a description, in characters.
const DESCRIPTION: usize = 100;

pub type SharedCommands = Arc<Mutex<BTreeMap<String, Command>>>;

pub struct Command {
    plugin: &'static str,
    /// Of the script. A new one of the same plugin has another.
    owner: u64,
    description: String,
    /// The list of all commands.
    is_help: bool,
}

/// The commands of one script.
#[derive(Clone)]
pub struct Claims {
    all: SharedCommands,
    plugin: &'static str,
    owner: u64,
}

/// The request with which Phoenix sends a message.
pub fn is_message(method: &Method, path: &str) -> bool {
    Route::new(Method::POST, MESSAGES).matches(method, path)
}

/// For whether a manifest asks for messages.
pub fn covers_messages(route: &Route) -> bool {
    route.matches(&Method::POST, "/channels/1/messages")
}

impl Claims {
    pub fn new(all: SharedCommands, plugin: &'static str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let owner = NEXT.fetch_add(1, Ordering::Relaxed);
        Self { all, plugin, owner }
    }

    fn lock(&self) -> MutexGuard<'_, BTreeMap<String, Command>> {
        self.all.lock().unwrap_or_else(|broken| broken.into_inner())
    }

    /// `false` if another plugin has the same list of all commands already.
    pub fn claim(&self, name: &str, description: &str, is_help: bool) -> Result<bool, String> {
        let is_plain =
            |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_';
        if name.is_empty() || name.len() > NAME || !name.bytes().all(is_plain) {
            return Err(format!(
                "the command {name:?} may only have a-z, 0-9, - and _, 32 at most"
            ));
        }
        let mut all = self.lock();
        if let Some(known) = all.get(name) {
            if known.owner == self.owner {
                return Err(format!("the command /{name} is there twice"));
            }
            // An older script of the same plugin may not have ended yet.
            if known.plugin != self.plugin {
                if is_help && known.is_help {
                    return Ok(false);
                }
                return Err(format!(
                    "the command /{name} belongs to the plugin {} already",
                    known.plugin
                ));
            }
        }
        if all.values().filter(|one| one.owner == self.owner).count() >= COMMANDS {
            return Err("too many commands, 100 is the most".to_owned());
        }
        let command = Command {
            plugin: self.plugin,
            owner: self.owner,
            description: description.chars().take(DESCRIPTION).collect(),
            is_help,
        };
        all.insert(name.to_owned(), command);
        Ok(true)
    }

    /// Those of all plugins, by name.
    pub fn list(&self) -> String {
        let all = self.lock();
        let all = all
            .iter()
            .map(|(name, one)| json!({ "name": name, "description": one.description }));
        Value::Array(all.collect()).to_string()
    }

    /// Whether this message is a command of the script. `prelude.js` reads it the same way.
    pub fn has(&self, message: &Value) -> bool {
        let content = message.get("content").and_then(Value::as_str);
        let Some(rest) = content.and_then(|content| content.strip_prefix('/')) else {
            return false;
        };
        let name = rest.split(char::is_whitespace).next().unwrap_or_default();
        let all = self.lock();
        all.get(&name.to_lowercase())
            .is_some_and(|one| one.owner == self.owner)
    }

    pub fn release(&self) {
        self.lock().retain(|_, one| one.owner != self.owner);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_belongs_to_one_plugin() {
        let all = SharedCommands::default();
        let [a, b] = ["a", "b"].map(|id| Claims::new(all.clone(), id));
        assert_eq!(a.claim("note", "x", false), Ok(true));
        assert!(a.claim("note", "x", false).unwrap_err().contains("twice"));
        assert!(
            b.claim("note", "x", false)
                .unwrap_err()
                .contains("plugin a")
        );
        assert!(b.claim("note", "x", true).is_err());
        for wrong in ["", "Note", "no te", "/note", &"x".repeat(33)] {
            assert!(a.claim(wrong, "x", false).is_err(), "{wrong}");
        }
        assert_eq!(a.claim("help", "x", true), Ok(true));
        assert_eq!(b.claim("help", "x", true), Ok(false));
        a.release();
        assert_eq!(b.claim("note", "x", false), Ok(true));
    }

    #[test]
    fn an_old_script_does_not_take_the_new_one_its_commands() {
        let all = SharedCommands::default();
        let [old, new] = [0, 1].map(|_| Claims::new(all.clone(), "a"));
        let message = json!({ "content": "/Note\nbuy tea" });
        old.claim("note", "x", false).unwrap();
        new.claim("note", "x", false).unwrap();
        old.release();
        assert!(new.has(&message) && !old.has(&message));
        for other in ["/notes", "note", "/ note", "", "/"] {
            assert!(!new.has(&json!({ "content": other })), "{other}");
        }
        assert!(!new.has(&Value::Null));
    }

    #[test]
    fn only_new_messages_count() {
        assert!(is_message(&Method::POST, "/channels/7/messages"));
        assert!(!is_message(&Method::PATCH, "/channels/7/messages/1"));
        assert!(!is_message(&Method::POST, "/channels/7/typing"));
    }
}
