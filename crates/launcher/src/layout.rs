//! Brings pawcord's folder from an earlier version, where all files lay side by side, into order.

use std::io::ErrorKind;
use std::path::Path;

use anyhow::{Context, Result};
use pawcord_plugin_api::folders::{DATA, LOGS, STATE};

/// The old lock. An earlier pawcord holds it open for as long as it runs.
const OLD_LOCK: &str = "pawcord.lock";

/// By the folder that they go to.
const MOVED: [(&str, &[&str]); 3] = [
    (
        DATA,
        &["ca.der", "ca.key", "deleted-messages.bin", "plugin-data"],
    ),
    (LOGS, &["pawcord.log", "payload.log"]),
    (
        STATE,
        &["offsets-cache.json", "page-state.json", "unclean-starts"],
    ),
];

/// Moves the files of an earlier version to where they are now. Returns those that had to stay. Only for the
/// one pawcord that runs, after [`pawcord_plugin_api::folders::make`].
pub fn tidy(folder: &Path) -> Result<Vec<&'static str>> {
    match std::fs::remove_file(folder.join(OLD_LOCK)) {
        Err(error) if error.kind() != ErrorKind::NotFound => {
            return Err(error).context("an earlier version of pawcord is running, close it first");
        }
        _ => {}
    }
    let mut stayed = Vec::new();
    for (to, names) in MOVED {
        for name in names {
            let (old, new) = (folder.join(name), folder.join(to).join(name));
            if !old.exists() {
                continue;
            }
            // Never over a newer one.
            if new.exists() {
                stayed.push(*name);
            } else if let Err(error) = std::fs::rename(&old, &new) {
                // Going on would start with a new CA or without what plugins have kept.
                if to == DATA {
                    return Err(error).with_context(|| {
                        format!("could not move {} to {}", old.display(), new.display())
                    });
                }
                stayed.push(*name);
            }
        }
    }
    Ok(stayed)
}

#[cfg(test)]
mod tests {
    use std::fs::{self, File};
    use std::os::windows::fs::OpenOptionsExt;

    use pawcord_plugin_api::folders;

    use super::*;

    #[test]
    fn an_old_folder_is_tidied_once() {
        let folder = std::env::temp_dir().join(format!("pawcord-layout-{}", std::process::id()));
        folders::make(&folder).unwrap();
        assert!(tidy(&folder).unwrap().is_empty());

        let write = |name: &str, text: &str| fs::write(folder.join(name), text).unwrap();
        let read = |name: &str| fs::read_to_string(folder.join(name)).unwrap();
        fs::create_dir_all(folder.join("plugin-data/a")).unwrap();
        write("plugin-data/a/storage.json", "{}");
        for name in ["ca.key", "pawcord.log", "unclean-starts", "config.toml"] {
            write(name, name);
        }
        write("deleted-messages.bin", "old");
        write("data/deleted-messages.bin", "new");

        // An earlier pawcord still runs, so nothing is touched.
        let lock = File::options()
            .create(true)
            .write(true)
            .truncate(false)
            .share_mode(0)
            .open(folder.join(OLD_LOCK))
            .unwrap();
        assert!(tidy(&folder).is_err());
        assert_eq!(read("ca.key"), "ca.key");
        drop(lock);

        assert_eq!(tidy(&folder).unwrap(), ["deleted-messages.bin"]);
        assert_eq!(read("data/plugin-data/a/storage.json"), "{}");
        assert_eq!(read("data/ca.key"), "ca.key");
        assert_eq!(read("logs/pawcord.log"), "pawcord.log");
        assert_eq!(read("state/unclean-starts"), "unclean-starts");
        assert_eq!(read("data/deleted-messages.bin"), "new");
        assert_eq!(read("deleted-messages.bin"), "old");
        assert_eq!(read("config.toml"), "config.toml");
        for gone in ["ca.key", "pawcord.log", "plugin-data", OLD_LOCK] {
            assert!(!folder.join(gone).exists(), "{gone}");
        }
        fs::remove_dir_all(&folder).unwrap();
    }
}
