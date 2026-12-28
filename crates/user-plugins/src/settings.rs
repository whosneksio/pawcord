//! What the user can set, declared in `manifest.toml`, in the script with `defineSettings`, or in both.

use std::fmt;

use pawcord_plugin_api::Value;
use pawcord_plugin_api::setting::Setting;
use serde::de::{Deserialize, Deserializer, MapAccess, Visitor};
use serde_json::Map;

use crate::manifest::{ALLOW_UNSAFE, is_word};

/// In the order in which they are declared.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Settings(Vec<(String, Setting)>);

impl<'de> Deserialize<'de> for Settings {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        struct Entries;
        impl<'de> Visitor<'de> for Entries {
            type Value = Settings;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("settings by their keys")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Settings, A::Error> {
                let mut settings = Vec::new();
                while let Some(entry) = map.next_entry()? {
                    settings.push(entry);
                }
                Ok(Settings(settings))
            }
        }
        from.deserialize_map(Entries)
    }
}

impl Settings {
    pub fn iter(&self) -> impl Iterator<Item = (&str, &Setting)> {
        self.0.iter().map(|(key, setting)| (key.as_str(), setting))
    }

    fn has(&self, key: &str) -> bool {
        self.0.iter().any(|(known, _)| known == key)
    }

    pub fn check(&self) -> Result<(), String> {
        for (key, setting) in self.iter() {
            if !is_word(key, b"-_") || key == "enabled" || key == ALLOW_UNSAFE {
                return Err(format!("a setting can't be called {key:?}"));
            }
            setting
                .validate()
                .map_err(|error| format!("settings.{key}: {error}"))?;
        }
        Ok(())
    }

    /// All of them, with the user's values where there are some.
    pub fn values(&self, config: &toml::Table) -> Result<Map<String, Value>, String> {
        if let Some(key) = config
            .keys()
            .find(|key| *key != ALLOW_UNSAFE && !self.has(key))
        {
            return Err(format!("there is no setting {key}"));
        }
        self.known_values(config)
    }

    /// As [`Self::values`], but the user may have set more.
    fn known_values(&self, config: &toml::Table) -> Result<Map<String, Value>, String> {
        self.iter()
            .map(|(key, setting)| {
                let value = value_of(key, setting, config).map_err(|e| format!("{key} {e}"))?;
                Ok((key.to_owned(), value))
            })
            .collect()
    }
}

/// The user's value, or the default if there is none.
pub fn value_of(key: &str, setting: &Setting, config: &toml::Table) -> Result<Value, String> {
    match config.get(key) {
        // What JSON doesn't have becomes something that no setting takes.
        Some(value) => setting.check(&serde_json::to_value(value).unwrap_or_default()),
        None => Ok(setting.default.clone()),
    }
}

/// The settings of a script that is being loaded and may define more.
pub struct Declared {
    pub settings: Settings,
    config: toml::Table,
    /// Whether `defineSettings` can't be called any more.
    closed: bool,
    /// What was wrong with it, also if the script went on.
    problem: Option<String>,
}

impl Declared {
    pub fn new(settings: Settings, config: toml::Table) -> Self {
        Self {
            settings,
            config,
            closed: false,
            problem: None,
        }
    }

    /// As JSON. What the script has yet to define may be missing.
    pub fn values(&self) -> Result<String, String> {
        let values = self.settings.known_values(&self.config)?;
        Ok(Value::Object(values).to_string())
    }

    /// For `defineSettings`. Gives all values, and the keys that the manifest has too.
    pub fn define(&mut self, json: &str) -> Result<(String, Vec<String>), String> {
        if self.closed {
            return Err("defineSettings works only once, while the script is loaded".to_owned());
        }
        self.closed = true;
        let result = self.add(json);
        self.problem = result.as_ref().err().cloned();
        result
    }

    fn add(&mut self, json: &str) -> Result<(String, Vec<String>), String> {
        let wrong = |error: String| format!("defineSettings: {error}");
        let new: Settings = serde_json::from_str(json).map_err(|error| wrong(error.to_string()))?;
        new.check().map_err(wrong)?;
        let mut twice = Vec::new();
        for (key, setting) in new.0 {
            // The manifest can be read without running anything, so it has the last word.
            if self.settings.has(&key) {
                twice.push(key);
            } else {
                self.settings.0.push((key, setting));
            }
        }
        Ok((self.values()?, twice))
    }

    /// Once the script is loaded. An error if the user has set something that there isn't.
    pub fn close(&mut self) -> Result<(), String> {
        self.closed = true;
        match self.problem.take() {
            Some(problem) => Err(problem),
            None => self.settings.values(&self.config).map(drop),
        }
    }
}
