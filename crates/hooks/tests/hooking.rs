//! Hooks functions of the test program itself.

use std::ffi::c_void;
use std::hint::black_box;
use std::ptr::{NonNull, null_mut};
use std::sync::atomic::{AtomicPtr, AtomicU32, Ordering};

use pawcord_hooks::{Detour, IatHook, OffsetCache, ResolutionPlan, Strategy, Target, TargetState};
use pawcord_scanner::{Fingerprint, PeImage, Rva, Scanner, Tolerance};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;

const MARK: &str = "the text of the function that gets a detour";

#[inline(never)]
extern "C-unwind" fn target(n: u32) -> u32 {
    println!("{} {n}", black_box(MARK));
    if n == 99 {
        panic!("through the detour");
    }
    n + 1
}

#[inline(never)]
fn calls_target(n: u32) -> u32 {
    println!("calling");
    target(n) + 1
}

static TARGET: AtomicPtr<c_void> = AtomicPtr::new(null_mut());

extern "C-unwind" fn detour(n: u32) -> u32 {
    // SAFETY: MinHook's copy of the start of `target`.
    let original = unsafe {
        std::mem::transmute::<*mut c_void, extern "C-unwind" fn(u32) -> u32>(
            TARGET.load(Ordering::Acquire),
        )
    };
    original(n) * 100
}

fn plan(expected: Fingerprint) -> ResolutionPlan {
    let hook = || Detour {
        replacement: NonNull::new(detour as *mut c_void).unwrap(),
        original: &TARGET,
    };
    // Spelled differently here, since naming MARK would make this function a second user of it. It stands
    // alone, since a fingerprint that is found would hide a search for the text that fails.
    let text = "the_text_of_the_function_that_gets_a_detour"
        .replace('_', " ")
        .leak();
    let strategies = vec![Strategy::StringUser(text)];
    let missing = Fingerprint { size: 5, hash: 5 };
    ResolutionPlan::new(vec![
        Target {
            id: "good",
            feature: "works",
            required: true,
            strategies,
            expected,
            tolerance: Tolerance::SameLayout,
            detour: Some(hook()),
        },
        Target {
            id: "extra",
            feature: "works",
            required: false,
            strategies: vec![Strategy::Fingerprint],
            expected: missing,
            tolerance: Tolerance::SameLayout,
            detour: None,
        },
        Target {
            id: "gone",
            feature: "broken",
            required: true,
            strategies: vec![Strategy::Fingerprint],
            expected: missing,
            tolerance: Tolerance::SameLayout,
            detour: Some(hook()),
        },
    ])
}

#[test]
fn a_plan_installs_what_fits_and_leaves_out_the_rest() {
    let image = PeImage::current().unwrap();
    let scanner = Scanner::new(&image);
    let start = Rva((target as *const () as usize - image.base() as usize) as u32);
    let expected = scanner
        .fingerprint(image.function_containing(start).unwrap())
        .unwrap();

    let found = plan(expected).search(&scanner);
    assert_eq!(found.iter().collect::<Vec<_>>(), [(&"good", &start)]);

    // The same function, through the one that calls it.
    let caller = Rva((calls_target as *const () as usize - image.base() as usize) as u32);
    let calls = scanner.xrefs_to(start).unwrap();
    let call = calls.iter().find(|call| call.function.start == caller);
    let through = Strategy::CalledBy {
        caller: scanner
            .fingerprint(image.function_containing(caller).unwrap())
            .unwrap(),
        at: call.unwrap().instruction.0 - caller.0,
    };
    let only = |expected| {
        ResolutionPlan::new(vec![Target {
            id: "called",
            feature: "called",
            required: true,
            strategies: vec![through.clone()],
            expected,
            tolerance: Tolerance::SameLayout,
            detour: None,
        }])
        .search(&scanner)
    };
    assert_eq!(only(expected).get("called"), Some(&start));
    assert!(only(Fingerprint { size: 5, hash: 5 }).is_empty());

    // Its code is not as expected, but its shape is. The text still leads to it.
    let shapes = plan(expected).describe(&scanner);
    assert_eq!(shapes.lines().count(), 1);
    let before = Fingerprint {
        size: expected.size,
        hash: 7,
    };
    let shapes = shapes.replace(&format!("{:016x}", expected.hash), &format!("{:016x}", 7));
    assert!(plan(before).search(&scanner).is_empty());
    let changed = plan(before).with_shapes(&shapes);
    assert_ne!(changed.key(), plan(before).key());
    assert_eq!(changed.search(&scanner), found);
    assert_eq!(changed.changed(&scanner, &found), ["good"]);
    assert!(plan(expected).changed(&scanner, &found).is_empty());

    let file = std::env::temp_dir().join(format!("pawcord-cache-{}", std::process::id()));
    let cache = |plan: ResolutionPlan| OffsetCache::new(file.clone(), image.build_id(), plan.key());
    cache(plan(expected)).write(&found, true).unwrap();
    let mut cached = cache(plan(expected)).read().unwrap().offsets;
    assert_eq!(plan(expected).from_cache(&scanner, &cached), found);
    // With another idea of what a function looks like, or fewer functions, it is another plan.
    let other = Fingerprint {
        size: expected.size,
        hash: 1,
    };
    assert_eq!(cache(plan(other)).read(), None);
    let mut fewer = plan(expected);
    fewer.retain(|feature| feature != "broken");
    assert_eq!((fewer.len(), cache(fewer).read()), (2, None));
    std::fs::remove_file(&file).unwrap();

    // The same program in another place: what is in the cache counts from there.
    let program = std::fs::read(std::env::current_exe().unwrap()).unwrap();
    let elsewhere = PeImage::from_file(&program).unwrap();
    assert_ne!(elsewhere.base(), image.base());
    let there = plan(expected).from_cache(&Scanner::new(&elsewhere), &cached);
    assert_eq!(there, found);
    assert_eq!(
        elsewhere.address(there["good"]) as usize - elsewhere.base() as usize,
        image.address(start) as usize - image.base() as usize
    );
    // An address that no longer leads to the function is not believed.
    cached.insert("good".into(), Rva(start.0 + 1));
    assert!(plan(expected).from_cache(&scanner, &cached).is_empty());

    assert_eq!((target(1), calls_target(1)), (2, 3));
    // SAFETY: `detour` has the signature of `target`.
    let report = unsafe { plan(expected).install(&image, &found) };
    assert_eq!(report.features_on, ["works"]);
    assert_eq!(report.features_off[0].0, "broken");
    let states: Vec<_> = report
        .targets
        .iter()
        .map(|t| (t.id, t.at, t.state))
        .collect();
    assert_eq!(
        states,
        [
            ("gone", None, TargetState::Missing),
            ("good", Some(start), TargetState::Hooked),
            ("extra", None, TargetState::LeftOut),
        ]
    );
    assert_eq!(
        black_box(target as extern "C-unwind" fn(u32) -> u32)(1),
        200
    );
    // A panic of the program passes through the detour to whoever catches it.
    let caught =
        std::panic::catch_unwind(|| black_box(target as extern "C-unwind" fn(u32) -> u32)(99));
    assert!(caught.is_err());
}

static REAL: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static CALLS: AtomicU32 = AtomicU32::new(0);

type GetModule = unsafe extern "system" fn(*const u16) -> HMODULE;

unsafe extern "system" fn counting(name: *const u16) -> HMODULE {
    CALLS.fetch_add(1, Ordering::Relaxed);
    // SAFETY: the real function, with its own argument.
    unsafe { std::mem::transmute::<*mut c_void, GetModule>(REAL.load(Ordering::Acquire))(name) }
}

#[test]
fn an_import_is_replaced() {
    let image = PeImage::current().unwrap();
    // SAFETY: only asks for the program's own address.
    let ask = || unsafe { GetModuleHandleW(None) }.unwrap();
    let before = ask();
    let detour = NonNull::new(counting as *mut c_void).unwrap();
    // SAFETY: `counting` has the signature of GetModuleHandleW.
    let hook =
        unsafe { IatHook::install(&image, "kernel32.dll", "GetModuleHandleW", detour, &REAL) };
    hook.unwrap();
    let calls = CALLS.load(Ordering::Relaxed);
    assert_eq!(ask(), before);
    assert!(CALLS.load(Ordering::Relaxed) > calls);
    // SAFETY: as above; there is no such import, so nothing is changed.
    let missing = unsafe { IatHook::install(&image, "kernel32.dll", "Nothing", detour, &REAL) };
    assert!(missing.is_err());
}
