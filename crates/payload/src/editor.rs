//! The editor for Quick CSS: a window of Phoenix's own over its main window, with its own text field.
//!
//! Phoenix has one layer for such modals in each main window. [`open`] gives it a function that builds the
//! modal, which it calls for each drawing: [`build`]. Escape and a click beside it close it, which is Phoenix's
//! own work. The text field lives on when the modal is closed, so what is not saved is there the next time.
//!
//! What the buttons do with files goes through the thread of [`crate::quick`], and so does the line about how it
//! went, which stands below the title.
//!
//! The offsets are those of Phoenix 2.0.102170; fingerprints and shapes keep this away from other code. As in
//! [`crate::page`], Phoenix's functions must not be called inside a [`HookGuard`].

pub mod dialog;
pub mod form;
pub mod value;

use std::ffi::c_void;
use std::mem::MaybeUninit;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};

use pawcord_hooks::{HookGuard, Resolved, Strategy, Target};
use pawcord_scanner::{Fingerprint, PeImage};

use crate::page::{Text, allocate};
use crate::quick::{self, HERE, Place, function, tolerance};

pub const FEATURE: &str = "quick css editor";

/// What the layer knows the modal by.
const KEY: &str = "pawcord-quick-css";
const TITLE: &str = "Quick CSS";
/// Lines of text that are seen at once.
const ROWS: u8 = 16;

/// What Phoenix's functions fill in and take over, each with room for exactly one.
#[repr(C, align(16))]
struct Raw<const SIZE: usize>(MaybeUninit<[u8; SIZE]>);

impl<const SIZE: usize> Raw<SIZE> {
    fn empty() -> Self {
        Self(MaybeUninit::uninit())
    }

    /// # Safety
    /// `at` must be a place in it for a `T`.
    unsafe fn set<T>(&mut self, at: usize, value: T) {
        debug_assert!(at + size_of::<T>() <= SIZE);
        // SAFETY: the caller's promise.
        unsafe {
            let place = self.0.as_mut_ptr().cast::<u8>().add(at);
            place.cast::<T>().write_unaligned(value);
        }
    }
}

type Modal = Raw<0x3f0>;
type Button = Raw<0x360>;
type TextArea = Raw<0x1b0>;
type Options = Raw<0x170>;
type Element = Raw<0x20>;

/// In a [`Modal`]: what to call when its own cross is clicked.
const ON_CLOSE: usize = 0x248;
/// In a [`Button`]: what to call for a click, and 0 for one that stands out or 1 for a quiet one.
const ON_CLICK: usize = 0x2e8;
const LOOK: usize = 0x357;
/// In a [`TextArea`]: the least and the most rows, each with a 1 before it.
const LEAST_ROWS: usize = 0x198;
const MOST_ROWS: usize = 0x19a;

/// Phoenix's handle of something that it keeps for the app, a weak one or a counted one. The first two numbers
/// say which.
#[repr(C)]
#[derive(Clone, Copy)]
struct Entity {
    id: [u32; 2],
    rest: [usize; 3],
}

const _: () = assert!(size_of::<Entity>() == 0x20);

/// What a text field gets with a call: the app, and a weak handle of itself.
#[repr(C)]
struct Context {
    app: *mut c_void,
    field: Entity,
}

/// Rust's `String`.
#[repr(C)]
struct RawString {
    /// 0, since Phoenix copies the text and must not free ours.
    capacity: usize,
    start: *const u8,
    len: usize,
}

impl RawString {
    fn of(text: &str) -> Self {
        Self {
            capacity: 0,
            start: text.as_ptr(),
            len: text.len(),
        }
    }
}

/// Rust's `Rc<dyn Fn>`, with one number that the function gets.
#[repr(C)]
#[derive(Clone, Copy)]
struct Handler {
    shared: *mut Shared,
    table: *const Table,
}

#[repr(C)]
struct Shared {
    strong: usize,
    weak: usize,
    value: usize,
}

/// What Phoenix knows about our functions. Which arguments they get depends on where it calls them.
#[repr(C)]
struct Table {
    drop: unsafe extern "C-unwind" fn(*mut c_void),
    size: usize,
    align: usize,
    call_once: *const c_void,
    call_mut: *const c_void,
    call: *const c_void,
}

// SAFETY: addresses of functions.
unsafe impl Sync for Table {}

const fn table(call: *const c_void) -> Table {
    Table {
        drop: nothing,
        size: size_of::<usize>(),
        align: align_of::<usize>(),
        // Phoenix has only the shared function, so it can't call these.
        call_once: call,
        call_mut: call,
        call,
    }
}

type Build = unsafe extern "C-unwind" fn(
    *mut Element,
    *const usize,
    *mut c_void,
    *mut c_void,
) -> *mut Element;
type Click = unsafe extern "C-unwind" fn(*const usize, *const c_void, *mut c_void, *mut c_void);
type Close = unsafe extern "C-unwind" fn(*const usize, *mut c_void, *mut c_void);
type Update = unsafe extern "C-unwind" fn(*mut c_void, *mut c_void, *const c_void, *mut c_void);

static BUILD: Table = table(build as Build as *const c_void);
static CLICK: Table = table(click as Click as *const c_void);
static CLOSE: Table = table(closed as Close as *const c_void);
/// Not shared: Phoenix borrows it for one call.
static UPDATE: Table = table(update as Update as *const c_void);

/// Called for the number in a [`Shared`], which needs nothing.
unsafe extern "C-unwind" fn nothing(_: *mut c_void) {}

/// What the modal shows. The first number is 0 for something that is built anew each time.
#[repr(C)]
struct Builder {
    kind: usize,
    handler: Handler,
}

struct Parts {
    /// The place, the window and the app. The result starts with 0 if the window has no layer.
    layer: unsafe extern "C-unwind" fn(*mut Entity, *mut c_void, *mut c_void),
    /// The layer, the key, options, what to show, and the app.
    open: unsafe extern "C-unwind" fn(
        *const Entity,
        *const Text,
        *mut Options,
        *const Builder,
        *mut c_void,
    ),
    close: unsafe extern "C-unwind" fn(*const Entity, *const u8, usize, *mut c_void),
    modal: unsafe extern "C-unwind" fn(*mut Modal, *const Text) -> *mut Modal,
    /// The place for the same modal with a line below its title.
    subtitle: unsafe extern "C-unwind" fn(*mut Modal, *mut Modal, *const RawString) -> *mut Modal,
    add_text_area: unsafe extern "C-unwind" fn(*mut Modal, *mut Modal, *mut TextArea) -> *mut Modal,
    add_button: unsafe extern "C-unwind" fn(*mut Modal, *mut Modal, *mut Button) -> *mut Modal,
    modal_node: unsafe extern "C-unwind" fn(*mut Element, *mut Modal, *const Place) -> *mut Element,
    /// The place for the button, its id and its text.
    button: unsafe extern "C-unwind" fn(*mut Button, *const u8, usize, *const Text) -> *mut Button,
    /// Makes its own handle of the field.
    text_area: unsafe extern "C-unwind" fn(*mut TextArea, *const Entity) -> *mut TextArea,
    /// Makes a field for several lines, for this app and window.
    field: unsafe extern "C-unwind" fn(*mut Entity, *mut c_void, *mut c_void),
    /// The field, the text, the window, which it does not use, and the context.
    set_text: unsafe extern "C-unwind" fn(*mut c_void, *const RawString, *mut c_void, *mut Context),
    /// The place, the field and the app.
    text: unsafe extern "C-unwind" fn(*mut Text, *const c_void, *mut c_void) -> *mut Text,
    /// Where the app keeps its things, and which one. Null if it is in use.
    get: unsafe extern "C-unwind" fn(*const u8, u32, u32) -> *const c_void,
    /// Has a function change something of the app's: app, handle, name of its type, and the function.
    update: unsafe extern "C-unwind" fn(
        *mut c_void,
        *const Entity,
        *const u8,
        usize,
        *mut c_void,
        *const Table,
    ),
    free: unsafe extern "C-unwind" fn(*mut c_void, usize, usize),
}

/// Where the app keeps its things.
const THINGS: usize = 0x28;

static PARTS: OnceLock<Parts> = OnceLock::new();
static GUARD: HookGuard = HookGuard::new("quick css editor");
static ON: AtomicBool = AtomicBool::new(false);
static EDITOR: Mutex<Editor> = Mutex::new(Editor {
    layer: None,
    field: None,
    loaded: String::new(),
    sent: None,
    asked: false,
});

struct Editor {
    /// Of the window in which it was opened last. Its count is never given back, which costs nothing.
    layer: Option<Entity>,
    /// Kept for good, and used for as long as the layer is the same.
    field: Option<Entity>,
    /// What was put into the field or saved last. Anything else is the user's and not saved.
    loaded: String,
    /// On its way to the file. Not `loaded` yet, for it not to be lost if that goes wrong.
    sent: Option<String>,
    /// Whether the first of the two clicks for a reset is done.
    asked: bool,
}

// SAFETY: only used on Phoenix's UI thread. The lock is for the compiler.
unsafe impl Send for Editor {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Act {
    Save,
    Reset,
    OpenFile,
    Close,
}

impl Act {
    const ALL: [Self; 4] = [Self::Save, Self::Reset, Self::OpenFile, Self::Close];

    /// The id and the text of its button.
    fn button(self, asked: bool) -> (&'static str, &'static str) {
        match self {
            Self::Save => ("quick-css-save", "Save & Apply"),
            Self::Reset if asked => ("quick-css-reset", "Yes, Clear"),
            Self::Reset => ("quick-css-reset", "Clear"),
            Self::OpenFile => ("quick-css-file", "Open File"),
            Self::Close => ("quick-css-close", "Close"),
        }
    }
}

fn editor() -> MutexGuard<'static, Editor> {
    EDITOR.lock().unwrap_or_else(|e| e.into_inner())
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
        ..target(id, size, hash)
    };
    vec![
        target("editor_layer", 0x8e, 0x1dcf_93da_9398_90c7),
        target("editor_open", 0x777, 0x9325_b924_d1b6_7a67),
        called(
            "editor_close",
            0x17,
            0xd827_84aa_bee2_3684,
            (0xfb, 0x372a_37ef_eb2f_fec2, 0xb2),
        ),
        called(
            "editor_modal",
            0x223,
            0x83f6_1501_618f_7205,
            (0x670, 0x88d5_7e8e_b6b6_e1ce, 0x23e),
        ),
        target("editor_subtitle", 0xce, 0xc90f_dd5e_afc8_7f5e),
        called(
            "editor_add_text_area",
            0x8e,
            0x2a03_7931_d534_ea07,
            (0xc31, 0x97de_084c_594c_220d, 0xa2a),
        ),
        called(
            "editor_add_button",
            0x8e,
            0xa998_ace4_f911_c11f,
            (0x23c0, 0x0c6f_b85c_ddc0_2385, 0xa19),
        ),
        target("editor_modal_node", 0x8e, 0x6f99_b633_2ff1_c6f7),
        called(
            "editor_button",
            0x189,
            0x5318_22fb_66a3_5f66,
            (0x12a, 0x7374_b77e_425b_1172, 0xb1),
        ),
        target("editor_text_area", 0xe0, 0xc415_0192_de0a_b281),
        called(
            "editor_field",
            0x23f,
            0xd33a_47bb_3d12_81a3,
            (0x40c, 0x9068_4add_0689_f2b1, 0x1c9),
        ),
        target("editor_set_text", 0xc7, 0x532b_7d7a_3182_4436),
        target("editor_get_text", 0x155, 0x3c92_a430_7298_66bf),
        target("editor_get", 0xa6, 0xa69e_c4b7_b878_3ff7),
        target("editor_update", 0x1f3, 0x5ba7_d056_f7be_c6f0),
        target("editor_free", 0x34, 0x60f6_6afd_6f26_6806),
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
                layer: function(image, resolved, "editor_layer")?,
                open: function(image, resolved, "editor_open")?,
                close: function(image, resolved, "editor_close")?,
                modal: function(image, resolved, "editor_modal")?,
                subtitle: function(image, resolved, "editor_subtitle")?,
                add_text_area: function(image, resolved, "editor_add_text_area")?,
                add_button: function(image, resolved, "editor_add_button")?,
                modal_node: function(image, resolved, "editor_modal_node")?,
                button: function(image, resolved, "editor_button")?,
                text_area: function(image, resolved, "editor_text_area")?,
                field: function(image, resolved, "editor_field")?,
                set_text: function(image, resolved, "editor_set_text")?,
                text: function(image, resolved, "editor_get_text")?,
                get: function(image, resolved, "editor_get")?,
                update: function(image, resolved, "editor_update")?,
                free: function(image, resolved, "editor_free")?,
            })
        })()
    };
    if let Some(parts) = parts {
        let _ = PARTS.set(parts);
    }
}

/// To be called once the features are in: this one, the page, whose memory it uses, and Quick CSS itself.
pub fn turn_on() {
    ON.store(PARTS.get().is_some(), Ordering::Relaxed);
}

pub fn is_on() -> bool {
    ON.load(Ordering::Relaxed)
}

impl Editor {
    /// What the field should hold when the editor opens, given what it holds and what the file does.
    fn next(&mut self, field: Option<String>, file: String) -> String {
        self.asked = false;
        self.saved(&file);
        match field {
            // The user's own, not saved yet.
            Some(draft) if draft != self.loaded => draft,
            _ => {
                self.loaded.clone_from(&file);
                file
            }
        }
    }

    /// Notes that the file has this text now.
    fn saved(&mut self, file: &str) {
        if let Some(sent) = self.sent.take_if(|sent| sent == file) {
            self.loaded = sent;
        }
    }
}

/// Opens the editor over this window.
///
/// # Safety
/// Only on Phoenix's UI thread, with its window and app, and outside of a [`HookGuard`].
pub unsafe fn open(window: *mut c_void, app: *mut c_void) {
    let Some(parts) = PARTS.get().filter(|_| is_on()) else {
        return;
    };
    // SAFETY: the calls are those that Phoenix makes for its own modals, in their order. All that it takes over is
    // from its own allocator or a constant.
    unsafe {
        let mut layer = MaybeUninit::<Entity>::zeroed();
        (parts.layer)(layer.as_mut_ptr(), window, app);
        let layer = layer.assume_init();
        if layer.id[0] == 0 {
            tracing::warn!("this window has no room for the editor");
            return;
        }
        let before = GUARD.run(|| {
            let editor = editor();
            let same = editor.layer.is_some_and(|before| before.id == layer.id);
            (editor.field, same)
        });
        let Some((old, same)) = before else { return };
        let held = match &old {
            Some(field) => parts.read(field, app),
            None => None,
        };
        // A field belongs to the window that it was made for. Another window gets another one, with the same text.
        let field = match old.filter(|_| same && held.is_some()) {
            Some(field) => field,
            None => {
                let mut field = MaybeUninit::<Entity>::uninit();
                (parts.field)(field.as_mut_ptr(), app, window);
                field.assume_init()
            }
        };
        let text = GUARD.run(|| {
            let mut editor = editor();
            editor.layer = Some(layer);
            editor.field = Some(field);
            editor.next(held, quick::text())
        });
        let Some(text) = text else { return };
        parts.write(&field, &text, app);
        let builder = Builder {
            kind: 0,
            handler: handler(0, &BUILD),
        };
        (parts.open)(&layer, &Text::new(KEY), &mut options(), &builder, app);
    }
}

/// Those that most of Phoenix's own modals have: Escape and a click beside it close it.
fn options() -> Options {
    let mut options = Raw(MaybeUninit::zeroed());
    // SAFETY: all of these are places in it.
    unsafe {
        options.set(0, 2_usize);
        options.set(0xe0, 2_u8);
        options.set(0xe8, 0xff_u8);
        options.set(0x159, 2_u8);
        options.set(0x15c, 1_u8);
        options.set(0x16c, 0xff02_u16);
    }
    options
}

/// # Safety
/// Phoenix has to take it over, and to call it with the arguments that the function in the table wants.
unsafe fn handler(value: usize, table: &'static Table) -> Handler {
    // SAFETY: the memory is new, large enough, and the caller's promise.
    unsafe {
        let shared = allocate(size_of::<Shared>(), align_of::<Shared>()).cast::<Shared>();
        shared.write(Shared {
            strong: 1,
            weak: 1,
            value,
        });
        Handler { shared, table }
    }
}

/// Builds the modal for one drawing.
///
/// # Safety
/// Only Phoenix calls this, on its UI thread, with a place for the element.
unsafe extern "C-unwind" fn build(
    out: *mut Element,
    _: *const usize,
    _: *mut c_void,
    _: *mut c_void,
) -> *mut Element {
    let known = GUARD.run(|| {
        let mut editor = editor();
        if editor.sent.is_some() {
            editor.saved(&quick::text());
        }
        let line = quick::shown().line.map(|(_, line)| line);
        (editor.field, editor.asked, line.unwrap_or_default())
    });
    let (field, asked, mut line) = known.unwrap_or_default();
    if asked {
        line = "Clear the whole file? This cannot be undone.".to_owned();
    }
    // `open` needs them too.
    let Some(parts) = PARTS.get() else {
        std::process::abort();
    };
    // SAFETY: the same calls as Phoenix's own. Each fills its place and takes over what the one before it wrote,
    // and the numbers are where Phoenix writes them itself.
    unsafe {
        let mut plain = Modal::empty();
        (parts.modal)(&mut plain, &Text::new(TITLE));
        plain.set(ON_CLOSE, handler(0, &CLOSE));
        let mut titled = Modal::empty();
        (parts.subtitle)(&mut titled, &mut plain, &RawString::of(&line));
        let mut modal = titled;
        // Not there only after a panic of ours. The modal can then still be closed.
        if let Some(field) = field {
            let mut area = TextArea::empty();
            (parts.text_area)(&mut area, &field);
            area.set(LEAST_ROWS, [1, ROWS]);
            area.set(MOST_ROWS, [1, ROWS]);
            let mut filled = Modal::empty();
            (parts.add_text_area)(&mut filled, &mut modal, &mut area);
            modal = filled;
        }
        for (number, act) in Act::ALL.into_iter().enumerate() {
            let (id, label) = act.button(asked);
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
    let known = GUARD.run(|| {
        let mut editor = editor();
        let asked = std::mem::replace(&mut editor.asked, act == Some(Act::Reset));
        (editor.field, asked)
    });
    let (Some(parts), Some(act), Some((Some(field), asked))) = (PARTS.get(), act, known) else {
        return;
    };
    // SAFETY: Phoenix's app, on its thread, and the field that is kept for good.
    unsafe {
        match act {
            Act::Save => {
                if let Some(text) = parts.read(&field, app) {
                    GUARD.run(|| {
                        editor().sent = Some(text.clone());
                        quick::save(text, true);
                    });
                }
            }
            Act::Reset if asked => {
                parts.write(&field, "", app);
                GUARD.run(|| {
                    let mut editor = editor();
                    editor.asked = false;
                    editor.sent = Some(String::new());
                    quick::save(String::new(), false);
                });
            }
            Act::Reset => {}
            Act::OpenFile => drop(GUARD.run(quick::open_file)),
            Act::Close => return parts.close(app),
        }
        quick::redraw(app);
    }
}

/// # Safety
/// Only Phoenix calls this, for a click on the modal's own cross.
unsafe extern "C-unwind" fn closed(_: *const usize, _: *mut c_void, app: *mut c_void) {
    if let Some(parts) = PARTS.get() {
        // SAFETY: Phoenix's app, on its thread.
        unsafe { parts.close(app) };
    }
}

/// # Safety
/// Only Phoenix calls this, with what [`Parts::write`] gave it and its field.
unsafe extern "C-unwind" fn update(
    change: *mut c_void,
    field: *mut c_void,
    _: *const c_void,
    app: *mut c_void,
) {
    let Some(parts) = PARTS.get() else { return };
    // SAFETY: the caller's promise. The function copies the text, and makes its own handle if it wants to keep one.
    unsafe {
        let change = &*change.cast::<Change>();
        let mut context = Context {
            app,
            field: change.field,
        };
        let text = RawString::of(change.text);
        (parts.set_text)(field, &text, std::ptr::null_mut(), &mut context);
    }
}

/// For [`update`].
struct Change<'a> {
    field: Entity,
    text: &'a str,
}

impl Parts {
    /// What is in the field. `None` if Phoenix is busy with it.
    ///
    /// # Safety
    /// Only on Phoenix's UI thread, with its app and a field of ours.
    unsafe fn read(&self, field: &Entity, app: *mut c_void) -> Option<String> {
        // SAFETY: the caller's promise.
        unsafe {
            let [number, version] = field.id;
            let field = (self.get)(app.cast_const().cast::<u8>().add(THINGS), number, version);
            if field.is_null() {
                return None;
            }
            let mut text = MaybeUninit::<Text>::uninit();
            (self.text)(text.as_mut_ptr(), field, app);
            let text = text.assume_init();
            let read = text.read();
            if text.give_back() {
                let size = Text::shared_size(text.len);
                (self.free)(text.start.cast_mut().cast(), size, align_of::<usize>());
            }
            Some(read)
        }
    }

    /// Puts another text into the field.
    ///
    /// # Safety
    /// As [`Self::read`].
    unsafe fn write(&self, field: &Entity, text: &str, app: *mut c_void) {
        let name = "pawcord::QuickCss";
        let mut change = Change {
            field: *field,
            text,
        };
        // SAFETY: the caller's promise. Phoenix calls `update` with the change before this returns.
        unsafe {
            let change = (&raw mut change).cast();
            (self.update)(app, field, name.as_ptr(), name.len(), change, &UPDATE);
        }
    }

    /// # Safety
    /// Only on Phoenix's UI thread, with its app.
    unsafe fn close(&self, app: *mut c_void) {
        if let Some(Some(layer)) = GUARD.run(|| editor().layer) {
            // SAFETY: the caller's promise. A window that is gone is no problem for a weak handle.
            unsafe { (self.close)(&layer, KEY.as_ptr(), KEY.len(), app) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn editor() -> Editor {
        Editor {
            layer: None,
            field: None,
            loaded: String::new(),
            sent: None,
            asked: true,
        }
    }

    #[test]
    fn what_is_not_saved_is_kept() {
        let mut editor = editor();
        assert_eq!(editor.next(None, "file".into()), "file");
        assert!(!editor.asked);
        // Unchanged by the user, so a change of the file counts.
        assert_eq!(editor.next(Some("file".into()), "new".into()), "new");
        assert_eq!(editor.next(Some("draft".into()), "newer".into()), "draft");
        assert_eq!(editor.next(Some("draft".into()), "newer".into()), "draft");
    }

    #[test]
    fn a_draft_is_one_until_it_is_in_the_file() {
        let mut editor = editor();
        editor.next(None, "file".into());
        editor.sent = Some("draft".into());
        // The file could not be written.
        assert_eq!(editor.next(Some("draft".into()), "file".into()), "draft");
        editor.saved("draft");
        assert_eq!(editor.sent, None);
        assert_eq!(editor.next(Some("draft".into()), "other".into()), "other");
    }

    #[test]
    fn a_handler_is_as_phoenix_frees_it() {
        // Two counts and the value, without a gap before it.
        assert_eq!(size_of::<Shared>(), 0x18);
        assert_eq!(std::mem::offset_of!(Shared, value), 0x10);
        assert_eq!((CLICK.size, CLICK.align), (8, 8));
        assert_eq!(std::mem::offset_of!(Table, call), 0x28);
        assert_eq!(size_of::<Builder>(), 0x18);
        assert_eq!(size_of::<Context>(), 0x28);
    }
}
