//! The folders in pawcord's own. Only what the user edits, `config.toml` and `quick.css`, lies next to them.

use std::io;
use std::path::Path;

/// The logs of the last run.
pub const LOGS: &str = "logs";
/// The launcher's, in [`LOGS`].
pub const LOG_FILE: &str = "pawcord.log";
/// What can't be made again: the CA, and what plugins keep.
pub const DATA: &str = "data";
/// What pawcord and the payload tell each other or remember. Without it, pawcord only starts afresh.
pub const STATE: &str = "state";

/// The user's own themes, a CSS file each, see [`crate::css`].
pub const THEMES: &str = "themes";

/// Makes those that have to be there before anything is written.
pub fn make(folder: &Path) -> io::Result<()> {
    [LOGS, DATA, STATE, THEMES]
        .iter()
        .try_for_each(|name| std::fs::create_dir_all(folder.join(name)))
}
