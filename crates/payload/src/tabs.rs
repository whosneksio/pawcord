//! What the pawcord pages show, as plain data. [`crate::page`] draws it with Phoenix's functions, and does
//! what a click asks for.
//!
//! Nothing here knows a plugin of the user's by name: they all come from the launcher.

use std::collections::HashSet;
use std::sync::Mutex;

use pawcord_plugin_api::catalog::{Clear, PLUGINS};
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

/// A plugin whose settings are shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Subject {
    /// Its place in [`PLUGINS`].
    BuiltIn(usize),
    /// The id of a user plugin.
    Mine(&'static str),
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
    /// The first of two clicks, as [`Self::AskReset`].
    AskRestart,
    /// Shows the settings of a plugin, or the list again.
    Configure(Option<Subject>),
    Turn(Place, Turn),
    /// Opens `config.toml` with this value in it.
    Edit(Place),
    /// The first of two clicks, as [`Self::AskReset`].
    AskDefaults,
    Defaults(&'static str),
    /// The first of two clicks, as [`Self::AskReset`].
    AskClear,
    TestToast,
    /// Opens the editor for Quick CSS.
    EditCss,
}

/// Where the user is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct View {
    /// `None` for Phoenix's own page, on accounts that have it.
    pub tab: Option<Tab>,
    pub filter: Filter,
    /// The plugin whose settings are open.
    pub plugin: Option<Subject>,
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
    /// One of Phoenix's own, before the label.
    pub icon: Option<u16>,
    pub message: u8,
}

/// How something is, as a colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Good,
    Attention,
    Bad,
}

impl Tone {
    /// As 0xRRGGBB. Each can be read on Discord's dark and light backgrounds.
    pub fn colour(self) -> u32 {
        match self {
            Self::Good => 0x23a55a,
            Self::Attention => 0xd9902f,
            Self::Bad => 0xf23f43,
        }
    }
}

/// At the end of a row.
#[derive(Debug)]
pub enum End {
    Button(Button),
    Text(&'static str),
    /// A square in this colour, as 0xRRGGBB.
    Swatch(u32),
    /// Without a text of its own. `name` is for screen readers.
    Switch {
        name: &'static str,
        on: bool,
        message: u8,
    },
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
    /// The head of the page, with a name and a line about it.
    Banner(&'static str, &'static str),
    Title(&'static str),
    Text(&'static str),
    /// A text in the colour of its tone.
    Note(Tone, &'static str),
    /// Next to each other.
    Buttons(Vec<Button>),
    /// In lines of [`COLUMNS`], all of the same width.
    Grid(Vec<Button>),
    /// Below each other, in a box.
    Rows(Vec<Row>),
}

/// How many buttons of a [`Block::Grid`] are next to each other.
pub const COLUMNS: usize = 3;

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

/// Phoenix's "Settings", a gear.
const GEAR: u16 = 0x22a;
/// Phoenix's "Refresh".
const REFRESH: u16 = 0x213;

/// More settings than these are shown in the page, which scrolls, and not in a window over it.
const FIT: usize = 8;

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
        if tab == Tab::General {
            let about = keep(&summary(known));
            content.sections.push(vec![Block::Banner("pawcord", about)]);
        }
        if report.safe && matches!(tab, Tab::General | Tab::Plugins) {
            content.safe_mode_banner();
        }
        match tab {
            Tab::General => content.general(view.asked, known, report),
            Tab::Plugins => content.plugins(view, known),
            Tab::Themes => content.themes(known, report),
            Tab::Backup => content.backup(view.asked, report),
        }
        content
    }

    /// The settings of one plugin, for a window that has the name and the line about it on top already.
    pub fn of_plugin(subject: Subject, asked: bool, known: &Known) -> Self {
        let mut content = Self::default();
        if !content.mistake(known) {
            content.settings(subject, asked, known);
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
            icon: None,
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

    /// As [`Self::button_row`], with a square in the colour of `tone` before the button.
    fn toned_row(
        &mut self,
        id: &'static str,
        texts: [&'static str; 3],
        tone: Tone,
        primary: bool,
        act: Act,
    ) -> Option<Row> {
        let [name, about, label] = texts;
        let button = self.button(id, label, primary, act)?;
        Some(Row::Line {
            name,
            about,
            ends: vec![End::Swatch(tone.colour()), End::Button(button)],
            id,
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

    /// The switch of a plugin, with a gear before it if there is something to set.
    fn plugin_row(
        &mut self,
        id: &'static str,
        [name, about]: [&'static str; 2],
        on: bool,
        switch: Switch,
        settings: Option<Subject>,
    ) -> Option<Row> {
        let Some(subject) = settings else {
            return self.switch(id, name, about, on, switch);
        };
        // Both or none, so that no message is without its button.
        if self.acts.len() + 2 > ROOM {
            return None;
        }
        let gear = keep(&format!("configure-{id}"));
        let gear = Button {
            icon: Some(GEAR),
            ..self.button(gear, "", false, Act::Configure(Some(subject)))?
        };
        let switch = End::Switch {
            name,
            on,
            message: self.message(Act::Flip(switch))?,
        };
        Some(Row::Line {
            id,
            name,
            about,
            ends: vec![End::Button(gear), switch],
        })
    }

    fn safe_mode_banner(&mut self) {
        let texts = [
            "Safe Mode is on",
            "Your own plugins, toasts and the colours of deleted messages are off. The last starts did not go well, or you asked for it.",
            "Resume Normal Mode",
        ];
        let act = Act::Send(Action::ResumeNormal);
        let row = self.toned_row("resume-normal", texts, Tone::Attention, true, act);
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
            let act = Act::Send(Action::Restart);
            let row = self.toned_row("restart-now", texts, Tone::Attention, true, act);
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
        let act = Act::Send(Action::OpenConfig);
        let row = self.toned_row("mistake", texts, Tone::Bad, true, act);
        let about = "The switches are back once it is put right. Backup & Diagnostics has a reset.";
        self.sections.push(vec![
            Block::Rows(row.into_iter().collect()),
            Block::Text(about),
        ]);
        true
    }

    /// Whether pawcord works, and what doesn't.
    fn status(&mut self, known: &Known, report: &Report) {
        let states = &known.states;
        let mut bad = states.broken.is_some();
        let mut rows = Vec::new();
        // In Safe Mode, none of the user's plugins runs, and the banner says so.
        let stopped = if report.safe {
            0
        } else {
            let mine = known.page.plugins.iter();
            mine.filter(|p| states.mine.contains(&p.id) && p.problem.is_some())
                .count()
        };
        let left_out = known.page.broken.len();
        if states.broken.is_none() && stopped + left_out > 0 {
            bad = true;
            let mut about = Vec::new();
            if stopped > 0 {
                about.push(format!("Not running: {stopped}."));
            }
            if left_out > 0 {
                about.push(format!("Left out: {left_out}."));
            }
            let texts = ["Your Plugins", keep(&about.join(" ")), "Details"];
            let act = Act::Open(Tab::Plugins);
            rows.extend(self.toned_row("see-plugins", texts, Tone::Bad, false, act));
        }
        let off: Vec<_> = report
            .parts
            .iter()
            .filter(|part| part.problem.is_some())
            .map(|part| part.name)
            .collect();
        if !off.is_empty() {
            bad = true;
            let about = keep(&format!("Off: {}.", off.join(", ")));
            let texts = ["Discord Features", about, "Details"];
            let act = Act::Open(Tab::Backup);
            rows.extend(self.toned_row("see-diagnostics", texts, Tone::Bad, false, act));
        }

        let (tone, says) = if bad {
            (Tone::Bad, "■ Something is not working")
        } else if known.restart || report.safe {
            (Tone::Attention, "■ Needs your attention")
        } else {
            (Tone::Good, "■ Everything is working")
        };
        let mut section = vec![Block::Note(tone, says)];
        if !rows.is_empty() {
            section.push(Block::Rows(rows));
        }
        self.sections.push(section);
    }

    fn quick_actions(&mut self, asked: bool) {
        let (restart, act) = if asked {
            ("Yes, Restart", Act::Send(Action::Restart))
        } else {
            ("Restart Discord", Act::AskRestart)
        };
        let send = Act::Send;
        // The icons are those that Phoenix has on its own buttons and pages about something alike.
        let buttons = [
            ("restart", restart, REFRESH, act),
            ("manage-plugins", "Plugins", 0x22a, Act::Open(Tab::Plugins)),
            ("change-theme", "Themes", 0x1b5, Act::Open(Tab::Themes)),
            (
                "open-config",
                "Edit Config",
                0x1ec,
                send(Action::OpenConfig),
            ),
            (
                "open-plugins",
                "Plugins Folder",
                0x17e,
                send(Action::OpenPlugins),
            ),
            ("open-logs", "Logs Folder", 0x177, send(Action::OpenLogs)),
        ];
        let buttons = buttons
            .into_iter()
            .filter_map(|(id, label, icon, act)| {
                let button = self.button(id, label, asked && id == "restart", act)?;
                Some(Button {
                    icon: Some(icon),
                    ..button
                })
            })
            .collect();
        let below = if asked {
            Block::Note(
                Tone::Attention,
                "Are you sure? Discord ends at once. A message that you are writing may be lost.",
            )
        } else {
            Block::Text(
                "New plugins in the folder are found with Reload Plugins, on the page Plugins.",
            )
        };
        self.sections.push(vec![
            Block::Title("Quick Actions"),
            Block::Grid(buttons),
            below,
        ]);
    }

    fn general(&mut self, asked: bool, known: &Known, report: &Report) {
        let states = &known.states;
        self.restart_banner(known);
        self.status(known, report);
        let broken = self.mistake(known);
        self.quick_actions(asked);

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
            let mut section = vec![
                Block::Title("Settings"),
                Block::Rows(debug.into_iter().chain(test).chain(all).collect()),
            ];
            if states.unsafe_plugins {
                section.push(Block::Note(
                    Tone::Bad,
                    "■ Unsafe plugins are allowed. One that you approve can take over your account.",
                ));
            }
            self.sections.push(section);
        }
    }

    fn plugins(&mut self, view: &View, known: &Known) {
        let filter = view.filter;
        self.restart_banner(known);
        if self.mistake(known) {
            return;
        }
        if let Some(subject) = view.plugin
            && let Some((name, about)) = head(subject, known)
        {
            let back = self.button("back", "← Back to Plugins", false, Act::Configure(None));
            let mut section = vec![Block::Buttons(back.into_iter().collect())];
            section.push(Block::Title(name));
            if !about.is_empty() {
                section.push(Block::Text(about));
            }
            self.sections.push(section);
            return self.settings(subject, view.asked, known);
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
                let texts = [plugin.name, plugin.about];
                let settings = plugin.clear.is_some().then_some(Subject::BuiltIn(place));
                rows.extend(self.plugin_row(plugin.name, texts, on, switch, settings));
            }
        }
        let mut section = vec![
            Block::Title("Built-in"),
            Block::Text("A switch works at once, unless it says otherwise."),
        ];
        section.push(rows_or(rows, "None of them."));
        self.sections.push(section);

        let mut section = vec![Block::Title("Your Plugins")];
        let act = Act::Send(Action::ReloadPlugins);
        if let Some(reload) = self.button("reload-plugins", "Reload Plugins", false, act) {
            section.push(Block::Buttons(vec![Button {
                icon: Some(REFRESH),
                ..reload
            }]));
        }
        let mine = &known.page.plugins;
        if mine.is_empty() && known.page.broken.is_empty() {
            section.push(Block::Text(
                "There are none yet. Each is a folder in the plugins folder. A new one is found when you reload them.",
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
            let texts = [keep(&plugin.name), keep(&about)];
            let has_settings = !plugin.settings.is_empty() || plugin.settings_note.is_some();
            let settings = has_settings.then_some(Subject::Mine(id));
            match self.plugin_row(row_id, texts, on, switch, settings) {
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

    /// What can be set for one plugin. Its name and the line about it are above that already.
    fn settings(&mut self, subject: Subject, asked: bool, known: &Known) {
        match subject {
            Subject::BuiltIn(place) => {
                let clear = PLUGINS.get(place).and_then(|plugin| plugin.clear.as_ref());
                if let Some(clear) = clear {
                    self.clear(clear, asked);
                }
            }
            Subject::Mine(id) => {
                if let Some(plugin) = known.page.plugins.iter().find(|p| p.id == id) {
                    self.mine(id, plugin, asked, known);
                }
            }
        }
    }

    fn clear(&mut self, clear: &Clear, asked: bool) {
        let (label, act) = if asked {
            ("Yes, Clear", Act::Send(clear.action))
        } else {
            ("Clear", Act::AskClear)
        };
        let texts = [clear.name, clear.about, label];
        let row = self.button_row("clear", texts, asked, act);
        let mut section = vec![Block::Rows(row.into_iter().collect())];
        if asked {
            section.push(Block::Note(
                Tone::Attention,
                "Are you sure? This cannot be undone.",
            ));
        }
        self.sections.push(section);
    }

    fn mine(&mut self, id: &'static str, plugin: &UserPluginInfo, asked: bool, known: &Known) {
        let mut section = Vec::new();
        let on = known.states.mine.contains(&plugin.id);
        if !on {
            section.push(Block::Text(
                "The plugin is off. What you set counts once it is on.",
            ));
        } else if let Some(problem) = &plugin.problem {
            let text = format!("Not running: {}", clean(problem, PROBLEM));
            section.push(Block::Text(keep(&text)));
        }
        // First, so that there is a message left for it. It stands below the settings.
        let (label, act) = if asked {
            ("Yes, Reset", Act::Defaults(id))
        } else {
            ("Reset to defaults", Act::AskDefaults)
        };
        let reset = (!plugin.settings.is_empty())
            .then(|| self.button("defaults", label, asked, act))
            .flatten();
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
        if let Some(reset) = reset {
            section.push(Block::Buttons(vec![reset]));
        }
        if asked {
            section.push(Block::Text(
                "Are you sure? This takes the plugin's own values out of config.toml.",
            ));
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

    fn themes(&mut self, known: &Known, report: &Report) {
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
        if has_own_colours(&states.theme) {
            section.push(Block::Text(
                "config.toml also has colours of your own, which go over any of these.",
            ));
        }
        self.sections.push(section);
        self.quick_css(known, report);
    }

    fn quick_css(&mut self, known: &Known, report: &Report) {
        let quick = &known.quick;
        let on = known.states.theme.quick_css;
        let about = "Your own colours from quick.css, over any theme. Works at once.";
        let switch = self.switch("quick-css", "Enable Quick CSS", about, on, Switch::QuickCss);
        let mut ends = Vec::new();
        if quick.editor {
            let edit = self.button("quick-css-edit", "Edit Quick CSS", true, Act::EditCss);
            ends.extend(edit.map(End::Button));
        }
        let open = Act::Send(Action::OpenQuickCss);
        let open = self.button("quick-css-open", "Open File", false, open);
        ends.extend(open.map(End::Button));
        let file = Row::Line {
            id: "quick-css-file-row",
            name: "Your Colours",
            about: if quick.editor {
                "Edit them here, or open the file in your own editor. It counts as soon as you save it."
            } else {
                "Opens quick.css in your own editor. It counts as soon as you save it."
            },
            ends,
        };
        let mut section = vec![
            Block::Title("Quick CSS"),
            Block::Rows(switch.into_iter().chain([file]).collect()),
        ];
        if report.safe {
            let why = "Not in Safe Mode.";
            section.push(Block::Note(Tone::Attention, why));
        } else if !quick.live {
            let why =
                "It does not work with this Discord. Backup & Diagnostics says what is missing.";
            section.push(Block::Note(Tone::Bad, why));
        } else if let Some((tone, line)) = &quick.line {
            section.push(Block::Note(*tone, keep(line)));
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

/// The name of a plugin and the line about it. `None` if it is gone.
pub fn head(subject: Subject, known: &Known) -> Option<(&'static str, &'static str)> {
    match subject {
        Subject::BuiltIn(place) => {
            let plugin = PLUGINS.get(place)?;
            Some((plugin.name, plugin.about))
        }
        Subject::Mine(id) => {
            let plugin = known.page.plugins.iter().find(|p| p.id == id)?;
            Some((keep(&plugin.name), keep(&plugin.about)))
        }
    }
}

/// Whether the settings of this plugin have room in a window that does not scroll.
pub fn fits(subject: Subject, known: &Known) -> bool {
    match subject {
        Subject::BuiltIn(_) => true,
        Subject::Mine(id) => {
            let plugin = known.page.plugins.iter().find(|p| p.id == id);
            plugin.is_some_and(|plugin| plugin.settings.len() <= FIT)
        }
    }
}

/// The version and, if the settings can be read, how many plugins are on.
fn summary(known: &Known) -> String {
    let mut text = concat!("Version ", env!("CARGO_PKG_VERSION")).to_owned();
    let (states, mine) = (&known.states, &known.page.plugins);
    if states.broken.is_none() {
        let on = states.plugins.iter().filter(|on| **on).count()
            + mine.iter().filter(|p| states.mine.contains(&p.id)).count();
        let all = PLUGINS.len() + mine.len();
        text += &format!(", {on} of {all} plugins on");
    }
    text
}

/// Whether there is more in it than a preset.
fn has_own_colours(theme: &Theme) -> bool {
    let preset_only = Theme {
        preset: theme.preset,
        ..Theme::default()
    };
    theme.before_start() != preset_only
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
        checked(Content::new(tab, &view, known, &Report::default(), false))
    }

    fn checked(content: Content) -> Content {
        // Whatever the tab, each message leads to one act, and each id is there once.
        let mut messages = Vec::new();
        let mut ids = HashSet::new();
        for block in content.sections.iter().flatten() {
            let mut click = |id: &'static str, message| {
                messages.push(message);
                assert!(ids.insert(id), "{id}");
            };
            match block {
                Block::Buttons(buttons) | Block::Grid(buttons) => {
                    buttons.iter().for_each(|b| click(b.id, b.message))
                }
                Block::Rows(rows) => {
                    assert!(!rows.is_empty());
                    for row in rows {
                        match row {
                            Row::Button { button: b, .. } => click(b.id, b.message),
                            Row::Line { id, ends, .. } => {
                                for end in ends {
                                    match end {
                                        End::Button(b) => click(b.id, b.message),
                                        End::Switch { message, .. } => click(id, *message),
                                        End::Text(_) | End::Swatch(_) => {}
                                    }
                                }
                            }
                            Row::Switch { id, message, .. } => click(id, *message),
                        }
                    }
                }
                Block::Title(_) | Block::Text(_) | Block::Note(..) | Block::Banner(..) => {}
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
        assert_eq!(all.acts.len(), 3 + PLUGINS.len() + 1 + 1 + 2);
        assert!(all.acts.contains(&Act::Send(Action::ReloadPlugins)));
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

        known.states.plugins = [false; PLUGINS.len()];
        let header = texts(&content(Tab::General, View::START, &known));
        let says = format!("1 of {} plugins on", PLUGINS.len() + 2);
        assert!(header.contains(&says), "{header}");
    }

    fn with_settings(json: serde_json::Value) -> Known {
        let mut known = known(2);
        known.page.plugins[1].settings = serde_json::from_value(json).unwrap();
        known
    }

    const P1: Subject = Subject::Mine("p1");

    const OPEN: View = View {
        tab: Some(Tab::Plugins),
        plugin: Some(P1),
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
        assert!(list.acts.contains(&Act::Configure(Some(P1))));
        assert!(
            !list
                .acts
                .contains(&Act::Configure(Some(Subject::Mine("p0"))))
        );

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
    fn a_plugin_with_settings_has_a_gear_before_its_switch() {
        let known = with_settings(serde_json::json!([
            {"key":"b","type":"bool","label":"Flag","default":true,"value":true},
        ]));
        let list = content(Tab::Plugins, View::START, &known);
        let rows: Vec<_> = list
            .sections
            .iter()
            .flatten()
            .filter_map(|block| match block {
                Block::Rows(rows) => Some(rows),
                _ => None,
            })
            .flatten()
            .collect();
        // One for each plugin, and nothing else.
        assert_eq!(rows.len(), PLUGINS.len() + 2);
        let geared: Vec<_> = rows
            .iter()
            .filter_map(|row| match row {
                Row::Line { name, ends, .. } => match ends[..] {
                    [End::Button(gear), End::Switch { on, .. }] => {
                        assert_eq!((gear.icon, gear.label), (Some(GEAR), ""));
                        Some((*name, on))
                    }
                    _ => panic!("{ends:?}"),
                },
                _ => None,
            })
            .collect();
        assert_eq!(geared.len(), 2, "{geared:?}");
        assert_eq!((geared[0].0, geared[1].0), ("MessageLogger", "Plugin 1"));
    }

    #[test]
    fn a_window_has_the_same_settings_without_a_way_back() {
        let mut known = with_settings(serde_json::json!([
            {"key":"b","type":"bool","label":"Flag","default":true,"value":true},
        ]));
        let window = |asked, known: &Known| checked(Content::of_plugin(P1, asked, known));
        let flip = Act::Turn(
            Place {
                plugin: "p1",
                key: "b",
            },
            Turn::Flip,
        );
        assert_eq!(window(false, &known).acts, [Act::AskDefaults, flip]);
        assert_eq!(window(true, &known).acts, [Act::Defaults("p1"), flip]);
        assert_eq!(head(P1, &known), Some(("Plugin 1", "Does things.")));
        assert!(fits(P1, &known));

        let one = known.page.plugins[1].settings[0].clone();
        known.page.plugins[1].settings = vec![one; FIT + 1];
        assert!(!fits(P1, &known));

        known.states.broken = Some("line 3".into());
        assert_eq!(window(false, &known).acts, [Act::Send(Action::OpenConfig)]);
        known.states.broken = None;
        known.page.plugins.pop();
        assert!(window(false, &known).acts.is_empty());
        assert_eq!(head(P1, &known), None);
    }

    #[test]
    fn clearing_a_history_takes_two_clicks() {
        let known = known(0);
        let place = PLUGINS.iter().position(|p| p.name == "MessageLogger");
        let logger = Subject::BuiltIn(place.unwrap());
        let list = content(Tab::Plugins, View::START, &known);
        assert!(list.acts.contains(&Act::Configure(Some(logger))));
        let acts = |asked| checked(Content::of_plugin(logger, asked, &known)).acts;
        assert_eq!(acts(false), [Act::AskClear]);
        assert_eq!(acts(true), [Act::Send(Action::ClearMessages)]);
        // Also without the window.
        let view = View {
            tab: Some(Tab::Plugins),
            plugin: Some(logger),
            ..View::START
        };
        let page = content(Tab::Plugins, view, &known);
        assert_eq!(page.acts, [Act::Configure(None), Act::AskClear]);
    }

    #[test]
    fn settings_that_are_not_known_yet_are_announced() {
        let mut known = with_settings(serde_json::json!([]));
        known.page.plugins[1].settings_note = Some("once it has run".into());
        let list = content(Tab::Plugins, View::START, &known);
        assert!(list.acts.contains(&Act::Configure(Some(P1))));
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
    fn the_status_says_what_is_wrong() {
        let good = "Everything is working";
        let look = "Needs your attention";
        let bad = "Something is not working";
        let status = |known: &Known, report: &Report| {
            texts(&Content::new(
                Tab::General,
                &View::START,
                known,
                report,
                false,
            ))
        };
        let fine = Report::default();
        let mut known = known(2);
        // The problem of a plugin that is off is none.
        known.page.plugins[1].problem = Some("threw".into());
        assert!(status(&known, &fine).contains(good));

        known.restart = true;
        assert!(status(&known, &fine).contains(look));
        known.states.mine.insert("p1".into());
        let shown = status(&known, &fine);
        assert!(
            shown.contains(bad) && shown.contains("Not running: 1."),
            "{shown}"
        );
        let safe = Report {
            safe: true,
            ..Report::default()
        };
        let shown = status(&known, &safe);
        assert!(
            shown.contains(look) && !shown.contains("Not running"),
            "{shown}"
        );

        let off = Report {
            parts: vec![Part {
                name: "toasts",
                problem: Some("not found".into()),
            }],
            ..Report::default()
        };
        let shown = status(&Known::default(), &off);
        assert!(
            shown.contains(bad) && shown.contains("Off: toasts."),
            "{shown}"
        );

        let mut known = Known::default();
        known.page.broken.push(BrokenPlugin {
            folder: "bad".into(),
            problem: "no id".into(),
        });
        let shown = status(&known, &fine);
        assert!(
            shown.contains(bad) && shown.contains("Left out: 1."),
            "{shown}"
        );
        let mut known = Known::default();
        known.states.broken = Some("line 3".into());
        assert!(status(&known, &fine).contains(bad));
    }

    #[test]
    fn the_general_page_leads_to_the_others() {
        let general = content(Tab::General, View::START, &known(0));
        assert!(general.acts.contains(&Act::Open(Tab::Plugins)));
        assert!(general.acts.contains(&Act::Open(Tab::Themes)));
    }

    #[test]
    fn the_banner_comes_first() {
        let mut known = known(0);
        known.restart = true;
        let report = Report {
            safe: true,
            ..Report::default()
        };
        let general = Content::new(Tab::General, &View::START, &known, &report, false);
        assert!(matches!(general.sections[0][..], [Block::Banner(..)]));
        // Without switches to read, there is nothing to count.
        known.states.broken = Some("line 3".into());
        assert!(!texts(&content(Tab::General, View::START, &known)).contains("plugins on"));
    }

    #[test]
    fn allowed_unsafe_plugins_are_warned_about() {
        let mut known = known(0);
        let says = "Unsafe plugins are allowed";
        assert!(!texts(&content(Tab::General, View::START, &known)).contains(says));
        known.states.unsafe_plugins = true;
        assert!(texts(&content(Tab::General, View::START, &known)).contains(says));
    }

    #[test]
    fn quick_css_has_an_editor_only_if_phoenix_has_one() {
        let mut known = known(0);
        let shown = |known: &Known| {
            let content = content(Tab::Themes, View::START, known);
            (content.acts.clone(), texts(&content))
        };
        let open = Act::Send(Action::OpenQuickCss);
        let flip = Act::Flip(Switch::QuickCss);
        let (acts, text) = shown(&known);
        assert!(acts.contains(&open) && acts.contains(&flip) && !acts.contains(&Act::EditCss));
        assert!(text.contains("does not work with this Discord"), "{text}");

        known.quick.live = true;
        let (acts, text) = shown(&known);
        assert!(acts.contains(&open) && !acts.contains(&Act::EditCss));
        assert!(!text.contains("does not work"), "{text}");

        known.quick.editor = true;
        known.quick.line = Some((Tone::Good, "Applied (2 tokens)".to_owned()));
        // It is not one of the colours in config.toml.
        known.states.theme.quick_css = true;
        let (acts, text) = shown(&known);
        assert!(acts.contains(&open) && acts.contains(&Act::EditCss));
        assert!(text.contains("Applied (2 tokens)"), "{text}");
        assert!(!text.contains("colours of your own, which"), "{text}");

        let report = Report {
            safe: true,
            ..Report::default()
        };
        let safe = Content::new(Tab::Themes, &View::START, &known, &report, false);
        assert!(texts(&safe).contains("Not in Safe Mode"));
    }

    #[test]
    fn a_restart_takes_two_clicks() {
        let known = known(0);
        let restart = Act::Send(Action::Restart);
        let first = content(Tab::General, View::START, &known);
        assert!(first.acts.contains(&Act::AskRestart));
        assert!(!first.acts.contains(&restart));
        let asked = View {
            asked: true,
            ..View::START
        };
        assert!(content(Tab::General, asked, &known).acts.contains(&restart));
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
