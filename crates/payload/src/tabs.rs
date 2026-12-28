//! What the pawcord pages show, as plain data. [`crate::page`] draws it with Phoenix's functions, and does
//! what a click asks for.
//!
//! Nothing here knows a plugin of the user's by name: they all come from the launcher.

use std::collections::HashSet;
use std::sync::Mutex;

use pawcord_plugin_api::catalog::PLUGINS;
use pawcord_plugin_api::page::{Action, SettingInfo, UserPluginInfo};
use pawcord_plugin_api::setting::{Kind, colour};
use pawcord_plugin_api::theme::{Preset, Theme};

use crate::knobs::{Place, Turn, Values, shown};
use crate::switches::{Known, Switch};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    General,
    Plugins,
    Themes,
    Backup,
}

impl Tab {
    /// Each with its name and the icon of Phoenix's own page about something alike.
    pub const ALL: [(Self, &'static str, u16); 4] = [
        (Self::General, "General", 0x12c),
        (Self::Plugins, "Plugins", 0x17e),
        (Self::Themes, "Themes", 0x1b5),
        (Self::Backup, "Backup & Diagnostics", 0x177),
    ];
}

/// Which plugins the page shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Filter {
    All,
    On,
    Off,
}

impl Filter {
    fn shows(self, on: bool) -> bool {
        match self {
            Self::All => true,
            Self::On => on,
            Self::Off => !on,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Act {
    Flip(Switch),
    Send(Action),
    Open(Tab),
    Show(Filter),
    /// The first of the two clicks that a reset takes.
    AskReset,
    /// Shows the settings of a user plugin, or the list again.
    Configure(Option<&'static str>),
    Turn(Place, Turn),
    /// Opens `config.toml` with this value in it.
    Edit(Place),
    /// The first of two clicks, as [`Self::AskReset`].
    AskDefaults,
    Defaults(&'static str),
    TestToast,
}

/// Where the user is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct View {
    /// `None` for Phoenix's own page, on accounts that have it.
    pub tab: Option<Tab>,
    pub filter: Filter,
    /// The user plugin whose settings are open.
    pub plugin: Option<&'static str>,
    pub asked: bool,
}

impl View {
    pub const START: Self = Self {
        tab: Some(Tab::General),
        filter: Filter::All,
        plugin: None,
        asked: false,
    };

    pub fn open(&mut self, tab: Option<Tab>) {
        self.tab = tab;
        self.plugin = None;
        self.asked = false;
    }
}

/// A native part and, if it is out, why.
pub struct Part {
    pub name: &'static str,
    pub problem: Option<String>,
}

#[derive(Default)]
pub struct Report {
    pub build: String,
    pub parts: Vec<Part>,
    /// Whether this start of Phoenix is in Safe Mode.
    pub safe: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct Button {
    pub id: &'static str,
    pub label: &'static str,
    pub primary: bool,
    pub message: u8,
}

/// At the end of a row.
#[derive(Debug)]
pub enum End {
    Button(Button),
    Text(&'static str),
    /// A square in this colour, as 0xRRGGBB.
    Swatch(u32),
}

#[derive(Debug)]
pub enum Row {
    /// With several things next to each other at its end.
    Line {
        id: &'static str,
        name: &'static str,
        about: &'static str,
        ends: Vec<End>,
    },
    Switch {
        id: &'static str,
        name: &'static str,
        about: &'static str,
        on: bool,
        message: u8,
    },
    Button {
        name: &'static str,
        about: &'static str,
        button: Button,
    },
}

#[derive(Debug)]
pub enum Block {
    Title(&'static str),
    Text(&'static str),
    /// Next to each other.
    Buttons(Vec<Button>),
    /// Below each other, in a box.
    Rows(Vec<Row>),
}

/// A click on Phoenix's page sends one byte. Phoenix uses the first few numbers, we those from here on.
pub const FIRST: u8 = 0x40;
const ROOM: usize = (u8::MAX - FIRST) as usize + 1;

/// Made before Phoenix's functions are called, so that no panic of ours comes between them.
#[derive(Default)]
pub struct Content {
    /// Parts of the page, each with its own blocks.
    pub sections: Vec<Vec<Block>>,
    /// The first one belongs to the message [`FIRST`], and so on.
    pub acts: Vec<Act>,
}

const FULL: &str = "There is no room for more. config.toml has switches for all of them.";

impl Content {
    /// `bar` if the tabs have no rows of their own in the sidebar.
    pub fn new(tab: Tab, view: &View, known: &Known, report: &Report, bar: bool) -> Self {
        let mut content = Self::default();
        if bar {
            let buttons = Tab::ALL
                .iter()
                .filter_map(|(other, name, _)| {
                    content.button(name, name, *other == tab, Act::Open(*other))
                })
                .collect();
            content.sections.push(vec![Block::Buttons(buttons)]);
        }
        if report.safe && matches!(tab, Tab::General | Tab::Plugins) {
            content.safe_mode_banner();
        }
        match tab {
            Tab::General => content.general(known, report),
            Tab::Plugins => content.plugins(view, known),
            Tab::Themes => content.themes(known),
            Tab::Backup => content.backup(view.asked, report),
        }
        content
    }

    /// `None` if all messages are taken.
    fn button(
        &mut self,
        id: &'static str,
        label: &'static str,
        primary: bool,
        act: Act,
    ) -> Option<Button> {
        let message = self.message(act)?;
        Some(Button {
            id,
            label,
            primary,
            message,
        })
    }

    fn message(&mut self, act: Act) -> Option<u8> {
        if self.acts.len() >= ROOM {
            return None;
        }
        let message = FIRST + self.acts.len() as u8;
        self.acts.push(act);
        Some(message)
    }

    fn button_row(
        &mut self,
        id: &'static str,
        texts: [&'static str; 3],
        primary: bool,
        act: Act,
    ) -> Option<Row> {
        let [name, about, label] = texts;
        Some(Row::Button {
            name,
            about,
            button: self.button(id, label, primary, act)?,
        })
    }

    fn switch(
        &mut self,
        id: &'static str,
        name: &'static str,
        about: &'static str,
        on: bool,
        switch: Switch,
    ) -> Option<Row> {
        Some(Row::Switch {
            id,
            name,
            about,
            on,
            message: self.message(Act::Flip(switch))?,
        })
    }

    fn safe_mode_banner(&mut self) {
        let texts = [
            "Safe Mode is on",
            "Your own plugins, toasts and the colours of deleted messages are off. The last starts did not go well, or you asked for it.",
            "Resume Normal Mode",
        ];
        let act = Act::Send(Action::ResumeNormal);
        let row = self.button_row("resume-normal", texts, true, act);
        let about = "Resuming restarts Discord at once. If a plugin of yours is the reason, turn it off first.";
        self.sections.push(vec![
            Block::Rows(row.into_iter().collect()),
            Block::Text(about),
        ]);
    }

    fn restart_banner(&mut self, known: &Known) {
        if known.restart {
            let texts = [
                "Restart needed",
                "Discord has to start again for your last changes.",
                "Restart Discord",
            ];
            let row = self.button_row("restart-now", texts, true, Act::Send(Action::Restart));
            self.sections
                .push(vec![Block::Rows(row.into_iter().collect())]);
        }
    }

    /// Whether the settings can't be read, so that there are no switches to show.
    fn mistake(&mut self, known: &Known) -> bool {
        let Some(mistake) = &known.states.broken else {
            return false;
        };
        let texts = ["Mistake in config.toml", keep(mistake), "Open Config"];
        let row = self.button_row("mistake", texts, true, Act::Send(Action::OpenConfig));
        let about = "The switches are back once it is put right. Backup & Diagnostics has a reset.";
        self.sections.push(vec![
            Block::Rows(row.into_iter().collect()),
            Block::Text(about),
        ]);
        true
    }

    fn general(&mut self, known: &Known, report: &Report) {
        let states = &known.states;
        let version = env!("CARGO_PKG_VERSION");
        let mut about = format!("Version {version}.");
        if states.broken.is_none() {
            let on = states.plugins.iter().filter(|on| **on).count();
            about += &format!(" {on} of {} built-in plugins on", PLUGINS.len());
            let mine = &known.page.plugins;
            if !mine.is_empty() {
                let on = mine.iter().filter(|p| states.mine.contains(&p.id)).count();
                about += &format!(", {on} of {} of your own", mine.len());
            }
            about += ".";
        }
        self.sections
            .push(vec![Block::Title("pawcord"), Block::Text(keep(&about))]);
        self.restart_banner(known);
        let broken = self.mistake(known);

        let actions = [
            (
                "restart",
                [
                    "Restart Discord",
                    "Ends Discord at once and starts it again. A message that you are writing may be lost.",
                    "Restart",
                ],
                Action::Restart,
            ),
            (
                "open-config",
                ["Open Config", "config.toml, with all settings.", "Open"],
                Action::OpenConfig,
            ),
            (
                "open-plugins",
                [
                    "Open Plugins Folder",
                    "For plugins of your own. New ones are found when pawcord starts.",
                    "Open",
                ],
                Action::OpenPlugins,
            ),
            (
                "open-logs",
                ["Open Logs Folder", "pawcord.log and payload.log.", "Open"],
                Action::OpenLogs,
            ),
        ];
        let rows = actions
            .into_iter()
            .filter_map(|(id, texts, action)| self.button_row(id, texts, false, Act::Send(action)))
            .collect();
        self.sections
            .push(vec![Block::Title("Quick Actions"), Block::Rows(rows)]);

        if !broken {
            let about = "Writes more to pawcord.log. Works at once.";
            let debug = self.switch("debug", "Debug Logging", about, states.debug, Switch::Debug);
            let toasts = report
                .parts
                .iter()
                .any(|part| part.name == crate::toasts::FEATURE && part.problem.is_none());
            let test = if states.debug && toasts {
                let texts = [
                    "Test Toast",
                    "Shows a short message over the window.",
                    "Show",
                ];
                self.button_row("test-toast", texts, false, Act::TestToast)
            } else {
                None
            };
            let about = "Lets plugins marked [UNSAFE] see and change everything, your login too. Each also needs allow_unsafe = true in config.toml.";
            let all = self.switch(
                "unsafe-plugins",
                "Unsafe Plugins",
                about,
                states.unsafe_plugins,
                Switch::UnsafePlugins,
            );
            self.sections.push(vec![
                Block::Title("Settings"),
                Block::Rows(debug.into_iter().chain(test).chain(all).collect()),
            ]);
        }
    }

    fn plugins(&mut self, view: &View, known: &Known) {
        let filter = view.filter;
        self.restart_banner(known);
        if self.mistake(known) {
            return;
        }
        let open = |plugin: &&UserPluginInfo| Some(plugin.id.as_str()) == view.plugin;
        if let Some(plugin) = known.page.plugins.iter().find(open) {
            return self.configure(plugin, view.asked, known);
        }
        let states = &known.states;
        let filters = [
            ("filter-all", "All", Filter::All),
            ("filter-on", "On", Filter::On),
            ("filter-off", "Off", Filter::Off),
        ];
        let buttons = filters
            .into_iter()
            .filter_map(|(id, label, to)| self.button(id, label, to == filter, Act::Show(to)))
            .collect();
        self.sections.push(vec![Block::Buttons(buttons)]);

        let mut rows = Vec::new();
        for (place, plugin) in PLUGINS.iter().enumerate() {
            let on = states.plugins[place];
            if filter.shows(on) {
                let switch = Switch::Plugin(place);
                rows.extend(self.switch(plugin.name, plugin.name, plugin.about, on, switch));
            }
        }
        let mut section = vec![
            Block::Title("Built-in"),
            Block::Text("A switch works at once, unless it says otherwise."),
        ];
        section.push(rows_or(rows, "None of them."));
        self.sections.push(section);

        let mut section = vec![Block::Title("Your Plugins")];
        let mine = &known.page.plugins;
        if mine.is_empty() && known.page.broken.is_empty() {
            section.push(Block::Text(
                "There are none yet. Each is a folder in the plugins folder, and is found when pawcord starts.",
            ));
            self.sections.push(section);
            return;
        }
        let mut rows = Vec::new();
        let mut full = false;
        for plugin in mine {
            let on = states.mine.contains(&plugin.id);
            if !filter.shows(on) {
                continue;
            }
            let mut about = String::new();
            if plugin.is_unsafe {
                about += "[UNSAFE] ";
            }
            if let Some(problem) = plugin.problem.as_ref().filter(|_| on) {
                about += &format!("Not running: {}", clean(problem, PROBLEM));
                about += if plugin.needs_unsafe_approval {
                    ". "
                } else {
                    " "
                };
            }
            about += &format!(
                "{} Version {}, by {}.",
                plugin.about, plugin.version, plugin.author
            );
            let id = keep(&plugin.id);
            // Its own id could be one that another row of the page has.
            let row_id = keep(&format!("mine-{id}"));
            let switch = Switch::Mine(id);
            match self.switch(row_id, keep(&plugin.name), keep(&about), on, switch) {
                Some(row) => rows.push(row),
                None => full = true,
            }
            let count = plugin.settings.len();
            if count == 0 && plugin.settings_note.is_none() {
                continue;
            }
            let texts = [
                keep(&format!("{}: Settings", plugin.name)),
                match count {
                    0 => "Not known yet.",
                    1 => "1 setting.",
                    _ => keep(&format!("{count} settings.")),
                },
                "Configure",
            ];
            let row_id = keep(&format!("configure-{id}"));
            match self.button_row(row_id, texts, false, Act::Configure(Some(id))) {
                Some(row) => rows.push(row),
                None => full = true,
            }
        }
        section.push(rows_or(rows, "None of them."));
        if full {
            section.push(Block::Text(FULL));
        }
        if filter != Filter::On {
            section.extend(known.page.broken.iter().map(|plugin| {
                let text = format!("{} is left out: {}", plugin.folder, plugin.problem);
                Block::Text(keep(&text))
            }));
        }
        self.sections.push(section);
    }

    /// The settings of one plugin, in the place of the list.
    fn configure(&mut self, plugin: &UserPluginInfo, asked: bool, known: &Known) {
        let id = keep(&plugin.id);
        let back = self.button("back", "← Back to Plugins", false, Act::Configure(None));
        let (label, act) = if asked {
            ("Yes, Reset", Act::Defaults(id))
        } else {
            ("Reset to defaults", Act::AskDefaults)
        };
        let reset = (!plugin.settings.is_empty())
            .then(|| self.button("defaults", label, asked, act))
            .flatten();
        let mut section = vec![Block::Buttons(back.into_iter().chain(reset).collect())];
        if asked {
            section.push(Block::Text(
                "Are you sure? This takes the plugin's own values out of config.toml.",
            ));
        }
        self.sections.push(section);

        let mut section = vec![Block::Title(keep(&plugin.name))];
        if !plugin.about.is_empty() {
            section.push(Block::Text(keep(&plugin.about)));
        }
        let on = known.states.mine.contains(&plugin.id);
        if !on {
            section.push(Block::Text(
                "The plugin is off. What you set counts once it is on.",
            ));
        } else if let Some(problem) = &plugin.problem {
            let text = format!("Not running: {}", clean(problem, PROBLEM));
            section.push(Block::Text(keep(&text)));
        }
        let values = known.states.values.get(&plugin.id);
        let rows: Vec<_> = plugin
            .settings
            .iter()
            .map_while(|info| self.setting(id, info, values))
            .collect();
        let full = rows.len() < plugin.settings.len();
        if !rows.is_empty() {
            section.push(Block::Rows(rows));
        }
        if full {
            section.push(Block::Text(
                "There is no room for more. The others can be set in config.toml.",
            ));
        }
        if let Some(note) = &plugin.settings_note {
            section.push(Block::Text(keep(note)));
        }
        self.sections.push(section);
    }

    /// `None` if there are not enough messages left for all of its buttons.
    fn setting(
        &mut self,
        plugin: &'static str,
        info: &SettingInfo,
        values: Option<&Values>,
    ) -> Option<Row> {
        /// The most messages that one setting takes.
        const MOST: usize = 4;
        if self.acts.len() + MOST > ROOM {
            return None;
        }
        let setting = &info.setting;
        let key = keep(&info.key);
        let place = Place { plugin, key };
        let (value, problem) = shown(info, values);
        let id = |part: &str| keep(&format!("{part}-{key}"));
        let name = keep(&setting.label);
        // A list looks like a text with commas.
        let text = match &value {
            pawcord_plugin_api::Value::Array(items) => {
                let items: Vec<&str> = items.iter().filter_map(|item| item.as_str()).collect();
                items.join(", ")
            }
            value => value.as_str().unwrap_or_default().to_owned(),
        };
        let text = text.as_str();

        let mut about = clean(&setting.description, LONGEST / 2);
        let mut say = |more: String| {
            if !about.is_empty() {
                about.push(' ');
            }
            about += &more;
        };
        if let Some(problem) = &problem {
            say(format!(
                "The value in config.toml {}.",
                clean(problem, PROBLEM / 2)
            ));
        }
        if matches!(setting.kind, Kind::String | Kind::List) {
            say(if text.trim().is_empty() {
                "Now empty.".to_owned()
            } else {
                format!("Now: {}", clean(text, PREVIEW))
            });
        }
        let about = keep(&about);

        let ends = match setting.kind {
            Kind::Bool => {
                return Some(Row::Switch {
                    id: id("set"),
                    name,
                    about,
                    on: value == true,
                    message: self.message(Act::Turn(place, Turn::Flip))?,
                });
            }
            Kind::String | Kind::List => vec![self.edit(id("edit"), place)?],
            Kind::Number => {
                let number = keep(&value.to_string());
                self.around(place, ["-", "+"], vec![End::Text(number)])?
            }
            Kind::Color => {
                let swatch = End::Swatch(colour(text).unwrap_or_default());
                let mut ends =
                    self.around(place, ["<", ">"], vec![swatch, End::Text(keep(text))])?;
                ends.push(self.edit(id("edit"), place)?);
                ends
            }
            Kind::Select => {
                let options = &setting.options;
                let long: usize = options.iter().map(|option| option.chars().count()).sum();
                if options.len() <= MOST && long <= INLINE {
                    let mut ends = Vec::new();
                    for (number, option) in options.iter().enumerate() {
                        let id = id(&format!("pick{number}"));
                        let act = Act::Turn(place, Turn::Pick(keep_exact(option)));
                        ends.push(End::Button(self.button(
                            id,
                            keep(option),
                            option == text,
                            act,
                        )?));
                    }
                    ends
                } else {
                    let now = End::Text(keep(&clean(text, INLINE)));
                    self.around(place, ["<", ">"], vec![now])?
                }
            }
        };
        Some(Row::Line {
            id: id("set"),
            name,
            about,
            ends,
        })
    }

    fn edit(&mut self, id: &'static str, place: Place) -> Option<End> {
        let button = self.button(id, "Edit in config.toml", false, Act::Edit(place))?;
        Some(End::Button(button))
    }

    /// A button on each side, for the value before and the one after.
    fn around(
        &mut self,
        place: Place,
        [down, up]: [&'static str; 2],
        middle: Vec<End>,
    ) -> Option<Vec<End>> {
        let id = |part: &str| keep(&format!("{part}-{}", place.key));
        let down = self.button(id("down"), down, false, Act::Turn(place, Turn::Down))?;
        let up = self.button(id("up"), up, false, Act::Turn(place, Turn::Up))?;
        let mut ends = vec![End::Button(down)];
        ends.extend(middle);
        ends.push(End::Button(up));
        Some(ends)
    }

    fn themes(&mut self, known: &Known) {
        self.restart_banner(known);
        if self.mistake(known) {
            return;
        }
        let states = &known.states;
        let about = "Discord's own colours.";
        let on = states.preset.is_none();
        let mut rows: Vec<_> = self
            .switch("default", "Default", about, on, Switch::NoPreset)
            .into_iter()
            .collect();
        for (place, (_, id, name, about)) in Preset::ALL.iter().enumerate() {
            let on = states.preset == Some(place);
            rows.extend(self.switch(id, name, about, on, Switch::Preset(place)));
        }
        let mut section = vec![
            Block::Title("Themes"),
            Block::Text("Colours for the dark themes. They change when you restart Discord."),
        ];
        section.push(Block::Rows(rows));
        let preset_only = Theme {
            preset: states.theme.preset,
            ..Theme::default()
        };
        if states.theme != preset_only {
            section.push(Block::Text(
                "config.toml also has colours of your own, which go over any of these.",
            ));
        }
        self.sections.push(section);
    }

    fn backup(&mut self, asked: bool, report: &Report) {
        let export = [
            "Export Settings",
            "Copies config.toml to the folder backups and opens that folder.",
            "Export",
        ];
        let (reset, act) = if asked {
            (
                [
                    "Reset Settings",
                    "Are you sure? This turns your own plugins off and takes the theme away.",
                    "Yes, Reset",
                ],
                Act::Send(Action::ResetConfig),
            )
        } else {
            (
                [
                    "Reset Settings",
                    "Puts config.toml back to how it was at first. The folder backups gets a copy before.",
                    "Reset",
                ],
                Act::AskReset,
            )
        };
        let rows = [
            self.button_row("export", export, false, Act::Send(Action::ExportConfig)),
            self.button_row("reset", reset, asked, act),
        ];
        self.sections.push(vec![
            Block::Title("Backup"),
            Block::Rows(rows.into_iter().flatten().collect()),
        ]);

        let about = format!(
            "What pawcord has changed in this Discord, build {}. Read only.",
            report.build
        );
        let mut section = vec![Block::Title("Diagnostics"), Block::Text(keep(&about))];
        section.extend(report.parts.iter().map(|part| {
            Block::Text(keep(&match &part.problem {
                None => format!("On: {}", part.name),
                Some(why) => format!("Off: {} ({why})", part.name),
            }))
        }));
        self.sections.push(section);
    }
}

fn rows_or(rows: Vec<Row>, none: &'static str) -> Block {
    if rows.is_empty() {
        Block::Text(none)
    } else {
        Block::Rows(rows)
    }
}

const LONGEST: usize = 400;
const PROBLEM: usize = 200;
/// Of a text that the user has set.
const PREVIEW: usize = 100;
/// How long the options of a setting may be together to stand next to each other.
const INLINE: usize = 32;

/// On one line, and not longer than this many characters.
fn clean(text: &str, longest: usize) -> String {
    let words: Vec<_> = text
        .split(|c: char| c.is_control() || c.is_whitespace())
        .filter(|word| !word.is_empty())
        .collect();
    let line = words.join(" ");
    match line.char_indices().nth(longest) {
        Some((end, _)) => format!("{}...", &line[..end]),
        None => line,
    }
}

/// Phoenix takes texts that last as long as the process. Each different one is kept once.
fn keep(text: &str) -> &'static str {
    keep_exact(&clean(text, LONGEST))
}

/// As [`keep`], for a value that must not change.
fn keep_exact(text: &str) -> &'static str {
    static KEPT: Mutex<Option<HashSet<&'static str>>> = Mutex::new(None);
    let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    let kept = kept.get_or_insert_default();
    if let Some(known) = kept.get(text) {
        return known;
    }
    let text: &'static str = text.to_owned().leak();
    kept.insert(text);
    text
}

#[cfg(test)]
mod tests {
    use pawcord_plugin_api::page::{BrokenPlugin, UserPluginInfo};

    use super::*;

    fn known(plugins: usize) -> Known {
        let mut known = Known::default();
        for place in 0..plugins {
            known.page.plugins.push(UserPluginInfo {
                id: format!("p{place}"),
                name: format!("Plugin {place}"),
                version: "1.0".into(),
                author: "me".into(),
                about: "Does\nthings.".into(),
                ..UserPluginInfo::default()
            });
        }
        known
    }

    fn content(tab: Tab, view: View, known: &Known) -> Content {
        let content = Content::new(tab, &view, known, &Report::default(), false);
        // Whatever the tab, each message leads to one act, and each id is there once.
        let mut messages = Vec::new();
        let mut ids = HashSet::new();
        for block in content.sections.iter().flatten() {
            let mut click = |id: &'static str, message| {
                messages.push(message);
                assert!(ids.insert(id), "{id}");
            };
            match block {
                Block::Buttons(buttons) => buttons.iter().for_each(|b| click(b.id, b.message)),
                Block::Rows(rows) => {
                    assert!(!rows.is_empty());
                    for row in rows {
                        match row {
                            Row::Button { button: b, .. } => click(b.id, b.message),
                            Row::Line { ends, .. } => {
                                for end in ends {
                                    if let End::Button(b) = end {
                                        click(b.id, b.message);
                                    }
                                }
                            }
                            Row::Switch { id, message, .. } => click(id, *message),
                        }
                    }
                }
                Block::Title(_) | Block::Text(_) => {}
            }
        }
        messages.sort();
        let all: Vec<_> = (0..content.acts.len()).map(|n| FIRST + n as u8).collect();
        assert_eq!(messages, all);
        content
    }

    fn texts(content: &Content) -> String {
        format!("{:?}", content.sections)
    }

    #[test]
    fn a_test_toast_only_with_debug_logging_and_toasts() {
        let has = |debug, problem: Option<&str>| {
            let mut known = known(0);
            known.states.debug = debug;
            let report = Report {
                parts: vec![Part {
                    name: crate::toasts::FEATURE,
                    problem: problem.map(str::to_owned),
                }],
                ..Report::default()
            };
            Content::new(Tab::General, &View::START, &known, &report, false)
                .acts
                .contains(&Act::TestToast)
        };
        assert!(has(true, None));
        assert!(!has(false, None));
        assert!(!has(true, Some("not found")));
    }

    #[test]
    fn the_plugins_come_from_the_launcher() {
        let mut known = known(2);
        known.states.mine.insert("p1".into());
        known.page.plugins[1].problem = Some("threw\r\n  an error".into());
        known.page.broken.push(BrokenPlugin {
            folder: "bad".into(),
            problem: "no id".into(),
        });
        let all = content(Tab::Plugins, View::START, &known);
        assert_eq!(all.acts.len(), 3 + PLUGINS.len() + 2);
        assert!(all.acts.contains(&Act::Flip(Switch::Mine("p0"))));
        let shown = texts(&all);
        assert!(
            shown.contains("Does things. Version 1.0, by me."),
            "{shown}"
        );
        assert!(
            shown.contains("Not running: threw an error Does"),
            "{shown}"
        );
        assert!(shown.contains("bad is left out: no id"), "{shown}");

        let filter = Filter::On;
        let on = content(
            Tab::Plugins,
            View {
                filter,
                ..View::START
            },
            &known,
        );
        assert!(on.acts.contains(&Act::Flip(Switch::Mine("p1"))));
        assert!(!on.acts.contains(&Act::Flip(Switch::Mine("p0"))));
        assert!(!texts(&on).contains("bad"));

        let header = texts(&content(Tab::General, View::START, &known));
        assert!(header.contains("1 of 2 of your own"), "{header}");
    }

    fn with_settings(json: serde_json::Value) -> Known {
        let mut known = known(2);
        known.page.plugins[1].settings = serde_json::from_value(json).unwrap();
        known
    }

    const OPEN: View = View {
        tab: Some(Tab::Plugins),
        plugin: Some("p1"),
        ..View::START
    };

    #[test]
    fn a_plugin_with_settings_has_a_page_for_them() {
        let known = with_settings(serde_json::json!([
            {"key":"b","type":"bool","label":"Flag","default":true,"value":true},
            {"key":"n","type":"number","label":"Count","default":5,"value":5},
            {"key":"s","type":"select","label":"Few","default":"a","value":"a","options":["a","b"]},
            {"key":"l","type":"select","label":"Many","default":"1","value":"1",
             "options":["1","2","3","4","5"]},
            {"key":"c","type":"color","label":"Tint","default":"#102030","value":"#102030"},
            {"key":"t","type":"string","label":"Words","default":"","value":""},
        ]));
        let list = content(Tab::Plugins, View::START, &known);
        assert!(list.acts.contains(&Act::Configure(Some("p1"))));
        assert!(!list.acts.contains(&Act::Configure(Some("p0"))));

        let mut known = known;
        let values = serde_json::json!({"n": 7, "s": "x", "t": "two\nlines"});
        let values = values.as_object().unwrap().clone();
        known.states.values.insert("p1".into(), values);
        let page = content(Tab::Plugins, OPEN, &known);
        let place = |key| Place { plugin: "p1", key };
        for act in [
            Act::Configure(None),
            Act::AskDefaults,
            Act::Turn(place("b"), Turn::Flip),
            Act::Turn(place("n"), Turn::Down),
            Act::Turn(place("s"), Turn::Pick("b")),
            Act::Turn(place("l"), Turn::Up),
            Act::Turn(place("c"), Turn::Up),
            Act::Edit(place("c")),
            Act::Edit(place("t")),
        ] {
            assert!(page.acts.contains(&act), "{act:?}");
        }
        let shown = texts(&page);
        for says in [
            "Text(\"7\")",
            "The value in config.toml has to be one of: a, b.",
            "Swatch(1056816)",
            "Now: two lines",
        ] {
            assert!(shown.contains(says), "{says}: {shown}");
        }
        let asked = View {
            asked: true,
            ..OPEN
        };
        let sure = content(Tab::Plugins, asked, &known);
        assert!(sure.acts.contains(&Act::Defaults("p1")));

        // One that is gone leads back to the list, and so does a click on the tab.
        known.page.plugins.pop();
        let list = content(Tab::Plugins, OPEN, &known);
        assert!(list.acts.contains(&Act::Show(Filter::All)));
        let mut view = OPEN;
        view.open(Some(Tab::Plugins));
        assert_eq!(view.plugin, None);
    }

    #[test]
    fn settings_that_are_not_known_yet_are_announced() {
        let mut known = with_settings(serde_json::json!([]));
        known.page.plugins[1].settings_note = Some("once it has run".into());
        let list = content(Tab::Plugins, View::START, &known);
        assert!(list.acts.contains(&Act::Configure(Some("p1"))));
        let page = content(Tab::Plugins, OPEN, &known);
        assert_eq!(page.acts, [Act::Configure(None)]);
        assert!(texts(&page).contains("once it has run"));
    }

    #[test]
    fn more_settings_than_messages_are_no_problem() {
        let many: Vec<_> = (0..100)
            .map(|n| {
                serde_json::json!({"key": format!("k{n}"), "type": "color", "label": "C",
                    "default": "#000000", "value": "#000000"})
            })
            .collect();
        let page = content(Tab::Plugins, OPEN, &with_settings(many.into()));
        assert!(page.acts.len() <= ROOM);
        assert!(texts(&page).contains("There is no room for more"));
    }

    #[test]
    fn unsafe_plugins_are_marked() {
        let mut known = known(2);
        known.states.mine.insert("p1".into());
        assert!(!texts(&content(Tab::Plugins, View::START, &known)).contains("[UNSAFE]"));
        let plugin = &mut known.page.plugins[1];
        plugin.is_unsafe = true;
        let shown = texts(&content(Tab::Plugins, View::START, &known));
        assert!(shown.contains("[UNSAFE] Does things."), "{shown}");

        let plugin = &mut known.page.plugins[1];
        plugin.needs_unsafe_approval = true;
        plugin.problem = Some("needs approval: write allow_unsafe = true".into());
        let shown = texts(&content(Tab::Plugins, View::START, &known));
        let says = "[UNSAFE] Not running: needs approval: write allow_unsafe = true. Does things.";
        assert!(shown.contains(says), "{shown}");

        let general = content(Tab::General, View::START, &known);
        assert!(general.acts.contains(&Act::Flip(Switch::UnsafePlugins)));
    }

    #[test]
    fn more_plugins_than_messages_are_no_problem() {
        let full = content(Tab::Plugins, View::START, &known(300));
        assert_eq!(full.acts.len(), ROOM);
        assert!(texts(&full).contains(FULL));
    }

    #[test]
    fn the_banner_is_there_only_when_needed() {
        let mut known = known(0);
        for tab in [Tab::General, Tab::Plugins, Tab::Themes] {
            known.restart = false;
            assert!(!texts(&content(tab, View::START, &known)).contains("Restart needed"));
            known.restart = true;
            assert!(texts(&content(tab, View::START, &known)).contains("Restart needed"));
        }
    }

    #[test]
    fn safe_mode_shows_the_way_out() {
        let known = known(0);
        let resume = Act::Send(Action::ResumeNormal);
        for (safe, tab) in [
            (true, Tab::General),
            (true, Tab::Plugins),
            (false, Tab::General),
        ] {
            let report = Report {
                safe,
                ..Report::default()
            };
            let content = Content::new(tab, &View::START, &known, &report, false);
            assert_eq!(content.acts.contains(&resume), safe);
            assert_eq!(texts(&content).contains("Safe Mode is on"), safe);
        }
    }

    #[test]
    fn a_reset_takes_two_clicks() {
        let known = known(0);
        let first = content(Tab::Backup, View::START, &known);
        assert!(first.acts.contains(&Act::AskReset));
        assert!(!first.acts.contains(&Act::Send(Action::ResetConfig)));
        let asked = View {
            asked: true,
            ..View::START
        };
        let second = content(Tab::Backup, asked, &known);
        assert!(second.acts.contains(&Act::Send(Action::ResetConfig)));
        let mut view = asked;
        view.open(Some(Tab::Backup));
        assert!(!view.asked);
    }

    #[test]
    fn a_mistake_leaves_a_way_out() {
        let mut known = known(1);
        known.states.broken = Some("line 3\nis wrong".into());
        for tab in [Tab::General, Tab::Plugins, Tab::Themes] {
            let content = content(tab, View::START, &known);
            assert!(texts(&content).contains("line 3 is wrong"));
            assert!(content.acts.contains(&Act::Send(Action::OpenConfig)));
            assert!(!content.acts.iter().any(|act| matches!(act, Act::Flip(_))));
        }
        let backup = content(Tab::Backup, View::START, &known);
        assert!(backup.acts.contains(&Act::AskReset));
    }

    #[test]
    fn the_bar_leads_to_every_tab() {
        let known = known(0);
        let content = Content::new(Tab::Themes, &View::START, &known, &Report::default(), true);
        for (tab, ..) in Tab::ALL {
            assert!(content.acts.contains(&Act::Open(tab)));
        }
    }

    #[test]
    fn texts_are_kept_once_and_short() {
        let first = keep("a\tb");
        assert_eq!((first, first.as_ptr()), ("a b", keep("a b").as_ptr()));
        let long = keep(&"\u{e9}".repeat(LONGEST + 1));
        assert_eq!(long.chars().count(), LONGEST + 3);
    }
}
