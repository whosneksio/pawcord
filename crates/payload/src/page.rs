//! The pawcord pages in Phoenix's settings.
//!
//! Phoenix has a page about itself, number 16, that most accounts are not shown. Four hooks make it ours:
//! [`allowed`] shows its row, [`name`] gives the row our name, [`render`] draws the content, and
//! [`message`] gets the clicks. Opening the page and scrolling stay Phoenix's own work. What is on it
//! depends on the tab, see [`crate::tabs`]. The tabs have rows of their own from [`crate::sidebar`], next to
//! that of Phoenix's part if the account has the page anyway. Without them, the page starts with a button for
//! each tab, and has Phoenix's part at its end.
//!
//! The content is built with the functions that Phoenix's own page uses, each called as there. The compiler
//! made several copies of most of them, so they are found through the places in [`render`] that call them.
//! The offsets are those of Phoenix 2.0.102170; fingerprints and shapes keep this away from other code.
//!
//! Phoenix's functions must not be called inside a [`HookGuard`]: it can't catch a panic of theirs.

use std::ffi::c_void;
use std::mem::MaybeUninit;
use std::path::{Path, PathBuf};
use std::ptr::{NonNull, null_mut};
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use pawcord_hooks::{Detour, HookGuard, Resolved, Strategy, Target};
use pawcord_plugin_api::Value;
use pawcord_plugin_api::page::{Action, STATE_FILE};
use pawcord_scanner::{Fingerprint, PeImage, Rva, Scanner, Tolerance};
use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};

use crate::editor::{dialog, form, value};
use crate::switches::{Editable, FRESH, Known, Switches};
use crate::tabs::{
    Act, Block, Button, COLUMNS, Card, Content, End, FIRST, PICTURES, Report, Row, Subject, Tab,
    Tone, View, head, input_texts,
};
use crate::{knobs, native, sidebar};

pub const FEATURE: &str = "pawcord page in the settings";
pub const PAGE: u8 = 16;
pub const TITLE: &str = "pawcord";

/// An element. Phoenix's functions take it over, change it and hand it back.
type Node = *mut c_void;

/// Phoenix's `SharedString`. This kind points to a text that lasts as long as the process.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Text {
    kind: usize,
    pub start: *const u8,
    pub len: usize,
}

impl Text {
    const STATIC: usize = 0x18;
    const SHARED: u8 = 0x19;
    /// In an `Option`.
    const NONE: Self = Self {
        kind: 0xff,
        start: std::ptr::null(),
        len: 0,
    };

    pub const fn new(text: &'static str) -> Self {
        Self {
            kind: Self::STATIC,
            start: text.as_ptr(),
            len: text.len(),
        }
    }

    /// How much memory [`Self::shared`] needs for a text of this length: two counts and the text.
    pub fn shared_size(len: usize) -> usize {
        (2 * size_of::<usize>() + len).next_multiple_of(align_of::<usize>())
    }

    /// One that Phoenix counts the uses of, and frees after the last.
    ///
    /// # Safety
    /// `place` must be new memory of Phoenix's allocator, aligned for `usize`, with [`Self::shared_size`] bytes.
    pub unsafe fn shared(text: &str, place: *mut u8) -> Self {
        // SAFETY: the caller's promise.
        unsafe {
            place.cast::<[usize; 2]>().write([1, 1]);
            let start = place.add(size_of::<[usize; 2]>());
            start.copy_from_nonoverlapping(text.as_ptr(), text.len());
        }
        Self {
            kind: Self::SHARED.into(),
            start: place,
            len: text.len(),
        }
    }

    /// Whether it has a count that a drop would have to lower. The kind is one byte.
    pub fn is_shared(&self) -> bool {
        self.kind as u8 == Self::SHARED
    }

    /// What it says. A short text stands in here itself, right after the kind, which is then its length.
    ///
    /// # Safety
    /// It must be one that Phoenix has made and not dropped yet.
    pub unsafe fn read(&self) -> String {
        let kind = self.kind as u8;
        let (start, len) = if usize::from(kind) < Self::STATIC {
            let start = (&raw const *self).cast::<u8>().wrapping_add(1);
            (start, usize::from(kind))
        } else if self.is_shared() {
            let counts = size_of::<[usize; 2]>();
            (self.start.wrapping_add(counts), self.len)
        } else {
            (self.start, self.len)
        };
        // SAFETY: the caller's promise.
        let bytes = unsafe { std::slice::from_raw_parts(start, len) };
        String::from_utf8_lossy(bytes).into_owned()
    }

    /// Counts one use less, as a drop would. Whether that was the last, so that its memory has to be freed.
    ///
    /// # Safety
    /// As [`Self::read`], and nobody may use it afterwards.
    pub unsafe fn give_back(&self) -> bool {
        if !self.is_shared() {
            return false;
        }
        let counts = self.start.cast_mut().cast::<usize>();
        // SAFETY: the caller's promise. A shared text starts with its two counts.
        unsafe {
            AtomicUsize::from_ptr(counts).fetch_sub(1, Ordering::AcqRel) == 1
                && AtomicUsize::from_ptr(counts.add(1)).fetch_sub(1, Ordering::AcqRel) == 1
        }
    }
}

/// What a switch row has besides its name.
#[repr(C)]
struct Extras {
    spoken_name: Text,
    note: Text,
    unused: usize,
    note_node: Node,
    badge: [usize; 2],
    icon: u16,
}

const _: () = assert!(size_of::<Text>() == 0x18 && std::mem::offset_of!(Extras, icon) == 0x50);

/// Phoenix's `Rc` of a click's message: two counts and the value.
#[repr(C)]
struct Message {
    strong: usize,
    weak: usize,
    value: u8,
}

/// The first fields of what the page's handler gets.
#[repr(C)]
struct Click {
    window: *mut c_void,
    app: *mut c_void,
    /// Its first two numbers say which view it is.
    page: *const [u32; 2],
    entity: *const c_void,
    message: u8,
}

/// The first fields of what a view gets when it is drawn.
#[repr(C)]
struct Context {
    app: *mut c_void,
    /// Which view it is.
    view: [u32; 2],
}

/// Phoenix's button, which it takes over.
#[repr(C, align(16))]
struct RawButton([u8; 0x260]);

/// In it: 0 for one that stands out, 1 for a quiet one, 8 for an icon without a background.
const BUTTON_LOOK: usize = 0x25d;
const ICON_ONLY: u8 = 8;
/// In it: the number of the icon before the text, or 0xffff.
const BUTTON_ICON: usize = 0x23a;

/// Phoenix's picture from a link, which it loads by itself. All that is not named here is 0, as Phoenix's own function
/// for a picture from a link leaves it.
#[repr(C)]
struct RawPicture {
    /// Among others the list of the same picture in other sizes, which is empty.
    unused: [u64; 7],
    /// Two texts that are not there.
    texts: [[u8; 0x18]; 2],
    link: Text,
    /// 2 for none.
    placeholder: [u8; 8],
    /// Not used by one that fills its place.
    size: [f32; 2],
    round: f32,
    /// By their places: how it fits (0x97), 0 to cover all and 1 to be seen whole; 2 for nothing (0x98); whether it
    /// fills the element around it (0x9d).
    flags: [u8; 0x14],
}

const _: () = {
    assert!(size_of::<RawPicture>() == 0xa8);
    assert!(std::mem::offset_of!(RawPicture, link) == 0x68);
    assert!(std::mem::offset_of!(RawPicture, size) == 0x88);
    assert!(std::mem::offset_of!(RawPicture, flags) == 0x94);
};

impl RawPicture {
    /// Over all of the element around it, cut off where it is too long or too high.
    fn covering(link: &'static str, round: f32) -> Self {
        let mut none = [0; 0x18];
        none[0] = 0xff;
        let mut placeholder = [0; 8];
        placeholder[4] = 2;
        let mut flags = [0; 0x14];
        flags[0x98 - 0x94] = 2;
        flags[0x9d - 0x94] = 1;
        Self {
            unused: [0; 7],
            texts: [none; 2],
            link: Text::new(link),
            placeholder,
            size: [0.0; 2],
            round,
            flags,
        }
    }
}

/// Phoenix's text styles, for [`Parts::note`].
const SMALL: u16 = 0x0f;
const HEADING: u16 = 8;

/// The colour of a note that is its value, as 0xRRGGBBAA.
const OWN_COLOUR: u32 = 10;

/// Where an element's style has what [`Parts::style`] changes. `ui_flex`, `ui_column` and `ui_gap` write to places
/// between and behind these, so an update that moves them is noticed.
pub mod style {
    /// Two lengths, between lines and between columns.
    pub const GAP: usize = 0x1b8;
    /// Four lengths: top, right, bottom and left.
    pub const PADDING: usize = 0x198;
    /// What happens to what is larger than the element, across and down.
    pub const OVERFLOW: usize = 0x270;
    pub const HIDDEN: u8 = 2;
    pub const DISPLAY: usize = 0x277;
    pub const FLEX: u8 = 1;
    pub const DIRECTION: usize = 0x278;
    pub const LINE: u8 = 0;
    pub const COLUMN: u8 = 1;
    /// Four pairs of a kind, where 0 is pixels, and a number.
    pub const CORNERS: usize = 0x130;
    /// A kind, where 0 is one plain colour, and that colour: hue, saturation, lightness and opacity.
    pub const BACKGROUND: usize = 0x150;
    pub const TOP: usize = 0x1c8;
    pub const RIGHT: usize = 0x1d0;
    pub const LEFT: usize = 0x1e0;
    pub const WIDTH: usize = 0x1e8;
    pub const HEIGHT: usize = 0x1f0;
    pub const LEAST_WIDTH: usize = 0x1f8;
    /// Where the things in a line stand, across it.
    pub const ALIGN: usize = 0x279;
    pub const CENTRE: u8 = 4;
    /// 1 for an element that takes no room and lies over what is around it.
    pub const POSITION: usize = 0x275;
}

/// A length in a style: its kind and a number.
#[derive(Clone, Copy)]
enum Length {
    Pixels(f32),
    /// Of the element around it.
    Part(f32),
}

impl Length {
    fn raw(self) -> [u32; 2] {
        match self {
            Self::Pixels(pixels) => [0, pixels.to_bits()],
            Self::Part(part) => [2, part.to_bits()],
        }
    }
}

/// Hue, saturation, lightness and opacity, each from 0 to 1, of 0xRRGGBB.
fn hsla(colour: u32) -> [f32; 4] {
    let [_, red, green, blue] = colour.to_be_bytes().map(|part| f32::from(part) / 255.0);
    let (most, least) = (red.max(green).max(blue), red.min(green).min(blue));
    let (sum, range) = (most + least, most - least);
    if range == 0.0 {
        return [0.0, 0.0, most, 1.0];
    }
    let sixths = if most == red {
        ((green - blue) / range).rem_euclid(6.0)
    } else if most == green {
        (blue - red) / range + 2.0
    } else {
        (red - green) / range + 4.0
    };
    let saturation = range / (1.0 - (sum - 1.0).abs());
    [sixths / 6.0, saturation, sum / 2.0, 1.0]
}

const BANNER: u32 = 0x4f46c8;
/// The side of the square in place of the picture of an activity.
pub const PICTURE: u8 = 56;
/// Between the edge of the card and what is in it. The picture is in its corner.
pub const CARD_EDGE: u8 = 12;
const BANNER_HEIGHT: f32 = 120.0;
/// Tracks across the banner: from the right, from the top, size and colour. They get closer.
const PAWS: [(f32, f32, f32, u32); 4] = [
    (222.0, 66.0, 0.8, 0x5a51d0),
    (164.0, 20.0, 0.95, 0x6259d6),
    (100.0, 60.0, 1.1, 0x6c64de),
    (30.0, 18.0, 1.3, 0x7a72e8),
];
/// The boxes of a paw: left, top, width, height and how round.
const PAW: [[f32; 5]; 5] = [
    [8.0, 17.0, 27.0, 20.0, 10.0],
    [0.0, 10.0, 9.0, 13.0, 4.5],
    [10.0, 0.0, 10.0, 14.0, 5.0],
    [23.0, 0.0, 10.0, 14.0, 5.0],
    [34.0, 10.0, 9.0, 13.0, 4.5],
];
const PAW_SIZE: [f32; 2] = [43.0, 37.0];

type Allowed = unsafe extern "C-unwind" fn(u8, u64) -> bool;
type Name = unsafe extern "C-unwind" fn(*mut Text, u8) -> *mut Text;
type Render = unsafe extern "C-unwind" fn(*const c_void, *const Context) -> Node;
type Handler = unsafe extern "C-unwind" fn(u8, *const Click) -> usize;

static ALLOWED: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static NAME: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static RENDER: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static MESSAGE: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static GUARD: HookGuard = HookGuard::new("pawcord page");

/// Whether Phoenix would show the account its own page.
static THEIRS: AtomicBool = AtomicBool::new(false);
static PARTS: OnceLock<Parts> = OnceLock::new();
static SHOWN: OnceLock<Mutex<Shown>> = OnceLock::new();
/// The view of the page, once it was drawn.
static PAGE_VIEW: AtomicU64 = AtomicU64::new(0);
static OPEN: Mutex<View> = Mutex::new(View::START);
/// What the window over the page shows, see [`crate::editor::dialog`].
static DIALOG: Mutex<View> = Mutex::new(View::START);

/// What the page was drawn from.
struct Shown {
    folder: PathBuf,
    switches: Switches,
    /// What each message of the last drawing stands for.
    acts: Vec<Act>,
    /// The same for the window over the page.
    dialog_acts: Vec<Act>,
}

impl Shown {
    fn known(&mut self) -> Known {
        let mut known = self.switches.known();
        known.quick = crate::quick::shown();
        known
    }
}

/// Where a click was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    Page,
    Dialog,
}

/// What Phoenix's functions have to open after a click.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Next {
    Nothing,
    CssEditor,
    Dialog,
    /// New texts for the text fields in the window over the page.
    Fields,
    /// The editor for one setting.
    Value(knobs::Place),
}

/// Phoenix's functions for elements.
struct Parts {
    node: unsafe extern "C-unwind" fn() -> Node,
    flex: unsafe extern "C-unwind" fn(Node) -> Node,
    column: unsafe extern "C-unwind" fn(Node) -> Node,
    gap: unsafe extern "C-unwind" fn(Node, f32) -> Node,
    /// Pixels at the size that the user has set for the app.
    pixels: unsafe extern "C-unwind" fn(u8) -> f32,
    add: unsafe extern "C-unwind" fn(Node, Node) -> Node,
    /// The current theme, as an address and what kind of pointer that is.
    theme: unsafe extern "C-unwind" fn(*mut c_void) -> *const ThemeRef,
    title: unsafe extern "C-unwind" fn(*const Text, *const u8) -> Node,
    text: unsafe extern "C-unwind" fn(*const Text, *const u8) -> Node,
    /// Text style, colour, a value for the colour [`OWN_COLOUR`], the text and the theme's colours.
    note: unsafe extern "C-unwind" fn(u16, u32, u32, *const Text, *const u8) -> Node,
    /// Its id, the text before it, more about it, whether it is on, and what a click sends.
    switch: unsafe extern "C-unwind" fn(
        *const Text,
        *const Text,
        *const Extras,
        u8,
        u8,
        *mut Message,
        *const c_void,
        *const u8,
    ) -> Node,
    row: unsafe extern "C-unwind" fn(*const u8, usize, Node) -> Node,
    /// The place for the button, its id and its text.
    button: unsafe extern "C-unwind" fn(*mut RawButton, *const u8, usize, *const Text),
    /// The place for the same button with this message.
    button_message: unsafe extern "C-unwind" fn(*mut RawButton, *mut RawButton, u8),
    button_node: unsafe extern "C-unwind" fn(*mut RawButton, *const u8) -> Node,
    /// Title, description, what is at the end, and the theme's colours.
    button_row: unsafe extern "C-unwind" fn(*const Text, *const Text, Node, *const u8) -> Node,
    /// Takes a `Vec` of rows: capacity, address and length.
    group: unsafe extern "C-unwind" fn(*const [usize; 3]) -> Node,
    /// The style of the element at this place, to be changed. May put another element there. Without it,
    /// the page has no banner and no grid.
    style: Option<unsafe extern "C-unwind" fn(*mut Node) -> *mut u8>,
    /// Puts a picture into an element, and takes both over. Without it, the banner has its paws.
    picture: Option<unsafe extern "C-unwind" fn(Node, *mut RawPicture) -> Node>,
    allocate: unsafe extern "C-unwind" fn(usize, usize) -> *mut c_void,
    redraw: unsafe extern "C-unwind" fn(*mut c_void, u32, u32),
    /// What Phoenix's `dyn Any` knows about a [`Message`].
    message_type: *const c_void,
}

// SAFETY: addresses of code and constants of the program, which stay as they are.
unsafe impl Send for Parts {}
// SAFETY: as above.
unsafe impl Sync for Parts {}

#[repr(C)]
struct ThemeRef {
    other: [usize; 2],
    kind: usize,
    address: *const u8,
}

const RENDER_PRINT: Fingerprint = Fingerprint {
    size: 0xcd0,
    hash: 0x2f66_d8fe_a81f_7bf6,
};

/// Where in the function that gives a button its message the type of the message is loaded.
const MESSAGE_TYPE_AT: u32 = 0x91;

/// Where `ui_gap` calls the function for the style of an element, and what that is. It has a copy and no caller
/// that is there once, so it can't be a [`Target`].
const STYLE_CALL_AT: u32 = 0x24;
const STYLE_PRINT: Fingerprint = Fingerprint {
    size: 0x7d,
    hash: 0x9ad0_46c3_0cfe_fee6,
};

pub fn find_style(image: &PeImage, gap: Rva) -> Option<Rva> {
    let scanner = Scanner::new(image);
    let at = scanner.call_target(Rva(gap.0 + STYLE_CALL_AT)).ok()?;
    let function = image.function_containing(at)?;
    (function.start == at && scanner.fingerprint(function) == Ok(STYLE_PRINT)).then_some(at)
}

pub fn targets() -> Vec<Target> {
    let target = |id, strategy, size, hash, detour| Target {
        id,
        feature: FEATURE,
        required: true,
        strategies: vec![strategy],
        expected: Fingerprint { size, hash },
        tolerance: match id {
            // We read from one of its instructions, at MESSAGE_TYPE_AT.
            "ui_button_message" => Tolerance::Exact,
            // It only gets the app, which we know nothing about.
            "app_redraw" => Tolerance::SameArguments,
            _ => Tolerance::SameLayout,
        },
        detour,
    };
    let detour = |replacement: *mut c_void, original| {
        NonNull::new(replacement).map(|replacement| Detour {
            replacement,
            original,
        })
    };
    let called = |id, at, size, hash| {
        let caller = RENDER_PRINT;
        target(id, Strategy::CalledBy { caller, at }, size, hash, None)
    };
    let found = |id, size, hash| target(id, Strategy::Fingerprint, size, hash, None);
    vec![
        target(
            "settings_page_allowed",
            Strategy::CalledBy {
                caller: Fingerprint {
                    size: 0x258,
                    hash: 0x95c1_f4e1_0473_2702,
                },
                at: 0x172,
            },
            0xcb,
            0xa263_627b_42c5_3420,
            detour(allowed as Allowed as *mut c_void, &ALLOWED),
        ),
        target(
            "settings_page_name",
            Strategy::Fingerprint,
            0x830,
            0x7dd2_91a5_98a8_bc61,
            detour(name as Name as *mut c_void, &NAME),
        ),
        target(
            "phoenix_page_render",
            Strategy::Fingerprint,
            RENDER_PRINT.size,
            RENDER_PRINT.hash,
            detour(render as Render as *mut c_void, &RENDER),
        ),
        target(
            "phoenix_page_message",
            Strategy::FingerprintWithText {
                at: 0xe7,
                text: "discord_desktop_user_settings_view::phoenix::PhoenixPage",
            },
            0x166,
            0x924d_7315_c431_b7fd,
            detour(message as Handler as *mut c_void, &MESSAGE),
        ),
        called("ui_node", 0x5e, 0x114, 0x5fa7_5360_265e_ca21),
        called("ui_theme", 0x8e, 0x16f, 0x8a0d_efbf_38b4_33a2),
        called("ui_button", 0x178, 0x163, 0x21df_a658_d5be_a750),
        called("ui_button_message", 0x1ac, 0xcd, 0x3f45_b732_72dc_e71e),
        called("ui_flex", 0x476, 0x33, 0x08c3_bb1c_d26b_8d83),
        called("ui_column", 0x48d, 0x33, 0xc877_bd8a_71be_c4ae),
        called("ui_pixels", 0x4a6, 0x23, 0xd043_5ccf_6b5d_2b9a),
        called("ui_gap", 0x4b9, 0x4e, 0xd712_5f3f_5f76_99a1),
        called("ui_title", 0x5d3, 0x8b, 0x4777_a6cc_1679_c503),
        called("ui_add", 0x5e6, 0x6b, 0xf307_03e1_647c_aedd),
        called("ui_text", 0x6b9, 0x60, 0x3249_6290_e1e7_0d2c),
        called("ui_row", 0x8b6, 0xf3, 0xd4cc_d20c_5d5b_770a),
        called("ui_group", 0xc5b, 0xc1, 0xc7ff_eeaa_9c08_4532),
        found("ui_note", 0xb7, 0x628a_1eb4_ba6c_e4aa),
        found("ui_button_node", 0x5903, 0x450a_d2fb_decf_d984),
        found("ui_button_row", 0x170, 0x6ecb_58f9_ee2a_e58d),
        found("ui_switch", 0x1219, 0x3036_1e18_489c_7446),
        found("app_redraw", 0x629, 0x6532_491b_58ca_8b97),
        // Only for the user's own banner. We know the places in what it gets.
        Target {
            required: false,
            tolerance: Tolerance::Exact,
            ..found("ui_picture", 0x100, 0x68bc_0361_99b0_6646)
        },
        allocate_target("allocate", FEATURE),
    ]
}

/// The function that gives memory which Phoenix can free, for any feature that needs it.
pub fn allocate_target(id: &'static str, feature: &'static str) -> Target {
    Target {
        id,
        feature,
        required: true,
        strategies: vec![Strategy::CalledBy {
            caller: Fingerprint {
                size: 0x128,
                hash: 0xe14e_a424_76a8_06ac,
            },
            at: 0x6c,
        }],
        expected: Fingerprint {
            size: 0x5d,
            hash: 0x7208_01b6_7e52_d57d,
        },
        tolerance: Tolerance::SameLayout,
        detour: None,
    }
}

/// To be called before the hooks go in. If something is missing, they don't, and this has no effect.
///
/// # Safety
/// `resolved` must come from a plan with [`targets`] and from this image, which is the running program.
pub unsafe fn prepare(image: &PeImage, resolved: &Resolved, folder: &Path) {
    // SAFETY: passed on.
    if let Some(parts) = unsafe { Parts::find(image, resolved) } {
        let _ = SHOWN.set(Mutex::new(Shown {
            folder: folder.to_owned(),
            switches: Switches::new(folder),
            acts: Vec::new(),
            dialog_acts: Vec::new(),
        }));
        let _ = PARTS.set(parts);
    }
}

/// The address that a `lea` with seven bytes loads.
pub fn loaded_address(image: &PeImage, load: Rva) -> Option<Rva> {
    let distance: i32 = image.read(Rva(load.0 + 3))?;
    Some(Rva((load.0 + 7).wrapping_add_signed(distance)))
}

impl Parts {
    /// # Safety
    /// As [`prepare`].
    unsafe fn find(image: &PeImage, resolved: &Resolved) -> Option<Self> {
        /// # Safety
        /// `F` must be the type of a pointer to the function that is there.
        unsafe fn function<F: Copy>(image: &PeImage, at: Rva) -> F {
            const { assert!(size_of::<F>() == size_of::<*const u8>()) };
            let address = image.address(at);
            // SAFETY: the caller's promise, and both are the size of a pointer.
            unsafe { std::mem::transmute_copy(&address) }
        }
        let at = |id| resolved.get(id).copied();
        let load = Rva(at("ui_button_message")?.0 + MESSAGE_TYPE_AT);
        let message_type = loaded_address(image, load)?;
        let style = find_style(image, at("ui_gap")?);
        if style.is_none() {
            tracing::warn!("no way to an element's style: the page has no banner and no grid");
        }
        // SAFETY: each has the fingerprint of the function that its type here was read from.
        unsafe {
            Some(Self {
                node: function(image, at("ui_node")?),
                flex: function(image, at("ui_flex")?),
                column: function(image, at("ui_column")?),
                gap: function(image, at("ui_gap")?),
                pixels: function(image, at("ui_pixels")?),
                add: function(image, at("ui_add")?),
                theme: function(image, at("ui_theme")?),
                title: function(image, at("ui_title")?),
                text: function(image, at("ui_text")?),
                note: function(image, at("ui_note")?),
                switch: function(image, at("ui_switch")?),
                row: function(image, at("ui_row")?),
                button: function(image, at("ui_button")?),
                button_message: function(image, at("ui_button_message")?),
                button_node: function(image, at("ui_button_node")?),
                button_row: function(image, at("ui_button_row")?),
                group: function(image, at("ui_group")?),
                style: style.map(|at| function(image, at)),
                picture: at("ui_picture").map(|at| function(image, at)),
                allocate: function(image, at("allocate")?),
                redraw: function(image, at("app_redraw")?),
                message_type: image.address(message_type).cast(),
            })
        }
    }

    /// The theme's colours.
    ///
    /// # Safety
    /// `app` must be the app that is drawing.
    unsafe fn colours(&self, app: *mut c_void) -> *const u8 {
        // SAFETY: the caller's promise. The pointer is to a constant, or into one of two kinds of shared
        // boxes with their counts in front.
        unsafe {
            let theme = &*(self.theme)(app);
            theme.address.add(match theme.kind {
                0 => 0,
                2 => 0x10,
                _ => 0x70,
            })
        }
    }

    /// Does not return without memory, as Phoenix itself.
    ///
    /// # Safety
    /// Phoenix has to free it.
    unsafe fn allocate(&self, size: usize, align: usize) -> *mut c_void {
        // SAFETY: the size is never 0.
        let place = unsafe { (self.allocate)(size, align) };
        if place.is_null() {
            std::process::abort();
        }
        place
    }

    /// # Safety
    /// Only while a page is being drawn, with that page's colours.
    unsafe fn row(&self, row: &Row, colours: *const u8) -> Node {
        // SAFETY: passed on.
        unsafe {
            let (id, node) = match row {
                Row::Button {
                    name,
                    about,
                    button,
                } => {
                    let end = self.button(button, colours);
                    let (name, about) = (Text::new(name), Text::new(about));
                    (button.id, (self.button_row)(&name, &about, end, colours))
                }
                Row::Line {
                    id,
                    name,
                    about,
                    ends,
                } => {
                    let end = self.ends(ends, colours);
                    let (name, about) = (Text::new(name), Text::new(about));
                    (*id, (self.button_row)(&name, &about, end, colours))
                }
                Row::Switch {
                    id,
                    name,
                    about,
                    on,
                    message,
                } => (*id, self.switch(name, Some(about), *on, *message, colours)),
            };
            (self.row)(id.as_ptr(), id.len(), node)
        }
    }

    /// A text in a style of Phoenix's and a colour of ours, 0xRRGGBB.
    ///
    /// # Safety
    /// As [`Self::row`].
    unsafe fn coloured(
        &self,
        style: u16,
        text: &'static str,
        colour: u32,
        colours: *const u8,
    ) -> Node {
        let opaque = colour << 8 | 0xff;
        // SAFETY: the text is a constant, and Phoenix has both styles on its own settings pages.
        unsafe { (self.note)(style, OWN_COLOUR, opaque, &Text::new(text), colours) }
    }

    /// Next to each other. A row puts what is at its end into another element, so it takes any.
    ///
    /// # Safety
    /// As [`Self::row`].
    unsafe fn ends(&self, ends: &[End], colours: *const u8) -> Node {
        // SAFETY: as for a line of buttons. The texts are constants.
        unsafe {
            let mut line = (self.gap)((self.flex)((self.node)()), (self.pixels)(8));
            // A button is higher than a switch.
            if let Some(style) = self.style {
                style(&mut line).add(style::ALIGN).write(style::CENTRE);
            }
            for end in ends {
                let node = match end {
                    End::Button(button) => self.button(button, colours),
                    End::Text(text) => (self.text)(&Text::new(text), colours),
                    End::Swatch(colour) => self.coloured(SMALL, "■", *colour, colours),
                    End::Switch {
                        name, on, message, ..
                    } => self.switch(name, None, *on, *message, colours),
                };
                line = (self.add)(line, node);
            }
            line
        }
    }

    /// # Safety
    /// As [`Self::row`].
    unsafe fn button(&self, button: &Button, colours: *const u8) -> Node {
        let mut plain = MaybeUninit::<RawButton>::uninit();
        let mut ready = MaybeUninit::<RawButton>::uninit();
        // SAFETY: the same calls as for the buttons of Phoenix's own page. Each takes over what the one
        // before it wrote.
        unsafe {
            let (id, label) = (button.id, Text::new(button.label));
            (self.button)(plain.as_mut_ptr(), id.as_ptr(), id.len(), &label);
            let look = plain.as_mut_ptr().cast::<u8>().add(BUTTON_LOOK);
            look.write(if button.label.is_empty() {
                ICON_ONLY
            } else {
                (!button.primary).into()
            });
            if let Some(icon) = button.icon {
                let place = plain.as_mut_ptr().cast::<u8>().add(BUTTON_ICON);
                place.cast::<u16>().write(icon);
            }
            (self.button_message)(ready.as_mut_ptr(), plain.as_mut_ptr(), button.message);
            let node = (self.button_node)(ready.as_mut_ptr(), colours);
            if button.label.is_empty() {
                // Not as wide as one with a text.
                self.sized(node, &[(style::LEAST_WIDTH, Length::Pixels(0.0))])
            } else {
                node
            }
        }
    }

    /// Without a line about it, its name is only for screen readers.
    ///
    /// # Safety
    /// As [`Self::row`].
    unsafe fn switch(
        &self,
        name: &'static str,
        about: Option<&'static str>,
        on: bool,
        message: u8,
        colours: *const u8,
    ) -> Node {
        // SAFETY: the arguments are those that Phoenix's own switches have, and all texts are constants.
        unsafe {
            let shared = self
                .allocate(size_of::<Message>(), align_of::<Message>())
                .cast::<Message>();
            shared.write(Message {
                strong: 1,
                weak: 1,
                value: message,
            });
            let shown = Text::new(if about.is_some() { name } else { "" });
            let name = Text::new(name);
            // Phoenix's switches without a note have neither of the two.
            let (note, note_node) = match about {
                Some(about) => {
                    let note = Text::new(about);
                    (note, (self.note)(SMALL, 2, 0, &note, colours))
                }
                None => (Text::NONE, null_mut()),
            };
            let extras = Extras {
                // Else it is the text before it.
                spoken_name: if about.is_some() { Text::NONE } else { name },
                note,
                unused: 0,
                note_node,
                badge: [0; 2],
                icon: 0xffff,
            };
            (self.switch)(
                &name,
                &shown,
                &extras,
                on.into(),
                0,
                shared,
                self.message_type,
                colours,
            )
        }
    }

    /// # Safety
    /// As [`Self::row`].
    unsafe fn block(&self, block: &Block, colours: *const u8) -> Node {
        // SAFETY: as above. The list is allocated as Phoenix's own, which frees it.
        unsafe {
            match block {
                Block::Title(text) => (self.title)(&Text::new(text), colours),
                Block::Text(text) => (self.text)(&Text::new(text), colours),
                Block::Note(tone, text) => self.coloured(SMALL, text, tone.colour(), colours),
                Block::Banner(title, about, picture) => {
                    self.banner(title, about, *picture, colours)
                }
                Block::Card(card) => self.card(card, colours),
                // Only in the window, which draws them itself.
                Block::Inputs(_) => (self.node)(),
                Block::Grid(buttons) => self.grid(buttons, colours),
                Block::Buttons(buttons) => {
                    let mut line = (self.gap)((self.flex)((self.node)()), (self.pixels)(8));
                    for button in buttons {
                        line = (self.add)(line, self.button(button, colours));
                    }
                    line
                }
                // An empty list would need no memory.
                Block::Rows(rows) if rows.is_empty() => (self.node)(),
                Block::Rows(rows) => {
                    let size = rows.len() * size_of::<Node>();
                    let list = self.allocate(size, align_of::<Node>()).cast::<Node>();
                    for (place, row) in rows.iter().enumerate() {
                        list.add(place).write(self.row(row, colours));
                    }
                    (self.group)(&[rows.len(), list.addr(), rows.len()])
                }
            }
        }
    }

    /// Writes these lengths into the style of an element, if that can be done.
    ///
    /// # Safety
    /// As [`Self::row`]. The places must be those of lengths, from [`style`].
    unsafe fn sized(&self, mut node: Node, lengths: &[(usize, Length)]) -> Node {
        if let Some(style) = self.style {
            // SAFETY: the caller's promise. The style is this element's alone until the next call.
            unsafe {
                let style = style(&mut node);
                for (place, length) in lengths {
                    style.add(*place).cast::<[u32; 2]>().write(length.raw());
                }
            }
        }
        node
    }

    /// Fills an element with a colour, 0xRRGGBB, and makes its corners round.
    ///
    /// # Safety
    /// As [`Self::row`].
    unsafe fn filled(&self, node: Node, colour: u32, round: f32) -> Node {
        let corners: [_; 4] =
            std::array::from_fn(|corner| (style::CORNERS + 8 * corner, Length::Pixels(round)));
        // SAFETY: as in `sized`. The background is plain numbers, so nothing has to be dropped before.
        unsafe {
            let mut node = self.sized(node, &corners);
            if let Some(style) = self.style {
                let background = style(&mut node).add(style::BACKGROUND);
                background.cast::<[u64; 9]>().write([0; 9]);
                background.add(8).cast::<[f32; 4]>().write(hsla(colour));
            }
            node
        }
    }

    /// Lies over the element around it, at these lengths.
    ///
    /// # Safety
    /// As [`Self::sized`].
    unsafe fn placed(&self, node: Node, lengths: &[(usize, Length)]) -> Node {
        // SAFETY: passed on, and the position is a byte of its own.
        unsafe {
            let mut node = self.sized(node, lengths);
            if let Some(style) = self.style {
                style(&mut node).add(style::POSITION).write(1);
            }
            node
        }
    }

    /// # Safety
    /// As [`Self::row`].
    unsafe fn banner(
        &self,
        title: &'static str,
        about: &'static str,
        picture: Option<&'static str>,
        colours: *const u8,
    ) -> Node {
        // SAFETY: as above. The lengths are where `style` says.
        unsafe {
            if self.style.is_none() {
                let node = (self.add)(self.stack(8), (self.title)(&Text::new(title), colours));
                return (self.add)(node, (self.text)(&Text::new(about), colours));
            }
            // The size that the user has set for the app.
            let zoom = (self.pixels)(1);
            let pixels = |length: f32| Length::Pixels(length * zoom);
            let size = [
                (style::WIDTH, Length::Part(1.0)),
                (style::HEIGHT, pixels(BANNER_HEIGHT)),
            ];
            let mut banner = self.filled((self.node)(), BANNER, 8.0 * zoom);
            banner = self.sized(banner, &size);
            let picture = picture.zip(self.picture);
            if let Some((link, add_picture)) = picture {
                // The banner's own colour is seen until the picture is there, or if it never is.
                let at = [
                    (style::LEFT, pixels(0.0)),
                    (style::TOP, pixels(0.0)),
                    (style::WIDTH, Length::Part(1.0)),
                    (style::HEIGHT, pixels(BANNER_HEIGHT)),
                ];
                let mut frame = self.placed((self.node)(), &at);
                if let Some(style) = self.style {
                    let overflow = style(&mut frame).add(style::OVERFLOW);
                    overflow.cast::<[u8; 2]>().write([style::HIDDEN; 2]);
                }
                let mut picture = RawPicture::covering(link, 8.0);
                banner = (self.add)(banner, add_picture(frame, &mut picture));
            }
            let paws = if picture.is_some() { &[][..] } else { &PAWS };
            for &(right, top, scale, colour) in paws {
                let at = [
                    (style::RIGHT, pixels(right)),
                    (style::TOP, pixels(top)),
                    (style::WIDTH, pixels(PAW_SIZE[0] * scale)),
                    (style::HEIGHT, pixels(PAW_SIZE[1] * scale)),
                ];
                let mut paw = self.placed((self.node)(), &at);
                for [left, top, width, height, round] in PAW {
                    let part = self.filled((self.node)(), colour, round * scale * zoom);
                    let at = [
                        (style::LEFT, pixels(left * scale)),
                        (style::TOP, pixels(top * scale)),
                        (style::WIDTH, pixels(width * scale)),
                        (style::HEIGHT, pixels(height * scale)),
                    ];
                    paw = (self.add)(paw, self.placed(part, &at));
                }
                banner = (self.add)(banner, paw);
            }
            // Last, so that they are over the paws or the picture.
            let mut texts = self.stack(4);
            texts = (self.add)(texts, self.coloured(HEADING, title, 0xffffff, colours));
            texts = (self.add)(texts, self.coloured(SMALL, about, 0xe4e2ff, colours));
            let at = [(style::LEFT, pixels(24.0)), (style::TOP, pixels(34.0))];
            (self.add)(banner, self.placed(texts, &at))
        }
    }

    /// Room around what is in an element.
    ///
    /// # Safety
    /// As [`Self::row`].
    unsafe fn padded(&self, node: Node, room: f32) -> Node {
        let sides: [_; 4] =
            std::array::from_fn(|side| (style::PADDING + 8 * side, Length::Pixels(room)));
        // SAFETY: passed on.
        unsafe { self.sized(node, &sides) }
    }

    /// # Safety
    /// As [`Self::row`].
    unsafe fn card(&self, card: &Card, colours: *const u8) -> Node {
        // SAFETY: as above. The lengths are where `style` says.
        unsafe {
            let Some(style) = self.style else {
                // The colours below are for the card's own background.
                return (self.text)(&Text::new(card.name), colours);
            };
            let zoom = (self.pixels)(1);
            let mut texts = self.stack(2);
            texts = self.sized(texts, &[(style::LEAST_WIDTH, Length::Pixels(0.0))]);
            texts = (self.add)(texts, self.coloured(SMALL, card.kind, 0xb5bac1, colours));
            texts = (self.add)(texts, self.coloured(SMALL, card.name, 0xffffff, colours));
            for line in &card.lines {
                texts = (self.add)(texts, self.coloured(SMALL, line, 0xdbdee1, colours));
            }
            if let Some(timer) = card.timer {
                let green = Tone::Good.colour();
                texts = (self.add)(texts, self.coloured(SMALL, timer, green, colours));
            }
            // The real ones are laid over it, see `form::Column::add_pictures`.
            let side = Length::Pixels((self.pixels)(PICTURE));
            // One that can be seen through must not be on a bright colour.
            let colour = if card.pictures[0].is_some() {
                0x2e3035
            } else {
                BANNER
            };
            let picture = self.filled((self.node)(), colour, 8.0 * zoom);
            let size = [
                (style::WIDTH, side),
                (style::LEAST_WIDTH, side),
                (style::HEIGHT, side),
            ];
            let picture = self.sized(picture, &size);
            let line = (self.gap)((self.flex)((self.node)()), (self.pixels)(12));
            let line = (self.add)((self.add)(line, picture), texts);

            let full = [(style::WIDTH, Length::Part(1.0))];
            let mut whole = self.filled(self.stack(8), 0x232428, 8.0 * zoom);
            whole = self.padded(self.sized(whole, &full), (self.pixels)(CARD_EDGE));
            whole = (self.add)(whole, line);
            for label in &card.buttons {
                let mut button = self.filled(self.stack(0), 0x4e5058, 4.0 * zoom);
                button = self.padded(self.sized(button, &full), 6.0 * zoom);
                style(&mut button).add(style::ALIGN).write(style::CENTRE);
                button = (self.add)(button, self.coloured(SMALL, label, 0xffffff, colours));
                whole = (self.add)(whole, button);
            }
            whole
        }
    }

    /// # Safety
    /// As [`Self::row`].
    unsafe fn grid(&self, buttons: &[Button], colours: *const u8) -> Node {
        // SAFETY: as for a line of buttons, and the lengths are where `style` says.
        unsafe {
            let mut grid = self.stack(8);
            for buttons in buttons.chunks(COLUMNS) {
                let mut line = (self.gap)((self.flex)((self.node)()), (self.pixels)(8));
                // They shrink alike to make room for the gaps. A line that is not full gets empty ones.
                let width = [
                    (style::WIDTH, Length::Part(1.0 / COLUMNS as f32)),
                    (style::LEAST_WIDTH, Length::Pixels(0.0)),
                ];
                for place in 0..COLUMNS {
                    let mut cell = self.sized((self.column)((self.flex)((self.node)())), &width);
                    if let Some(button) = buttons.get(place) {
                        let full = [(style::WIDTH, Length::Part(1.0))];
                        let button = self.sized(self.button(button, colours), &full);
                        cell = (self.add)(cell, button);
                    }
                    line = (self.add)(line, cell);
                }
                grid = (self.add)(grid, line);
            }
            grid
        }
    }

    /// An empty element whose children go one below the other.
    ///
    /// # Safety
    /// As [`Self::row`].
    unsafe fn stack(&self, gap: u8) -> Node {
        // SAFETY: as Phoenix's own page starts.
        unsafe {
            let node = (self.column)((self.flex)((self.node)()));
            (self.gap)(node, (self.pixels)(gap))
        }
    }

    /// # Safety
    /// As [`Self::row`].
    unsafe fn content<'a>(
        &self,
        sections: impl Iterator<Item = &'a [Block]>,
        colours: *const u8,
    ) -> Node {
        // SAFETY: passed on.
        unsafe {
            let mut page = self.stack(32);
            for blocks in sections {
                let mut section = self.stack(8);
                for block in blocks {
                    section = (self.add)(section, self.block(block, colours));
                }
                page = (self.add)(page, section);
            }
            page
        }
    }
}

fn view() -> MutexGuard<'static, View> {
    OPEN.lock().unwrap_or_else(|e| e.into_inner())
}

/// The tab that the page shows, or `None` for Phoenix's own page.
pub fn open_tab() -> Option<Tab> {
    view().tab
}

pub fn open(tab: Option<Tab>) {
    view().open(tab);
}

pub fn phoenix_has_its_own() -> bool {
    THEIRS.load(Ordering::Relaxed)
}

/// Memory from Phoenix's own allocator.
///
/// # Safety
/// Only when the hooks are in. The size must not be 0, and Phoenix has to free it.
pub unsafe fn allocate(size: usize, align: usize) -> *mut c_void {
    match PARTS.get() {
        // SAFETY: passed on.
        Some(parts) => unsafe { parts.allocate(size, align) },
        None => std::process::abort(),
    }
}

/// Has the page and one more view drawn again.
///
/// # Safety
/// `app` must be the app, and `other` a view of it.
pub unsafe fn redraw(app: *mut c_void, other: [u32; 2]) {
    let Some(parts) = PARTS.get() else { return };
    let page = PAGE_VIEW.load(Ordering::Relaxed);
    let halves = [page as u32, (page >> 32) as u32];
    // SAFETY: the caller's promise. A view that is gone has no window to draw it.
    unsafe {
        (parts.redraw)(app, other[0], other[1]);
        if page != 0 && halves != other {
            (parts.redraw)(app, halves[0], halves[1]);
        }
    }
}

/// `None` if the page is Phoenix's own now.
fn content() -> Option<Content> {
    let view = *view();
    let alone = !sidebar::is_on();
    let tab = if alone {
        view.tab.unwrap_or(Tab::General)
    } else {
        view.tab?
    };
    let mut shown = SHOWN.get()?.lock().unwrap_or_else(|e| e.into_inner());
    let known = shown.known();
    let nothing = Report::default();
    let report = native::REPORT.get().unwrap_or(&nothing);
    let content = Content::new(tab, &view, &known, report, alone);
    shown.acts.clone_from(&content.acts);
    Some(content)
}

fn dialog_view() -> MutexGuard<'static, View> {
    DIALOG.lock().unwrap_or_else(|e| e.into_inner())
}

/// What the window over the page shows: its title, the line below that, and the rest.
pub fn dialog_content() -> Option<(&'static str, &'static str, Content)> {
    let view = *dialog_view();
    let mut shown = SHOWN.get()?.lock().unwrap_or_else(|e| e.into_inner());
    let subject = view.plugin?;
    let known = shown.known();
    let (title, about) = head(subject, &known)?;
    let content = Content::of_plugin(subject, view.asked, &known, form::is_on());
    shown.dialog_acts.clone_from(&content.acts);
    Some((title, about, content))
}

/// The plugin in the window over the page, and what its text fields should hold.
pub fn dialog_texts() -> Option<(Subject, Vec<(&'static str, String)>)> {
    let subject = dialog_view().plugin?;
    let mut shown = SHOWN.get()?.lock().unwrap_or_else(|e| e.into_inner());
    // Not what was read before the last click.
    shown.switches.forget();
    let texts = input_texts(subject, &shown.known());
    Some((subject, texts))
}

/// Writes what was typed into the text fields to `config.toml`.
pub fn type_in(typed: &[(Subject, &'static str, String)]) {
    let Some(shown) = SHOWN.get() else { return };
    let mut shown = shown.lock().unwrap_or_else(|e| e.into_inner());
    if let Err(error) = shown.switches.type_in(typed) {
        tracing::warn!(%error, "what was typed is not saved");
    } else if typed.iter().any(|(_, key, _)| PICTURES.contains(key)) {
        // The launcher asks Discord where they are.
        draw_news(shown.folder.join(STATE_FILE));
    }
}

/// What the editor for one setting starts with. Reads files, so not on the UI thread.
pub fn editable(place: knobs::Place) -> Result<Editable, String> {
    let shown = SHOWN.get().ok_or("the page is not there")?;
    let mut shown = shown.lock().unwrap_or_else(|e| e.into_inner());
    let file = shown.switches.editable(place);
    file.map_err(|error| error.to_string())
}

/// Writes one setting to `config.toml`. As [`editable`].
pub fn store(place: knobs::Place, value: &Value) -> Result<(), String> {
    let shown = SHOWN.get().ok_or("the page is not there")?;
    let mut shown = shown.lock().unwrap_or_else(|e| e.into_inner());
    let stored = shown.switches.store(place, value);
    stored.map_err(|error| error.to_string())?;
    if PICTURES.contains(&place.key) {
        draw_news(shown.folder.join(STATE_FILE));
    }
    Ok(())
}

/// Pixels at the size that the user has set for the app. `None` if the page is not prepared.
///
/// # Safety
/// Only on Phoenix's UI thread, and outside of a [`HookGuard`].
pub unsafe fn pixels(pixels: u8) -> Option<f32> {
    // SAFETY: the caller's promise.
    Some(unsafe { (PARTS.get()?.pixels)(pixels) })
}

/// An element for some sections of [`dialog_content`]. `None` if the page is not prepared.
///
/// # Safety
/// Only while Phoenix is drawing, with its app, and outside of a [`HookGuard`]. Phoenix has to take it over.
pub unsafe fn draw(sections: &[&[Block]], app: *mut c_void) -> Option<*mut c_void> {
    let parts = PARTS.get()?;
    // SAFETY: the caller's promise.
    Some(unsafe { parts.content(sections.iter().copied(), parts.colours(app)) })
}

/// Does what a click in the window over the page is for. Says what is left to do, as [`carry_out`].
pub fn dialog_click(message: u8) -> Option<Next> {
    carry_out(Place::Dialog, message)
}

/// Shows the settings of a plugin: in a window over the page, if there is one.
fn configure(subject: Option<Subject>, view: &mut View) -> Next {
    if let Some(subject) = subject
        && dialog::is_on()
    {
        *dialog_view() = View {
            plugin: Some(subject),
            ..View::START
        };
        return Next::Dialog;
    }
    view.plugin = subject;
    Next::Nothing
}

/// Does what the click with this message is for. `None` if it isn't one of ours. Says what is left to do, for which
/// Phoenix's functions are needed.
fn carry_out(place: Place, message: u8) -> Option<Next> {
    let number = usize::from(message.checked_sub(FIRST)?);
    let mut shown = SHOWN.get()?.lock().unwrap_or_else(|e| e.into_inner());
    let (acts, mut view) = match place {
        Place::Page => (&shown.acts, view()),
        Place::Dialog => (&shown.dialog_acts, dialog_view()),
    };
    let act = *acts.get(number)?;
    let mut next = Next::Nothing;
    view.asked = matches!(
        act,
        Act::AskReset | Act::AskRestart | Act::AskDefaults | Act::AskClear
    );
    match act {
        Act::AskReset | Act::AskRestart | Act::AskDefaults | Act::AskClear => {}
        Act::Configure(subject) => next = configure(subject, &mut view),
        Act::Turn(place, turn) => {
            if let Err(error) = shown.switches.turn(place, turn) {
                tracing::warn!(%error, ?place, "not set");
            }
        }
        Act::Defaults(plugin) => {
            if let Err(error) = shown.switches.clear(plugin) {
                tracing::warn!(%error, ?plugin, "not back to the defaults");
            }
            next = Next::Fields;
        }
        Act::Edit(place) => {
            if let Err(error) = shown.switches.write_out(place) {
                tracing::warn!(%error, ?place, "not written for the user to change");
            }
            ask(Action::OpenConfig, &shown.folder);
        }
        Act::EditHere(place) => next = Next::Value(place),
        Act::EditCss => next = Next::CssEditor,
        Act::TestToast => crate::toasts::test(),
        Act::Open(tab) => view.open(Some(tab)),
        Act::Show(filter) => view.filter = filter,
        Act::Flip(switch) => {
            if let Err(error) = shown.switches.flip(switch) {
                tracing::warn!(%error, ?switch, "not switched");
            }
        }
        Act::Send(action) => {
            shown.switches.forget();
            ask(action, &shown.folder);
            if action == Action::ReloadPlugins {
                draw_news(shown.folder.join(STATE_FILE));
            }
        }
    }
    Some(next)
}

/// For a while, has the page drawn again whenever the launcher has news for it. Else it would show them only after
/// the next click.
fn draw_news(state: PathBuf) {
    const LONGEST: Duration = Duration::from_secs(20);
    // The way to the UI thread is that of Quick CSS.
    if !crate::quick::shown().live {
        return;
    }
    let written = move || {
        std::fs::metadata(&state)
            .and_then(|file| file.modified())
            .ok()
    };
    let mut last = written();
    let spawned = thread::Builder::new()
        .name("pawcord news".into())
        .spawn(move || {
            let start = Instant::now();
            while start.elapsed() < LONGEST {
                thread::sleep(Duration::from_millis(200));
                let now = written();
                if now != last {
                    last = now;
                    // Until then, a drawing may still get what was read before.
                    thread::sleep(FRESH);
                    crate::toasts::on_ui_thread(crate::quick::redraw);
                }
            }
        });
    if let Err(error) = spawned {
        tracing::warn!(%error, "the page shows what is new after the next click");
    }
}

pub fn ask(action: Action, folder: &Path) {
    if !matches!(
        action,
        Action::Restart
            | Action::ResetConfig
            | Action::ResumeNormal
            | Action::ClearMessages
            | Action::ReloadPlugins
    ) {
        // Else the launcher's window would open behind Discord's. No harm if that fails.
        // SAFETY: takes no pointers.
        let _ = unsafe { AllowSetForegroundWindow(ASFW_ANY) };
    }
    match action.request(folder) {
        Ok(()) => tracing::info!(?action, "asked the launcher"),
        Err(error) => tracing::warn!(%error, ?action, "could not ask the launcher"),
    }
}

/// # Safety
/// Only Phoenix calls this and the next three, in the place of its own functions and with their arguments.
unsafe extern "C-unwind" fn allowed(page: u8, account: u64) -> bool {
    // SAFETY: `InlineHook` stores the original, which has this signature, before the detour can run.
    let original: Allowed = unsafe { std::mem::transmute(ALLOWED.load(Ordering::Acquire)) };
    // SAFETY: the caller's own arguments.
    let theirs = unsafe { original(page, account) };
    if page != PAGE {
        return theirs;
    }
    THEIRS.store(theirs, Ordering::Relaxed);
    true
}

/// # Safety
/// As [`allowed`].
unsafe extern "C-unwind" fn name(out: *mut Text, page: u8) -> *mut Text {
    if page == PAGE {
        let title = match GUARD.run(open_tab) {
            Some(None) if sidebar::is_on() => "Phoenix",
            _ => TITLE,
        };
        // SAFETY: the caller's place for the result.
        unsafe { out.write(Text::new(title)) };
        return out;
    }
    // SAFETY: as in `allowed`.
    let original: Name = unsafe { std::mem::transmute(NAME.load(Ordering::Acquire)) };
    // SAFETY: the caller's own arguments.
    unsafe { original(out, page) }
}

/// # Safety
/// As [`allowed`].
unsafe extern "C-unwind" fn render(page: *const c_void, context: *const Context) -> Node {
    // SAFETY: as in `allowed`.
    let original: Render = unsafe { std::mem::transmute(RENDER.load(Ordering::Acquire)) };
    // SAFETY: the caller's argument, which has these fields.
    let (app, [index, version]) = unsafe { ((*context).app, (*context).view) };
    PAGE_VIEW.store(
        u64::from(index) | u64::from(version) << 32,
        Ordering::Relaxed,
    );
    let content = GUARD.run(|| {
        let content = content()?;
        static FIRST: std::sync::Once = std::sync::Once::new();
        FIRST.call_once(|| tracing::info!("Phoenix draws the pawcord page"));
        Some(content)
    });
    let (Some(Some(content)), Some(parts)) = (content, PARTS.get()) else {
        // SAFETY: the caller's own arguments.
        return unsafe { original(page, context) };
    };
    // SAFETY: Phoenix is drawing this page in this app.
    unsafe {
        let sections = content.sections.iter().map(Vec::as_slice);
        let ours = parts.content(sections, parts.colours(app));
        if phoenix_has_its_own() && !sidebar::is_on() {
            (parts.add)(ours, original(page, context))
        } else {
            ours
        }
    }
}

/// # Safety
/// As [`allowed`].
unsafe extern "C-unwind" fn message(phase: u8, click: *const Click) -> usize {
    // SAFETY: the caller's argument, which has these fields.
    let (window, app, page, sent) = unsafe {
        let click = &*click;
        (click.window, click.app, click.page, click.message)
    };
    if sent >= FIRST {
        let next = GUARD.run(|| carry_out(Place::Page, sent)).flatten();
        // SAFETY: the app and the window that send the click, and the numbers of the view that it goes to, or of
        // the one around it.
        unsafe {
            match next {
                Some(Next::CssEditor) => crate::editor::open(window, app),
                Some(Next::Dialog) => dialog::open(window, app),
                Some(Next::Value(place)) => value::open(window, app, place, false),
                Some(Next::Nothing | Next::Fields) | None => {}
            }
            redraw(app, sidebar::settings_view().unwrap_or(*page));
        }
        return 0; // No error. Phoenix knows no such message.
    }
    // SAFETY: as in `allowed`.
    let original: Handler = unsafe { std::mem::transmute(MESSAGE.load(Ordering::Acquire)) };
    // SAFETY: the caller's own arguments.
    unsafe { original(phase, click) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_are_turned_into_hue_saturation_and_lightness() {
        for (colour, expected) in [
            (0xffffff, [0.0, 0.0, 1.0, 1.0]),
            (0x000000, [0.0, 0.0, 0.0, 1.0]),
            (0xff0000, [0.0, 1.0, 0.5, 1.0]),
            (0x00ff00, [1.0 / 3.0, 1.0, 0.5, 1.0]),
            (0x000080, [2.0 / 3.0, 1.0, 0.251, 1.0]),
            (0xff00ff, [5.0 / 6.0, 1.0, 0.5, 1.0]),
        ] {
            let got = hsla(colour);
            let close = got.iter().zip(expected).all(|(a, b)| (a - b).abs() < 0.001);
            assert!(close, "{colour:06x}: {got:?}");
        }
    }

    #[test]
    fn texts_of_every_kind_are_read() {
        let mut short = Text::new("");
        let place = (&raw mut short).cast::<u8>();
        // SAFETY: all of these are whole texts, laid out as Phoenix's.
        unsafe {
            place.write(3);
            place.add(1).copy_from_nonoverlapping(b"abc".as_ptr(), 3);
            assert_eq!((short.read().as_str(), short.give_back()), ("abc", false));
            assert_eq!(Text::new("constant").read(), "constant");

            let mut memory = [0_usize; 8];
            let shared = Text::shared("shared ż", memory.as_mut_ptr().cast());
            memory[0] = 2;
            let shared = Text {
                start: memory.as_ptr().cast(),
                ..shared
            };
            assert_eq!(shared.read(), "shared ż");
            assert!(!shared.give_back() && shared.give_back());
        }
    }

    #[test]
    fn the_paws_stay_in_the_banner() {
        for (right, top, scale, _) in PAWS {
            assert!(right >= 0.0 && top + PAW_SIZE[1] * scale <= BANNER_HEIGHT);
        }
        for [left, top, width, height, _] in PAW {
            assert!(left + width <= PAW_SIZE[0] && top + height <= PAW_SIZE[1]);
        }
    }
}
