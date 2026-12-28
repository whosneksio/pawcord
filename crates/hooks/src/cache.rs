use std::collections::BTreeMap;
use std::io;
use std::path::PathBuf;

use pawcord_scanner::{BuildId, Rva};
use serde::{Deserialize, Serialize};

use crate::Resolved;

/// Goes up when the file means something else.
const VERSION: u32 = 1;

/// Where functions were found, in a JSON file. The addresses count from the start of the image, so they are
/// good wherever Windows loads it. They are only for one build of the program and one set of targets.
pub struct OffsetCache {
    file: PathBuf,
    build: String,
    targets: String,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Cached {
    pub offsets: BTreeMap<String, Rva>,
    /// Whether the search looked everywhere, so that what is not here is not in the program.
    pub complete: bool,
}

#[derive(Serialize, Deserialize)]
struct Content {
    version: u32,
    build: String,
    targets: String,
    complete: bool,
    offsets: BTreeMap<String, u32>,
}

impl OffsetCache {
    /// `targets` is [`crate::ResolutionPlan::key`].
    pub fn new(file: PathBuf, build: BuildId, targets: u64) -> Self {
        Self {
            file,
            build: format!("{:016x}", build.0),
            targets: format!("{targets:016x}"),
        }
    }

    /// `None` if there is no usable file, or one for another build or other targets.
    pub fn read(&self) -> Option<Cached> {
        let content: Content = serde_json::from_slice(&std::fs::read(&self.file).ok()?).ok()?;
        let fits = content.version == VERSION
            && content.build == self.build
            && content.targets == self.targets;
        fits.then(|| Cached {
            offsets: content
                .offsets
                .into_iter()
                .map(|(id, at)| (id, Rva(at)))
                .collect(),
            complete: content.complete,
        })
    }

    pub fn write(&self, resolved: &Resolved, complete: bool) -> io::Result<()> {
        let content = Content {
            version: VERSION,
            build: self.build.clone(),
            targets: self.targets.clone(),
            complete,
            offsets: resolved
                .iter()
                .map(|(id, at)| ((*id).to_owned(), at.0))
                .collect(),
        };
        // Replaced in one step, so a reader never sees half of it.
        let new = self.file.with_extension("new");
        std::fs::write(&new, serde_json::to_vec_pretty(&content)?)?;
        std::fs::rename(&new, &self.file)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_for_the_same_program_and_targets() {
        let file = std::env::temp_dir().join(format!("pawcord-offsets-{}", std::process::id()));
        let cache = |build, targets| OffsetCache::new(file.clone(), BuildId(build), targets);
        assert_eq!(cache(1, 1).read(), None);
        let resolved = Resolved::from([("a", Rva(0x10)), ("b", Rva(0x20))]);
        cache(1, 1).write(&resolved, true).unwrap();
        let read = cache(1, 1).read().unwrap();
        assert!(read.complete);
        assert_eq!(read.offsets["b"], Rva(0x20));
        assert_eq!(cache(2, 1).read(), None);
        assert_eq!(cache(1, 2).read(), None);

        let text = std::fs::read_to_string(&file).unwrap();
        for bad in [
            "",
            "0000000000000001\na 10\n",
            &text[..text.len() / 2],
            &text.replace("\"version\": 1", "\"version\": 0"),
        ] {
            std::fs::write(&file, bad).unwrap();
            assert_eq!(cache(1, 1).read(), None, "{bad}");
        }
        std::fs::remove_file(&file).unwrap();
    }
}
