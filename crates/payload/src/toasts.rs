//! Messages of the launcher and of user plugins, shown as Phoenix's own toasts.
//!
//! Phoenix has a layer for toasts over each main window, which draws them, times them and lets the next one
//! wait for the one before. A thread of ours takes the messages from the file, see [`Toast::take`]. They can
//! only be handed over on Phoenix's UI thread, with its app. So [`flush`] sits in `App::flush_effects`, which
//! `gpui` calls at the end of whatever it does with the app, and leaves the toast there as one more thing to do.
//!
//! An idle Phoenix does nothing with its app. The thread then sends its windows the message that `gpui` itself
//! uses to have a window drawn again. Without that part, a toast waits until something else happens.
//!
//! The offsets are those of Phoenix 2.0.102170; fingerprints and shapes keep this away from other code. As in
//! [`crate::page`], Phoenix's functions must not be called inside a [`HookGuard`].

use std::collections::VecDeque;
use std::ffi::c_void;
use std::mem::MaybeUninit;
use std::path::Path;
use std::ptr::{NonNull, null_mut};
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::sync::{Mutex, MutexGuard, Once, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use pawcord_hooks::{Detour, HookGuard, Resolved, Strategy, Target};
use pawcord_plugin_api::toast::{Level, TARGET, Toast};
use pawcord_scanner::{Fingerprint, PeImage, Tolerance};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumThreadWindows, GCLP_WNDPROC, GWLP_USERDATA, GetClassLongPtrW, GetWindowLongPtrW,
    IsWindowVisible, PostMessageW, WM_USER,
};
use windows::core::BOOL;

use crate::page::{Text, allocate_target};

pub const FEATURE: &str = "toasts";

/// How many wait at most. Another one takes the place of the oldest.
const ROOM: usize = 5;
/// One that could not be shown for this long is old news.
const STALE: Duration = Duration::from_secs(60);
/// Between two toasts, for the first to leave.
const GAP: Duration = Duration::from_millis(400);
/// How often the file is looked at.
const PAUSE: Duration = Duration::from_millis(250);
/// How often the windows are asked to draw while a toast waits.
const NUDGE: Duration = Duration::from_secs(1);
/// How long a window has to be there before the first toast, which would be lost without it.
const SETTLED: Duration = Duration::from_secs(2);

/// `gpui`'s message for a window to draw itself again. It counts only with the number that the window was
/// given when it was made.
const DRAW_AGAIN: u32 = WM_USER + 4;
/// Where that number is, from what the window's user data points to.
const NUMBER: usize = 0x1b20;

/// Phoenix's toast, which it takes over.
#[repr(C, align(16))]
struct RawToast(MaybeUninit<[u8; 0x80]>);
/// In it: 0 for a plain one, 1 for a success, 2 for an error.
const LEVEL: usize = 0x7b;

/// Which windows a toast is for. This one says all main windows; the rest is for those of one account.
#[repr(C)]
struct Windows {
    kind: usize,
    account: [usize; 2],
}
const ALL: Windows = Windows {
    kind: 0,
    account: [0; 2],
};

/// `App::flush_effects`, which takes the app.
type Flush = unsafe extern "C-unwind" fn(*mut c_void);

/// The functions of Rust's `Box<dyn FnOnce(&mut App)>`.
#[repr(C)]
struct LaterTable {
    drop: unsafe extern "C-unwind" fn(*mut c_void),
    size: usize,
    align: usize,
    call_once: unsafe extern "C-unwind" fn(*mut c_void, *mut c_void),
}

static LATER: LaterTable = LaterTable {
    drop: forget,
    size: size_of::<Later>(),
    align: align_of::<Later>(),
    call_once: show,
};

/// What waits for the app to come to it.
#[repr(C)]
struct Later {
    text: Text,
    level: u8,
    seconds: u64,
    nanoseconds: u32,
}

type New = unsafe extern "C-unwind" fn(*mut RawToast, *const Text) -> *mut RawToast;
type Show = unsafe extern "C-unwind" fn(*const Windows, *mut c_void, *mut RawToast, u64, u32);
type Defer = unsafe extern "C-unwind" fn(*mut c_void, *mut c_void, *const LaterTable);
type Allocate = unsafe extern "C-unwind" fn(usize, usize) -> *mut c_void;

struct Parts {
    /// The place for the toast, and its text, which it takes over.
    new: New,
    /// Windows, app, toast, and how long in seconds and nanoseconds. It only notes the toast down, for the app
    /// to put it into the windows later.
    show: Show,
    /// Has the app call something once it is done with what it is doing.
    defer: Defer,
    allocate: Allocate,
    /// The function that handles the messages of Phoenix's windows, if [`NUMBER`] is right for it. Without it,
    /// the windows are unknown, and toasts don't wait for one.
    window_procedure: Option<usize>,
}

static FLUSH: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static GUARD: HookGuard = HookGuard::new("toasts");
static PARTS: OnceLock<Parts> = OnceLock::new();
static QUEUE: Mutex<Queue> = Mutex::new(Queue::new());
static SEEN: Mutex<Seen> = Mutex::new(Seen::new());
/// Whether [`flush`], which runs very often, has something to do.
static WANTED: AtomicBool = AtomicBool::new(false);
/// What other parts want done with the app, see [`on_ui_thread`].
static JOBS: Mutex<Vec<Job>> = Mutex::new(Vec::new());

/// Gets Phoenix's app, on its thread and with nothing else using it. Phoenix's functions may be called in it, so
/// it must not panic.
pub type Job = unsafe fn(*mut c_void);

static JOB: LaterTable = LaterTable {
    drop: forget,
    size: size_of::<Job>(),
    align: align_of::<Job>(),
    call_once: run,
};

/// Has Phoenix call `job` once, very soon. Waits for nothing. Only if this feature is on.
pub fn on_ui_thread(job: Job) {
    let mut jobs = jobs();
    if !jobs.iter().any(|other| std::ptr::fn_addr_eq(*other, job)) {
        jobs.push(job);
    }
    drop(jobs);
    WANTED.store(true, Ordering::Release);
    nudge();
}

fn jobs() -> MutexGuard<'static, Vec<Job>> {
    JOBS.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn targets() -> Vec<Target> {
    let target = |id, required, size, hash, detour| Target {
        id,
        feature: FEATURE,
        required,
        strategies: vec![Strategy::Fingerprint],
        expected: Fingerprint { size, hash },
        // These only get the app, which we know nothing about.
        tolerance: if [TARGET, "app_defer"].contains(&id) {
            Tolerance::SameArguments
        } else {
            Tolerance::SameLayout
        },
        detour,
    };
    let show = Fingerprint {
        size: 0xda,
        hash: 0x4ace_aff2_82cd_9885,
    };
    let detour = NonNull::new(flush as Flush as *mut c_void).map(|replacement| Detour {
        replacement,
        original: &FLUSH,
    });
    vec![
        target(TARGET, true, 0x25e0, 0x3aea_ec58_4d93_bf9c, detour),
        Target {
            // One of those that make a toast and show it for some time.
            strategies: vec![Strategy::CalledBy {
                caller: Fingerprint {
                    size: 0x196,
                    hash: 0x0686_cd93_fc17_598f,
                },
                at: 0x151,
            }],
            ..target("toast_new", true, 0x2d, 0x7ff2_2cdd_8453_51e2, None)
        },
        target("toast_show", true, show.size, show.hash, None),
        target("app_defer", true, 0x117, 0x691a_4ebf_69df_4688, None),
        allocate_target("toast_allocate", FEATURE),
        target(
            "window_procedure",
            false,
            0x2aaa,
            0xc1f9_6a7a_c502_d73c,
            None,
        ),
        target(
            "window_own_messages",
            false,
            0xe2b,
            0xc00d_27f0_02a3_80d0,
            None,
        ),
    ]
}

/// To be called before the hooks go in. If something is missing, they don't, and this has no effect.
///
/// # Safety
/// `resolved` must come from a plan with [`targets`] and from this image, which is the running program.
pub unsafe fn prepare(image: &PeImage, resolved: &Resolved) {
    let at = |id| resolved.get(id).map(|at| image.address(*at));
    let (Some(new), Some(show), Some(defer), Some(allocate)) = (
        at("toast_new"),
        at("toast_show"),
        at("app_defer"),
        at("toast_allocate"),
    ) else {
        return;
    };
    // The second one is where the number is compared, so together they vouch for its place.
    let window_procedure = at("window_own_messages")
        .and(at("window_procedure"))
        .map(<*const u8>::addr);
    // SAFETY: each has the fingerprint of the function that its type here was read from.
    let parts = unsafe {
        Parts {
            new: std::mem::transmute::<*const u8, New>(new),
            show: std::mem::transmute::<*const u8, Show>(show),
            defer: std::mem::transmute::<*const u8, Defer>(defer),
            allocate: std::mem::transmute::<*const u8, Allocate>(allocate),
            window_procedure,
        }
    };
    let _ = PARTS.set(parts);
}

/// To be called once the hook is in.
pub fn turn_on(folder: &Path) {
    // Those of an earlier start of Phoenix.
    Toast::take(folder);
    let folder = folder.to_owned();
    let spawned = thread::Builder::new()
        .name("pawcord toasts".into())
        .spawn(move || {
            let mut nudged = Instant::now();
            loop {
                thread::sleep(PAUSE);
                let now = Instant::now();
                let due = {
                    let mut queue = queue();
                    for toast in Toast::take(&folder) {
                        queue.add(toast, now);
                    }
                    queue.is_due(now)
                };
                let due = due || !jobs().is_empty();
                WANTED.store(due, Ordering::Release);
                if due && nudged.elapsed() >= NUDGE {
                    nudged = now;
                    nudge();
                }
            }
        });
    if let Err(error) = spawned {
        tracing::warn!(%error, "no thread for toasts");
    }
}

/// Shows one for the user to see that it works. Does not wait for anything, so the UI thread may call it.
pub fn test() {
    let toast = Toast::new(Level::Success, "Toasts from pawcord work");
    queue().add(toast, Instant::now());
}

/// What waits to be shown, one after the other.
struct Queue {
    waiting: VecDeque<(Toast, Instant)>,
    /// When the one that is shown is gone.
    free_at: Option<Instant>,
}

impl Queue {
    const fn new() -> Self {
        Self {
            waiting: VecDeque::new(),
            free_at: None,
        }
    }

    fn add(&mut self, toast: Toast, now: Instant) {
        if self.waiting.len() >= ROOM {
            self.waiting.pop_front();
        }
        self.waiting.push_back((toast, now));
    }

    fn is_due(&mut self, now: Instant) -> bool {
        self.waiting.retain(|(_, since)| {
            let is_new = now.duration_since(*since) < STALE;
            if !is_new {
                tracing::warn!("a toast could not be shown in time");
            }
            is_new
        });
        !self.waiting.is_empty() && self.free_at.is_none_or(|free| now >= free)
    }

    fn next(&mut self, now: Instant) -> Option<Toast> {
        if !self.is_due(now) {
            return None;
        }
        let (toast, _) = self.waiting.pop_front()?;
        self.free_at = Some(now + toast.duration() + GAP);
        Some(toast)
    }
}

/// Phoenix's visible windows, each with its number.
struct Seen {
    windows: Vec<(isize, usize)>,
    /// Since when there has been one.
    since: Option<Instant>,
}

impl Seen {
    const fn new() -> Self {
        Self {
            windows: Vec::new(),
            since: None,
        }
    }

    /// Whether a toast would be seen in them.
    fn update(&mut self, windows: Vec<(isize, usize)>, now: Instant) -> bool {
        self.windows = windows;
        if self.windows.is_empty() {
            self.since = None;
            return false;
        }
        now.duration_since(*self.since.get_or_insert(now)) >= SETTLED
    }
}

fn queue() -> MutexGuard<'static, Queue> {
    QUEUE.lock().unwrap_or_else(|e| e.into_inner())
}

fn seen() -> MutexGuard<'static, Seen> {
    SEEN.lock().unwrap_or_else(|e| e.into_inner())
}

/// Phoenix's toast has one text, and nothing for a warning.
fn text(toast: &Toast) -> String {
    let warning = if toast.level == Level::Warn {
        "Warning: "
    } else {
        ""
    };
    match &toast.body {
        Some(body) => format!("{warning}{}: {body}", toast.title),
        None => format!("{warning}{}", toast.title),
    }
}

fn level(toast: &Toast) -> u8 {
    match toast.level {
        Level::Info | Level::Warn => 0,
        Level::Success => 1,
        Level::Error => 2,
    }
}

/// Has Phoenix's windows draw, for [`flush`] to be called.
fn nudge() {
    for (window, number) in &seen().windows {
        // A window that is gone, or another one with its handle, does nothing with this.
        // SAFETY: takes no pointers, and does not wait for the window.
        let _ = unsafe {
            PostMessageW(
                Some(HWND(std::ptr::without_provenance_mut(
                    window.cast_unsigned(),
                ))),
                DRAW_AGAIN,
                WPARAM(*number),
                LPARAM(0),
            )
        };
    }
}

/// The visible windows of this thread, which has to be Phoenix's UI thread.
fn find_windows(procedure: usize) -> Vec<(isize, usize)> {
    struct Search {
        procedure: usize,
        found: Vec<(isize, usize)>,
    }

    /// # Safety
    /// `search` must be a [`Search`] that nobody else uses meanwhile.
    unsafe extern "system" fn look(window: HWND, search: LPARAM) -> BOOL {
        // SAFETY: the caller's promise.
        let search =
            unsafe { &mut *std::ptr::with_exposed_provenance_mut::<Search>(search.0 as usize) };
        // SAFETY: the calls take no pointers. With Phoenix's own procedure, the user data is null, or points
        // to a pointer to what the window has, which it only gives up on this thread.
        unsafe {
            // Not the window's own procedure: something in Phoenix puts another one before it.
            if GetClassLongPtrW(window, GCLP_WNDPROC) != search.procedure
                || !IsWindowVisible(window).as_bool()
            {
                return BOOL(1);
            }
            let data = GetWindowLongPtrW(window, GWLP_USERDATA).cast_unsigned();
            if data != 0 {
                let inner = std::ptr::with_exposed_provenance::<usize>(data).read();
                if inner != 0 && inner != usize::MAX {
                    let number = std::ptr::with_exposed_provenance::<u8>(inner).add(NUMBER);
                    let number = number.cast::<usize>().read();
                    search.found.push((window.0.addr().cast_signed(), number));
                }
            }
        }
        BOOL(1)
    }

    let mut search = Search {
        procedure,
        found: Vec::new(),
    };
    let place = (&raw mut search).expose_provenance().cast_signed();
    // SAFETY: `look` gets the search, which lives through the call. The call ends before it is used again.
    let _ = unsafe { EnumThreadWindows(GetCurrentThreadId(), Some(look), LPARAM(place)) };
    search.found
}

/// # Safety
/// Only Phoenix calls this, in the place of its own function and with its argument.
unsafe extern "C-unwind" fn flush(app: *mut c_void) {
    if WANTED.swap(false, Ordering::AcqRel)
        && let Some(parts) = PARTS.get()
    {
        for job in GUARD
            .run(|| std::mem::take(&mut *jobs()))
            .unwrap_or_default()
        {
            // SAFETY: as for the toast below. Phoenix calls `run` with the box.
            unsafe {
                let later = parts.allocate(size_of::<Job>(), align_of::<Job>());
                later.cast::<Job>().write(job);
                (parts.defer)(app, later, &JOB);
            }
        }
        let next = GUARD.run(|| {
            let now = Instant::now();
            if let Some(procedure) = parts.window_procedure
                && !seen().update(find_windows(procedure), now)
            {
                return None;
            }
            let toast = queue().next(now)?;
            static FIRST: Once = Once::new();
            FIRST.call_once(|| tracing::info!("Phoenix gets the first toast"));
            Some((text(&toast), level(&toast), toast.duration()))
        });
        if let Some(Some((text, level, duration))) = next {
            // SAFETY: Phoenix's app, which nothing else uses during this call. It takes over the box, which is from
            // Phoenix's allocator, and calls `show` with it on this thread.
            unsafe {
                let later = parts.allocate(size_of::<Later>(), align_of::<Later>());
                let later = later.cast::<Later>();
                later.write(Later {
                    text: parts.text(&text),
                    level,
                    seconds: duration.as_secs(),
                    nanoseconds: duration.subsec_nanos(),
                });
                (parts.defer)(app, later.cast(), &LATER);
            }
        }
    }
    // SAFETY: `InlineHook` stores the original, which has this signature, before the detour can run.
    let original: Flush = unsafe { std::mem::transmute(FLUSH.load(Ordering::Acquire)) };
    // SAFETY: the caller's own argument.
    unsafe { original(app) }
}

impl Parts {
    /// Does not return without memory, as Phoenix itself.
    ///
    /// # Safety
    /// Phoenix has to free it, and the size must not be 0.
    unsafe fn allocate(&self, size: usize, align: usize) -> *mut c_void {
        // SAFETY: passed on.
        let place = unsafe { (self.allocate)(size, align) };
        if place.is_null() {
            std::process::abort();
        }
        place
    }

    /// # Safety
    /// Phoenix has to take it over.
    unsafe fn text(&self, text: &str) -> Text {
        // SAFETY: the memory is as large as `Text::shared` wants it.
        unsafe {
            let place = self.allocate(Text::shared_size(text.len()), align_of::<usize>());
            Text::shared(text, place.cast())
        }
    }
}

/// Called if the app goes before it came to the toast. Its text is then left where it is.
unsafe extern "C-unwind" fn forget(_: *mut c_void) {}

/// # Safety
/// `this` must be a [`Job`], and `app` Phoenix's app, on its thread. Phoenix frees the box.
unsafe extern "C-unwind" fn run(this: *mut c_void, app: *mut c_void) {
    // SAFETY: the caller's promise.
    unsafe { (this.cast::<Job>().read())(app) }
}

/// # Safety
/// `this` must be a [`Later`] that is not used afterwards, and `app` Phoenix's app, on its thread. Phoenix frees
/// the box.
unsafe extern "C-unwind" fn show(this: *mut c_void, app: *mut c_void) {
    let Some(parts) = PARTS.get() else { return };
    let mut toast = RawToast(MaybeUninit::zeroed());
    // SAFETY: the same calls as Phoenix's own. Each takes over what it is given, so nothing is dropped here.
    unsafe {
        let Later {
            text,
            level,
            seconds,
            nanoseconds,
        } = this.cast::<Later>().read();
        (parts.new)(&mut toast, &text);
        toast.0.as_mut_ptr().cast::<u8>().add(LEVEL).write(level);
        (parts.show)(&ALL, app, &mut toast, seconds, nanoseconds);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn toast(title: &str) -> Toast {
        Toast::new(Level::Info, title)
    }

    #[test]
    fn one_after_the_other_and_not_too_many() {
        let start = Instant::now();
        let mut queue = Queue::new();
        assert_eq!(queue.next(start), None);
        for n in 0..ROOM + 2 {
            queue.add(toast(&n.to_string()), start);
        }
        assert_eq!(queue.waiting.len(), ROOM);
        // The oldest had to go.
        assert_eq!(queue.next(start).unwrap().title, "2");
        assert_eq!(queue.next(start + Duration::from_secs(5)), None);
        let later = start + Duration::from_secs(6);
        assert_eq!(queue.next(later).unwrap().title, "3");
    }

    #[test]
    fn old_news_is_not_shown() {
        let start = Instant::now();
        let mut queue = Queue::new();
        queue.add(toast("old"), start);
        queue.add(toast("new"), start + STALE / 2);
        assert!(queue.is_due(start));
        assert_eq!(queue.next(start + STALE).unwrap().title, "new");
        queue.add(toast("last"), start + STALE);
        assert!(!queue.is_due(start + STALE * 3));
        assert!(queue.waiting.is_empty());
    }

    #[test]
    fn a_window_has_to_be_there_for_a_while() {
        let start = Instant::now();
        let mut seen = Seen::new();
        assert!(!seen.update(Vec::new(), start));
        assert!(!seen.update(vec![(1, 1)], start + SETTLED));
        assert!(seen.update(vec![(1, 1)], start + SETTLED * 2));
        // Closed to the tray, and opened again.
        assert!(!seen.update(Vec::new(), start + SETTLED * 3));
        assert!(!seen.update(vec![(1, 1)], start + SETTLED * 4));
    }

    /// As in Phoenix, where the window's own procedure is not the one of its class.
    #[test]
    fn a_window_with_another_procedure_is_found() {
        use windows::Win32::Foundation::LRESULT;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_WNDPROC, SetWindowLongPtrW,
            WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP, WS_VISIBLE,
        };
        use windows::core::w;

        unsafe extern "system" fn other(a: HWND, b: u32, c: WPARAM, d: LPARAM) -> LRESULT {
            // SAFETY: passed on.
            unsafe { DefWindowProcW(a, b, c, d) }
        }
        let mut inner = vec![0usize; NUMBER / size_of::<usize>() + 1];
        inner[NUMBER / size_of::<usize>()] = 77;
        let data = Box::new(inner.as_ptr().expose_provenance());
        // SAFETY: a window without a size, of this thread, which goes before what it points to does.
        unsafe {
            let window = CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                w!("STATIC"),
                w!(""),
                WS_POPUP | WS_VISIBLE,
                0,
                0,
                0,
                0,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            let procedure = GetClassLongPtrW(window, GCLP_WNDPROC);
            let data = (&raw const *data).expose_provenance().cast_signed();
            SetWindowLongPtrW(window, GWLP_USERDATA, data);
            SetWindowLongPtrW(window, GWLP_WNDPROC, other as *const () as isize);
            assert_ne!(
                GetWindowLongPtrW(window, GWLP_WNDPROC).cast_unsigned(),
                procedure
            );
            let found = find_windows(procedure);
            DestroyWindow(window).unwrap();
            assert_eq!(found, [(window.0.addr().cast_signed(), 77)]);
        }
    }

    #[test]
    fn one_text_for_all() {
        let mut toast = toast("Title");
        assert_eq!((text(&toast).as_str(), level(&toast)), ("Title", 0));
        toast.body = Some("body".into());
        toast.level = Level::Warn;
        assert_eq!(text(&toast), "Warning: Title: body");
        toast.level = Level::Error;
        assert_eq!((text(&toast).as_str(), level(&toast)), ("Title: body", 2));
    }

    /// What Phoenix gets, with functions of the test in the place of its own.
    #[test]
    fn a_toast_is_left_for_the_app() {
        use std::cell::{Cell, RefCell};
        thread_local! {
            static LATER_CALL: RefCell<Option<(usize, *mut c_void, *const LaterTable)>> = const { RefCell::new(None) };
            static FLUSHED: Cell<usize> = const { Cell::new(0) };
            static SHOWN: RefCell<Vec<(String, u8, u64, u32)>> = const { RefCell::new(Vec::new()) };
        }
        unsafe extern "C-unwind" fn allocate(size: usize, align: usize) -> *mut c_void {
            assert_eq!(align, 8);
            vec![0u64; size.div_ceil(8)].leak().as_mut_ptr().cast()
        }
        unsafe extern "C-unwind" fn defer(
            app: *mut c_void,
            it: *mut c_void,
            table: *const LaterTable,
        ) {
            LATER_CALL.set(Some((app.addr(), it, table)));
        }
        unsafe extern "C-unwind" fn new(out: *mut RawToast, text: *const Text) -> *mut RawToast {
            // SAFETY: the place for the text in a toast.
            unsafe { out.cast::<u8>().add(0x48).cast::<Text>().write(text.read()) };
            out
        }
        unsafe extern "C-unwind" fn shown(
            windows: *const Windows,
            _: *mut c_void,
            toast: *mut RawToast,
            seconds: u64,
            nanoseconds: u32,
        ) {
            // SAFETY: made by the functions above.
            unsafe {
                assert_eq!((*windows).kind, 0);
                assert_eq!((*windows).account, [0; 2]);
                let toast = toast.cast::<u8>();
                let text = toast.add(0x48).cast::<Text>().read();
                assert!(text.is_shared());
                let bytes = std::slice::from_raw_parts(text.start.add(16), text.len);
                let text = String::from_utf8(bytes.to_vec()).unwrap();
                let level = toast.add(LEVEL).read();
                SHOWN.with_borrow_mut(|all| all.push((text, level, seconds, nanoseconds)));
            }
        }
        unsafe extern "C-unwind" fn original(_: *mut c_void) {
            FLUSHED.set(FLUSHED.get() + 1);
        }
        let parts = Parts {
            new,
            show: shown,
            defer,
            allocate,
            window_procedure: None,
        };
        assert!(PARTS.set(parts).is_ok());
        FLUSH.store(original as Flush as *mut c_void, Ordering::Release);
        queue().add(
            Toast {
                duration_ms: 2_500,
                ..Toast::new(Level::Success, "Saved")
            },
            Instant::now(),
        );
        let app = std::ptr::without_provenance_mut::<c_void>(0x10);
        // SAFETY: the functions of the test take this.
        let flush = || unsafe { flush(app) };
        // The thread has not asked for it yet.
        flush();
        assert!(LATER_CALL.take().is_none());
        WANTED.store(true, Ordering::Release);
        flush();
        // Not before the app comes to it.
        assert!(SHOWN.with_borrow(Vec::is_empty));
        let (given, later, table) = LATER_CALL.take().unwrap();
        assert_eq!(given, app.addr());
        // SAFETY: as Rust calls a box with a closure.
        unsafe { ((*table).call_once)(later, app) };
        assert_eq!(SHOWN.take(), [("Saved".to_owned(), 1, 2, 500_000_000)]);
        // Nothing else is waiting.
        WANTED.store(true, Ordering::Release);
        flush();
        assert!(LATER_CALL.take().is_none());
        assert_eq!(FLUSHED.get(), 3);

        // Other parts leave their work in the same way, each only once at a time.
        thread_local!(static DONE: Cell<usize> = const { Cell::new(0) });
        unsafe fn job(app: *mut c_void) {
            DONE.set(DONE.get() + app.addr());
        }
        on_ui_thread(job);
        on_ui_thread(job);
        flush();
        assert_eq!(DONE.get(), 0);
        let (_, later, table) = LATER_CALL.take().unwrap();
        // SAFETY: as above.
        unsafe { ((*table).call_once)(later, app) };
        assert_eq!(DONE.get(), app.addr());
        flush();
        assert!(LATER_CALL.take().is_none());
    }
}
