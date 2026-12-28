//! What the launcher and the payload agree on.

use std::path::PathBuf;

/// Ends each line of a deleted message, for the payload to know it by. Three spaces without width: Phoenix
/// shows nothing, and people don't write that.
pub const DELETED_MARK: &str = "\u{200b}\u{200b}\u{200b}";

/// The payload's exported start function, run by a thread of its own once the DLL is loaded. Its
/// argument is [`Settings::to_text`].
pub const INIT_EXPORT: &str = "pawcord_init";

/// How much of pawcord a start of Phoenix gets.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Mode {
    #[default]
    Normal,
    /// Safe Mode: without the user's plugins, and of the native features only the settings pages.
    Safe,
    /// Safe Mode without any native feature, for when the settings pages may be the problem.
    Bare,
}

impl Mode {
    const ALL: [(Self, &'static str); 3] = [
        (Self::Normal, "normal"),
        (Self::Safe, "safe"),
        (Self::Bare, "bare"),
    ];

    fn word(self) -> &'static str {
        let known = Self::ALL.iter().find(|(mode, _)| *mode == self);
        known.map_or("", |(_, word)| word)
    }

    pub fn is_safe(self) -> bool {
        self != Self::Normal
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// The local port of the proxy.
    pub port: u16,
    /// The CA certificate, a DER file.
    pub ca: PathBuf,
    /// The payload's log file.
    pub log: PathBuf,
    /// The folder for the payload's own state.
    pub state: PathBuf,
    pub mode: Mode,
}

impl Settings {
    /// One value per line, which works because a Windows path can't contain a line break.
    pub fn to_text(&self) -> String {
        let Self {
            port,
            ca,
            log,
            state,
            mode,
        } = self;
        format!(
            "{port}\n{}\n{}\n{}\n{}",
            ca.display(),
            log.display(),
            state.display(),
            mode.word()
        )
    }

    pub fn from_text(text: &str) -> Option<Self> {
        let mut lines = text.split('\n');
        let settings = Self {
            port: lines.next()?.parse().ok().filter(|port| *port != 0)?,
            ca: lines.next()?.into(),
            log: lines.next()?.into(),
            state: lines.next()?.into(),
            mode: {
                let word = lines.next()?;
                Mode::ALL.iter().find(|(_, known)| *known == word)?.0
            },
        };
        lines.next().is_none().then_some(settings)
    }
}

#[cfg(test)]
mod tests {
    use super::{Mode, Settings};

    #[test]
    fn settings_survive_the_trip() {
        let settings = |mode| Settings {
            port: 4433,
            ca: r"C:\Users\Zoë Müller\ca.der".into(),
            log: r"C:\log".into(),
            state: r"C:\state".into(),
            mode,
        };
        for (mode, _) in Mode::ALL {
            let settings = settings(mode);
            assert_eq!(Settings::from_text(&settings.to_text()), Some(settings));
        }
        for bad in [
            "",
            "1",
            "0\na\nb\nc\nnormal",
            "x\na\nb\nc\nnormal",
            "1\na\nb\nc",
            "1\na\nb\nc\nd",
            "1\na\nb\nc\nnormal\n",
        ] {
            assert_eq!(Settings::from_text(bad), None, "{bad:?}");
        }
    }
}
