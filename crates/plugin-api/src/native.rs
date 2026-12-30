//! What the payload did to Phoenix, for the launcher to show. The payload writes it once per start of Phoenix,
//! on the thread that sets it up and before Phoenix runs.

use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::page::replace;

/// [`NativeReport`] as JSON, in pawcord's folder until the launcher takes it.
const REPORT_FILE: &str = r"state\native-report.json";

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeReport {
    pub process: u32,
    /// The file name of the program.
    pub program: String,
    pub base: u64,
    pub build: String,
    /// What finding and hooking took.
    pub took_ms: u64,
    /// Where the addresses are from. `None` if none were needed.
    pub source: Option<Source>,
    pub targets: Vec<NativeTarget>,
    /// Each feature that is out, and why.
    pub off: Vec<(String, String)>,
    /// Why nothing of the native part was tried, or what else there is to know.
    pub note: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    /// An earlier search of the same program.
    Cache,
    Scan,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeTarget {
    pub name: String,
    /// From the base of the program. `None` if it was not found.
    pub rva: Option<u32>,
    /// Of the function. `None` for an entry of the import table.
    pub size: Option<u32>,
    pub status: NativeStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NativeStatus {
    /// Calls to it come to pawcord first.
    Hooked,
    /// Found, for pawcord to call or to read from.
    Resolved,
    /// Not hooked, and its feature goes on without it.
    Fallback,
    /// Found, but its feature is out.
    Disabled,
    /// Not in this Phoenix, so its feature is out.
    Missing,
}

impl NativeReport {
    pub fn write(&self, folder: &Path) -> io::Result<()> {
        replace(&folder.join(REPORT_FILE), &serde_json::to_vec(self)?)
    }

    /// The one since the last call, if there is one.
    pub fn take(folder: &Path) -> Option<Self> {
        let file = folder.join(REPORT_FILE);
        let taken = file.with_extension("taken");
        // Moved away first, so that the report of another start meanwhile is not lost.
        std::fs::rename(&file, &taken).ok()?;
        let text = std::fs::read(&taken);
        let _ = std::fs::remove_file(&taken);
        serde_json::from_slice(&text.ok()?).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_report_is_taken_once() {
        let folder = std::env::temp_dir().join(format!("pawcord-native-{}", std::process::id()));
        crate::folders::make(&folder).unwrap();
        assert_eq!(NativeReport::take(&folder), None);
        let report = NativeReport {
            base: 0x7ff6_a120_0000,
            source: Some(Source::Cache),
            targets: vec![NativeTarget {
                name: "a".into(),
                rva: Some(1),
                size: None,
                status: NativeStatus::Hooked,
            }],
            off: vec![("b".into(), "c".into())],
            ..NativeReport::default()
        };
        report.write(&folder).unwrap();
        assert_eq!(NativeReport::take(&folder), Some(report));
        assert_eq!(NativeReport::take(&folder), None);
        std::fs::write(folder.join(REPORT_FILE), "{").unwrap();
        assert_eq!(NativeReport::take(&folder), None);
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
