//! Edits one setting of a plugin as a text: a string, a list with one item per line, or a colour.
//!
//! In the window of [`super::dialog`], it takes the place of the settings until the user is done, so that there is
//! never one modal over another. For the page, which shows the settings itself if there is no such window, it is a
//! modal of its own. Both have the same content, from [`build`].
//!
//! `config.toml` is only read and written on the thread of [`crate::quick`]. That thread leaves what comes next in
//! [`EDITOR`], and [`settle`] does it on the UI thread.
//!
//! It needs nothing of Phoenix's but the functions of the editor. Without them, there is a button that opens
//! `config.toml` instead.

use std::ffi::c_void;
use std::mem::MaybeUninit;
use std::sync::{Mutex, MutexGuard, PoisonError};

use pawcord_hooks::HookGuard;
use pawcord_plugin_api::Value;
use pawcord_plugin_api::setting::{Kind, Setting};

use super::{
    Build, Builder, Button, Click, Close, Element, Entity, LEAST_ROWS, LOOK, MOST_ROWS, Modal,
    ON_CLICK, ON_CLOSE, PARTS, RawString, Table, TextArea, handler, options, table,
};
use crate::knobs::{Place, edited};
use crate::page::{self, Text};
use crate::quick::{self, HERE};
use crate::switches::Editable;
use crate::tabs::keep;
use crate::toasts;

/// What the layer knows the modal by, if it is one of its own.
const KEY: &str = "pawcord-plugin-setting";

static BUILD: Table = table(build as Build as *const c_void);
static CLICK: Table = table(click as Click as *const c_void);
static CLOSE: Table = table(closed as Close as *const c_void);

static GUARD: HookGuard = HookGuard::new("setting editor");
static EDITOR: Mutex<Editor> = Mutex::new(Editor {
    layer: None,
    field: None,
    last: 0,
    open: None,
});

struct Editor {
    /// Of the window in which it was opened last.
    layer: Option<Entity>,
    /// Kept for good, and used for as long as the layer is the same.
    field: Option<Entity>,
    /// The number of the last [`Open`].
    last: u64,
    open: Option<Open>,
}

/// One setting on the screen.
struct Open {
    /// What the thread has to say about another one comes too late.
    number: u64,
    place: Place,
    /// Whether it stands in the window with the settings.
    in_dialog: bool,
    phase: Phase,
    /// What the file had, once it was read.
    file: Option<Editable>,
    /// Why there is nothing to edit or why it is not saved.
    trouble: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// The file is being read, or could not be.
    Loading,
    /// The text has to go into the field.
    Loaded,
    Editing,
    Saving,
    /// It is in the file.
    Saved,
}

/// What is left to do with Phoenix's functions.
#[derive(Debug, PartialEq)]
enum Step {
    Nothing,
    Fill(String),
    Close,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Act {
    Save,
    Cancel,
}

impl Act {
    const ALL: [Self; 2] = [Self::Save, Self::Cancel];

    /// The id and the text of its button.
    fn button(self) -> (&'static str, &'static str) {
        match self {
            Self::Save => ("pawcord-setting-save", "Save"),
            Self::Cancel => ("pawcord-setting-cancel", "Cancel"),
        }
    }
}

fn editor() -> MutexGuard<'static, Editor> {
    EDITOR.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether settings can be edited here at all.
pub fn is_on() -> bool {
    let quick = quick::shown();
    quick.live && quick.editor
}

/// Whether the window with the settings has to show this instead of them.
pub(super) fn is_in_dialog() -> bool {
    editor().open.as_ref().is_some_and(|open| open.in_dialog)
}

/// Forgets what was open. For a window that opens anew, since Phoenix does not tell when Escape closes one.
pub(super) fn leave() {
    editor().open = None;
}

impl Editor {
    fn begin(&mut self, place: Place, in_dialog: bool) -> u64 {
        self.last += 1;
        self.open = Some(Open {
            number: self.last,
            place,
            in_dialog,
            phase: Phase::Loading,
            file: None,
            trouble: None,
        });
        self.last
    }

    /// The one with this number, if it is still there.
    fn known(&mut self, number: u64) -> Option<&mut Open> {
        self.open.as_mut().filter(|open| open.number == number)
    }

    /// What the thread has read.
    fn loaded(&mut self, number: u64, file: Result<Editable, String>) {
        let Some(open) = self.known(number) else {
            return;
        };
        match file {
            Ok(file) => {
                let wrong = |problem: &String| format!("The value in config.toml {problem}.");
                open.trouble = file.problem.as_ref().map(wrong);
                open.file = Some(file);
                open.phase = Phase::Loaded;
            }
            Err(why) => open.trouble = Some(format!("Not loaded: {why}.")),
        }
    }

    /// Checks the text. What comes back is for the thread to write. After a mistake, the text stays in the field.
    fn save(&mut self, text: &str) -> Option<(u64, Place, Value)> {
        let open = self.open.as_mut()?;
        let file = open.file.as_ref()?;
        if open.phase != Phase::Editing {
            return None;
        }
        match edited(&file.setting, text) {
            Err(problem) => {
                open.trouble = Some(format!("Not saved: the value {problem}."));
                None
            }
            // Else an item with several lines, for example, would become more of them without the user's doing.
            Ok(_) if file.problem.is_none() && file.text == text => {
                open.phase = Phase::Saved;
                None
            }
            Ok(value) => {
                open.trouble = None;
                open.phase = Phase::Saving;
                Some((open.number, open.place, value))
            }
        }
    }

    /// How the thread got on with [`Self::save`].
    fn stored(&mut self, number: u64, result: Result<(), String>) {
        let Some(open) = self.known(number) else {
            return;
        };
        match result {
            Ok(()) => open.phase = Phase::Saved,
            Err(why) => {
                open.phase = Phase::Editing;
                open.trouble = Some(format!("Not saved: {why}."));
            }
        }
    }

    fn step(&mut self) -> Step {
        let Some(open) = &mut self.open else {
            return Step::Nothing;
        };
        match (open.phase, &open.file) {
            (Phase::Loaded, Some(file)) => {
                open.phase = Phase::Editing;
                Step::Fill(file.text.clone())
            }
            (Phase::Saved, _) => self.end(),
            _ => Step::Nothing,
        }
    }

    /// Back to the settings, or to the page.
    fn end(&mut self) -> Step {
        match self.open.take() {
            Some(open) if !open.in_dialog => Step::Close,
            _ => Step::Nothing,
        }
    }
}

/// What one drawing shows.
struct Shown {
    title: &'static str,
    line: String,
    /// With the least and the most rows. `None` while there is nothing to edit.
    field: Option<(Entity, [u8; 2])>,
}

impl Editor {
    fn shown(&self) -> Option<Shown> {
        let open = self.open.as_ref()?;
        let line = match (&open.trouble, open.phase, &open.file) {
            (Some(trouble), ..) => trouble.clone(),
            (None, Phase::Saving, _) => "Saving…".to_owned(),
            (None, _, Some(file)) => about(&file.setting),
            (None, _, None) => "Loading…".to_owned(),
        };
        let editing = matches!(open.phase, Phase::Editing | Phase::Saving);
        let file = open.file.as_ref();
        Some(Shown {
            title: file.map_or(open.place.key, |file| keep(&file.setting.label)),
            line,
            field: file
                .filter(|_| editing)
                .and_then(|file| Some((self.field?, rows(&file.setting)))),
        })
    }
}

fn has_lines(setting: &Setting) -> bool {
    setting.kind == Kind::List || setting.multiline
}

fn rows(setting: &Setting) -> [u8; 2] {
    if has_lines(setting) { [6, 16] } else { [1, 4] }
}

fn about(setting: &Setting) -> String {
    let how = match setting.kind {
        Kind::List => "One item per line.",
        Kind::Color => "A colour such as #1b1420 or #abc.",
        _ if setting.multiline => "Can have several lines.",
        _ => "One line of text.",
    };
    format!("{} {how}", keep(&setting.description))
        .trim_start()
        .to_owned()
}

/// Shows one setting: in the window with the settings if `in_dialog` says so, which must be open then, else in a
/// modal of its own.
///
/// # Safety
/// As [`super::open`].
pub unsafe fn open(window: *mut c_void, app: *mut c_void, place: Place, in_dialog: bool) {
    let Some(parts) = PARTS.get().filter(|_| is_on()) else {
        return;
    };
    // SAFETY: as in `super::open`.
    unsafe {
        let mut layer = MaybeUninit::<Entity>::zeroed();
        (parts.layer)(layer.as_mut_ptr(), window, app);
        let layer = layer.assume_init();
        if layer.id[0] == 0 {
            tracing::warn!("this window has no room for the editor of a setting");
            return;
        }
        // A field belongs to the window that it was made for.
        let old = GUARD.run(|| {
            let editor = editor();
            let same = editor.layer.is_some_and(|before| before.id == layer.id);
            editor.field.filter(|_| same)
        });
        let Some(old) = old else { return };
        let field = match old {
            Some(field) => field,
            None => {
                let mut field = MaybeUninit::<Entity>::uninit();
                (parts.field)(field.as_mut_ptr(), app, window);
                field.assume_init()
            }
        };
        let begun = GUARD.run(|| {
            let number = {
                let mut editor = editor();
                editor.layer = Some(layer);
                editor.field = Some(field);
                editor.begin(place, in_dialog)
            };
            if !quick::off_ui_thread(move || load(number, place)) {
                editor().loaded(number, Err(NO_THREAD.to_owned()));
            }
        });
        if begun.is_some() && !in_dialog {
            let builder = Builder {
                kind: 0,
                handler: handler(0, &BUILD),
            };
            (parts.open)(&layer, &Text::new(KEY), &mut options(), &builder, app);
        }
    }
}

const NO_THREAD: &str = "pawcord has a problem, see payload.log";

/// On the thread for files.
fn load(number: u64, place: Place) {
    GUARD.run(|| {
        let file = page::editable(place);
        if let Err(why) = &file {
            tracing::warn!(why, ?place, "nothing to edit");
        }
        editor().loaded(number, file);
        toasts::on_ui_thread(settle);
    });
}

/// As [`load`].
fn store(number: u64, place: Place, value: &Value) {
    GUARD.run(|| {
        let result = page::store(place, value);
        if let Err(why) = &result {
            tracing::warn!(why, ?place, "not saved");
        }
        editor().stored(number, result);
        toasts::on_ui_thread(settle);
    });
}

/// Does what the thread or a click has left to do, and has all drawn again.
///
/// # Safety
/// As [`toasts::Job`].
unsafe fn settle(app: *mut c_void) {
    let step = GUARD.run(|| editor().step());
    // SAFETY: passed on.
    unsafe { carry_out(step.unwrap_or(Step::Nothing), app) };
}

/// # Safety
/// Only on Phoenix's UI thread, with its app, and outside of a [`HookGuard`].
unsafe fn carry_out(step: Step, app: *mut c_void) {
    let Some(parts) = PARTS.get() else { return };
    let (layer, field) = {
        let editor = editor();
        (editor.layer, editor.field)
    };
    // SAFETY: the caller's promise, and the field is kept for good. A window that is gone is no problem for a weak
    // handle.
    unsafe {
        match (step, layer, field) {
            (Step::Fill(text), _, Some(field)) => parts.write(&field, &text, app),
            (Step::Close, Some(layer), _) => (parts.close)(&layer, KEY.as_ptr(), KEY.len(), app),
            _ => {}
        }
        quick::redraw(app);
    }
}

/// Builds the modal for one drawing.
///
/// # Safety
/// Only on Phoenix's UI thread while it draws, with a place for the element, as [`super::build`].
pub(super) unsafe extern "C-unwind" fn build(
    out: *mut Element,
    _: *const usize,
    _: *mut c_void,
    _: *mut c_void,
) -> *mut Element {
    // Nothing is known only after a panic of ours, or for the last drawing of a modal that is closed.
    let shown = GUARD.run(|| editor().shown()).flatten();
    let shown = shown.unwrap_or_else(|| Shown {
        title: page::TITLE,
        line: String::new(),
        field: None,
    });
    // `open` needs them too.
    let Some(parts) = PARTS.get() else {
        std::process::abort();
    };
    // SAFETY: the same calls as in `super::build`.
    unsafe {
        let mut plain = Modal::empty();
        (parts.modal)(&mut plain, &Text::new(shown.title));
        plain.set(ON_CLOSE, handler(0, &CLOSE));
        let mut modal = Modal::empty();
        (parts.subtitle)(&mut modal, &mut plain, &RawString::of(&shown.line));
        if let Some((field, [least, most])) = shown.field {
            let mut area = TextArea::empty();
            (parts.text_area)(&mut area, &field);
            area.set(LEAST_ROWS, [1, least]);
            area.set(MOST_ROWS, [1, most]);
            let mut filled = Modal::empty();
            (parts.add_text_area)(&mut filled, &mut modal, &mut area);
            modal = filled;
        }
        for (number, act) in Act::ALL.into_iter().enumerate() {
            if act == Act::Save && shown.field.is_none() {
                continue;
            }
            let (id, label) = act.button();
            let mut button = Button::empty();
            (parts.button)(&mut button, id.as_ptr(), id.len(), &Text::new(label));
            button.set(ON_CLICK, handler(number, &CLICK));
            button.set(LOOK, u8::from(act != Act::Save));
            let mut next = Modal::empty();
            (parts.add_button)(&mut next, &mut modal, &mut button);
            modal = next;
        }
        (parts.modal_node)(out, &mut modal, &HERE)
    }
}

/// # Safety
/// Only Phoenix calls this, for a click on one of our buttons, whose number is there.
unsafe extern "C-unwind" fn click(
    number: *const usize,
    _: *const c_void,
    _: *mut c_void,
    app: *mut c_void,
) {
    // SAFETY: the caller's promise.
    let act = Act::ALL.get(unsafe { *number }).copied();
    // SAFETY: Phoenix's app, on its thread.
    unsafe {
        match act {
            Some(Act::Save) => save(app),
            Some(Act::Cancel) => cancel(app),
            None => {}
        }
    }
}

/// # Safety
/// Only Phoenix calls this, for a click on the modal's own cross.
unsafe extern "C-unwind" fn closed(_: *const usize, _: *mut c_void, app: *mut c_void) {
    // SAFETY: Phoenix's app, on its thread.
    unsafe { cancel(app) };
}

/// # Safety
/// As [`carry_out`].
unsafe fn cancel(app: *mut c_void) {
    let step = editor().end();
    // SAFETY: passed on.
    unsafe { carry_out(step, app) };
}

/// # Safety
/// As [`carry_out`].
unsafe fn save(app: *mut c_void) {
    let field = editor().field;
    let (Some(parts), Some(field)) = (PARTS.get(), field) else {
        return;
    };
    // SAFETY: passed on, and the field is kept for good.
    let Some(text) = (unsafe { parts.read(&field, app) }) else {
        return;
    };
    GUARD.run(|| {
        let wanted = editor().save(&text);
        if let Some((number, place, value)) = wanted
            && !quick::off_ui_thread(move || store(number, place, &value))
        {
            editor().stored(number, Err(NO_THREAD.to_owned()));
        }
    });
    // SAFETY: passed on.
    unsafe { settle(app) };
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::tabs::Subject;

    const PLACE: Place = Place {
        plugin: Subject::Mine("p"),
        key: "k",
    };

    fn file(setting: Value, text: &str, problem: Option<&str>) -> Result<Editable, String> {
        Ok(Editable {
            setting: serde_json::from_value(setting).unwrap(),
            text: text.to_owned(),
            problem: problem.map(str::to_owned),
        })
    }

    fn colour(text: &str, problem: Option<&str>) -> Result<Editable, String> {
        let setting = json!({"type":"color","label":"Tint","default":"#000000"});
        file(setting, text, problem)
    }

    fn new() -> Editor {
        let entity = Entity {
            id: [1; 2],
            rest: [0; 3],
        };
        Editor {
            layer: Some(entity),
            field: Some(entity),
            last: 0,
            open: None,
        }
    }

    fn line(editor: &Editor) -> String {
        editor.shown().unwrap().line
    }

    #[test]
    fn a_mistake_keeps_the_draft_open() {
        let mut editor = new();
        let number = editor.begin(PLACE, true);
        assert_eq!(line(&editor), "Loading…");
        assert!(editor.shown().unwrap().field.is_none());
        assert_eq!(editor.save("#111111"), None);

        editor.loaded(number, colour("#000000", None));
        assert_eq!(editor.step(), Step::Fill("#000000".into()));
        // The field is filled once, so what the user types stays.
        assert_eq!(editor.step(), Step::Nothing);

        assert_eq!(editor.save("red"), None);
        let says = line(&editor);
        assert!(says.starts_with("Not saved: the value has to be a colour"));
        assert_eq!(editor.step(), Step::Nothing);
        let shown = editor.shown().unwrap();
        assert_eq!((shown.title, shown.field.is_some()), ("Tint", true));

        let wanted = editor.save("#abc");
        assert_eq!(wanted, Some((number, PLACE, json!("#aabbcc"))));
        assert_eq!(line(&editor), "Saving…");
        // A second click meanwhile.
        assert_eq!(editor.save("#abc"), None);
        editor.stored(number, Err("no disk".into()));
        assert_eq!(line(&editor), "Not saved: no disk.");
        assert_eq!(editor.step(), Step::Nothing);

        assert!(editor.save("#abc").is_some());
        editor.stored(number, Ok(()));
        // Back to the settings, in the same window.
        assert_eq!(editor.step(), Step::Nothing);
        assert!(editor.open.is_none());
    }

    #[test]
    fn a_modal_of_its_own_is_closed_at_the_end() {
        let mut editor = new();
        let number = editor.begin(PLACE, false);
        editor.loaded(number, colour("#000000", None));
        editor.step();
        // Unchanged, so there is nothing to write.
        assert_eq!(editor.save("#000000"), None);
        assert_eq!(editor.step(), Step::Close);
        assert_eq!(editor.step(), Step::Nothing);
        editor.begin(PLACE, false);
        assert_eq!(editor.end(), Step::Close);
    }

    #[test]
    fn a_wrong_value_in_the_file_is_not_taken_as_unchanged() {
        let mut editor = new();
        let number = editor.begin(PLACE, true);
        let list = json!({"type":"list","label":"l","default":[]});
        editor.loaded(number, file(list, "a", Some("has to be a list")));
        assert_eq!(line(&editor), "The value in config.toml has to be a list.");
        editor.step();
        assert_eq!(editor.save("a"), Some((number, PLACE, json!(["a"]))));
    }

    #[test]
    fn what_comes_too_late_changes_nothing() {
        let mut editor = new();
        let first = editor.begin(PLACE, true);
        let second = editor.begin(PLACE, true);
        editor.loaded(first, colour("#111111", None));
        assert_eq!(editor.step(), Step::Nothing);
        editor.loaded(second, Err("a mistake".into()));
        assert_eq!(line(&editor), "Not loaded: a mistake.");
        assert!(editor.shown().unwrap().field.is_none());
        editor.end();
        editor.stored(second, Ok(()));
        assert_eq!(editor.step(), Step::Nothing);
    }
}
