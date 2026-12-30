//! Plugins that users write themselves, in JavaScript, in `plugins\<id>` of pawcord's folder.
//!
//! A plugin sees what its manifest asks for, without anything that could log in as the user. It has no
//! files, no programs and no network but the hosts in its manifest. See `docs/writing-plugins.md`.
//!
//! One with `unsafe = true` in its manifest sees everything of what it asks for, and runs only if the user
//! has allowed that in two places of `config.toml`: see [`Approval`].
#![forbid(unsafe_code)]

mod commands;
mod engine;
pub mod fetch;
mod log_text;
pub mod manifest;
mod names;
mod plugin;
pub mod replay;
mod secrets;
pub mod settings;
mod states;
mod storage;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock, RwLock};
use std::time::Duration;

use pawcord_plugin_api::folders::DATA;
use pawcord_plugin_api::page::{ALLOW_UNSAFE_PLUGINS, GENERAL, SettingInfo, USER_PLUGINS};
use pawcord_plugin_api::{Plugin, PluginConfig};

use fetch::Fetcher;
pub use log_text::plain;
use manifest::{Manifest, Permission};
use names::Names;
pub use plugin::{Approval, Status};
use plugin::{Places, Shared, UserPlugin};
use states::States;

/// The `tracing` target of what scripts write themselves, with the field `plugin`. The text may have colours,
/// see [`plain`]. Below `pawcord`, so that a filter for all of pawcord has it too.
pub const LOG_TARGET: &str = "pawcord::plugin";
/// Of a script, and of each value that goes in or out of one, in bytes of JSON.
const LARGEST: usize = 1 << 20;
/// How often files and settings are looked at.
const PAUSE: Duration = Duration::from_millis(500);
/// The table in `config.toml`.
const TABLE: &str = USER_PLUGINS;
const TYPES: &str = include_str!("../../../types/pawcord.d.ts");

type PluginConfigs = BTreeMap<String, PluginConfig>;
type SharedFetcher = Arc<OnceLock<Fetcher>>;

/// The user's plugins. Dropping it stops them.
pub struct UserPlugins {
    /// pawcord's folder.
    data: PathBuf,
    /// The folder of the only plugin, see [`load_one`].
    only: Option<PathBuf>,
    shared: Shared,
    /// Replaced as a whole by [`Self::reload_all`].
    loaded: Arc<RwLock<Arc<Loaded>>>,
}

#[derive(Default)]
struct Loaded {
    plugins: Vec<Arc<UserPlugin>>,
    /// The folder of each that was left out, and why.
    broken: Vec<(String, String)>,
}

impl Loaded {
    /// Whether a plugin may ask for this. Nothing is kept for them before.
    fn wants(&self, permission: Permission) -> bool {
        let mut plugins = self.plugins.iter();
        plugins.any(|plugin| plugin.manifest().may(permission))
    }

    fn find(&self, id: &str) -> Option<&Arc<UserPlugin>> {
        self.plugins.iter().find(|plugin| plugin.id() == id)
    }
}

/// What [`UserPlugins::reload_all`] has found.
pub struct Reloaded {
    /// For the proxy, in the place of all that it had from here.
    pub plugins: Vec<Arc<dyn Plugin>>,
    /// The names of those that were not there before.
    pub new: Vec<String>,
    /// How many there are, and how many were left out.
    pub all: usize,
    pub broken: usize,
    /// Whether one of them asks for the user's id, names, voice or presence, which come with the next login only.
    pub needs_login: bool,
}

/// Finds the plugins in `plugins` below `data`. One with a wrong manifest is left out with a message in
/// the log. No script runs before the proxy starts. `allow_unsafe_plugins` is the switch for all of them in
/// `config.toml`.
pub fn load(data: &Path, configs: &PluginConfigs, allow_unsafe_plugins: bool) -> UserPlugins {
    let folder = data.join("plugins");
    // For the editor of whoever writes a plugin.
    let types = folder.join("pawcord.d.ts");
    if std::fs::read_to_string(&types).ok().as_deref() != Some(TYPES) {
        let written = std::fs::create_dir_all(&folder).and_then(|()| std::fs::write(&types, TYPES));
        if let Err(error) = written {
            tracing::warn!(%error, "could not write {}", types.display());
        }
    }
    UserPlugins::new(data, None, configs, allow_unsafe_plugins)
}

/// Only the plugin in this folder, wherever it is. `data` is for its storage, its toasts and `config.toml`.
pub fn load_one(
    folder: &Path,
    data: &Path,
    configs: &PluginConfigs,
    allow_unsafe_plugins: bool,
) -> UserPlugins {
    UserPlugins::new(data, Some(folder), configs, allow_unsafe_plugins)
}

fn folders(data: &Path) -> Vec<PathBuf> {
    let mut folders: Vec<PathBuf> = std::fs::read_dir(data.join("plugins"))
        .into_iter()
        .flatten()
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|path| path.is_dir())
        .collect();
    folders.sort();
    folders
}

fn load_folders(
    data: &Path,
    folders: Vec<PathBuf>,
    shared: &Shared,
    configs: &PluginConfigs,
    allow_unsafe_plugins: bool,
) -> Loaded {
    let mut plugins = Vec::new();
    let mut broken = Vec::new();
    for folder in folders {
        match plugin::read_manifest(&folder) {
            Ok(manifest) => {
                let config = configs.get(&manifest.id).cloned().unwrap_or_default();
                if config.enabled != Some(true) {
                    tracing::info!(
                        plugin = manifest.id,
                        permissions = ?manifest.permissions,
                        hosts = manifest.allowed_hosts.join(", "),
                        r#unsafe = manifest.is_unsafe,
                        "user plugin is off; to turn it on, write enabled = true below [{TABLE}.{}]",
                        manifest.id
                    );
                }
                plugins.push(Arc::new(UserPlugin::new(
                    folder,
                    Places {
                        home: data.to_owned(),
                        storage: data.join(DATA).join("plugin-data").join(&manifest.id),
                    },
                    shared.clone(),
                    manifest,
                    config,
                    allow_unsafe_plugins,
                )));
            }
            Err(error) => {
                tracing::error!(folder = %folder.display(), "left out a user plugin: {error}");
                let name = folder.file_name().unwrap_or_default();
                broken.push((name.to_string_lossy().into_owned(), error));
            }
        }
    }
    for id in configs.keys() {
        if !plugins.iter().any(|plugin| plugin.id() == id) {
            tracing::warn!("the settings have a user plugin {id}, but there is none that works");
        }
    }
    Loaded { plugins, broken }
}

impl UserPlugins {
    fn new(
        data: &Path,
        only: Option<&Path>,
        configs: &PluginConfigs,
        allow_unsafe_plugins: bool,
    ) -> Self {
        let new = Self {
            data: data.to_owned(),
            only: only.map(Into::into),
            shared: Shared::default(),
            loaded: Arc::default(),
        };
        new.replace(new.read(configs, allow_unsafe_plugins));
        new
    }

    /// The plugins that are there now, not started yet.
    fn read(&self, configs: &PluginConfigs, allow_unsafe_plugins: bool) -> Loaded {
        let folders = match &self.only {
            Some(folder) => vec![folder.clone()],
            None => folders(&self.data),
        };
        load_folders(
            &self.data,
            folders,
            &self.shared,
            configs,
            allow_unsafe_plugins,
        )
    }

    fn loaded(&self) -> Arc<Loaded> {
        current(&self.loaded)
    }

    fn replace(&self, new: Loaded) {
        let mut loaded = self
            .loaded
            .write()
            .unwrap_or_else(|broken| broken.into_inner());
        *loaded = Arc::new(new);
    }

    fn config(&self) -> PathBuf {
        self.data.join("config.toml")
    }

    /// Adds them behind the built-in ones, and from now on follows changes of the files and settings.
    pub fn join(&self, mut others: Vec<Arc<dyn Plugin>>) -> Vec<Arc<dyn Plugin>> {
        others.extend(self.for_proxy());
        let (loaded, config) = (Arc::downgrade(&self.loaded), self.config());
        std::thread::spawn(move || {
            let mut last = None;
            loop {
                std::thread::sleep(PAUSE);
                let Some(loaded) = loaded.upgrade() else {
                    return;
                };
                follow(&current(&loaded).plugins, &config, &mut last);
            }
        });
        others
    }

    fn for_proxy(&self) -> Vec<Arc<dyn Plugin>> {
        let loaded = self.loaded();
        let mut all: Vec<Arc<dyn Plugin>> = Vec::new();
        // First, so that the others find what is new in an event they are called for.
        if loaded.wants(Permission::Names) {
            all.push(Arc::new(Names::keeper(self.shared.names.clone())));
        }
        states::lock(&self.shared.states).want(
            loaded.wants(Permission::Voice),
            loaded.wants(Permission::Presence),
        );
        if let Some(keeper) = States::keeper(&self.shared.states) {
            all.push(Arc::new(keeper));
        }
        all.extend(loaded.plugins.iter().map(|plugin| plugin.clone() as _));
        all
    }

    /// Stops all plugins and looks at the folder anew, so that it also finds new ones, and what has changed in the
    /// manifests. The proxy has to start what this returns. Waits for scripts that stop. If `config.toml` can't be
    /// read, nothing happens.
    pub fn reload_all(&self) -> Result<Reloaded, String> {
        let (configs, allow_unsafe_plugins) = read_configs(&self.config())?;
        let old = self.loaded();
        for plugin in &old.plugins {
            plugin.retire();
        }
        let new = self.read(&configs, allow_unsafe_plugins);
        let knows_user = self
            .shared
            .user
            .lock()
            .unwrap_or_else(|broken| broken.into_inner())
            .is_some();
        let mut from_login =
            [Permission::Names, Permission::Voice, Permission::Presence].into_iter();
        let found = Reloaded {
            plugins: Vec::new(),
            new: (new.plugins.iter())
                .filter(|plugin| old.find(plugin.id()).is_none())
                .map(|plugin| plugin.manifest().name.clone())
                .collect(),
            all: new.plugins.len(),
            broken: new.broken.len(),
            needs_login: from_login.any(|what| new.wants(what) && !old.wants(what))
                || (!knows_user && new.wants(Permission::CurrentUser)),
        };
        self.replace(new);
        Ok(Reloaded {
            plugins: self.for_proxy(),
            ..found
        })
    }

    /// While this is `true`, none of them runs, whatever `config.toml` says. Those that run are stopped soon.
    pub fn hold(&self, held: bool) {
        self.shared.held.store(held, Ordering::Relaxed);
    }

    /// Id, manifest and status of each, for a settings page.
    pub fn list(&self) -> impl Iterator<Item = (&'static str, Arc<Manifest>, Status)> {
        let plugins = self.loaded().plugins.clone();
        plugins
            .into_iter()
            .map(|plugin| (plugin.id(), plugin.manifest().clone(), plugin.status()))
    }

    /// How often the script that runs has failed or taken too long.
    pub fn mistakes(&self, id: &str) -> u32 {
        let loaded = self.loaded();
        loaded.find(id).map_or(0, |plugin| plugin.mistakes())
    }

    /// The settings of a plugin, and whether its script may define more once it runs.
    pub fn settings(&self, id: &str) -> (Vec<SettingInfo>, bool) {
        let loaded = self.loaded();
        let found = loaded.find(id);
        found.map(|plugin| plugin.settings()).unwrap_or_default()
    }

    /// Whether some that are on have not been started yet.
    pub fn starting(&self) -> bool {
        let loaded = self.loaded();
        loaded.plugins.iter().any(|plugin| plugin.is_starting())
    }

    /// Whether the plugin asks for unsafe access, as of its files that were read last.
    pub fn is_unsafe(&self, id: &str) -> bool {
        let loaded = self.loaded();
        loaded.find(id).is_some_and(|plugin| plugin.is_unsafe())
    }

    /// The folder of each that was left out, and why.
    pub fn broken(&self) -> Vec<(String, String)> {
        self.loaded().broken.clone()
    }

    /// Loads one again from its files. Returns whether there is one.
    pub fn reload(&self, id: &str) -> bool {
        let loaded = self.loaded();
        let found = loaded.find(id);
        found.inspect(|plugin| plugin.reload()).is_some()
    }

    /// For tests: how `http.fetch` reaches its hosts. Works only before the first use.
    pub fn fetch_with(&self, fetcher: Fetcher) {
        let _ = self.shared.fetcher.set(fetcher);
    }
}

impl Drop for UserPlugins {
    fn drop(&mut self) {
        for plugin in &self.loaded().plugins {
            plugin.stop();
        }
    }
}

fn current(loaded: &RwLock<Arc<Loaded>>) -> Arc<Loaded> {
    loaded
        .read()
        .unwrap_or_else(|broken| broken.into_inner())
        .clone()
}

/// While `config.toml` can't be read, the last settings stay.
fn follow(plugins: &[Arc<UserPlugin>], config: &Path, last: &mut Option<(PluginConfigs, bool)>) {
    match read_configs(config) {
        Ok(read) => *last = Some(read),
        Err(error) => tracing::debug!("the user plugins' settings stay as they were: {error}"),
    }
    let Some((configs, allow_unsafe_plugins)) = last else {
        return;
    };
    let none = PluginConfig::default();
    for plugin in plugins {
        let config = configs.get(plugin.id()).unwrap_or(&none);
        plugin.refresh(config, *allow_unsafe_plugins);
    }
}

/// Each plugin's own, and whether unsafe ones may run at all.
fn read_configs(file: &Path) -> Result<(PluginConfigs, bool), String> {
    let text = std::fs::read_to_string(file).map_err(|error| error.to_string())?;
    let mut all: toml::Table = toml::from_str(&text).map_err(|error| error.to_string())?;
    let allow_unsafe_plugins = all
        .get(GENERAL)
        .and_then(|general| general.get(ALLOW_UNSAFE_PLUGINS)?.as_bool())
        == Some(true);
    let configs = all
        .remove(TABLE)
        .map_or(Ok(PluginConfigs::new()), |table| table.try_into())
        .map_err(|error| error.to_string())?;
    Ok((configs, allow_unsafe_plugins))
}
