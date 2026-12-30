//! Keeps crash reports from Sentry while NoTrack is on. They don't pass the proxy, so its plugin never
//! sees them. Phoenix's own don't find the host, see [`crate::net`]. Crash dumps are sent by a helper
//! without the payload, which has the address from its environment: it gets one where nobody answers.

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use pawcord_plugin_api::catalog::PLUGINS;
use pawcord_plugin_api::hosts;
use pawcord_plugin_api::theme::CONFIG_FILE;

use crate::STATE;

const PLUGIN: &str = "NoTrack";
/// Still a valid address, since the helper may not start without one.
const NOWHERE: &str = "127.0.0.1:1";

pub fn is_blocked(host: &str) -> bool {
    hosts::is_sentry(host) && is_on()
}

/// The environment for a new program, in the form of `CreateProcessW`, or `None` if it can stay.
pub fn environment<'a>(
    variables: impl Iterator<Item = (&'a OsStr, &'a OsStr)>,
) -> Option<Vec<u16>> {
    let mut changed = false;
    let mut block = Vec::new();
    for (name, value) in variables {
        block.extend(name.encode_wide());
        block.push(u16::from(b'='));
        match value.to_str().and_then(nowhere) {
            Some(value) => {
                changed = true;
                block.extend(value.encode_utf16());
            }
            None => block.extend(value.encode_wide()),
        }
        block.push(0);
    }
    block.push(0);
    (changed && is_on()).then_some(block)
}

/// `https://key@host/project` with another host, if it is one of Sentry's.
fn nowhere(address: &str) -> Option<String> {
    let (key, rest) = address.split_once('@')?;
    let (host, project) = rest.split_once('/')?;
    let host = host.split(':').next()?;
    (key.starts_with("https://") && hosts::is_sentry(host))
        .then(|| format!("{key}@{NOWHERE}/{project}"))
}

fn is_on() -> bool {
    STATE
        .get()
        .is_some_and(|state| is_on_in(&state.settings.state))
}

/// Read anew each time, as this is rare and the switch works without a restart. A file that can't be
/// read counts as one that says nothing.
fn is_on_in(folder: &Path) -> bool {
    let said = || {
        let text = std::fs::read_to_string(folder.join(CONFIG_FILE)).ok()?;
        let file: toml::Table = toml::from_str(&text).ok()?;
        file.get("plugins")?.get(PLUGIN)?.get("enabled")?.as_bool()
    };
    said().unwrap_or_else(|| {
        PLUGINS
            .iter()
            .any(|plugin| plugin.name == PLUGIN && plugin.on)
    })
}

#[cfg(test)]
mod tests {
    use super::{is_on_in, nowhere};

    #[test]
    fn only_addresses_of_sentry_change() {
        assert_eq!(
            nowhere("https://a1@o6.ingest.us.sentry.io/45").as_deref(),
            Some("https://a1@127.0.0.1:1/45")
        );
        for other in [
            "",
            "https://sentry.io/45",
            "https://a1@example.com/45",
            "https://a1@sentry.io.example.com/45",
            r"C:\a@sentry.io/b",
        ] {
            assert_eq!(nowhere(other), None, "{other}");
        }
    }

    #[test]
    fn the_switch_of_the_plugin_counts() {
        let folder = std::env::temp_dir().join(format!("pawcord-reports-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        assert!(is_on_in(&folder));
        for (text, on) in [
            ("", true),
            ("port = ", true),
            ("[plugins.NoTrack]\nenabled = false", false),
            ("[plugins.NoTrack]\nenabled = true", true),
        ] {
            std::fs::write(folder.join("config.toml"), text).unwrap();
            assert_eq!(is_on_in(&folder), on, "{text}");
        }
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
