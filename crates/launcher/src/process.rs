use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use pawcord_hooks::inject::inject;
use pawcord_plugin_api::bridge::{INIT_EXPORT, Settings};
use windows::Win32::Foundation::{ERROR_NO_MORE_FILES, HANDLE, HWND, LPARAM};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    CREATE_SUSPENDED, CreateProcessW, GetExitCodeProcess, OpenProcess, PROCESS_ALL_ACCESS,
    PROCESS_INFORMATION, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
    QueryFullProcessImageNameW, ResumeThread, STARTUPINFOW, TerminateProcess,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowThreadProcessId, IsHungAppWindow, IsWindowVisible,
};
use windows::core::{BOOL, Owned, PCWSTR, PWSTR};

use crate::safe_mode::Pulse;

/// Phoenix's program: in the `phoenix-<version>` folder with the highest version.
pub fn find_phoenix(discord: &Path) -> Result<PathBuf> {
    std::fs::read_dir(discord)
        .with_context(|| format!("no Discord in {}", discord.display()))?
        .filter_map(|entry| {
            let path = entry.ok()?.path();
            let version = version(path.file_name()?.to_str()?)?;
            let program = path.join("Discord.exe");
            program.is_file().then_some((version, program))
        })
        .max()
        .map(|(_, program)| program)
        .with_context(|| format!("no phoenix-<version> folder in {}", discord.display()))
}

fn version(folder: &str) -> Option<Vec<u32>> {
    folder
        .strip_prefix("phoenix-")?
        .split('.')
        .map(|part| part.parse().ok())
        .collect()
}

/// Whether this is `phoenix`, or another version of it in the folder next to it. The old client, in
/// an `app-<version>` folder, is not.
fn is_same_client(program: &Path, phoenix: &Path) -> bool {
    let lower = |path: Option<&Path>| path.map(|path| path.to_string_lossy().to_lowercase());
    let parts = |path: &Path| {
        let folder = path.parent();
        (
            lower(path.file_name().map(Path::new)),
            lower(folder.and_then(Path::parent)),
            lower(folder.and_then(Path::file_name).map(Path::new)),
        )
    };
    let (a, b) = (parts(program), parts(phoenix));
    let versioned = |folder: &Option<String>| {
        folder
            .as_ref()
            .is_some_and(|folder| folder.starts_with("phoenix-"))
    };
    a == b || (a.0 == b.0 && a.1 == b.1 && versioned(&a.2) && versioned(&b.2))
}

/// Whether this is the old client next to `phoenix`, or the program above both that starts one of them.
fn is_other_client(program: &Path, phoenix: &Path) -> bool {
    let lower = |path: &Path| path.to_string_lossy().to_lowercase();
    let Some((version, discord)) = phoenix.parent().and_then(|v| Some((v, v.parent()?))) else {
        return false;
    };
    let name = |path: &Path| path.file_name().map(|name| lower(Path::new(name)));
    // A program that the user chose may be anywhere, and says nothing about the folders around it.
    if !name(version).is_some_and(|name| name.starts_with("phoenix-"))
        || name(program) != name(phoenix)
    {
        return false;
    }
    let Some(folder) = program.parent() else {
        return false;
    };
    lower(folder) == lower(discord)
        || (name(folder).is_some_and(|name| name.starts_with("app-"))
            && folder.parent().map(lower) == Some(lower(discord)))
}

/// The ids of the processes that run this client.
pub fn running(phoenix: &Path) -> Result<Vec<u32>> {
    running_as(phoenix, is_same_client)
}

/// Compares a program with Phoenix's.
type Matches = fn(&Path, &Path) -> bool;

fn running_as(phoenix: &Path, matches: Matches) -> Result<Vec<u32>> {
    let name = phoenix.file_name().unwrap_or_default().to_string_lossy();
    // SAFETY: a new handle, ours to close.
    let list = unsafe { Owned::new(CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)?) };
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut found = Vec::new();
    // SAFETY: the structure has its size set, as both calls need.
    let mut more = unsafe { Process32FirstW(*list, &mut entry) };
    while more.is_ok() {
        let len = entry
            .szExeFile
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(entry.szExeFile.len());
        if String::from_utf16_lossy(&entry.szExeFile[..len]).eq_ignore_ascii_case(&name)
            && program_of(entry.th32ProcessID).is_some_and(|program| matches(&program, phoenix))
        {
            found.push(entry.th32ProcessID);
        }
        // SAFETY: as above.
        more = unsafe { Process32NextW(*list, &mut entry) };
    }
    match more {
        Err(error) if error.code() != ERROR_NO_MORE_FILES.to_hresult() => Err(error.into()),
        _ => Ok(found),
    }
}

/// Whether the windows of these processes answer. Asks Windows, which knows without waiting for them.
pub fn pulse(processes: &[u32]) -> Pulse {
    struct Search<'a> {
        processes: &'a [u32],
        visible: Vec<HWND>,
        hidden: Vec<HWND>,
    }

    /// # Safety
    /// `search` must be a [`Search`] that nobody else uses meanwhile.
    unsafe extern "system" fn look(window: HWND, search: LPARAM) -> BOOL {
        // SAFETY: the caller's promise.
        let search =
            unsafe { &mut *std::ptr::with_exposed_provenance_mut::<Search>(search.0 as usize) };
        let mut process = 0;
        // SAFETY: the place for the number lives through the call, and the other takes no pointers.
        let visible = unsafe {
            GetWindowThreadProcessId(window, Some(&mut process));
            IsWindowVisible(window).as_bool()
        };
        if search.processes.contains(&process) {
            if visible {
                search.visible.push(window);
            } else {
                search.hidden.push(window);
            }
        }
        BOOL(1)
    }

    let mut search = Search {
        processes,
        visible: Vec::new(),
        hidden: Vec::new(),
    };
    let place = LPARAM((&raw mut search).expose_provenance().cast_signed());
    // SAFETY: `look` gets the search, which lives through the call. The call ends before it is used again.
    let _ = unsafe { EnumWindows(Some(look), place) };
    // Closed to the tray, it still has its window. Others that nobody sees say little while there is one.
    let windows = if search.visible.is_empty() {
        search.hidden
    } else {
        search.visible
    };
    // SAFETY: takes no pointers. A window that is gone does not hang.
    let hangs = |window: &HWND| unsafe { IsHungAppWindow(*window) }.as_bool();
    if windows.is_empty() {
        Pulse::NoWindow
    } else if windows.iter().any(hangs) {
        Pulse::Hangs
    } else {
        Pulse::Answers
    }
}

/// Ends all processes that run this client, and waits until they are gone.
pub fn end_all(phoenix: &Path, patience: Duration) -> Result<()> {
    end_as(phoenix, patience, is_same_client)
}

/// Ends the old client and Discord's own starter, which would start a Phoenix without pawcord.
pub fn end_others(phoenix: &Path, patience: Duration) -> Result<()> {
    end_as(phoenix, patience, is_other_client)
}

fn end_as(phoenix: &Path, patience: Duration, matches: Matches) -> Result<()> {
    let start = Instant::now();
    loop {
        let left = running_as(phoenix, matches)?;
        if left.is_empty() {
            return Ok(());
        }
        if start.elapsed() > patience {
            bail!("Discord could not be ended");
        }
        for id in left {
            // SAFETY: a new handle, ours to close.
            let Ok(process) =
                (unsafe { OpenProcess(PROCESS_TERMINATE, false, id).map(|p| Owned::new(p)) })
            else {
                continue; // It has ended.
            };
            // Asked again now that the handle keeps the id from going to another program.
            if program_of(id).is_some_and(|program| matches(&program, phoenix)) {
                // An error means it is ending already; the next round tells.
                // SAFETY: the handle is open and allows this.
                let _ = unsafe { TerminateProcess(*process, 0) };
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// `None` if the process has ended or is not ours to ask.
fn program_of(process: u32) -> Option<PathBuf> {
    let mut path = vec![0; 32768];
    let mut len = path.len() as u32;
    // SAFETY: a new handle, ours to close, and `len` is the length of the buffer.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process).ok()?;
        let process = Owned::new(process);
        QueryFullProcessImageNameW(
            *process,
            PROCESS_NAME_WIN32,
            PWSTR(path.as_mut_ptr()),
            &mut len,
        )
        .ok()?;
    }
    Some(OsString::from_wide(&path[..len as usize]).into())
}

/// A program that has not run any of its own code yet. Dropping it ends it.
pub struct Suspended {
    process: Option<Owned<HANDLE>>,
    thread: Owned<HANDLE>,
    id: u32,
}

impl Suspended {
    pub fn start(program: &Path, arguments: &[OsString]) -> Result<Self> {
        let program_text = zero_ended(program.as_os_str().encode_wide());
        let folder = program.parent().context("the program has no folder")?;
        let folder = zero_ended(folder.as_os_str().encode_wide());
        let mut line = command_line(program, arguments);
        let startup = STARTUPINFOW {
            cb: size_of::<STARTUPINFOW>() as u32,
            ..Default::default()
        };
        let mut started = PROCESS_INFORMATION::default();
        // SAFETY: all texts end in a zero and live through the call, and the line may be written to.
        unsafe {
            CreateProcessW(
                PCWSTR(program_text.as_ptr()),
                Some(PWSTR(line.as_mut_ptr())),
                None,
                None,
                false,
                CREATE_SUSPENDED,
                None,
                PCWSTR(folder.as_ptr()),
                &startup,
                &mut started,
            )
        }
        .with_context(|| format!("could not start {}", program.display()))?;
        // SAFETY: both handles are new and ours to close.
        let (process, thread) =
            unsafe { (Owned::new(started.hProcess), Owned::new(started.hThread)) };
        Ok(Self {
            process: Some(process),
            thread,
            id: started.dwProcessId,
        })
    }

    pub fn id(&self) -> u32 {
        self.id
    }

    pub fn inject(&self, dll: &Path, settings: &Settings) -> Result<()> {
        let process = self.process.as_ref().context("already running")?;
        inject_into(**process, dll, settings)
    }

    pub fn resume(mut self) -> Result<Running> {
        // SAFETY: the first thread of the process, whose handle is open.
        if unsafe { ResumeThread(*self.thread) } == u32::MAX {
            return Err(windows::core::Error::from_thread()).context("could not let it run");
        }
        Ok(Running {
            process: self.process.take().context("already running")?,
        })
    }
}

impl Drop for Suspended {
    fn drop(&mut self) {
        if let Some(process) = &self.process {
            // SAFETY: we started this process, and it has not done anything yet.
            let _ = unsafe { TerminateProcess(**process, 1) };
        }
    }
}

pub struct Running {
    process: Owned<HANDLE>,
}

// SAFETY: a process handle is valid on every thread, and nothing here is tied to the one it is from.
unsafe impl Send for Running {}

impl Running {
    /// One that was started by another program. `None` if it has ended.
    pub fn open(id: u32) -> Option<Self> {
        // SAFETY: a new handle, ours to close.
        let process = unsafe {
            OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, id)
                .map(|p| Owned::new(p))
                .ok()?
        };
        Some(Self { process })
    }

    /// `None` while it runs.
    pub fn exit_code(&self) -> Option<u32> {
        const STILL_ACTIVE: u32 = 259;
        let mut code = STILL_ACTIVE;
        // SAFETY: the handle is open.
        unsafe { GetExitCodeProcess(*self.process, &mut code) }.ok()?;
        (code != STILL_ACTIVE).then_some(code)
    }
}

/// For development: into a program that runs already. Connections it has open stay as they are.
pub fn inject_running(id: u32, dll: &Path, settings: &Settings) -> Result<()> {
    // SAFETY: a new handle, ours to close.
    let process = unsafe { Owned::new(OpenProcess(PROCESS_ALL_ACCESS, false, id)?) };
    inject_into(*process, dll, settings)
}

/// To be asked before a Phoenix is ended for one with this DLL.
pub fn check_dll(dll: &Path) -> Result<()> {
    if !dll.is_file() {
        bail!(
            "{} is missing; build it with `cargo build --release --workspace`",
            dll.display()
        );
    }
    Ok(())
}

fn inject_into(process: HANDLE, dll: &Path, settings: &Settings) -> Result<()> {
    check_dll(dll)?;
    // SAFETY: a handle with all rights. Phoenix is made for x64 only, as is pawcord, and the export has
    // the signature that `inject` asks for.
    unsafe { inject(process, dll, INIT_EXPORT, &settings.to_text()) }?;
    Ok(())
}

fn zero_ended(text: impl Iterator<Item = u16>) -> Vec<u16> {
    text.chain([0]).collect()
}

/// By the rules that programs take a command line apart with: a backslash is only special before a
/// quote.
fn command_line(program: &Path, arguments: &[OsString]) -> Vec<u16> {
    const QUOTE: u16 = b'"' as u16;
    const BACKSLASH: u16 = b'\\' as u16;
    let mut line = vec![QUOTE];
    line.extend(program.as_os_str().encode_wide());
    line.push(QUOTE);
    for argument in arguments {
        line.extend([u16::from(b' '), QUOTE]);
        let mut backslashes = 0;
        for c in argument.encode_wide() {
            if c == QUOTE {
                line.extend(std::iter::repeat_n(BACKSLASH, backslashes + 1));
            }
            backslashes = if c == BACKSLASH { backslashes + 1 } else { 0 };
            line.push(c);
        }
        line.extend(std::iter::repeat_n(BACKSLASH, backslashes));
        line.push(QUOTE);
    }
    line.push(0);
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_this_client_is_ended() {
        let folder = std::env::temp_dir().join(format!("pawcord-end-{}", std::process::id()));
        let windows = PathBuf::from(std::env::var_os("SystemRoot").unwrap());
        let start = |name: &str| {
            let program = folder.join(name).join("waits.exe");
            std::fs::create_dir_all(program.parent().unwrap()).unwrap();
            std::fs::copy(windows.join(r"System32\ping.exe"), &program).unwrap();
            let child = std::process::Command::new(&program)
                .args(["-n", "60", "127.0.0.1"])
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap();
            (program, child)
        };
        let (phoenix, mut ours) = start("one");
        let (_, mut other) = start("two");
        assert_eq!(running(&phoenix).unwrap(), [ours.id()]);
        end_all(&phoenix, Duration::from_secs(10)).unwrap();
        assert_eq!(ours.wait().unwrap().code(), Some(0));
        assert!(other.try_wait().unwrap().is_none());
        other.kill().unwrap();
        other.wait().unwrap();
        // Nothing to do is fine too.
        end_all(&phoenix, Duration::ZERO).unwrap();
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_window_that_does_not_answer_is_seen() {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_POPUP,
        };
        use windows::core::w;
        let own = [std::process::id()];
        assert_eq!(pulse(&[]), Pulse::NoWindow);
        // SAFETY: a class that Windows has, and no pointers that have to last. It is never shown.
        let window = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!("pawcord test"),
                WS_POPUP,
                0,
                0,
                10,
                10,
                None,
                None,
                None,
                None,
            )
        }
        .unwrap();
        assert_eq!(pulse(&own), Pulse::Answers);
        // SAFETY: made above, on this thread.
        unsafe { DestroyWindow(window) }.unwrap();
    }

    #[test]
    fn versions_go_by_number() {
        let folder = std::env::temp_dir().join(format!("pawcord-find-{}", std::process::id()));
        for name in [
            "phoenix-2.0.99",
            "phoenix-2.0.102170",
            "phoenix-3.0.0",
            "phoenix-new",
            "app-9.0.0",
        ] {
            std::fs::create_dir_all(folder.join(name)).unwrap();
            // Version 3 is only half there.
            if name != "phoenix-3.0.0" {
                std::fs::write(folder.join(name).join("Discord.exe"), "").unwrap();
            }
        }
        let found = find_phoenix(&folder).unwrap();
        std::fs::remove_dir_all(&folder).unwrap();
        assert_eq!(found, folder.join(r"phoenix-2.0.102170\Discord.exe"));
    }

    #[test]
    fn the_old_client_is_another_program() {
        let phoenix = Path::new(r"C:\Discord\phoenix-2.0.1\Discord.exe");
        for (other, same) in [
            (r"C:\Discord\phoenix-2.0.1\Discord.exe", true),
            (r"c:\discord\Phoenix-2.0.2\discord.exe", true),
            (r"C:\Discord\app-1.0.9275\Discord.exe", false),
            (r"C:\Discord\phoenix-2.0.1\Update.exe", false),
            (r"D:\Discord\phoenix-2.0.1\Discord.exe", false),
        ] {
            assert_eq!(is_same_client(Path::new(other), phoenix), same, "{other}");
        }
    }

    #[test]
    fn the_old_client_and_the_starter_make_way() {
        let phoenix = Path::new(r"C:\Discord\phoenix-2.0.1\Discord.exe");
        for (other, ends) in [
            (r"C:\Discord\app-1.0.9275\Discord.exe", true),
            (r"c:\discord\App-1.0.9275\discord.exe", true),
            (r"C:\Discord\Discord.exe", true),
            (r"C:\Discord\phoenix-2.0.1\Discord.exe", false),
            (r"C:\Discord\Update.exe", false),
            (r"C:\Discord\other\Discord.exe", false),
            (r"C:\DiscordPTB\app-1.0.1\Discord.exe", false),
        ] {
            assert_eq!(is_other_client(Path::new(other), phoenix), ends, "{other}");
        }
        let chosen = Path::new(r"C:\Discord\mine\Discord.exe");
        let old = Path::new(r"C:\Discord\app-1.0.9275\Discord.exe");
        assert!(!is_other_client(old, chosen));
    }

    #[test]
    fn this_program_is_running() {
        let own = std::env::current_exe().unwrap();
        assert!(running(&own).unwrap().contains(&std::process::id()));
        assert!(
            running(&own.with_file_name("phoenix-0.exe"))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn quoting() {
        let arguments = [r"a b", r#"say "x""#, r"C:\end\", r#"\""#, ""].map(OsString::from);
        let line = String::from_utf16(&command_line(Path::new(r"C:\p q.exe"), &arguments)).unwrap();
        assert_eq!(
            line,
            "\"C:\\p q.exe\" \"a b\" \"say \\\"x\\\"\" \"C:\\end\\\\\" \"\\\\\\\"\" \"\"\0"
        );
    }
}
