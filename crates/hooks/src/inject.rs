//! Loads the payload into a process that is suspended before its first instruction.

use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::time::Duration;

use pawcord_scanner::{ImageError, PeImage};
use windows::Win32::Foundation::{ERROR_BAD_LENGTH, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Diagnostics::Debug::WriteProcessMemory;
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, MODULEENTRY32W, Module32FirstW, Module32NextW, TH32CS_SNAPMODULE,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::System::Memory::{
    MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAllocEx, VirtualFreeEx,
};
use windows::Win32::System::Threading::{
    CreateRemoteThread, GetExitCodeThread, GetProcessId, WaitForSingleObject,
};
use windows::core::{Owned, s, w};

/// What the payload's start function returns if all is well. Not 0 or 1, which a thread that failed
/// some other way could return too.
pub const INIT_OK: u32 = 0x5057_0001;

const LIMIT: Duration = Duration::from_secs(30);

#[derive(Debug, thiserror::Error)]
pub enum InjectError {
    #[error("Windows refused: {0}")]
    Windows(#[from] windows::core::Error),
    #[error("could not read the DLL: {0}")]
    Read(#[from] std::io::Error),
    #[error("the DLL is not usable: {0}")]
    Image(#[from] ImageError),
    #[error("the DLL has no function {0}")]
    NoExport(String),
    #[error("the program could not load the DLL")]
    NotLoaded,
    #[error("the DLL took too long to start")]
    TimedOut,
    #[error("the DLL could not set itself up (code {0:#x}); its log says why")]
    Init(u32),
}

/// Loads `dll` and runs its function `export`, each on a thread of its own, and waits for both. The
/// function gets a pointer to `argument` as UTF-16 with a zero at the end, valid until it returns.
///
/// The first thread of a new process, even one that is not the program's own, has Windows finish
/// setting the process up, which includes filling its import table. `export` therefore finds that table
/// complete, and it runs without the loader lock that `DllMain` is under.
///
/// # Safety
/// `process` must have full access rights and the same architecture as this one. `export` must be an
/// `unsafe extern "system" fn(*mut c_void) -> u32`.
pub unsafe fn inject(
    process: HANDLE,
    dll: &Path,
    export: &str,
    argument: &str,
) -> Result<(), InjectError> {
    let entry = PeImage::from_file(&std::fs::read(dll)?)?
        .export(export)
        .ok_or_else(|| InjectError::NoExport(export.to_owned()))?;

    let path: Vec<u16> = dll.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: the names are constants, and kernel32 is in every process.
    let load = unsafe { GetProcAddress(GetModuleHandleW(w!("kernel32.dll"))?, s!("LoadLibraryW")) }
        .ok_or_else(windows::core::Error::from_thread)?;
    // SAFETY: Windows maps kernel32 at the same address in every process until the next boot, and
    // LoadLibraryW takes one pointer, as a thread's function does.
    let loaded = unsafe { run_with(process, load as *const c_void, &path) }?;
    // The low half of the module's address, so this only says whether there is one.
    if loaded == 0 {
        return Err(InjectError::NotLoaded);
    }
    let start = module_base(process, dll)?.wrapping_add(entry.0 as usize);
    let argument: Vec<u16> = argument.encode_utf16().chain([0]).collect();
    // SAFETY: `export` of the DLL, which is loaded there now; the caller vouches for its signature.
    let code = unsafe { run_with(process, start.cast(), &argument) }?;
    if code == INIT_OK {
        Ok(())
    } else {
        Err(InjectError::Init(code))
    }
}

/// # Safety
/// `function` must be a thread function in `process` that takes a pointer to such text.
unsafe fn run_with(
    process: HANDLE,
    function: *const c_void,
    text: &[u16],
) -> Result<u32, InjectError> {
    // SAFETY: the caller keeps the handle open.
    let remote = unsafe { RemoteBytes::new(process, text) }?;
    // SAFETY: the caller vouches for the function, and the text is there now.
    let result = unsafe { run_thread(process, function, remote.at) };
    if matches!(result, Err(InjectError::TimedOut)) {
        // The thread may still read it.
        std::mem::forget(remote);
    }
    result
}

struct RemoteBytes {
    process: HANDLE,
    at: *const c_void,
}

impl RemoteBytes {
    /// # Safety
    /// `process` must stay valid as long as the value.
    unsafe fn new(process: HANDLE, content: &[u16]) -> Result<Self, InjectError> {
        let len = size_of_val(content);
        // SAFETY: Windows picks the address.
        let at =
            unsafe { VirtualAllocEx(process, None, len, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) };
        if at.is_null() {
            return Err(windows::core::Error::from_thread().into());
        }
        let remote = Self { process, at };
        // SAFETY: both ranges are `len` bytes long.
        unsafe { WriteProcessMemory(process, at, content.as_ptr().cast(), len, None) }?;
        Ok(remote)
    }
}

impl Drop for RemoteBytes {
    fn drop(&mut self) {
        // SAFETY: allocated by `new`, and the thread that read it has ended.
        let _ = unsafe { VirtualFreeEx(self.process, self.at.cast_mut(), 0, MEM_RELEASE) };
    }
}

/// # Safety
/// `function` must be a thread function in `process` that `argument` is valid for.
unsafe fn run_thread(
    process: HANDLE,
    function: *const c_void,
    argument: *const c_void,
) -> Result<u32, InjectError> {
    // SAFETY: the caller vouches for the function; the two types differ in name only.
    let thread = unsafe {
        let start = std::mem::transmute::<
            *const c_void,
            unsafe extern "system" fn(*mut c_void) -> u32,
        >(function);
        Owned::new(CreateRemoteThread(
            process,
            None,
            0,
            Some(start),
            Some(argument),
            0,
            None,
        )?)
    };
    // SAFETY: the thread's handle is open.
    if unsafe { WaitForSingleObject(*thread, LIMIT.as_millis() as u32) } != WAIT_OBJECT_0 {
        return Err(InjectError::TimedOut);
    }
    let mut code = 0;
    // SAFETY: as above.
    unsafe { GetExitCodeThread(*thread, &mut code) }?;
    Ok(code)
}

/// A thread's exit code has room for only half an address, so the module is looked up.
fn module_base(process: HANDLE, dll: &Path) -> Result<*const u8, InjectError> {
    // SAFETY: only asks for a number.
    let id = unsafe { GetProcessId(process) };
    let snapshot = loop {
        // SAFETY: makes a new handle.
        match unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPMODULE, id) } {
            // SAFETY: ours to close.
            Ok(snapshot) => break unsafe { Owned::new(snapshot) },
            // Its list of modules changed meanwhile. Microsoft says to ask again.
            Err(error) if error.code() == ERROR_BAD_LENGTH.to_hresult() => continue,
            Err(error) => return Err(error.into()),
        }
    };
    let wanted = dll.file_name().unwrap_or_default().to_string_lossy();
    let mut module = MODULEENTRY32W {
        dwSize: size_of::<MODULEENTRY32W>() as u32,
        ..Default::default()
    };
    // SAFETY: the structure has its size set, as both calls need.
    let mut more = unsafe { Module32FirstW(*snapshot, &mut module) };
    while more.is_ok() {
        let len = module
            .szModule
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(module.szModule.len());
        if String::from_utf16_lossy(&module.szModule[..len]).eq_ignore_ascii_case(&wanted) {
            return Ok(module.modBaseAddr);
        }
        // SAFETY: as above.
        more = unsafe { Module32NextW(*snapshot, &mut module) };
    }
    Err(InjectError::NotLoaded)
}
