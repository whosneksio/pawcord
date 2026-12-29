//! Shows an activity of the user's own making on their profile.
//!
//! Phoenix tells Discord what the user is doing in its login and in every presence update. The activity is added
//! to both on their way out, so nothing else about the presence changes.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use pawcord_plugin_api::{
    ClientOp, EventInjector, GatewayAction, Interests, Plugin, PluginConfig, PluginContext,
    PluginError, Value, async_trait,
};
use serde::Deserialize;
use serde_json::{Map, json};
use time::OffsetDateTime;

const OP_IDENTIFY: u64 = 2;
const OP_PRESENCE: u64 = 3;

/// What Discord takes, in characters.
const TEXT: usize = 128;
const LABEL: usize = 32;
const URL: usize = 512;

/// How long a link has to stay as it is before Discord gets it. The page saves while the user types.
const TYPING: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, Default, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Kind {
    #[default]
    Playing = 0,
    Streaming = 1,
    Listening = 2,
    Watching = 3,
    Competing = 5,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Timer {
    #[default]
    None,
    /// Since the plugin was turned on.
    Now,
    /// Shows the time of day.
    Clock,
    Custom,
}

/// As declared for the page in [`pawcord_plugin_api::catalog`]; a test compares the two.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Settings {
    #[serde(rename = "type")]
    kind: Kind,
    application_id: String,
    name: String,
    details: String,
    details_url: String,
    state: String,
    state_url: String,
    stream_url: String,
    party_size: u64,
    party_max: u64,
    timer: Timer,
    /// In milliseconds since 1970, as `end`.
    start: u64,
    end: u64,
    large_image: String,
    large_text: String,
    large_url: String,
    small_image: String,
    small_text: String,
    small_url: String,
    button1_text: String,
    button1_url: String,
    button2_text: String,
    button2_url: String,
}

/// As Discord takes them, the large one first.
type Images = [Option<String>; 2];

#[derive(Default)]
struct State {
    settings: Settings,
    on: bool,
    /// When it was turned on, in milliseconds.
    since: u64,
    images: Images,
    /// The names of an application's pictures with their ids, and which application that is.
    assets: (String, HashMap<String, String>),
    /// An application and a link, with what Discord made of it for that application.
    links: HashMap<(String, String), String>,
}

impl State {
    /// The links that Discord has not been asked about, and for which application.
    fn new_links(&self) -> Vec<(String, String)> {
        let settings = &self.settings;
        [&settings.large_image, &settings.small_image]
            .into_iter()
            .filter_map(|image| match Image::of(image) {
                Image::Link(link) => Some((settings.application_id.clone(), link)),
                _ => None,
            })
            .filter(|link| self.on && is_id(&link.0) && !self.links.contains_key(link))
            .collect()
    }

    /// Puts what is known about a link where the settings have it now.
    fn show_link(&mut self, link: &(String, String)) {
        if self.settings.application_id != link.0 || !self.on {
            return;
        }
        let set = [&self.settings.large_image, &self.settings.small_image];
        for (image, set) in self.images.iter_mut().zip(set) {
            if set.trim() == link.1 {
                *image = self.links.get(link).cloned();
            }
        }
    }
}

pub struct CustomRpc {
    state: Arc<Mutex<State>>,
    discord: OnceLock<Arc<dyn EventInjector>>,
}

impl CustomRpc {
    pub fn new(config: &PluginConfig) -> Result<Self, String> {
        let state = State {
            settings: config.settings().map_err(|error| error.to_string())?,
            on: config.enabled == Some(true),
            since: now(),
            ..State::default()
        };
        Ok(Self {
            state: Arc::new(Mutex::new(state)),
            discord: OnceLock::new(),
        })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    /// Has Discord take in the links that are new, and shows them once that is done. Doesn't wait for it: at the start,
    /// there is no login yet.
    fn take_in_links(&self, patience: Duration) {
        let Some(discord) = self.discord.get().cloned() else {
            return;
        };
        let links = self.state().new_links();
        if links.is_empty() {
            return;
        }
        let state = self.state.clone();
        tokio::spawn(async move {
            tokio::time::sleep(patience).await;
            for link in links {
                // The user may have typed on.
                if !lock(&state).new_links().contains(&link) {
                    continue;
                }
                match discord.external_asset(&link.0, &link.1).await {
                    Ok(path) => {
                        let mut state = lock(&state);
                        state.links.insert(link.clone(), format!("mp:{path}"));
                        state.show_link(&link);
                    }
                    Err(error) => {
                        tracing::warn!(
                            "CustomRPC: Discord did not take the link to a picture: {error}"
                        );
                        continue;
                    }
                }
                discord.refresh_presence();
            }
        });
    }

    async fn images(&self, settings: &Settings) -> Images {
        let wanted = [&settings.large_image, &settings.small_image].map(|image| Image::of(image));
        let application = &settings.application_id;
        let known = {
            let state = self.state();
            if state.assets.0 == *application {
                state.assets.1.clone()
            } else {
                HashMap::new()
            }
        };
        let is_new =
            |image: &Image| matches!(image, Image::Name(name) if !known.contains_key(name));
        let assets = if wanted.iter().any(is_new) {
            match self.assets(application).await {
                Ok(assets) => {
                    self.state().assets = (application.clone(), assets.clone());
                    assets
                }
                Err(error) => {
                    tracing::warn!("CustomRPC: no pictures: {error}");
                    known
                }
            }
        } else {
            known
        };
        wanted.map(|image| match image {
            Image::None => None,
            Image::Ready(image) => Some(image),
            Image::Link(link) => {
                if !is_id(application) {
                    tracing::warn!("CustomRPC: a link to a picture needs an application_id");
                }
                let link = (application.clone(), link);
                self.state().links.get(&link).cloned()
            }
            Image::Name(name) => {
                let id = assets.get(&name).cloned();
                if id.is_none() {
                    tracing::warn!("CustomRPC: the application has no asset called {name}");
                }
                id
            }
        })
    }

    /// Anyone may ask for these, so it takes no login.
    async fn assets(&self, application: &str) -> Result<HashMap<String, String>, String> {
        #[derive(Deserialize)]
        struct Asset {
            id: String,
            name: String,
        }
        if !is_id(application) {
            return Err("they need the application_id they belong to".to_owned());
        }
        let discord = self.discord.get().ok_or("not started yet")?;
        let path = format!("/oauth2/applications/{application}/assets");
        let answer = discord
            .get(&path)
            .await
            .map_err(|error| error.to_string())?;
        let assets: Vec<Asset> =
            serde_json::from_value(answer).map_err(|error| error.to_string())?;
        Ok(assets.into_iter().map(|a| (a.name, a.id)).collect())
    }
}

#[async_trait]
impl Plugin for CustomRpc {
    fn name(&self) -> &'static str {
        "CustomRPC"
    }

    fn interests(&self) -> Interests {
        Interests {
            client_ops: vec![OP_IDENTIFY, OP_PRESENCE],
            ..Interests::default()
        }
    }

    /// Phoenix can't connect before this is done, so its login has the pictures already.
    async fn start(&self, context: PluginContext) -> Result<(), PluginError> {
        let _ = self.discord.set(context.injector);
        let settings = {
            let state = self.state();
            if !state.on {
                return Ok(());
            }
            state.settings.clone()
        };
        settings.warn();
        let images = self.images(&settings).await;
        self.state().images = images;
        self.take_in_links(Duration::ZERO);
        Ok(())
    }

    async fn configure(&self, config: &PluginConfig, on: bool) -> Result<(), PluginError> {
        let settings: Settings = config
            .settings()
            .map_err(|error| PluginError(error.to_string()))?;
        let was_on = {
            let state = self.state();
            if state.on == on && state.settings == settings {
                return Ok(());
            }
            state.on
        };
        let images = if on {
            settings.warn();
            self.images(&settings).await
        } else {
            Images::default()
        };
        {
            let mut state = self.state();
            if on && !was_on {
                state.since = now();
            }
            (state.settings, state.images, state.on) = (settings, images, on);
        }
        self.take_in_links(TYPING);
        if (on || was_on)
            && let Some(discord) = self.discord.get()
        {
            discord.refresh_presence();
        }
        Ok(())
    }

    fn pictures(&self) -> [Option<String>; 2] {
        let state = self.state();
        let application = &state.settings.application_id;
        state.images.clone().map(|image| {
            let image = image?;
            match image.strip_prefix("mp:") {
                Some(path) => Some(format!("https://media.discordapp.net/{path}")),
                None => is_id(application).then(|| {
                    format!("https://cdn.discordapp.com/app-assets/{application}/{image}.png")
                }),
            }
        })
    }

    fn on_client_op(&self, op: &mut ClientOp) -> GatewayAction {
        let Some(activity) = self.state().activity(now(), midnight()) else {
            return GatewayAction::Allow;
        };
        let presence = if op.op == OP_IDENTIFY {
            let Some(login) = op.data.as_object_mut() else {
                return GatewayAction::Allow;
            };
            // With this status, Discord takes the one that the user has chosen.
            login.entry("presence").or_insert_with(
                || json!({ "status": "unknown", "since": 0, "activities": [], "afk": false }),
            )
        } else {
            &mut op.data
        };
        let Some(presence) = presence.as_object_mut() else {
            return GatewayAction::Allow;
        };
        match presence.entry("activities").or_insert_with(|| json!([])) {
            Value::Array(activities) => activities.push(activity),
            other => *other = json!([activity]),
        }
        GatewayAction::Modify
    }
}

impl Settings {
    fn buttons(&self) -> impl Iterator<Item = (&str, &str)> {
        let both = [
            (&self.button1_text, &self.button1_url),
            (&self.button2_text, &self.button2_url),
        ];
        both.into_iter()
            .map(|(text, url)| (text.trim(), url.trim()))
    }

    /// Says in the log why less is shown than the user may expect.
    fn warn(&self) {
        if self.name.trim().is_empty() {
            tracing::warn!("CustomRPC: nothing is shown without a name");
        }
        if self
            .buttons()
            .any(|(text, url)| text.is_empty() != url.is_empty())
        {
            tracing::warn!("CustomRPC: a button needs both a text and a link");
        }
        if self.kind == Kind::Streaming && self.stream_url.trim().is_empty() {
            tracing::warn!("CustomRPC: streaming needs a stream_url, to Twitch or YouTube");
        }
    }
}

impl State {
    /// `None` without a name, which Discord insists on. Both times are in milliseconds.
    fn activity(&self, now: u64, midnight: u64) -> Option<Value> {
        let settings = &self.settings;
        let mut activity = Map::new();
        activity.insert("name".to_owned(), clipped(&settings.name, TEXT)?.into());
        activity.insert("type".to_owned(), (settings.kind as u8).into());
        activity.insert("flags".to_owned(), 1.into());
        let application = if is_id(&settings.application_id) {
            &settings.application_id
        } else {
            "0"
        };
        activity.insert("application_id".to_owned(), application.into());
        let mut add = |key: &str, text: &str, longest| {
            if let Some(text) = clipped(text, longest) {
                activity.insert(key.to_owned(), text.into());
            }
        };
        add("details", &settings.details, TEXT);
        add("details_url", &settings.details_url, URL);
        add("state", &settings.state, TEXT);
        add("state_url", &settings.state_url, URL);
        if settings.kind == Kind::Streaming {
            add("url", &settings.stream_url, URL);
        }

        let (start, end) = match settings.timer {
            Timer::None => (0, 0),
            Timer::Now => (self.since.min(now), 0),
            Timer::Clock => (midnight, 0),
            Timer::Custom => (settings.start, settings.end),
        };
        let mut timestamps = Map::new();
        for (key, time) in [("start", start), ("end", end)] {
            if time > 0 {
                timestamps.insert(key.to_owned(), time.into());
            }
        }
        if !timestamps.is_empty() {
            activity.insert("timestamps".to_owned(), timestamps.into());
        }

        let mut assets = Map::new();
        let [large, small] = &self.images;
        for (size, image, text, url) in [
            ("large", large, &settings.large_text, &settings.large_url),
            ("small", small, &settings.small_text, &settings.small_url),
        ] {
            let Some(image) = image else { continue };
            assets.insert(format!("{size}_image"), image.as_str().into());
            for (key, text, longest) in [("text", text, TEXT), ("url", url, URL)] {
                if let Some(text) = clipped(text, longest) {
                    assets.insert(format!("{size}_{key}"), text.into());
                }
            }
        }
        if !assets.is_empty() {
            activity.insert("assets".to_owned(), assets.into());
        }

        if settings.party_size > 0 && settings.party_max > 0 {
            let size = [settings.party_size, settings.party_max];
            activity.insert("party".to_owned(), json!({ "size": size }));
        }

        let (labels, links): (Vec<_>, Vec<_>) = settings
            .buttons()
            .filter_map(|(text, url)| Some((clipped(text, LABEL)?, clipped(url, URL)?)))
            .unzip();
        if !labels.is_empty() {
            activity.insert("buttons".to_owned(), labels.into());
            activity.insert("metadata".to_owned(), json!({ "button_urls": links }));
        }
        Some(activity.into())
    }
}

/// What the user wrote for a picture.
enum Image {
    None,
    /// An id, or a path of Discord's media proxy.
    Ready(String),
    Name(String),
    Link(String),
}

impl Image {
    fn of(text: &str) -> Self {
        let text = text.trim();
        if text.is_empty() {
            Self::None
        } else if is_id(text) || text.starts_with("mp:") {
            Self::Ready(text.to_owned())
        } else if text.contains("://") {
            Self::Link(text.to_owned())
        } else {
            Self::Name(text.to_owned())
        }
    }
}

fn is_id(text: &str) -> bool {
    (15..=20).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_digit())
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(|broken| broken.into_inner())
}

/// `None` if there is nothing to see.
fn clipped(text: &str, longest: usize) -> Option<String> {
    let text = text.trim();
    (!text.is_empty()).then(|| text.chars().take(longest).collect())
}

fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |since| since.as_millis() as u64)
}

/// The last one where the user is.
fn midnight() -> u64 {
    let now = OffsetDateTime::now_local().unwrap_or_else(|_| OffsetDateTime::now_utc());
    let midnight = now.replace_time(time::Time::MIDNIGHT).unix_timestamp();
    u64::try_from(midnight).unwrap_or_default() * 1000
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use pawcord_plugin_api::{BoxFuture, InjectError, catalog::PLUGINS};

    use super::*;

    const APPLICATION: &str = "123456789012345678";

    #[derive(Default)]
    struct Discord {
        asked: Mutex<Vec<String>>,
        refreshed: AtomicUsize,
    }

    impl EventInjector for Discord {
        fn inject(&self, _: &str, _: Value) -> Result<(), InjectError> {
            Ok(())
        }

        fn refresh_presence(&self) {
            self.refreshed.fetch_add(1, Ordering::Relaxed);
        }

        fn get(&self, path: &str) -> BoxFuture<Result<Value, PluginError>> {
            self.asked.lock().unwrap().push(path.to_owned());
            let assets = json!([{ "id": "900000000000000001", "type": 1, "name": "cart" }]);
            Box::pin(async { Ok(assets) })
        }

        fn external_asset(
            &self,
            application: &str,
            link: &str,
        ) -> BoxFuture<Result<String, PluginError>> {
            let mut asked = self.asked.lock().unwrap();
            asked.push(format!("{application} {link}"));
            let path = link.replace("https://", "external/https/");
            Box::pin(async { Ok(path) })
        }
    }

    fn config(text: &str) -> PluginConfig {
        toml::from_str(text).unwrap()
    }

    fn activity(text: &str) -> Option<Value> {
        let plugin = CustomRpc::new(&config(text)).unwrap();
        let mut state = plugin.state();
        state.since = 5;
        state.activity(9, 7)
    }

    #[test]
    fn the_page_offers_what_the_plugin_takes() {
        let info = PLUGINS.iter().find(|p| p.name == "CustomRPC").unwrap();
        let mut table = toml::Table::new();
        for info in (info.settings)() {
            info.setting.validate().unwrap();
            for option in &info.setting.options {
                let text = format!("{} = {option:?}", info.key);
                CustomRpc::new(&config(&text)).unwrap();
            }
            let default = toml::Value::try_from(&info.setting.default).unwrap();
            table.insert(info.key, default);
        }
        // Each field once: the derived reader names them all when it meets one that it doesn't know.
        let unknown = CustomRpc::new(&config("nothing = 1")).err().unwrap();
        let fields = unknown.split("expected one of").nth(1).unwrap();
        assert_eq!(fields.matches('`').count() / 2, table.len(), "{unknown}");
        let all: Settings = table.try_into().unwrap();
        assert_eq!(all, Settings::default());
    }

    #[test]
    fn an_activity_has_only_what_is_set() {
        assert_eq!(activity("details = 'x'"), None);
        assert_eq!(
            activity("name = ' Trolley Surfer '\nstream_url = 'https://twitch.tv/x'").unwrap(),
            json!({ "name": "Trolley Surfer", "type": 0, "flags": 1, "application_id": "0" })
        );
        let full = activity(
            "name = 'n'\ntype = 'streaming'\napplication_id = '123456789012345678'\ndetails = 'd'\n\
             state = 's'\nstream_url = 'https://twitch.tv/x'\nparty_size = 1\nparty_max = 99999999\n\
             timer = 'custom'\nend = 8\nbutton1_text = 'no link'\nbutton2_text = 'Click dis'\n\
             button2_url = 'https://example.com'",
        );
        assert_eq!(
            full.unwrap(),
            json!({
                "name": "n", "type": 1, "flags": 1, "application_id": APPLICATION,
                "details": "d", "state": "s", "url": "https://twitch.tv/x",
                "timestamps": { "end": 8 }, "party": { "size": [1, 99999999] },
                "buttons": ["Click dis"], "metadata": { "button_urls": ["https://example.com"] },
            })
        );
        for (timer, start) in [
            ("now", json!(5)),
            ("clock", json!(7)),
            ("none", Value::Null),
        ] {
            let activity = activity(&format!("name = 'n'\ntimer = '{timer}'")).unwrap();
            assert_eq!(activity["timestamps"]["start"], start, "{timer}");
        }
        let long = activity(&format!("name = '{}'", "é".repeat(200))).unwrap();
        assert_eq!(long["name"].as_str().unwrap().chars().count(), TEXT);
    }

    #[test]
    fn midnight_is_less_than_a_day_ago() {
        // An hour more on the day that the clocks go back.
        assert!((0..=25 * 3_600_000).contains(&(now() - midnight())));
    }

    #[test]
    fn it_joins_the_activities_there_are() {
        let plugin = CustomRpc::new(&config("name = 'mine'")).unwrap();
        let names = |op, data| {
            let mut op = ClientOp { op, data };
            assert!(matches!(
                plugin.on_client_op(&mut op),
                GatewayAction::Modify
            ));
            op.data
        };
        let data = names(
            OP_PRESENCE,
            json!({ "status": "dnd", "activities": [{ "name": "game" }] }),
        );
        assert_eq!(data["status"], "dnd");
        assert_eq!(data["activities"][0]["name"], "game");
        assert_eq!(data["activities"][1]["name"], "mine");
        let data = names(OP_IDENTIFY, json!({ "token": "t" }));
        assert_eq!(data["token"], "t");
        assert_eq!(data["presence"]["status"], "unknown");
        assert_eq!(data["presence"]["activities"][0]["name"], "mine");

        let nameless = CustomRpc::new(&config("")).unwrap();
        let data = json!({ "status": "online" });
        let mut op = ClientOp {
            op: OP_PRESENCE,
            data: data.clone(),
        };
        assert!(matches!(
            nameless.on_client_op(&mut op),
            GatewayAction::Allow
        ));
        assert_eq!(op.data, data);
    }

    #[tokio::test]
    async fn links_to_pictures_come_once_discord_has_them() {
        let discord = Arc::new(Discord::default());
        let start = async |text: &str| {
            let plugin = CustomRpc::new(&config(text)).unwrap();
            let injector = discord.clone();
            plugin.start(PluginContext { injector }).await.unwrap();
            for _ in 0..100 {
                tokio::time::sleep(Duration::from_millis(2)).await;
                if plugin.state().images[1].is_some() {
                    break;
                }
            }
            plugin
        };
        let text = "enabled = true\nname = 'n'\nsmall_image = ' https://x.y/z.png'";
        let plugin = start(text).await;
        assert_eq!(plugin.pictures(), [None, None]);
        assert!(discord.asked.lock().unwrap().is_empty());

        let text = format!("{text}\napplication_id = '{APPLICATION}'");
        let plugin = start(&text).await;
        assert_eq!(
            plugin.state().activity(9, 7).unwrap()["assets"],
            json!({ "small_image": "mp:external/https/x.y/z.png" })
        );
        let shown = "https://media.discordapp.net/external/https/x.y/z.png";
        assert_eq!(plugin.pictures(), [None, Some(shown.to_owned())]);
        assert_eq!(discord.refreshed.load(Ordering::Relaxed), 1);

        // It is known by now.
        let more = format!("{text}\ndetails = 'd'");
        plugin.configure(&config(&more), true).await.unwrap();
        assert!(plugin.state().images[1].is_some());
        assert!(plugin.state().new_links().is_empty());
        let asked = discord.asked.lock().unwrap();
        assert_eq!(*asked, [format!("{APPLICATION} https://x.y/z.png")]);
    }

    #[tokio::test]
    async fn changes_count_at_once() {
        let discord = Arc::new(Discord::default());
        let text = format!(
            "name = 'n'\napplication_id = '{APPLICATION}'\nlarge_image = 'cart'\nsmall_image = 'https://x.y/z.png'"
        );
        let plugin = CustomRpc::new(&config(&text)).unwrap();
        let injector = discord.clone();
        plugin.start(PluginContext { injector }).await.unwrap();
        // It is off, so nobody has to know.
        assert!(discord.asked.lock().unwrap().is_empty());
        plugin.configure(&config(&text), false).await.unwrap();
        assert_eq!(discord.refreshed.load(Ordering::Relaxed), 0);

        plugin.configure(&config(&text), true).await.unwrap();
        plugin.configure(&config(&text), true).await.unwrap();
        assert_eq!(discord.refreshed.load(Ordering::Relaxed), 1);
        let activity = plugin.state().activity(9, 7).unwrap();
        assert_eq!(
            activity["assets"],
            json!({ "large_image": "900000000000000001" })
        );

        let link =
            format!("https://cdn.discordapp.com/app-assets/{APPLICATION}/900000000000000001.png");
        assert_eq!(plugin.pictures(), [Some(link), None]);

        // The names are known by now.
        let more = format!("{text}\ndetails = 'd'");
        plugin.configure(&config(&more), true).await.unwrap();
        assert_eq!(plugin.state().activity(9, 7).unwrap()["details"], "d");
        plugin.configure(&config(&more), false).await.unwrap();
        assert_eq!(discord.refreshed.load(Ordering::Relaxed), 3);
        assert_eq!(
            *discord.asked.lock().unwrap(),
            [format!("/oauth2/applications/{APPLICATION}/assets")]
        );
    }
}
