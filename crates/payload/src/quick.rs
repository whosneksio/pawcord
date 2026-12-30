//! The user's own colours while Phoenix runs: a theme from the folder `themes`, and over it Quick CSS, which is
//! `quick.css`. What may be in these files is up to [`pawcord_plugin_api::css`].
//!
//! Phoenix keeps the colours of its themes in four tables, which it fills from its JSON when it first needs
//! them. All it draws reads them there, or from something it worked out from them. So a thread of ours watches
//! the files and works out new tables, and [`apply`] writes them over Phoenix's, on its UI thread, and then has
//! it do what it does after a change of the theme. No hook is needed.
//!
//! Before the first change, the tables must hold what the JSON says, colour by colour. If they don't, this
//! Phoenix keeps its colours some other way, and nothing is written.
//!
//! The offsets are those of Phoenix 2.0.102170; fingerprints and shapes keep this away from other code. As in
//! [`crate::page`], Phoenix's functions must not be called inside a [`HookGuard`].

use std::collections::BTreeSet;
use std::ffi::c_void;
use std::io;
use std::mem::MaybeUninit;
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::thread;
use std::time::{Duration, SystemTime};

use pawcord_hooks::{HookGuard, Resolved, Strategy, Target};
use pawcord_plugin_api::css::{self, Mistake};
use pawcord_plugin_api::folders::THEMES;
use pawcord_plugin_api::page::{Action, replace};
use pawcord_plugin_api::theme::{CONFIG_FILE, Colour, Palette, Theme, palettes};
use pawcord_scanner::{Fingerprint, PeImage, Tolerance};

use crate::tabs::Tone;
use crate::{switches, toasts};

pub const FEATURE: &str = "quick css";

/// How often the files are looked at.
const PAUSE: Duration = Duration::from_millis(250);

/// How many tables Phoenix has, where the colours start in each, and how many there are.
const TABLES: usize = 4;
const COLOURS_AT: usize = 0x60;
const COLOURS: usize = 752;

/// Phoenix's `ManaTheme`, which is the theme that the app has now.
#[repr(C)]
struct RawTheme([usize; 0x18]);

/// In it, in words: pairs of a kind and an address of something counted. The kinds that are not counted are 0
/// for a constant, and for the last one also -1 for nothing.
const NAMED: usize = 0;
const COLOURS_REF: usize = 2;
const UNFILTERED: usize = 4;
/// The last two of them, and what [`Parts::derive`] makes.
const DERIVED: usize = 6;

/// Rust's `Location`, for messages.
#[repr(C)]
pub struct Place {
    file: *const u8,
    len: usize,
    line: u32,
    column: u32,
}

// SAFETY: points to a constant.
unsafe impl Sync for Place {}

pub static HERE: Place = Place {
    file: FEATURE.as_ptr(),
    len: FEATURE.len(),
    line: 1,
    column: 1,
};

struct Parts {
    /// One of the tables, by its number. Fills them if it is the first to ask.
    table: unsafe extern "C-unwind" fn(u8) -> *mut u8,
    /// The app's theme, or null if it has none yet.
    theme: unsafe extern "C-unwind" fn(*mut c_void) -> *const RawTheme,
    /// Works out the colours of a theme again, with the user's settings for contrast and saturation.
    derive: unsafe extern "C-unwind" fn(*mut [usize; DERIVED], *const RawTheme),
    /// Drops what `derive` made, from [`COLOURS_REF`] on.
    drop_derived: unsafe extern "C-unwind" fn(*mut usize),
    /// Gives the app another theme, which it takes over.
    set_theme: unsafe extern "C-unwind" fn(*mut c_void, *mut RawTheme),
    /// Brings the theme to those who keep their own copy of a part of it.
    tell_parts: unsafe extern "C-unwind" fn(*mut c_void),
    tell_windows: unsafe extern "C-unwind" fn(*const c_void, *mut c_void) -> bool,
    /// Draws all windows again. The first argument is a reason, 0 for a new theme.
    redraw: unsafe extern "C-unwind" fn(u8, *mut c_void, *const Place),
}

static PARTS: OnceLock<Parts> = OnceLock::new();
static GUARD: HookGuard = HookGuard::new("quick css");
/// As Phoenix starts with them. Those that [`crate::theme`] has changed are changed here too.
static PALETTES: OnceLock<Vec<Palette>> = OnceLock::new();
/// New colours for each of [`PALETTES`], for the UI thread to write.
static PENDING: Mutex<Option<Vec<Vec<Colour>>>> = Mutex::new(None);
static STATE: Mutex<State> = Mutex::new(State::new());
/// To the thread. Only once it is there.
static ORDERS: OnceLock<Mutex<Sender<Order>>> = OnceLock::new();

/// What the editor wants done with the file, which must not happen on the UI thread.
enum Order {
    /// Writes this text, and turns Quick CSS on if `on` says so.
    Save {
        text: String,
        on: bool,
    },
    Open,
    /// Something else that has to do with files.
    Do(Box<dyn FnOnce() + Send>),
}

/// What is known about the files, for the page and the editor.
struct State {
    on: bool,
    text: String,
    /// `None` before the first look.
    checked: Option<Result<Good, Mistake>>,
    /// Why a file could not be read or written.
    trouble: Option<String>,
    saving: bool,
    /// Whether Phoenix's tables were not as expected.
    refused: bool,
    /// The files in the folder with themes.
    themes: Vec<String>,
    /// How it went with the one that is chosen.
    theme_line: Option<(Tone, String)>,
}

/// About a file without mistakes.
#[derive(Debug, Default, Clone, PartialEq)]
struct Good {
    tokens: usize,
    unknown: BTreeSet<String>,
}

impl Good {
    fn line(&self, on: bool) -> (Tone, String) {
        let count = match self.tokens {
            1 => "1 token".to_owned(),
            tokens => format!("{tokens} tokens"),
        };
        let mut line = if on {
            format!("Applied ({count})")
        } else {
            format!("Off ({count} in the file)")
        };
        if !self.unknown.is_empty() {
            let mut names: Vec<_> = self
                .unknown
                .iter()
                .take(3)
                .map(|name| format!("--{name}"))
                .collect();
            if self.unknown.len() > names.len() {
                names.push("others".to_owned());
            }
            line += &format!(". Discord has no {}", names.join(", "));
        }
        let tone = if on && self.unknown.is_empty() {
            Tone::Good
        } else {
            Tone::Attention
        };
        (tone, line)
    }
}

/// What the page has to know.
#[derive(Debug, Default, Clone)]
pub struct Shown {
    /// Whether the colours can change while Phoenix runs.
    pub live: bool,
    /// Whether there is an editor in Phoenix.
    pub editor: bool,
    pub line: Option<(Tone, String)>,
    pub themes: Vec<String>,
    pub theme_line: Option<(Tone, String)>,
}

impl State {
    const fn new() -> Self {
        Self {
            on: false,
            text: String::new(),
            checked: None,
            trouble: None,
            saving: false,
            refused: false,
            themes: Vec::new(),
            theme_line: None,
        }
    }

    fn line(&self) -> Option<(Tone, String)> {
        if self.refused {
            let why = "Not applied: this Discord keeps its colours some other way.";
            return Some((Tone::Bad, why.to_owned()));
        }
        if self.saving {
            return Some((Tone::Attention, "Saving…".to_owned()));
        }
        if let Some(trouble) = &self.trouble {
            return Some((Tone::Bad, trouble.clone()));
        }
        Some(match self.checked.as_ref()? {
            Err(mistake) if self.on => (
                Tone::Bad,
                format!("Mistake in {mistake}. The colours from before stay."),
            ),
            Err(mistake) => (Tone::Bad, format!("Mistake in {mistake}.")),
            Ok(good) => good.line(self.on),
        })
    }
}

fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

fn pending() -> MutexGuard<'static, Option<Vec<Vec<Colour>>>> {
    PENDING.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn shown() -> Shown {
    let editor = crate::editor::is_on();
    let state = state();
    Shown {
        live: ORDERS.get().is_some(),
        editor,
        line: state.line(),
        themes: state.themes.clone(),
        theme_line: state.theme_line.clone(),
    }
}

/// What is in the file.
pub fn text() -> String {
    state().text.clone()
}

/// Has the thread write the file, and turn Quick CSS on if `on` says so. Waits for nothing.
pub fn save(text: String, on: bool) {
    state().saving = true;
    order(Order::Save { text, on });
}

/// Has the launcher open the file in the user's own editor.
pub fn open_file() {
    order(Order::Open);
}

/// Has the thread run this, which must not panic. Waits for nothing. `false` if there is no thread.
pub fn off_ui_thread(job: impl FnOnce() + Send + 'static) -> bool {
    let Some(thread) = ORDERS.get() else {
        return false;
    };
    let thread = thread.lock().unwrap_or_else(|e| e.into_inner());
    thread.send(Order::Do(Box::new(job))).is_ok()
}

fn order(order: Order) {
    let Some(thread) = ORDERS.get() else { return };
    let thread = thread.lock().unwrap_or_else(|e| e.into_inner());
    if thread.send(order).is_err() {
        let mut state = state();
        state.saving = false;
        state.trouble = Some("Not saved: pawcord has a problem, see payload.log.".to_owned());
    }
}

/// Functions smaller than this have others that look almost like them, and calling one of those instead could end
/// Discord. So after an update, they have to be the same to the last instruction.
const COMMON: u32 = 0x100;

/// For a function of this size that is only called.
pub fn tolerance(size: u32) -> Tolerance {
    if size < COMMON {
        Tolerance::Exact
    } else {
        Tolerance::SameLayout
    }
}

pub fn targets() -> Vec<Target> {
    let target = |id, size, hash| Target {
        id,
        feature: FEATURE,
        required: true,
        strategies: vec![Strategy::Fingerprint],
        expected: Fingerprint { size, hash },
        tolerance: tolerance(size),
        detour: None,
    };
    vec![
        target("quick_table", 0x39, 0x7721_4fc9_906d_0873),
        Target {
            // It has copies, for the other things that an app has one of.
            strategies: vec![Strategy::CalledBy {
                caller: Fingerprint {
                    size: 0x87,
                    hash: 0xd6ce_e1f7_6bf2_462e,
                },
                at: 0x5e,
            }],
            ..target("quick_theme", 0x162, 0x50db_379b_942e_ec62)
        },
        target("quick_derive", 0x39b, 0x1cc9_3ae3_285e_14ce),
        target("quick_drop_derived", 0x93, 0xc712_b59a_62c8_7b2c),
        target("quick_set_theme", 0xec, 0xf67b_0479_edc9_7f06),
        target("quick_tell_parts", 0x371, 0xa4f1_a231_514b_8ab7),
        target("quick_tell_windows", 0x1615, 0xa3ee_fb7e_2da2_cb5a),
        target("quick_redraw", 0x19b, 0x3b88_0b1d_4ba8_3f6c),
    ]
}

/// # Safety
/// `F` must be the type of a pointer to the function that has this name.
pub unsafe fn function<F: Copy>(image: &PeImage, resolved: &Resolved, id: &str) -> Option<F> {
    const { assert!(size_of::<F>() == size_of::<*const u8>()) };
    let address = image.address(*resolved.get(id)?);
    // SAFETY: the caller's promise, and both are the size of a pointer.
    Some(unsafe { std::mem::transmute_copy(&address) })
}

/// To be called before [`turn_on`]. If something is missing, this has no effect.
///
/// # Safety
/// `resolved` must come from a plan with [`targets`] and from this image, which is the running program.
pub unsafe fn prepare(image: &PeImage, resolved: &Resolved) {
    // SAFETY: each has the fingerprint of the function that its type here was read from.
    let parts = unsafe {
        (|| {
            Some(Parts {
                table: function(image, resolved, "quick_table")?,
                theme: function(image, resolved, "quick_theme")?,
                derive: function(image, resolved, "quick_derive")?,
                drop_derived: function(image, resolved, "quick_drop_derived")?,
                set_theme: function(image, resolved, "quick_set_theme")?,
                tell_parts: function(image, resolved, "quick_tell_parts")?,
                tell_windows: function(image, resolved, "quick_tell_windows")?,
                redraw: function(image, resolved, "quick_redraw")?,
            })
        })()
    };
    if let Some(parts) = parts {
        let _ = PARTS.set(parts);
    }
}

/// To be called once the features are in, and only if toasts are too: they bring [`apply`] to the UI thread.
pub fn turn_on(folder: &Path) {
    if PARTS.get().is_none() {
        return;
    }
    let (sender, orders) = channel();
    let folder = folder.to_owned();
    let spawned = thread::Builder::new()
        .name("pawcord quick css".into())
        .spawn(move || {
            let own = PeImage::current()
                .map_err(|error| error.to_string())
                .and_then(|image| own_palettes(&image));
            // Without them, no colour changes, but the file can still be edited.
            let own = own.unwrap_or_else(|why| {
                tracing::warn!(why, "no quick css");
                state().refused = true;
                Vec::new()
            });
            Worker::new(folder, PALETTES.get_or_init(|| own)).run(&orders);
        });
    match spawned {
        Ok(_) => drop(ORDERS.set(Mutex::new(sender))),
        Err(error) => tracing::warn!(%error, "no thread for quick css"),
    }
}

pub fn own_palettes(image: &PeImage) -> Result<Vec<Palette>, String> {
    let text = crate::theme::json(image).ok_or("Phoenix's colours are not there")?;
    let own = palettes(text).map_err(|error| error.to_string())?;
    match own.iter().find(|own| own.colours.len() != COLOURS) {
        Some(other) => Err(format!("a theme has {} colours", other.colours.len())),
        None => Ok(own),
    }
}

/// When a file was written last, and its size. `None` if it isn't there.
type Stamp = Option<(SystemTime, u64)>;

fn stamp(file: &Path) -> Stamp {
    let about = std::fs::metadata(file).ok()?;
    Some((about.modified().ok()?, about.len()))
}

/// How all files were at one time.
#[derive(PartialEq)]
struct Seen {
    config: Stamp,
    quick: Stamp,
    themes: Vec<(String, Stamp)>,
}

/// The CSS files in this folder, by their names.
fn themes_in(folder: &Path) -> Vec<(String, Stamp)> {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut themes: Vec<_> = entries
        .filter_map(|entry| {
            let path = entry.ok()?.path();
            let is_css = path.extension()?.eq_ignore_ascii_case("css");
            let name = path.file_name()?.to_str()?.to_owned();
            (is_css && path.is_file()).then(|| (name, stamp(&path)))
        })
        .collect();
    themes.sort();
    themes
}

/// The thread that reads, checks and writes the files.
struct Worker<'a> {
    folder: PathBuf,
    config: PathBuf,
    file: PathBuf,
    themes: PathBuf,
    own: &'a [Palette],
    seen: Option<Seen>,
    /// The file of the theme that is chosen.
    css: Option<String>,
    /// Its name, and its colours when it had no mistake.
    theme: Option<(String, Vec<Vec<Colour>>)>,
    /// The last `quick.css` without a mistake.
    quick: String,
    /// What Phoenix has, or gets next.
    sent: Vec<Vec<Colour>>,
}

impl<'a> Worker<'a> {
    fn new(folder: PathBuf, own: &'a [Palette]) -> Self {
        let plain: Vec<Vec<_>> = own.iter().map(plain).collect();
        Self {
            config: folder.join(CONFIG_FILE),
            file: folder.join(css::FILE),
            themes: folder.join(THEMES),
            folder,
            own,
            seen: None,
            css: None,
            theme: None,
            quick: String::new(),
            sent: plain,
        }
    }

    fn run(mut self, orders: &Receiver<Order>) {
        loop {
            if self.look() {
                toasts::on_ui_thread(apply);
            }
            match orders.recv_timeout(PAUSE) {
                Ok(Order::Open) => crate::page::ask(Action::OpenQuickCss, &self.folder),
                Ok(Order::Do(job)) => job(),
                Ok(Order::Save { text, on }) => {
                    let saved = self.save(&text, on);
                    self.seen = None;
                    self.look();
                    let mut state = state();
                    state.saving = false;
                    if let Err(why) = saved {
                        tracing::warn!(why, "quick css not saved");
                        state.trouble = Some(why);
                    }
                    drop(state);
                    toasts::on_ui_thread(apply);
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    fn save(&self, text: &str, on: bool) -> Result<(), String> {
        if text.len() > css::MAX_SIZE {
            return Err(format!("Not saved: {}.", too_large()));
        }
        replace(&self.file, text.as_bytes()).map_err(|error| format!("Not saved: {error}."))?;
        if !on {
            return Ok(());
        }
        switches::turn_on_quick_css(&self.config)
            .map_err(|error| format!("Saved, but not switched on: {error}."))
    }

    /// Reads the files if they have changed, and says whether they have. A new state is then there, and new
    /// colours if Phoenix needs any.
    fn look(&mut self) -> bool {
        // Before they are read, so that a change meanwhile is seen the next time.
        let now = Seen {
            config: stamp(&self.config),
            quick: stamp(&self.file),
            themes: themes_in(&self.themes),
        };
        if self.seen.as_ref() == Some(&now) {
            return false;
        }
        let themes: Vec<_> = now.themes.iter().map(|(name, _)| name.clone()).collect();
        self.seen = Some(now);
        // With a mistake in the settings, all stays as it was.
        let theme = std::fs::read_to_string(&self.config)
            .ok()
            .and_then(|text| Theme::from_config(&text).ok());
        let on = theme.as_ref().map(|theme| theme.quick_css);
        if let Some(theme) = theme {
            self.css = theme.css;
        }
        let theme_line = self.look_at_theme(&themes);
        // Quick CSS goes over the theme.
        let base: Vec<Palette> = match &self.theme {
            Some((_, tables)) => self.own.iter().zip(tables).map(over).collect(),
            None => self.own.to_vec(),
        };
        let read = read(&self.file);
        let mut state = state();
        state.on = on.unwrap_or(state.on);
        state.themes = themes;
        state.theme_line = theme_line;
        match read {
            Ok(text) => {
                state.trouble = None;
                state.checked = Some(compile(&text, &base).map(|(good, _)| {
                    self.quick.clone_from(&text);
                    good
                }));
                state.text = text;
            }
            Err(why) => state.trouble = Some(format!("Not read: {why}.")),
        }
        if let Some(Err(mistake)) = &state.checked {
            tracing::warn!(%mistake, "quick.css");
        }
        let on = state.on;
        drop(state);
        // One that was good once still is: another theme has other colours, but the same names.
        let quick = if on { self.quick.as_str() } else { "" };
        let new = compile(quick, &base)
            .map_or_else(|_| base.iter().map(plain).collect(), |(_, tables)| tables);
        if new != self.sent {
            tracing::info!(on, "new colours from css");
            self.sent.clone_from(&new);
            *pending() = Some(new);
        }
        true
    }

    /// Reads the theme that is chosen, if one is, and says how that went.
    fn look_at_theme(&mut self, themes: &[String]) -> Option<(Tone, String)> {
        let Some(name) = self.css.clone() else {
            self.theme = None;
            return None;
        };
        // Only a name from the folder, so the settings can't lead anywhere else.
        if !themes.contains(&name) {
            self.theme = None;
            let line = format!("{name} is not in the folder themes.");
            return Some((Tone::Bad, line));
        }
        let compiled = read(&self.themes.join(&name))
            .map_err(|why| format!("Not read: {why}."))
            .and_then(|text| {
                compile(&text, self.own).map_err(|mistake| format!("Mistake in {mistake}."))
            });
        Some(match compiled {
            Ok((good, tables)) => {
                let (tone, line) = good.line(true);
                let line = format!("{name}: {line}");
                self.theme = Some((name, tables));
                (tone, line)
            }
            Err(why) => {
                tracing::warn!(theme = name, "{why}");
                // Those of another theme would only confuse.
                self.theme.take_if(|(old, _)| *old != name);
                let stay = match self.theme {
                    Some(_) => " The colours from before stay.",
                    None => "",
                };
                (Tone::Bad, format!("{name}: {why}{stay}"))
            }
        })
    }
}

/// The theme with other colours.
fn over((own, table): (&Palette, &Vec<Colour>)) -> Palette {
    let names = own.colours.iter().map(|(name, _)| name.clone());
    Palette {
        scheme: own.scheme,
        colours: names.zip(table.iter().copied()).collect(),
    }
}

fn plain(palette: &Palette) -> Vec<Colour> {
    palette.colours.iter().map(|(_, colour)| *colour).collect()
}

fn too_large() -> String {
    format!("the file is larger than {} KB", css::MAX_SIZE >> 10)
}

/// A file that isn't there is an empty one.
fn read(file: &Path) -> Result<String, String> {
    match std::fs::metadata(file) {
        Ok(about) if about.len() > css::MAX_SIZE as u64 => return Err(too_large()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(String::new()),
        _ => {}
    }
    let text = std::fs::read_to_string(file).map_err(|error| error.to_string())?;
    Ok(text.replace("\r\n", "\n"))
}

/// The colours of all themes with those of the sheet over them.
fn compile(text: &str, own: &[Palette]) -> Result<(Good, Vec<Vec<Colour>>), Mistake> {
    let sheet = css::parse(text)?;
    let mut good = Good::default();
    let mut names = BTreeSet::new();
    let mut tables = Vec::new();
    for palette in own {
        let place = |name: &str| {
            let compared = |(other, _): &(String, Colour)| other.as_str().cmp(name);
            palette.colours.binary_search_by(compared).ok()
        };
        let resolved = sheet.resolve(palette.scheme, &|name| {
            place(name).map(|place| palette.colours[place].1)
        })?;
        let mut table = plain(palette);
        for (name, colour) in resolved.colours {
            if let Some(place) = place(&name) {
                table[place] = colour;
            }
            names.insert(name);
        }
        good.unknown.extend(resolved.unknown);
        tables.push(table);
    }
    good.tokens = names.len();
    Ok((good, tables))
}

/// How a colour is a number in Phoenix's tables.
type Number = fn([u8; 4]) -> u32;

/// Which of the palettes each table has, if they have the same colours, and how those are written.
fn matched(tables: &[Vec<u32>], own: &[Palette]) -> Option<(Vec<usize>, Number)> {
    let orders: [Number; 2] = [u32::from_be_bytes, u32::from_le_bytes];
    orders.into_iter().find_map(|order| {
        let palettes: Option<Vec<_>> = tables
            .iter()
            .map(|table| {
                own.iter().position(|own| {
                    let colours = own.colours.iter().map(|(_, colour)| order(colour.0));
                    colours.eq(table.iter().copied())
                })
            })
            .collect();
        Some((palettes?, order))
    })
}

/// Writes the colours over Phoenix's. `false` if its tables are not as expected.
///
/// # Safety
/// The places must be those of tables with [`COLOURS`] numbers each, that stay and may be written to.
unsafe fn write(places: [*mut u32; TABLES], new: &[Vec<Colour>]) -> bool {
    static MATCHED: OnceLock<Option<(Vec<usize>, Number)>> = OnceLock::new();
    // SAFETY: the caller's promise. Atomic, since another thread of Phoenix may read a colour meanwhile.
    let number =
        |table: usize, place: usize| unsafe { AtomicU32::from_ptr(places[table].add(place)) };
    let matched = MATCHED.get_or_init(|| {
        let table =
            |table| (0..COLOURS).map(move |place| number(table, place).load(Ordering::Relaxed));
        let tables: Vec<Vec<u32>> = (0..TABLES).map(|n| table(n).collect()).collect();
        matched(&tables, PALETTES.get()?)
    });
    let Some((palettes, order)) = matched else {
        tracing::warn!("Phoenix's tables of colours are not as expected");
        state().refused = true;
        return false;
    };
    for (table, palette) in palettes.iter().enumerate() {
        let Some(colours) = new.get(*palette) else {
            continue;
        };
        for (place, colour) in colours.iter().enumerate().take(COLOURS) {
            number(table, place).store(order(colour.0), Ordering::Relaxed);
        }
    }
    true
}

/// Gives Phoenix the new colours, if there are any, and has it draw everything again.
///
/// # Safety
/// As [`toasts::Job`].
unsafe fn apply(app: *mut c_void) {
    let Some(parts) = PARTS.get() else { return };
    let new = GUARD.run(|| pending().take()).flatten();
    // SAFETY: the caller's promise. The tables are in the program's own memory, which can be written to, since it
    // fills them itself.
    unsafe {
        if let Some(new) = new {
            let mut places = [null_mut(); TABLES];
            for (number, place) in places.iter_mut().enumerate() {
                *place = (parts.table)(number as u8).add(COLOURS_AT).cast::<u32>();
            }
            if GUARD.run(|| write(places, &new)) == Some(true) {
                parts.theme_changed(app);
            }
        }
        (parts.redraw)(0, app, &HERE);
    }
}

/// Has all windows drawn again.
///
/// # Safety
/// As [`toasts::Job`].
pub unsafe fn redraw(app: *mut c_void) {
    if let Some(parts) = PARTS.get() {
        // SAFETY: passed on.
        unsafe { (parts.redraw)(0, app, &HERE) };
    }
}

impl Parts {
    /// What Phoenix does when the user picks a theme, but with the one that it has.
    ///
    /// # Safety
    /// As [`toasts::Job`].
    unsafe fn theme_changed(&self, app: *mut c_void) {
        // SAFETY: the same calls as Phoenix's own, in their order. The copy of the theme has its own counts, and is
        // given away. Before the app has a theme, there is nothing to change: it will start with the new tables.
        unsafe {
            let theme = (self.theme)(app);
            if theme.is_null() {
                return;
            }
            let mut copy = theme.read();
            let words = &copy.0;
            if words[NAMED] == 1 {
                count(words[NAMED + 1]);
            }
            if words[COLOURS_REF] != 0 {
                count(words[COLOURS_REF + 1]);
            }
            if !matches!(words[UNFILTERED], 0 | usize::MAX) {
                count(words[UNFILTERED + 1]);
            }
            let mut derived = MaybeUninit::<[usize; DERIVED]>::uninit();
            (self.derive)(derived.as_mut_ptr(), &copy);
            (self.drop_derived)(copy.0.as_mut_ptr().add(COLOURS_REF));
            copy.0[COLOURS_REF..][..DERIVED].copy_from_slice(&derived.assume_init());
            let mut copy = std::mem::ManuallyDrop::new(copy);
            (self.set_theme)(app, &mut *copy);
            (self.tell_parts)(app);
            (self.tell_windows)(std::ptr::null(), app);
        }
    }
}

/// One more use of something that Rust counts the uses of, by its address.
///
/// # Safety
/// It must be there, with its count first.
unsafe fn count(address: usize) {
    let place = std::ptr::with_exposed_provenance_mut::<usize>(address);
    // SAFETY: the caller's promise.
    unsafe { AtomicUsize::from_ptr(place) }.fetch_add(1, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use pawcord_plugin_api::css::Scheme;

    use super::*;

    fn own() -> Vec<Palette> {
        let palette = |scheme, shade: u8| Palette {
            scheme,
            colours: ["background", "border", "text"]
                .into_iter()
                .zip(0..)
                .map(|(name, n)| (name.to_owned(), Colour([shade, n, 0, 0xff])))
                .collect(),
        };
        vec![
            palette(Scheme::Dark, 1),
            palette(Scheme::Light, 2),
            palette(Scheme::Dark, 3),
        ]
    }

    #[test]
    fn a_sheet_goes_over_all_themes_it_is_for() {
        let text = ".theme-dark { --border: #111; --text: var(--background) }
            .theme-light { --border: #222; --slip: 1 }";
        let (good, tables) = compile(text, &own()).unwrap();
        assert_eq!(good.tokens, 2);
        assert_eq!(good.unknown, BTreeSet::from(["slip".to_owned()]));
        let c = |r, g, b| Colour([r, g, b, 0xff]);
        assert_eq!(tables[0], [c(1, 0, 0), c(0x11, 0x11, 0x11), c(1, 0, 0)]);
        assert_eq!(tables[1], [c(2, 0, 0), c(0x22, 0x22, 0x22), c(2, 2, 0)]);
        assert_eq!(tables[2], [c(3, 0, 0), c(0x11, 0x11, 0x11), c(3, 0, 0)]);
        assert_eq!(compile("", &own()).unwrap().1[1], plain(&own()[1]));
    }

    #[test]
    fn tables_must_hold_what_the_json_says() {
        let own = own();
        for order in [u32::from_be_bytes as Number, u32::from_le_bytes] {
            let table = |palette: usize| -> Vec<u32> {
                plain(&own[palette]).iter().map(|c| order(c.0)).collect()
            };
            let mut tables = vec![table(0), table(2), table(1), table(0)];
            let (palettes, found) = matched(&tables, &own).unwrap();
            assert_eq!(palettes, [0, 2, 1, 0]);
            assert_eq!(found([1, 2, 3, 4]), order([1, 2, 3, 4]));
            tables[3][1] ^= 1;
            assert!(matched(&tables, &own).is_none());
        }
    }

    /// All that the thread does, in one test, since there is one state for the process.
    #[test]
    fn the_files_are_followed() {
        let folder = std::env::temp_dir().join(format!("pawcord-quick-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let config = folder.join(CONFIG_FILE);
        let file = folder.join(css::FILE);
        std::fs::write(&config, "# mine\nport = 0\n").unwrap();
        let own = own();
        let mut worker = Worker::new(folder.clone(), &own);
        let line = || state().line().unwrap();
        let changed = || pending().take().map(|tables| tables[0][0].0);

        // Off, and no file.
        assert!(worker.look() && !worker.look());
        assert_eq!(changed(), None);
        assert_eq!(line().1, "Off (0 tokens in the file)");

        // Saving turns it on.
        worker
            .save(":root { --background: #101010; }", true)
            .unwrap();
        assert!(worker.look());
        assert_eq!(changed(), Some([0x10, 0x10, 0x10, 0xff]));
        assert_eq!(line(), (Tone::Good, "Applied (1 token)".to_owned()));
        let settings = std::fs::read_to_string(&config).unwrap();
        assert!(settings.starts_with("# mine\nport = 0\n"), "{settings}");
        assert!(Theme::from_config(&settings).unwrap().quick_css);

        // A mistake changes nothing but the line about it.
        std::fs::write(&file, ":root {\r\n  --background: red;\r\n}").unwrap();
        assert!(worker.look());
        assert_eq!(changed(), None);
        let (tone, text) = line();
        assert_eq!(tone, Tone::Bad);
        assert!(text.contains("line 2, column 17: `red`"), "{text}");
        assert_eq!(super::text(), ":root {\n  --background: red;\n}");
        std::fs::write(&file, [0xff, 0xfe]).unwrap();
        assert!(worker.look() && line().1.starts_with("Not read"));
        assert_eq!(changed(), None);

        // Off gives Phoenix its own colours back.
        std::fs::write(&config, "port = 0").unwrap();
        assert!(worker.look());
        assert_eq!(changed(), Some([1, 0, 0, 0xff]));

        // With a mistake in the settings, it stays as it is.
        std::fs::write(&file, ":root { --background: #222 }").unwrap();
        std::fs::write(&config, "[theme]\nquick_css = true").unwrap();
        assert!(worker.look());
        assert_eq!(changed(), Some([0x22, 0x22, 0x22, 0xff]));
        std::fs::write(&config, "port = ").unwrap();
        assert!(worker.look());
        assert_eq!(changed(), None);
        assert!(
            worker
                .save("", true)
                .unwrap_err()
                .contains("not switched on")
        );
        worker.save("", false).unwrap();
        let long = " ".repeat(css::MAX_SIZE + 1);
        assert!(worker.save(&long, true).unwrap_err().contains("256 KB"));

        // A theme is found, chosen and followed. Quick CSS goes over it.
        let theme = |name: &str, text: &str| {
            std::fs::create_dir_all(folder.join(THEMES)).unwrap();
            std::fs::write(folder.join(THEMES).join(name), text).unwrap();
        };
        let told = || state().theme_line.clone();
        std::fs::write(&config, "port = 0").unwrap();
        worker.look();
        changed();
        theme("notes.txt", "");
        theme("b.css", "oh");
        theme("a.css", ":root { --background: #333; --text: #444444 }");
        assert!(worker.look() && !worker.look());
        assert_eq!((changed(), told()), (None, None));
        assert_eq!(state().themes, ["a.css", "b.css"]);
        std::fs::write(&config, "[theme]\ncss = 'a.css'").unwrap();
        assert!(worker.look());
        assert_eq!(changed(), Some([0x33, 0x33, 0x33, 0xff]));
        let applied = "a.css: Applied (2 tokens)".to_owned();
        assert_eq!(told(), Some((Tone::Good, applied)));
        theme("a.css", ":root { --background: #55555555 }");
        assert!(worker.look());
        assert_eq!(changed(), Some([0x55; 4]));
        worker
            .save(":root { --border: var(--background) }", true)
            .unwrap();
        assert!(worker.look());
        let tables = pending().take().unwrap();
        assert_eq!(tables[0][..2], [Colour([0x55; 4]); 2]);

        // A mistake in it keeps its colours, but not those of another theme.
        theme("a.css", ":root {");
        assert!(worker.look());
        assert_eq!(changed(), None);
        assert!(told().unwrap().1.ends_with("The colours from before stay."));
        std::fs::write(&config, "[theme]\ncss = 'b.css'").unwrap();
        assert!(worker.look());
        assert_eq!(changed(), Some([1, 0, 0, 0xff]));
        assert!(told().unwrap().1.starts_with("b.css: Mistake in line 1"));

        // No name leads out of the folder.
        std::fs::write(&config, "[theme]\ncss = '../quick.css'").unwrap();
        assert!(worker.look());
        assert!(told().unwrap().1.contains("not in the folder"));
        assert_eq!(changed(), None);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn unknown_names_are_told() {
        let mut state = State::new();
        assert_eq!(state.line(), None);
        state.on = true;
        let unknown = ["a", "b", "c", "d"].map(str::to_owned).into();
        state.checked = Some(Ok(Good { tokens: 2, unknown }));
        let expected = "Applied (2 tokens). Discord has no --a, --b, --c, others";
        assert_eq!(state.line(), Some((Tone::Attention, expected.to_owned())));
    }
}
