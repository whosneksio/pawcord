//! Hooks in Phoenix's own functions.
//!
//! They have to be in before Phoenix runs. The addresses come from the cache of an earlier search, or from a
//! short one now. If that takes too long, a search in the background is for the next start.

use std::path::Path;
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant};

use pawcord_hooks::{OffsetCache, ResolutionPlan, Resolved, TargetReport, TargetState};
use pawcord_plugin_api::bridge::Mode;
use pawcord_plugin_api::native::{NativeReport, NativeStatus, NativeTarget, Source};
use pawcord_scanner::{PeImage, Scanner};

use crate::tabs::{Part, Report};

/// How the native parts went in, for the page.
pub static REPORT: OnceLock<Report> = OnceLock::new();

const CACHE_FILE: &str = r"state\offsets-cache.json";
/// What the functions looked like in the build that they were read from, to know them again in a later one. The
/// test `the_shapes_are_up_to_date` writes it.
const SHAPES: &str = include_str!("shapes.txt");
/// Phoenix waits meanwhile.
const SHORT_SEARCH: Duration = Duration::from_secs(2);
const LONG_SEARCH: Duration = Duration::from_secs(120);

/// All functions wanted, with their detours. A feature adds its targets here.
fn plan() -> ResolutionPlan {
    let mut targets = crate::deleted::targets();
    targets.extend(crate::page::targets());
    targets.extend(crate::sidebar::targets());
    targets.extend(crate::toasts::targets());
    targets.extend(crate::quick::targets());
    targets.extend(crate::editor::targets());
    targets.extend(crate::editor::dialog::targets());
    targets.extend(crate::editor::form::targets());
    ResolutionPlan::new(targets).with_shapes(SHAPES)
}

/// Errors stay in here: whatever happens to native features, the plugins of the proxy go on. `parts` are the
/// hooks that are in already, for the page. `shown` is for the launcher's window.
pub fn start(
    image: &PeImage,
    folder: &Path,
    mode: Mode,
    mut parts: Vec<Part>,
    shown: &mut NativeReport,
) {
    if mode == Mode::Bare {
        let why =
            "Safe Mode without native features: the last start in Safe Mode did not go well either";
        tracing::warn!("{why}");
        shown.note = Some(why.to_owned());
        return;
    }
    let mut plan = plan();
    if plan.is_empty() {
        return;
    }
    let build = image.build_id();
    let cache = OffsetCache::new(folder.join(CACHE_FILE), build, plan.key());
    let started = Instant::now();
    let cached = cache.read().unwrap_or_default();
    let mut resolved = plan.from_cache(&Scanner::new(image), &cached.offsets);
    let mut search_later = false;
    let mut source = Source::Cache;
    // Also if one of the addresses did not lead to its function.
    if !cached.complete || resolved.len() < cached.offsets.len() {
        source = Source::Scan;
        (resolved, search_later) = search(image, SHORT_SEARCH, &cache, resolved);
    }
    let mut notes = Vec::new();
    let changed = plan.changed(&Scanner::new(image), &resolved);
    if !changed.is_empty() {
        tracing::warn!(
            ?changed,
            "functions that are not as expected, but close to it"
        );
        notes.push(format!(
            "this Phoenix is new to pawcord: {} functions changed a little and are used anyway",
            changed.len()
        ));
    }
    if mode.is_safe() {
        // The search was for all of them, so that the next normal start finds the cache as it wants it.
        plan.retain(in_safe_mode);
        notes.push("Safe Mode: only the settings pages of the native features".to_owned());
    }
    // SAFETY: just resolved in this image, which is the running program.
    unsafe {
        crate::page::prepare(image, &resolved, folder);
        crate::sidebar::prepare(image, &resolved);
        crate::toasts::prepare(image, &resolved);
        crate::quick::prepare(image, &resolved);
        crate::editor::prepare(image, &resolved);
        crate::editor::dialog::prepare(image, &resolved);
        crate::editor::form::prepare(image, &resolved);
    }
    // SAFETY: just resolved in this image, and `plan` pairs each target with a detour made for it.
    let report = unsafe { plan.install(image, &resolved) };
    let took = started.elapsed();
    tracing::info!(
        features_on = ?report.features_on,
        features_off = ?report.features_off,
        ?took,
        ?source,
        "native features"
    );
    shown.took_ms = took.as_millis() as u64;
    shown.source = Some(source);
    shown
        .targets
        .extend(report.targets.iter().map(shown_target));
    shown.off = report
        .features_off
        .iter()
        .map(|(feature, why)| ((*feature).to_owned(), why.clone()))
        .collect();
    if search_later {
        notes.push("still searching, for the next start of Phoenix".to_owned());
    }
    if !notes.is_empty() {
        shown.note = Some(notes.join("; "));
    }
    let is_on = |feature| report.features_on.contains(&feature);
    // The rows would lead to a page that isn't ours.
    if is_on(crate::page::FEATURE) && is_on(crate::sidebar::FEATURE) {
        crate::sidebar::turn_on();
    }
    if is_on(crate::toasts::FEATURE) {
        crate::toasts::turn_on(folder);
        // Quick CSS comes to the UI thread through the hook for toasts.
        if is_on(crate::quick::FEATURE) {
            crate::quick::turn_on(folder);
            if is_on(crate::page::FEATURE) && is_on(crate::editor::FEATURE) {
                crate::editor::turn_on();
                if is_on(crate::editor::dialog::FEATURE) {
                    crate::editor::dialog::turn_on();
                    if is_on(crate::editor::form::FEATURE) {
                        crate::editor::form::turn_on();
                    }
                }
            }
        }
    }
    parts.extend(report.features_on.iter().map(|name| Part {
        name,
        problem: None,
    }));
    parts.extend(report.features_off.into_iter().map(|(name, why)| Part {
        name,
        problem: Some(why),
    }));
    let build = format!("{:016x}", build.0);
    let _ = REPORT.set(Report {
        build,
        parts,
        safe: mode.is_safe(),
    });

    if !search_later {
        return;
    }
    let spawned =
        thread::Builder::new()
            .name("pawcord".into())
            .spawn(move || match PeImage::current() {
                Ok(image) => drop(search(&image, LONG_SEARCH, &cache, resolved)),
                Err(error) => tracing::warn!(%error, "nothing to search"),
            });
    if let Err(error) = spawned {
        tracing::warn!(%error, "no thread for the search");
    }
}

/// What Safe Mode shows itself with, and the way out of it.
fn in_safe_mode(feature: &str) -> bool {
    [crate::page::FEATURE, crate::sidebar::FEATURE].contains(&feature)
}

fn shown_target(target: &TargetReport) -> NativeTarget {
    NativeTarget {
        name: target.id.to_owned(),
        rva: target.at.map(|at| at.0),
        size: Some(target.size),
        status: match target.state {
            TargetState::Hooked => NativeStatus::Hooked,
            TargetState::Resolved => NativeStatus::Resolved,
            TargetState::LeftOut => NativeStatus::Fallback,
            TargetState::Unused => NativeStatus::Disabled,
            TargetState::Missing => NativeStatus::Missing,
        },
    }
}

/// Adds what is not `known`. Those stay as they are: the hooked ones no longer look as expected. Also says
/// whether there was not enough time.
fn search(
    image: &PeImage,
    limit: Duration,
    cache: &OffsetCache,
    known: Resolved,
) -> (Resolved, bool) {
    let started = Instant::now();
    let plan = plan();
    let mut found = plan.search_except(&Scanner::with_deadline(image, started + limit), &known);
    found.extend(known);
    let cut_short = found.len() < plan.len() && started.elapsed() >= limit;
    if let Err(error) = cache.write(&found, !cut_short) {
        tracing::warn!(%error, "could not keep the addresses");
    }
    (found, cut_short)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use iced_x86::{Decoder, DecoderOptions, Mnemonic, OpKind, Register};

    use super::*;

    /// To see after an update of Phoenix what has to be looked at again. Set `PHOENIX` to its `Discord.exe`.
    #[test]
    #[ignore = "needs an installed Phoenix"]
    fn every_function_is_in_this_phoenix() {
        let image = PeImage::from_file(&phoenix()).unwrap();
        let started = Instant::now();
        let found = plan().search(&Scanner::new(&image));
        println!("{} functions in {:?}", found.len(), started.elapsed());
        let all = crate::deleted::targets()
            .into_iter()
            .chain(crate::page::targets())
            .chain(crate::sidebar::targets())
            .chain(crate::toasts::targets())
            .chain(crate::quick::targets())
            .chain(crate::editor::targets())
            .chain(crate::editor::dialog::targets())
            .chain(crate::editor::form::targets());
        let lost: Vec<_> = all
            .map(|t| t.id)
            .filter(|id| !found.contains_key(id))
            .collect();
        assert!(lost.is_empty(), "{lost:?}");
        assert!(crate::page::find_style(&image, found["ui_gap"]).is_some());
        assert_eq!(crate::quick::own_palettes(&image).unwrap().len(), 4);
        // What is known already is not searched for again.
        assert!(
            plan()
                .search_except(&Scanner::new(&image), &found)
                .is_empty()
        );
        let mut known = found.clone();
        let one = known.remove("quick_table").unwrap();
        let rest = plan().search_except(&Scanner::new(&image), &known);
        assert_eq!(rest.into_iter().collect::<Vec<_>>(), [("quick_table", one)]);
        // The next start takes them from the cache.
        let cached = found
            .iter()
            .map(|(id, at)| ((*id).to_owned(), *at))
            .collect();
        assert_eq!(plan().from_cache(&Scanner::new(&image), &cached), found);
    }

    fn phoenix() -> Vec<u8> {
        std::fs::read(std::env::var("PHOENIX").unwrap()).unwrap()
    }

    /// Once all functions are found as expected in a new Phoenix, set `PAWCORD_WRITE_SHAPES` for this to write
    /// the file.
    #[test]
    #[ignore = "needs an installed Phoenix"]
    fn the_shapes_are_up_to_date() {
        let image = PeImage::from_file(&phoenix()).unwrap();
        let shapes = plan().describe(&Scanner::new(&image));
        if std::env::var_os("PAWCORD_WRITE_SHAPES").is_some() {
            let file = concat!(env!("CARGO_MANIFEST_DIR"), "/src/shapes.txt");
            std::fs::write(file, shapes).unwrap();
            return;
        }
        let same = shapes == SHAPES.replace("\r\n", "\n");
        assert!(same, "set PAWCORD_WRITE_SHAPES to write them");
    }

    /// As a compiler might: moves what is in the stack frame, and takes out every 40th copy between
    /// registers.
    fn recompiled(code: &mut [u8]) {
        let copy = code.to_vec();
        let mut decoder = Decoder::with_ip(64, &copy, 0, DecoderOptions::NONE);
        let mut copies = 0;
        while decoder.can_decode() {
            let instruction = decoder.decode();
            let (start, end) = (instruction.ip() as usize, instruction.next_ip() as usize);
            let offsets = decoder.get_constant_offsets(&instruction);
            if instruction.memory_base() == Register::RSP
                && offsets.displacement_size() == 1
                && (0x20..0x38).contains(&instruction.memory_displacement64())
            {
                code[start + offsets.displacement_offset()] ^= 8;
            }
            if instruction.mnemonic() == Mnemonic::Mov
                && instruction.op0_kind() == OpKind::Register
                && instruction.op1_kind() == OpKind::Register
            {
                copies += 1;
                if copies % 40 == 20 {
                    code[start..end].fill(0x90);
                }
            }
        }
    }

    /// There is no second Phoenix to try an update with, so this changes the code of the installed one, in
    /// memory only.
    #[test]
    #[ignore = "needs an installed Phoenix"]
    fn changed_functions_are_found_and_lost_ones_are_not_made_up() {
        let file = phoenix();
        let image = PeImage::from_file(&file).unwrap();
        let known = plan().search(&Scanner::new(&image));
        let ranges: BTreeSet<_> = known
            .values()
            // None for leaf functions, which have to stay as they are.
            .filter_map(|at| image.function_containing(*at))
            .map(|function| (function.start.0, function.end.0))
            .collect();
        // Where the code starts in the file, by one function that is there only once.
        let render = image
            .function_containing(known["phoenix_page_render"])
            .unwrap();
        let code = image.bytes(render.start.0..render.end.0).unwrap();
        let mut places = memchr::memmem::find_iter(&file, code);
        let shift = render.start.0 as usize - places.next().unwrap();
        assert_eq!(places.next(), None);
        let with = |change: fn(&mut [u8])| {
            let mut file = file.clone();
            for (start, end) in &ranges {
                change(&mut file[*start as usize - shift..*end as usize - shift]);
            }
            PeImage::from_file(&file).unwrap()
        };

        let new = with(recompiled);
        let scanner = Scanner::new(&new);
        let started = Instant::now();
        let found = plan().search(&scanner);
        let changed = plan().changed(&scanner, &found);
        println!(
            "{} of {} found in {:?}, {} of them changed",
            found.len(),
            known.len(),
            started.elapsed(),
            changed.len()
        );
        let lost: Vec<_> = known.keys().filter(|id| !found.contains_key(*id)).collect();
        println!("lost: {lost:?}");
        println!("changed: {changed:?}");
        for (id, at) in &found {
            assert_eq!(known[id], *at, "{id}");
        }
        assert!(changed.len() >= 10);
        // The next start believes the cache.
        let cached = found
            .iter()
            .map(|(id, at)| ((*id).to_owned(), *at))
            .collect();
        assert_eq!(plan().from_cache(&scanner, &cached), found);

        let gone = with(|code| code.fill(0xcc));
        let made_up = plan().search(&Scanner::new(&gone));
        // The leaf functions are still there.
        for (id, at) in &made_up {
            assert_eq!(known[id], *at, "{id}");
            assert!(image.function_containing(*at).is_none(), "{id}");
        }
    }
}
