use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicPtr, Ordering};

use pawcord_scanner::PeImage;
use windows::Win32::System::Memory::{PAGE_PROTECTION_FLAGS, PAGE_READWRITE, VirtualProtect};

use crate::HookError;

/// Restores the protection when dropped.
pub struct Writable {
    at: *const c_void,
    len: usize,
    before: PAGE_PROTECTION_FLAGS,
}

/// Makes data writable for a moment. Never use this on code: it would stop being executable meanwhile.
///
/// # Safety
/// The range must be memory of this process, and nothing may execute it.
pub unsafe fn make_writable(at: *const c_void, len: usize) -> Result<Writable, HookError> {
    let mut before = PAGE_PROTECTION_FLAGS::default();
    // SAFETY: the caller vouches for the range, and `before` outlives the call.
    unsafe { VirtualProtect(at, len, PAGE_READWRITE, &mut before) }?;
    Ok(Writable { at, len, before })
}

impl Drop for Writable {
    fn drop(&mut self) {
        let mut ignored = PAGE_PROTECTION_FLAGS::default();
        // SAFETY: the range that `make_writable` succeeded with.
        let _ = unsafe { VirtualProtect(self.at, self.len, self.before, &mut ignored) };
    }
}

/// A replaced entry of an import table. It stays for the life of the process: another thread may be
/// inside the detour at any time, so taking it out would never be safe.
#[derive(Debug)]
pub struct IatHook {
    slot: NonNull<c_void>,
    original: NonNull<c_void>,
}

impl IatHook {
    /// `original` gets the real function before the detour can be called.
    ///
    /// # Safety
    /// - `image` must be a loaded module whose imports are bound.
    /// - `detour` must have the import's exact signature and stay valid for the life of the process.
    pub unsafe fn install(
        image: &PeImage,
        dll: &str,
        symbol: &str,
        detour: NonNull<c_void>,
        original: &AtomicPtr<c_void>,
    ) -> Result<Self, HookError> {
        let slot = image
            .import_slot(dll, symbol)
            .ok_or_else(|| HookError::NotImported {
                dll: dll.into(),
                symbol: symbol.into(),
            })?;
        let slot = NonNull::new(image.address(slot).cast_mut().cast::<c_void>())
            .ok_or(HookError::Unbound)?;
        // SAFETY: an entry of the import table is a pointer, aligned, and lives as long as the module.
        // Other threads only ever read it, whole.
        let entry = unsafe { AtomicPtr::from_ptr(slot.as_ptr().cast::<*mut c_void>()) };
        let real = NonNull::new(entry.load(Ordering::Acquire)).ok_or(HookError::Unbound)?;
        original.store(real.as_ptr(), Ordering::Release);
        // SAFETY: the table is data.
        let _writable = unsafe { make_writable(slot.as_ptr(), size_of::<usize>()) }?;
        entry.store(detour.as_ptr(), Ordering::Release);
        Ok(Self {
            slot,
            original: real,
        })
    }

    pub fn slot(&self) -> NonNull<c_void> {
        self.slot
    }

    pub fn original(&self) -> NonNull<c_void> {
        self.original
    }
}
