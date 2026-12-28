//! Phoenix starts itself anew for an update or a reload. The new process gets the payload too.

use std::ffi::{OsString, c_void};
use std::os::windows::ffi::OsStringExt;
use std::path::Path;

use pawcord_hooks::{HookError, HookGuard, inject::inject};
use pawcord_plugin_api::bridge::INIT_EXPORT;
use pawcord_scanner::PeImage;
use windows::Win32::Security::SECURITY_ATTRIBUTES;
use windows::Win32::System::Threading::{
    CREATE_SUSPENDED, PROCESS_CREATION_FLAGS, PROCESS_INFORMATION, ResumeThread, STARTUPINFOW,
};
use windows::core::{BOOL, PCWSTR, PWSTR};

use crate::{Import, STATE};

type CreateProcess = unsafe extern "system" fn(
    PCWSTR,
    PWSTR,
    *const SECURITY_ATTRIBUTES,
    *const SECURITY_ATTRIBUTES,
    BOOL,
    PROCESS_CREATION_FLAGS,
    *const c_void,
    PCWSTR,
    *const STARTUPINFOW,
    *mut PROCESS_INFORMATION,
) -> BOOL;

pub static CREATE_PROCESS: Import = Import::new("kernel32.dll", "CreateProcessW");
static GUARD: HookGuard = HookGuard::new("CreateProcessW");

pub fn install(image: &PeImage) -> Result<(), HookError> {
    // SAFETY: the detour has the signature of the function.
    unsafe { CREATE_PROCESS.install(image, create_process as *const ()) }
}

/// # Safety
/// As the real function.
#[allow(clippy::too_many_arguments)]
unsafe extern "system" fn create_process(
    application: PCWSTR,
    command_line: PWSTR,
    process_attributes: *const SECURITY_ATTRIBUTES,
    thread_attributes: *const SECURITY_ATTRIBUTES,
    inherit: BOOL,
    flags: PROCESS_CREATION_FLAGS,
    environment: *const c_void,
    folder: PCWSTR,
    startup: *const STARTUPINFOW,
    information: *mut PROCESS_INFORMATION,
) -> BOOL {
    // SAFETY: both are null or text with a zero at the end, as the real function wants.
    let follow = GUARD.run(|| unsafe { is_own_program(application, command_line) }) == Some(true);
    let flags_now = if follow {
        flags | CREATE_SUSPENDED
    } else {
        flags
    };
    // SAFETY: the type of this function, and the caller's arguments with one more flag.
    let ok = unsafe {
        CREATE_PROCESS.real::<CreateProcess>()(
            application,
            command_line,
            process_attributes,
            thread_attributes,
            inherit,
            flags_now,
            environment,
            folder,
            startup,
            information,
        )
    };
    if !(follow && ok.as_bool()) {
        return ok;
    }
    // SAFETY: the call succeeded, so this is filled in.
    let child = unsafe { *information };
    GUARD.run(|| {
        let Some(state) = STATE.get() else { return };
        // SAFETY: a handle with all rights to a process of the same program, so of the same kind, and
        // the function that `INIT_EXPORT` names.
        let result = unsafe {
            inject(
                child.hProcess,
                &state.dll,
                INIT_EXPORT,
                &state.settings.to_text(),
            )
        };
        match result {
            Ok(()) => tracing::info!(process = child.dwProcessId, "came along to a new process"),
            // Phoenix without pawcord is better than no Phoenix.
            Err(error) => tracing::error!(%error, "the new process runs without pawcord"),
        }
    });
    if !flags.contains(CREATE_SUSPENDED) {
        // SAFETY: the new process's first thread, which waits because of our flag.
        unsafe { ResumeThread(child.hThread) };
    }
    ok
}

/// Whether the program to start has this one's file name. The folder may differ, since each version of
/// Phoenix has its own.
///
/// # Safety
/// Both must be null or have a zero at the end.
unsafe fn is_own_program(application: PCWSTR, command_line: PWSTR) -> bool {
    let program = if !application.is_null() {
        // SAFETY: the caller's promise.
        OsString::from_wide(unsafe { application.as_wide() })
    } else if !command_line.is_null() {
        // SAFETY: as above.
        first_word(unsafe { command_line.as_wide() })
    } else {
        return false;
    };
    let Ok(own) = std::env::current_exe() else {
        return false;
    };
    match (Path::new(&program).file_stem(), own.file_stem()) {
        (Some(program), Some(own)) => program.eq_ignore_ascii_case(own),
        _ => false,
    }
}

fn first_word(line: &[u16]) -> OsString {
    const QUOTE: u16 = b'"' as u16;
    let word = match line {
        [QUOTE, rest @ ..] => rest.split(|c| *c == QUOTE).next(),
        _ => line
            .split(|c| *c == u16::from(b' ') || *c == u16::from(b'\t'))
            .next(),
    };
    OsString::from_wide(word.unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::first_word;

    #[test]
    fn the_program_in_a_command_line() {
        for (line, word) in [
            (r#""C:\a b\Discord.exe" --x "y""#, r"C:\a b\Discord.exe"),
            (r"C:\a\Discord.exe --x", r"C:\a\Discord.exe"),
            ("Discord", "Discord"),
            ("", ""),
        ] {
            assert_eq!(first_word(&line.encode_utf16().collect::<Vec<_>>()), word);
        }
    }
}
