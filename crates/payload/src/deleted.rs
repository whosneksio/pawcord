//! Shows deleted messages in red.
//!
//! The MessageLogger plugin ends each line of a deleted message with [`DELETED_MARK`], which can't be
//! seen. Phoenix turns a message into one string and a list of runs, each a length and a style, and asks for
//! a run's colour whenever it draws it. So there are two hooks: [`push`] sees the mark in a new piece of the
//! text and gives all runs so far a colour that Phoenix never has, and [`colour`] answers red for that one.
//!
//! A message of your own needs a third hook. Once Discord has accepted its deletion, Phoenix takes it out of
//! the chat at once, without waiting for the event about it, and the plugin's update then finds nothing to
//! mark. [`remove_now`] leaves that to the event, which always follows and also goes through the plugin.
//!
//! The offsets are those of Phoenix 2.0.102170; fingerprints and shapes keep this away from other code.

use std::ffi::c_void;
use std::ptr::{NonNull, null_mut};
use std::sync::Once;
use std::sync::atomic::{AtomicPtr, Ordering};

use pawcord_hooks::{Detour, HookGuard, Strategy, Target};
use pawcord_plugin_api::bridge::DELETED_MARK;
use pawcord_scanner::{Fingerprint, Tolerance};

/// In the builder: the address and the count of the runs.
const RUNS: usize = 0x20;
const COUNT: usize = 0x28;
const RUN_SIZE: usize = 0x68;
/// In a run, behind its length.
const STYLE: usize = 0x08;
/// In a style: 1 if it has a colour of its own, 0 if not. The colour follows, as 0xRRGGBB.
const OWN_COLOUR: usize = 0x20;

/// The highest byte is never used by a real one. The rest is the same red, should other code read it.
const OURS: u32 = 0x50f0_4747;
/// Hue, saturation, lightness and opacity.
const RED: [f32; 4] = [0.0, 0.85, 0.61, 1.0];

type Push = unsafe extern "C-unwind" fn(*mut u8, *const u8, usize, *const u8) -> usize;
type Colour = unsafe extern "C-unwind" fn(
    *mut [f32; 4],
    *const c_void,
    usize,
    *const c_void,
    *const u8,
) -> *mut [f32; 4];
/// Takes the client, the channel's id and the message's id.
type RemoveNow = unsafe extern "C-unwind" fn(*const c_void, u64, u64);

static PUSH_GUARD: HookGuard = HookGuard::new("marking of deleted messages");
static COLOUR_GUARD: HookGuard = HookGuard::new("colour of deleted messages");
static PUSH: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static COLOUR: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static REMOVE_NOW: AtomicPtr<c_void> = AtomicPtr::new(null_mut());

pub fn targets() -> Vec<Target> {
    let target = |feature, id, size, hash, replacement: *mut c_void, original| Target {
        id,
        feature,
        required: true,
        strategies: vec![Strategy::Fingerprint],
        expected: Fingerprint { size, hash },
        tolerance: Tolerance::SameLayout,
        detour: NonNull::new(replacement).map(|replacement| Detour {
            replacement,
            original,
        }),
    };
    vec![
        target(
            "red deleted messages",
            "push_message_text",
            0x187,
            0xbfbc_19c1_9ccc_3d96,
            push as Push as *mut c_void,
            &PUSH,
        ),
        target(
            "red deleted messages",
            "message_run_colour",
            0x15e,
            0x7d25_2de3_48f4_8a5c,
            colour as Colour as *mut c_void,
            &COLOUR,
        ),
        target(
            "your own deleted messages stay",
            "remove_message_now",
            0xa7,
            0x8d31_b26b_71a0_9557,
            remove_now as RemoveNow as *mut c_void,
            &REMOVE_NOW,
        ),
    ]
}

/// # Safety
/// Only Phoenix calls this, in the place of its own function and with that one's arguments.
unsafe extern "C-unwind" fn push(
    builder: *mut u8,
    text: *const u8,
    len: usize,
    style: *const u8,
) -> usize {
    // Looked for before the call: Phoenix takes characters that can't be seen out of the text.
    let marked = PUSH_GUARD.run(|| {
        // SAFETY: a piece of text of the caller's.
        let text = unsafe { std::slice::from_raw_parts(text, len) };
        memchr::memmem::find(text, DELETED_MARK.as_bytes()).is_some()
    }) == Some(true);
    // SAFETY: `InlineHook` stores the original, which has this signature, before the detour can run.
    let original: Push = unsafe { std::mem::transmute(PUSH.load(Ordering::Acquire)) };
    // SAFETY: the caller's own arguments.
    let result = unsafe { original(builder, text, len, style) };
    if marked {
        PUSH_GUARD.run(|| {
            // SAFETY: a builder of the build that the offsets are for, which the caller may change.
            unsafe { mark_runs(builder) };
            static FIRST: Once = Once::new();
            FIRST.call_once(|| tracing::info!("Phoenix prepared a deleted message"));
        });
    }
    result
}

/// # Safety
/// `builder` must have a valid list of runs at the offsets above, which nobody else uses meanwhile.
unsafe fn mark_runs(builder: *mut u8) {
    // SAFETY: the caller's promise.
    unsafe {
        let runs = builder.add(RUNS).cast::<*mut u8>().read();
        let count = builder.add(COUNT).cast::<usize>().read();
        for index in 0..count {
            let own = runs.add(index * RUN_SIZE + STYLE + OWN_COLOUR);
            own.cast::<[u32; 2]>().write([1, OURS]);
        }
    }
}

/// # Safety
/// As [`push`].
unsafe extern "C-unwind" fn colour(
    out: *mut [f32; 4],
    theme: *const c_void,
    options: usize,
    inherited: *const c_void,
    style: *const u8,
) -> *mut [f32; 4] {
    // SAFETY: a style of the build that the offsets are for.
    if COLOUR_GUARD.run(|| unsafe { is_ours(style) }) == Some(true) {
        static FIRST: Once = Once::new();
        FIRST.call_once(|| tracing::info!("Phoenix drew a deleted message in red"));
        // SAFETY: the caller's place for the result.
        unsafe { out.write(RED) };
        return out;
    }
    // SAFETY: as in `push`.
    let original: Colour = unsafe { std::mem::transmute(COLOUR.load(Ordering::Acquire)) };
    // SAFETY: the caller's own arguments.
    unsafe { original(out, theme, options, inherited, style) }
}

/// # Safety
/// `style` must be a style as described above.
unsafe fn is_ours(style: *const u8) -> bool {
    // SAFETY: the caller's promise. Without a colour, its place may hold anything.
    unsafe {
        style.add(OWN_COLOUR).read() == 1 && style.add(OWN_COLOUR + 4).cast::<u32>().read() == OURS
    }
}

/// In the place of a function that only Phoenix's own deletions call, and that answers nothing. Without the
/// plugin, or if it lets the event through, the event still removes the message.
extern "C-unwind" fn remove_now(_client: *const c_void, _channel: u64, _message: u64) {
    static FIRST: Once = Once::new();
    FIRST.call_once(|| tracing::info!("Phoenix leaves its own deletions to Discord's event"));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_runs_so_far_are_marked_and_nothing_else_changes() {
        let mut runs = [[7u64; RUN_SIZE / 8]; 3];
        let mut builder = [0u64; 8];
        builder[RUNS / 8] = runs.as_mut_ptr() as u64;
        builder[COUNT / 8] = 2;
        // SAFETY: built as the function wants it.
        unsafe { mark_runs(builder.as_mut_ptr().cast()) };
        let mut expected = [7u64; RUN_SIZE / 8];
        expected[(STYLE + OWN_COLOUR) / 8] = u64::from(OURS) << 32 | 1;
        assert_eq!(runs, [expected, expected, [7; RUN_SIZE / 8]]);
        // SAFETY: each is a run with its style.
        let ours = runs.map(|run| unsafe { is_ours(run.as_ptr().cast::<u8>().add(STYLE)) });
        assert_eq!(ours, [true, true, false]);
    }
}
