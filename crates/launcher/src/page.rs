//! The launcher's side of the pawcord pages in Phoenix's settings.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use anyhow::{Context, Result};
use pawcord_plugin_api::catalog::PLUGINS;
use pawcord_plugin_api::folders::{LOGS, THEMES};
use pawcord_plugin_api::page::{Action, BrokenPlugin, PageState, UserPluginInfo, replace};
use pawcord_plugin_api::theme::CONFIG_FILE;
use pawcord_plugin_api::toast::{Level, Toast};
use pawcord_plugin_api::{Plugin, css};
use pawcord_scripting::manifest::Manifest;
use pawcord_scripting::{Reloaded, Status, UserPlugins};
use time::OffsetDateTime;

use crate::config;

pub fn state(
    plugins: &UserPlugins,
    built_in: &[Arc<dyn Plugin>],
    banner: Option<String>,
) -> PageState {
    let info = |(id, manifest, status): (&str, Arc<Manifest>, _)| {
        let needs_unsafe_approval = matches!(status, Status::Blocked(_));
        let (settings, more) = plugins.settings(id);
        UserPluginInfo {
            id: id.to_owned(),
            name: manifest.name.clone(),
            version: manifest.version.clone(),
            author: manifest.author.clone(),
            about: manifest.description.clone(),
            problem: match status {
                Status::Failed(why) | Status::Blocked(why) => Some(why),
                Status::Off | Status::Running => None,
            },
            is_unsafe: plugins.is_unsafe(id),
            needs_unsafe_approval,
            settings,
            settings_note: more
                .then(|| "Its script has settings too. They show once it has run.".to_owned()),
        }
    };
    let broken = |(folder, problem): &(String, String)| BrokenPlugin {
        folder: folder.clone(),
        problem: problem.clone(),
    };
    PageState {
        plugins: plugins.list().map(info).collect(),
        broken: plugins.broken().iter().map(broken).collect(),
        pictures: built_in
            .iter()
            .map(|plugin| plugin.pictures())
            .find(|pictures| pictures.iter().any(Option::is_some))
            .unwrap_or_default(),
        banner,
    }
}

/// Does what a button asks for, except those that restart Phoenix or that a plugin has to do.
pub fn act(action: Action, data: &Path) -> Result<()> {
    match action {
        Action::Restart
        | Action::ResumeNormal
        | Action::SafeMode
        | Action::ClearMessages
        | Action::ReloadPlugins => {}
        // Not the program for .toml files, since many computers have none.
        Action::OpenConfig => open("notepad.exe", &data.join(CONFIG_FILE))?,
        Action::OpenPlugins | Action::OpenThemes => {
            let folder = data.join(match action {
                Action::OpenThemes => THEMES,
                _ => "plugins",
            });
            std::fs::create_dir_all(&folder)?;
            open("explorer.exe", &folder)?;
        }
        Action::OpenLogs => open("explorer.exe", &data.join(LOGS))?,
        // The Explorer opens it with the program that the user has for such files, or asks for one.
        Action::OpenQuickCss => open("explorer.exe", &quick_css(data)?)?,
        Action::ExportConfig => {
            let copy = back_up(data)?;
            tracing::info!("the settings are copied to {}", copy.display());
            open("explorer.exe", &data.join(BACKUPS))?;
        }
        Action::ResetConfig => {
            let copy = back_up(data)?;
            replace(&data.join(CONFIG_FILE), config::TEMPLATE.as_bytes())?;
            tracing::info!("settings reset; the old ones are in {}", copy.display());
        }
    }
    Ok(())
}

/// Has a built-in plugin forget what it has kept, if this is the action for that. `None` if not.
pub fn clear(action: Action, built_in: &[Arc<dyn Plugin>]) -> Option<Result<Toast>> {
    let info = PLUGINS
        .iter()
        .find(|info| info.clear.as_ref().is_some_and(|c| c.action == action))?;
    let plugin = built_in.iter().find(|plugin| plugin.name() == info.name)?;
    let done = Toast::new(Level::Success, &format!("{}: history cleared", info.name));
    Some(plugin.clear().map(|()| done).map_err(Into::into))
}

/// What to tell the user after their plugins were loaded again. `failed` of them are on, but don't run.
pub fn reloaded(found: &Reloaded, failed: usize) -> Toast {
    let mut says = vec![match found.all {
        1 => "1 plugin.".to_owned(),
        all => format!("{all} plugins."),
    }];
    if !found.new.is_empty() {
        says.push(format!("New: {}.", found.new.join(", ")));
    }
    if failed > 0 {
        says.push(format!("Not running: {failed}."));
    }
    if found.broken > 0 {
        says.push(format!("Left out: {}.", found.broken));
    }
    if found.needs_login {
        says.push("Restart Discord for names, voice and your user id.".to_owned());
    }
    let level = if failed + found.broken > 0 {
        Level::Warn
    } else {
        Level::Success
    };
    Toast {
        body: Some(says.join(" ")),
        ..Toast::new(level, "Plugins reloaded")
    }
}

/// The file with the user's own colours, made if it isn't there.
fn quick_css(data: &Path) -> Result<PathBuf> {
    let file = data.join(css::FILE);
    if !file.exists() {
        replace(&file, css::TEMPLATE.as_bytes())
            .with_context(|| format!("could not write {}", file.display()))?;
    }
    Ok(file)
}

const BACKUPS: &str = "backups";

/// Copies the settings as they are, also with a mistake in them.
fn back_up(data: &Path) -> Result<PathBuf> {
    let folder = data.join(BACKUPS);
    std::fs::create_dir_all(&folder)?;
    let now = OffsetDateTime::now_utc();
    let (hour, minute, second, milli) = now.time().as_hms_milli();
    let name = format!(
        "config-{}-{hour:02}{minute:02}{second:02}-{milli:03}.toml",
        now.date()
    );
    let copy = folder.join(name);
    std::fs::copy(data.join(CONFIG_FILE), &copy)
        .with_context(|| format!("could not write {}", copy.display()))?;
    Ok(copy)
}

/// With a program that comes with Windows, from its own folder.
fn open(program: &str, what: &Path) -> Result<()> {
    let windows = std::env::var_os("SystemRoot").context("no %SystemRoot%")?;
    Command::new(Path::new(&windows).join(program))
        .arg(what)
        .spawn()
        .with_context(|| format!("could not open {}", what.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reset_keeps_a_copy() {
        let data = std::env::temp_dir().join(format!("pawcord-reset-{}", std::process::id()));
        std::fs::create_dir_all(&data).unwrap();
        let file = data.join(CONFIG_FILE);
        // Also when it can't be read.
        std::fs::write(&file, "port = ").unwrap();
        act(Action::ResetConfig, &data).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), config::TEMPLATE);
        let copies: Vec<_> = std::fs::read_dir(data.join(BACKUPS)).unwrap().collect();
        assert_eq!(copies.len(), 1);
        let copy = copies[0].as_ref().unwrap().path();
        assert_eq!(std::fs::read_to_string(copy).unwrap(), "port = ");
        std::fs::remove_dir_all(&data).unwrap();
    }

    #[test]
    fn a_history_is_cleared_by_its_own_plugin() {
        let built_in: Vec<_> = pawcord_builtin::all(&Default::default(), None)
            .unwrap()
            .into_iter()
            .map(|(plugin, _)| plugin)
            .collect();
        let toast = clear(Action::ClearMessages, &built_in).unwrap().unwrap();
        assert_eq!(toast.title, "MessageLogger: history cleared");
        assert!(clear(Action::OpenLogs, &built_in).is_none());
    }

    #[test]
    fn a_reload_says_what_it_found() {
        let mut found = Reloaded {
            plugins: Vec::new(),
            new: vec!["Fresh".into()],
            all: 1,
            broken: 0,
            needs_login: false,
        };
        let toast = reloaded(&found, 0);
        assert_eq!(toast.level, Level::Success);
        assert_eq!(toast.body.unwrap(), "1 plugin. New: Fresh.");
        found.new.clear();
        (found.all, found.broken, found.needs_login) = (3, 1, true);
        let toast = reloaded(&found, 2);
        assert_eq!(toast.level, Level::Warn);
        let says = "3 plugins. Not running: 2. Left out: 1. Restart Discord for names, voice and your user id.";
        assert_eq!(toast.body.unwrap(), says);
    }

    #[test]
    fn quick_css_is_made_only_once() {
        let data = std::env::temp_dir().join(format!("pawcord-css-{}", std::process::id()));
        std::fs::create_dir_all(&data).unwrap();
        let file = quick_css(&data).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), css::TEMPLATE);
        std::fs::write(&file, ":root { }").unwrap();
        assert_eq!(quick_css(&data).unwrap(), file);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), ":root { }");
        std::fs::remove_dir_all(&data).unwrap();
    }

    #[test]
    fn plugins_with_a_mistake_are_listed_too() {
        let data = std::env::temp_dir().join(format!("pawcord-state-{}", std::process::id()));
        let good = data.join("plugins").join("good");
        std::fs::create_dir_all(&good).unwrap();
        std::fs::create_dir_all(data.join("plugins").join("bad")).unwrap();
        let manifest = "id = 'good'\nname = 'Good'\nversion = '1.2'\nauthor = 'me'\ndescription = 'does good'\nunsafe = true\n";
        std::fs::write(good.join("manifest.toml"), manifest).unwrap();
        let state = state(
            &pawcord_scripting::load(&data, &Default::default(), false),
            &[],
            None,
        );
        std::fs::remove_dir_all(&data).unwrap();
        assert_eq!(state.plugins.len(), 1);
        assert_eq!(state.plugins[0].name, "Good");
        assert_eq!(state.plugins[0].problem, None);
        assert!(state.plugins[0].is_unsafe && !state.plugins[0].needs_unsafe_approval);
        let json = serde_json::to_value(&state).unwrap();
        assert_eq!(json["plugins"][0]["unsafe"], true);
        assert_eq!(state.broken.len(), 1);
        assert_eq!(state.broken[0].folder, "bad");
    }

    #[test]
    fn a_plugin_that_waits_for_approval_says_so() {
        let data = std::env::temp_dir().join(format!("pawcord-waits-{}", std::process::id()));
        let folder = data.join("plugins").join("raw");
        std::fs::create_dir_all(&folder).unwrap();
        let manifest = "id = 'raw'\nname = 'Raw'\nversion = '1'\nauthor = 'me'\ndescription = 'd'\nunsafe = true\n";
        std::fs::write(folder.join("manifest.toml"), manifest).unwrap();
        std::fs::write(folder.join("index.js"), "").unwrap();
        let config: config::Config =
            toml::from_str("[user-plugins.raw]\nenabled = true\n").unwrap();
        let plugins = pawcord_scripting::load(
            &data,
            &config.user_plugins,
            config.general.allow_unsafe_plugins,
        );
        struct Nowhere;
        impl pawcord_plugin_api::EventInjector for Nowhere {
            fn inject(
                &self,
                _: &str,
                _: pawcord_plugin_api::Value,
            ) -> Result<(), pawcord_plugin_api::InjectError> {
                Ok(())
            }
        }
        let started = plugins.join(Vec::new());
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let context = pawcord_plugin_api::PluginContext {
            injector: std::sync::Arc::new(Nowhere),
        };
        runtime.block_on(started[0].start(context)).unwrap();
        let state = serde_json::to_value(state(&plugins, &[], None)).unwrap();
        drop(plugins);
        std::fs::remove_dir_all(&data).unwrap();
        let raw = &state["plugins"][0];
        assert_eq!(raw["unsafe"], true);
        assert_eq!(raw["needs_unsafe_approval"], true);
        let problem = raw["problem"].as_str().unwrap();
        assert!(problem.contains("allow_unsafe = true"), "{problem}");
    }
}
