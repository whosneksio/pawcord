use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicPtr, Ordering};

use minhook::MinHook;

use crate::HookError;

/// A jump written over the start of a function. MinHook moves the instructions that were there, also
/// relative calls and jumps, and holds the other threads while it writes.
///
/// Phoenix's panics may unwind through a detour, so give it the `extern "C-unwind"` ABI.
#[derive(Debug)]
pub struct InlineHook {
    target: NonNull<c_void>,
}

impl InlineHook {
    /// Prepares the hook; the function stays as it is until [`Self::enable`].
    ///
    /// # Safety
    /// - `target` must be the start of a function.
    /// - `detour` must have its exact signature and stay valid for the life of the process.
    pub unsafe fn create(
        target: NonNull<c_void>,
        detour: NonNull<c_void>,
        original: &AtomicPtr<c_void>,
    ) -> Result<Self, HookError> {
        // SAFETY: the caller's promises are the ones MinHook needs.
        let trampoline = unsafe { MinHook::create_hook(target.as_ptr(), detour.as_ptr()) }
            .map_err(HookError::Inline)?;
        original.store(trampoline, Ordering::Release);
        Ok(Self { target })
    }

    pub fn enable(&self) -> Result<(), HookError> {
        // SAFETY: `create` succeeded with this target.
        unsafe { MinHook::enable_hook(self.target.as_ptr()) }.map_err(HookError::Inline)
    }

    /// For a hook that was never enabled. An enabled one has to stay.
    pub(crate) fn discard(self) {
        // SAFETY: nobody can be inside a hook that was never enabled.
        let _ = unsafe { MinHook::remove_hook(self.target.as_ptr()) };
    }
}
