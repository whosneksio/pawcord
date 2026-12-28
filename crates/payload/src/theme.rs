//! Writes the user's colours over Phoenix's own, in memory, before Phoenix has read them.

use std::path::Path;
use std::time::Instant;

use pawcord_hooks::{HookError, make_writable};
use pawcord_plugin_api::theme::{CONFIG_FILE, MARKER, Theme, json_range};
use pawcord_scanner::PeImage;

#[derive(Debug, thiserror::Error)]
enum ThemeError {
    #[error("could not read the settings: {0}")]
    File(#[from] std::io::Error),
    #[error("a mistake in the settings: {0}")]
    Settings(#[from] toml::de::Error),
    #[error("this Phoenix keeps its colours some other way")]
    NotFound,
    #[error("Phoenix's colours are not as expected: {0}")]
    Json(#[from] serde_json::Error),
    #[error("{0}")]
    Memory(#[from] HookError),
}

/// Errors stay in here: Phoenix then has its own colours.
///
/// # Safety
/// The program must not have started yet, so that nothing reads its colours meanwhile.
pub unsafe fn apply(image: &PeImage, folder: &Path) {
    // SAFETY: passed on.
    if let Err(error) = unsafe { try_apply(image, folder) } {
        tracing::warn!(%error, "no theme");
    }
}

/// # Safety
/// As [`apply`].
unsafe fn try_apply(image: &PeImage, folder: &Path) -> Result<(), ThemeError> {
    // Read here and not by the launcher, so a restart of Phoenix alone brings new colours.
    let theme = Theme::from_config(&std::fs::read_to_string(folder.join(CONFIG_FILE))?)?;
    if theme == Theme::default() {
        return Ok(());
    }
    let start = Instant::now();
    let section = image
        .section(".rdata")
        .ok_or(ThemeError::NotFound)?
        .range
        .clone();
    let (address, changes, unknown) = {
        let data = image.bytes(section.clone()).ok_or(ThemeError::NotFound)?;
        let marker = memchr::memmem::find(data, MARKER).ok_or(ThemeError::NotFound)?;
        let range = json_range(data, marker).ok_or(ThemeError::NotFound)?;
        let text = std::str::from_utf8(&data[range.clone()]).map_err(|_| ThemeError::NotFound)?;
        let result = theme.recolour(text)?;
        (text.as_ptr(), result.changes, result.unknown)
    };
    for name in unknown {
        tracing::warn!(name, "Phoenix has no colour of this name");
    }
    let count = changes.len();
    let Some(end) = changes.iter().map(|(at, digits)| at + digits.len()).max() else {
        return Ok(());
    };
    // SAFETY: constants of the program, which are data. No reference to them is left.
    let _writable = unsafe { make_writable(address.cast(), end) }?;
    for (at, digits) in changes {
        // SAFETY: inside the range that was just made writable, and the caller vouches that nobody
        // else uses it.
        unsafe {
            address
                .add(at)
                .cast_mut()
                .cast::<[u8; 8]>()
                .write_unaligned(digits)
        };
    }
    tracing::info!(colours = count, took = ?start.elapsed(), "theme applied");
    Ok(())
}
