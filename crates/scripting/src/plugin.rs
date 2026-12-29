//! Makes a folder with JavaScript a [`Plugin`] like the built-in ones.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, RwLock};
use std::time::SystemTime;

use bytes::Bytes;
use http::header::{self, HeaderName};
use http::{HeaderMap, HeaderValue, Method, StatusCode, Uri};
use pawcord_plugin_api::page::SettingInfo;
use pawcord_plugin_api::setting::Setting;
use pawcord_plugin_api::{
    ApiRequest, ClientOp, DispatchEvent, EventInjector, GatewayAction, HttpAction, Interests,
    Plugin, PluginConfig, PluginContext, PluginError, Route, Value, async_trait, empty_response,
    json_response,
};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, json};

use crate::commands::{self, Claims, SharedCommands};
use crate::engine::{Engine, Host, lock};
use crate::fetch::Fetcher;
use crate::manifest::{ALLOW_UNSAFE, Manifest, Permission};
use crate::names::SharedNames;
use crate::secrets::{self, Taken};
use crate::settings::{Declared, Settings, value_of};
use crate::states::SharedStates;
use crate::storage::Storage;
use crate::{LARGEST, SharedFetcher};

const READY: &str = "READY";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    /// Not switched on in `config.toml`.
    Off,
    Running,
    /// Its manifest asks for unsafe access, which the user has not allowed. Says how to.
    Blocked(String),
    Failed(String),
}

impl From<String> for Status {
    fn from(problem: String) -> Self {
        Self::Failed(problem)
    }
}

/// The two places of `config.toml` that have to allow a plugin with `unsafe = true`. Neither is enough
/// alone, so that the switch for all of them never approves a plugin that nobody has looked at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Approval {
    /// `allow_unsafe_plugins` below `[general]`.
    pub all: bool,
    /// `allow_unsafe` below `[user-plugins.<id>]`.
    pub this: bool,
}

impl Approval {
    fn of(config: &PluginConfig, all: bool) -> Self {
        let this = config.settings.get(ALLOW_UNSAFE);
        Self {
            all,
            this: this.and_then(toml::Value::as_bool) == Some(true),
        }
    }

    /// What is missing, or `None` if nothing is.
    fn missing(self, id: &str) -> Option<String> {
        let this = format!("write {ALLOW_UNSAFE} = true below [user-plugins.{id}] in config.toml");
        let all = "turn on Unsafe Plugins on the page General";
        let todo = match (self.this, self.all) {
            (true, true) => return None,
            (false, true) => this,
            (true, false) => all.to_owned(),
            (false, false) => format!("{this} and {all}"),
        };
        Some(format!("needs approval for unsafe access: {todo}"))
    }
}

/// Folders outside of the plugin's own.
pub struct Places {
    /// pawcord's own folder.
    pub home: PathBuf,
    pub storage: PathBuf,
}

/// What all plugins have in common.
#[derive(Clone, Default)]
pub struct Shared {
    pub fetcher: SharedFetcher,
    pub names: SharedNames,
    pub states: SharedStates,
    pub commands: SharedCommands,
    /// The id of the user, once a plugin that may know it has seen a READY.
    pub user: Arc<Mutex<Option<String>>>,
    /// Whether none of them may run.
    pub held: Arc<AtomicBool>,
}

pub struct UserPlugin {
    id: &'static str,
    folder: PathBuf,
    places: Places,
    shared: Shared,
    /// What the proxy knows. It asks only once.
    registered: Arc<Manifest>,
    context: OnceLock<(Arc<dyn EventInjector>, tokio::runtime::Handle)>,
    running: RwLock<Option<Arc<Running>>>,
    /// Held over a whole start or stop, never by a hook.
    state: Mutex<State>,
}

struct Running {
    engine: Engine,
    interests: Interests,
    /// Asked for and approved: nothing is hidden from it.
    is_unsafe: bool,
}

impl Running {
    /// Whether the plugin is called for this request.
    fn wants(&self, routes: &[Route], method: &Method, path: &str) -> bool {
        (self.is_unsafe || !secrets::is_private_path(path))
            && routes.iter().any(|route| route.matches(method, path))
    }

    fn redact(&self, value: &mut Value) -> Taken {
        if self.is_unsafe {
            return Taken::default();
        }
        secrets::redact(value)
    }
}

struct State {
    config: PluginConfig,
    /// As [`Shared::held`] was when this was looked at last.
    held: bool,
    /// Whether another one has taken its place. It never runs again.
    retired: bool,
    /// The switch for all unsafe plugins.
    allow_unsafe_plugins: bool,
    /// As the manifest that was read last says.
    is_unsafe: bool,
    /// The script, and the time of the files that were read last.
    entry: String,
    stamp: Stamp,
    status: Status,
    settings: Settings,
    /// Whether the script seems to define settings, but has not come to it.
    may_define: bool,
    /// What the script that runs has.
    values: Map<String, Value>,
}

impl State {
    /// Whether it should run.
    fn is_on(&self) -> bool {
        self.config.enabled == Some(true) && !self.held && !self.retired
    }
}

/// Time and size of the manifest and the script.
type Stamp = [Option<(SystemTime, u64)>; 2];

fn stamp(folder: &Path, entry: &str) -> Stamp {
    ["manifest.toml", entry].map(|name| {
        let file = std::fs::metadata(folder.join(name)).ok()?;
        Some((file.modified().ok()?, file.len()))
    })
}

fn same(a: &PluginConfig, b: &PluginConfig) -> bool {
    a.enabled == b.enabled && a.settings == b.settings
}

/// Reads a file of the plugin's folder, and not one that a link in it leads to.
fn read(folder: &Path, name: &str) -> Result<String, String> {
    let file = folder.join(name);
    let problem = |error: std::io::Error| format!("could not read {}: {error}", file.display());
    let info = std::fs::symlink_metadata(&file).map_err(problem)?;
    if !info.is_file() || info.len() > LARGEST as u64 {
        return Err(format!(
            "{} is no file, or larger than 1 MB",
            file.display()
        ));
    }
    std::fs::read_to_string(&file).map_err(problem)
}

pub fn read_manifest(folder: &Path) -> Result<Manifest, String> {
    let name = folder.file_name().unwrap_or_default().to_string_lossy();
    Manifest::parse(&read(folder, "manifest.toml")?, &name)
}

/// Whether a script that has not run may define settings. It is only searched.
fn may_define(folder: &Path, manifest: &Manifest) -> bool {
    read(folder, &manifest.entry).is_ok_and(|source| source.contains("defineSettings"))
}

/// As JSON, or `None` if it is too large to hand to a script.
fn small_json(value: &impl serde::Serialize) -> Option<String> {
    struct Short(Vec<u8>);
    impl std::io::Write for Short {
        fn write(&mut self, part: &[u8]) -> std::io::Result<usize> {
            if self.0.len() + part.len() > LARGEST {
                return Err(std::io::ErrorKind::FileTooLarge.into());
            }
            self.0.extend_from_slice(part);
            Ok(part.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut out = Short(Vec::new());
    serde_json::to_writer(&mut out, value).ok()?;
    String::from_utf8(out.0).ok()
}

impl UserPlugin {
    pub fn new(
        folder: PathBuf,
        places: Places,
        shared: Shared,
        manifest: Manifest,
        config: PluginConfig,
        allow_unsafe_plugins: bool,
    ) -> Self {
        let is_unsafe = manifest.is_unsafe;
        let manifest_entry = manifest.entry.clone();
        let settings = manifest.settings.clone();
        let may_define = may_define(&folder, &manifest);
        Self {
            id: crate::manifest::forever(&manifest.id),
            folder,
            places,
            shared,
            registered: Arc::new(manifest),
            context: OnceLock::new(),
            running: RwLock::new(None),
            state: Mutex::new(State {
                config,
                held: false,
                retired: false,
                allow_unsafe_plugins,
                is_unsafe,
                entry: manifest_entry,
                stamp: Stamp::default(),
                status: Status::Off,
                settings,
                may_define,
                values: Map::new(),
            }),
        }
    }

    pub fn id(&self) -> &'static str {
        self.id
    }

    pub fn manifest(&self) -> &Arc<Manifest> {
        &self.registered
    }

    /// On, but the proxy has not come to it.
    pub fn is_starting(&self) -> bool {
        let state = self.state();
        state.is_on() && !self.is_held() && state.status == Status::Off
    }

    pub fn is_unsafe(&self) -> bool {
        self.state().is_unsafe
    }

    /// Its settings with their values, and whether its script may define more once it runs.
    pub fn settings(&self) -> (Vec<SettingInfo>, bool) {
        let state = self.state();
        let info = |(key, setting): (&str, &Setting)| {
            let value = || value_of(key, setting, &state.config.settings).ok();
            SettingInfo {
                key: key.to_owned(),
                setting: setting.clone(),
                // One that runs keeps its old values if one of the new ones is wrong.
                value: (state.values.get(key).cloned())
                    .or_else(value)
                    .unwrap_or_else(|| setting.default.clone()),
            }
        };
        (state.settings.iter().map(info).collect(), state.may_define)
    }

    fn is_held(&self) -> bool {
        self.shared.held.load(Ordering::Relaxed)
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|broken| broken.into_inner())
    }

    fn running(&self) -> Option<Arc<Running>> {
        self.running
            .read()
            .unwrap_or_else(|broken| broken.into_inner())
            .clone()
    }

    fn replace(&self, new: Option<Arc<Running>>) {
        let mut running = self
            .running
            .write()
            .unwrap_or_else(|broken| broken.into_inner());
        let old = std::mem::replace(&mut *running, new);
        drop(running);
        if let Some(old) = old {
            old.engine.stop();
        }
    }

    pub fn status(&self) -> Status {
        if self
            .running()
            .is_some_and(|running| running.engine.is_off())
        {
            return Status::Failed("it made too many mistakes".to_owned());
        }
        self.state().status.clone()
    }

    /// Of the script that runs.
    pub fn mistakes(&self) -> u32 {
        self.running()
            .map_or(0, |running| running.engine.mistakes())
    }

    pub fn stop(&self) {
        let mut state = self.state();
        self.replace(None);
        state.status = Status::Off;
    }

    /// Stops it for good.
    pub fn retire(&self) {
        self.state().retired = true;
        self.stop();
    }

    /// Loads the files again, whether they changed or not.
    pub fn reload(&self) {
        self.load(&mut self.state());
    }

    /// Takes over new settings and changed files.
    pub fn refresh(&self, config: &PluginConfig, allow_unsafe_plugins: bool) {
        let mut state = self.state();
        let approval = |state: &State| Approval::of(&state.config, state.allow_unsafe_plugins);
        let before = approval(&state);
        let changed = !same(&state.config, config);
        let was_on = state.is_on();
        state.config = config.clone();
        state.held = self.is_held();
        let mut switched = was_on != state.is_on();
        state.allow_unsafe_plugins = allow_unsafe_plugins;
        if self.context.get().is_none() {
            // The proxy has not started yet, and will read the files then.
            return;
        }
        // Taken away, it ends a plugin that runs. Others don't notice.
        switched |= state.is_unsafe && before != approval(&state);
        if !state.is_on() {
            if switched {
                self.load(&mut state);
            }
            self.look(&mut state);
            return;
        }
        let entry = read_manifest(&self.folder).map_or(self.registered.entry.clone(), |m| m.entry);
        if switched || state.stamp != stamp(&self.folder, &entry) {
            tracing::info!(plugin = self.id, "loading the plugin again");
            self.load(&mut state);
        } else if changed {
            self.change_settings(&mut state);
        }
    }

    /// Reads the settings of a plugin that is off, without running it.
    fn look(&self, state: &mut State) {
        let now = stamp(&self.folder, &state.entry);
        if state.stamp == now {
            return;
        }
        state.stamp = now;
        if let Ok(manifest) = read_manifest(&self.folder) {
            state.stamp = stamp(&self.folder, &manifest.entry);
            state.may_define = may_define(&self.folder, &manifest);
            state.is_unsafe = manifest.is_unsafe;
            state.settings = manifest.settings;
            state.entry = manifest.entry;
        }
    }

    fn change_settings(&self, state: &mut State) {
        let running = self.running().filter(|running| !running.engine.is_off());
        let (Some(running), Status::Running) = (running, &state.status) else {
            // It may have failed because of its settings.
            return self.load(state);
        };
        match state.settings.values(&state.config.settings) {
            Ok(values) => {
                state.values = values.clone();
                running.engine.settings(Value::Object(values).to_string());
            }
            Err(error) => {
                tracing::warn!(plugin = self.id, "the settings stay as they were: {error}");
            }
        }
    }

    fn load(&self, state: &mut State) {
        self.replace(None);
        state.values.clear();
        state.held = self.is_held();
        if !state.is_on() {
            state.status = Status::Off;
            return;
        }
        state.status = match self.try_load(state) {
            Ok(running) => {
                self.replace(Some(Arc::new(running)));
                Status::Running
            }
            Err(status) => {
                match &status {
                    Status::Blocked(why) => {
                        tracing::warn!(plugin = self.id, "UNSAFE PLUGIN BLOCKED: it {why}");
                    }
                    Status::Failed(error) => {
                        tracing::error!(plugin = self.id, "the plugin is off: {error}");
                    }
                    Status::Off | Status::Running => {}
                }
                status
            }
        };
    }

    /// An error is the status the plugin has instead.
    fn try_load(&self, state: &mut State) -> Result<Running, Status> {
        let Some((injector, tokio)) = self.context.get() else {
            return Err("the proxy has not started".to_owned().into());
        };
        // Taken before reading, so that a change meanwhile is noticed the next time.
        state.stamp = stamp(&self.folder, &self.registered.entry);
        let manifest = read_manifest(&self.folder)?;
        state.stamp = stamp(&self.folder, &manifest.entry);
        state.is_unsafe = manifest.is_unsafe;
        state.settings = manifest.settings.clone();
        state.may_define = may_define(&self.folder, &manifest);
        state.entry.clone_from(&manifest.entry);
        // Asked of the manifest that is about to run: it may have changed since it was approved.
        if manifest.is_unsafe
            && let Some(why) =
                Approval::of(&state.config, state.allow_unsafe_plugins).missing(self.id)
        {
            return Err(Status::Blocked(why));
        }
        let source = read(&self.folder, &manifest.entry)?;
        let added = |what| manifest.may(what) != self.registered.may(what);
        let from_login = [
            Permission::CurrentUser,
            Permission::Names,
            Permission::Voice,
            Permission::Presence,
        ];
        if manifest.interests != self.registered.interests || from_login.into_iter().any(added) {
            tracing::warn!(
                plugin = self.id,
                "the manifest asks for other requests or events: choose Reload Plugins in pawcord's settings for the new ones"
            );
        }
        let fetcher = if manifest.allowed_hosts.is_empty() {
            None
        } else {
            Some(self.fetcher()?)
        };
        let host = Host {
            id: self.id,
            home: self.places.home.clone(),
            injector: injector.clone(),
            user: self.shared.user.clone(),
            names: self.shared.names.clone(),
            states: self.shared.states.clone(),
            commands: Claims::new(self.shared.commands.clone(), self.id),
            fetcher,
            tokio: tokio.clone(),
        };
        let declared = Declared::new(manifest.settings.clone(), state.config.settings.clone());
        let declared = Arc::new(Mutex::new(declared));
        let storage = Storage::open(self.places.storage.clone())?;
        let engine = Engine::start(host, &manifest, source, declared.clone(), storage);
        // Also those of a script that failed: a wrong value may be why.
        state.settings = lock(&declared).settings.clone();
        state.may_define &= state.settings == manifest.settings && engine.is_err();
        let engine = engine?;
        state.values = state.settings.values(&state.config.settings)?;
        tracing::info!(
            plugin = self.id,
            version = manifest.version,
            permissions = ?manifest.permissions,
            hosts = manifest.allowed_hosts.join(", "),
            "user plugin runs"
        );
        if manifest.is_unsafe {
            tracing::warn!(
                plugin = self.id,
                hosts = manifest.allowed_hosts.join(", "),
                "UNSAFE PLUGIN RUNS: it can see and change logins, tokens and cookies in what it asks for"
            );
        }
        Ok(Running {
            engine,
            interests: manifest.interests(),
            is_unsafe: manifest.is_unsafe,
        })
    }

    fn fetcher(&self) -> Result<Fetcher, String> {
        let shared = &self.shared.fetcher;
        if let Some(fetcher) = shared.get() {
            return Ok(fetcher.clone());
        }
        let new = Fetcher::system().map_err(|error| error.to_string())?;
        Ok(shared.get_or_init(|| new).clone())
    }
}

/// What a hook returned.
#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "lowercase")]
enum Action {
    Allow,
    Drop,
    Modify {
        #[serde(default)]
        changes: Value,
    },
    Respond {
        status: u16,
        body: Value,
        headers: BTreeMap<String, String>,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RequestChanges {
    json: Option<Value>,
    query: Option<String>,
    headers: Option<BTreeMap<String, Option<String>>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResponseChanges {
    body: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EventChanges {
    name: Option<String>,
    data: Option<Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OpChanges {
    data: Value,
}

fn action(json: &str) -> Result<Action, String> {
    serde_json::from_str(json)
        .map_err(|_| "a hook has to return allow(), modify(...), respond(...) or drop()".to_owned())
}

fn changes<T: DeserializeOwned>(changes: Value) -> Result<T, String> {
    serde_json::from_value(changes).map_err(|error| format!("modify: {error}"))
}

/// Puts the secrets and the exact numbers back into what the plugin made of `before`.
fn finish(before: &Value, mut after: Value, taken: Taken) -> Result<Value, String> {
    secrets::restore(&mut after, taken)?;
    secrets::keep_numbers(before, &mut after);
    Ok(after)
}

fn respond(
    status: u16,
    body: Value,
    headers: BTreeMap<String, String>,
) -> Result<HttpAction, String> {
    let status = StatusCode::from_u16(status)
        .ok()
        .filter(|status| (200..600).contains(&status.as_u16()))
        .ok_or("respond: the status has to be from 200 to 599")?;
    let mut response = match body {
        Value::Null => empty_response(status),
        Value::String(text) => {
            let mut response = empty_response(status);
            *response.body_mut() = Bytes::from(text);
            let kind = HeaderValue::from_static("text/plain; charset=utf-8");
            response.headers_mut().insert(header::CONTENT_TYPE, kind);
            response
        }
        body => json_response(status, &body),
    };
    const MAY_SET: [HeaderName; 3] = [
        header::CONTENT_TYPE,
        header::CACHE_CONTROL,
        header::RETRY_AFTER,
    ];
    for (name, value) in headers {
        let key = HeaderName::try_from(&name)
            .ok()
            .filter(|key| MAY_SET.contains(key));
        let (Some(key), Ok(value)) = (key, HeaderValue::try_from(value)) else {
            return Err(format!("respond: the header {name} can't be set"));
        };
        response.headers_mut().insert(key, value);
    }
    Ok(HttpAction::RespondLocally(response))
}

/// Applied to a copy, so that a wrong one changes nothing.
fn with_headers(
    headers: &HeaderMap,
    changes: BTreeMap<String, Option<String>>,
    is_unsafe: bool,
) -> Result<HeaderMap, String> {
    let mut headers = headers.clone();
    for (name, value) in changes {
        let refused = || format!("modify: the header {name} can't be changed");
        let key = HeaderName::try_from(&name)
            .ok()
            .filter(|key| is_unsafe || secrets::is_open_header(key))
            .ok_or_else(refused)?;
        match value {
            Some(value) => {
                headers.insert(key, HeaderValue::try_from(value).map_err(|_| refused())?);
            }
            None => drop(headers.remove(key)),
        }
    }
    Ok(headers)
}

fn is_json(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|kind| kind.starts_with("application/json"))
}

fn open_request(request: &ApiRequest, json: &Value, is_unsafe: bool) -> Value {
    if is_unsafe {
        return json!({
            "method": request.method.as_str(),
            "host": request.host,
            "path": request.path,
            "query": request.query,
            "headers": secrets::all_headers(&request.headers),
            "json": json,
        });
    }
    // With a secret in it, there is no query for the plugin at all.
    let query = request
        .query
        .as_deref()
        .filter(|query| !secrets::has_secret_query(query));
    json!({
        "method": request.method.as_str(),
        "host": request.host,
        "path": secrets::open_path(&request.path),
        "query": query,
        "headers": secrets::open_headers(&request.headers),
        "json": json,
    })
}

fn change_request(
    request: &mut ApiRequest,
    before: Option<&Value>,
    taken: Taken,
    wanted: Value,
    is_unsafe: bool,
) -> Result<HttpAction, String> {
    let wanted: RequestChanges = changes(wanted)?;
    let headers = with_headers(
        &request.headers,
        wanted.headers.unwrap_or_default(),
        is_unsafe,
    )?;
    let query = match wanted.query {
        None => request.query.clone(),
        Some(_)
            if !is_unsafe
                && request
                    .query
                    .as_deref()
                    .is_some_and(secrets::has_secret_query) =>
        {
            return Err("modify: this query can't be changed".to_owned());
        }
        Some(query) if query.is_empty() => None,
        Some(query) => {
            let valid = format!("/?{query}").parse::<Uri>();
            if valid.is_err() || query.contains('#') {
                return Err("modify: the query is not valid, use encodeURIComponent".to_owned());
            }
            Some(query)
        }
    };
    let body = match (wanted.json, before) {
        (None, _) => None,
        (Some(_), None) => return Err("modify: this request has no JSON".to_owned()),
        (Some(json), Some(before)) => Some(finish(before, json, taken)?.to_string()),
    };
    if let Some(body) = body {
        request.body = Bytes::from(body);
    }
    request.headers = headers;
    request.query = query;
    Ok(HttpAction::Modify)
}

fn change_event(
    event: &mut DispatchEvent,
    taken: Taken,
    wanted: Value,
    is_unsafe: bool,
) -> Result<(), String> {
    let wanted: EventChanges = changes(wanted)?;
    if let Some(name) = &wanted.name
        && (name.is_empty() || !is_unsafe && secrets::is_session_event(name))
    {
        return Err(format!("modify: an event can't become {name:?}"));
    }
    if let Some(data) = wanted.data {
        event.data = finish(&event.data, data, taken)?;
    }
    if let Some(name) = wanted.name {
        event.name = name;
    }
    Ok(())
}

const NO_RESPONSE: &str = "respond() is only for requests and responses";

#[async_trait]
impl Plugin for UserPlugin {
    fn name(&self) -> &'static str {
        self.id
    }

    fn interests(&self) -> Interests {
        let mut interests = self.registered.interests();
        if self.registered.may(Permission::CurrentUser) {
            interests.events.push(READY);
        }
        interests
    }

    /// Never an error: a plugin that fails now may work once its files are corrected.
    async fn start(&self, context: PluginContext) -> Result<(), PluginError> {
        let _ = self
            .context
            .set((context.injector, tokio::runtime::Handle::current()));
        // Waits for the script, but only as long as a start may take.
        self.reload();
        Ok(())
    }

    async fn on_request(&self, request: &mut ApiRequest) -> HttpAction {
        const HOOK: &str = "onRequest";
        let Some(running) = self.running() else {
            return HttpAction::Allow;
        };
        if !running.wants(&running.interests.requests, &request.method, &request.path) {
            return HttpAction::Allow;
        }
        let body = (is_json(&request.headers) && request.body.len() <= LARGEST)
            .then(|| serde_json::from_slice::<Value>(&request.body).ok())
            .flatten();
        let mut seen = body.clone().unwrap_or_default();
        let taken = running.redact(&mut seen);
        // What goes wrong is no reason to show everyone a command that was meant for this PC.
        let is_command = commands::is_message(&request.method, &request.path)
            && running.engine.has_command(&seen);
        let otherwise = if is_command {
            HttpAction::Drop
        } else {
            HttpAction::Allow
        };
        let Some(args) = small_json(&[open_request(request, &seen, running.is_unsafe)]) else {
            return otherwise;
        };
        let Some(result) = running.engine.call(HOOK, args).await else {
            return otherwise;
        };
        let result = action(&result).and_then(|action| match action {
            Action::Allow => Ok(HttpAction::Allow),
            Action::Drop => Ok(HttpAction::Drop),
            Action::Modify { changes } => {
                change_request(request, body.as_ref(), taken, changes, running.is_unsafe)
            }
            Action::Respond {
                status,
                body,
                headers,
            } => respond(status, body, headers),
        });
        running.engine.settle(HOOK, result).unwrap_or(otherwise)
    }

    async fn on_response(&self, request: &ApiRequest, body: &mut Value) -> HttpAction {
        const HOOK: &str = "onResponse";
        let Some(running) = self.running() else {
            return HttpAction::Allow;
        };
        if !running.wants(&running.interests.responses, &request.method, &request.path) {
            return HttpAction::Allow;
        }
        let mut seen = body.clone();
        let taken = running.redact(&mut seen);
        let open = open_request(request, &Value::Null, running.is_unsafe);
        let Some(args) = small_json(&[open, seen]) else {
            tracing::debug!(plugin = self.id, "a response was too large for the plugin");
            return HttpAction::Allow;
        };
        let Some(result) = running.engine.call(HOOK, args).await else {
            return HttpAction::Allow;
        };
        let result = action(&result).and_then(|action| match action {
            Action::Allow => Ok(HttpAction::Allow),
            Action::Drop => Ok(HttpAction::Drop),
            Action::Modify { changes: wanted } => {
                let wanted: ResponseChanges = changes(wanted)?;
                *body = finish(body, wanted.body, taken)?;
                Ok(HttpAction::Modify)
            }
            Action::Respond {
                status,
                body,
                headers,
            } => respond(status, body, headers),
        });
        running
            .engine
            .settle(HOOK, result)
            .unwrap_or(HttpAction::Allow)
    }

    fn on_dispatch(&self, event: &mut DispatchEvent) -> GatewayAction {
        const HOOK: &str = "onDispatch";
        if event.name == READY {
            let id = event.data["user"]["id"].as_str().map(str::to_owned);
            *self
                .shared
                .user
                .lock()
                .unwrap_or_else(|broken| broken.into_inner()) = id;
            // Goes on: only a manifest with unsafe access can have it among its interests.
        }
        let Some(running) = self.running() else {
            return GatewayAction::Allow;
        };
        if !running.interests.events.contains(&event.name.as_str()) {
            return GatewayAction::Allow;
        }
        let mut seen = event.data.clone();
        let taken = running.redact(&mut seen);
        let Some(args) = small_json(&[json!({ "name": event.name, "data": seen })]) else {
            // READY of an account with many servers often is, and its absence would be a riddle.
            if secrets::is_session_event(&event.name) {
                tracing::warn!(
                    plugin = self.id,
                    event = event.name,
                    "over 1 MB, too large for the plugin"
                );
            }
            return GatewayAction::Allow;
        };
        let Some(result) = running.engine.call_now(HOOK, args) else {
            return GatewayAction::Allow;
        };
        let result = action(&result).and_then(|action| match action {
            Action::Allow => Ok(GatewayAction::Allow),
            Action::Drop => Ok(GatewayAction::Drop),
            Action::Modify { changes } => change_event(event, taken, changes, running.is_unsafe)
                .map(|()| GatewayAction::Modify),
            Action::Respond { .. } => Err(NO_RESPONSE.to_owned()),
        });
        running
            .engine
            .settle(HOOK, result)
            .unwrap_or(GatewayAction::Allow)
    }

    fn on_client_op(&self, op: &mut ClientOp) -> GatewayAction {
        const HOOK: &str = "onClientOp";
        let Some(running) = self.running() else {
            return GatewayAction::Allow;
        };
        if !running.interests.client_ops.contains(&op.op) {
            return GatewayAction::Allow;
        }
        let mut seen = op.data.clone();
        let taken = running.redact(&mut seen);
        let args = small_json(&[json!({ "op": op.op, "data": seen })]);
        let Some(result) = args.and_then(|args| running.engine.call_now(HOOK, args)) else {
            return GatewayAction::Allow;
        };
        let result = action(&result).and_then(|action| match action {
            Action::Allow => Ok(GatewayAction::Allow),
            Action::Drop => Ok(GatewayAction::Drop),
            Action::Modify { changes: wanted } => {
                let wanted: OpChanges = changes(wanted)?;
                op.data = finish(&op.data, wanted.data, taken)?;
                Ok(GatewayAction::Modify)
            }
            Action::Respond { .. } => Err(NO_RESPONSE.to_owned()),
        });
        running
            .engine
            .settle(HOOK, result)
            .unwrap_or(GatewayAction::Allow)
    }
}
