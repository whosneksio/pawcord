use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use pawcord_builtin::PluginConfigs;
use pawcord_plugin_api::theme::Theme;
use serde::Deserialize;

/// Written when there is no file yet. It has to say the same as the defaults.
pub const TEMPLATE: &str = r##"# The proxy's port on this computer. 0 lets Windows pick a free one.
port = 0

# Phoenix's program, if it isn't in the usual place.
# phoenix = 'C:\Users\me\AppData\Local\Discord\phoenix-2.0.0\Discord.exe'

[general]
# Writes more to pawcord.log.
debug = false
# Lets plugins of your own with unsafe = true in their manifest see and change everything, your login too.
# Each also needs allow_unsafe = true below its [user-plugins.<id>].
allow_unsafe_plugins = false
# A picture behind the head of the pawcord page: PNG, JPEG, GIF or WebP, up to 16 MB. Works without a restart.
# banner = 'C:\Users\me\Pictures\banner.png'

# Drops Discord's tracking requests.
[plugins.NoTrack]
enabled = true

# Others don't see that you are typing.
[plugins.SilentTyping]
enabled = true

# Keeps deleted messages and shows earlier versions of edited ones.
[plugins.MessageLogger]
enabled = true
# Saves them for this many days, encrypted for your Windows account. With `false`, a restart forgets them. These
# are messages that others have deleted, so think about whether you want that. Restart pawcord after a change.
persist = true
persist_days = 30

# Reports the account as one that may use Phoenix.
[plugins.PhoenixAccess]
enabled = false

# Shows an activity of your own on your profile. The page Plugins in Phoenix lists all settings. Changes work at once.
[plugins.CustomRPC]
enabled = false
# type = "playing"           # playing, streaming, listening, watching or competing
# name = "Trolley Surfer"    # nothing is shown without it
# details = "Tryharding"
# state = "In a party"
# party_size = 1
# party_max = 4
# timer = "now"              # none, now, clock or custom, with start and end in milliseconds since 1970
# application_id = "1108588077900898414"
# large_image = "lastfm-large" # the name of an asset of that application, or a link
# button1_text = "Click me"
# button1_url = "https://example.com"

# Colours for Phoenix's dark themes. Restart Phoenix after a change.
[theme]
# preset = "plum"            # black, moss, plum, abyss or ember
# tint = "#6b3a62"           # the hue of backgrounds and texts
# accent = "#c45ca4"         # buttons and the like
# brightness = 0.8           # of backgrounds: 1 as they are, 0 black
# css = "ocean.css"          # a theme of your own from the folder themes, over these and without a restart
# quick_css = true           # the colours in quick.css go over all these, without a restart

# Single colours by Phoenix's own names.
[theme.colors]
# background-base-lower = "#1b1420"
"##;

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub port: u16,
    pub phoenix: Option<PathBuf>,
    /// Only checked here. The payload reads it again at each start of Phoenix.
    pub theme: Theme,
    pub general: General,
    pub plugins: PluginConfigs,
    /// Of the plugins in the `plugins` folder.
    #[serde(rename = "user-plugins")]
    pub user_plugins: PluginConfigs,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct General {
    pub debug: bool,
    /// Without it, no user plugin gets unsafe access, whatever its own table says.
    pub allow_unsafe_plugins: bool,
    /// The user's picture for the head of the page. Without a folder, it is in that of the settings.
    pub banner: Option<PathBuf>,
}

impl General {
    pub fn banner_in(&self, folder: &Path) -> Option<PathBuf> {
        let file = self.banner.as_ref()?;
        (!file.as_os_str().is_empty()).then(|| folder.join(file))
    }
}

pub fn load(file: &Path) -> Result<Config> {
    let text = match std::fs::read_to_string(file) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            std::fs::write(file, TEMPLATE)
                .with_context(|| format!("could not write {}", file.display()))?;
            TEMPLATE.to_owned()
        }
        text => text.with_context(|| format!("could not read {}", file.display()))?,
    };
    toml::from_str(&text).with_context(|| format!("a mistake in {}", file.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_template_says_what_the_defaults_are() {
        let config: Config = toml::from_str(TEMPLATE).unwrap();
        assert_eq!((config.port, &config.phoenix), (0, &None));
        assert_eq!(config.theme, Theme::default());
        assert!(!config.general.debug);
        assert!(!config.general.allow_unsafe_plugins);
        assert_eq!(config.general.banner, None);
        let names = |plugins| -> Vec<_> {
            pawcord_builtin::all(plugins, None)
                .unwrap()
                .iter()
                .map(|(plugin, on)| (plugin.name(), *on))
                .collect()
        };
        assert_eq!(names(&config.plugins), names(&PluginConfigs::new()));
        assert!(toml::from_str::<Config>("prot = 1").is_err());
    }

    #[test]
    fn the_banner_may_be_next_to_the_settings() {
        let banner = |text| {
            let config: Config = toml::from_str(text).unwrap();
            config.general.banner_in(Path::new(r"C:\data"))
        };
        assert_eq!(banner(""), None);
        assert_eq!(banner("[general]\nbanner = ''"), None);
        let near = banner("[general]\nbanner = 'a.png'");
        assert_eq!(near, Some(r"C:\data\a.png".into()));
        let far = banner(r"general.banner = 'D:\b.png'");
        assert_eq!(far, Some(r"D:\b.png".into()));
    }
}
