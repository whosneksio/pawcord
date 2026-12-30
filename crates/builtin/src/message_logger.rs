use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use http::{Method, StatusCode};
use pawcord_plugin_api::bridge::DELETED_MARK;
use pawcord_plugin_api::{
    ApiRequest, DispatchEvent, EventInjector, GatewayAction, HttpAction, Interests, Plugin,
    PluginContext, PluginError, Route, Value, async_trait, empty_response, json_response,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, json};

use crate::SharedVault;

/// Only you ever saw it; deleting it means "dismiss".
const EPHEMERAL: u64 = 1 << 6;
/// How often changes are saved, if they are at all.
const SAVE: Duration = Duration::from_secs(2);
/// In pawcord's folder.
pub const SAVED_FILE: &str = r"data\deleted-messages.bin";
const DAY: u64 = 24 * 60 * 60;

/// Keeps deleted messages, and the earlier text of edited ones. Only these are saved, unless the user turns
/// that off.
///
/// Phoenix gets a deletion as an update that marks the message. Discord no longer has that message, so
/// whatever Phoenix later asks about it is answered here.
#[derive(Default, Deserialize)]
#[serde(from = "Settings")]
pub struct MessageLogger {
    settings: Settings,
    log: Arc<Mutex<Log>>,
    vault: Option<SharedVault>,
    injector: OnceLock<Arc<dyn EventInjector>>,
}

impl From<Settings> for MessageLogger {
    fn from(settings: Settings) -> Self {
        Self {
            settings,
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Settings {
    /// How many messages to remember.
    keep: usize,
    deletes: bool,
    edits: bool,
    ignore_bots: bool,
    ignore_self: bool,
    /// Whether they are still there after a restart.
    persist: bool,
    /// For how long, then.
    persist_days: u32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            keep: 5000,
            deletes: true,
            edits: true,
            ignore_bots: true,
            ignore_self: false,
            persist: true,
            persist_days: 30,
        }
    }
}

type Message = Map<String, Value>;

/// What servers and channels are called, for the log lines. Without a name, those have only the id.
#[derive(Default)]
struct Names {
    guilds: HashMap<String, String>,
    /// The name, which a direct message has none of, and the server.
    channels: HashMap<String, (Option<String>, Option<String>)>,
}

impl Names {
    fn guild(&mut self, guild: &Value) {
        let Some(id) = guild["id"].as_str() else {
            return;
        };
        // Newer clients get it one level deeper.
        let name = guild["name"]
            .as_str()
            .or_else(|| guild["properties"]["name"].as_str());
        if let Some(name) = name {
            self.guilds.insert(id.to_owned(), name.to_owned());
        }
        for key in ["channels", "threads"] {
            for channel in guild[key].as_array().into_iter().flatten() {
                self.channel(channel, Some(id));
            }
        }
    }

    fn channel(&mut self, channel: &Value, guild: Option<&str>) {
        let Some(id) = channel["id"].as_str() else {
            return;
        };
        let name = channel["name"].as_str().map(Into::into);
        let guild = guild.or(channel["guild_id"].as_str()).map(Into::into);
        self.channels.insert(id.to_owned(), (name, guild));
    }

    /// The channel and the server of a message, which has no server if it is a direct one.
    fn place(&self, message: &Message) -> (String, Option<String>) {
        let with_id = |name: Option<&String>, id: &str| match name {
            Some(name) => format!("{name} ({id})"),
            None => id.to_owned(),
        };
        let id = text(message, "channel_id");
        let known = self.channels.get(id);
        let channel = with_id(known.and_then(|(name, _)| name.as_ref()), id);
        // Messages from a channel's history don't say which server they are in.
        let guild = message
            .get("guild_id")
            .and_then(Value::as_str)
            .or_else(|| known?.1.as_deref());
        (
            channel,
            guild.map(|guild| with_id(self.guilds.get(guild), guild)),
        )
    }
}

#[derive(Default)]
struct Log {
    me: Option<String>,
    names: Names,
    messages: HashMap<String, Logged>,
    /// Oldest first.
    order: VecDeque<String>,
    /// Those with a history that `order` has no more room for, if they are saved. Oldest first.
    kept: VecDeque<String>,
    saved: bool,
    /// Whether there is something new to save.
    changed: bool,
}

#[derive(Clone, Serialize, Deserialize)]
struct Logged {
    /// As Discord last sent it.
    message: Message,
    /// The earlier texts, oldest first.
    edits: Vec<String>,
    deleted: bool,
    /// When that last changed, in seconds since 1970. 0 without a history.
    since: u64,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

fn text<'a>(message: &'a Message, key: &str) -> &'a str {
    message.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn author(message: &Message) -> Option<&str> {
    message.get("author")?.get("id")?.as_str()
}

fn username(message: &Message) -> Option<&str> {
    message.get("author")?.get("username")?.as_str()
}

fn snowflake(id: &str) -> u64 {
    id.parse().unwrap_or(0)
}

/// Small grey text, each line on its own.
fn subtext(text: &str) -> String {
    let lines: Vec<String> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| format!("-# {line}"))
        .collect();
    lines.join("\n")
}

/// Marks each line, since each may become a paragraph of its own. The mark goes to the end: at the start,
/// headings and lists would no longer be any. Code blocks stay as they are.
fn mark(text: &str) -> String {
    let mut in_code = false;
    let lines: Vec<String> = text
        .split('\n')
        .map(|line| {
            let fences = line.matches("```").count();
            let was_in_code = in_code;
            in_code ^= fences % 2 == 1;
            if was_in_code || fences > 0 || line.trim().is_empty() {
                return line.to_owned();
            }
            // Without a space, the mark would become a part of the link.
            let link = line
                .rsplit(char::is_whitespace)
                .next()
                .is_some_and(|word| word.contains("://"));
            format!("{line}{}{DELETED_MARK}", if link { " " } else { "" })
        })
        .collect();
    lines.join("\n")
}

impl Logged {
    fn has_history(&self) -> bool {
        self.deleted || !self.edits.is_empty()
    }

    /// The message as Phoenix should show it.
    fn view(&self, me: Option<&str>) -> Message {
        let mut message = self.message.clone();
        let mut parts = Vec::new();
        // Phoenix fills the edit box from what it was sent, so old texts in a message of yours would be
        // posted with your next edit. A deleted one can't be edited any more.
        if self.deleted || author(&message) != me {
            parts.extend(
                self.edits
                    .iter()
                    .map(|old| format!("{} (edited)", subtext(old))),
            );
        }
        let content = text(&message, "content");
        if !content.is_empty() {
            parts.push(content.to_owned());
        }
        let mut shown = parts.join("\n");
        if self.deleted {
            shown = mark(&shown);
        }
        message.insert("content".into(), shown.into());
        message
    }
}

impl Log {
    fn remember(&mut self, message: &Message, keep: usize) {
        let id = text(message, "id");
        if id.is_empty() {
            return;
        }
        if let Some(known) = self.messages.get_mut(id) {
            known.message = message.clone();
            return;
        }
        self.order.push_back(id.to_owned());
        let logged = Logged {
            message: message.clone(),
            edits: Vec::new(),
            deleted: false,
            since: 0,
        };
        self.messages.insert(id.to_owned(), logged);
        while self.order.len() > keep.max(1) {
            if let Some(oldest) = self.order.pop_front() {
                // Else a busy day would push out what was to be kept for a month.
                if self.saved && self.messages.get(&oldest).is_some_and(Logged::has_history) {
                    self.kept.push_back(oldest);
                } else {
                    self.messages.remove(&oldest);
                }
            }
        }
        while self.kept.len() > keep.max(1) {
            if let Some(oldest) = self.kept.pop_front() {
                self.messages.remove(&oldest);
                self.changed = true;
            }
        }
    }

    /// Those with a history that is not too old, oldest first.
    fn histories(&self, days: u32) -> Vec<Logged> {
        let from = now().saturating_sub(u64::from(days) * DAY);
        self.kept
            .iter()
            .chain(&self.order)
            .filter_map(|id| self.messages.get(id))
            .filter(|logged| logged.has_history() && logged.since >= from)
            .cloned()
            .collect()
    }

    /// What was saved earlier. Goes before all that is here.
    fn bring_back(&mut self, histories: Vec<Logged>, days: u32) {
        let from = now().saturating_sub(u64::from(days) * DAY);
        for logged in histories {
            let id = text(&logged.message, "id").to_owned();
            if logged.since < from || id.is_empty() || self.messages.contains_key(&id) {
                // Out of the file with it.
                self.changed = true;
                continue;
            }
            self.kept.push_back(id.clone());
            self.messages.insert(id, logged);
        }
    }

    fn forget(&mut self, id: &str) {
        if self.messages.remove(id).is_some_and(|m| m.has_history()) {
            self.changed = true;
        }
        self.order.retain(|known| known != id);
        self.kept.retain(|known| known != id);
    }

    /// Forgets all histories, and returns the messages that had one: whether each is deleted, and how Discord
    /// last sent it.
    fn clear(&mut self) -> Vec<(bool, Message)> {
        let mut cleared = Vec::new();
        let kept = std::mem::take(&mut self.kept);
        self.messages.retain(|id, logged| {
            if !logged.has_history() {
                return true;
            }
            cleared.push((logged.deleted, logged.message.clone()));
            logged.edits.clear();
            logged.since = 0;
            // One that is still in Discord may be deleted later, and would have to be known then.
            !logged.deleted && !kept.contains(id)
        });
        let messages = &self.messages;
        self.order.retain(|id| messages.contains_key(id));
        self.changed = true;
        cleared
    }

    fn is_deleted(&self, id: &str) -> bool {
        self.messages.get(id).is_some_and(|logged| logged.deleted)
    }
}

impl MessageLogger {
    pub fn with_vault(mut self, vault: Option<SharedVault>) -> Self {
        self.vault = vault;
        self
    }

    /// Reads what was saved, and from now on saves changes for as long as this plugin lives.
    fn persist(&self, vault: &SharedVault) {
        let days = self.settings.persist_days;
        let saved = vault.load().and_then(|content| match content {
            Some(content) => Ok(serde_json::from_slice::<Vec<Logged>>(&content)?),
            None => Ok(Vec::new()),
        });
        match saved {
            Ok(saved) => {
                let mut log = self.log();
                log.bring_back(saved, days);
                log.saved = true;
                tracing::info!(
                    messages = log.messages.len(),
                    "MessageLogger: deleted messages are saved for {days} days"
                );
            }
            Err(error) => {
                tracing::warn!(%error, "MessageLogger: the saved messages can't be read, so nothing is saved this time");
                return;
            }
        }
        let (log, vault) = (Arc::downgrade(&self.log), vault.clone());
        std::thread::spawn(move || {
            while let Some(log) = log.upgrade() {
                let new = {
                    let mut log = log.lock().unwrap_or_else(|broken| broken.into_inner());
                    std::mem::take(&mut log.changed).then(|| log.histories(days))
                };
                drop(log);
                if let Some(new) = new {
                    let written = serde_json::to_vec(&new)
                        .map_err(std::io::Error::from)
                        .and_then(|content| vault.save(&content));
                    if let Err(error) = written {
                        tracing::warn!(%error, "MessageLogger: could not save the messages");
                    }
                }
                std::thread::sleep(SAVE);
            }
        });
    }

    fn log(&self) -> MutexGuard<'_, Log> {
        self.log.lock().unwrap_or_else(|broken| broken.into_inner())
    }

    fn ignored(&self, message: &Message, me: Option<&str>) -> bool {
        let bot = message
            .get("author")
            .and_then(|author| author.get("bot")?.as_bool());
        (self.settings.ignore_bots && bot == Some(true))
            || (self.settings.ignore_self && author(message) == me)
    }

    /// Marks it and returns what Phoenix should show, or `None` if the deletion should go through.
    fn delete(&self, log: &mut Log, id: &str, guild: Option<&Value>) -> Option<Message> {
        let me = log.me.clone();
        let Some(logged) = log.messages.get_mut(id) else {
            tracing::info!(
                id,
                "MessageLogger: a deletion went through, the message was never seen here"
            );
            return None;
        };
        // Messages from a channel's history don't say which server they are in, and Phoenix ignores an
        // update of a server's message that doesn't.
        if let Some(guild) = guild {
            logged.message.insert("guild_id".into(), guild.clone());
        }
        let (channel, server) = log.names.place(&logged.message);
        let (channel, server) = (channel.as_str(), server.as_deref());
        let flags = logged
            .message
            .get("flags")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        if !self.settings.deletes
            || flags & EPHEMERAL != 0
            || self.ignored(&logged.message, me.as_deref())
        {
            log.forget(id);
            tracing::info!(
                id,
                channel,
                server,
                "MessageLogger: a deletion went through, the settings leave it out"
            );
            return None;
        }
        logged.deleted = true;
        logged.since = now();
        tracing::info!(
            id,
            author = username(&logged.message),
            channel,
            server,
            "MessageLogger: kept a deleted message"
        );
        let mut view = logged.view(me.as_deref());
        // Phoenix knows the reactions better than this copy does.
        view.remove("reactions");
        log.changed = true;
        Some(view)
    }

    fn update(&self, log: &mut Log, data: &mut Message) -> bool {
        let me = log.me.clone();
        let Some(logged) = log.messages.get_mut(text(data, "id")) else {
            return false;
        };
        let old = text(&logged.message, "content").to_owned();
        let edited = data
            .get("content")
            .and_then(Value::as_str)
            .is_some_and(|new| new != old);
        for (key, value) in data.iter() {
            logged.message.insert(key.clone(), value.clone());
        }
        if edited && self.settings.edits && !self.ignored(&logged.message, me.as_deref()) {
            logged.edits.push(old);
            logged.since = now();
            log.changed = true;
            let (channel, server) = log.names.place(&logged.message);
            tracing::info!(
                id = text(&logged.message, "id"),
                author = username(&logged.message),
                channel = channel.as_str(),
                server = server.as_deref(),
                own = author(&logged.message) == me.as_deref(),
                "MessageLogger: kept an earlier text"
            );
        }
        if !logged.has_history() || !data.contains_key("content") {
            return false;
        }
        let shown = logged.view(me.as_deref()).remove("content");
        let changed = shown.as_ref() != data.get("content");
        data.insert("content".into(), shown.unwrap_or_default());
        changed
    }

    /// Restores history in a page of messages, which Discord sends newest first.
    fn restore(&self, request: &ApiRequest, page: &mut Vec<Value>) -> bool {
        let channel = request.segments().nth(1).unwrap_or_default();
        let mut log = self.log();
        let me = log.me.clone();
        let mut changed = false;
        let mut ids = Vec::new();
        for message in page.iter_mut().filter_map(Value::as_object_mut) {
            log.remember(message, self.settings.keep);
            let id = text(message, "id").to_owned();
            if let Some(logged) = log.messages.get(&id).filter(|logged| logged.has_history()) {
                *message = logged.view(me.as_deref());
                changed = true;
            }
            ids.push(id);
        }
        tracing::debug!(
            messages = ids.len(),
            newer = request.query_value("after").is_some(),
            "MessageLogger: read a page of messages"
        );
        // Only what belongs into this page. A page that isn't full reaches to the end of the channel.
        let number = |key| request.query_value(key).map(snowflake);
        let (before, after) = (number("before"), number("after"));
        let around = number("around").is_some();
        let limit = request.query_value("limit").and_then(|n| n.parse().ok());
        let full = ids.len() >= limit.unwrap_or(50);
        let numbers = || ids.iter().map(|id| snowflake(id));
        let (oldest, newest) = (numbers().min(), numbers().max());
        let from = match after {
            Some(after) => after.saturating_add(1),
            None if around || full => oldest.unwrap_or(u64::MAX),
            None => 0,
        };
        let to = match before {
            Some(before) => before.saturating_sub(1),
            None if around || (after.is_some() && full) => newest.unwrap_or(0),
            None => u64::MAX,
        };
        for (id, logged) in &log.messages {
            if logged.deleted
                && text(&logged.message, "channel_id") == channel
                && (from..=to).contains(&snowflake(id))
                && !ids.contains(id)
            {
                page.push(Value::Object(logged.view(me.as_deref())));
                changed = true;
            }
        }
        if changed {
            page.sort_by_key(|message| {
                std::cmp::Reverse(snowflake(message["id"].as_str().unwrap_or_default()))
            });
        }
        changed
    }

    fn inject(&self, event: &str, data: Value) {
        if let Some(injector) = self.injector.get()
            && let Err(error) = injector.inject(event, data)
        {
            tracing::debug!(%error, "could not show a change");
        }
    }
}

#[async_trait]
impl Plugin for MessageLogger {
    fn name(&self) -> &'static str {
        "MessageLogger"
    }

    fn interests(&self) -> Interests {
        Interests {
            requests: vec![
                Route::any("/channels/*/messages/**"),
                Route::any("/channels/*/pins/*"),
                Route::new(Method::POST, "/channels/*/messages").with_body(),
            ],
            responses: vec![Route::new(Method::GET, "/channels/*/messages")],
            events: vec![
                "READY",
                "GUILD_CREATE",
                "GUILD_UPDATE",
                "CHANNEL_CREATE",
                "CHANNEL_UPDATE",
                "THREAD_CREATE",
                "THREAD_UPDATE",
                "MESSAGE_CREATE",
                "MESSAGE_UPDATE",
                "MESSAGE_DELETE",
                "MESSAGE_DELETE_BULK",
            ],
            ..Interests::default()
        }
    }

    async fn start(&self, context: PluginContext) -> Result<(), PluginError> {
        let _ = self.injector.set(context.injector);
        if let Some(vault) = &self.vault {
            if self.settings.persist {
                self.persist(vault);
            } else if matches!(vault.load(), Ok(Some(_))) {
                tracing::info!(
                    "MessageLogger: messages saved earlier are still in {SAVED_FILE}, which you can delete"
                );
            }
        }
        Ok(())
    }

    async fn on_request(&self, request: &mut ApiRequest) -> HttpAction {
        let unknown = || {
            let body = json!({ "message": "Unknown Message", "code": 10008 });
            HttpAction::RespondLocally(json_response(StatusCode::NOT_FOUND, &body))
        };
        let parts: Vec<&str> = request.segments().collect();
        let (channel, id, rest) = match parts[..] {
            [_, channel, "messages", "pins", id, ..] | [_, channel, "pins", id] => {
                (channel, id, &[][..])
            }
            [_, channel, "messages", id, ref rest @ ..] => (channel, id, rest),
            _ => {
                // A new message. It may be a reply to one that only exists here.
                let body: Value = serde_json::from_slice(&request.body).unwrap_or_default();
                let about = body["message_reference"]["message_id"]
                    .as_str()
                    .unwrap_or_default();
                return if self.log().is_deleted(about) {
                    unknown()
                } else {
                    HttpAction::Allow
                };
            }
        };
        // An acknowledgement only says how far you have read, and works with any id.
        if rest == ["ack"] || !self.log().is_deleted(id) {
            return HttpAction::Allow;
        }
        if request.method != Method::DELETE || !rest.is_empty() || parts[2] != "messages" {
            return unknown();
        }
        // Deleting it once more removes it here.
        let guild = {
            let mut log = self.log();
            let guild = log
                .messages
                .get(id)
                .and_then(|logged| logged.message.get("guild_id").cloned());
            log.forget(id);
            guild
        };
        let mut gone = json!({ "id": id, "channel_id": channel });
        if let Some(guild) = guild {
            gone["guild_id"] = guild;
        }
        self.inject("MESSAGE_DELETE", gone);
        HttpAction::RespondLocally(empty_response(StatusCode::NO_CONTENT))
    }

    async fn on_response(&self, request: &ApiRequest, body: &mut Value) -> HttpAction {
        let changed = body
            .as_array_mut()
            .is_some_and(|page| self.restore(request, page));
        if changed {
            HttpAction::Modify
        } else {
            HttpAction::Allow
        }
    }

    fn on_dispatch(&self, event: &mut DispatchEvent) -> GatewayAction {
        let mut log = self.log();
        match event.name.as_str() {
            "READY" => {
                log.names = Names::default();
                for guild in event.data["guilds"].as_array().into_iter().flatten() {
                    log.names.guild(guild);
                }
            }
            "GUILD_CREATE" | "GUILD_UPDATE" => log.names.guild(&event.data),
            "CHANNEL_CREATE" | "CHANNEL_UPDATE" | "THREAD_CREATE" | "THREAD_UPDATE" => {
                log.names.channel(&event.data, None);
            }
            _ => {}
        }
        let Some(data) = event.data.as_object_mut() else {
            return GatewayAction::Allow;
        };
        match event.name.as_str() {
            "READY" => {
                tracing::info!("MessageLogger: watching");
                log.me = data
                    .get("user")
                    .and_then(|me| Some(me.get("id")?.as_str()?.to_owned()));
                GatewayAction::Allow
            }
            "MESSAGE_CREATE" => {
                log.remember(data, self.settings.keep);
                GatewayAction::Allow
            }
            "MESSAGE_UPDATE" => {
                if self.update(&mut log, data) {
                    GatewayAction::Modify
                } else {
                    GatewayAction::Allow
                }
            }
            "MESSAGE_DELETE" => {
                let Some(view) = self.delete(&mut log, text(data, "id"), data.get("guild_id"))
                else {
                    return GatewayAction::Allow;
                };
                event.name = "MESSAGE_UPDATE".into();
                event.data = view.into();
                GatewayAction::Modify
            }
            "MESSAGE_DELETE_BULK" => {
                let guild = data.get("guild_id").cloned();
                let Some(Value::Array(ids)) = data.get_mut("ids") else {
                    return GatewayAction::Allow;
                };
                let mut kept = Vec::new();
                ids.retain(|id| {
                    let view =
                        self.delete(&mut log, id.as_str().unwrap_or_default(), guild.as_ref());
                    let goes = view.is_none();
                    kept.extend(view);
                    goes
                });
                let none_left = ids.is_empty();
                drop(log);
                if kept.is_empty() {
                    return GatewayAction::Allow;
                }
                for view in kept {
                    self.inject("MESSAGE_UPDATE", view.into());
                }
                if none_left {
                    GatewayAction::Drop
                } else {
                    GatewayAction::Modify
                }
            }
            _ => GatewayAction::Allow,
        }
    }

    fn clear(&self) -> Result<(), PluginError> {
        let cleared = self.log().clear();
        tracing::info!(
            messages = cleared.len(),
            "MessageLogger: forgot all deleted messages and earlier texts"
        );
        // The thread that saves would do it too, but not if saving is off or the file can't be read.
        let saved = match &self.vault {
            Some(vault) if !matches!(vault.load(), Ok(None)) => vault.save(b"[]"),
            _ => Ok(()),
        };
        for (deleted, mut message) in cleared {
            if deleted {
                let mut gone = Message::new();
                for key in ["id", "channel_id", "guild_id"] {
                    if let Some(value) = message.remove(key) {
                        gone.insert(key.into(), value);
                    }
                }
                self.inject("MESSAGE_DELETE", gone.into());
            } else {
                // Phoenix knows the reactions better than this copy does.
                message.remove("reactions");
                self.inject("MESSAGE_UPDATE", message.into());
            }
        }
        saved.map_err(|error| PluginError(format!("could not empty {SAVED_FILE}: {error}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;
    use pawcord_plugin_api::InjectError;

    #[derive(Default)]
    struct Sent(Mutex<Vec<(String, Value)>>);

    impl EventInjector for Sent {
        fn inject(&self, event: &str, data: Value) -> Result<(), InjectError> {
            self.0.lock().unwrap().push((event.to_owned(), data));
            Ok(())
        }
    }

    fn logger() -> (MessageLogger, Arc<Sent>) {
        let (logger, sent) = (MessageLogger::default(), Arc::new(Sent::default()));
        assert!(logger.injector.set(sent.clone()).is_ok());
        dispatch(&logger, "READY", json!({ "user": { "id": "1" } }));
        (logger, sent)
    }

    fn dispatch(logger: &MessageLogger, name: &str, data: Value) -> (GatewayAction, DispatchEvent) {
        let mut event = DispatchEvent {
            name: name.into(),
            data,
        };
        (logger.on_dispatch(&mut event), event)
    }

    fn message(id: u64, from: &str, content: &str) -> Value {
        json!({ "id": id.to_string(), "channel_id": "7", "guild_id": "8", "content": content, "author": { "id": from } })
    }

    fn ask(method: Method, path: &str, query: Option<&str>, body: Value) -> ApiRequest {
        ApiRequest {
            method,
            host: "discord.com".into(),
            path: path.into(),
            query: query.map(Into::into),
            headers: Default::default(),
            body: Bytes::from(body.to_string()),
        }
    }

    #[test]
    fn a_deletion_becomes_a_marked_update() {
        let (logger, _) = logger();
        dispatch(&logger, "MESSAGE_CREATE", message(10, "2", "hello"));
        let gone = json!({ "id": "10", "channel_id": "7", "guild_id": "8" });
        let (action, event) = dispatch(&logger, "MESSAGE_DELETE", gone);
        assert!(matches!(action, GatewayAction::Modify));
        assert_eq!(event.name, "MESSAGE_UPDATE");
        assert_eq!(event.data["content"], format!("hello{DELETED_MARK}"));
        assert_eq!(event.data["guild_id"], "8");
        let (action, event) = dispatch(&logger, "MESSAGE_DELETE", json!({ "id": "11" }));
        assert!(matches!(action, GatewayAction::Allow));
        assert_eq!(event.name, "MESSAGE_DELETE");
    }

    #[test]
    fn log_lines_name_the_place_if_they_can() {
        let (logger, _) = logger();
        let place = |message: Value| logger.log().names.place(message.as_object().unwrap());
        let here = || json!({ "channel_id": "7" });
        assert_eq!(place(here()), ("7".into(), None));
        assert_eq!(place(message(10, "2", "x")), ("7".into(), Some("8".into())));

        let guild = json!({ "id": "8", "properties": { "name": "Cats" }, "channels": [{ "id": "7", "name": "general" }] });
        dispatch(&logger, "READY", json!({ "guilds": [guild] }));
        let named = ("general (7)".into(), Some("Cats (8)".into()));
        assert_eq!(place(message(10, "2", "x")), named);
        // From a channel's history, without the server.
        assert_eq!(place(here()), named);

        let renamed = json!({ "id": "7", "guild_id": "8", "name": "chat" });
        dispatch(&logger, "CHANNEL_UPDATE", renamed);
        dispatch(
            &logger,
            "GUILD_UPDATE",
            json!({ "id": "8", "name": "Dogs" }),
        );
        let named = ("chat (7)".into(), Some("Dogs (8)".into()));
        assert_eq!(place(here()), named);
    }

    #[test]
    fn marks_leave_links_and_code_alone() {
        let text = "# a\n\n```rs\nb\n```\nsee https://c.d/e\n```f```\ng";
        let marked = mark(text);
        let expected = "# a|\n\n```rs\nb\n```\nsee https://c.d/e |\n```f```\ng|";
        assert_eq!(marked.replace(DELETED_MARK, "|"), expected);
    }

    #[test]
    fn edits_show_the_old_text_but_never_in_your_own() {
        let (logger, _) = logger();
        for (id, from, shown) in [(10, "2", "-# one (edited)\ntwo"), (11, "1", "two")] {
            dispatch(&logger, "MESSAGE_CREATE", message(id, from, "one"));
            let (_, event) = dispatch(&logger, "MESSAGE_UPDATE", message(id, from, "two"));
            assert_eq!(event.data["content"], shown);
            // An embed that loads later is no edit.
            let (_, event) = dispatch(&logger, "MESSAGE_UPDATE", message(id, from, "two"));
            assert_eq!(event.data["content"], shown);
        }
    }

    #[test]
    fn a_bulk_deletion_keeps_what_is_known() {
        let (logger, sent) = logger();
        dispatch(&logger, "MESSAGE_CREATE", message(10, "2", "a"));
        let (action, event) = dispatch(
            &logger,
            "MESSAGE_DELETE_BULK",
            json!({ "ids": ["10", "11"], "guild_id": "8" }),
        );
        assert!(matches!(action, GatewayAction::Modify));
        assert_eq!(event.data["ids"], json!(["11"]));
        assert_eq!(sent.0.lock().unwrap()[0].0, "MESSAGE_UPDATE");
        dispatch(&logger, "MESSAGE_CREATE", message(12, "2", "b"));
        let (action, _) = dispatch(&logger, "MESSAGE_DELETE_BULK", json!({ "ids": ["12"] }));
        assert!(matches!(action, GatewayAction::Drop));
    }

    #[test]
    fn the_memory_is_limited() {
        let logger: MessageLogger = toml::from_str("keep = 2").unwrap();
        for id in 10..15 {
            dispatch(&logger, "MESSAGE_CREATE", message(id, "2", "x"));
        }
        let log = logger.log();
        assert_eq!(
            (log.messages.len(), &log.order),
            (2, &VecDeque::from(["13".into(), "14".into()]))
        );
    }

    #[derive(Default)]
    struct Memory(Mutex<Option<Vec<u8>>>);

    impl crate::Vault for Memory {
        fn load(&self) -> std::io::Result<Option<Vec<u8>>> {
            match self.0.lock().unwrap().clone() {
                Some(content) if content == b"locked" => {
                    Err(std::io::ErrorKind::InvalidData.into())
                }
                content => Ok(content),
            }
        }

        fn save(&self, content: &[u8]) -> std::io::Result<()> {
            *self.0.lock().unwrap() = Some(content.to_vec());
            Ok(())
        }
    }

    async fn with_vault(settings: &str, vault: &Arc<Memory>) -> MessageLogger {
        let logger: MessageLogger = toml::from_str(settings).unwrap();
        let logger = logger.with_vault(Some(vault.clone()));
        let injector = Arc::new(Sent::default());
        logger.start(PluginContext { injector }).await.unwrap();
        logger
    }

    fn saved(vault: &Memory) -> Vec<Logged> {
        let content = vault.0.lock().unwrap().clone().unwrap_or(b"[]".to_vec());
        serde_json::from_slice(&content).unwrap()
    }

    #[tokio::test(flavor = "current_thread")]
    async fn only_messages_with_a_history_are_saved() {
        let vault = Arc::new(Memory::default());
        let logger = with_vault("persist = true\nkeep = 2", &vault).await;
        dispatch(&logger, "MESSAGE_CREATE", message(10, "2", "gone"));
        let gone = json!({ "id": "10", "channel_id": "7", "guild_id": "8" });
        dispatch(&logger, "MESSAGE_DELETE", gone);
        // More than there is room for.
        for id in 11..15 {
            dispatch(&logger, "MESSAGE_CREATE", message(id, "2", "still there"));
        }
        let start = std::time::Instant::now();
        while saved(&vault).is_empty() {
            assert!(start.elapsed() < Duration::from_secs(10));
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let ids: Vec<_> = saved(&vault)
            .iter()
            .map(|logged| text(&logged.message, "id").to_owned())
            .collect();
        assert_eq!(ids, ["10"]);
        drop(logger);

        // Saved without being asked to.
        let logger = with_vault("", &vault).await;
        let request = ask(Method::GET, "/channels/7/messages", None, Value::Null);
        let mut page = json!([]);
        logger.on_response(&request, &mut page).await;
        assert_eq!(page[0]["id"], "10");

        // Off, nothing comes back.
        let logger = with_vault("persist = false", &vault).await;
        assert!(logger.log().messages.is_empty());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn old_ones_go_and_unreadable_ones_stay() {
        let vault = Arc::new(Memory::default());
        let old = |id: u64, days: u64| json!({ "message": message(id, "2", "x"), "edits": [], "deleted": true, "since": now() - days * DAY });
        let content = json!([old(10, 31), old(11, 1)]).to_string();
        *vault.0.lock().unwrap() = Some(content.into_bytes());
        let logger = with_vault("persist = true", &vault).await;
        assert!(!logger.log().is_deleted("10") && logger.log().is_deleted("11"));

        *vault.0.lock().unwrap() = Some(b"locked".to_vec());
        let logger = with_vault("persist = true", &vault).await;
        logger.log().changed = true;
        assert!(!logger.log().saved);
        assert_eq!(vault.0.lock().unwrap().as_deref(), Some(&b"locked"[..]));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn clearing_forgets_all_histories() {
        let (logger, sent) = logger();
        for id in [10, 11, 12] {
            dispatch(&logger, "MESSAGE_CREATE", message(id, "2", "one"));
        }
        let gone = json!({ "id": "10", "channel_id": "7", "guild_id": "8" });
        dispatch(&logger, "MESSAGE_DELETE", gone.clone());
        dispatch(&logger, "MESSAGE_UPDATE", message(11, "2", "two"));
        logger.clear().unwrap();
        let mut sent = std::mem::take(&mut *sent.0.lock().unwrap());
        sent.sort_by(|a, b| a.0.cmp(&b.0));
        let expected = [
            ("MESSAGE_DELETE".to_owned(), gone.clone()),
            ("MESSAGE_UPDATE".to_owned(), message(11, "2", "two")),
        ];
        assert_eq!(sent, expected);
        assert_eq!(logger.log().order, ["11", "12"]);
        // Those that are still there are kept again when they go.
        dispatch(&logger, "MESSAGE_DELETE", json!({ "id": "11" }));
        assert!(logger.log().is_deleted("11") && !logger.log().is_deleted("10"));

        // The file is emptied, whether it is in use, unreadable or from an earlier time.
        for (settings, content) in [("", "[]"), ("", "locked"), ("persist = false", "[1]")] {
            let vault = Arc::new(Memory::default());
            *vault.0.lock().unwrap() = Some(content.into());
            let logger = with_vault(settings, &vault).await;
            logger.clear().unwrap();
            assert_eq!(vault.0.lock().unwrap().as_deref(), Some(&b"[]"[..]));
        }
        let vault = Arc::new(Memory::default());
        with_vault("persist = false", &vault).await.clear().unwrap();
        assert!(vault.0.lock().unwrap().is_none());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn deleted_messages_come_back_in_the_right_page() {
        let (logger, _) = logger();
        for id in [10, 20, 30] {
            dispatch(&logger, "MESSAGE_CREATE", message(id, "2", "x"));
        }
        for id in ["20", "30"] {
            dispatch(
                &logger,
                "MESSAGE_DELETE",
                json!({ "id": id, "channel_id": "7" }),
            );
        }
        let page = async |path: &str, query, ids: &[u64]| {
            let request = ask(Method::GET, path, query, Value::Null);
            let mut body = ids
                .iter()
                .map(|id| message(*id, "2", "x"))
                .collect::<Value>();
            logger.on_response(&request, &mut body).await;
            let ids = body
                .as_array()
                .unwrap()
                .iter()
                .map(|m| m["id"].as_str().unwrap().parse().unwrap());
            ids.collect::<Vec<u64>>()
        };
        let here = "/channels/7/messages";
        assert_eq!(
            page(here, Some("limit=50"), &[25, 10]).await,
            [30, 25, 20, 10]
        );
        assert_eq!(
            page(here, Some("limit=50&before=26"), &[25, 10]).await,
            [25, 20, 10]
        );
        assert_eq!(page(here, Some("before=5"), &[]).await, [0u64; 0]);
        // What Phoenix asks for when the last messages of a channel are gone.
        assert_eq!(page(here, Some("limit=50&after=10"), &[]).await, [30, 20]);
        assert_eq!(page(here, Some("after=20"), &[]).await, [30]);
        assert_eq!(page(here, Some("after=30"), &[]).await, [0u64; 0]);
        // More follows a full page.
        assert_eq!(
            page(here, Some("limit=2&after=5"), &[25, 10]).await,
            [25, 20, 10]
        );
        assert_eq!(page(here, Some("limit=1"), &[25]).await, [30, 25]);
        assert_eq!(
            page(here, Some("limit=3&around=20"), &[25, 10]).await,
            [25, 20, 10]
        );
        assert_eq!(page(here, None, &[]).await, [30, 20]);
        assert_eq!(page("/channels/9/messages", None, &[]).await, [0u64; 0]);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn discord_is_not_asked_about_deleted_messages() {
        let (logger, sent) = logger();
        dispatch(&logger, "MESSAGE_CREATE", message(10, "2", "x"));
        let status = async |method, path: &str, body| match logger
            .on_request(&mut ask(method, path, None, body))
            .await
        {
            HttpAction::RespondLocally(response) => response.status().as_u16(),
            _ => 0,
        };
        let one = "/channels/7/messages/10";
        let reaction = "/channels/7/messages/10/reactions/x/@me";
        assert_eq!(status(Method::PUT, reaction, Value::Null).await, 0);
        dispatch(
            &logger,
            "MESSAGE_DELETE",
            json!({ "id": "10", "channel_id": "7" }),
        );
        assert_eq!(status(Method::PUT, reaction, Value::Null).await, 404);
        assert_eq!(
            status(Method::PUT, "/channels/7/messages/pins/10", Value::Null).await,
            404
        );
        assert_eq!(
            status(Method::PUT, "/channels/7/pins/10", Value::Null).await,
            404
        );
        assert_eq!(
            status(Method::POST, "/channels/7/messages/10/ack", Value::Null).await,
            0
        );
        let reply = json!({ "content": "hi", "message_reference": { "message_id": "10" } });
        assert_eq!(
            status(Method::POST, "/channels/7/messages", reply).await,
            404
        );
        assert_eq!(
            status(
                Method::POST,
                "/channels/7/messages",
                json!({ "content": "hi" })
            )
            .await,
            0
        );
        assert_eq!(status(Method::DELETE, one, Value::Null).await, 204);
        assert_eq!(sent.0.lock().unwrap().last().unwrap().0, "MESSAGE_DELETE");
        assert_eq!(status(Method::DELETE, one, Value::Null).await, 0);
    }
}
