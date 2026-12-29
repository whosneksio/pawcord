//! `manifest.toml`: what a plugin is, what it wants to see, what it may do, and its settings.

use std::collections::HashSet;
use std::sync::Mutex;

use http::Method;
use pawcord_plugin_api::{Interests, Route};
use serde::Deserialize;

use crate::commands::covers_messages;
use crate::secrets;
use crate::settings::Settings;

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    /// Also the folder's name.
    pub id: String,
    pub name: String,
    pub version: String,
    pub author: String,
    pub description: String,
    #[serde(default = "index")]
    pub entry: String,
    /// Asks for everything that [`secrets`] keeps from other plugins. Without the user's approval, the
    /// plugin doesn't run at all.
    #[serde(default, rename = "unsafe")]
    pub is_unsafe: bool,
    #[serde(default)]
    pub permissions: Vec<Permission>,
    /// Hosts the plugin may ask over HTTPS.
    #[serde(default)]
    pub allowed_hosts: Vec<String>,
    #[serde(default)]
    pub interests: Wanted,
    /// The script may define more.
    #[serde(default)]
    pub settings: Settings,
}

/// The user's approval of `unsafe = true`, next to the plugin's settings in `config.toml`.
pub const ALLOW_UNSAFE: &str = "allow_unsafe";

fn index() -> String {
    "index.js".to_owned()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Permission {
    /// Send Phoenix events that Discord never sent.
    InjectEvents,
    /// Know the user's own id.
    CurrentUser,
    /// Look up the names of channels, servers and users.
    Names,
    /// Know who is in which voice channel.
    Voice,
    /// Know who is online, and with what.
    Presence,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Wanted {
    pub requests: Vec<WantedRoute>,
    pub responses: Vec<WantedRoute>,
    pub events: Vec<String>,
    pub client_ops: Vec<u64>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WantedRoute {
    /// Absent: any.
    pub method: Option<String>,
    pub path: String,
    #[serde(default)]
    pub body: bool,
}

pub fn is_word(text: &str, others: &[u8]) -> bool {
    !text.is_empty()
        && text.len() <= 64
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || others.contains(&b))
}

impl Manifest {
    /// Reads and checks it. `folder` is the name of the plugin's folder.
    pub fn parse(text: &str, folder: &str) -> Result<Self, String> {
        let manifest: Self = toml::from_str(text).map_err(|error| error.to_string())?;
        manifest.check(folder)?;
        Ok(manifest)
    }

    fn check(&self, folder: &str) -> Result<(), String> {
        let id = &self.id;
        if !is_word(id, b"-") || id.bytes().any(|b| b.is_ascii_uppercase()) {
            return Err(format!("id {id:?} may only have a-z, 0-9 and -"));
        }
        if id != folder {
            return Err(format!("id {id:?} has to be the folder's name, {folder:?}"));
        }
        let entry = self.entry.strip_suffix(".js").unwrap_or_default();
        if !is_word(entry, b"-_") {
            return Err(format!(
                "entry {:?} has to be a .js file next to the manifest",
                self.entry
            ));
        }
        for host in &self.allowed_hosts {
            check_host(host)?;
        }
        let wanted = &self.interests;
        for route in wanted.requests.iter().chain(&wanted.responses) {
            route.check(self.is_unsafe)?;
        }
        if wanted.responses.iter().any(|route| route.body) {
            return Err("body is only for interests.requests".to_owned());
        }
        for event in &wanted.events {
            if !is_word(event, b"_") || event.bytes().any(|b| b.is_ascii_lowercase()) {
                return Err(format!("{event:?} is no event name"));
            }
            if !self.is_unsafe && secrets::is_session_event(event) {
                return Err(format!("plugins can't have the event {event}"));
            }
        }
        if let Some(op) = wanted
            .client_ops
            .iter()
            .find(|op| !self.is_unsafe && secrets::is_session_op(**op))
        {
            return Err(format!("plugins can't have the gateway op {op}"));
        }
        self.settings.check()
    }

    pub fn may(&self, permission: Permission) -> bool {
        self.permissions.contains(&permission)
    }

    /// Whether it is called for new messages with their text, which commands need.
    pub fn sees_messages(&self) -> bool {
        let mut wanted = self.interests.requests.iter();
        wanted.any(|wanted| wanted.body && covers_messages(&wanted.route()))
    }

    pub fn interests(&self) -> Interests {
        let wanted = &self.interests;
        Interests {
            requests: wanted.requests.iter().map(WantedRoute::route).collect(),
            responses: wanted.responses.iter().map(WantedRoute::route).collect(),
            events: wanted.events.iter().map(|event| forever(event)).collect(),
            client_ops: wanted.client_ops.clone(),
        }
    }
}

/// An exact name. Discord is left out: a webhook would be a way to send messages elsewhere unseen.
fn check_host(host: &str) -> Result<(), String> {
    let is_name = host.contains('.')
        && host.len() <= 253
        && host.split('.').all(|part| is_word(part, b"-"))
        && !host.bytes().any(|b| b.is_ascii_uppercase())
        // The last part of an address such as 127.0.0.1 is a number.
        && !host.ends_with(|last: char| last.is_ascii_digit());
    if !is_name {
        return Err(format!(
            "allowed_hosts: {host:?} is no host name in small letters"
        ));
    }
    let of = |domain: &str| {
        host.strip_suffix(domain)
            .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
    };
    if of("localhost") || of("discord.com") || of("discordapp.com") || of("discord.gg") {
        return Err(format!("allowed_hosts: {host} is not allowed"));
    }
    Ok(())
}

impl WantedRoute {
    fn method(&self) -> Result<Option<Method>, String> {
        match self.method.as_deref() {
            None => Ok(None),
            Some(name @ ("GET" | "POST" | "PUT" | "PATCH" | "DELETE")) => {
                Method::from_bytes(name.as_bytes())
                    .map(Some)
                    .map_err(|error| error.to_string())
            }
            Some(other) => Err(format!("{other:?} is no method such as POST")),
        }
    }

    fn check(&self, is_unsafe: bool) -> Result<(), String> {
        self.method()?;
        let path = &self.path;
        if !path.starts_with('/') || path.contains(['?', '#']) || path.starts_with("/api/") {
            return Err(format!(
                "path {path:?} has to look like /channels/*/messages, without /api/v9"
            ));
        }
        if !is_unsafe && secrets::is_private_path(path) {
            return Err(format!("plugins can't have {path}: it is about logging in"));
        }
        Ok(())
    }

    fn route(&self) -> Route {
        let path = forever(&self.path);
        let route = match self.method() {
            Ok(Some(method)) => Route::new(method, path),
            _ => Route::any(path),
        };
        if self.body { route.with_body() } else { route }
    }
}

/// The plugin API wants text that lives as long as the program. Each different text is kept once, so
/// reloading a plugin does not add up.
pub fn forever(text: &str) -> &'static str {
    static KEPT: Mutex<Option<HashSet<&'static str>>> = Mutex::new(None);
    let mut kept = KEPT.lock().unwrap_or_else(|broken| broken.into_inner());
    let kept = kept.get_or_insert_default();
    if let Some(known) = kept.get(text) {
        return known;
    }
    let new: &'static str = Box::leak(text.into());
    kept.insert(new);
    new
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: &str = "id = 'a-b'\nname = 'A'\nversion = '1'\nauthor = 'me'\ndescription = 'd'\n";

    fn parse(rest: &str) -> Result<Manifest, String> {
        Manifest::parse(&format!("{HEAD}{rest}"), "a-b")
    }

    #[test]
    fn a_small_one() {
        let manifest = parse("").unwrap();
        assert_eq!(manifest.entry, "index.js");
        assert!(!manifest.may(Permission::InjectEvents));
        assert!(
            Manifest::parse(HEAD, "other")
                .unwrap_err()
                .contains("folder")
        );
        assert!(
            Manifest::parse("id = 'a-b'", "a-b")
                .unwrap_err()
                .contains("name")
        );
    }

    #[test]
    fn mistakes() {
        for (bad, says) in [
            ("entry = '../x.js'", "entry"),
            ("entry = 'C:x.js'", "entry"),
            ("entry = 'x.exe'", "entry"),
            ("permissions = ['files']", "files"),
            ("what = 1", "what"),
            ("unsafe = 'yes'", "unsafe"),
            ("allowed_hosts = ['*.example.com']", "host name"),
            ("allowed_hosts = ['127.0.0.1']", "host name"),
            ("allowed_hosts = ['router']", "host name"),
            ("allowed_hosts = ['a.localhost']", "not allowed"),
            ("allowed_hosts = ['ptb.discord.com']", "not allowed"),
            ("[interests]\nevents = ['READY']", "READY"),
            ("[interests]\nevents = ['message']", "message"),
            ("[interests]\nclient_ops = [2]", "op 2"),
            ("[interests]\nclient_ops = [6]", "op 6"),
            ("[interests]\nrequests = [{ path = '/api/v9/x' }]", "/api"),
            (
                "[interests]\nrequests = [{ path = '/auth/login' }]",
                "logging in",
            ),
            (
                "[interests]\nrequests = [{ path = '/x', method = 'post' }]",
                "post",
            ),
            (
                "[interests]\nresponses = [{ path = '/x', body = true }]",
                "body",
            ),
            (
                "[settings.enabled]\ntype = 'bool'\nlabel = 'x'\ndefault = true",
                "enabled",
            ),
            (
                "[settings.allow_unsafe]\ntype = 'bool'\nlabel = 'x'\ndefault = true",
                "allow_unsafe",
            ),
            (
                "[settings.x]\ntype = 'bool'\nlabel = 'x'\ndefault = 1",
                "settings.x",
            ),
            (
                "[settings.x]\ntype = 'date'\nlabel = 'x'\ndefault = 1",
                "date",
            ),
            (
                "[settings.x]\ntype = 'color'\nlabel = 'x'\ndefault = 'red'",
                "colour",
            ),
            (
                "[settings.x]\ntype = 'select'\nlabel = 'x'\ndefault = 'c'\noptions = ['a', 'b']",
                "a, b",
            ),
            (
                "[settings.x]\ntype = 'number'\nlabel = 'x'\ndefault = 5\nmax = 4",
                "more than 4",
            ),
        ] {
            let error = parse(bad).unwrap_err();
            assert!(error.contains(says), "{bad}: {error}");
        }
    }

    #[test]
    fn unsafe_ones_may_ask_for_the_session() {
        const WANTED: &str = "[interests]\nevents = ['READY', 'READY_SUPPLEMENTAL', 'RESUMED']\n\
             client_ops = [1, 2, 6]\nrequests = [{ path = '/auth/login' }]";
        let manifest = parse(&format!("unsafe = true\n{WANTED}")).unwrap();
        assert!(manifest.is_unsafe);
        assert!(!parse("").unwrap().is_unsafe);
        assert!(parse(WANTED).is_err());
        assert!(parse(&format!("unsafe = false\n{WANTED}")).is_err());
        // The other rules stay.
        assert!(parse("unsafe = true\nallowed_hosts = ['discord.com']").is_err());
        assert!(parse("unsafe = true\nentry = '../x.js'").is_err());
    }

    #[test]
    fn settings() {
        let manifest = parse(
            "[settings.n]\ntype = 'number'\nlabel = 'N'\ndefault = 5\nmin = 1\n\
             [settings.c]\ntype = 'color'\nlabel = 'C'\ndefault = '#aabbcc'",
        )
        .unwrap();
        let values = |text: &str| manifest.settings.values(&toml::from_str(text).unwrap());
        // In the order of the manifest.
        assert!(values("").unwrap().keys().eq(["n", "c"]));
        assert_eq!(values("").unwrap()["n"], 5);
        assert_eq!(values("n = 2.5").unwrap()["n"], 2.5);
        assert_eq!(values("").unwrap()["c"], "#aabbcc");
        for (bad, says) in [
            ("n = 0", "less than 1"),
            ("n = 'x'", "number"),
            ("n = nan", "number"),
            ("n = 2020-01-01", "number"),
            ("m = 1", "m"),
        ] {
            assert!(values(bad).unwrap_err().contains(says), "{bad}");
        }
    }

    #[test]
    fn texts_are_kept_once() {
        assert!(std::ptr::eq(
            forever("same"),
            forever(&["sa", "me"].concat())
        ));
    }
}
