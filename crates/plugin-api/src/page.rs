//! What the launcher and the pawcord pages in Phoenix's settings tell each other, through two files in
//! pawcord's folder. The switches are not here: they are lines of `config.toml`.

use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::Value;
use crate::setting::Setting;

/// [`PageState`] as JSON, written by the launcher.
pub const STATE_FILE: &str = r"state\page-state.json";
/// Lines with an [`Action`] each, added by the page and taken by the launcher.
pub const REQUESTS_FILE: &str = r"state\page-requests.txt";
/// The table with the user's own plugins in `config.toml`.
pub const USER_PLUGINS: &str = "user-plugins";
/// The table with pawcord's own options in `config.toml`.
pub const GENERAL: &str = "general";
/// The switch in [`GENERAL`] without which no user plugin gets unsafe access.
pub const ALLOW_UNSAFE_PLUGINS: &str = "allow_unsafe_plugins";

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PageState {
    pub plugins: Vec<UserPluginInfo>,
    /// Those left out because of their manifest.
    pub broken: Vec<BrokenPlugin>,
    /// Links to those of CustomRPC, see [`crate::Plugin::pictures`].
    pub pictures: [Option<String>; 2],
    /// The link to the user's picture for the head of the page, which only the proxy answers.
    pub banner: Option<String>,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct UserPluginInfo {
    pub id: String,
    pub name: String,
    pub version: String,
    pub author: String,
    pub about: String,
    /// Why it doesn't run although it is on.
    pub problem: Option<String>,
    /// Whether its manifest asks to see and change everything, logins too.
    #[serde(default, rename = "unsafe")]
    pub is_unsafe: bool,
    /// Whether `problem` is that the user has not allowed that.
    #[serde(default)]
    pub needs_unsafe_approval: bool,
    /// In the order in which they are declared.
    #[serde(default)]
    pub settings: Vec<SettingInfo>,
    /// Why there may be more settings than these.
    #[serde(default)]
    pub settings_note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SettingInfo {
    pub key: String,
    #[serde(flatten)]
    pub setting: Setting,
    /// What the plugin uses. It may differ from `config.toml` for a moment, or if the value there is wrong.
    pub value: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrokenPlugin {
    pub folder: String,
    pub problem: String,
}

/// What a button asks the launcher for. Only these words, so a line can't name a file or a program.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Restart,
    OpenConfig,
    OpenPlugins,
    OpenLogs,
    ExportConfig,
    ResetConfig,
    /// Restarts Phoenix with everything, whatever happened in earlier starts.
    ResumeNormal,
    /// Restarts Phoenix in Safe Mode.
    SafeMode,
    OpenThemes,
    /// Opens the user's own colours, see [`crate::css`].
    OpenQuickCss,
    /// Has the plugin MessageLogger forget everything, see [`crate::Plugin::clear`].
    ClearMessages,
    /// Looks at the folder with the user's plugins anew, and starts them all again.
    ReloadPlugins,
}

impl Action {
    pub const ALL: [(Self, &'static str); 12] = [
        (Self::Restart, "restart"),
        (Self::OpenConfig, "open-config"),
        (Self::OpenPlugins, "open-plugins"),
        (Self::OpenLogs, "open-logs"),
        (Self::ExportConfig, "export-config"),
        (Self::ResetConfig, "reset-config"),
        (Self::ResumeNormal, "resume-normal"),
        (Self::SafeMode, "safe-mode"),
        (Self::OpenThemes, "open-themes"),
        (Self::OpenQuickCss, "open-quick-css"),
        (Self::ClearMessages, "clear-messages"),
        (Self::ReloadPlugins, "reload-plugins"),
    ];

    fn word(self) -> &'static str {
        let known = Self::ALL.iter().find(|(action, _)| *action == self);
        known.map_or("", |(_, word)| word)
    }

    /// Asks the launcher that uses this folder.
    pub fn request(self, folder: &Path) -> io::Result<()> {
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(folder.join(REQUESTS_FILE))?
            .write_all(format!("{}\n", self.word()).as_bytes())
    }

    /// The requests since the last call. Lines that are none are left out.
    pub fn take(folder: &Path) -> Vec<Self> {
        let file = folder.join(REQUESTS_FILE);
        let taken = file.with_extension("taken");
        // Moved away first, so that a request meanwhile starts a new file.
        if std::fs::rename(&file, &taken).is_err() {
            return Vec::new();
        }
        let text = std::fs::read_to_string(&taken).unwrap_or_default();
        let _ = std::fs::remove_file(&taken);
        text.lines()
            .filter_map(|line| Self::ALL.iter().find(|(_, word)| *word == line))
            .map(|(action, _)| *action)
            .collect()
    }
}

/// Writes a file in one step, so a reader never sees half of it.
pub fn replace(file: &Path, content: &[u8]) -> io::Result<()> {
    let new = file.with_extension("new");
    std::fs::write(&new, content)?;
    std::fs::rename(&new, file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_come_back_as_they_were() {
        let json = r#"{"plugins":[{"id":"a","name":"A","version":"1","author":"m","about":"","problem":null,
            "settings":[{"key":"n","type":"number","label":"N","default":5,"min":1,"value":7}]}]}"#;
        let state: PageState = serde_json::from_str(json).unwrap();
        let info = &state.plugins[0].settings[0];
        assert_eq!((info.key.as_str(), &info.value), ("n", &7.into()));
        assert_eq!(info.setting.min, Some(1.0));
        let again = serde_json::to_string(&state).unwrap();
        assert_eq!(serde_json::from_str::<PageState>(&again).unwrap(), state);
    }

    #[test]
    fn requests_are_taken_once_and_only_known_ones() {
        let folder = std::env::temp_dir().join(format!("pawcord-requests-{}", std::process::id()));
        crate::folders::make(&folder).unwrap();
        assert_eq!(Action::take(&folder), []);
        for (action, _) in Action::ALL {
            action.request(&folder).unwrap();
        }
        let mut file = OpenOptions::new()
            .append(true)
            .open(folder.join(REQUESTS_FILE))
            .unwrap();
        file.write_all(b"open C:\\x.exe\n\nrestart now\n").unwrap();
        drop(file);
        assert_eq!(Action::take(&folder), Action::ALL.map(|(action, _)| action));
        assert_eq!(Action::take(&folder), []);
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
