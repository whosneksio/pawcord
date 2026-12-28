//! Plugins that users write themselves, in JavaScript, in `plugins\<id>` of pawcord's folder.
//!
//! A plugin sees what its manifest asks for, without anything that could log in as the user. It has no
//! files, no programs and no network but the hosts in its manifest. See `docs/writing-plugins.md`.
//!
//! One with `unsafe = true` in its manifest sees everything of what it asks for, and runs only if the user
//! has allowed that in two places of `config.toml`: see [`Approval`].
#![forbid(unsafe_code)]

mod engine;
pub mod fetch;
mod log_text;
pub mod manifest;
mod names;
mod plugin;
pub mod replay;
mod secrets;
pub mod settings;
mod storage;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use pawcord_plugin_api::page::{ALLOW_UNSAFE_PLUGINS, GENERAL, SettingInfo, USER_PLUGINS};
use pawcord_plugin_api::{Plugin, PluginConfig};

use fetch::Fetcher;
pub use log_text::plain;
use manifest::Permission;
use names::{Names, SharedNames};
pub use plugin::{Approval, Status};
use plugin::{Places, Shared, UserPlugin};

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
    plugins: Arc<Vec<Arc<UserPlugin>>>,
    fetcher: SharedFetcher,
    names: SharedNames,
    config: PathBuf,
    held: Arc<AtomicBool>,
    broken: Vec<(String, String)>,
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
    let mut folders: Vec<PathBuf> = std::fs::read_dir(&folder)
        .into_iter()
        .flatten()
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|path| path.is_dir())
        .collect();
    folders.sort();
    load_folders(data, folders, configs, allow_unsafe_plugins)
}

/// Only the plugin in this folder, wherever it is. `data` is for its storage, its toasts and `config.toml`.
pub fn load_one(
    folder: &Path,
    data: &Path,
    configs: &PluginConfigs,
    allow_unsafe_plugins: bool,
) -> UserPlugins {
    load_folders(data, vec![folder.to_owned()], configs, allow_unsafe_plugins)
}

fn load_folders(
    data: &Path,
    folders: Vec<PathBuf>,
    configs: &PluginConfigs,
    allow_unsafe_plugins: bool,
) -> UserPlugins {
    let fetcher = SharedFetcher::default();
    let names = SharedNames::default();
    let held = Arc::new(AtomicBool::new(false));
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
                        storage: data.join("plugin-data").join(&manifest.id),
                    },
                    Shared {
                        fetcher: fetcher.clone(),
                        names: names.clone(),
                        held: held.clone(),
                    },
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
    UserPlugins {
        plugins: Arc::new(plugins),
        fetcher,
        names,
        config: data.join("config.toml"),
        held,
        broken,
    }
}

impl UserPlugins {
    /// Adds them behind the built-in ones, and from now on follows changes of the files and settings.
    pub fn join(&self, mut others: Vec<Arc<dyn Plugin>>) -> Vec<Arc<dyn Plugin>> {
        // First, so that the others find what is new in an event they are called for. Nothing is kept
        // while no plugin may ask for it.
        if self
            .plugins
            .iter()
            .any(|plugin| plugin.manifest().may(Permission::Names))
        {
            others.push(Arc::new(Names::keeper(self.names.clone())));
        }
        others.extend(self.plugins.iter().map(|plugin| plugin.clone() as _));
        if !self.plugins.is_empty() {
            let (plugins, config) = (Arc::downgrade(&self.plugins), self.config.clone());
            std::thread::spawn(move || {
                let mut last = None;
                loop {
                    std::thread::sleep(PAUSE);
                    let Some(plugins) = plugins.upgrade() else {
                        return;
                    };
                    follow(&plugins, &config, &mut last);
                }
            });
        }
        others
    }

    /// While this is `true`, none of them runs, whatever `config.toml` says. Those that run are stopped soon.
    pub fn hold(&self, held: bool) {
        self.held.store(held, Ordering::Relaxed);
    }

    /// Id, manifest and status of each, for a settings page.
    pub fn list(&self) -> impl Iterator<Item = (&'static str, &manifest::Manifest, Status)> {
        self.plugins
            .iter()
            .map(|plugin| (plugin.id(), plugin.manifest(), plugin.status()))
    }

    /// How often the script that runs has failed or taken too long.
    pub fn mistakes(&self, id: &str) -> u32 {
        let found = self.plugins.iter().find(|plugin| plugin.id() == id);
        found.map_or(0, |plugin| plugin.mistakes())
    }

    /// The settings of a plugin, and whether its script may define more once it runs.
    pub fn settings(&self, id: &str) -> (Vec<SettingInfo>, bool) {
        let found = self.plugins.iter().find(|plugin| plugin.id() == id);
        found.map(|plugin| plugin.settings()).unwrap_or_default()
    }

    /// Whether some that are on have not been started yet.
    pub fn starting(&self) -> bool {
        self.plugins.iter().any(|plugin| plugin.is_starting())
    }

    /// Whether the plugin asks for unsafe access, as of its files that were read last.
    pub fn is_unsafe(&self, id: &str) -> bool {
        self.plugins
            .iter()
            .any(|plugin| plugin.id() == id && plugin.is_unsafe())
    }

    /// The folder of each that was left out, and why.
    pub fn broken(&self) -> &[(String, String)] {
        &self.broken
    }

    /// Loads one again from its files. Returns whether there is one.
    pub fn reload(&self, id: &str) -> bool {
        let found = self.plugins.iter().find(|plugin| plugin.id() == id);
        found.inspect(|plugin| plugin.reload()).is_some()
    }

    /// For tests: how `http.fetch` reaches its hosts. Works only before the first use.
    pub fn fetch_with(&self, fetcher: Fetcher) {
        let _ = self.fetcher.set(fetcher);
    }
}

impl Drop for UserPlugins {
    fn drop(&mut self) {
        for plugin in self.plugins.iter() {
            plugin.stop();
        }
    }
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
