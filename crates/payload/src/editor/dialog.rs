//! The settings of one plugin in a window over the page, a modal like that of the editor.
//!
//! What is in it comes from [`crate::page`], drawn with the same functions as the page. Those make elements of
//! another kind than a modal takes. Phoenix has the same problem in some places of its own, and solves it with two
//! functions: `dialog_tree` makes a tree of such an element, and `dialog_mount` makes an element for modals of that
//! tree. The second one also gets the function for the messages that clicks send: [`message`].
//!
//! What a text can be typed into comes from [`form`]. Then the elements above are only some of those in the window.
//!
//! A click on "Edit" puts [`value`] in the place of all that, until the user is done with it.
//!
//! It needs the editor, whose functions it uses. Without this, the page shows the settings itself.

use std::ffi::c_void;
use std::mem::MaybeUninit;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use pawcord_hooks::{HookGuard, Resolved, Strategy, Target};
use pawcord_scanner::{Fingerprint, PeImage, Tolerance};

use super::{
    Build, Builder, Button, Close, Element, Entity, Handler, LOOK, Modal, ON_CLICK, ON_CLOSE,
    PARTS as MODAL, Raw, RawString, Shared, Table, form, handler, options, table, value,
};
use crate::page::{self, Next, Text, allocate};
use crate::quick::{self, HERE, function};
use crate::tabs::{Block, Content, Input, keep};

pub const FEATURE: &str = "plugin settings in a window";

/// What the layer knows the modal by, and the name of the element in it.
const KEY: &str = "pawcord-plugin-settings";
const DONE: &str = "pawcord-plugin-settings-done";

/// In a [`Modal`]: the list of what is in it, as capacity, address and length. New ones have an empty list.
const BODY: usize = 0x18;
/// Of an [`Element`], which our type for it is stricter about.
const ELEMENT_ALIGN: usize = 8;

type Tree = Raw<0x100>;

/// Phoenix's `ElementId`, of the kind that is a text.
#[repr(C)]
struct ElementId {
    kind: usize,
    name: Text,
    rest: usize,
}

impl ElementId {
    const NAME: usize = 2;
}

const _: () = assert!(size_of::<ElementId>() == 0x28);

struct Parts {
    /// Takes over an element of the page.
    tree: unsafe extern "C-unwind" fn(*mut Tree, *mut c_void) -> *mut Tree,
    /// The place, the tree, which it takes over, the element's id, the two halves of a [`Handler`] for messages, the
    /// window and the app.
    mount: unsafe extern "C-unwind" fn(
        *mut Element,
        *mut Tree,
        *const ElementId,
        *mut Shared,
        *const Table,
        *mut c_void,
        *mut c_void,
    ) -> *mut Element,
}

/// Phoenix's `Rc<dyn Any>` with the message of a click: the address of two counts and the value, and its type.
#[repr(C)]
struct Sent {
    shared: *const u8,
    kind: *const c_void,
}

/// Behind the two counts.
const SENT_VALUE: usize = 0x10;

type Message = unsafe extern "C-unwind" fn(*const usize, *const Sent, *mut c_void, *mut c_void);
type Done = unsafe extern "C-unwind" fn(*const usize, *const c_void, *mut c_void, *mut c_void);

static OWN_BUILD: Table = table(build as Build as *const c_void);
static MESSAGE: Table = table(message as Message as *const c_void);
static DONE_CLICK: Table = table(done as Done as *const c_void);
static CLOSE: Table = table(closed as Close as *const c_void);

static PARTS: OnceLock<Parts> = OnceLock::new();
static GUARD: HookGuard = HookGuard::new("plugin settings window");
static ON: AtomicBool = AtomicBool::new(false);
/// Of the window in which it was opened last.
static LAYER: Mutex<Option<Entity>> = Mutex::new(None);

pub fn targets() -> Vec<Target> {
    let target = |id, size, hash| Target {
        id,
        feature: FEATURE,
        required: true,
        strategies: vec![Strategy::Fingerprint],
        expected: Fingerprint { size, hash },
        tolerance: Tolerance::SameLayout,
        detour: None,
    };
    vec![
        target("dialog_tree", 0x158, 0x8f8d_7b35_0652_bee5),
        target("dialog_mount", 0x523, 0xa767_8433_bace_8354),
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
                tree: function(image, resolved, "dialog_tree")?,
                mount: function(image, resolved, "dialog_mount")?,
            })
        })()
    };
    if let Some(parts) = parts {
        let _ = PARTS.set(parts);
    }
}

/// To be called once this feature is in and the editor is on.
pub fn turn_on() {
    let on = PARTS.get().is_some() && super::is_on();
    ON.store(on, Ordering::Relaxed);
}

pub fn is_on() -> bool {
    ON.load(Ordering::Relaxed)
}

/// Opens it over this window. What it shows is up to [`page::dialog_content`].
///
/// # Safety
/// As [`super::open`].
pub unsafe fn open(window: *mut c_void, app: *mut c_void) {
    let Some(parts) = MODAL.get().filter(|_| is_on()) else {
        return;
    };
    // SAFETY: as in `super::open`.
    unsafe {
        let mut layer = MaybeUninit::<Entity>::zeroed();
        (parts.layer)(layer.as_mut_ptr(), window, app);
        let layer = layer.assume_init();
        if layer.id[0] == 0 {
            tracing::warn!("this window has no room for the settings of a plugin");
            return;
        }
        *LAYER.lock().unwrap_or_else(|e| e.into_inner()) = Some(layer);
        value::leave();
        form::collect(app);
        GUARD.run(form::save_now);
        form::fill(layer, window, app);
        let builder = Builder {
            kind: 0,
            handler: handler(0, &OWN_BUILD),
        };
        (parts.open)(&layer, &Text::new(KEY), &mut options(), &builder, app);
    }
}

/// What is in the window, from the top. All is made before Phoenix's functions are called, as in [`Content`].
enum Piece {
    /// With the id of the element that they become.
    Blocks(&'static str, Vec<Block>),
    /// As `Blocks`, for a card whose pictures lie over it.
    Card(&'static str, Block, [Option<&'static str>; 2]),
    Inputs(Vec<Input>),
}

/// Parts of a page can't be next to text fields in one element, so each group of them gets its own.
fn pieces(content: Content) -> Vec<Piece> {
    let mut pieces = Vec::new();
    for section in content.sections {
        let mut open = false;
        for block in section {
            match (block, pieces.last_mut()) {
                (Block::Inputs(inputs), _) => {
                    pieces.push(Piece::Inputs(inputs));
                    open = false;
                }
                (Block::Card(card), _) if card.pictures.iter().any(Option::is_some) => {
                    let id = keep(&format!("{KEY}-{}", pieces.len()));
                    let pictures = card.pictures;
                    pieces.push(Piece::Card(id, Block::Card(card), pictures));
                    open = false;
                }
                (block, Some(Piece::Blocks(_, blocks))) if open => blocks.push(block),
                (block, _) => {
                    let id = keep(&format!("{KEY}-{}", pieces.len()));
                    pieces.push(Piece::Blocks(id, vec![block]));
                    open = true;
                }
            }
        }
    }
    pieces
}

impl Parts {
    /// All that is in the window, as one element.
    ///
    /// # Safety
    /// As [`build`].
    unsafe fn body(
        &self,
        pieces: &[Piece],
        window: *mut c_void,
        app: *mut c_void,
    ) -> Option<Element> {
        // SAFETY: the caller's promise.
        unsafe {
            let Some(mut column) = form::Column::new() else {
                let blocks: Vec<&[Block]> = pieces
                    .iter()
                    .filter_map(|piece| match piece {
                        Piece::Blocks(_, blocks) => Some(&blocks[..]),
                        Piece::Card(_, card, _) => Some(std::slice::from_ref(card)),
                        Piece::Inputs(_) => None,
                    })
                    .collect();
                return self.mounted(KEY, &blocks, window, app);
            };
            for piece in pieces {
                match piece {
                    Piece::Inputs(inputs) => column.add_inputs(inputs),
                    Piece::Card(id, card, pictures) => {
                        let card = std::slice::from_ref(card);
                        if let Some(element) = self.mounted(id, &[card], window, app) {
                            column.add_card(element, pictures);
                        }
                    }
                    Piece::Blocks(id, blocks) => {
                        if let Some(element) = self.mounted(id, &[blocks], window, app) {
                            column.add(element);
                        }
                    }
                }
            }
            Some(column.element())
        }
    }

    /// # Safety
    /// As [`build`].
    unsafe fn mounted(
        &self,
        id: &'static str,
        sections: &[&[Block]],
        window: *mut c_void,
        app: *mut c_void,
    ) -> Option<Element> {
        // SAFETY: the same calls as Phoenix's own. Each takes over what the one before it wrote.
        unsafe {
            let node = page::draw(sections, app)?;
            let mut tree = Tree::empty();
            (self.tree)(&mut tree, node);
            let id = ElementId {
                kind: ElementId::NAME,
                name: Text::new(id),
                rest: 0,
            };
            let Handler { shared, table } = handler(0, &MESSAGE);
            let mut element = Element::empty();
            (self.mount)(&mut element, &mut tree, &id, shared, table, window, app);
            Some(element)
        }
    }
}

/// Builds the modal for one drawing.
///
/// # Safety
/// Only Phoenix calls this, on its UI thread, with a place for the element.
unsafe extern "C-unwind" fn build(
    out: *mut Element,
    number: *const usize,
    window: *mut c_void,
    app: *mut c_void,
) -> *mut Element {
    if value::is_in_dialog() {
        // SAFETY: the caller's own arguments.
        return unsafe { value::build(out, number, window, app) };
    }
    // SAFETY: the caller's app, and nothing of Phoenix's is in use.
    unsafe { form::collect(app) };
    let known = GUARD
        .run(|| {
            let (title, about, mut content) = page::dialog_content()?;
            for block in content.sections.iter_mut().flatten() {
                if let Block::Inputs(inputs) = block {
                    form::judge(inputs);
                }
            }
            Some((title, about, pieces(content)))
        })
        .flatten();
    let (title, about) = match &known {
        Some((title, about, _)) => (*title, *about),
        None => (page::TITLE, "This plugin is not there any more."),
    };
    // `open` needs them too.
    let (Some(modals), Some(parts)) = (MODAL.get(), PARTS.get()) else {
        std::process::abort();
    };
    // SAFETY: the same calls as Phoenix's own. Each fills its place and takes over what the one before it wrote,
    // and the numbers are where Phoenix writes them itself.
    unsafe {
        let mut plain = Modal::empty();
        (modals.modal)(&mut plain, &Text::new(title));
        plain.set(ON_CLOSE, handler(0, &CLOSE));
        let mut titled = Modal::empty();
        (modals.subtitle)(&mut titled, &mut plain, &RawString::of(about));
        if let Some((.., pieces)) = &known
            && let Some(element) = parts.body(pieces, window, app)
        {
            // Phoenix frees the list with the modal.
            let size = size_of::<Element>();
            let list = allocate(size, ELEMENT_ALIGN).cast::<u8>();
            list.copy_from_nonoverlapping((&raw const element).cast(), size);
            titled.set(BODY, [1, list.addr(), 1]);
        }
        let mut button = Button::empty();
        (modals.button)(&mut button, DONE.as_ptr(), DONE.len(), &Text::new("Done"));
        button.set(ON_CLICK, handler(0, &DONE_CLICK));
        button.set(LOOK, 0_u8);
        let mut modal = Modal::empty();
        (modals.add_button)(&mut modal, &mut titled, &mut button);
        (modals.modal_node)(out, &mut modal, &HERE)
    }
}

/// # Safety
/// Only Phoenix calls this, for a click in what [`page::draw`] made.
unsafe extern "C-unwind" fn message(
    _: *const usize,
    sent: *const Sent,
    window: *mut c_void,
    app: *mut c_void,
) {
    // SAFETY: the caller's promise. All of our elements send one byte.
    let number = unsafe { (*sent).shared.add(SENT_VALUE).read() };
    // SAFETY: Phoenix's app, on its thread.
    unsafe { form::collect(app) };
    let next = GUARD.run(|| {
        form::save_now();
        page::dialog_click(number)
    });
    let layer = *LAYER.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: as above, with the window of the click. The page has the same switches, so it is drawn again too.
    unsafe {
        match (next.flatten(), layer) {
            (Some(Next::Fields), Some(layer)) => form::fill(layer, window, app),
            (Some(Next::Value(place)), _) => value::open(window, app, place, true),
            _ => {}
        }
        quick::redraw(app);
    }
}

/// # Safety
/// Only Phoenix calls this, for a click on the button "Done".
unsafe extern "C-unwind" fn done(
    _: *const usize,
    _: *const c_void,
    _: *mut c_void,
    app: *mut c_void,
) {
    // SAFETY: passed on.
    unsafe { close(app) };
}

/// # Safety
/// Only Phoenix calls this, for a click on the modal's own cross.
unsafe extern "C-unwind" fn closed(_: *const usize, _: *mut c_void, app: *mut c_void) {
    // SAFETY: passed on.
    unsafe { close(app) };
}

/// # Safety
/// Only on Phoenix's UI thread, with its app.
unsafe fn close(app: *mut c_void) {
    // SAFETY: passed on.
    unsafe { form::collect(app) };
    GUARD.run(form::save_now);
    let layer = *LAYER.lock().unwrap_or_else(|e| e.into_inner());
    if let (Some(parts), Some(layer)) = (MODAL.get(), layer) {
        // SAFETY: the caller's promise. A window that is gone is no problem for a weak handle.
        unsafe { (parts.close)(&layer, KEY.as_ptr(), KEY.len(), app) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_id_is_laid_out_as_phoenix_reads_it() {
        assert_eq!(std::mem::offset_of!(ElementId, name), 8);
        // One byte says the kind.
        assert_eq!(ElementId::NAME.to_le_bytes()[0], 2);
        assert_eq!(size_of::<Element>(), 0x20);
        assert_eq!(size_of::<Sent>(), 0x10);
    }
}
