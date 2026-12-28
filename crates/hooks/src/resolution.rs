use std::collections::BTreeMap;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicPtr, AtomicUsize, Ordering};

use pawcord_scanner::{
    Fingerprint, FunctionRange, Pattern, PeImage, Rva, ScanError, Scanner, Shape, Tolerance, Wanted,
};

use crate::{HookError, InlineHook};

/// A name of our own for a function of Phoenix's.
pub type TargetId = &'static str;

/// A way to find a function.
#[derive(Debug, Clone)]
pub enum Strategy {
    /// Its code is as it was, wherever it is now.
    Fingerprint,
    /// Bytes somewhere inside it.
    Pattern(Pattern),
    /// What another function calls, `at` bytes after its start. For small ones that the program has several
    /// identical copies of.
    CalledBy { caller: Fingerprint, at: u32 },
    /// Its code is as it was, and it loads this text `at` bytes after its start.
    FingerprintWithText { at: u32, text: &'static str },
    /// The only function that uses this text.
    StringUser(&'static str),
}

pub struct Detour {
    pub replacement: NonNull<c_void>,
    pub original: &'static AtomicPtr<c_void>,
}

// SAFETY: the address of a function, which is only passed on, and a reference that may be shared.
unsafe impl Sync for Detour {}

/// A function that a feature needs.
pub struct Target {
    pub id: TargetId,
    pub feature: &'static str,
    /// Without it, nothing of the feature is installed.
    pub required: bool,
    /// All are tried. Those that find something have to agree.
    pub strategies: Vec<Strategy>,
    /// What the function was in the build that it was read from.
    pub expected: Fingerprint,
    /// How much of it may have changed since. More than that, and our idea of it may be wrong too, so it is
    /// not used. Without a shape in [`ResolutionPlan::with_shapes`], nothing may.
    pub tolerance: Tolerance,
    /// `None` for one that is only called.
    pub detour: Option<Detour>,
}

pub type Resolved = BTreeMap<TargetId, Rva>;

#[derive(Debug, Default)]
pub struct InstallReport {
    pub features_on: Vec<&'static str>,
    pub features_off: Vec<(&'static str, String)>,
    /// All of the plan, one feature after the other.
    pub targets: Vec<TargetReport>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetReport {
    pub id: TargetId,
    pub at: Option<Rva>,
    pub size: u32,
    pub state: TargetState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetState {
    Hooked,
    /// Found, and has no detour.
    Resolved,
    /// An optional one that is not in, while its feature is.
    LeftOut,
    /// Found, but its feature is out.
    Unused,
    /// Not found, and its feature is out.
    Missing,
}

/// Everything native code wants from this build of Phoenix. Finding comes first and changes nothing;
/// then each feature goes in as a whole or stays out.
pub struct ResolutionPlan {
    targets: Vec<Target>,
    shapes: Shapes,
}

/// What functions looked like, by the hash in their fingerprint.
type Shapes = BTreeMap<u64, Shape>;

impl ResolutionPlan {
    pub fn new(targets: Vec<Target>) -> Self {
        Self {
            targets,
            shapes: Shapes::new(),
        }
    }

    /// Lets functions be found that changed a little. `text` is from [`Self::describe`]; what can't be read in
    /// it is left out.
    pub fn with_shapes(mut self, text: &str) -> Self {
        self.shapes = text
            .lines()
            .filter_map(|line| {
                let (hash, shape) = line.split_once(' ')?;
                Some((u64::from_str_radix(hash, 16).ok()?, Shape::parse(shape)?))
            })
            .collect();
        self
    }

    /// The shapes that this plan needs, one a line, from a program that has the functions as expected.
    /// Those that it doesn't have are left out.
    pub fn describe(&self, scanner: &Scanner) -> String {
        let mut shapes = Shapes::new();
        let mut add = |print: Fingerprint, at: Rva| {
            if let Some(function) = scanner.image().function_containing(at)
                && scanner.fingerprint(function) == Ok(print)
                && let Ok(shape) = scanner.shape(function)
            {
                shapes.insert(print.hash, shape);
            }
        };
        for target in &self.targets {
            if target.tolerance != Tolerance::Exact
                && let Ok(at) = search_one(scanner, target, &self.shapes)
            {
                add(target.expected, at);
            }
            for strategy in &target.strategies {
                if let Strategy::CalledBy { caller, .. } = strategy
                    && let Ok(at) = scanner.find_fingerprint(*caller)
                {
                    add(*caller, at);
                }
            }
        }
        shapes
            .iter()
            .map(|(hash, shape)| format!("{hash:016x} {shape}\n"))
            .collect()
    }

    /// Those of `resolved` whose code is not as expected, only close to it.
    pub fn changed(&self, scanner: &Scanner, resolved: &Resolved) -> Vec<TargetId> {
        self.targets
            .iter()
            .filter(|target| {
                resolved
                    .get(target.id)
                    .is_some_and(|at| !is_exact(scanner, target, *at))
            })
            .map(|target| target.id)
            .collect()
    }

    pub fn len(&self) -> usize {
        self.targets.len()
    }

    pub fn is_empty(&self) -> bool {
        self.targets.is_empty()
    }

    /// Changes with every target that is added, taken out or looked for in another way. What an earlier search
    /// found says nothing about a plan with another key.
    pub fn key(&self) -> u64 {
        let mut key = 0xcbf2_9ce4_8422_2325;
        for target in &self.targets {
            let Target {
                id,
                strategies,
                expected,
                tolerance,
                ..
            } = target;
            for byte in format!("{id} {expected:?} {tolerance:?} {strategies:?}\n").bytes() {
                key = (key ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3);
            }
        }
        for byte in self
            .shapes
            .values()
            .flat_map(|s| s.to_string().into_bytes())
        {
            key = (key ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3);
        }
        key
    }

    /// Takes out the features that `keep` is false for, as if nobody had asked for them.
    pub fn retain(&mut self, keep: impl Fn(&str) -> bool) {
        self.targets.retain(|target| keep(target.feature));
    }

    /// The addresses from an earlier search that still lead to the expected code.
    pub fn from_cache(&self, scanner: &Scanner, cached: &BTreeMap<String, Rva>) -> Resolved {
        self.targets
            .iter()
            .filter_map(|target| Some((target, *cached.get(target.id)?)))
            .filter(|(target, at)| verify(scanner, target, *at, &self.shapes).is_ok())
            .map(|(target, at)| (target.id, at))
            .collect()
    }

    /// Looks through the whole program. This can take seconds, so it belongs on a thread of its own.
    pub fn search(&self, scanner: &Scanner) -> Resolved {
        self.search_except(scanner, &Resolved::new())
    }

    /// As [`Self::search`], without those that are `known`. Hooked ones would not be found again.
    pub fn search_except(&self, scanner: &Scanner, known: &Resolved) -> Resolved {
        let wanted: Vec<&Target> = self
            .targets
            .iter()
            .filter(|target| !known.contains_key(target.id))
            .collect();
        let mut found = Resolved::new();
        let mut lost = Vec::new();
        for (target, result) in wanted.iter().zip(self.search_each(scanner, &wanted)) {
            match result {
                Ok(at) => drop(found.insert(target.id, at)),
                Err(error) => lost.push((*target, error)),
            }
        }
        if lost.is_empty() {
            return found;
        }
        let targets: Vec<&Target> = lost.iter().map(|(target, _)| *target).collect();
        let similar = self.search_similar(scanner, &targets);
        for (target, error) in lost {
            match similar.get(target.id) {
                Some(at) => {
                    tracing::info!(
                        target = target.id,
                        ?at,
                        "changed in this Phoenix, but found"
                    );
                    found.insert(target.id, *at);
                }
                None => tracing::warn!(target = target.id, %error, "not in this Phoenix"),
            }
        }
        found
    }

    /// One result for each target, in their order. Each means a look through the whole program, so all cores help.
    fn search_each(&self, scanner: &Scanner, targets: &[&Target]) -> Vec<Result<Rva, ScanError>> {
        let next = AtomicUsize::new(0);
        let results: Vec<OnceLock<_>> = targets.iter().map(|_| OnceLock::new()).collect();
        let work = || {
            while let Some((target, result)) = {
                let place = next.fetch_add(1, Ordering::Relaxed);
                targets.get(place).zip(results.get(place))
            } {
                let _ = result.set(search_one(scanner, target, &self.shapes));
            }
        };
        let threads = std::thread::available_parallelism().map_or(1, usize::from);
        std::thread::scope(|scope| {
            // This thread does its part too, and all of it if there can be no others.
            for _ in 1..threads.min(targets.len()) {
                let _ = std::thread::Builder::new().spawn_scoped(scope, work);
            }
            work();
        });
        results
            .into_iter()
            .map(|result| result.into_inner().unwrap_or(Err(ScanError::NotFound)))
            .collect()
    }

    /// Looks for functions whose code changed, or that of the function that calls them.
    fn search_similar(&self, scanner: &Scanner, targets: &[&Target]) -> Resolved {
        // What to look for, each once: its hash, what may differ, and a text.
        let mut wanted: Vec<(u64, Tolerance, Option<&str>)> = Vec::new();
        let sought = |target: &Target, strategy: &Strategy| match strategy {
            Strategy::Fingerprint => Some((target.expected.hash, target.tolerance, None)),
            Strategy::FingerprintWithText { text, .. } => {
                Some((target.expected.hash, target.tolerance, Some(*text)))
            }
            // It only shows the way: what it calls is checked by itself.
            Strategy::CalledBy { caller, .. } => {
                Some((caller.hash, Tolerance::SameArguments, None))
            }
            Strategy::Pattern(_) | Strategy::StringUser(_) => None,
        };
        for target in targets {
            for one in target.strategies.iter().filter_map(|s| sought(target, s)) {
                let known = self.shapes.contains_key(&one.0) && one.1 != Tolerance::Exact;
                if known && !wanted.contains(&one) {
                    wanted.push(one);
                }
            }
        }
        let similar = scanner.find_similar(
            &wanted
                .iter()
                .map(|(hash, tolerance, text)| Wanted {
                    shape: &self.shapes[hash],
                    tolerance: *tolerance,
                    text: *text,
                })
                .collect::<Vec<_>>(),
        );
        let find = |target: &Target, strategy: &Strategy| -> Option<Rva> {
            let one = sought(target, strategy)?;
            let place = wanted.iter().position(|w| *w == one)?;
            let at = *similar[place].as_ref().ok()?;
            let Strategy::CalledBy { caller, at: call } = strategy else {
                return Some(at);
            };
            let function = scanner.image().function_containing(at)?;
            scanner
                .same_call(&self.shapes[&caller.hash], function, *call)
                .ok()
        };
        let mut found: Vec<(&Target, Rva)> = Vec::new();
        for target in targets {
            let mut hits: Vec<Rva> = target
                .strategies
                .iter()
                .filter_map(|strategy| find(target, strategy))
                .collect();
            hits.dedup();
            if let [at] = hits[..]
                && verify(scanner, target, at, &self.shapes).is_ok()
            {
                found.push((target, at));
            }
        }
        // One function can't have become two.
        found
            .iter()
            .filter(|(target, at)| {
                !found
                    .iter()
                    .any(|(other, there)| there == at && other.expected != target.expected)
            })
            .map(|(target, at)| (target.id, *at))
            .collect()
    }

    /// # Safety
    /// `resolved` must come from this plan and from the image given here, which must be loaded. Each
    /// detour must have the signature of its target.
    pub unsafe fn install(self, image: &PeImage, resolved: &Resolved) -> InstallReport {
        let mut features: BTreeMap<&'static str, Vec<Target>> = BTreeMap::new();
        for target in self.targets {
            features.entry(target.feature).or_default().push(target);
        }
        let mut report = InstallReport::default();
        for (feature, targets) in features {
            // SAFETY: passed on.
            let result = unsafe { install_feature(image, &targets, resolved) };
            report.targets.extend(targets.iter().map(|target| {
                let at = resolved.get(target.id).copied();
                let state = match (&result, at) {
                    (Ok(hooked), Some(_)) if hooked.contains(&target.id) => TargetState::Hooked,
                    (Ok(_), Some(_)) if target.detour.is_none() => TargetState::Resolved,
                    (Ok(_), _) => TargetState::LeftOut,
                    (Err(_), Some(_)) => TargetState::Unused,
                    (Err(_), None) => TargetState::Missing,
                };
                TargetReport {
                    id: target.id,
                    at,
                    size: target.expected.size,
                    state,
                }
            }));
            match result {
                Ok(_) => report.features_on.push(feature),
                Err(why) => report.features_off.push((feature, why)),
            }
        }
        report
    }
}

/// Returns those that have their detour now.
///
/// # Safety
/// As [`ResolutionPlan::install`].
unsafe fn install_feature(
    image: &PeImage,
    targets: &[Target],
    resolved: &Resolved,
) -> Result<Vec<TargetId>, String> {
    if let Some(lost) = targets
        .iter()
        .find(|t| t.required && !resolved.contains_key(t.id))
    {
        return Err(format!("{} is not in this Phoenix", lost.id));
    }
    let mut hooks = Vec::new();
    let mut hooked = Vec::new();
    let mut failure = None;
    for target in targets {
        let (Some(at), Some(detour)) = (resolved.get(target.id), &target.detour) else {
            continue;
        };
        let Some(address) = NonNull::new(image.address(*at).cast_mut().cast()) else {
            continue;
        };
        // SAFETY: a verified function start, and the caller vouches for the detour.
        match unsafe { InlineHook::create(address, detour.replacement, detour.original) } {
            Ok(hook) => {
                hooks.push(hook);
                hooked.push(target.id);
            }
            Err(error) if target.required => {
                failure = Some(format!("{}: {error}", target.id));
                break;
            }
            Err(error) => tracing::warn!(target = target.id, %error, "optional hook left out"),
        }
    }
    if let Some(why) = failure {
        hooks.into_iter().for_each(InlineHook::discard);
        return Err(why);
    }
    hooks
        .iter()
        .try_for_each(InlineHook::enable)
        .map_err(|error: HookError| error.to_string())?;
    Ok(hooked)
}

fn is_exact(scanner: &Scanner, target: &Target, at: Rva) -> bool {
    // A leaf function has no entry in the table, so its size is taken as expected; the hash tells.
    let function = scanner
        .image()
        .function_containing(at)
        .unwrap_or(FunctionRange {
            start: at,
            end: Rva(at.0.saturating_add(target.expected.size)),
        });
    function.start == at && scanner.fingerprint(function) == Ok(target.expected)
}

fn verify(scanner: &Scanner, target: &Target, at: Rva, shapes: &Shapes) -> Result<Rva, ScanError> {
    if is_exact(scanner, target, at) {
        return Ok(at);
    }
    let known = shapes
        .get(&target.expected.hash)
        .ok_or(ScanError::NotFound)?;
    let function = scanner
        .image()
        .function_containing(at)
        .filter(|function| function.start == at)
        .ok_or(ScanError::NotFound)?;
    if !known.accepts(&scanner.shape(function)?, target.tolerance) {
        return Err(ScanError::NotFound);
    }
    Ok(at)
}

fn search_one(scanner: &Scanner, target: &Target, shapes: &Shapes) -> Result<Rva, ScanError> {
    let start_of = |at| {
        scanner
            .image()
            .function_containing(at)
            .map(|f| f.start)
            .ok_or(ScanError::NotFound)
    };
    let mut found: Option<Rva> = None;
    let mut last = ScanError::NotFound;
    for strategy in &target.strategies {
        let hit = match strategy {
            Strategy::Fingerprint => scanner.find_fingerprint(target.expected),
            Strategy::Pattern(pattern) => scanner.find_pattern(pattern).and_then(start_of),
            Strategy::CalledBy { caller, at } => scanner
                .find_fingerprint(*caller)
                .and_then(|caller| scanner.call_target(Rva(caller.0 + at))),
            Strategy::FingerprintWithText { at, text } => {
                scanner.find_fingerprint_with_text(target.expected, *at, text)
            }
            Strategy::StringUser(text) => scanner.find_user_of_string(text).map(|f| f.start),
        };
        match (hit, found) {
            (Ok(hit), Some(before)) if hit != before => {
                return Err(ScanError::Ambiguous(before, hit));
            }
            (Ok(hit), _) => found = Some(hit),
            (Err(error), _) => last = error,
        }
    }
    verify(scanner, target, found.ok_or(last)?, shapes)
}
