//! What a plugin keeps over restarts: `data\plugin-data\<id>\storage.json`.

use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::PathBuf;

use pawcord_plugin_api::Value;

const LIMIT: usize = 1 << 20;

pub struct Storage {
    folder: PathBuf,
    /// JSON texts.
    values: BTreeMap<String, String>,
    size: usize,
    changed: bool,
}

impl Storage {
    /// A file that can't be read is an error, so that it is not overwritten.
    pub fn open(folder: PathBuf) -> Result<Self, String> {
        let file = folder.join("storage.json");
        let values: BTreeMap<String, Value> = match std::fs::read(&file) {
            Err(error) if error.kind() == ErrorKind::NotFound => BTreeMap::new(),
            read => read
                .map_err(|error| error.to_string())
                .and_then(|text| serde_json::from_slice(&text).map_err(|error| error.to_string()))
                .map_err(|error| format!("could not read {}: {error}", file.display()))?,
        };
        let values: BTreeMap<_, _> = values
            .into_iter()
            .map(|(key, value)| (key, value.to_string()))
            .collect();
        Ok(Self {
            folder,
            size: values
                .iter()
                .map(|(key, value)| key.len() + value.len())
                .sum(),
            values,
            changed: false,
        })
    }

    pub fn get(&self, key: &str) -> Option<String> {
        self.values.get(key).cloned()
    }

    pub fn set(&mut self, key: String, json: String) -> Result<(), String> {
        let old = self.values.get(&key).map_or(0, |old| key.len() + old.len());
        let size = self.size - old + key.len() + json.len();
        if size > LIMIT {
            return Err("the storage is full, it holds 1 MB".to_owned());
        }
        self.size = size;
        self.values.insert(key, json);
        self.changed = true;
        Ok(())
    }

    pub fn delete(&mut self, key: &str) {
        if let Some(old) = self.values.remove(key) {
            self.size -= key.len() + old.len();
            self.changed = true;
        }
    }

    /// Writes changes, if there are any. A crash meanwhile leaves the old file.
    pub fn save(&mut self) -> std::io::Result<()> {
        if !std::mem::take(&mut self.changed) {
            return Ok(());
        }
        let members: Vec<String> = self
            .values
            .iter()
            .map(|(key, json)| format!("{}:{json}", Value::from(key.as_str())))
            .collect();
        std::fs::create_dir_all(&self.folder)?;
        let new = self.folder.join("storage.json.new");
        std::fs::write(&new, format!("{{{}}}", members.join(",\n")))?;
        std::fs::rename(new, self.folder.join("storage.json"))
    }
}
