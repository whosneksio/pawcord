//! The switches of the pawcord pages, which are lines of the settings file. The launcher watches that file
//! and turns the plugins on and off. A theme is read when Phoenix starts.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use pawcord_plugin_api::Value;
use pawcord_plugin_api::catalog::{PLUGINS, PluginInfo};
use pawcord_plugin_api::page::{
    ALLOW_UNSAFE_PLUGINS, GENERAL, PageState, STATE_FILE, SettingInfo, USER_PLUGINS, replace,
};
use pawcord_plugin_api::theme::{CONFIG_FILE, Preset, Theme};
use toml_edit::{DocumentMut, Item, Table, TableLike, value};

use crate::knobs::{Place, Turn, Values, shown, turned};

#[derive(Debug, thiserror::Error)]
pub enum SwitchError {
    #[error("could not read or write the settings: {0}")]
    File(#[from] std::io::Error),
    #[error("a mistake in the settings: {0}")]
    Mistake(#[from] toml_edit::TomlError),
    #[error("a mistake in the settings: {0}")]
    Theme(#[from] toml::de::Error),
    #[error("{0} is not a table")]
    NoTable(String),
    #[error("the plugin has no such setting any more")]
    NoSetting,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Switch {
    /// A place in [`PLUGINS`].
    Plugin(usize),
    /// A plugin of the user's, by its id.
    Mine(&'static str),
    /// A place in [`Preset::ALL`].
    Preset(usize),
    /// Discord's own colours. Can only be turned on.
    NoPreset,
    /// Whether `quick.css` counts.
    QuickCss,
    Debug,
    /// Whether unsafe plugins may run. Each needs the user's word in `config.toml` too, for which there is
    /// no switch on purpose.
    UnsafePlugins,
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct States {
    pub plugins: [bool; PLUGINS.len()],
    /// The ids of the user's own plugins that are on.
    pub mine: BTreeSet<String>,
    /// What is written below each of them.
    pub values: BTreeMap<String, Values>,
    pub preset: Option<usize>,
    pub theme: Theme,
    pub debug: bool,
    pub unsafe_plugins: bool,
    /// Why the file could not be read. Then nothing above is true.
    pub broken: Option<String>,
}

impl States {
    pub fn is_on(&self, switch: Switch) -> bool {
        match switch {
            Switch::Plugin(place) => self.plugins[place],
            Switch::Mine(id) => self.mine.contains(id),
            Switch::Preset(place) => self.preset == Some(place),
            Switch::NoPreset => self.preset.is_none(),
            Switch::QuickCss => self.theme.quick_css,
            Switch::Debug => self.debug,
            Switch::UnsafePlugins => self.unsafe_plugins,
        }
    }

    fn of(text: &str) -> Result<Self, SwitchError> {
        let file: DocumentMut = text.parse()?;
        let theme = Theme::from_config(text)?;
        let mut plain: toml::Table = toml::from_str(text)?;
        let values = match plain.remove(USER_PLUGINS) {
            Some(toml::Value::Table(plugins)) => plugins,
            _ => toml::Table::new(),
        };
        let entry = |table: &str, key: &str| file.get(table)?.get(key);
        let enabled = |name| entry("plugins", name)?.get("enabled")?.as_bool();
        let mine = file.get(USER_PLUGINS).and_then(Item::as_table_like);
        let is_on = |plugin: &Item| plugin.get("enabled").and_then(Item::as_bool) == Some(true);
        Ok(Self {
            plugins: PLUGINS.map(|plugin| enabled(plugin.name).unwrap_or(plugin.on)),
            mine: mine
                .into_iter()
                .flat_map(TableLike::iter)
                .filter(|(_, plugin)| is_on(plugin))
                .map(|(id, _)| id.to_owned())
                .collect(),
            values: values
                .into_iter()
                .filter_map(|(id, plugin)| {
                    let values = serde_json::to_value(plugin).ok()?;
                    Some((id, values.as_object()?.clone()))
                })
                .collect(),
            preset: Preset::ALL
                .iter()
                .position(|(preset, ..)| Some(*preset) == theme.preset),
            theme,
            debug: entry(GENERAL, "debug").and_then(Item::as_bool) == Some(true),
            unsafe_plugins: entry(GENERAL, ALLOW_UNSAFE_PLUGINS).and_then(Item::as_bool)
                == Some(true),
            broken: None,
        })
    }

    /// Whether Phoenix, started with `self`, has to start again for these.
    fn needs_restart(&self, now: &Self) -> bool {
        let differs = |(place, plugin): (usize, &PluginInfo)| {
            plugin.restart && self.plugins[place] != now.plugins[place]
        };
        let theme = self.theme.before_start() != now.theme.before_start();
        now.broken.is_none() && (theme || PLUGINS.iter().enumerate().any(differs))
    }
}

/// `name` in `parent`, made if it isn't there.
fn table<'a>(
    parent: &'a mut dyn TableLike,
    name: &str,
    implicit: bool,
) -> Result<&'a mut dyn TableLike, SwitchError> {
    let mut new = Table::new();
    new.set_implicit(implicit);
    parent
        .entry(name)
        .or_insert(Item::Table(new))
        .as_table_like_mut()
        .ok_or_else(|| SwitchError::NoTable(name.to_owned()))
}

/// The settings with one switch changed, and all else, comments too, as it was.
fn with(text: &str, switch: Switch, on: bool) -> Result<String, SwitchError> {
    let mut file: DocumentMut = text.parse()?;
    match switch {
        Switch::Plugin(place) => {
            let plugins = table(file.as_table_mut(), "plugins", true)?;
            table(plugins, PLUGINS[place].name, false)?.insert("enabled", value(on));
        }
        Switch::Mine(id) => {
            let plugins = table(file.as_table_mut(), USER_PLUGINS, true)?;
            table(plugins, id, false)?.insert("enabled", value(on));
        }
        Switch::Preset(place) if on => {
            let theme = table(file.as_table_mut(), "theme", false)?;
            theme.insert("preset", value(Preset::ALL[place].1));
        }
        // Off is also what a click on the default does when that is on.
        Switch::Preset(_) | Switch::NoPreset => {
            table(file.as_table_mut(), "theme", false)?.remove("preset");
        }
        Switch::QuickCss => {
            table(file.as_table_mut(), "theme", false)?.insert("quick_css", value(on));
        }
        Switch::Debug => {
            table(file.as_table_mut(), GENERAL, false)?.insert("debug", value(on));
        }
        Switch::UnsafePlugins => {
            table(file.as_table_mut(), GENERAL, false)?.insert(ALLOW_UNSAFE_PLUGINS, value(on));
        }
    }
    Ok(file.to_string())
}

/// The settings with another value for a plugin, or without one.
fn with_value(
    text: &str,
    Place { plugin, key }: Place,
    new: &Value,
) -> Result<String, SwitchError> {
    let mut file: DocumentMut = text.parse()?;
    let plugins = table(file.as_table_mut(), USER_PLUGINS, true)?;
    let plugin = table(plugins, plugin, false)?;
    let mut new: toml_edit::Value = match new {
        Value::Bool(on) => (*on).into(),
        Value::String(text) => text.as_str().into(),
        Value::Number(number) => match (number.as_i64(), number.as_f64()) {
            (Some(whole), _) => whole.into(),
            (None, Some(number)) => number.into(),
            (None, None) => return Err(SwitchError::NoSetting),
        },
        Value::Array(items) => {
            let items = items.iter().filter_map(Value::as_str);
            toml_edit::Array::from_iter(items).into()
        }
        _ => return Err(SwitchError::NoSetting),
    };
    // With the comment behind it.
    if let Some(old) = plugin.get(key).and_then(Item::as_value) {
        *new.decor_mut() = old.decor().clone();
    }
    plugin.insert(key, Item::Value(new));
    Ok(file.to_string())
}

/// The settings without these values of a plugin.
fn without<'a>(
    text: &str,
    plugin: &str,
    keys: impl Iterator<Item = &'a str>,
) -> Result<String, SwitchError> {
    let mut file: DocumentMut = text.parse()?;
    let plugin = file
        .get_mut(USER_PLUGINS)
        .and_then(|plugins| plugins.get_mut(plugin))
        .and_then(Item::as_table_like_mut);
    if let Some(plugin) = plugin {
        for key in keys {
            plugin.remove(key);
        }
    }
    Ok(file.to_string())
}

/// All that the pages show and that can change.
#[derive(Debug, Default, Clone)]
pub struct Known {
    pub states: States,
    /// About the user's own plugins, from the launcher.
    pub page: PageState,
    pub restart: bool,
    pub quick: crate::quick::Shown,
}

/// How long the page may show what it read before. It is drawn often.
const FRESH: Duration = Duration::from_millis(500);

pub struct Switches {
    file: PathBuf,
    page: PathBuf,
    /// What this Phoenix was started with.
    first: States,
    read: Option<(Instant, Known)>,
}

impl Switches {
    /// To be made when Phoenix starts, since what it finds then is what Phoenix has.
    pub fn new(folder: &Path) -> Self {
        let file = folder.join(CONFIG_FILE);
        Self {
            first: read(&file),
            file,
            page: folder.join(STATE_FILE),
            read: None,
        }
    }

    pub fn known(&mut self) -> Known {
        if let Some((when, known)) = &self.read
            && when.elapsed() < FRESH
        {
            return known.clone();
        }
        let states = read(&self.file);
        let page = std::fs::read(&self.page)
            .ok()
            .and_then(|text| serde_json::from_slice(&text).ok());
        let known = Known {
            restart: self.first.needs_restart(&states),
            states,
            page: page.unwrap_or_default(),
            quick: Default::default(),
        };
        self.read = Some((Instant::now(), known.clone()));
        known
    }

    /// Has the next drawing read everything again.
    pub fn forget(&mut self) {
        self.read = None;
    }

    pub fn flip(&mut self, switch: Switch) -> Result<(), SwitchError> {
        // Read again, since the user may have the file open in an editor.
        self.read = None;
        let text = std::fs::read_to_string(&self.file)?;
        let on = !States::of(&text)?.is_on(switch);
        let text = with(&text, switch, on)?;
        replace(&self.file, text.as_bytes())?;
        tracing::info!(?switch, on, "switched");
        Ok(())
    }
}

/// Has the user's own colours count, if they don't yet.
pub fn turn_on_quick_css(file: &Path) -> Result<(), SwitchError> {
    let text = std::fs::read_to_string(file)?;
    if !States::of(&text)?.is_on(Switch::QuickCss) {
        replace(file, with(&text, Switch::QuickCss, true)?.as_bytes())?;
        tracing::info!("Quick CSS switched on");
    }
    Ok(())
}

impl Switches {
    fn info(&mut self, plugin: &str) -> Result<Vec<SettingInfo>, SwitchError> {
        let mut plugins = self.known().page.plugins.into_iter();
        let found = plugins.find(|known| known.id == plugin);
        self.read = None;
        found
            .map(|plugin| plugin.settings)
            .ok_or(SwitchError::NoSetting)
    }

    /// Turns one setting of a user plugin. Starts from the file, so that no click is lost.
    pub fn turn(&mut self, place: Place, turn: Turn) -> Result<(), SwitchError> {
        self.set(place, |info, values| {
            turned(&info.setting, &shown(info, values).0, turn)
        })
    }

    /// Writes the value that counts, if there is none, for the user to find and change.
    pub fn write_out(&mut self, place: Place) -> Result<(), SwitchError> {
        self.set(place, |info, values| {
            let is_there = values.is_some_and(|values| values.contains_key(&info.key));
            (!is_there).then(|| info.setting.default.clone())
        })
    }

    fn set(
        &mut self,
        place: Place,
        new: impl FnOnce(&SettingInfo, Option<&Values>) -> Option<Value>,
    ) -> Result<(), SwitchError> {
        let settings = self.info(place.plugin)?;
        let info = settings.iter().find(|info| info.key == place.key);
        let info = info.ok_or(SwitchError::NoSetting)?;
        let text = std::fs::read_to_string(&self.file)?;
        let states = States::of(&text)?;
        if let Some(new) = new(info, states.values.get(place.plugin)) {
            replace(&self.file, with_value(&text, place, &new)?.as_bytes())?;
            // Not the value, which may be a secret.
            tracing::info!(?place, "set");
        }
        Ok(())
    }

    /// Takes out what the user has set for a plugin, but not whether it is on or approved.
    pub fn clear(&mut self, plugin: &str) -> Result<(), SwitchError> {
        let settings = self.info(plugin)?;
        let text = std::fs::read_to_string(&self.file)?;
        let keys = settings.iter().map(|info| info.key.as_str());
        replace(&self.file, without(&text, plugin, keys)?.as_bytes())?;
        tracing::info!(plugin, "back to the defaults");
        Ok(())
    }
}

fn read(file: &Path) -> States {
    std::fs::read_to_string(file)
        .map_err(SwitchError::from)
        .and_then(|text| States::of(&text))
        .unwrap_or_else(|error| {
            tracing::warn!(%error, "the page can't show the switches");
            States {
                broken: Some(error.to_string()),
                ..States::default()
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = "# mine\nport = 0\n\n[plugins.NoTrack] # a\nenabled = true\n\n[theme]\n# preset = \"plum\"  # b\ntint = \"#112233\"\n";

    #[test]
    fn a_switch_changes_its_own_line_only() {
        let off = with(FILE, Switch::Plugin(0), false).unwrap();
        assert_eq!(off, FILE.replace("enabled = true", "enabled = false"));
        assert_eq!(with(&off, Switch::Plugin(0), true).unwrap(), FILE);

        let ember = with(FILE, Switch::Preset(4), true).unwrap();
        assert!(ember.contains("# preset = \"plum\"  # b"), "{ember}");
        assert_eq!(States::of(&ember).unwrap().preset, Some(4));
        // One preset takes the place of the other.
        let moss = with(&ember, Switch::Preset(1), true).unwrap();
        assert_eq!(States::of(&moss).unwrap().preset, Some(1));
        assert_eq!(with(&moss, Switch::Preset(1), false).unwrap(), FILE);
    }

    #[test]
    fn the_users_own_plugins_and_the_rest_have_switches_too() {
        assert!(!States::of(FILE).unwrap().is_on(Switch::Mine("my-one")));
        let on = with(FILE, Switch::Mine("my-one"), true).unwrap();
        assert_eq!(
            on,
            format!("{FILE}\n[user-plugins.my-one]\nenabled = true\n")
        );
        assert!(States::of(&on).unwrap().is_on(Switch::Mine("my-one")));
        let off = with(&on, Switch::Mine("my-one"), false).unwrap();
        assert!(!States::of(&off).unwrap().is_on(Switch::Mine("my-one")));

        let quick = with(FILE, Switch::QuickCss, true).unwrap();
        assert_eq!(quick, format!("{FILE}quick_css = true\n"));
        assert!(States::of(&quick).unwrap().is_on(Switch::QuickCss));

        let debug = with(FILE, Switch::Debug, true).unwrap();
        assert!(States::of(&debug).unwrap().debug);
        assert!(!States::of(FILE).unwrap().unsafe_plugins);
        let all = with(&on, Switch::UnsafePlugins, true).unwrap();
        assert!(States::of(&all).unwrap().unsafe_plugins);
        // It approves no plugin by itself.
        assert!(!all.contains("allow_unsafe ="), "{all}");
        let plum = with(FILE, Switch::Preset(2), true).unwrap();
        assert!(!States::of(&plum).unwrap().is_on(Switch::NoPreset));
        // Whichever way it is flipped, it can't take the default away.
        for on in [true, false] {
            assert_eq!(with(&plum, Switch::NoPreset, on).unwrap(), FILE);
        }
    }

    #[test]
    fn only_what_phoenix_reads_at_its_start_needs_a_restart() {
        let first = States::of(FILE).unwrap();
        let after = |switch, on| {
            let now = States::of(&with(FILE, switch, on).unwrap()).unwrap();
            first.needs_restart(&now)
        };
        assert!(!after(Switch::Plugin(0), false));
        assert!(!after(Switch::Mine("a"), true));
        assert!(!after(Switch::Debug, true));
        assert!(!after(Switch::QuickCss, true));
        assert!(after(Switch::Plugin(3), true));
        assert!(after(Switch::Preset(0), true));
        // Back as it was.
        assert!(!after(Switch::NoPreset, true));
    }

    #[test]
    fn missing_parts_have_defaults_and_are_made() {
        let states = States::of("").unwrap();
        assert_eq!(states.plugins, PLUGINS.map(|plugin| plugin.on));
        assert_eq!(states.preset, None);
        let text = with("", Switch::Plugin(3), true).unwrap();
        assert_eq!(text.trim(), "[plugins.PhoenixAccess]\nenabled = true");
        assert!(with("plugins = 1", Switch::Plugin(3), true).is_err());
        assert!(States::of("port = ").is_err());
    }

    #[test]
    fn every_preset_name_is_one_that_the_theme_takes() {
        for (place, (preset, ..)) in Preset::ALL.iter().enumerate() {
            let text = with("", Switch::Preset(place), true).unwrap();
            assert_eq!(Theme::from_config(&text).unwrap().preset, Some(*preset));
        }
    }

    #[test]
    fn a_list_is_written_into_the_file() {
        let place = Place {
            plugin: "p",
            key: "ids",
        };
        let new = serde_json::json!(["1", "a \"b\""]);
        let text = with_value("", place, &new).unwrap();
        let file: toml::Table = toml::from_str(&text).unwrap();
        let ids = file["user-plugins"]["p"]["ids"].as_array().unwrap();
        assert_eq!(ids, &["1".into(), "a \"b\"".into()]);
    }

    #[test]
    fn settings_of_a_plugin_are_turned_in_the_file() {
        let folder = std::env::temp_dir().join(format!("pawcord-turns-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let config = folder.join(CONFIG_FILE);
        let before = format!(
            "{FILE}\n[user-plugins.a]\nenabled = true\nallow_unsafe = true\nn = 5 # five\n"
        );
        std::fs::write(&config, &before).unwrap();
        let state = r#"{"plugins":[{"id":"a","name":"A","version":"1","author":"m","about":"","problem":null,
            "settings":[{"key":"n","type":"number","label":"N","default":2,"max":7,"value":5},
                        {"key":"t","type":"string","label":"T","default":"x\ny","value":"x\ny"}]}]}"#;
        std::fs::write(folder.join(STATE_FILE), state).unwrap();
        let mut switches = Switches::new(&folder);
        let place = |key| Place { plugin: "a", key };
        // Faster than the launcher, whose file still says 5.
        for _ in 0..4 {
            switches.turn(place("n"), Turn::Up).unwrap();
        }
        let text = std::fs::read_to_string(&config).unwrap();
        assert_eq!(text, before.replace("n = 5", "n = 7"));
        assert_eq!(switches.known().states.values["a"]["n"], 7);

        switches.write_out(place("t")).unwrap();
        switches.write_out(place("n")).unwrap();
        let known = switches.known();
        assert_eq!(known.states.values["a"]["t"], "x\ny");
        assert_eq!(known.states.values["a"]["n"], 7);
        assert!(switches.turn(place("gone"), Turn::Up).is_err());

        switches.clear("a").unwrap();
        let text = std::fs::read_to_string(&config).unwrap();
        assert_eq!(text, before.replace("n = 5 # five\n", ""));
        // Also for a plugin without a table.
        std::fs::write(&config, FILE).unwrap();
        switches.clear("a").unwrap();
        assert_eq!(std::fs::read_to_string(&config).unwrap(), FILE);
        switches.turn(place("n"), Turn::Down).unwrap();
        let text = std::fs::read_to_string(&config).unwrap();
        assert_eq!(text, format!("{FILE}\n[user-plugins.a]\nn = 1\n"));
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_flip_reaches_the_file() {
        let folder = std::env::temp_dir().join(format!("pawcord-switches-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join(CONFIG_FILE), FILE).unwrap();
        let mut switches = Switches::new(&folder);
        assert!(switches.known().states.is_on(Switch::Plugin(0)));
        switches.flip(Switch::Plugin(0)).unwrap();
        assert!(!switches.known().states.is_on(Switch::Plugin(0)));
        std::fs::write(folder.join(CONFIG_FILE), "port = ").unwrap();
        assert!(switches.flip(Switch::Plugin(0)).is_err());
        assert!(switches.known().states.broken.is_some());
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
