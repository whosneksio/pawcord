//! What the pawcord pages show, as plain data. [`crate::page`] draws it with Phoenix's functions, and does
//! what a click asks for.
//!
//! Nothing here knows a plugin of the user's by name: they all come from the launcher.

use std::collections::HashSet;
use std::sync::Mutex;

use pawcord_plugin_api::catalog::{Clear, PLUGINS};
use pawcord_plugin_api::page::{Action, SettingInfo};
use pawcord_plugin_api::setting::{Kind, Setting, colour};
use pawcord_plugin_api::theme::{Preset, Theme};

use crate::knobs::{Place, Turn, Values, is_edited, is_typed, shown, text_of};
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
    /// Opens the editor for this value.
    EditHere(Place),
    /// The first of two clicks, as [`Self::AskReset`].
    AskDefaults,
    Defaults(Subject),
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

/// A text field, whose text is in [`crate::editor::form`].
#[derive(Debug)]
pub struct Input {
    pub key: &'static str,
    pub label: &'static str,
    /// Seen while the field is empty.
    pub hint: &'static str,
    /// Whether it can be changed now.
    pub live: bool,
    pub setting: Setting,
}

/// An activity, about as Discord shows it.
#[derive(Debug, Default)]
pub struct Card {
    pub kind: &'static str,
    pub name: &'static str,
    pub lines: Vec<&'static str>,
    pub timer: Option<&'static str>,
    pub buttons: Vec<&'static str>,
    /// Links to the large and the small one.
    pub pictures: [Option<&'static str>; 2],
}

#[derive(Debug)]
pub enum Block {
    /// The head of the page, with a name, a line about it and the link to the user's picture behind them.
    Banner(&'static str, &'static str, Option<&'static str>),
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
    /// Next to each other. Only in the window, and only if it has text fields.
    Inputs(Vec<Input>),
    Card(Card),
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
    /// Whether there are text fields.
    form: bool,
    /// Whether there is an editor for a single value.
    editor: bool,
}

/// Phoenix's "Settings", a gear.
const GEAR: u16 = 0x22a;
/// Phoenix's "Refresh".
const REFRESH: u16 = 0x213;

/// What stands next to each other in the window with the settings of CustomRPC, from the top.
const CUSTOM_RPC: [&[&str]; 14] = [
    &["application_id", "name"],
    &["type"],
    &["stream_url"],
    &["details", "details_url"],
    &["state", "state_url"],
    &["party_size", "party_max"],
    &["timer"],
    &["start", "end"],
    &["large_image", "large_text"],
    &["large_url"],
    &["small_image", "small_text"],
    &["small_url"],
    &["button1_text", "button1_url"],
    &["button2_text", "button2_url"],
];
/// Characters of a line about a setting that have room in its empty text field.
const HINT: usize = 60;

const FULL: &str = "There is no room for more. config.toml has switches for all of them.";

/// So many of the user's themes have a switch, which leaves room for all else.
const MOST_THEMES: usize = 100;
const FULL_THEMES: &str =
    "There is no room for more. Any other can be set in config.toml, as css below [theme].";
const NOT_LIVE: &str =
    "It does not work with this Discord. Backup & Diagnostics says what is missing.";

impl Content {
    /// `bar` if the tabs have no rows of their own in the sidebar.
    pub fn new(tab: Tab, view: &View, known: &Known, report: &Report, bar: bool) -> Self {
        let mut content = Self {
            editor: has_editor(known),
            ..Self::default()
        };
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
            // Not in Safe Mode, which has to work whatever the picture does to Phoenix.
            let picture = known.page.banner.as_deref().filter(|_| !report.safe);
            let banner = Block::Banner("pawcord", about, picture.map(keep));
            content.sections.push(vec![banner]);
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
    pub fn of_plugin(subject: Subject, asked: bool, known: &Known, form: bool) -> Self {
        let mut content = Self {
            form,
            editor: has_editor(known),
            ..Self::default()
        };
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
                let has_settings = plugin.clear.is_some() || !(plugin.settings)().is_empty();
                let settings = has_settings.then_some(Subject::BuiltIn(place));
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
                let Some(plugin) = PLUGINS.get(place) else {
                    return;
                };
                if let Some(clear) = &plugin.clear {
                    self.clear(clear, asked);
                }
                let settings = (plugin.settings)();
                if !settings.is_empty() {
                    let on = known.states.plugins[place];
                    self.values(subject, &settings, state_of(on, None), None, asked, known);
                }
            }
            Subject::Mine(id) => {
                if let Some(plugin) = known.page.plugins.iter().find(|p| p.id == id) {
                    let on = known.states.mine.contains(id);
                    let state = state_of(on, plugin.problem.as_deref());
                    let note = plugin.settings_note.as_deref();
                    self.values(subject, &plugin.settings, state, note, asked, known);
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

    /// All that can be set for a plugin, below `state` and above `note`.
    fn values(
        &mut self,
        plugin: Subject,
        settings: &[SettingInfo],
        state: Option<Block>,
        note: Option<&str>,
        asked: bool,
        known: &Known,
    ) {
        let mut section: Vec<_> = state.into_iter().collect();
        // First, so that there is a message left for it. It stands below the settings.
        let (label, act) = if asked {
            ("Yes, Reset", Act::Defaults(plugin))
        } else {
            ("Reset to defaults", Act::AskDefaults)
        };
        let reset = (!settings.is_empty())
            .then(|| self.button("defaults", label, asked, act))
            .flatten();
        let values = known.states.values_of(plugin);
        let full = if self.form {
            self.form(plugin, settings, values, &known.page.pictures, &mut section)
        } else {
            let rows: Vec<_> = settings
                .iter()
                .map_while(|info| self.setting(plugin, info, values))
                .collect();
            let full = rows.len() < settings.len();
            if !rows.is_empty() {
                section.push(Block::Rows(rows));
            }
            full
        };
        if full {
            section.push(Block::Text(
                "There is no room for more. The others can be set in config.toml.",
            ));
        }
        if let Some(note) = note {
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

    /// As [`Self::setting`] for each, but with text fields. Says whether something was left out.
    fn form(
        &mut self,
        plugin: Subject,
        settings: &[SettingInfo],
        values: Option<&Values>,
        pictures: &[Option<String>; 2],
        section: &mut Vec<Block>,
    ) -> bool {
        let find = |key: &str| settings.iter().find(|info| info.key == key);
        let activity = Activity {
            settings,
            values,
            pictures,
        };
        let lines: Vec<Vec<&SettingInfo>> = if is_custom_rpc(plugin) {
            // Those that count for nothing now are left out.
            let is_custom = activity.text("timer") == "custom";
            let counts = |line: &&&[&str]| is_custom || line[0] != "start";
            section.push(Block::Card(activity.card()));
            let lines = CUSTOM_RPC.iter().filter(counts);
            lines
                .map(|line| line.iter().filter_map(|key| find(key)).collect())
                .collect()
        } else {
            settings.iter().map(|info| vec![info]).collect()
        };
        for line in lines {
            if line.iter().all(|info| is_typed(&info.setting)) {
                let about = |info: &SettingInfo| clean(&info.setting.description, LONGEST);
                let mut long = Vec::new();
                let inputs = line.iter().map(|info| {
                    let about = about(info);
                    let default = &info.setting.default;
                    let hint = match info.setting.kind {
                        Kind::Number if about.is_empty() => default.to_string(),
                        _ if about.chars().count() > HINT => {
                            long.push(Block::Text(keep(&about)));
                            String::new()
                        }
                        _ => about,
                    };
                    let live = info.key != "stream_url"
                        || !is_custom_rpc(plugin)
                        || activity.text("type") == "streaming";
                    Input {
                        key: keep(&info.key),
                        label: keep(&info.setting.label),
                        hint: keep(&hint),
                        live,
                        setting: info.setting.clone(),
                    }
                });
                section.push(Block::Inputs(inputs.collect()));
                section.append(&mut long);
                continue;
            }
            for info in line {
                // In a row, buttons would leave no room for the name in the narrow window.
                if info.setting.kind == Kind::Select {
                    let Some(grid) = self.options(plugin, info, values) else {
                        return true;
                    };
                    section.push(Block::Text(keep(&info.setting.label)));
                    if !info.setting.description.is_empty() {
                        section.push(Block::Text(keep(&info.setting.description)));
                    }
                    section.push(grid);
                    continue;
                }
                let Some(row) = self.setting(plugin, info, values) else {
                    return true;
                };
                match section.last_mut() {
                    Some(Block::Rows(rows)) => rows.push(row),
                    _ => section.push(Block::Rows(vec![row])),
                }
            }
        }
        false
    }

    /// All options of a setting, as buttons of the same width.
    fn options(
        &mut self,
        plugin: Subject,
        info: &SettingInfo,
        values: Option<&Values>,
    ) -> Option<Block> {
        let key = keep(&info.key);
        let (now, _) = shown(info, values);
        let mut buttons = Vec::new();
        for option in &info.setting.options {
            let act = Act::Turn(Place { plugin, key }, Turn::Pick(keep_exact(option)));
            let id = keep(&format!("pick-{key}-{option}"));
            buttons.push(self.button(id, keep(&capital(option)), now == option.as_str(), act)?);
        }
        Some(Block::Grid(buttons))
    }

    /// `None` if there are not enough messages left for all of its buttons.
    fn setting(
        &mut self,
        plugin: Subject,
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
            Kind::String | Kind::List => vec![self.edit(id("edit"), place, setting)?],
            Kind::Number => {
                let number = keep(&value.to_string());
                let mut ends = self.around(place, ["-", "+"], vec![End::Text(number)])?;
                ends.push(self.edit(id("edit"), place, setting)?);
                ends
            }
            Kind::Color => {
                let swatch = End::Swatch(colour(text).unwrap_or_default());
                let mut ends =
                    self.around(place, ["<", ">"], vec![swatch, End::Text(keep(text))])?;
                ends.push(self.edit(id("edit"), place, setting)?);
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

    fn edit(&mut self, id: &'static str, place: Place, setting: &Setting) -> Option<End> {
        let (label, act) = if self.editor && is_edited(setting) {
            ("Edit", Act::EditHere(place))
        } else {
            ("Edit in config.toml", Act::Edit(place))
        };
        let button = self.button(id, label, false, act)?;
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
        self.css_themes(known, report);
        self.quick_css(known, report);
    }

    /// The files in the user's folder with themes.
    fn css_themes(&mut self, known: &Known, report: &Report) {
        let quick = &known.quick;
        let chosen = known.states.theme.css.as_deref();
        let mut section = vec![
            Block::Title("Your Themes"),
            Block::Text(
                "CSS files from the folder themes. One at a time, over the theme above. They work at once, also when you save a file.",
            ),
        ];
        let works = quick.live && !report.safe;
        if works {
            // One that is gone can still be turned off.
            let gone = chosen.filter(|chosen| quick.themes.iter().all(|name| name != chosen));
            let names = quick.themes.iter().map(String::as_str);
            let rows: Vec<_> = gone
                .into_iter()
                .chain(names.take(MOST_THEMES))
                .filter_map(|file| {
                    let id = keep(&format!("theme-file-{file}"));
                    let name = file.rsplit_once('.').map_or(file, |(name, _)| name);
                    let switch = Switch::Css(keep_exact(file));
                    self.switch(id, keep(name), keep(file), chosen == Some(file), switch)
                })
                .collect();
            section.push(if rows.is_empty() {
                Block::Text(
                    "There are none yet. Put a .css file into the folder, and it shows up here.",
                )
            } else {
                Block::Rows(rows)
            });
            if quick.themes.len() > MOST_THEMES {
                section.push(Block::Text(FULL_THEMES));
            }
        }
        let open = Act::Send(Action::OpenThemes);
        let open = self.button("themes-open", "Themes Folder", false, open);
        section.push(Block::Buttons(open.into_iter().collect()));
        if report.safe {
            section.push(Block::Note(Tone::Attention, "Not in Safe Mode."));
        } else if !works {
            section.push(Block::Note(Tone::Bad, NOT_LIVE));
        } else if let Some((tone, line)) = &quick.theme_line {
            section.push(Block::Note(*tone, keep(line)));
        }
        self.sections.push(section);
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
            section.push(Block::Note(Tone::Bad, NOT_LIVE));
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

/// Without it, as in Safe Mode, values are only shown, with a button for `config.toml`.
fn has_editor(known: &Known) -> bool {
    known.quick.live && known.quick.editor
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

fn is_custom_rpc(subject: Subject) -> bool {
    matches!(subject, Subject::BuiltIn(place) if PLUGINS[place].name == "CustomRPC")
}

/// The key and the text of each text field that the settings of this plugin can have.
pub fn input_texts(subject: Subject, known: &Known) -> Vec<(&'static str, String)> {
    let built_in;
    let settings = match subject {
        Subject::BuiltIn(place) => {
            built_in = (PLUGINS[place].settings)();
            &built_in[..]
        }
        Subject::Mine(id) => {
            let plugin = known.page.plugins.iter().find(|p| p.id == id);
            plugin.map_or(&[][..], |plugin| &plugin.settings)
        }
    };
    let values = known.states.values_of(subject);
    settings
        .iter()
        .filter(|info| is_typed(&info.setting))
        .map(|info| (keep(&info.key), text_of(info, values)))
        .collect()
}

/// The settings of CustomRPC that decide about its pictures: the large one, the small one, and whose they are.
pub const PICTURES: [&str; 3] = ["large_image", "small_image", "application_id"];

/// What is set for CustomRPC.
struct Activity<'a> {
    settings: &'a [SettingInfo],
    values: Option<&'a Values>,
    pictures: &'a [Option<String>; 2],
}

impl Activity<'_> {
    fn value(&self, key: &str) -> Option<pawcord_plugin_api::Value> {
        let info = self.settings.iter().find(|info| info.key == key)?;
        Some(shown(info, self.values).0)
    }

    fn text(&self, key: &str) -> String {
        let value = self.value(key);
        let text = value.as_ref().and_then(|value| value.as_str());
        clean(text.unwrap_or_default(), PREVIEW)
    }

    fn number(&self, key: &str) -> u64 {
        self.value(key)
            .and_then(|value| value.as_u64())
            .unwrap_or_default()
    }

    fn card(&self) -> Card {
        let name = self.text("name");
        if name.trim().is_empty() {
            return Card {
                kind: "Preview",
                name: "Nothing is shown without an Application Name.",
                ..Card::default()
            };
        }
        let kind = match self.text("type").as_str() {
            "streaming" => "Streaming".to_owned(),
            "listening" => format!("Listening to {name}"),
            "watching" => format!("Watching {name}"),
            "competing" => format!("Competing in {name}"),
            _ => "Playing".to_owned(),
        };
        let (size, most) = (self.number("party_size"), self.number("party_max"));
        let mut state = self.text("state");
        if size > 0 && most > 0 {
            state = format!("{state} ({size} of {most})");
        }
        let lines = [self.text("details"), state];
        let buttons = [1, 2].into_iter().filter(|number| {
            let is_set = |part| !self.text(&format!("button{number}_{part}")).is_empty();
            is_set("text") && is_set("url")
        });
        Card {
            kind: keep(&kind),
            name: keep(&name),
            lines: lines
                .iter()
                .filter(|line| !line.trim().is_empty())
                .map(|line| keep(line))
                .collect(),
            timer: (self.text("timer") != "none").then_some("00:00"),
            buttons: buttons
                .map(|number| keep(&self.text(&format!("button{number}_text"))))
                .collect(),
            pictures: std::array::from_fn(|place| {
                // The launcher is a moment behind.
                let is_set = !self.text(PICTURES[place]).trim().is_empty();
                self.pictures[place].as_deref().filter(|_| is_set).map(keep)
            }),
        }
    }
}

fn capital(text: &str) -> String {
    let mut letters = text.chars();
    let first = letters.next().map(char::to_uppercase);
    first.into_iter().flatten().chain(letters).collect()
}

/// Why what is set for a plugin doesn't count now.
fn state_of(on: bool, problem: Option<&str>) -> Option<Block> {
    if !on {
        let says = "The plugin is off. What you set counts once it is on.";
        return Some(Block::Text(says));
    }
    let text = format!("Not running: {}", clean(problem?, PROBLEM));
    Some(Block::Text(keep(&text)))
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
pub fn keep(text: &str) -> &'static str {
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
                Block::Inputs(inputs) => assert!(inputs.iter().all(|input| ids.insert(input.key))),
                Block::Title(_)
                | Block::Text(_)
                | Block::Note(..)
                | Block::Banner(..)
                | Block::Card(_) => {}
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
        // Two of the built-in ones have a gear.
        assert_eq!(all.acts.len(), 3 + PLUGINS.len() + 2 + 1 + 2);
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
        let place = |key| Place { plugin: P1, key };
        for act in [
            Act::Configure(None),
            Act::AskDefaults,
            Act::Turn(place("b"), Turn::Flip),
            Act::Turn(place("n"), Turn::Down),
            Act::Edit(place("n")),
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
        assert!(sure.acts.contains(&Act::Defaults(P1)));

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
        let names: Vec<_> = geared.iter().map(|(name, _)| *name).collect();
        assert_eq!(names, ["MessageLogger", "CustomRPC", "Plugin 1"]);
    }

    #[test]
    fn a_window_has_the_same_settings_without_a_way_back() {
        let mut known = with_settings(serde_json::json!([
            {"key":"b","type":"bool","label":"Flag","default":true,"value":true},
        ]));
        let window = |asked, known: &Known| checked(Content::of_plugin(P1, asked, known, true));
        let flip = Act::Turn(
            Place {
                plugin: P1,
                key: "b",
            },
            Turn::Flip,
        );
        assert_eq!(window(false, &known).acts, [Act::AskDefaults, flip]);
        assert_eq!(window(true, &known).acts, [Act::Defaults(P1), flip]);
        assert_eq!(head(P1, &known), Some(("Plugin 1", "Does things.")));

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
        let acts = |asked| checked(Content::of_plugin(logger, asked, &known, true)).acts;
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
    fn a_built_in_plugin_has_settings_too() {
        let known = known(0);
        let place = PLUGINS.iter().position(|p| p.name == "CustomRPC").unwrap();
        let plugin = Subject::BuiltIn(place);
        let view = View {
            plugin: Some(plugin),
            ..OPEN
        };
        let page = content(Tab::Plugins, view, &known);
        let place = |key| Place { plugin, key };
        assert!(page.acts.contains(&Act::Edit(place("button2_url"))));
        assert!(page.acts.contains(&Act::Turn(place("type"), Turn::Up)));
        assert!(!texts(&page).contains("There is no room for more"));
    }

    fn inputs(content: &Content) -> Vec<&Input> {
        let blocks = content.sections.iter().flatten();
        blocks
            .filter_map(|block| match block {
                Block::Inputs(inputs) => Some(inputs),
                _ => None,
            })
            .flatten()
            .collect()
    }

    #[test]
    fn the_window_for_custom_rpc_has_a_place_for_every_setting() {
        let place = PLUGINS.iter().position(|p| p.name == "CustomRPC").unwrap();
        let plugin = Subject::BuiltIn(place);
        let keys: Vec<_> = (PLUGINS[place].settings)()
            .into_iter()
            .map(|info| info.key)
            .collect();
        let mut placed: Vec<_> = CUSTOM_RPC.iter().copied().flatten().collect();
        assert_eq!(placed.len(), keys.len());
        placed.retain(|key| !keys.iter().any(|known| known == *key));
        assert!(placed.is_empty(), "{placed:?}");

        let mut known = known(0);
        let window = |known: &Known| checked(Content::of_plugin(plugin, false, known, true));
        let plain = window(&known);
        assert!(!plain.acts.iter().any(|act| matches!(act, Act::Edit(_))));
        let has = |content: &Content, key| {
            let live = |input: &&Input| input.key == key;
            inputs(content)
                .into_iter()
                .find(live)
                .map(|input| input.live)
        };
        assert_eq!(has(&plain, "stream_url"), Some(false));
        assert_eq!(has(&plain, "start"), None);
        assert!(texts(&plain).contains("Nothing is shown without"));

        let values = serde_json::json!({"type": "streaming", "timer": "custom", "name": "Paws",
            "state": "In a box", "party_size": 1, "party_max": 5, "large_image": "cart",
            "button1_text": "Look", "button1_url": "https://example.com", "button2_text": "No link"});
        let values = values.as_object().unwrap().clone();
        known.states.built_in.insert("CustomRPC".into(), values);
        known.page.pictures = ["large", "small"].map(|link| Some(link.to_owned()));
        let full = window(&known);
        assert_eq!(has(&full, "stream_url"), Some(true));
        assert_eq!(has(&full, "start"), Some(true));
        let card = full
            .sections
            .iter()
            .flatten()
            .find_map(|block| match block {
                Block::Card(card) => Some(card),
                _ => None,
            });
        let card = card.unwrap();
        assert_eq!((card.kind, card.name), ("Streaming", "Paws"));
        assert_eq!(card.lines, ["In a box (1 of 5)"]);
        assert_eq!(card.buttons, ["Look"]);
        // The launcher's small one is from before it was taken away.
        assert_eq!(card.pictures, [Some("large"), None]);
        // Four buttons beside a text leave no room for it in the window.
        let is_picks = |block: &&Block| matches!(block, Block::Grid(buttons) if buttons.len() == 4);
        assert_eq!(full.sections.iter().flatten().filter(is_picks).count(), 1);

        // Each field in the window has a text, also those that are only there for some values.
        let held = input_texts(plugin, &known);
        let holds = |key| {
            held.iter()
                .find(|(held, _)| *held == key)
                .map(|(_, t)| t.as_str())
        };
        assert!(inputs(&full).iter().all(|input| holds(input.key).is_some()));
        assert_eq!(
            (holds("name"), holds("party_max")),
            (Some("Paws"), Some("5"))
        );
    }

    #[test]
    fn a_window_has_text_fields_for_user_plugins_too() {
        let known = with_settings(serde_json::json!([
            {"key":"b","type":"bool","label":"Flag","default":true,"value":true},
            {"key":"t","type":"string","label":"Words","default":"hi","value":"hi",
             "description": "d".repeat(HINT + 1)},
            {"key":"m","type":"string","label":"Lines","default":"","value":"","multiline":true},
            {"key":"n","type":"number","label":"Count","default":5,"value":5},
        ]));
        let window = checked(Content::of_plugin(P1, false, &known, true));
        let shown: Vec<_> = inputs(&window).iter().map(|i| (i.key, i.hint)).collect();
        assert_eq!(shown, [("t", ""), ("n", "5")]);
        assert!(texts(&window).contains(&"d".repeat(HINT + 1)));
        let place = Place {
            plugin: P1,
            key: "m",
        };
        assert!(window.acts.contains(&Act::Edit(place)));
        let held = [("t", "hi".to_owned()), ("n", String::new())];
        assert_eq!(input_texts(P1, &known), held);
    }

    #[test]
    fn texts_lists_and_colours_are_edited_here_if_there_is_an_editor() {
        let mut known = with_settings(serde_json::json!([
            {"key":"t","type":"string","label":"T","default":"","value":""},
            {"key":"m","type":"string","label":"M","default":"","value":"","multiline":true},
            {"key":"l","type":"list","label":"L","default":[],"value":[]},
            {"key":"c","type":"color","label":"C","default":"#102030","value":"#102030"},
            {"key":"n","type":"number","label":"N","default":5,"value":5},
        ]));
        let keys = |content: &Content, here: bool| -> Vec<_> {
            let key = |act: &Act| match act {
                Act::EditHere(place) if here => Some(place.key),
                Act::Edit(place) if !here => Some(place.key),
                _ => None,
            };
            content.acts.iter().filter_map(key).collect()
        };
        let page = |known: &Known| content(Tab::Plugins, OPEN, known);
        let window = |known: &Known| checked(Content::of_plugin(P1, false, known, true));

        assert!(keys(&page(&known), true).is_empty());
        assert_eq!(keys(&page(&known), false), ["t", "m", "l", "c", "n"]);
        // It writes through the thread of Quick CSS, so it needs that too.
        known.quick.editor = true;
        assert!(keys(&page(&known), true).is_empty());

        known.quick.live = true;
        assert_eq!(keys(&page(&known), true), ["t", "m", "l", "c"]);
        assert_eq!(keys(&page(&known), false), ["n"]);
        // The others have text fields there.
        assert_eq!(keys(&window(&known), true), ["m", "l", "c"]);
        assert!(keys(&window(&known), false).is_empty());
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
    fn the_banner_has_the_users_picture_but_not_in_safe_mode() {
        let mut known = known(0);
        let picture = |known: &Known, safe| {
            let report = Report {
                safe,
                ..Report::default()
            };
            let general = Content::new(Tab::General, &View::START, known, &report, false);
            match general.sections[0][..] {
                [Block::Banner(.., picture)] => picture,
                _ => panic!("no banner"),
            }
        };
        assert_eq!(picture(&known, false), None);
        known.page.banner = Some("link".into());
        assert_eq!(picture(&known, false), Some("link"));
        assert_eq!(picture(&known, true), None);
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
    fn themes_of_the_user_have_switches() {
        let mut known = known(0);
        let shown = |known: &Known| {
            let content = content(Tab::Themes, View::START, known);
            (content.acts.clone(), texts(&content))
        };
        let flip = |name| Act::Flip(Switch::Css(name));
        known.quick.live = true;
        let (acts, text) = shown(&known);
        assert!(acts.contains(&Act::Send(Action::OpenThemes)));
        assert!(text.contains("There are none yet"), "{text}");

        known.quick.themes = vec!["moss.css".into(), "ocean.css".into()];
        known.quick.theme_line = Some((Tone::Good, "ocean.css: Applied (1 token)".into()));
        // The file of this one is gone.
        known.states.theme.css = Some("plum.css".into());
        let (acts, text) = shown(&known);
        for name in ["moss.css", "ocean.css", "plum.css"] {
            assert!(acts.contains(&flip(name)), "{name}");
        }
        assert!(text.contains("ocean.css: Applied"), "{text}");
        assert!(!text.contains("colours of your own, which"), "{text}");

        // However many there are, the rest of the page has room.
        known.quick.themes = (0..500).map(|n| format!("{n}.css")).collect();
        let (acts, text) = shown(&known);
        assert!(acts.contains(&Act::Flip(Switch::QuickCss)) && text.contains(FULL_THEMES));

        known.quick.live = false;
        assert!(!shown(&known).0.contains(&flip("plum.css")));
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
