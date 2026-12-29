//! Text fields for the settings of a plugin, in the window of [`super::dialog`].
//!
//! The fields are Phoenix's own `TextInput`, and the lines they stand in are `gpui`'s plain `Div`. Each field has its
//! text in an entity, as that of the editor. Those are made once per window and used again for every plugin.
//!
//! [`collect`] looks at the texts for each drawing, which Phoenix does after each key. What has changed goes to
//! `config.toml` once the user has not typed for [`QUIET`], or at once when the window is closed.
//!
//! Without this, the window has buttons that open `config.toml` instead.

use std::ffi::c_void;
use std::mem::MaybeUninit;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread;
use std::time::Duration;

use pawcord_hooks::{HookGuard, Resolved, Strategy, Target};
use pawcord_scanner::{Fingerprint, PeImage, Tolerance};

use super::{Element, Entity, PARTS as MODAL, Raw};
use crate::knobs::typed;
use crate::page::{self, Text, style};
use crate::quick::{self, HERE, Place, function, tolerance};
use crate::tabs::{Input, Subject, keep};

pub const FEATURE: &str = "text fields in the settings window";

/// How long after the last key the file is written.
const QUIET: Duration = Duration::from_millis(600);

type Div = Raw<0x88>;
type TextInput = Raw<0x310>;
/// Its style is at its start, with the places of [`style`].
type Picture = Raw<0x320>;

/// Of the small picture, in the corner of the large one, over whose edge it goes.
const SMALL: u8 = 22;
const OVER_EDGE: u8 = 4;

/// In a [`Div`]: the list of what is in it.
const CHILDREN: usize = 0x40;
/// In a [`TextInput`]: the text above it, the one that is seen while it is empty, and whether it can't be changed.
const LABEL: usize = 0x160;
const HINT: usize = 0x1d8;
const DISABLED: usize = 0x301;

struct Parts {
    div: unsafe extern "C-unwind" fn(*mut Div) -> *mut Div,
    /// The same style as that of the page's elements.
    style: unsafe extern "C-unwind" fn(*const Div) -> *mut u8,
    /// The list in a [`Div`], and what it takes over.
    add: unsafe extern "C-unwind" fn(*mut u8, *mut Element),
    div_element: unsafe extern "C-unwind" fn(*mut Element, *mut Div) -> *mut Element,
    /// Makes its own handle of the field.
    input: unsafe extern "C-unwind" fn(*mut TextInput, *const Entity) -> *mut TextInput,
    input_element:
        unsafe extern "C-unwind" fn(*mut Element, *mut TextInput, *const Place) -> *mut Element,
    /// Makes a field for one line, for this app and window.
    field: unsafe extern "C-unwind" fn(*mut Entity, *mut c_void, *mut c_void),
    /// Without them, the card has an empty square.
    pictures: Option<Pictures>,
}

/// How Phoenix shows a picture from a link. It loads it by itself, and shows nothing until then.
struct Pictures {
    /// Of a link that is kept for good.
    source: unsafe extern "C-unwind" fn(*const u8, usize) -> *mut c_void,
    /// Takes over the source. The text is an id, kept for good.
    picture:
        unsafe extern "C-unwind" fn(*mut Picture, *mut c_void, *const u8, usize) -> *mut Picture,
    element: unsafe extern "C-unwind" fn(*mut Element, *mut Picture, *const Place) -> *mut Element,
}

static PARTS: OnceLock<Parts> = OnceLock::new();
static GUARD: HookGuard = HookGuard::new("settings fields");
static ON: AtomicBool = AtomicBool::new(false);
static FORM: Mutex<Form> = Mutex::new(Form {
    layer: None,
    fields: Vec::new(),
    plugin: None,
    held: Vec::new(),
});
/// What the user has typed and the file does not have yet.
static TYPED: Mutex<Vec<(Subject, &'static str, String)>> = Mutex::new(Vec::new());

struct Form {
    /// Of the window that the fields belong to.
    layer: Option<Entity>,
    /// Kept for good, and used for as long as the layer is the same.
    fields: Vec<Entity>,
    plugin: Option<Subject>,
    /// The key and the text of each field that is in use, in their order.
    held: Vec<(&'static str, String)>,
}

// SAFETY: only used on Phoenix's UI thread. The lock is for the compiler.
unsafe impl Send for Form {}

fn form() -> MutexGuard<'static, Form> {
    FORM.lock().unwrap_or_else(PoisonError::into_inner)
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
    // For those that have copies.
    let called = |id, size, hash, (caller_size, caller_hash, at)| Target {
        strategies: vec![Strategy::CalledBy {
            caller: Fingerprint {
                size: caller_size,
                hash: caller_hash,
            },
            at,
        }],
        tolerance: Tolerance::Exact,
        ..target(id, size, hash)
    };
    let optional = |id, size, hash| Target {
        required: false,
        ..target(id, size, hash)
    };
    vec![
        optional("form_picture_source", 0x31, 0xe7bd_50db_8b85_d871),
        optional("form_picture", 0xec, 0xb4e0_cca7_32e0_05b6),
        optional("form_picture_element", 0x8e, 0x1248_d3a8_9055_b326),
        target("form_div", 0x16f, 0x9ec8_fd8e_b556_dd1c),
        target("form_div_style", 0x3c, 0x27eb_2d76_84cc_ea03),
        target("form_add", 0x1ed, 0x07d8_2b75_8b68_6dd7),
        called(
            "form_div_element",
            0x197,
            0x0195_a4df_5236_e73f,
            (0x19b, 0x87c4_3a33_0155_c9d2, 0x150),
        ),
        target("form_input", 0x12b, 0x9f35_678b_fcfb_1922),
        target("form_input_element", 0x8e, 0xf971_b45d_00ce_abdc),
        // The same code as `editor_field`, except that it calls the function for one line.
        called(
            "form_field",
            0x23f,
            0xd33a_47bb_3d12_81a3,
            (0x8ee, 0x4156_22a6_0691_6322, 0x466),
        ),
    ]
}

/// To be called before [`turn_on`]. If something is missing, this has no effect.
///
/// # Safety
/// `resolved` must come from a plan with [`targets`] and from this image, which is the running program.
pub unsafe fn prepare(image: &PeImage, resolved: &Resolved) {
    // SAFETY: passed on. Each has the fingerprint of the function that its type here was read from.
    let parts = unsafe {
        (|| {
            Some(Parts {
                div: function(image, resolved, "form_div")?,
                style: function(image, resolved, "form_div_style")?,
                add: function(image, resolved, "form_add")?,
                div_element: function(image, resolved, "form_div_element")?,
                input: function(image, resolved, "form_input")?,
                input_element: function(image, resolved, "form_input_element")?,
                field: function(image, resolved, "form_field")?,
                pictures: (|| {
                    Some(Pictures {
                        source: function(image, resolved, "form_picture_source")?,
                        picture: function(image, resolved, "form_picture")?,
                        element: function(image, resolved, "form_picture_element")?,
                    })
                })(),
            })
        })()
    };
    if let Some(parts) = parts {
        let _ = PARTS.set(parts);
    }
}

/// To be called once this feature is in and the window is on.
pub fn turn_on() {
    let on = PARTS.get().is_some() && super::dialog::is_on();
    ON.store(on, Ordering::Relaxed);
}

pub fn is_on() -> bool {
    ON.load(Ordering::Relaxed)
}

/// Puts what `config.toml` has into the fields, for the plugin that the window shows.
///
/// # Safety
/// Only on Phoenix's UI thread, with its window and app, outside of a drawing and of a [`HookGuard`]. `layer` must be
/// that of the window.
pub(super) unsafe fn fill(layer: Entity, window: *mut c_void, app: *mut c_void) {
    let (Some(parts), Some(modals)) = (PARTS.get().filter(|_| is_on()), MODAL.get()) else {
        return;
    };
    let known = GUARD.run(|| {
        let wanted = page::dialog_texts()?;
        let mut form = form();
        if form.layer.is_none_or(|before| before.id != layer.id) {
            // A field belongs to the window that it was made for.
            form.layer = Some(layer);
            form.fields.clear();
        }
        // Not to be mixed up with what comes into the fields now.
        form.held.clear();
        Some((wanted, form.fields.clone()))
    });
    let Some(Some(((plugin, texts), mut fields))) = known else {
        return;
    };
    // SAFETY: the calls are those of `super::open`, for a field of another kind.
    unsafe {
        while fields.len() < texts.len() {
            let mut field = MaybeUninit::<Entity>::uninit();
            (parts.field)(field.as_mut_ptr(), app, window);
            fields.push(field.assume_init());
        }
        for (field, (_, text)) in fields.iter().zip(&texts) {
            modals.write(field, text, app);
        }
    }
    GUARD.run(|| {
        let mut form = form();
        form.fields = fields;
        form.plugin = Some(plugin);
        form.held = texts;
    });
}

/// Notes what the user has typed since the last time, and has it written to the file soon.
///
/// # Safety
/// Only on Phoenix's UI thread, with its app, and outside of a [`HookGuard`].
pub(super) unsafe fn collect(app: *mut c_void) {
    let Some(modals) = MODAL.get().filter(|_| is_on()) else {
        return;
    };
    let fields = GUARD.run(|| {
        let form = form();
        form.fields[..form.held.len()].to_vec()
    });
    // SAFETY: passed on, and these fields are kept for good.
    let texts = fields
        .unwrap_or_default()
        .iter()
        .map(|field| unsafe { modals.read(field, app) })
        .collect();
    GUARD.run(|| {
        if form().take(texts) {
            save_soon();
        }
    });
}

impl Form {
    /// Compares the texts with those before. Says whether there is something to write.
    fn take(&mut self, texts: Vec<Option<String>>) -> bool {
        let Some(plugin) = self.plugin else {
            return false;
        };
        let mut waiting = TYPED.lock().unwrap_or_else(PoisonError::into_inner);
        let mut changed = false;
        for ((key, held), text) in self.held.iter_mut().zip(texts) {
            // Without a text, Phoenix is busy with the field.
            if let Some(text) = text.filter(|text| text != held) {
                held.clone_from(&text);
                waiting.retain(|(p, k, _)| (*p, *k) != (plugin, *key));
                waiting.push((plugin, *key, text));
                changed = true;
            }
        }
        changed
    }
}

/// Writes what is typed to the file, if it waits for that.
pub(super) fn save_now() {
    let typed = std::mem::take(&mut *TYPED.lock().unwrap_or_else(PoisonError::into_inner));
    if !typed.is_empty() {
        page::type_in(&typed);
    }
}

/// As [`save_now`], once the user has paused.
fn save_soon() {
    static SAVER: OnceLock<Option<Sender<()>>> = OnceLock::new();
    let saver = SAVER.get_or_init(|| {
        let (sender, keys) = channel();
        let spawned = thread::Builder::new()
            .name("pawcord fields".into())
            .spawn(move || save_after(&keys));
        if let Err(error) = &spawned {
            tracing::warn!(%error, "what is typed is saved when the window is closed");
        }
        spawned.is_ok().then_some(sender)
    });
    if let Some(saver) = saver {
        let _ = saver.send(());
    }
}

fn save_after(keys: &Receiver<()>) {
    while keys.recv().is_ok() {
        while keys.recv_timeout(QUIET).is_ok() {}
        save_now();
        // For the preview.
        crate::toasts::on_ui_thread(quick::redraw);
    }
}

/// Puts what is wrong with the text of a field into its label.
pub(super) fn judge(inputs: &mut [Input]) {
    let form = form();
    for input in inputs {
        let held = form.held.iter().find(|(key, _)| *key == input.key);
        if let Some(Err(problem)) = held.map(|(_, text)| typed(&input.setting, text)) {
            input.label = keep(&format!("{}: {problem}", input.label));
        }
    }
}

/// An element whose children go one below the other, for all that is in the window.
///
/// The functions are those that Phoenix calls for its own forms, in their order. Each fills its place and takes over
/// what the one before it wrote.
pub(super) struct Column {
    parts: &'static Parts,
    div: Div,
    gap: f32,
}

impl Column {
    /// `None` if there are no text fields.
    ///
    /// # Safety
    /// This and all below only while Phoenix is drawing the window, and outside of a [`HookGuard`]. The end has to be
    /// [`Self::element`].
    pub unsafe fn new() -> Option<Self> {
        let parts = PARTS.get().filter(|_| is_on())?;
        // SAFETY: the caller's promise.
        unsafe {
            let gap = page::pixels(12)?;
            let div = parts.stack(style::COLUMN, gap);
            Some(Self { parts, div, gap })
        }
    }

    /// # Safety
    /// As [`Self::new`]. Takes over the element.
    pub unsafe fn add(&mut self, mut element: Element) {
        // SAFETY: the caller's promise.
        unsafe { self.parts.put(&mut self.div, &mut element) }
    }

    /// The card of an activity, with the links to its large and its small picture.
    ///
    /// # Safety
    /// As [`Self::add`].
    pub unsafe fn add_card(&mut self, mut card: Element, links: &[Option<&'static str>; 2]) {
        let parts = self.parts;
        // SAFETY: the caller's promise.
        unsafe {
            let mut around = parts.stack(style::COLUMN, 0.0);
            parts.put(&mut around, &mut card);
            let small_at = page::CARD_EDGE + page::PICTURE + OVER_EDGE - SMALL;
            let places = [
                ("pawcord-large", page::CARD_EDGE, page::PICTURE, 8),
                ("pawcord-small", small_at, SMALL, SMALL / 2),
            ];
            if let Some(pictures) = &parts.pictures {
                for (link, (id, at, side, round)) in links.iter().zip(places) {
                    let Some(link) = link else { continue };
                    let lengths = [at, side, round].map(|length| page::pixels(length));
                    let [Some(at), Some(side), Some(round)] = lengths else {
                        continue;
                    };
                    let [at, side, round] = [at, side, round].map(|length| [0, length.to_bits()]);
                    let source = (pictures.source)(link.as_ptr(), link.len());
                    let mut picture = Picture::empty();
                    (pictures.picture)(&mut picture, source, id.as_ptr(), id.len());
                    picture.set(style::WIDTH, side);
                    picture.set(style::HEIGHT, side);
                    picture.set(style::CORNERS, [round; 4]);
                    let mut element = Element::empty();
                    (pictures.element)(&mut element, &mut picture, &HERE);

                    let mut frame = parts.stack(style::COLUMN, 0.0);
                    let look = (parts.style)(&frame);
                    look.add(style::POSITION).write(1);
                    for (place, length) in [
                        (style::TOP, at),
                        (style::LEFT, at),
                        (style::WIDTH, side),
                        (style::HEIGHT, side),
                    ] {
                        look.add(place).cast::<[u32; 2]>().write(length);
                    }
                    parts.put(&mut frame, &mut element);
                    parts.put_div(&mut around, frame);
                }
            }
            parts.put_div(&mut self.div, around);
        }
    }

    /// Next to each other, all of the same width.
    ///
    /// # Safety
    /// As [`Self::new`].
    pub unsafe fn add_inputs(&mut self, inputs: &[Input]) {
        let fields: Vec<_> = {
            let form = form();
            let place = |key| form.held.iter().position(|(held, _)| *held == key);
            let field = |input: &Input| form.fields.get(place(input.key)?).copied();
            inputs.iter().map(field).collect()
        };
        let parts = self.parts;
        // SAFETY: the caller's promise. The numbers are where Phoenix's own functions for these write, whose places
        // are still empty, so nothing has to be dropped before.
        unsafe {
            let mut line = parts.stack(style::LINE, self.gap);
            for (input, field) in inputs.iter().zip(fields) {
                let Some(field) = field else { continue };
                let mut text = TextInput::empty();
                (parts.input)(&mut text, &field);
                text.set(LABEL, Text::new(input.label));
                if !input.hint.is_empty() {
                    text.set(HINT, Text::new(input.hint));
                }
                text.set(DISABLED, u8::from(!input.live));
                let mut element = Element::empty();
                (parts.input_element)(&mut element, &mut text, &HERE);
                // They shrink alike to make room for the gaps.
                let mut cell = parts.stack(style::COLUMN, 0.0);
                let look = (parts.style)(&cell);
                let width = [2, (1.0 / inputs.len() as f32).to_bits()];
                look.add(style::WIDTH).cast::<[u32; 2]>().write(width);
                look.add(style::LEAST_WIDTH)
                    .cast::<[u32; 2]>()
                    .write([0; 2]);
                parts.put(&mut cell, &mut element);
                parts.put_div(&mut line, cell);
            }
            parts.put_div(&mut self.div, line);
        }
    }

    /// # Safety
    /// As [`Self::new`].
    pub unsafe fn element(mut self) -> Element {
        let mut element = Element::empty();
        // SAFETY: the caller's promise.
        unsafe { (self.parts.div_element)(&mut element, &mut self.div) };
        element
    }
}

impl Parts {
    /// # Safety
    /// As [`Column::new`].
    unsafe fn stack(&self, direction: u8, gap: f32) -> Div {
        let mut div = Div::empty();
        // SAFETY: the caller's promise, and the style is this element's alone.
        unsafe {
            (self.div)(&mut div);
            let look = (self.style)(&div);
            look.add(style::DISPLAY).write(style::FLEX);
            look.add(style::DIRECTION).write(direction);
            let gap = [0, gap.to_bits()];
            look.add(style::GAP).cast::<[[u32; 2]; 2]>().write([gap; 2]);
        }
        div
    }

    /// # Safety
    /// As [`Column::add`].
    unsafe fn put(&self, div: &mut Div, element: &mut Element) {
        // SAFETY: the list is at this place in it.
        unsafe { (self.add)(div.0.as_mut_ptr().cast::<u8>().add(CHILDREN), element) }
    }

    /// # Safety
    /// As [`Column::add`].
    unsafe fn put_div(&self, around: &mut Div, mut div: Div) {
        let mut element = Element::empty();
        // SAFETY: the caller's promise.
        unsafe {
            (self.div_element)(&mut element, &mut div);
            self.put(around, &mut element);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_was_typed_waits_for_the_file() {
        let plugin = Subject::BuiltIn(0);
        let mut form = Form {
            layer: None,
            fields: Vec::new(),
            plugin: Some(plugin),
            held: vec![("a", "1".into()), ("b", "2".into())],
        };
        let text = |text: &str| Some(text.to_owned());
        assert!(!form.take(vec![text("1"), None]));
        assert!(form.take(vec![text("1"), text("23")]));
        assert!(form.take(vec![text("1"), text("234")]));
        assert!(!form.take(vec![text("1"), text("234")]));
        // The last text only.
        let waiting = std::mem::take(&mut *TYPED.lock().unwrap());
        assert_eq!(waiting, [(plugin, "b", "234".to_owned())]);
    }
}
