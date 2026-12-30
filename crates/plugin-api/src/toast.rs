//! Short messages over Phoenix's window. The launcher and user plugins write them to a file in pawcord's folder,
//! and the payload takes them from there.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// The function that the payload has to hook to show any, as [`crate::native::NativeTarget::name`] has it.
pub const TARGET: &str = "app_flush";
/// Lines with a [`Toast`] each, as JSON.
const FILE: &str = r"state\toasts.jsonl";
/// In bytes. If nobody takes them, such as without the native part, no more are added.
const LARGEST: u64 = 32 << 10;
/// In characters.
const TITLE: usize = 80;
const BODY: usize = 200;
const SHORTEST: u32 = 1_000;
const LONGEST: u32 = 15_000;
const USUAL: u32 = 5_000;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    #[default]
    Info,
    Success,
    Warn,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Toast {
    pub title: String,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub level: Level,
    #[serde(default = "usual")]
    pub duration_ms: u32,
}

fn usual() -> u32 {
    USUAL
}

impl Toast {
    pub fn new(level: Level, title: &str) -> Self {
        Self {
            title: title.to_owned(),
            body: None,
            level,
            duration_ms: USUAL,
        }
    }

    /// Within all limits: each text on one line and cut if it is too long. `None` without a title.
    pub fn tidy(self) -> Option<Self> {
        let title = line(&self.title, TITLE);
        (!title.is_empty()).then(|| Self {
            title,
            body: self
                .body
                .map(|body| line(&body, BODY))
                .filter(|body| !body.is_empty()),
            level: self.level,
            duration_ms: self.duration_ms.clamp(SHORTEST, LONGEST),
        })
    }

    pub fn duration(&self) -> Duration {
        Duration::from_millis(self.duration_ms.into())
    }

    /// Hands it to the payload that uses this folder. `false` if it has no title, or if there are too many that
    /// nobody has taken.
    pub fn send(self, folder: &Path) -> io::Result<bool> {
        let Some(toast) = self.tidy() else {
            return Ok(false);
        };
        let mut text = serde_json::to_vec(&toast)?;
        text.push(b'\n');
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(folder.join(FILE))?;
        if file.metadata()?.len() + text.len() as u64 > LARGEST {
            return Ok(false);
        }
        // In one piece, since others may write too.
        file.write_all(&text)?;
        Ok(true)
    }

    /// Those since the last call. Lines that are none are left out.
    pub fn take(folder: &Path) -> Vec<Self> {
        let file = folder.join(FILE);
        let taken = file.with_extension("taken");
        // Moved away first, so that a toast meanwhile starts a new file.
        if std::fs::rename(&file, &taken).is_err() {
            return Vec::new();
        }
        let mut text = Vec::new();
        let read = File::open(&taken).and_then(|file| file.take(LARGEST).read_to_end(&mut text));
        let _ = std::fs::remove_file(&taken);
        if read.is_err() {
            return Vec::new();
        }
        text.split(|byte| *byte == b'\n')
            .filter_map(|line| serde_json::from_slice::<Self>(line).ok()?.tidy())
            .collect()
    }
}

fn line(text: &str, longest: usize) -> String {
    // Nothing that long is read to its end.
    let text: String = text.chars().take(longest * 16).collect();
    let words: Vec<_> = text
        .split(|c: char| c.is_control() || c.is_whitespace())
        .filter(|word| !word.is_empty())
        .collect();
    let line = words.join(" ");
    match line.char_indices().nth(longest) {
        Some((end, _)) => format!("{}…", line[..end].trim_end()),
        None => line,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits() {
        let toast = Toast {
            body: Some("\u{e9}".repeat(BODY * 20)),
            duration_ms: 0,
            ..Toast::new(Level::Warn, " two\r\nlines ")
        };
        let toast = toast.tidy().unwrap();
        assert_eq!(toast.title, "two lines");
        let body = toast.body.unwrap();
        assert_eq!(body.chars().count(), BODY + 1);
        assert!(body.ends_with('…'));
        assert_eq!(toast.duration_ms, SHORTEST);
        assert_eq!(Toast::new(Level::Info, " \n").tidy(), None);
        let long = Toast {
            duration_ms: u32::MAX,
            body: Some(" ".into()),
            ..Toast::new(Level::Info, "a")
        };
        let long = long.tidy().unwrap();
        assert_eq!((long.duration_ms, long.body), (LONGEST, None));
    }

    #[test]
    fn taken_once_and_never_too_many() {
        let folder = std::env::temp_dir().join(format!("pawcord-toasts-{}", std::process::id()));
        crate::folders::make(&folder).unwrap();
        assert_eq!(Toast::take(&folder), []);
        let toast = Toast::new(Level::Error, "a \"b\"");
        assert!(toast.clone().send(&folder).unwrap());
        std::fs::OpenOptions::new()
            .append(true)
            .open(folder.join(FILE))
            .unwrap()
            .write_all(b"no json\n{\"title\":\"x\",\"file\":\"y\"}\n{\"title\":\"c\"}\n")
            .unwrap();
        let others = Toast::new(Level::Info, "c");
        assert_eq!(Toast::take(&folder), [toast, others.clone()]);
        assert_eq!(Toast::take(&folder), []);

        let sent = (0..10_000).filter(|_| others.clone().send(&folder).unwrap());
        assert!(sent.count() < 1_000);
        let file = std::fs::metadata(folder.join(FILE)).unwrap();
        assert!(file.len() <= LARGEST);
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
