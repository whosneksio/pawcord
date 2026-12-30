//! The DLL that runs inside Phoenix. It sends the connections to Discord to the local proxy, has the
//! proxy's certificate accepted in this process only, and comes along when Phoenix restarts itself.
//!
//! It must never link `gpui`: a second copy has other type ids and another layout than the one in
//! Phoenix. Native features go through [`pawcord_hooks::ResolutionPlan`] instead, see [`native`].

mod deleted;
mod editor;
mod knobs;
mod native;
mod net;
mod page;
mod quick;
mod reports;
mod respawn;
mod sidebar;
mod switches;
mod tabs;
mod theme;
mod tls;
mod toasts;

use std::ffi::c_void;
use std::fs::OpenOptions;
use std::panic::catch_unwind;
use std::path::PathBuf;
use std::ptr::{NonNull, null_mut};
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::{Mutex, OnceLock};

use pawcord_hooks::{HookError, IatHook, inject::INIT_OK};
use pawcord_plugin_api::bridge::Settings;
use pawcord_plugin_api::native::{NativeReport, NativeStatus, NativeTarget};
use pawcord_scanner::{ImageError, PeImage};
use tabs::Part;
use windows::Win32::Foundation::{HMODULE, MAX_PATH};
use windows::Win32::System::LibraryLoader::GetModuleFileNameW;
use windows::Win32::System::SystemServices::DLL_PROCESS_ATTACH;
use windows::core::{BOOL, PCWSTR};

#[derive(Debug, thiserror::Error)]
enum SetupError {
    #[error("the settings are missing or malformed")]
    Settings,
    #[error("this program was already set up")]
    Twice,
    #[error("could not read or write a file: {0}")]
    File(#[from] std::io::Error),
    #[error("the program's image is not usable: {0}")]
    Image(#[from] ImageError),
    #[error("{0}")]
    Hook(#[from] HookError),
}

impl SetupError {
    /// For the launcher, in case there isn't even a log.
    fn code(&self) -> u32 {
        match self {
            Self::Settings => 0x10,
            Self::Twice => 0x11,
            Self::File(_) => 0x12,
            Self::Image(_) => 0x13,
            Self::Hook(_) => 0x14,
        }
    }
}

/// Set before any hook goes in.
struct State {
    settings: Settings,
    /// The CA certificate itself.
    ca: Vec<u8>,
    dll: PathBuf,
}

static STATE: OnceLock<State> = OnceLock::new();
static MODULE: AtomicPtr<c_void> = AtomicPtr::new(null_mut());

/// Runs under the loader lock, where loading, waiting or starting a thread can lock up the process. So
/// it only remembers where the DLL is; [`pawcord_init`] does the work.
#[unsafe(no_mangle)]
extern "system" fn DllMain(module: HMODULE, reason: u32, _reserved: *mut c_void) -> BOOL {
    if reason == DLL_PROCESS_ATTACH {
        MODULE.store(module.0, Ordering::Release);
    }
    BOOL(1)
}

/// # Safety
/// `settings` must be null or point to UTF-16 text with a zero at the end.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn pawcord_init(settings: *mut c_void) -> u32 {
    if settings.is_null() {
        return SetupError::Settings.code();
    }
    // SAFETY: the caller's promise.
    let settings = unsafe { PCWSTR(settings.cast()).to_string() }.unwrap_or_default();
    match catch_unwind(|| set_up(&settings)) {
        Ok(Ok(())) => INIT_OK,
        Ok(Err(error)) => {
            tracing::error!(%error, "could not set up");
            error.code()
        }
        Err(_) => 0x1f,
    }
}

fn set_up(settings: &str) -> Result<(), SetupError> {
    let settings = Settings::from_text(settings).ok_or(SetupError::Settings)?;
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&settings.log)?;
    // An error means there is a log already, which can only be ours.
    let _ = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(Mutex::new(log))
        .try_init();

    let ca = std::fs::read(&settings.ca)?;
    let state = State {
        settings,
        ca,
        dll: own_path()?,
    };
    STATE.set(state).map_err(|_| SetupError::Twice)?;
    let state = STATE.get().ok_or(SetupError::Settings)?;

    let image = PeImage::current()?;
    // Each does nothing until the one after it is in; the last one starts sending connections our way.
    // If one fails, Phoenix therefore runs as if none were there.
    tls::install(&image)?;
    net::install(&image)?;
    let respawn = respawn::install(&image).err();
    if let Some(error) = &respawn {
        tracing::warn!(%error, "a restart of Phoenix will be without pawcord");
    }
    let mut shown = NativeReport {
        process: std::process::id(),
        program: std::env::current_exe()?
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
        base: image.base() as u64,
        build: format!("{:016x}", image.build_id().0),
        targets: tls::IMPORTS
            .into_iter()
            .chain(net::IMPORTS)
            .map(|import| import.shown(&image, true))
            .chain([respawn::CREATE_PROCESS.shown(&image, respawn.is_none())])
            .collect(),
        ..NativeReport::default()
    };
    // Without the first two, there is no page to say so.
    let part = |name, problem| Part { name, problem };
    let parts = vec![
        part("certificate of the proxy", None),
        part("connections through the proxy", None),
        part("pawcord after a restart", respawn.map(|e| e.to_string())),
    ];
    // SAFETY: the launcher and `respawn` start Phoenix suspended and let it go after this.
    unsafe { theme::apply(&image, &state.settings.state) };
    let Settings {
        state: folder,
        mode,
        ..
    } = &state.settings;
    native::start(&image, folder, *mode, parts, &mut shown);
    // Phoenix has not run yet, so this small file keeps nobody waiting.
    if let Err(error) = shown.write(&state.settings.state) {
        tracing::warn!(%error, "the launcher can't show what was hooked");
    }
    tracing::info!(
        process = std::process::id(),
        port = state.settings.port,
        "pawcord is in"
    );
    Ok(())
}

fn own_path() -> Result<PathBuf, SetupError> {
    let module = HMODULE(MODULE.load(Ordering::Acquire));
    let mut path = vec![0; MAX_PATH as usize];
    loop {
        // SAFETY: our own module, which is never unloaded.
        let len = unsafe { GetModuleFileNameW(Some(module), &mut path) } as usize;
        if len == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        if len < path.len() {
            return Ok(String::from_utf16_lossy(&path[..len]).into());
        }
        // It was cut short.
        path.resize(path.len() * 2, 0);
    }
}

/// A replaced import: where the real function is kept, and how to put the detour in.
struct Import {
    dll: &'static str,
    symbol: &'static str,
    real: AtomicPtr<c_void>,
}

impl Import {
    const fn new(dll: &'static str, symbol: &'static str) -> Self {
        Self {
            dll,
            symbol,
            real: AtomicPtr::new(null_mut()),
        }
    }

    /// # Safety
    /// `detour` must be a function with the import's exact signature.
    unsafe fn install(&'static self, image: &PeImage, detour: *const ()) -> Result<(), HookError> {
        let detour = NonNull::new(detour.cast_mut().cast()).ok_or(HookError::Unbound)?;
        // SAFETY: `PeImage::current` is loaded, and this DLL with its detours is never unloaded.
        unsafe { IatHook::install(image, self.dll, self.symbol, detour, &self.real) }?;
        Ok(())
    }

    /// For the launcher's window.
    fn shown(&self, image: &PeImage, hooked: bool) -> NativeTarget {
        let dll = self.dll.trim_end_matches(".dll");
        let slot = image.import_slot(self.dll, self.symbol);
        NativeTarget {
            name: format!("{dll}!{}", self.symbol),
            rva: slot.map(|slot| slot.0),
            size: None,
            status: match (hooked, slot) {
                (true, _) => NativeStatus::Hooked,
                (false, Some(_)) => NativeStatus::Disabled,
                (false, None) => NativeStatus::Missing,
            },
        }
    }

    /// The real function.
    ///
    /// # Safety
    /// `F` must be the import's function pointer type. Only call this from its detour, which can't run
    /// before the address is there.
    unsafe fn real<F: Copy>(&self) -> F {
        const { assert!(size_of::<F>() == size_of::<*mut c_void>()) };
        let real = self.real.load(Ordering::Acquire);
        // SAFETY: a function pointer as the caller says, and both have the size of a pointer.
        unsafe { std::mem::transmute_copy(&real) }
    }
}
