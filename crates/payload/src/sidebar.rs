//! The section "pawcord" in the list of Phoenix's settings, with a row for each of our tabs.
//!
//! Phoenix makes the list anew for each drawing, as a `Vec` of entries, and last adds the row for logging
//! out. That is the moment for ours: [`logout_row`] finds the row of page 16 and puts the section in. All
//! our rows open that page. What a click on them does is Phoenix's own closure for it, which the rows share,
//! after noting down the tab.
//!
//! The open page is not a plain row in the list: its row is in a box in an entry of another kind, which Phoenix
//! lights and scrolls to. When page 16 is open, that entry becomes the row of the open tab.
//!
//! While the user searches the settings, that row may not be in the list, or no row for logging out. Then
//! the list stays as Phoenix made it.
//!
//! The offsets are those of Phoenix 2.0.102170; the fingerprints keep this away from any other code. As in
//! [`crate::page`], Phoenix's functions must not be called inside a [`HookGuard`].

use std::cell::UnsafeCell;
use std::ffi::c_void;
use std::mem::MaybeUninit;
use std::ptr::{NonNull, null_mut};
use std::rc::Rc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, Ordering};

use pawcord_hooks::{Detour, HookGuard, Resolved, Strategy, Target};
use pawcord_scanner::{Fingerprint, PeImage, Rva, Tolerance};

use crate::page::{self, PAGE, Text};
use crate::tabs::Tab;

pub const FEATURE: &str = "pawcord section in the sidebar";

/// From the place for the new row, in the frame of the function that makes the list.
const LIST: usize = 0x1110;
/// 1 if the open page is in the list, and its place there. Phoenix scrolls to it.
const HAS_OPEN: usize = 0xff8;
const OPEN_AT: usize = 0xcb8;

const LOG_OUT: &[u8] = b"us-logout";

/// Kinds of entries. The first two are rows.
const ROW: u32 = 0;
const LAST_ROW: u32 = 1;
const HEADING: u32 = 2;
/// The open page: its parts, and its row in a box, whose address is where a row has its click.
const OPEN: u32 = 5;
const LINE: u32 = 7;

/// An entry of the list, as far as a row and a heading use it.
#[repr(C)]
struct Entry {
    kind: u32,
    /// Of a heading, its text.
    id: Text,
    name: Text,
    badge: [usize; 3],
    click: *mut c_void,
    table: *const ClickTable,
    unused: [usize; 8],
    icon: u16,
    selected: bool,
    danger: bool,
    unknown: u8,
}

const _: () = assert!(
    size_of::<Entry>() == 0xa8
        && std::mem::offset_of!(Entry, id) == 0x08
        && std::mem::offset_of!(Entry, click) == 0x50
        && std::mem::offset_of!(Entry, icon) == 0xa0
);

/// Any entry, only to be moved: most bytes of the other kinds are not known to be set.
type Raw = MaybeUninit<Entry>;

/// Phoenix's `Vec` of entries.
#[repr(C)]
struct List {
    room: usize,
    start: *mut Raw,
    len: usize,
}

/// The table of a `Box<dyn Fn>` for clicks.
#[repr(C)]
struct ClickTable {
    drop: unsafe extern "C-unwind" fn(*mut c_void),
    size: usize,
    align: usize,
    call_once: Call,
    call_mut: Call,
    call: Call,
}

/// Takes the closure, the window and the app.
type Call = unsafe extern "C-unwind" fn(*mut c_void, *mut c_void, *mut c_void);

/// What Phoenix's closure for a page holds.
type Closure = [usize; 12];
/// In it: which view the settings are, and the number of the page.
const SETTINGS_VIEW: usize = 0x38;
const CLOSURE_PAGE: usize = 0x58;

/// Phoenix's closure, moved out of its row. The last of our rows drops it.
struct Original {
    closure: UnsafeCell<Closure>,
    table: *const ClickTable,
}

impl Drop for Original {
    fn drop(&mut self) {
        // SAFETY: `closure` was moved in here, and this is its own table.
        unsafe { ((*self.table).drop)(self.closure.get().cast()) };
    }
}

/// What our own closures hold. In a box from Phoenix, which frees it.
#[repr(C)]
struct Click {
    original: *const Original,
    tab: Option<Tab>,
}

const _: () = assert!(size_of::<Click>() <= size_of::<Closure>());

static CLICKS: ClickTable = ClickTable {
    drop: drop_click,
    size: size_of::<Closure>(),
    align: align_of::<Closure>(),
    call_once: click_once,
    call_mut: click,
    call: click,
};

type Grow = unsafe extern "C-unwind" fn(*mut List);
type Allocate = unsafe fn(usize, usize) -> *mut c_void;

/// Phoenix's functions for this.
struct Parts {
    grow: Grow,
    allocate: Allocate,
    /// The table that rows of pages have.
    page_table: *const ClickTable,
}

// SAFETY: addresses of code and constants of the program, which stay as they are.
unsafe impl Send for Parts {}
// SAFETY: as above.
unsafe impl Sync for Parts {}

type LogoutRow = unsafe extern "C-unwind" fn(
    *mut u8,
    *const u8,
    usize,
    *const Text,
    u16,
    u8,
    u8,
    *const c_void,
) -> *mut u8;

static LOGOUT_ROW: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static GUARD: HookGuard = HookGuard::new("pawcord section");
static PARTS: OnceLock<Parts> = OnceLock::new();
/// Whether the section is in the list, so that the page needs no buttons for the tabs.
static ON: AtomicBool = AtomicBool::new(false);

/// Where the function that makes a page's row loads the table of its closure.
const PAGE_TABLE_AT: u32 = 0x130;

pub fn targets() -> Vec<Target> {
    let target = |id, size, hash, detour| Target {
        id,
        feature: FEATURE,
        required: true,
        strategies: vec![Strategy::Fingerprint],
        expected: Fingerprint { size, hash },
        // The places in the stack frame and of an instruction are known only for this code.
        tolerance: Tolerance::Exact,
        detour,
    };
    let detour = NonNull::new(logout_row as LogoutRow as *mut c_void).map(|replacement| Detour {
        replacement,
        original: &LOGOUT_ROW,
    });
    vec![
        target("sidebar_logout_row", 0x128, 0xe14e_a424_76a8_06ac, detour),
        // Neither is called. They are what the offsets here were read from.
        target("sidebar_render", 0x3f4f, 0xde69_5932_86bc_bfb5, None),
        target("sidebar_page_row", 0x162, 0xf18e_2bc2_9dd3_365a, None),
        target("sidebar_grow", 0x36, 0x0767_d812_3fd5_7ec5, None),
    ]
}

/// To be called before the hooks go in.
///
/// # Safety
/// `resolved` must come from a plan with [`targets`] and from this image, which is the running program.
pub unsafe fn prepare(image: &PeImage, resolved: &Resolved) {
    let parts = || {
        let load = Rva(resolved.get("sidebar_page_row")?.0 + PAGE_TABLE_AT);
        let table = page::loaded_address(image, load)?;
        let grow = image.address(*resolved.get("sidebar_grow")?);
        Some(Parts {
            // SAFETY: it has the fingerprint of the function that this type was read from.
            grow: unsafe { std::mem::transmute::<*const u8, Grow>(grow) },
            allocate: page::allocate,
            page_table: image.address(table).cast(),
        })
    };
    if let Some(parts) = parts() {
        let _ = PARTS.set(parts);
    }
}

/// To be called once it is known whether both the page and this went in.
/// The view with the list, once our rows were in it.
static SETTINGS: AtomicU64 = AtomicU64::new(0);

/// For a click on the page that opens another tab, so that the list lights its row.
pub fn settings_view() -> Option<[u32; 2]> {
    match SETTINGS.load(Ordering::Relaxed) {
        0 => None,
        view => Some([view as u32, (view >> 32) as u32]),
    }
}

pub fn turn_on() {
    ON.store(true, Ordering::Relaxed);
}

pub fn is_on() -> bool {
    ON.load(Ordering::Relaxed)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Slot {
    /// An entry that was there, by its place.
    Old(usize),
    Heading,
    Row(Tab),
    Line,
}

/// The new list: our section between the first group and the next one, which has a heading that shows.
///
/// `page` is the row of page 16. If it isn't `kept`, one of ours takes its place. Its group's heading then goes
/// too if nothing else is below it and `heading_may_go`.
fn arrange(kinds: &[u32], page: usize, kept: bool, heading_may_go: bool) -> Vec<Slot> {
    let kind = |place: usize| kinds.get(place).copied();
    let before = page.checked_sub(1).filter(|at| kind(*at) == Some(HEADING));
    let alone = matches!(kind(page + 1), None | Some(LINE));
    let lost_heading = before.filter(|_| !kept && alone && heading_may_go);
    let section = kinds
        .iter()
        .position(|kind| *kind == HEADING)
        .or_else(|| Some(kinds.iter().rposition(|kind| *kind == LINE)? + 1))
        .unwrap_or(kinds.len());

    let is_line = |slot: Option<&Slot>| match slot {
        None | Some(Slot::Line) => true,
        Some(Slot::Old(at)) => kind(*at) == Some(LINE),
        Some(_) => false,
    };
    let mut slots = Vec::with_capacity(kinds.len() + Tab::ALL.len() + 3);
    for at in 0..=kinds.len() {
        if at == section {
            if !is_line(slots.last()) {
                slots.push(Slot::Line);
            }
            slots.push(Slot::Heading);
            slots.extend(Tab::ALL.map(|(tab, ..)| Slot::Row(tab)));
            slots.push(Slot::Line);
        }
        let Some(kind) = kind(at) else { break };
        let lost = (at == page && !kept) || Some(at) == lost_heading;
        // A line has nothing to drop, so one too many can be left out.
        if !lost && !(kind == LINE && is_line(slots.last())) {
            slots.push(Slot::Old(at));
        }
    }
    slots
}

struct Plan {
    slots: Vec<Slot>,
    /// Where page 16 is now.
    page: usize,
    /// Its row: that entry itself, or if the page is open, what is in the entry's box.
    row: *mut Entry,
    /// The tab that is open, if the page is.
    open: Option<Option<Tab>>,
    /// For the new list.
    scratch: Vec<Raw>,
}

impl Plan {
    /// `None` if page 16 is not in the list.
    ///
    /// # Safety
    /// `list` must be Phoenix's.
    unsafe fn new(parts: &Parts, list: &List, kept: bool) -> Option<Self> {
        // SAFETY: all entries have a kind, rows have a click, and those with this table have a closure of
        // that size, which has the page's number there. The open page has a box with its row.
        unsafe {
            let entry = |at| list.start.add(at).cast::<Entry>();
            let kinds: Vec<u32> = (0..list.len).map(|at| (*entry(at)).kind).collect();
            let row_of = |at: usize| match kinds[at] {
                OPEN => Some((*entry(at)).click.cast::<Entry>()),
                ROW | LAST_ROW => Some(entry(at)),
                _ => None,
            };
            let (page, row) = (0..list.len).find_map(|at| {
                let row = row_of(at)?;
                let ours = matches!((*row).kind, ROW | LAST_ROW)
                    && (*row).table == parts.page_table
                    && (*row).click.cast::<u8>().add(CLOSURE_PAGE).read() == PAGE;
                ours.then_some((at, row))
            })?;
            let heading = page.checked_sub(1).filter(|at| kinds[*at] == HEADING);
            let heading_may_go = heading.is_some_and(|at| !(*entry(at)).id.is_shared());
            let slots = arrange(&kinds, page, kept, heading_may_go);
            // Without a row of its own, Phoenix's page can't be the open one.
            let tab = || page::open_tab().or((!kept).then_some(Tab::General));
            Some(Self {
                scratch: Vec::with_capacity(slots.len()),
                slots,
                page,
                row,
                open: (kinds[page] == OPEN).then(tab),
            })
        }
    }

    /// Calls Phoenix's functions, and has nothing that can panic.
    ///
    /// # Safety
    /// As [`Self::new`], with the same list, and `frame` as in [`logout_row`].
    unsafe fn carry_out(mut self, parts: &Parts, list: *mut List, frame: *mut u8) {
        // The entry of page 16 goes to the open tab, so that Phoenix lights that one and scrolls to it.
        let lit = match self.open {
            Some(Some(tab)) => Slot::Row(tab),
            _ => Slot::Old(self.page),
        };
        // SAFETY: the list is Phoenix's and has room for all slots before anything is written. Each old
        // entry is moved to one new place, or has nothing to drop, or is taken apart here.
        unsafe {
            let before = (*list).start;
            while (*list).room < self.slots.len() {
                (parts.grow)(list);
            }
            let start = (*list).start;
            // The entries have moved, but not what is in a box.
            let row = if self.row == before.add(self.page).cast() {
                start.add(self.page).cast::<Entry>()
            } else {
                self.row
            };
            let taken = (*row).click;
            let original = Rc::new(Original {
                closure: UnsafeCell::new(taken.cast::<Closure>().read()),
                table: (*row).table,
            });
            let settings = taken.cast::<u8>().add(SETTINGS_VIEW).cast::<[u32; 2]>();
            let [index, version] = settings.read();
            SETTINGS.store(
                u64::from(index) | u64::from(version) << 32,
                Ordering::Relaxed,
            );
            // The box of the closure is used again, by one of the rows.
            let mut own_box = Some(taken);
            let mut click = |tab| {
                let place = own_box.take().unwrap_or_else(|| {
                    (parts.allocate)(size_of::<Closure>(), align_of::<Closure>())
                });
                place.cast::<Click>().write(Click {
                    original: Rc::into_raw(Rc::clone(&original)),
                    tab,
                });
                place
            };
            let scratch = self.scratch.as_mut_ptr();
            for (place, slot) in self.slots.iter().enumerate() {
                let to = scratch.add(place);
                let (tab, name, icon) = match slot {
                    Slot::Old(at) if *at == self.page => (None, "Phoenix", PHOENIX_ICON),
                    Slot::Row(tab) => {
                        let (_, name, icon) = Tab::ALL[*tab as usize];
                        (Some(*tab), name, icon)
                    }
                    Slot::Old(at) => {
                        to.copy_from_nonoverlapping(start.add(*at), 1);
                        continue;
                    }
                    Slot::Line => {
                        to.cast::<u32>().write(LINE);
                        continue;
                    }
                    Slot::Heading => {
                        to.cast::<Entry>().write(Entry::heading(page::TITLE));
                        continue;
                    }
                };
                if *slot == lit {
                    // Changed where it is, since it may be in a box. Phoenix has set whether it is lit.
                    if !(*row).name.is_shared() {
                        (*row).name = Text::new(name);
                    }
                    (*row).icon = icon;
                    (*row).click = click(tab);
                    (*row).table = &CLICKS;
                    to.copy_from_nonoverlapping(start.add(self.page), 1);
                } else {
                    to.cast::<Entry>()
                        .write(Entry::row(tab, name, icon, click(tab)));
                }
            }
            // If the old row has no place in the list, its closure lives on in ours. Its id and name are
            // short enough to be inside the entry, so nothing is left to free.
            start.copy_from_nonoverlapping(scratch, self.slots.len());
            (*list).len = self.slots.len();

            let open_at = frame.add(OPEN_AT).cast::<usize>();
            if frame.add(HAS_OPEN).cast::<usize>().read() == 1 {
                let old = open_at.read();
                let slot = if old == self.page {
                    lit
                } else {
                    Slot::Old(old)
                };
                if let Some(new) = self.slots.iter().position(|s| *s == slot) {
                    open_at.write(new);
                }
            }
        }
    }
}

/// Of Phoenix's own row for the page.
const PHOENIX_ICON: u16 = 0x12c;

impl Entry {
    const EMPTY: Self = Self {
        kind: ROW,
        id: Text::new(""),
        name: Text::new(""),
        // The first byte says that there is none.
        badge: [0xff, 0, 0],
        click: null_mut(),
        table: &raw const CLICKS,
        unused: [0; 8],
        icon: 0,
        selected: false,
        danger: false,
        unknown: 2,
    };

    fn heading(text: &'static str) -> Self {
        Self {
            kind: HEADING,
            id: Text::new(text),
            ..Self::EMPTY
        }
    }

    fn row(tab: Option<Tab>, name: &'static str, icon: u16, click: *mut c_void) -> Self {
        let id = match tab {
            None => "pawcord-phoenix",
            Some(Tab::General) => "pawcord-general",
            Some(Tab::Plugins) => "pawcord-plugins",
            Some(Tab::Themes) => "pawcord-themes",
            Some(Tab::Backup) => "pawcord-backup",
        };
        Self {
            id: Text::new(id),
            name: Text::new(name),
            click,
            icon,
            ..Self::EMPTY
        }
    }
}

/// # Safety
/// Only Phoenix calls this, in the place of its own function and with its arguments. If the id is
/// [`LOG_OUT`], `out` is in the frame of the function that makes the list.
#[allow(clippy::too_many_arguments)] // They are Phoenix's.
unsafe extern "C-unwind" fn logout_row(
    out: *mut u8,
    id: *const u8,
    id_len: usize,
    name: *const Text,
    icon: u16,
    selected: u8,
    danger: u8,
    closure: *const c_void,
) -> *mut u8 {
    // SAFETY: the caller's own text.
    let ours = is_on() && unsafe { std::slice::from_raw_parts(id, id_len) } == LOG_OUT;
    if let (true, Some(parts)) = (ours, PARTS.get()) {
        // SAFETY: with that id, the caller is the function whose fingerprint was checked, and it has these
        // in its frame. It reads the list again after this call.
        unsafe {
            let list = out.add(LIST).cast::<List>();
            let kept = page::phoenix_has_its_own();
            match GUARD.run(|| Plan::new(parts, &*list, kept)) {
                Some(Some(plan)) => plan.carry_out(parts, list, out),
                Some(None) => {}
                // The page then shows buttons for the tabs.
                None => ON.store(false, Ordering::Relaxed),
            }
        }
    }
    // SAFETY: `InlineHook` stores the original, which has this signature, before the detour can run.
    let original: LogoutRow = unsafe { std::mem::transmute(LOGOUT_ROW.load(Ordering::Acquire)) };
    // SAFETY: the caller's own arguments.
    unsafe { original(out, id, id_len, name, icon, selected, danger, closure) }
}

/// # Safety
/// `this` must be a [`Click`] in one of our rows, and not be used afterwards. Phoenix frees the box.
unsafe extern "C-unwind" fn drop_click(this: *mut c_void) {
    // SAFETY: the pointer is from `Rc::into_raw`, and each row has a count of its own.
    unsafe { drop(Rc::from_raw((*this.cast::<Click>()).original)) };
}

/// # Safety
/// `this` must be a [`Click`] in one of our rows, and the others the window and the app that the click is in.
unsafe extern "C-unwind" fn click(this: *mut c_void, window: *mut c_void, app: *mut c_void) {
    // SAFETY: the caller's promise. The list may be made anew meanwhile, so this has a count of its own.
    let (original, tab) = unsafe {
        let Click { original, tab } = this.cast::<Click>().read();
        Rc::increment_strong_count(original);
        (Rc::from_raw(original), tab)
    };
    GUARD.run(|| page::open(tab));
    let closure = original.closure.get();
    // SAFETY: Phoenix's own closure with its own table. It does nothing if the page is open already, so
    // both views are drawn again here. The first two numbers of what it holds there say which view it is.
    unsafe {
        ((*original.table).call)(closure.cast(), window, app);
        let settings = closure.cast::<u8>().add(SETTINGS_VIEW).cast::<[u32; 2]>();
        page::redraw(app, settings.read());
    }
}

/// # Safety
/// As [`click`] and then [`drop_click`].
unsafe extern "C-unwind" fn click_once(this: *mut c_void, window: *mut c_void, app: *mut c_void) {
    // SAFETY: passed on.
    unsafe {
        click(this, window, app);
        drop_click(this);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A heading that doesn't show.
    const HIDDEN: u32 = 3;

    fn text(kinds: &[u32], page: usize, kept: bool) -> String {
        let slots = arrange(kinds, page, kept, true);
        // Every entry is still there once, but for those that may go.
        for (at, kind) in kinds.iter().enumerate() {
            let count = slots.iter().filter(|s| **s == Slot::Old(at)).count();
            let may_go = *kind == LINE || (!kept && (at == page || at + 1 == page));
            assert!(count == 1 || (count == 0 && may_go), "{at} in {slots:?}");
        }
        let letter = |slot: &Slot| match slot {
            Slot::Heading => 'P',
            Slot::Row(_) => 'p',
            Slot::Line => '-',
            Slot::Old(at) => match kinds[*at] {
                LINE => '-',
                HEADING => 'H',
                HIDDEN => 'h',
                OPEN => '.',
                _ => 'r',
            },
        };
        slots.iter().map(letter).collect()
    }

    #[test]
    fn the_section_is_before_the_second_group() {
        let kinds = [HIDDEN, 0, 0, 7, 2, 0, 7, 2, 0, 0, 7, HIDDEN];
        assert_eq!(text(&kinds, 8, false), "hrr-Ppppp-Hr-Hr-h");
        assert_eq!(text(&kinds, 8, true), "hrr-Ppppp-Hr-Hrr-h");
    }

    #[test]
    fn a_heading_with_nothing_below_goes_too() {
        let kinds = [HIDDEN, 0, 7, 2, 0, 7, 2, 0, 7, HIDDEN];
        assert_eq!(text(&kinds, 7, false), "hr-Ppppp-Hr-h");
        assert_eq!(text(&kinds, 7, true), "hr-Ppppp-Hr-Hr-h");
        // Also if the section is right before it.
        let kinds = [HIDDEN, 0, 7, 2, 0, 7, HIDDEN];
        assert_eq!(text(&kinds, 4, false), "hr-Ppppp-h");
        // But not if its text needs to be dropped.
        assert!(arrange(&kinds, 4, false, false).contains(&Slot::Old(3)));
    }

    #[test]
    fn unusual_lists_work_too() {
        assert_eq!(text(&[0], 0, false), "Ppppp-");
        assert_eq!(text(&[0], 0, true), "r-Ppppp-");
        assert_eq!(text(&[0, 0, 7, HIDDEN], 1, false), "r-Ppppp-h");
        assert_eq!(text(&[2, 0, OPEN, 0], 1, true), "Ppppp-Hr.r");
    }

    #[test]
    fn the_last_row_drops_the_closure() {
        use std::sync::atomic::AtomicU32;
        static DROPS: AtomicU32 = AtomicU32::new(0);
        unsafe extern "C-unwind" fn count(_: *mut c_void) {
            DROPS.fetch_add(1, Ordering::Relaxed);
        }
        let table = ClickTable {
            drop: count,
            ..CLICKS
        };
        let original = Rc::new(Original {
            closure: UnsafeCell::new([0; 12]),
            table: &table,
        });
        let mut rows = [Tab::General, Tab::Themes].map(|tab| Click {
            original: Rc::into_raw(Rc::clone(&original)),
            tab: Some(tab),
        });
        drop(original);
        for (row, drops) in rows.iter_mut().zip([0, 1]) {
            // SAFETY: each row once.
            unsafe { drop_click((&raw mut *row).cast()) };
            assert_eq!(DROPS.load(Ordering::Relaxed), drops);
        }
    }

    /// As Phoenix's own function: one more place, somewhere else.
    unsafe extern "C-unwind" fn grow(list: *mut List) {
        // SAFETY: the test's own list, made from a `Vec`.
        unsafe {
            let List { room, start, len } = list.read();
            let mut entries = Vec::from_raw_parts(start, len, room);
            entries.reserve_exact(room + 1 - len);
            list.write(List {
                room: entries.capacity(),
                start: entries.as_mut_ptr(),
                len,
            });
            std::mem::forget(entries);
        }
    }

    unsafe fn allocate(size: usize, align: usize) -> *mut c_void {
        assert_eq!((size, align), (0x60, 8));
        Box::into_raw(Box::new([0usize; 12])).cast()
    }

    /// Puts the section in a list like Phoenix's, with this page open, and clicks on and drops all rows.
    /// Gives the new list, with the name of the lit row in brackets.
    fn whole_life(kept: bool, open: u8, tab: Option<Tab>) -> String {
        use std::cell::Cell;
        thread_local!(static COUNTS: Cell<[u32; 2]> = const { Cell::new([0; 2]) });
        fn add(place: usize) {
            let mut counts = COUNTS.get();
            counts[place] += 1;
            COUNTS.set(counts);
        }
        unsafe extern "C-unwind" fn dropped(_: *mut c_void) {
            add(0);
        }
        unsafe extern "C-unwind" fn called(this: *mut c_void, _: *mut c_void, app: *mut c_void) {
            // SAFETY: the closure below.
            assert_eq!(unsafe { this.cast::<usize>().read() }, 0x1234);
            assert_eq!(app.addr(), 2);
            add(1);
        }
        COUNTS.set([0; 2]);
        let table = ClickTable {
            drop: dropped,
            call: called,
            ..CLICKS
        };
        let parts = Parts {
            grow,
            allocate,
            page_table: &table,
        };
        let page = |number: u8, name| {
            let mut closure = [0usize; 12];
            closure[0] = 0x1234;
            closure[CLOSURE_PAGE / 8] = number.into();
            let row = Entry {
                name: Text::new(name),
                click: Box::into_raw(Box::new(closure)).cast(),
                table: &table,
                selected: number == open,
                ..Entry::EMPTY
            };
            Raw::new(if number == open {
                Entry {
                    kind: OPEN,
                    click: Box::into_raw(Box::new(row)).cast(),
                    ..Entry::EMPTY
                }
            } else {
                row
            })
        };
        let of_kind = |kind| {
            Raw::new(Entry {
                kind,
                ..Entry::EMPTY
            })
        };
        let mut entries = vec![
            of_kind(HIDDEN),
            page(0, "Account"),
            of_kind(LINE),
            Raw::new(Entry::heading("Billing")),
            page(11, "Appearance"),
            page(PAGE, "pawcord"),
            of_kind(LINE),
        ];
        entries.shrink_to_fit();
        let mut frame = vec![0usize; 0x1200 / 8];
        let places = [(0, 1), (11, 4), (PAGE, 5)];
        frame[HAS_OPEN / 8] = 1;
        frame[OPEN_AT / 8] = places.iter().find(|(page, _)| *page == open).unwrap().1;
        let frame = frame.as_mut_ptr().cast::<u8>();
        // SAFETY: all of it is the test's own, laid out as Phoenix's.
        unsafe {
            let list = frame.add(LIST).cast::<List>();
            list.write(List {
                room: entries.capacity(),
                start: entries.as_mut_ptr(),
                len: entries.len(),
            });
            std::mem::forget(entries);
            page::open(tab);
            let plan = Plan::new(&parts, &*list, kept).unwrap();
            plan.carry_out(&parts, list, frame);

            let List { room, start, len } = list.read();
            let entries = Vec::from_raw_parts(start.cast::<Entry>(), len, room);
            let open_at = frame.add(OPEN_AT).cast::<usize>().read();
            assert_eq!(entries[open_at].kind, OPEN);
            let read = |text: &Text| {
                let bytes = std::slice::from_raw_parts(text.start, text.len);
                std::str::from_utf8(bytes).unwrap()
            };
            let mut shown = Vec::new();
            let mut clicks = 0;
            for entry in &entries {
                let boxed =
                    (entry.kind == OPEN).then(|| Box::from_raw(entry.click.cast::<Entry>()));
                let row = match (&boxed, entry.kind) {
                    (Some(row), _) => &**row,
                    (None, ROW) => entry,
                    (None, HEADING) => {
                        shown.push(read(&entry.id).to_uppercase());
                        continue;
                    }
                    _ => {
                        shown.push("-".into());
                        continue;
                    }
                };
                assert_eq!(row.selected, boxed.is_some());
                let name = read(&row.name);
                shown.push(if row.selected {
                    format!("[{name}]")
                } else {
                    name.into()
                });
                clicks += 1;
                ((*row.table).call)(row.click, null_mut(), app());
                assert_eq!(COUNTS.get()[1], clicks);
                // A click opens the tab with that name.
                if std::ptr::eq(row.table, &CLICKS) {
                    let tab = Tab::ALL.iter().find(|(_, tab, _)| *tab == name);
                    assert_eq!(page::open_tab(), tab.map(|(tab, ..)| *tab));
                }
                ((*row.table).drop)(row.click);
                drop(Box::from_raw(row.click.cast::<Closure>()));
            }
            // The two other pages' closures, and the shared one once.
            assert_eq!(COUNTS.get()[0], 3);
            shown.join(" ")
        }
    }

    fn app() -> *mut c_void {
        std::ptr::without_provenance_mut(2)
    }

    #[test]
    fn the_open_tab_is_the_one_that_is_lit() {
        const REST: &str = "- BILLING Appearance";
        assert_eq!(
            whole_life(false, 11, Some(Tab::Themes)),
            "- Account - PAWCORD General Plugins Themes Backup & Diagnostics - BILLING [Appearance] -"
        );
        assert_eq!(
            whole_life(false, PAGE, Some(Tab::Backup)),
            format!("- Account - PAWCORD General Plugins Themes [Backup & Diagnostics] {REST} -")
        );
        assert_eq!(
            whole_life(true, PAGE, Some(Tab::General)),
            format!(
                "- Account - PAWCORD [General] Plugins Themes Backup & Diagnostics {REST} Phoenix -"
            )
        );
        assert_eq!(
            whole_life(true, PAGE, None),
            format!(
                "- Account - PAWCORD General Plugins Themes Backup & Diagnostics {REST} [Phoenix] -"
            )
        );
        assert_eq!(
            whole_life(true, 0, None),
            format!(
                "- [Account] - PAWCORD General Plugins Themes Backup & Diagnostics {REST} Phoenix -"
            )
        );
    }
}
