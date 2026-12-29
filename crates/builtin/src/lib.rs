//! The plugins that come with pawcord.
#![forbid(unsafe_code)]

mod custom_rpc;
mod message_logger;
mod no_track;
mod phoenix_access;
mod silent_typing;

use std::collections::BTreeMap;
use std::io;
use std::sync::Arc;

use pawcord_plugin_api::{Plugin, PluginConfig, catalog::PLUGINS};

pub use custom_rpc::CustomRpc;
pub use message_logger::{MessageLogger, SAVED_FILE};
pub use no_track::NoTrack;
pub use phoenix_access::PhoenixAccess;
pub use silent_typing::SilentTyping;

pub type PluginConfigs = BTreeMap<String, PluginConfig>;

/// A plugin and whether it is on.
pub type Switched = (Arc<dyn Plugin>, bool);

type Build = fn(&PluginConfig, Option<&SharedVault>) -> Result<Arc<dyn Plugin>, String>;

/// Where a plugin keeps something over restarts that nobody else may read. The launcher has one, since
/// encryption is a matter of Windows.
pub trait Vault: Send + Sync {
    /// `None` if nothing was saved yet. An error if it can't be read; then it should not be overwritten.
    fn load(&self) -> io::Result<Option<Vec<u8>>>;
    /// In one step: a crash meanwhile leaves the old content.
    fn save(&self, content: &[u8]) -> io::Result<()>;
}

pub type SharedVault = Arc<dyn Vault>;

fn build<P: Plugin + serde::de::DeserializeOwned>(
    config: &PluginConfig,
    _: Option<&SharedVault>,
) -> Result<Arc<dyn Plugin>, String> {
    config
        .settings::<P>()
        .map(|plugin| Arc::new(plugin) as _)
        .map_err(|error| error.to_string())
}

fn message_logger(
    config: &PluginConfig,
    vault: Option<&SharedVault>,
) -> Result<Arc<dyn Plugin>, String> {
    let logger: MessageLogger = config.settings().map_err(|error| error.to_string())?;
    Ok(Arc::new(logger.with_vault(vault.cloned())))
}

fn custom_rpc(config: &PluginConfig, _: Option<&SharedVault>) -> Result<Arc<dyn Plugin>, String> {
    Ok(Arc::new(CustomRpc::new(config)?))
}

/// How to make each of [`PLUGINS`], in the same order.
const BUILD: [Build; PLUGINS.len()] = [
    build::<NoTrack>,
    build::<SilentTyping>,
    message_logger,
    build::<PhoenixAccess>,
    custom_rpc,
];

/// All plugins, each with whether it is on. A wrong setting or an unknown name is an error, not a silent
/// default. Without a vault, nothing is kept over restarts.
pub fn all(configs: &PluginConfigs, vault: Option<&SharedVault>) -> Result<Vec<Switched>, String> {
    if let Some(name) = configs
        .keys()
        .find(|name| !PLUGINS.iter().any(|known| known.name == *name))
    {
        let known: Vec<&str> = PLUGINS.iter().map(|known| known.name).collect();
        return Err(format!(
            "there is no plugin called {name}; known are {}",
            known.join(", ")
        ));
    }
    let default = PluginConfig::default();
    PLUGINS
        .iter()
        .zip(BUILD)
        .map(|(info, build)| {
            let config = configs.get(info.name).unwrap_or(&default);
            let plugin = build(config, vault).map_err(|error| format!("{}: {error}", info.name))?;
            Ok((plugin, config.enabled.unwrap_or(info.on)))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(text: &str) -> Result<Vec<&'static str>, String> {
        let configs: PluginConfigs = toml::from_str(text).unwrap();
        all(&configs, None).map(|plugins| {
            let on = plugins.iter().filter(|(_, on)| *on);
            on.map(|(plugin, _)| plugin.name()).collect()
        })
    }

    #[test]
    fn the_list_and_the_plugins_agree() {
        let built = all(&PluginConfigs::new(), None).unwrap();
        assert!(
            built
                .iter()
                .map(|(p, _)| p.name())
                .eq(PLUGINS.iter().map(|p| p.name))
        );
    }

    #[test]
    fn configuration() {
        assert_eq!(
            names("").unwrap(),
            ["NoTrack", "SilentTyping", "MessageLogger"]
        );
        assert_eq!(
            names("[NoTrack]\nenabled = false\n[PhoenixAccess]\nenabled = true").unwrap(),
            ["SilentTyping", "MessageLogger", "PhoenixAccess"]
        );
        assert!(
            names("[Notrack]\nenabled = false")
                .unwrap_err()
                .contains("Notrack")
        );
        assert!(
            names("[MessageLogger]\nkeep = \"many\"")
                .unwrap_err()
                .contains("MessageLogger")
        );
        assert!(
            names("[MessageLogger]\nkeeep = 5")
                .unwrap_err()
                .contains("keeep")
        );
    }
}
