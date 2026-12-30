//! Starts Discord Phoenix with pawcord in it, and serves the proxy for as long as Phoenix runs.
#![forbid(unsafe_code)]

use std::ffi::OsString;
use std::fs::File;
use std::net::{Ipv4Addr, SocketAddr};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use pawcord_builtin::{SAVED_FILE, SharedVault};
use pawcord_launcher::process::{
    Running, Suspended, check_dll, end_all, end_others, find_phoenix, inject_running, pulse,
    running,
};
use pawcord_launcher::safe_mode::{News, POLL, Pulse, Watchdog};
use pawcord_launcher::{config, console, dev, install, layout, page, store, window};
use pawcord_plugin_api::bridge::{Mode, Settings};
use pawcord_plugin_api::catalog::PLUGINS;
use pawcord_plugin_api::folders::{self, DATA, LOG_FILE, LOGS, STATE};
use pawcord_plugin_api::native::{NativeReport, NativeStatus};
use pawcord_plugin_api::page::{Action, STATE_FILE, replace};
use pawcord_plugin_api::theme::CONFIG_FILE;
use pawcord_plugin_api::toast::{self, Level, Toast};
use pawcord_plugin_api::{Plugin, PluginConfig};
use pawcord_proxy::{Banner, Proxy, Switches, Upstream};
use pawcord_scripting::replay::{REPLAY_FILE, Recorder};
use pawcord_scripting::{LOG_TARGET, Status, UserPlugins};
use tokio::signal::windows::{CtrlBreak, CtrlC, CtrlClose, ctrl_break, ctrl_c, ctrl_close};
use tokio::sync::mpsc;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, Registry, fmt, reload};

const HELP: &str = "\
Starts Discord Phoenix with pawcord.

pawcord [options] [-- arguments for Phoenix]
pawcord dev <folder>     try a plugin without Phoenix; see pawcord dev --help
pawcord install <url>    get a plugin from a Git repository; see pawcord install --help

  --exe <file>     Phoenix's program; otherwise the newest installed one
  --port <number>  the proxy's port on this computer; otherwise a free one
  --data <folder>  settings, certificate and logs; otherwise %LocalAppData%\\pawcord
  --safe-mode      without your own plugins and most native features
  --record <folder>  writes what the plugin in this folder is called for to its replay.jsonl
  --pid <number>   for development: go into a Phoenix that runs already
  --help           this text";

/// How long Phoenix may be gone before pawcord ends. A restart or an update takes a moment.
const GRACE: Duration = Duration::from_secs(30);

#[derive(Debug, Default)]
struct Options {
    exe: Option<PathBuf>,
    port: Option<u16>,
    data: Option<PathBuf>,
    pid: Option<u32>,
    record: Option<PathBuf>,
    safe_mode: bool,
    help: bool,
    arguments: Vec<OsString>,
}

fn parse(mut words: impl Iterator<Item = OsString>) -> Result<Options> {
    fn number<T: std::str::FromStr>(name: &str, value: &OsString) -> Result<T> {
        value
            .to_str()
            .and_then(|value| value.parse().ok())
            .with_context(|| format!("{name} needs a number"))
    }
    let mut options = Options::default();
    while let Some(word) = words.next() {
        let name = word.to_string_lossy().into_owned();
        match name.as_str() {
            "--" => {
                options.arguments = words.collect();
                break;
            }
            "--help" | "-h" => options.help = true,
            "--safe-mode" => options.safe_mode = true,
            "--exe" | "--port" | "--data" | "--pid" | "--record" => {
                let value = words
                    .next()
                    .with_context(|| format!("{name} needs a value"))?;
                match name.as_str() {
                    "--exe" => options.exe = Some(value.into()),
                    "--port" => options.port = Some(number(&name, &value)?),
                    "--data" => options.data = Some(value.into()),
                    "--record" => options.record = Some(value.into()),
                    _ => options.pid = Some(number(&name, &value)?),
                }
            }
            _ => bail!("unknown option {name}; see --help"),
        }
    }
    Ok(options)
}

#[tokio::main]
async fn main() {
    if let Err(error) = choose().await {
        eprintln!("Error: {error:?}");
        window::wait();
        std::process::exit(1);
    }
}

async fn choose() -> Result<()> {
    let mut words = std::env::args_os().skip(1).peekable();
    match words.peek().and_then(|word| word.to_str()) {
        Some("dev") => return dev::main(words.skip(1)).await,
        Some("install") => return install::main(words.skip(1)),
        _ => {}
    }
    let options = parse(words)?;
    if options.help {
        println!("{HELP}");
        return Ok(());
    }
    run(options).await
}

/// Changes what the log says. `None` if `RUST_LOG` decides that.
type LogLevel = Option<reload::Handle<EnvFilter, Registry>>;

fn filter(debug: bool) -> EnvFilter {
    if debug {
        EnvFilter::new("info,pawcord=debug")
    } else {
        // Scripts have a level for debugging too, and whoever writes one wants to see it.
        EnvFilter::new(format!("info,{LOG_TARGET}=debug"))
    }
}

/// To the window, and to a file with the log of this run only.
fn start_log(file: &Path, debug: bool, colours: bool) -> Result<LogLevel> {
    let from_user = EnvFilter::try_from_default_env().ok();
    let fixed = from_user.is_some();
    let (filter, level) = reload::Layer::new(from_user.unwrap_or_else(|| filter(debug)));
    let content =
        File::create(file).with_context(|| format!("could not write {}", file.display()))?;
    tracing_subscriber::registry()
        .with(filter)
        .with(
            fmt::layer()
                .with_ansi(colours)
                .event_format(console::WindowLines)
                .with_writer(std::io::stdout),
        )
        .with(
            fmt::layer()
                .with_ansi(false)
                .event_format(console::FileLines::default())
                .with_writer(Mutex::new(content)),
        )
        .init();
    Ok((!fixed).then_some(level))
}

async fn run(options: Options) -> Result<()> {
    let local = || {
        std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .context("no %LocalAppData%")
    };
    let data = match options.data {
        Some(folder) => std::path::absolute(folder)?,
        None => local()?.join("pawcord"),
    };
    folders::make(&data).with_context(|| format!("could not make {}", data.display()))?;
    let config_file = data.join(CONFIG_FILE);
    let config = config::load(&config_file)?;
    let chosen = options.exe.or(config.phoenix);
    let discord = local()?.join("Discord");
    let phoenix = match &chosen {
        Some(program) => std::path::absolute(program)?,
        None => find_phoenix(&discord)?,
    };
    let Some(_only) = only_one(&data)? else {
        if options.pid.is_some() {
            bail!("pawcord is running already");
        }
        let (action, how) = if options.safe_mode {
            (Action::SafeMode, " in Safe Mode")
        } else {
            (Action::Restart, "")
        };
        action.request(&data)?;
        println!("pawcord is running already, and now restarts Phoenix{how}.");
        return Ok(());
    };

    // Not earlier: a second pawcord that ends above must not empty the log of the first.
    let stayed = layout::tidy(&data)?;
    let colours = console::colours();
    let log = data.join(LOGS).join(LOG_FILE);
    let level = start_log(&log, config.general.debug, colours)?;
    for name in stayed {
        tracing::warn!(
            "{name} from an earlier version is still in {}",
            data.display()
        );
    }

    let certificate = data.join(DATA).join("ca.der");
    let authority = Arc::new(store::authority(
        &certificate,
        &data.join(DATA).join("ca.key"),
    )?);
    let vault: SharedVault = Arc::new(store::SealedFile(data.join(SAVED_FILE)));
    let plugins =
        pawcord_builtin::all(&config.plugins, Some(&vault)).map_err(|error| anyhow!(error))?;
    let states: Vec<_> = plugins.iter().map(|(p, on)| (p.name(), *on)).collect();
    let names: Vec<_> = states.iter().filter(|(_, on)| *on).map(|s| s.0).collect();
    let mut plugins: Vec<_> = plugins.into_iter().map(|(plugin, _)| plugin).collect();
    let built_in = plugins.clone();
    if let Some(folder) = options.record {
        // Behind the built-in ones, where the user's plugins are.
        let folder = std::path::absolute(folder)?;
        let recorder = Recorder::new(&folder).map_err(|error| anyhow!(error))?;
        plugins.push(Arc::new(recorder));
        tracing::warn!(
            "recording to {}: your login is left out, but messages are not, so look at it before you share it",
            folder.join(REPLAY_FILE).display()
        );
    }
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, options.port.unwrap_or(config.port)));
    let user_plugins = Arc::new(pawcord_scripting::load(
        &data,
        &config.user_plugins,
        config.general.allow_unsafe_plugins,
    ));
    let ours = plugins.len();
    let plugins = user_plugins.join(plugins);
    let proxy = Proxy::bind(address, authority, plugins, Upstream::discord()?)
        .await
        .with_context(|| format!("could not listen on {address}"))?;
    let switches = proxy.switches();
    for (name, on) in &states {
        switches.set(name, *on);
    }
    let banner = proxy.banner();
    banner.set(config.general.banner_in(&data));
    let settings = Settings {
        port: proxy.local_addr()?.port(),
        ca: certificate,
        log: data.join(LOGS).join("payload.log"),
        state: data,
        mode: Mode::Normal,
    };
    tracing::info!(
        port = settings.port,
        plugins = names.join(", "),
        "proxy ready"
    );
    // Phoenix may connect as soon as it runs.
    let proxy = tokio::spawn(proxy.run());

    // The log of the last run only. A missing one is made by the payload.
    let _ = std::fs::remove_file(&settings.log);
    let dll = std::env::current_exe()?.with_file_name("pawcord_payload.dll");
    // Meant for an earlier pawcord.
    Action::take(&settings.state);
    NativeReport::take(&settings.state);
    Toast::take(&settings.state);
    for old in ["native-addresses.txt", "native-starts.txt"] {
        let _ = std::fs::remove_file(settings.state.join(old));
    }
    let watchdog = Watchdog::new(&settings.state, options.safe_mode);
    let watchdog = Arc::new(Mutex::new(watchdog));
    let mut client = Client {
        phoenix,
        discord: chosen.is_none().then_some(discord),
        arguments: options.arguments,
        dll,
        settings,
        watchdog: watchdog.clone(),
        plugins: user_plugins.clone(),
    };
    // Before Phoenix starts, so that it never outlives a window that is closed meanwhile.
    tokio::spawn(end_with_window(
        ctrl_close()?,
        ctrl_c()?,
        ctrl_break()?,
        client.phoenix.clone(),
        watchdog,
    ));
    let (client, started) = tokio::task::spawn_blocking(move || {
        let started = client.first_start(options.pid);
        (client, started)
    })
    .await?;
    let started = started?;
    tracing::info!("Phoenix runs with pawcord. Closing this window closes Phoenix too.");

    tokio::spawn(follow(
        config_file,
        switches.clone(),
        built_in.clone(),
        level,
        banner.clone(),
    ));
    let (restart, restarts) = mpsc::channel(1);
    let folder = client.settings.state.clone();
    let mine = Mine {
        plugins: user_plugins,
        switches: switches.clone(),
        before: ours,
    };
    let window = Window { switches, banner };
    tokio::spawn(serve_page(folder, mine, built_in, restart, window));
    let watch = watch(started, client, restarts, options.pid.is_none());
    tokio::select! {
        result = watch => result?,
        result = proxy => result.context("the proxy stopped")?,
    }
    tracing::info!("Phoenix has ended");
    Ok(())
}

/// Holds the folder for this pawcord until it ends, however that happens. `None` if another one has it.
fn only_one(data: &Path) -> Result<Option<File>> {
    const SHARING_VIOLATION: i32 = 32;
    let file = data.join(STATE).join("pawcord.lock");
    match File::options()
        .create(true)
        .write(true)
        .truncate(false)
        .share_mode(0)
        .open(&file)
    {
        Ok(lock) => Ok(Some(lock)),
        Err(error) if error.raw_os_error() == Some(SHARING_VIOLATION) => Ok(None),
        Err(error) => Err(error).with_context(|| format!("could not open {}", file.display())),
    }
}

/// Windows ends pawcord five seconds after its window was closed.
const CLOSING: Duration = Duration::from_secs(4);

/// Ends Phoenix and then pawcord once the window is closed, or on Ctrl+C or Ctrl+Break in it.
async fn end_with_window(
    mut close: CtrlClose,
    mut c: CtrlC,
    mut pause: CtrlBreak,
    phoenix: PathBuf,
    watchdog: SharedWatchdog,
) {
    tokio::select! {
        _ = close.recv() => {}
        _ = c.recv() => {}
        _ = pause.recv() => {}
    }
    if window::waits() {
        std::process::exit(1);
    }
    tracing::info!("closing Phoenix too");
    // Another version that Phoenix or a restart went to in the meantime counts as the same client.
    let ended = tokio::task::spawn_blocking(move || end_all(&phoenix, CLOSING)).await;
    let code = match ended.map_err(anyhow::Error::from).and_then(|ended| ended) {
        Ok(()) => {
            // It was ended on purpose, however early, so this start doesn't count as a crash.
            lock(&watchdog).end();
            0
        }
        Err(error) => {
            tracing::error!("Phoenix goes on without pawcord: {error:#}");
            1
        }
    };
    std::process::exit(code)
}

type SharedWatchdog = Arc<Mutex<Watchdog>>;

fn lock(watchdog: &SharedWatchdog) -> MutexGuard<'_, Watchdog> {
    watchdog.lock().unwrap_or_else(|broken| broken.into_inner())
}

/// How to start Phoenix with pawcord in it.
struct Client {
    phoenix: PathBuf,
    /// Where to look for a newer version, unless the user chose a program.
    discord: Option<PathBuf>,
    arguments: Vec<OsString>,
    dll: PathBuf,
    settings: Settings,
    watchdog: SharedWatchdog,
    plugins: Arc<UserPlugins>,
}

impl Client {
    fn start(&mut self, pid: Option<u32>) -> Result<Option<Running>> {
        let mode = {
            let mut watchdog = lock(&self.watchdog);
            match pid {
                None => watchdog.begin(),
                // It has run for a while, so its end would say nothing about its start.
                Some(_) if watchdog.is_asked() => Mode::Safe,
                Some(_) => Mode::Normal,
            }
        };
        self.settings.mode = mode;
        self.plugins.hold(mode.is_safe());
        if mode.is_safe() {
            let why = if lock(&self.watchdog).is_asked() {
                "as you asked for"
            } else {
                "the last starts ended early or froze"
            };
            tracing::warn!(
                "SAFE MODE: {why}. Your own plugins and most native features are off. To go back, choose \
                 Resume Normal Mode on the pawcord page in Discord's settings."
            );
        }
        let started = self.start_in(pid);
        if started.is_err() {
            lock(&self.watchdog).cancel();
        }
        started
    }

    fn start_in(&self, pid: Option<u32>) -> Result<Option<Running>> {
        let failed = || {
            let log = self.settings.log.display();
            format!("Phoenix was not changed; {log} may say more")
        };
        if let Some(id) = pid {
            inject_running(id, &self.dll, &self.settings).with_context(failed)?;
            return Ok(None);
        }
        tracing::info!(program = %self.phoenix.display(), "starting Phoenix");
        let suspended = Suspended::start(&self.phoenix, &self.arguments)?;
        // On an error, dropping it ends the process, which has not done anything yet.
        suspended
            .inject(&self.dll, &self.settings)
            .with_context(failed)?;
        suspended.resume().map(Some)
    }

    /// A Discord that runs already is without pawcord, so it makes way for one with it.
    fn first_start(&mut self, pid: Option<u32>) -> Result<Option<Running>> {
        if pid.is_none() {
            check_dll(&self.dll)?;
            // First, as the starter among them could still start a Phoenix.
            end_others(&self.phoenix, Duration::from_secs(10))?;
            if !running(&self.phoenix)?.is_empty() {
                return self.restart(Action::Restart);
            }
        }
        self.start(pid)
    }

    /// `how` is one of the actions that restart Phoenix.
    fn restart(&mut self, how: Action) -> Result<Option<Running>> {
        check_dll(&self.dll)?;
        tracing::info!("restarting Phoenix");
        end_all(&self.phoenix, Duration::from_secs(10))?;
        {
            let mut watchdog = lock(&self.watchdog);
            // It was ended on purpose, however early, so this start doesn't count as a crash.
            watchdog.end();
            match how {
                Action::ResumeNormal => watchdog.choose(false),
                Action::SafeMode => watchdog.choose(true),
                _ => {}
            }
        }
        if let Some(newest) = self.discord.as_deref().and_then(|d| find_phoenix(d).ok()) {
            self.phoenix = newest;
        }
        self.start(None)
    }
}

/// How long the log about a start of Phoenix waits for the plugins it lists.
const PLUGINS_START: Duration = Duration::from_secs(3);

/// Shows what the payload did to each Phoenix, also to one that Phoenix started itself.
struct Window {
    switches: Switches,
    banner: Banner,
}

impl Window {
    fn show(&self, report: &NativeReport, plugins: &UserPlugins, folder: &Path) {
        let mut active = console::Active {
            built_in: PLUGINS
                .iter()
                .filter(|plugin| self.switches.is_on(plugin.name))
                .map(|plugin| plugin.name.to_owned())
                .collect(),
            ..console::Active::default()
        };
        for (id, _, status) in plugins.list() {
            match status {
                Status::Running => active.user.push(id.to_owned()),
                Status::Blocked(_) | Status::Failed(_) => active.failed.push(id.to_owned()),
                Status::Off => {}
            }
        }
        console::log_start(report, &active);
        let shows_toasts = |target: &pawcord_plugin_api::native::NativeTarget| {
            target.name == toast::TARGET && target.status == NativeStatus::Hooked
        };
        if report.targets.iter().any(shows_toasts) {
            let count = active.built_in.len() + active.user.len();
            let plural = if count == 1 { "" } else { "s" };
            let text = format!("pawcord loaded - {count} plugin{plural} active");
            if let Err(error) = Toast::new(Level::Success, &text).send(folder) {
                tracing::debug!(%error, "no toast about the start");
            }
        }
    }
}

/// The user's plugins and their place in the proxy.
struct Mine {
    plugins: Arc<UserPlugins>,
    switches: Switches,
    /// How many others the proxy has before them.
    before: usize,
}

impl Mine {
    /// Loads all of them again, also new ones, and says how that went.
    async fn reload(&self) -> Toast {
        let plugins = self.plugins.clone();
        // Scripts that stop are waited for.
        let found = tokio::task::spawn_blocking(move || plugins.reload_all()).await;
        let mut found = match found
            .map_err(|error| error.to_string())
            .and_then(|found| found)
        {
            Ok(found) => found,
            Err(error) => {
                tracing::warn!("the plugins were not loaded again: {error}");
                return Toast {
                    body: Some("There is a mistake in config.toml.".to_owned()),
                    ..Toast::new(Level::Error, "Plugins not reloaded")
                };
            }
        };
        let plugins = std::mem::take(&mut found.plugins);
        self.switches.replace(self.before, plugins).await;
        let failed = |status| matches!(status, Status::Failed(_) | Status::Blocked(_));
        let failed = (self.plugins.list())
            .filter(|(.., status)| failed(status.clone()))
            .count();
        tracing::info!(plugins = found.all, new = ?found.new, failed, "loaded your plugins again");
        page::reloaded(&found, failed)
    }
}

/// Tells the pawcord pages about the user's plugins, and does what their buttons ask for.
async fn serve_page(
    folder: PathBuf,
    mine: Mine,
    built_in: Vec<Arc<dyn Plugin>>,
    restart: mpsc::Sender<Action>,
    window: Window,
) {
    let plugins = &mine.plugins;
    let send = |toast: Toast| {
        if let Err(error) = toast.send(&folder) {
            tracing::debug!(%error, "no toast about it");
        }
    };
    let mut last = None;
    let mut started = None;
    loop {
        if let Some(report) = NativeReport::take(&folder) {
            started = Some((report, Instant::now()));
        }
        if let Some((report, _)) =
            started.take_if(|(_, since)| !plugins.starting() || since.elapsed() > PLUGINS_START)
        {
            window.show(&report, plugins, &folder);
        }
        for action in Action::take(&folder) {
            if matches!(
                action,
                Action::Restart | Action::ResumeNormal | Action::SafeMode
            ) {
                // Full means that one is on its way.
                let _ = restart.try_send(action);
            } else if let Some(cleared) = page::clear(action, &built_in) {
                send(cleared.unwrap_or_else(|error| {
                    tracing::warn!(?action, "{error:#}");
                    Toast::new(
                        Level::Error,
                        "The history could not be cleared from the disk",
                    )
                }));
            } else if action == Action::ReloadPlugins {
                send(mine.reload().await);
            } else if let Err(error) = page::act(action, &folder) {
                tracing::warn!(?action, "a button of the page did not work: {error:#}");
            }
        }
        let now = page::state(plugins, &built_in, window.banner.link());
        if last.as_ref() != Some(&now) {
            let written = serde_json::to_vec(&now)
                .map_err(std::io::Error::from)
                .and_then(|text| replace(&folder.join(STATE_FILE), &text));
            match written {
                Ok(()) => last = Some(now),
                Err(error) => tracing::debug!(%error, "the page has old news, trying again"),
            }
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// Turns plugins on and off and gives the built-in ones their settings when the settings file says so, be it from
/// the page in Phoenix or by hand.
async fn follow(
    file: PathBuf,
    switches: Switches,
    built_in: Vec<Arc<dyn Plugin>>,
    level: LogLevel,
    banner: Banner,
) {
    let default = PluginConfig::default();
    let mut last = None;
    loop {
        // Its time alone could stay the same over two quick changes.
        let now = std::fs::read_to_string(&file).ok();
        if now.is_some() && now != last {
            match config::load(&file).and_then(|config| {
                let plugins =
                    pawcord_builtin::all(&config.plugins, None).map_err(|error| anyhow!(error))?;
                Ok((plugins, config))
            }) {
                Ok((plugins, config)) => {
                    if let Some(level) = &level {
                        let _ = level.reload(filter(config.general.debug));
                    }
                    let folder = file.parent().unwrap_or(Path::new(""));
                    banner.set(config.general.banner_in(folder));
                    for (plugin, on) in plugins {
                        if switches.set(plugin.name(), on) {
                            let state = if on { "on" } else { "off" };
                            tracing::info!(plugin = plugin.name(), "turned {state}");
                        }
                        let own = config.plugins.get(plugin.name()).unwrap_or(&default);
                        let running = built_in.iter().find(|p| p.name() == plugin.name());
                        if let Some(running) = running
                            && let Err(error) = running.configure(own, on).await
                        {
                            tracing::warn!(plugin = plugin.name(), %error, "keeps its settings");
                        }
                    }
                }
                Err(error) => tracing::warn!("the settings stay as they were: {error:#}"),
            }
            last = now;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
}

/// Returns once no Phoenix has been running for a while. `counts` unless the first one is not of our making.
async fn watch(
    mut first: Option<Running>,
    mut client: Client,
    mut restarts: mpsc::Receiver<Action>,
    mut counts: bool,
) -> Result<()> {
    /// An end with an error this soon counts as a start that failed.
    const START: Duration = Duration::from_secs(60);
    let mut started_at = Instant::now();
    let mut failed = false;
    let mut last_seen = Instant::now();
    let mut last_poll = Instant::now();
    while last_seen.elapsed() < GRACE {
        let pause = Duration::from_secs(2);
        if let Ok(Some(how)) = tokio::time::timeout(pause, restarts.recv()).await {
            let started;
            (client, started) = tokio::task::spawn_blocking(move || {
                let started = client.restart(how);
                (client, started)
            })
            .await?;
            started_at = Instant::now();
            failed = started.is_err();
            first = started.unwrap_or_else(|error| {
                tracing::error!("Phoenix did not restart: {error:#}");
                None
            });
            counts = true;
            last_seen = Instant::now();
            // Another click before Phoenix was gone.
            let _ = restarts.try_recv();
        }
        if let Some(code) = first.as_ref().and_then(Running::exit_code) {
            first = None;
            if code == 0 {
                // It was quit, however early, so this start doesn't count as a crash.
                lock(&client.watchdog).end();
            } else {
                lock(&client.watchdog).crash();
                if started_at.elapsed() < START {
                    failed = true;
                }
                tracing::warn!(code = format!("{code:#x}"), "Phoenix ended with an error");
            }
        }
        let processes = running(&client.phoenix)?;
        if !processes.is_empty() {
            failed = false;
            last_seen = Instant::now();
        }
        if !counts || last_poll.elapsed() < POLL {
            continue;
        }
        last_poll = Instant::now();
        let mut watchdog = lock(&client.watchdog);
        if watchdog.is_watching() {
            match watchdog.poll(pulse(&processes), Instant::now()) {
                Some(News::Frozen) => tracing::warn!("Phoenix does not answer any more"),
                Some(News::AnswersAgain) => tracing::info!("Phoenix answers again"),
                Some(News::Healthy) => tracing::debug!("Phoenix answers healthily"),
                None => {}
            }
        } else if first.is_none() {
            // Phoenix has started itself again. A process without a window may be one that helps it.
            let with_window = processes
                .iter()
                .find(|id| pulse(&[**id]) != Pulse::NoWindow);
            first = with_window.and_then(|id| Running::open(*id));
            if first.is_some() {
                started_at = Instant::now();
                watchdog.go_on();
            }
        }
    }
    if failed {
        bail!("Phoenix did not start");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(line: &str) -> Result<Options> {
        parse(line.split_whitespace().map(OsString::from))
    }

    #[test]
    fn command_line() {
        let all = options("--exe a.exe --port 5 --data d --pid 7 --safe-mode -- --exe b").unwrap();
        assert_eq!(all.exe, Some("a.exe".into()));
        assert_eq!((all.port, all.pid), (Some(5), Some(7)));
        assert_eq!(all.arguments, ["--exe", "b"]);
        assert!(all.safe_mode && !options("").unwrap().safe_mode);
        for bad in ["--port", "--port x", "--port 70000", "--what", "file"] {
            assert!(options(bad).is_err(), "{bad}");
        }
    }
}
