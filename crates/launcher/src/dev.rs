//! `pawcord dev`: runs one plugin without Phoenix and without Discord, and shows what it makes of recorded or
//! made-up requests and events. Again after each change of its files.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, bail};
use pawcord_plugin_api::folders;
use pawcord_plugin_api::page::{ALLOW_UNSAFE_PLUGINS, GENERAL, USER_PLUGINS};
use pawcord_plugin_api::theme::CONFIG_FILE;
use pawcord_plugin_api::toast::Toast;
use pawcord_plugin_api::{EventInjector, InjectError, PluginContext, Value};
use pawcord_scripting::replay::{self, Outcome, REPLAY_FILE, Step};
use pawcord_scripting::{LOG_TARGET, Status, load_one};
use tracing_subscriber::EnvFilter;

use crate::console;

const HELP: &str = "\
Runs one plugin without Phoenix, and again after each change of its files.

pawcord dev <folder> [options]

  --events <file>    what to play to it; otherwise replay.jsonl in its folder, otherwise made-up samples
  --set <key=value>  a setting, with the value as in config.toml; may be there several times
  --allow-unsafe     lets a plugin with unsafe = true run
  --once             ends after one run, with an error if the plugin made a mistake
  --help             this text

pawcord --record <folder> makes a replay.jsonl while you use Phoenix.
http.fetch asks the real hosts. Storage is empty at the start, and gone at the end.";

/// For timers and answers of `http.fetch`, with `--once`.
const REST: Duration = Duration::from_secs(2);
const PAUSE: Duration = Duration::from_millis(200);
/// Of a value on one line, in characters.
const LONGEST: usize = 2000;

#[derive(Debug, Default)]
pub struct Options {
    pub folder: PathBuf,
    pub events: Option<PathBuf>,
    pub settings: toml::Table,
    pub allow_unsafe: bool,
    pub once: bool,
}

/// `None` if the user only wants the help.
fn parse(mut words: impl Iterator<Item = OsString>) -> Result<Option<Options>> {
    let mut options = Options::default();
    while let Some(word) = words.next() {
        let name = word.to_string_lossy().into_owned();
        let mut value = || {
            words
                .next()
                .with_context(|| format!("{name} needs a value"))
        };
        match name.as_str() {
            "--help" | "-h" => return Ok(None),
            "--once" => options.once = true,
            "--allow-unsafe" => options.allow_unsafe = true,
            "--events" => options.events = Some(value()?.into()),
            "--set" => {
                let line = value()?.to_string_lossy().into_owned();
                let more: toml::Table = toml::from_str(&line)
                    .or_else(|error| {
                        // `--set word=hello` is easier to type than one with quotes in it.
                        let (key, text) = line.split_once('=').ok_or(error)?;
                        Ok::<_, toml::de::Error>(toml::Table::from_iter([(
                            key.trim().to_owned(),
                            toml::Value::from(text.trim()),
                        )]))
                    })
                    .with_context(|| format!("--set {line} is not key=value"))?;
                options.settings.extend(more);
            }
            _ if name.starts_with('-') => bail!("unknown option {name}; see pawcord dev --help"),
            _ if options.folder.as_os_str().is_empty() => options.folder = word.into(),
            _ => bail!("only one folder at a time; see pawcord dev --help"),
        }
    }
    if options.folder.as_os_str().is_empty() {
        bail!("which folder? See pawcord dev --help");
    }
    options.folder = std::path::absolute(&options.folder)?;
    Ok(Some(options))
}

pub async fn main(words: impl Iterator<Item = OsString>) -> Result<()> {
    let Some(options) = parse(words)? else {
        println!("{HELP}");
        return Ok(());
    };
    tracing_subscriber::fmt()
        .with_ansi(console::colours())
        .with_env_filter(EnvFilter::new(format!("info,{LOG_TARGET}=debug")))
        .event_format(console::WindowLines)
        .init();
    let data = std::env::temp_dir().join(format!("pawcord-dev-{}", std::process::id()));
    folders::make(&data)?;
    let result = tokio::select! {
        result = follow(&options, &data) => result,
        _ = tokio::signal::ctrl_c() => Ok(()),
    };
    let _ = std::fs::remove_dir_all(&data);
    result
}

struct Printer;

impl EventInjector for Printer {
    fn inject(&self, event: &str, data: Value) -> Result<(), InjectError> {
        println!("  inject {event} {}", short(&data.to_string()));
        Ok(())
    }
}

fn short(text: &str) -> String {
    let mut shown: String = text.chars().take(LONGEST).collect();
    if shown.len() < text.len() {
        shown.push('…');
    }
    shown.replace(char::is_control, " ")
}

/// Times of the files that a run depends on.
fn stamp(options: &Options) -> Vec<(PathBuf, Option<SystemTime>)> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(&options.folder)
        .into_iter()
        .flatten()
        .filter_map(|entry| Some(entry.ok()?.path()))
        .collect();
    files.extend(options.events.clone());
    files.sort();
    files
        .into_iter()
        .map(|file| {
            let time = std::fs::metadata(&file).and_then(|info| info.modified());
            (file, time.ok())
        })
        .collect()
}

fn show_toasts(data: &Path) {
    for toast in Toast::take(data) {
        let body = toast.body.as_deref().unwrap_or_default();
        println!(
            "  toast {:?}: {}",
            toast.level,
            short(&format!("{} {body}", toast.title))
        );
    }
}

async fn follow(options: &Options, data: &Path) -> Result<()> {
    loop {
        let seen = stamp(options);
        let round = Round::start(options, data).await;
        match &round {
            Ok(round) => round.play().await,
            Err(error) if options.once => bail!("{error:#}"),
            Err(error) => println!("{error:#}"),
        }
        if options.once {
            tokio::time::sleep(REST).await;
            show_toasts(data);
            return round.and_then(|round| round.judge());
        }
        println!("\nWaiting for changes. Ctrl+C ends.");
        while stamp(options) == seen {
            tokio::time::sleep(PAUSE).await;
            show_toasts(data);
        }
        println!("\n--- once more ---");
    }
}

/// The plugin from its start until its files change.
pub struct Round {
    handle: pawcord_scripting::UserPlugins,
    plugins: Vec<Arc<dyn pawcord_plugin_api::Plugin>>,
    id: &'static str,
    steps: Vec<Step>,
}

impl Round {
    pub async fn start(options: &Options, data: &Path) -> Result<Self> {
        let steps = steps(options)?;
        let id = options.folder.file_name().context("this is no folder")?;
        let id = id.to_string_lossy().into_owned();

        // As the user would write it. The plugin reads it again and again.
        let mut plugin = options.settings.clone();
        plugin.insert("enabled".to_owned(), true.into());
        if options.allow_unsafe {
            plugin.insert("allow_unsafe".to_owned(), true.into());
        }
        let table =
            |key: &str, value: toml::Value| toml::Table::from_iter([(key.to_owned(), value)]);
        let mut config = table(
            GENERAL,
            table(ALLOW_UNSAFE_PLUGINS, options.allow_unsafe.into()).into(),
        );
        config.insert(USER_PLUGINS.to_owned(), table(&id, plugin.into()).into());
        let text = toml::to_string(&config)?;
        std::fs::write(data.join(CONFIG_FILE), &text)?;
        let config: crate::config::Config = toml::from_str(&text)?;

        let handle = load_one(
            &options.folder,
            data,
            &config.user_plugins,
            options.allow_unsafe,
        );
        if let Some((_, problem)) = handle.broken().first() {
            bail!("the manifest is wrong: {problem}");
        }
        let plugins = handle.join(Vec::new());
        for plugin in &plugins {
            let injector = Arc::new(Printer);
            plugin.start(PluginContext { injector }).await?;
        }
        let (id, manifest, status) = handle.list().next().context("there is no plugin")?;
        match status {
            Status::Running => {}
            Status::Off => bail!("the plugin did not start"),
            Status::Blocked(_) => {
                bail!("the plugin asks for unsafe access; allow it with --allow-unsafe")
            }
            Status::Failed(why) => bail!("the plugin did not start: {why}"),
        }
        let interests = manifest.interests();
        let all = steps.len();
        let steps: Vec<Step> = steps
            .into_iter()
            .filter(|step| step.is_for(&interests))
            .collect();
        println!(
            "{} of {all} recorded or made-up steps are for {id}.",
            steps.len()
        );
        Ok(Self {
            handle,
            plugins,
            id,
            steps,
        })
    }

    pub async fn outcomes(&self) -> Vec<(&Step, Outcome)> {
        // Says who the user is, and what the channels of the samples are called.
        let ready = Step::Event {
            name: "READY".to_owned(),
            data: serde_json::json!({
                "user": { "id": "1", "username": "you", "global_name": "You" },
                "guilds": [{ "id": "4", "name": "Server", "channels": [
                    { "id": "7", "name": "general", "type": 0 },
                    { "id": "9", "name": "Voice", "type": 2 },
                ], "voice_states": [{ "user_id": "2", "channel_id": "9" }],
                    "presences": [{ "user": { "id": "2" }, "status": "online", "activities": [] }] }],
            }),
        };
        for plugin in &self.plugins {
            ready.play(&**plugin).await;
        }
        let mut all = Vec::new();
        for step in &self.steps {
            let mut last = Outcome::Allow;
            // The user's own is the last one. Before it are those that keep names and the like, which change nothing.
            for plugin in &self.plugins {
                last = step.play(&**plugin).await;
            }
            println!(
                "\n> {} {}",
                step.title(),
                short(&step.content().to_string())
            );
            match &last {
                Outcome::Allow => println!("  allow"),
                Outcome::Drop => println!("  drop"),
                Outcome::Modify(new) => {
                    println!(
                        "  modify {} {}",
                        new.title(),
                        short(&new.content().to_string())
                    );
                }
                Outcome::Respond(status, body) => println!("  respond {status} {}", short(body)),
            }
            all.push((step, last));
        }
        all
    }

    async fn play(&self) {
        self.outcomes().await;
    }

    /// An error if something went wrong; the log has said what.
    pub fn judge(&self) -> Result<()> {
        match self.handle.mistakes(self.id) {
            0 => Ok(()),
            mistakes => bail!("the plugin made {mistakes} mistakes"),
        }
    }
}

fn steps(options: &Options) -> Result<Vec<Step>> {
    let own = options.folder.join(REPLAY_FILE);
    let file = match &options.events {
        Some(file) => file.clone(),
        None if own.exists() => own,
        None => return Ok(replay::samples()),
    };
    let text = std::fs::read_to_string(&file)
        .with_context(|| format!("could not read {}", file.display()))?;
    replay::read(&text).map_err(|error| anyhow::anyhow!("{}: {error}", file.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(words: &[&str]) -> Result<Option<Options>> {
        parse(words.iter().map(OsString::from))
    }

    #[test]
    fn command_line() {
        let all = options(&["p", "--once", "--set", "n=5", "--set", "word=two words"]);
        let all = all.unwrap().unwrap();
        assert!(all.once && !all.allow_unsafe && all.folder.is_absolute());
        assert_eq!(all.settings["n"].as_integer(), Some(5));
        assert_eq!(all.settings["word"].as_str(), Some("two words"));
        assert!(options(&["--help"]).unwrap().is_none());
        for bad in [
            &[][..],
            &["a", "b"],
            &["a", "--what"],
            &["a", "--set"],
            &["a", "--set", "x"],
        ] {
            assert!(options(bad).is_err(), "{bad:?}");
        }
    }

    #[tokio::test]
    async fn a_starter_runs_with_the_samples() {
        let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/plugins");
        let data = std::env::temp_dir().join(format!("pawcord-dev-test-{}", std::process::id()));
        folders::make(&data).unwrap();
        let mut options = Options {
            folder: std::path::absolute(examples.join("hide-users")).unwrap(),
            settings: toml::from_str("users = ['2']").unwrap(),
            ..Options::default()
        };
        let round = Round::start(&options, &data).await.unwrap();
        let outcomes = round.outcomes().await;
        assert_eq!(outcomes.len(), 4);
        assert_eq!(outcomes[0].1, Outcome::Drop);
        assert!(matches!(outcomes[3].1, Outcome::Modify(_)));
        round.judge().unwrap();
        drop(round);
        options.settings = toml::from_str("nothing = 1").unwrap();
        let error = Round::start(&options, &data).await.err().unwrap();
        assert!(error.to_string().contains("nothing"), "{error}");
        std::fs::remove_dir_all(&data).unwrap();
    }
}
