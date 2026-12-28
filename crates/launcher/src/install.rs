//! `pawcord install`: gets a plugin from a Git repository, at one commit, and says what it asks for before it
//! writes anything into the plugins folder.
//!
//! Nothing is checked out. Only the manifest and the script are read, straight from Git's own storage, so
//! links, filters, hooks and other files of the repository have no part in it.

use std::ffi::OsString;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use pawcord_user_plugins::manifest::Manifest;

const HELP: &str = "\
Gets a plugin from a Git repository. Needs git.

pawcord install <https url> [options]

  --commit <id>    the commit to take; otherwise the newest one of the main branch
  --path <folder>  where the plugin is in the repository, if not at the top
  --data <folder>  pawcord's folder; otherwise %LocalAppData%\\pawcord
  --help           this text

It asks before it writes anything, and leaves a new plugin off. Later commits are never taken by themselves.";

/// Next to the script, so that the user can see where it is from.
const SOURCE_FILE: &str = "installed-from.toml";
/// As for plugins in general, in bytes.
const LARGEST: u64 = 1 << 20;

#[derive(Debug, Default)]
struct Options {
    url: String,
    commit: Option<String>,
    path: String,
    data: Option<PathBuf>,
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
        let text = |value: OsString| value.to_string_lossy().into_owned();
        match name.as_str() {
            "--help" | "-h" => return Ok(None),
            "--commit" => options.commit = Some(text(value()?)),
            "--path" => options.path = text(value()?),
            "--data" => options.data = Some(value()?.into()),
            _ if name.starts_with('-') => {
                bail!("unknown option {name}; see pawcord install --help")
            }
            _ if options.url.is_empty() => options.url = name,
            _ => bail!("only one URL at a time; see pawcord install --help"),
        }
    }
    if options.url.is_empty() {
        bail!("from where? See pawcord install --help");
    }
    let host = options.url.strip_prefix("https://").unwrap_or_default();
    let host = host.split('/').next().unwrap_or_default();
    if host.is_empty() || host.contains('@') {
        bail!("the URL has to start with https:// and can't have a name or password");
    }
    if let Some(commit) = &options.commit
        && !((7..=64).contains(&commit.len()) && commit.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        bail!("--commit needs the id of a commit, at least 7 digits; branches and tags can change");
    }
    let path = options.path.replace('\\', "/");
    options.path = path.trim_matches('/').to_owned();
    Ok(Some(options))
}

pub fn main(words: impl Iterator<Item = OsString>) -> Result<()> {
    let Some(options) = parse(words)? else {
        println!("{HELP}");
        return Ok(());
    };
    let data = match &options.data {
        Some(folder) => std::path::absolute(folder)?,
        None => PathBuf::from(std::env::var_os("LOCALAPPDATA").context("no %LocalAppData%")?)
            .join("pawcord"),
    };
    let clone = Repository::new(&options.url, "https")?;
    let found = clone.find(options.commit.as_deref(), &options.path)?;
    println!("{}", found.describe(&data));
    print!("\nInstall it? [y/N] ");
    std::io::stdout().flush()?;
    let mut answer = String::new();
    std::io::stdin().lock().read_line(&mut answer)?;
    if !["y", "yes"].contains(&answer.trim().to_ascii_lowercase().as_str()) {
        println!("Nothing was changed.");
        return Ok(());
    }
    let folder = found.install(&data)?;
    println!("Written to {}.", folder.display());
    println!("If it is new, start pawcord again and turn it on, on the page Plugins.");
    Ok(())
}

/// A copy of the repository without any files, deleted at the end.
struct Repository {
    folder: PathBuf,
    url: String,
}

impl Drop for Repository {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

fn run(command: &mut Command) -> Result<Vec<u8>> {
    let output = command
        // Never waits for a password that nobody is asked for.
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .context("could not start git; is it installed?")?;
    if !output.status.success() {
        bail!("git: {}", clean(&String::from_utf8_lossy(&output.stderr)));
    }
    Ok(output.stdout)
}

/// Text of others, without anything that a terminal would obey.
fn clean(text: &str) -> String {
    text.trim().replace(char::is_control, " ")
}

impl Repository {
    /// `protocol` is the only one that Git may use, whatever the repository says.
    fn new(url: &str, protocol: &str) -> Result<Self> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let name = format!("pawcord-install-{}-{now}", std::process::id());
        let clone = Self {
            folder: std::env::temp_dir().join(name),
            url: url.to_owned(),
        };
        run(Command::new("git")
            .args(["-c", "protocol.allow=never", "-c"])
            .arg(format!("protocol.{protocol}.allow=always"))
            .args(["clone", "--quiet", "--no-checkout", "--"])
            .arg(url)
            .arg(&clone.folder))?;
        Ok(clone)
    }

    fn git(&self, words: &[&str]) -> Result<Vec<u8>> {
        run(Command::new("git").arg("-C").arg(&self.folder).args(words))
    }

    fn text(&self, commit: &str, file: &str) -> Result<String> {
        let object = format!("{commit}:{file}");
        let size = String::from_utf8(self.git(&["cat-file", "-s", &object])?)?;
        if size.trim().parse::<u64>()? > LARGEST {
            bail!("{} is larger than 1 MB", clean(file));
        }
        String::from_utf8(self.git(&["cat-file", "blob", &object])?)
            .with_context(|| format!("{} is no text", clean(file)))
    }

    fn find(&self, commit: Option<&str>, path: &str) -> Result<Found> {
        let wanted = format!("{}^{{commit}}", commit.unwrap_or("HEAD"));
        let commit = self
            .git(&["rev-parse", "--verify", "--end-of-options", &wanted])
            .context("the repository has no such commit")?;
        let commit = clean(&String::from_utf8(commit)?);
        let below = |name: &str| {
            if path.is_empty() {
                name.to_owned()
            } else {
                format!("{path}/{name}")
            }
        };
        let files = self.git(&["ls-tree", "-r", "-z", "--name-only", &commit])?;
        let files = String::from_utf8_lossy(&files).into_owned();
        if !files.split('\0').any(|file| file == below("manifest.toml")) {
            let folders: Vec<String> = files
                .split('\0')
                .filter_map(|file| file.strip_suffix("/manifest.toml"))
                .map(clean)
                .collect();
            if folders.is_empty() {
                bail!("there is no manifest.toml in the repository");
            }
            bail!("choose a plugin with --path: {}", folders.join(", "));
        }
        let text = self.text(&commit, &below("manifest.toml"))?;
        // The folder is ours to name, so its name is always right.
        let id = toml::from_str::<toml::Table>(&text)
            .ok()
            .and_then(|table| Some(table.get("id")?.as_str()?.to_owned()))
            .unwrap_or_default();
        let manifest = Manifest::parse(&text, &id)
            .map_err(|error| anyhow::anyhow!("the manifest is wrong: {}", clean(&error)))?;
        let script = self.text(&commit, &below(&manifest.entry))?;
        Ok(Found {
            url: self.url.clone(),
            path: path.to_owned(),
            commit,
            manifest,
            text,
            script,
        })
    }
}

struct Found {
    url: String,
    path: String,
    commit: String,
    manifest: Manifest,
    text: String,
    script: String,
}

impl Found {
    fn describe(&self, data: &Path) -> String {
        let Manifest {
            id,
            name,
            version,
            author,
            description,
            permissions,
            allowed_hosts,
            interests,
            ..
        } = &self.manifest;
        let or_none = |list: Vec<String>| {
            if list.is_empty() {
                "none".to_owned()
            } else {
                list.join(", ")
            }
        };
        let routes = |routes: &[pawcord_user_plugins::manifest::WantedRoute]| {
            let one = |route: &pawcord_user_plugins::manifest::WantedRoute| {
                let method = route.method.as_deref().unwrap_or("any");
                clean(&format!("{method} {}", route.path))
            };
            or_none(routes.iter().map(one).collect())
        };
        let mut lines = vec![
            format!("{} {} by {}", clean(name), clean(version), clean(author)),
            clean(description),
            String::new(),
            format!("Id:          {id}"),
            format!("Commit:      {}", self.commit),
            format!(
                "Permissions: {}",
                or_none(permissions.iter().map(|p| format!("{p:?}")).collect())
            ),
            format!("Hosts:       {}", or_none(allowed_hosts.clone())),
            format!("Requests:    {}", routes(&interests.requests)),
            format!("Responses:   {}", routes(&interests.responses)),
            format!("Events:      {}", or_none(interests.events.clone())),
            format!(
                "Gateway ops: {}",
                or_none(interests.client_ops.iter().map(u64::to_string).collect())
            ),
        ];
        if self.manifest.is_unsafe {
            lines.push(
                "\nUNSAFE: once you allow it in config.toml, it can take over your account. Read all of it."
                    .to_owned(),
            );
        }
        if !allowed_hosts.is_empty() {
            lines.push("\nIt can send what it sees to these hosts.".to_owned());
        }
        if data.join("plugins").join(id).exists() {
            lines.push(format!(
                "\nThere is a plugin {id} already. It goes to the folder backups. If it is on, the new one runs at once."
            ));
        }
        lines.join("\n")
    }

    /// Returns the plugin's folder.
    fn install(&self, data: &Path) -> Result<PathBuf> {
        let id = &self.manifest.id;
        let plugins = data.join("plugins");
        let folder = plugins.join(id);
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        std::fs::create_dir_all(&plugins)?;
        // Not below `plugins`, where a pawcord that starts now would find it half written.
        let new = data.join(format!("new-plugin-{id}-{now}"));
        std::fs::create_dir(&new)?;
        let source = toml::Table::from_iter([
            ("url".to_owned(), self.url.as_str().into()),
            ("commit".to_owned(), self.commit.as_str().into()),
            ("path".to_owned(), toml::Value::from(self.path.as_str())),
        ]);
        std::fs::write(new.join("manifest.toml"), &self.text)?;
        std::fs::write(new.join(&self.manifest.entry), &self.script)?;
        std::fs::write(new.join(SOURCE_FILE), toml::to_string(&source)?)?;
        if folder.exists() {
            let backups = data.join("backups");
            std::fs::create_dir_all(&backups)?;
            std::fs::rename(&folder, backups.join(format!("plugin-{id}-{now}")))
                .with_context(|| format!("could not move the old {}", folder.display()))?;
        }
        std::fs::rename(&new, &folder)
            .with_context(|| format!("could not write {}", folder.display()))?;
        Ok(folder)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(line: &str) -> Result<Option<Options>> {
        parse(line.split_whitespace().map(OsString::from))
    }

    #[test]
    fn command_line() {
        let all = options("https://example.com/a.git --commit 0123abc --path a\\b/")
            .unwrap()
            .unwrap();
        assert_eq!(
            (all.url.as_str(), all.path.as_str()),
            ("https://example.com/a.git", "a/b")
        );
        for bad in [
            "",
            "http://example.com/a",
            "git@example.com:a",
            "https://me:pw@example.com/a",
            "file:///C:/a",
            "ext::calc",
            "https://example.com/a --commit main",
            "https://example.com/a --upload-pack=x",
        ] {
            assert!(options(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_plugin_comes_from_the_commit_that_was_asked_for() {
        let root =
            std::env::temp_dir().join(format!("pawcord-install-test-{}", std::process::id()));
        let (from, data) = (root.join("from"), root.join("data"));
        std::fs::create_dir_all(from.join("p")).unwrap();
        let git = |words: &[&str]| {
            let mut command = Command::new("git");
            command.arg("-C").arg(&from);
            command.args(["-c", "user.name=t", "-c", "user.email=t@example.com"]);
            command.args(["-c", "commit.gpgsign=false", "-c", "core.autocrlf=false"]);
            String::from_utf8(run(command.args(words)).unwrap()).unwrap()
        };
        let write = |script: &str, more: &str| {
            let head = "id = 'abc'\nname = \"A\\u001b[31m\"\nversion = '1'\nauthor = 'a'\ndescription = 'd'\n";
            std::fs::write(from.join("p/manifest.toml"), format!("{head}{more}")).unwrap();
            std::fs::write(from.join("p/index.js"), script).unwrap();
            git(&["add", "."]);
            git(&["commit", "--quiet", "-m", "x"]);
            git(&["rev-parse", "HEAD"]).trim().to_owned()
        };
        git(&["init", "--quiet"]);
        let first = write("// 1", "");
        write("// 2", "allowed_hosts = ['example.com']");

        let url = format!("file:///{}", from.display().to_string().replace('\\', "/"));
        assert!(Repository::new(&url, "https").is_err());
        let clone = Repository::new(&url, "file").unwrap();
        let error = clone.find(None, "").err().unwrap();
        assert!(error.to_string().contains("--path: p"), "{error}");
        assert!(clone.find(Some("0123456789"), "p").is_err());

        let old = clone.find(Some(&first), "p").unwrap();
        assert!(!old.describe(&data).contains('\u{1b}'));
        let folder = old.install(&data).unwrap();
        let script = || std::fs::read_to_string(folder.join("index.js")).unwrap();
        assert_eq!(script(), "// 1");
        let source = std::fs::read_to_string(folder.join(SOURCE_FILE)).unwrap();
        assert!(source.contains(&first));

        let new = clone.find(None, "p").unwrap();
        let about = new.describe(&data);
        assert!(
            about.contains("example.com") && about.contains("already"),
            "{about}"
        );
        new.install(&data).unwrap();
        assert_eq!(script(), "// 2");
        let backups = std::fs::read_dir(data.join("backups")).unwrap().count();
        assert_eq!(backups, 1);
        drop(clone);
        std::fs::remove_dir_all(&root).unwrap();
    }
}
