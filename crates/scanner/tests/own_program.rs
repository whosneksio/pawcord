//! Scans the test program itself, loaded and as a file.

use std::hint::black_box;

use pawcord_scanner::{PeImage, Rva, ScanError, Scanner, Tolerance, Wanted};

const MARK: &str = "a text that only one function of this program uses";

#[inline(never)]
fn marked(n: usize) -> usize {
    // Two prints, so that the function is large enough to have unwind data.
    let text = black_box(MARK);
    println!("{text} {n}");
    println!("{n}");
    text.len() + n
}

#[inline(never)]
fn caller(n: usize) -> usize {
    println!("calling");
    marked(n) + 1
}

fn rva(image: &PeImage, function: usize) -> Rva {
    Rva((function - image.base() as usize) as u32)
}

fn file() -> PeImage {
    PeImage::from_file(&std::fs::read(std::env::current_exe().unwrap()).unwrap()).unwrap()
}

#[test]
fn a_string_leads_to_its_function_and_that_to_its_caller() {
    // Spelled differently here, since naming MARK would make this function a second user of it.
    let text = "a_text_that_only_one_function_of_this_program_uses".replace('_', " ");
    assert_eq!(caller(1), text.len() + 2);
    let image = PeImage::current().unwrap();
    let scanner = Scanner::new(&image);
    let function = image
        .function_containing(rva(&image, marked as *const () as usize))
        .unwrap();
    assert_eq!(function.start, rva(&image, marked as *const () as usize));

    assert_eq!(scanner.find_user_of_string(&text), Ok(function));

    let callers = scanner.xrefs_to(function.start).unwrap();
    let expected = image
        .function_containing(rva(&image, caller as *const () as usize))
        .unwrap();
    assert!(
        callers.iter().any(|user| user.function == expected),
        "{callers:?} {expected:?}"
    );
    let call = callers.iter().find(|user| user.function == expected);
    let call = call.unwrap().instruction;
    assert_eq!(scanner.call_target(call), Ok(function.start));
    assert_eq!(scanner.lea_target(call), Err(ScanError::NotFound));
    assert_eq!(scanner.call_target(Rva(u32::MAX)), Err(ScanError::Outside));

    let loads = scanner
        .xrefs_to(scanner.find_string(&text).unwrap())
        .unwrap();
    let load = loads
        .iter()
        .find(|user| user.function == function)
        .unwrap()
        .instruction;
    assert_eq!(scanner.call_target(load), Err(ScanError::NotFound));
    let print = scanner.fingerprint(function).unwrap();
    let at = load.0 - function.start.0;
    let find = |text: &str| scanner.find_fingerprint_with_text(print, at, text);
    assert_eq!(find(&text), Ok(function.start));
    assert_eq!(find("another text"), Err(ScanError::NotFound));
}

#[test]
fn fingerprints_do_not_depend_on_where_the_image_is() {
    let (loaded, file) = (PeImage::current().unwrap(), file());
    assert_eq!(loaded.build_id(), file.build_id());
    let (here, there) = (Scanner::new(&loaded), Scanner::new(&file));
    let functions: Vec<_> = loaded.fragments().collect();
    assert!(functions.len() > 500);
    for function in functions {
        assert_eq!(
            here.fingerprint(function),
            there.fingerprint(function),
            "{function:?}"
        );
    }
    let marked = loaded
        .function_containing(rva(&loaded, marked as *const () as usize))
        .unwrap();
    let print = here.fingerprint(marked).unwrap();
    assert_eq!(there.find_fingerprint(print), Ok(marked.start));
}

#[test]
fn shapes_do_not_depend_on_where_the_image_is() {
    let (loaded, file) = (PeImage::current().unwrap(), file());
    let (here, there) = (Scanner::new(&loaded), Scanner::new(&file));
    let shapes: Vec<_> = loaded
        .fragments()
        .filter(|function| function.size() > 0x400)
        .map(|function| (function.start, here.shape(function).unwrap()))
        .take(50)
        .collect();
    let wanted: Vec<_> = shapes
        .iter()
        .map(|(_, shape)| Wanted {
            shape,
            tolerance: Tolerance::SameLayout,
            text: None,
        })
        .collect();
    let mut right = 0;
    for (found, (at, _)) in there.find_similar(&wanted).iter().zip(&shapes) {
        // Two may be alike, but one must not be taken for another.
        assert!(found.is_err() || *found == Ok(*at), "{found:?} {at:?}");
        right += usize::from(found.is_ok());
    }
    assert!(right > shapes.len() / 2, "{right} of {}", shapes.len());
}

#[test]
fn split_functions_lead_back_to_their_start() {
    let image = PeImage::current().unwrap();
    for fragment in image.fragments() {
        let function = image.function_containing(fragment.start).unwrap();
        assert_eq!(image.function_containing(function.start), Some(function));
    }
    assert_eq!(image.function_containing(Rva(0)), None);
    assert_eq!(image.function_containing(Rva(u32::MAX)), None);
}

#[test]
fn imports_and_exports() {
    let image = PeImage::current().unwrap();
    let slot = image
        .import_slot("KERNEL32.DLL", "GetModuleHandleW")
        .unwrap();
    assert_ne!(image.read::<u64>(slot).unwrap(), 0);
    assert_eq!(image.import_slot("kernel32.dll", "NoSuchFunction"), None);
    assert_eq!(image.import_slot("nosuch.dll", "GetModuleHandleW"), None);
    let kernel = std::fs::read(r"C:\Windows\System32\version.dll").unwrap();
    let kernel = PeImage::from_file(&kernel).unwrap();
    assert!(kernel.export("GetFileVersionInfoSizeW").is_some());
    assert_eq!(kernel.export("NoSuchFunction"), None);
}

#[test]
fn time_limits_and_bad_files() {
    let image = PeImage::current().unwrap();
    let late = Scanner::with_deadline(
        &image,
        std::time::Instant::now() - std::time::Duration::from_secs(1),
    );
    assert_eq!(late.xrefs_to(Rva(0x1000)), Err(ScanError::TimedOut));
    let file = std::fs::read(std::env::current_exe().unwrap()).unwrap();
    for cut in [0, 1, 2, 63, 64, 200, 400, 5000] {
        assert!(PeImage::from_file(&file[..cut]).is_err(), "{cut}");
    }
}
