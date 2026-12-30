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
use pawcord_plugin_api::setting::Setting;
use pawcord_plugin_api::theme::{CONFIG_FILE, Preset, Theme};
use toml_edit::{Array, DocumentMut, Item, RawString, Table, TableLike};

use crate::knobs::{Place, Turn, Values, lines_of, shown, turned, typed};
use crate::tabs::Subject;

/// The table with the built-in plugins in `config.toml`.
const BUILT_IN: &str = "plugins";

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
    /// A theme of the user's, by the name of its file.
    Css(&'static str),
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
    /// As `values`, for the plugins in [`PLUGINS`].
    pub built_in: BTreeMap<String, Values>,
    pub preset: Option<usize>,
    pub theme: Theme,
    pub debug: bool,
    pub unsafe_plugins: bool,
    /// Why the file could not be read. Then nothing above is true.
    pub broken: Option<String>,
}

/// The table in `config.toml` with the plugin's own, and its name there.
fn whereabouts(plugin: Subject) -> (&'static str, &'static str) {
    match plugin {
        Subject::BuiltIn(place) => (BUILT_IN, PLUGINS[place].name),
        Subject::Mine(id) => (USER_PLUGINS, id),
    }
}

impl States {
    pub fn values_of(&self, plugin: Subject) -> Option<&Values> {
        match plugin {
            Subject::BuiltIn(place) => self.built_in.get(PLUGINS[place].name),
            Subject::Mine(id) => self.values.get(id),
        }
    }

    pub fn is_on(&self, switch: Switch) -> bool {
        match switch {
            Switch::Plugin(place) => self.plugins[place],
            Switch::Mine(id) => self.mine.contains(id),
            Switch::Preset(place) => self.preset == Some(place),
            Switch::NoPreset => self.preset.is_none(),
            Switch::Css(file) => self.theme.css.as_deref() == Some(file),
            Switch::QuickCss => self.theme.quick_css,
            Switch::Debug => self.debug,
            Switch::UnsafePlugins => self.unsafe_plugins,
        }
    }

    fn of(text: &str) -> Result<Self, SwitchError> {
        let file: DocumentMut = text.parse()?;
        let theme = Theme::from_config(text)?;
        let mut plain: toml::Table = toml::from_str(text)?;
        let mut values = |table| {
            let plugins = match plain.remove(table) {
                Some(toml::Value::Table(plugins)) => plugins,
                _ => toml::Table::new(),
            };
            plugins
                .into_iter()
                .filter_map(|(id, plugin)| {
                    let values = serde_json::to_value(plugin).ok()?;
                    Some((id, values.as_object()?.clone()))
                })
                .collect()
        };
        let entry = |table: &str, key: &str| file.get(table)?.get(key);
        let enabled = |name| entry(BUILT_IN, name)?.get("enabled")?.as_bool();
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
            values: values(USER_PLUGINS),
            built_in: values(BUILT_IN),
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

/// Sets a value, and keeps the comments above and behind it.
fn put(table: &mut dyn TableLike, key: &str, new: impl Into<toml_edit::Value>) {
    let mut new = new.into();
    match table.get_mut(key) {
        Some(item) => {
            if let Some(old) = item.as_value() {
                *new.decor_mut() = old.decor().clone();
            }
            *item = Item::Value(new);
        }
        None => drop(table.insert(key, Item::Value(new))),
    }
}

/// The settings with one switch changed, and all else, comments too, as it was.
fn with(text: &str, switch: Switch, on: bool) -> Result<String, SwitchError> {
    let mut file: DocumentMut = text.parse()?;
    match switch {
        Switch::Plugin(place) => {
            let plugins = table(file.as_table_mut(), BUILT_IN, true)?;
            put(table(plugins, PLUGINS[place].name, false)?, "enabled", on);
        }
        Switch::Mine(id) => {
            let plugins = table(file.as_table_mut(), USER_PLUGINS, true)?;
            put(table(plugins, id, false)?, "enabled", on);
        }
        Switch::Preset(place) if on => {
            let theme = table(file.as_table_mut(), "theme", false)?;
            put(theme, "preset", Preset::ALL[place].1);
        }
        // Off is also what a click on the default does when that is on.
        Switch::Preset(_) | Switch::NoPreset => {
            table(file.as_table_mut(), "theme", false)?.remove("preset");
        }
        Switch::Css(name) if on => {
            put(table(file.as_table_mut(), "theme", false)?, "css", name);
        }
        Switch::Css(_) => {
            table(file.as_table_mut(), "theme", false)?.remove("css");
        }
        Switch::QuickCss => {
            put(table(file.as_table_mut(), "theme", false)?, "quick_css", on);
        }
        Switch::Debug => {
            put(table(file.as_table_mut(), GENERAL, false)?, "debug", on);
        }
        Switch::UnsafePlugins => {
            let general = table(file.as_table_mut(), GENERAL, false)?;
            put(general, ALLOW_UNSAFE_PLUGINS, on);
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
    let (parent, name) = whereabouts(plugin);
    let plugins = table(file.as_table_mut(), parent, true)?;
    let plugin = table(plugins, name, false)?;
    let new: toml_edit::Value = match new {
        Value::Bool(on) => (*on).into(),
        Value::String(text) => text.as_str().into(),
        Value::Number(number) => match (number.as_i64(), number.as_f64()) {
            (Some(whole), _) => whole.into(),
            (None, Some(number)) => number.into(),
            (None, None) => return Err(SwitchError::NoSetting),
        },
        Value::Array(items) => {
            let items: Vec<_> = items.iter().filter_map(Value::as_str).collect();
            // With the comments between the items.
            let old = plugin.get(key).and_then(Item::as_array);
            let mut array = old.cloned().unwrap_or_default();
            refill(&mut array, &items);
            array.into()
        }
        _ => return Err(SwitchError::NoSetting),
    };
    put(plugin, key, new);
    Ok(file.to_string())
}

/// Gives a list other items. Those that stay keep their place and how they are written, and all comments stay.
fn refill(array: &mut Array, new: &[&str]) {
    let same = |(old, new): &(&toml_edit::Value, &&str)| match old {
        toml_edit::Value::String(old) => old.value() == **new,
        // An id without quotes.
        toml_edit::Value::Integer(old) => old.value().to_string() == **new,
        _ => false,
    };
    let start = array.iter().zip(new).take_while(same).count();
    let room = array.len().min(new.len()) - start;
    let backwards = (0..array.len()).rev().filter_map(|place| array.get(place));
    let ends = backwards.zip(new.iter().rev());
    let end = ends.take(room).take_while(same).count();
    let old_end = array.len() - end;
    let between = &new[start..new.len() - end];

    let replaced = between.len().min(old_end - start);
    for (place, text) in between[..replaced].iter().enumerate() {
        array.replace(start + place, *text);
    }
    let place = start + replaced;
    for _ in place..old_end {
        take_out(array, place);
    }
    for (more, text) in between[replaced..].iter().enumerate() {
        put_in(array, place + more, text);
    }
}

fn written(part: Option<&RawString>) -> String {
    part.and_then(RawString::as_str)
        .unwrap_or_default()
        .to_owned()
}

/// Removes an item. Comments around it go to what comes after it.
fn take_out(array: &mut Array, place: usize) {
    let old = array.remove(place);
    let decor = old.decor();
    let around = written(decor.prefix()) + &written(decor.suffix());
    let is_last = place == array.len();
    if !around.contains('#') {
        // The end of the line before the bracket.
        if is_last && !array.trailing_comma() {
            let trailing = written(decor.suffix()) + &written(Some(array.trailing()));
            array.set_trailing(trailing);
        }
        return;
    }
    if let Some(next) = array.get_mut(place) {
        let prefix = around + &written(next.decor().prefix());
        next.decor_mut().set_prefix(prefix);
    } else {
        let trailing = around + &written(Some(array.trailing()));
        array.set_trailing(trailing);
    }
}

/// Inserts an item, on a line of its own if the others have that too.
fn put_in(array: &mut Array, place: usize, text: &str) {
    let first = array.get(0).map(|first| written(first.decor().prefix()));
    let indent = first.as_deref().and_then(|first| first.rsplit_once('\n'));
    let prefix = match indent {
        Some((_, indent)) => format!("\n{indent}"),
        None if place == 0 => String::new(),
        None => " ".to_owned(),
    };
    let mut suffix = String::new();
    if place == array.len() {
        // The end of the line before the bracket, unless there is a comment in it.
        if let Some(last) = place.checked_sub(1).and_then(|last| array.get_mut(last)) {
            let after = written(last.decor().suffix());
            if !after.contains('#') {
                last.decor_mut().set_suffix("");
                suffix = after;
            }
        }
    } else if place == 0
        && let Some(next) = array.get_mut(0)
        && written(next.decor().prefix()).is_empty()
    {
        next.decor_mut().set_prefix(" ");
    }
    let new = toml_edit::Value::from(text).decorated(prefix, suffix);
    array.insert_formatted(place, new);
}

/// The settings without these values of a plugin.
fn without<'a>(
    text: &str,
    plugin: Subject,
    keys: impl Iterator<Item = &'a str>,
) -> Result<String, SwitchError> {
    let mut file: DocumentMut = text.parse()?;
    let (parent, name) = whereabouts(plugin);
    let plugin = file
        .get_mut(parent)
        .and_then(|plugins| plugins.get_mut(name))
        .and_then(Item::as_table_like_mut);
    if let Some(plugin) = plugin {
        for key in keys {
            plugin.remove(key);
        }
    }
    Ok(file.to_string())
}

/// What [`crate::editor::value`] starts with.
#[derive(Debug, Clone, PartialEq)]
pub struct Editable {
    pub setting: Setting,
    pub text: String,
    /// What is wrong with the value in the file.
    pub problem: Option<String>,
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
pub const FRESH: Duration = Duration::from_millis(500);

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
    fn info(&mut self, plugin: Subject) -> Result<Vec<SettingInfo>, SwitchError> {
        let plugin = match plugin {
            Subject::BuiltIn(place) => return Ok((PLUGINS[place].settings)()),
            Subject::Mine(id) => id,
        };
        let mut plugins = self.known().page.plugins.into_iter();
        let found = plugins.find(|known| known.id == plugin);
        self.read = None;
        found
            .map(|plugin| plugin.settings)
            .ok_or(SwitchError::NoSetting)
    }

    /// Turns one setting of a plugin. Starts from the file, so that no click is lost.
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

    /// What `config.toml` has for this setting, or the default, as a text to edit.
    pub fn editable(&mut self, place: Place) -> Result<Editable, SwitchError> {
        let settings = self.info(place.plugin)?;
        let info = settings.into_iter().find(|info| info.key == place.key);
        let info = info.ok_or(SwitchError::NoSetting)?;
        let states = States::of(&std::fs::read_to_string(&self.file)?)?;
        let values = states.values_of(place.plugin);
        Ok(Editable {
            text: lines_of(&info, values),
            problem: shown(&info, values).1,
            setting: info.setting,
        })
    }

    /// Writes this value, unless it is the one that counts already.
    pub fn store(&mut self, place: Place, value: &Value) -> Result<(), SwitchError> {
        self.set(place, |info, values| {
            (shown(info, values) != (value.clone(), None)).then(|| value.clone())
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
        if let Some(new) = new(info, states.values_of(place.plugin)) {
            replace(&self.file, with_value(&text, place, &new)?.as_bytes())?;
            // Not the value, which may be a secret.
            tracing::info!(?place, "set");
        }
        self.read = None;
        Ok(())
    }

    /// Writes what was typed into text fields, except for what is no value for its setting.
    pub fn type_in(
        &mut self,
        texts: &[(Subject, &'static str, String)],
    ) -> Result<(), SwitchError> {
        let old = std::fs::read_to_string(&self.file)?;
        let states = States::of(&old)?;
        let mut new = old.clone();
        for (plugin, key, text) in texts {
            let place = Place {
                plugin: *plugin,
                key,
            };
            let settings = self.info(*plugin)?;
            let info = settings.iter().find(|info| info.key == *key);
            let info = info.ok_or(SwitchError::NoSetting)?;
            let Ok(value) = typed(&info.setting, text) else {
                continue;
            };
            let counts = shown(info, states.values_of(*plugin));
            if counts != (value.clone(), None) {
                new = with_value(&new, place, &value)?;
                // Not the value, which may be a secret.
                tracing::info!(?place, "set");
            }
        }
        if new != old {
            replace(&self.file, new.as_bytes())?;
        }
        self.read = None;
        Ok(())
    }

    /// Takes out what the user has set for a plugin, but not whether it is on or approved.
    pub fn clear(&mut self, plugin: Subject) -> Result<(), SwitchError> {
        let settings = self.info(plugin)?;
        let text = std::fs::read_to_string(&self.file)?;
        let keys = settings.iter().map(|info| info.key.as_str());
        replace(&self.file, without(&text, plugin, keys)?.as_bytes())?;
        tracing::info!(?plugin, "back to the defaults");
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
        let noted = "[general]\n# above\ndebug = true # behind\n";
        let off = with(noted, Switch::Debug, false).unwrap();
        assert_eq!(off, noted.replace("true", "false"));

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

        let ocean = with(FILE, Switch::Css("ocean.css"), true).unwrap();
        assert_eq!(ocean, format!("{FILE}css = \"ocean.css\"\n"));
        assert!(States::of(&ocean).unwrap().is_on(Switch::Css("ocean.css")));
        // There is only one at a time.
        let moss = with(&ocean, Switch::Css("moss.css"), true).unwrap();
        assert!(!States::of(&moss).unwrap().is_on(Switch::Css("ocean.css")));
        assert_eq!(with(&moss, Switch::Css("moss.css"), false).unwrap(), FILE);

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
        assert!(!after(Switch::Css("ocean.css"), true));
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
            plugin: Subject::Mine("p"),
            key: "ids",
        };
        let new = serde_json::json!(["1", "a \"b\""]);
        let text = with_value("", place, &new).unwrap();
        let file: toml::Table = toml::from_str(&text).unwrap();
        let ids = file["user-plugins"]["p"]["ids"].as_array().unwrap();
        assert_eq!(ids, &["1".into(), "a \"b\"".into()]);
    }

    #[test]
    fn a_list_keeps_its_lines_and_comments() {
        let after = |list: &str, new: &[&str]| {
            let place = Place {
                plugin: Subject::Mine("p"),
                key: "ids",
            };
            let file = format!("[user-plugins.p]\n# all\nids = {list} # end\nn = 1\n");
            let text = with_value(&file, place, &serde_json::json!(new)).unwrap();
            let read: toml::Table = toml::from_str(&text).unwrap();
            let read = read["user-plugins"]["p"]["ids"].as_array().unwrap().clone();
            let read: Vec<_> = read
                .iter()
                .map(|item| item.as_str().map_or(item.to_string(), str::to_owned))
                .collect();
            assert_eq!(read, new, "{text}");
            let list = text
                .strip_prefix("[user-plugins.p]\n# all\nids = ")
                .and_then(|text| text.strip_suffix(" # end\nn = 1\n"));
            list.unwrap_or_else(|| panic!("{text}")).to_owned()
        };
        let lines = "[\n  'a', # one\n  # two\n  2,\n  \"c\", # three\n]";
        assert_eq!(after(lines, &["a", "2", "c"]), lines);
        assert_eq!(
            after(lines, &["a", "b", "c"]),
            lines.replace("2,", "\"b\",")
        );
        assert_eq!(
            after(lines, &["a", "2", "b", "c"]),
            lines.replace("  2,\n", "  2,\n  \"b\",\n")
        );
        for fewer in [&["a", "c"][..], &["2", "c"], &["a"], &["c"], &[], &["x"]] {
            let text = after(lines, fewer);
            for comment in ["# one\n", "# two\n", "# three\n"] {
                assert_eq!(text.matches(comment).count(), 1, "{fewer:?}: {text}");
            }
        }
        assert_eq!(after("[\"a\"]", &["x", "a", "b"]), r#"["x", "a", "b"]"#);
        assert_eq!(after("[]", &["a", "b"]), r#"["a", "b"]"#);
        assert_eq!(after("[\"a\", \"b\"]", &["a"]), r#"["a"]"#);
        assert_eq!(
            after("[\n  \"a\"\n]", &["a", "b"]),
            "[\n  \"a\",\n  \"b\"\n]"
        );
        assert_eq!(after("[\n  \"a\",\n  \"b\"\n]", &["a"]), "[\n  \"a\"\n]");
        // A comment without a comma before it.
        assert!(after("[\n  \"a\" # one\n]", &["a", "b"]).contains("# one\n"));
        assert!(after("[\n  \"a\" # one\n]", &[]).contains("# one\n"));
        // What is no list is replaced.
        assert_eq!(after("\"a\"", &["a"]), r#"["a"]"#);
    }

    #[test]
    fn a_value_is_edited_as_a_text() {
        let folder = std::env::temp_dir().join(format!("pawcord-edits-{}", std::process::id()));
        pawcord_plugin_api::folders::make(&folder).unwrap();
        let config = folder.join(CONFIG_FILE);
        let before = "# top\n[user-plugins.a]\n# tint\nc = \"red\" # wrong\nl = [1, 2]\n";
        std::fs::write(&config, before).unwrap();
        let state = r##"{"plugins":[{"id":"a","name":"A","version":"1","author":"m","about":"","problem":null,
            "settings":[{"key":"c","type":"color","label":"C","default":"#000000","value":"#000000"},
                        {"key":"l","type":"list","label":"L","default":[],"value":["old"]},
                        {"key":"t","type":"string","multiline":true,"label":"T","default":"x","value":"x"}]}]}"##;
        std::fs::write(folder.join(STATE_FILE), state).unwrap();
        let mut switches = Switches::new(&folder);
        let place = |key| Place {
            plugin: Subject::Mine("a"),
            key,
        };
        let file = || std::fs::read_to_string(&config).unwrap();

        let colour = switches.editable(place("c")).unwrap();
        assert_eq!(colour.text, "red");
        assert!(colour.problem.is_some());
        // Not what the launcher said last.
        assert_eq!(switches.editable(place("l")).unwrap().text, "1\n2");
        assert_eq!(switches.editable(place("t")).unwrap().text, "x");
        assert!(switches.editable(place("gone")).is_err());

        // What counts already is not written.
        let same = serde_json::json!(["1", "2"]);
        switches.store(place("l"), &same).unwrap();
        switches.store(place("t"), &"x".into()).unwrap();
        assert_eq!(file(), before);

        switches.store(place("c"), &"#aabbcc".into()).unwrap();
        assert_eq!(file(), before.replace("red", "#aabbcc"));
        // The page shows it at once.
        assert_eq!(switches.known().states.values["a"]["c"], "#aabbcc");
        switches.store(place("t"), &"one\n\ntwo\n".into()).unwrap();
        assert_eq!(switches.editable(place("t")).unwrap().text, "one\n\ntwo\n");
        assert!(file().starts_with(&before.replace("red", "#aabbcc")));

        std::fs::write(&config, "port = ").unwrap();
        assert!(switches.editable(place("c")).is_err());
        assert!(switches.store(place("c"), &"#000000".into()).is_err());
        assert_eq!(file(), "port = ");
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn settings_of_a_plugin_are_turned_in_the_file() {
        let folder = std::env::temp_dir().join(format!("pawcord-turns-{}", std::process::id()));
        pawcord_plugin_api::folders::make(&folder).unwrap();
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
        let place = |key| Place {
            plugin: Subject::Mine("a"),
            key,
        };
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

        switches.clear(Subject::Mine("a")).unwrap();
        let text = std::fs::read_to_string(&config).unwrap();
        assert_eq!(text, before.replace("n = 5 # five\n", ""));
        // Also for a plugin without a table.
        std::fs::write(&config, FILE).unwrap();
        switches.clear(Subject::Mine("a")).unwrap();
        assert_eq!(std::fs::read_to_string(&config).unwrap(), FILE);
        switches.turn(place("n"), Turn::Down).unwrap();
        let text = std::fs::read_to_string(&config).unwrap();
        assert_eq!(text, format!("{FILE}\n[user-plugins.a]\nn = 1\n"));
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_built_in_plugin_has_settings_in_its_own_table() {
        let folder = std::env::temp_dir().join(format!("pawcord-built-in-{}", std::process::id()));
        pawcord_plugin_api::folders::make(&folder).unwrap();
        let config = folder.join(CONFIG_FILE);
        std::fs::write(&config, "[plugins.CustomRPC]\nenabled = true\n").unwrap();
        let place = PLUGINS.iter().position(|p| p.name == "CustomRPC").unwrap();
        let plugin = Subject::BuiltIn(place);
        let mut switches = Switches::new(&folder);
        switches
            .turn(
                Place {
                    plugin,
                    key: "type",
                },
                Turn::Up,
            )
            .unwrap();
        switches
            .write_out(Place {
                plugin,
                key: "name",
            })
            .unwrap();
        let text = std::fs::read_to_string(&config).unwrap();
        assert_eq!(
            text,
            "[plugins.CustomRPC]\nenabled = true\ntype = \"streaming\"\nname = \"\"\n"
        );
        let states = switches.known().states;
        assert_eq!(states.values_of(plugin).unwrap()["type"], "streaming");
        switches.clear(plugin).unwrap();
        let text = std::fs::read_to_string(&config).unwrap();
        assert_eq!(text, "[plugins.CustomRPC]\nenabled = true\n");
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_flip_reaches_the_file() {
        let folder = std::env::temp_dir().join(format!("pawcord-switches-{}", std::process::id()));
        pawcord_plugin_api::folders::make(&folder).unwrap();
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
