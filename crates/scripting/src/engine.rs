//! One plugin's JavaScript, on a thread of its own.
//!
//! QuickJS stops a script that takes too long, but it can't stop its own built-in functions: one search in
//! a long text can take a minute. So nobody waits for the thread longer than the limit, and while it is
//! overdue the plugin is not called at all.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use std::time::{Duration, Instant};

use pawcord_plugin_api::toast::Toast;
use pawcord_plugin_api::{EventInjector, Value};
use rquickjs::promise::PromiseState;
use rquickjs::{
    CatchResultExt, Context, Ctx, Exception, Function, Module, Object, Persistent, Runtime,
};
use tokio::sync::oneshot;

use crate::commands::Claims;
use crate::fetch::{Answer, Asked, Fetcher};
use crate::manifest::{Manifest, Permission};
use crate::names::{self, SharedNames};
use crate::settings::Declared;
use crate::states::{self, SharedStates};
use crate::storage::Storage;
use crate::{LOG_TARGET, log_text, secrets};

const MEMORY: usize = 32 << 20;
const STACK: usize = 256 << 10;
/// Loading the file, and `onStart`.
const START: Duration = Duration::from_secs(1);
/// Phoenix's gateway connection stands still meanwhile.
pub const GATEWAY: Duration = Duration::from_millis(25);
/// Running time of an HTTP hook, and of everything that has no one waiting.
const SLICE: Duration = Duration::from_millis(250);
/// How long an HTTP hook may take with all it waits for.
const WAIT: Duration = Duration::from_secs(2);
/// From the script being stopped to its result being here.
const GRACE: Duration = Duration::from_millis(15);

const TIMEOUTS: u32 = 3;
/// In a row.
const ERRORS: u32 = 5;
const FETCHES: usize = 4;
const INJECTS_A_SECOND: u32 = 20;
/// Of `injectAll`, each with [`BATCH`] events at most.
const BATCHES_A_SECOND: u32 = 2;
const BATCH: usize = 100;
const LOGS_A_SECOND: u32 = 50;
const TIMERS: usize = 50;
/// A shorter one would keep the thread from everything else.
const SOONEST: Duration = Duration::from_millis(50);
/// As far as a browser goes: 2^31 - 1 ms, almost 25 days.
const LATEST: f64 = i32::MAX as f64;
/// Of [`TOASTS_PERIOD`].
const TOASTS: u32 = 5;
const TOASTS_PERIOD: Duration = Duration::from_secs(10);

pub const HOOKS: [&str; 6] = [
    "onStart",
    "onStop",
    "onRequest",
    "onResponse",
    "onDispatch",
    "onClientOp",
];

/// What the script can reach outside of itself.
pub struct Host {
    pub id: &'static str,
    /// pawcord's folder, for toasts.
    pub home: PathBuf,
    pub injector: Arc<dyn EventInjector>,
    pub user: Arc<Mutex<Option<String>>>,
    pub names: SharedNames,
    pub states: SharedStates,
    pub commands: Claims,
    pub fetcher: Option<Fetcher>,
    pub tokio: tokio::runtime::Handle,
}

#[derive(Debug, Clone, thiserror::Error)]
pub enum Fault {
    #[error("it took too long")]
    TooLong,
    #[error("{0}")]
    Script(String),
}

/// The script adds to it while it is loaded.
pub type SharedDeclared = Arc<Mutex<Declared>>;

pub fn lock(declared: &SharedDeclared) -> MutexGuard<'_, Declared> {
    declared.lock().unwrap_or_else(|broken| broken.into_inner())
}

type Outcome = Result<String, Fault>;

enum Reply {
    Now(mpsc::SyncSender<Outcome>),
    Later(oneshot::Sender<Outcome>),
}

impl Reply {
    /// The other side may have given up.
    fn send(self, outcome: Outcome) {
        match self {
            Self::Now(reply) => drop(reply.try_send(outcome)),
            Self::Later(reply) => drop(reply.send(outcome)),
        }
    }
}

struct Call {
    hook: &'static str,
    /// A JSON array.
    args: String,
    limit: Duration,
    /// Not worth starting after this.
    until: Instant,
    started: Arc<AtomicBool>,
    reply: Reply,
}

enum Job {
    Call(Call),
    Settings(String),
    Fetched(u32, Result<Answer, String>),
    Stop(mpsc::SyncSender<()>),
}

/// How it goes, for both threads to see.
#[derive(Default)]
struct Health {
    /// When the script has to be done, while one runs.
    running_until: Mutex<Option<Instant>>,
    timeouts: AtomicU32,
    errors: AtomicU32,
    /// All of both.
    mistakes: AtomicU32,
    /// Given up, or replaced by a newer one.
    off: AtomicBool,
}

impl Health {
    fn running(&self) -> MutexGuard<'_, Option<Instant>> {
        self.running_until
            .lock()
            .unwrap_or_else(|broken| broken.into_inner())
    }

    fn overdue(&self) -> bool {
        self.running()
            .is_some_and(|until| Instant::now() > until + GRACE)
    }

    fn is_off(&self) -> bool {
        self.off.load(Ordering::Relaxed)
    }

    fn failed(&self, id: &str, hook: &str, fault: &Fault) {
        if self.is_off() {
            return;
        }
        self.mistakes.fetch_add(1, Ordering::Relaxed);
        // The text may be the script's own.
        tracing::warn!(
            plugin = id,
            hook,
            "{}",
            log_text::plain(&log_text::clean(&fault.to_string()))
        );
        let (count, limit) = match fault {
            Fault::TooLong => (&self.timeouts, TIMEOUTS),
            Fault::Script(_) => (&self.errors, ERRORS),
        };
        if count.fetch_add(1, Ordering::Relaxed) + 1 >= limit
            && !self.off.swap(true, Ordering::Relaxed)
        {
            tracing::error!(
                plugin = id,
                "turned off after too many mistakes, until its files change"
            );
        }
    }
}

pub struct Engine {
    id: &'static str,
    jobs: mpsc::Sender<Job>,
    health: Arc<Health>,
    commands: Claims,
}

impl Engine {
    /// Runs the file and `onStart`. An error says what is wrong with the plugin.
    pub fn start(
        host: Host,
        manifest: &Manifest,
        source: String,
        declared: SharedDeclared,
        storage: Storage,
    ) -> Result<Self, String> {
        let id = host.id;
        let (jobs, inbox) = mpsc::channel();
        let (ready, started) = mpsc::sync_channel(1);
        let health = Arc::new(Health::default());
        let engine = Self {
            id,
            jobs: jobs.clone(),
            health: health.clone(),
            commands: host.commands.clone(),
        };
        let manifest = manifest.clone();
        std::thread::Builder::new()
            .name(format!("plugin {id}"))
            .spawn(move || {
                let storage = Rc::new(RefCell::new(storage));
                let host = Rc::new(host);
                let worker = Worker::new(
                    &host, &manifest, &source, &declared, jobs, &health, &storage,
                );
                match worker {
                    Ok(mut worker) => {
                        let _ = ready.send(Ok(()));
                        worker.work(&inbox);
                    }
                    Err(error) => drop(ready.send(Err(error))),
                }
            })
            .map_err(|error| error.to_string())?;
        // Longer than the script's own limit, which gives the better message.
        match started.recv_timeout(START * 2) {
            Ok(Ok(())) => Ok(engine),
            Ok(Err(error)) => Err(error),
            Err(_) => Err("it did not start in time".to_owned()),
        }
    }

    pub fn is_off(&self) -> bool {
        self.health.is_off()
    }

    /// Whether the message is a command of the script. One that is off after too many mistakes keeps its commands,
    /// so that they are not sent as text.
    pub fn has_command(&self, message: &Value) -> bool {
        self.commands.has(message)
    }

    pub fn mistakes(&self) -> u32 {
        self.health.mistakes.load(Ordering::Relaxed)
    }

    /// Counts what became of a hook's result. Only a valid one ends a row of errors, so this is not
    /// known before the result has been applied. `None` if something in it was wrong.
    pub fn settle<T>(&self, hook: &str, result: Result<T, String>) -> Option<T> {
        match result {
            Ok(value) => {
                self.health.errors.store(0, Ordering::Relaxed);
                Some(value)
            }
            Err(problem) => {
                self.health.failed(self.id, hook, &Fault::Script(problem));
                None
            }
        }
    }

    fn submit(
        &self,
        hook: &'static str,
        args: String,
        limit: Duration,
        wait: Duration,
        reply: Reply,
    ) -> Option<Arc<AtomicBool>> {
        if self.health.is_off() || self.health.overdue() {
            return None;
        }
        let started = Arc::new(AtomicBool::new(false));
        let call = Call {
            hook,
            args,
            limit,
            until: Instant::now() + wait,
            started: started.clone(),
            reply,
        };
        self.jobs.send(Job::Call(call)).ok().map(|()| started)
    }

    fn judge(&self, hook: &str, outcome: Option<Outcome>, started: &AtomicBool) -> Option<String> {
        match outcome {
            Some(Ok(json)) => return Some(json),
            Some(Err(fault)) => self.health.failed(self.id, hook, &fault),
            None if started.load(Ordering::Relaxed) => {
                self.health.failed(self.id, hook, &Fault::TooLong);
            }
            // Still busy with an earlier call, which is judged by itself.
            None => tracing::debug!(plugin = self.id, hook, "skipped, the plugin is busy"),
        }
        None
    }

    /// Blocks for [`GATEWAY`] at most. `None` if there is no result; the reason is in the log.
    pub fn call_now(&self, hook: &'static str, args: String) -> Option<String> {
        let (reply, outcome) = mpsc::sync_channel(1);
        let started = self.submit(hook, args, GATEWAY, GATEWAY, Reply::Now(reply))?;
        self.judge(hook, outcome.recv_timeout(GATEWAY + GRACE).ok(), &started)
    }

    pub async fn call(&self, hook: &'static str, args: String) -> Option<String> {
        let (reply, outcome) = oneshot::channel();
        let started = self.submit(hook, args, SLICE, WAIT, Reply::Later(reply))?;
        let outcome = tokio::time::timeout(WAIT, outcome).await;
        self.judge(hook, outcome.ok().and_then(Result::ok), &started)
    }

    pub fn settings(&self, json: String) {
        let _ = self.jobs.send(Job::Settings(json));
    }

    /// Runs `onStop`, and waits for it a moment. Afterwards the script can't do anything any more.
    pub fn stop(&self) {
        let (done, stopped) = mpsc::sync_channel(1);
        if !self.is_off() && !self.health.overdue() && self.jobs.send(Job::Stop(done)).is_ok() {
            let _ = stopped.recv_timeout(SLICE * 2 + GRACE);
        }
        self.health.off.store(true, Ordering::Relaxed);
        self.commands.release();
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        // Ends the thread. Without a listener, `onStop` is not worth running.
        self.health.off.store(true, Ordering::Relaxed);
        self.commands.release();
        let _ = self.jobs.send(Job::Stop(mpsc::sync_channel(1).0));
    }
}

type Waiting = Rc<RefCell<HashMap<u32, Reply>>>;

/// When each is due. The functions are on the script's side.
type Timers = Rc<RefCell<BTreeMap<u32, Instant>>>;

/// The one to run first.
fn next_timer(timers: &Timers) -> Option<(u32, Instant)> {
    let timers = timers.borrow();
    timers
        .iter()
        .map(|(id, due)| (*id, *due))
        .min_by_key(|(id, due)| (*due, *id))
}

struct Worker {
    // Before the runtime, which has to go last.
    api: Persistent<Object<'static>>,
    context: Context,
    _runtime: Runtime,
    clock: Clock,
    id: &'static str,
    health: Arc<Health>,
    storage: Rc<RefCell<Storage>>,
    waiting: Waiting,
    fetching: Rc<Cell<usize>>,
    timers: Timers,
    next: u32,
}

#[derive(Clone, Default)]
struct Clock {
    until: Rc<Cell<Option<Instant>>>,
    rang: Rc<Cell<bool>>,
}

/// Runs `work` and everything it left to do, for `limit` at most.
fn slice<T>(
    context: &Context,
    clock: &Clock,
    health: &Health,
    limit: Duration,
    work: impl for<'js> FnOnce(&Ctx<'js>) -> rquickjs::Result<T>,
) -> Result<T, Fault> {
    let until = Instant::now() + limit;
    clock.rang.set(false);
    clock.until.set(Some(until));
    *health.running() = Some(until);
    let result = context.with(|ctx| {
        let mut result = work(&ctx)
            .catch(&ctx)
            .map_err(|error| Fault::Script(error.to_string()));
        while !clock.rang.get()
            && let Err(error) = ctx.drain_jobs()
        {
            if result.is_ok() {
                result = Err(Fault::Script(format!("in a promise: {error}")));
            }
        }
        result
    });
    *health.running() = None;
    clock.until.set(None);
    if clock.rang.get() {
        Err(Fault::TooLong)
    } else {
        result
    }
}

impl Worker {
    fn new(
        host: &Rc<Host>,
        manifest: &Manifest,
        source: &str,
        declared: &SharedDeclared,
        jobs: mpsc::Sender<Job>,
        health: &Arc<Health>,
        storage: &Rc<RefCell<Storage>>,
    ) -> Result<Self, String> {
        let internal = |error: rquickjs::Error| format!("the script engine did not start: {error}");
        let runtime = Runtime::new().map_err(internal)?;
        runtime.set_memory_limit(MEMORY);
        runtime.set_max_stack_size(STACK);
        let clock = Clock::default();
        let watched = clock.clone();
        runtime.set_interrupt_handler(Some(Box::new(move || {
            let late = watched
                .until
                .get()
                .is_some_and(|until| Instant::now() > until);
            if late {
                watched.rang.set(true);
            }
            late
        })));
        let context = Context::full(&runtime).map_err(internal)?;
        let waiting = Waiting::default();
        let fetching = Rc::new(Cell::new(0));
        let timers = Timers::default();

        let settings = lock(declared).values()?;
        let api = slice(&context, &clock, health, START, |ctx| {
            let table = host_table(
                ctx, host, manifest, declared, jobs, health, storage, &waiting, &fetching, &timers,
            )?;
            let prelude: Function = ctx.eval(include_str!("prelude.js"))?;
            let api: Object = prelude.call((table,))?;
            api.get::<_, Function>("settings")?
                .call::<_, ()>((settings,))?;
            Ok(Persistent::save(ctx, api))
        })
        .map_err(|fault| fault.to_string())?;

        let wanted = &manifest.interests;
        let needed: Vec<&str> = [
            ("onRequest", wanted.requests.is_empty()),
            ("onResponse", wanted.responses.is_empty()),
            ("onDispatch", wanted.events.is_empty()),
            ("onClientOp", wanted.client_ops.is_empty()),
        ]
        .into_iter()
        .filter_map(|(hook, unused)| (!unused).then_some(hook))
        .collect();
        slice(&context, &clock, health, START, |ctx| {
            let module = Module::declare(ctx.clone(), manifest.entry.as_str(), source)?;
            let (module, done) = module.eval()?;
            match done.state() {
                PromiseState::Resolved => {}
                PromiseState::Rejected => done.result::<()>().unwrap_or(Ok(()))?,
                PromiseState::Pending => {
                    return Err(Exception::throw_message(
                        ctx,
                        "no await outside of functions",
                    ));
                }
            }
            let api = api.clone().restore(ctx)?;
            let load: Function = api.get("load")?;
            load.call::<_, ()>((module.namespace()?, HOOKS.to_vec(), needed))
        })
        .map_err(|fault| fault.to_string())?;
        lock(declared).close()?;

        let mut worker = Self {
            api,
            context,
            _runtime: runtime,
            clock,
            id: host.id,
            health: health.clone(),
            storage: storage.clone(),
            waiting,
            fetching,
            timers,
            next: 0,
        };
        worker
            .run("onStart", "[]", START)
            .map_err(|fault| fault.to_string())?;
        worker.save();
        Ok(worker)
    }

    fn slice<T>(
        &self,
        limit: Duration,
        work: impl for<'js> FnOnce(&Ctx<'js>, Object<'js>) -> rquickjs::Result<T>,
    ) -> Result<T, Fault> {
        slice(&self.context, &self.clock, &self.health, limit, |ctx| {
            work(ctx, self.api.clone().restore(ctx)?)
        })
    }

    /// `None`: the result comes later, under the number `self.next`.
    fn run(&mut self, hook: &str, args: &str, limit: Duration) -> Result<Option<String>, Fault> {
        let id = self.next;
        self.slice(limit, |_, api| {
            api.get::<_, Function>("call")?
                .call((id, hook, args, limit != GATEWAY))
        })
    }

    fn save(&self) {
        if let Err(error) = self.storage.borrow_mut().save() {
            tracing::error!(plugin = self.id, %error, "could not write the plugin's storage");
        }
    }

    fn work(&mut self, inbox: &mpsc::Receiver<Job>) {
        let mut a_job_ran = false;
        loop {
            if self.health.is_off() {
                self.timers.borrow_mut().clear();
            }
            let next = next_timer(&self.timers);
            let job = match next {
                None => match inbox.recv() {
                    Ok(job) => Some(job),
                    Err(_) => return,
                },
                Some((_, due)) => {
                    // One that is due still lets a job that is here already go first, for someone may
                    // wait for that. No more than one, so that a busy gateway can't hold it up for ever.
                    let wait = due.saturating_duration_since(Instant::now());
                    if wait.is_zero() && std::mem::take(&mut a_job_ran) {
                        self.ring(next.map(|(id, _)| id));
                        continue;
                    }
                    match inbox.recv_timeout(wait) {
                        Ok(job) => Some(job),
                        Err(mpsc::RecvTimeoutError::Timeout) => None,
                        Err(mpsc::RecvTimeoutError::Disconnected) => return,
                    }
                }
            };
            let Some(job) = job else {
                self.ring(next.map(|(id, _)| id));
                continue;
            };
            a_job_ran = true;
            match job {
                Job::Call(call) => self.call(call),
                Job::Settings(json) => {
                    let result = self.slice(SLICE, |_, api| {
                        api.get::<_, Function>("settings")?.call::<_, ()>((json,))
                    });
                    self.note("settings.onChange", result);
                }
                Job::Fetched(id, answer) => {
                    self.fetching.set(self.fetching.get() - 1);
                    let (error, json) = match answer {
                        Ok(answer) => (None, serde_json::to_string(&answer).ok()),
                        Err(error) => (Some(error), None),
                    };
                    let result = self.slice(SLICE, |_, api| {
                        api.get::<_, Function>("fetched")?
                            .call::<_, ()>((id, error, json))
                    });
                    self.note("http.fetch", result);
                }
                Job::Stop(done) => {
                    if !self.health.is_off() {
                        let result = self.run("onStop", "[]", SLICE).map(drop);
                        self.note("onStop", result);
                        self.save();
                    }
                    let _ = done.try_send(());
                    return;
                }
            }
            self.save();
        }
    }

    /// Runs the function of a timer.
    fn ring(&self, id: Option<u32>) {
        let Some(id) = id else { return };
        self.timers.borrow_mut().remove(&id);
        let result = self.slice(SLICE, |_, api| {
            api.get::<_, Function>("timer")?.call::<_, ()>((id,))
        });
        self.note("timer", result);
        self.save();
    }

    fn call(&mut self, call: Call) {
        self.waiting
            .borrow_mut()
            .retain(|_, reply| !matches!(reply, Reply::Later(reply) if reply.is_closed()));
        if Instant::now() > call.until || self.health.is_off() {
            return;
        }
        call.started.store(true, Ordering::Relaxed);
        self.next = self.next.wrapping_add(1);
        let id = self.next;
        self.waiting.borrow_mut().insert(id, call.reply);
        let outcome = match self.run(call.hook, &call.args, call.limit) {
            // `host.done` may have sent it already, and then there is no one waiting any more.
            Ok(None) => return,
            Ok(Some(json)) => Ok(json),
            Err(fault) => Err(fault),
        };
        let reply = self.waiting.borrow_mut().remove(&id);
        if let Some(reply) = reply {
            reply.send(outcome);
        }
    }

    /// For what no one waits for.
    fn note(&self, what: &str, result: Result<(), Fault>) {
        if let Err(fault) = result {
            self.health.failed(self.id, what, &fault);
        }
    }
}

/// One of `injectAll`.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Injected {
    event: String,
    data: Value,
}

/// So many in a period.
struct Rate {
    limit: u32,
    period: Duration,
    since: Cell<Instant>,
    count: Cell<u32>,
}

impl Rate {
    fn a_second(limit: u32) -> Self {
        Self::new(limit, Duration::from_secs(1))
    }

    fn new(limit: u32, period: Duration) -> Self {
        Self {
            limit,
            period,
            since: Cell::new(Instant::now()),
            count: Cell::new(0),
        }
    }

    fn take(&self) -> bool {
        if self.since.get().elapsed() > self.period {
            self.since.set(Instant::now());
            self.count.set(0);
        }
        self.count.set(self.count.get() + 1);
        self.count.get() <= self.limit
    }
}

/// Everything a script can cause. All checks are here.
#[expect(
    clippy::too_many_arguments,
    reason = "each function needs another part"
)]
fn host_table<'js>(
    ctx: &Ctx<'js>,
    host: &Rc<Host>,
    manifest: &Manifest,
    declared: &SharedDeclared,
    jobs: mpsc::Sender<Job>,
    health: &Arc<Health>,
    storage: &Rc<RefCell<Storage>>,
    waiting: &Waiting,
    fetching: &Rc<Cell<usize>>,
    timers: &Timers,
) -> rquickjs::Result<Object<'js>> {
    fn refuse<T>(ctx: &Ctx<'_>, why: &str) -> rquickjs::Result<T> {
        Err(Exception::throw_message(ctx, why))
    }
    let table = Object::new(ctx.clone())?;
    let id = host.id;

    let rate = Rate::a_second(LOGS_A_SECOND);
    let log = move |level: String, text: String| {
        if !rate.take() {
            return;
        }
        let text = log_text::clean(&text);
        match level.as_str() {
            "error" => tracing::error!(target: LOG_TARGET, plugin = id, "{text}"),
            "warn" => tracing::warn!(target: LOG_TARGET, plugin = id, "{text}"),
            "debug" => tracing::debug!(target: LOG_TARGET, plugin = id, "{text}"),
            _ => tracing::info!(target: LOG_TARGET, plugin = id, "{text}"),
        }
    };
    table.set("log", Function::new(ctx.clone(), log)?)?;

    let declared = declared.clone();
    let define = move |ctx: Ctx<'js>, json: String| {
        let defined = lock(&declared).define(&json);
        let (values, twice) = defined.or_else(|error| refuse(&ctx, &error))?;
        if !twice.is_empty() {
            tracing::warn!(
                plugin = id,
                "manifest.toml has these settings too, and counts: {}",
                twice.join(", ")
            );
        }
        Ok::<_, rquickjs::Error>(values)
    };
    table.set("defineSettings", Function::new(ctx.clone(), define)?)?;

    let store = storage.clone();
    let get = move |key: String| store.borrow().get(&key);
    table.set("storageGet", Function::new(ctx.clone(), get)?)?;
    let (store, state) = (storage.clone(), health.clone());
    let set = move |ctx: Ctx<'js>, key: String, json: String| {
        if state.is_off() {
            return refuse(&ctx, "the plugin is off");
        }
        let result = store.borrow_mut().set(key, json);
        result.or_else(|error| refuse(&ctx, &error))
    };
    table.set("storageSet", Function::new(ctx.clone(), set)?)?;
    let store = storage.clone();
    let delete = move |key: String| store.borrow_mut().delete(&key);
    table.set("storageDelete", Function::new(ctx.clone(), delete)?)?;

    let (may, is_unsafe) = (manifest.may(Permission::InjectEvents), manifest.is_unsafe);
    let (from, state, rate) = (
        host.clone(),
        health.clone(),
        Rate::a_second(INJECTS_A_SECOND),
    );
    let inject = move |ctx: Ctx<'js>, event: String, json: String| {
        if !may {
            return refuse(&ctx, "gateway.inject needs the permission inject_events");
        }
        if state.is_off() {
            return refuse(&ctx, "the plugin is off");
        }
        if !is_unsafe && secrets::is_session_event(&event) {
            return refuse(&ctx, &format!("{event} can't be injected"));
        }
        if json.len() > crate::LARGEST {
            return refuse(&ctx, "the event is too large");
        }
        if !rate.take() {
            return refuse(&ctx, "too many events in a second");
        }
        let data: Value = match serde_json::from_str(&json) {
            Ok(data) => data,
            Err(error) => return refuse(&ctx, &error.to_string()),
        };
        let sent = from.injector.inject(&event, data);
        sent.or_else(|error| refuse(&ctx, &error.to_string()))
    };
    table.set("inject", Function::new(ctx.clone(), inject)?)?;

    let (from, state) = (host.clone(), health.clone());
    let rate = Rate::a_second(BATCHES_A_SECOND);
    let inject_all = move |ctx: Ctx<'js>, json: String| {
        if !may {
            return refuse(&ctx, "gateway.injectAll needs the permission inject_events");
        }
        if state.is_off() {
            return refuse(&ctx, "the plugin is off");
        }
        if json.len() > crate::LARGEST {
            return refuse(&ctx, "the events are too large");
        }
        let events: Vec<Injected> = match serde_json::from_str(&json) {
            Ok(events) => events,
            Err(error) => return refuse(&ctx, &format!("gateway.injectAll: {error}")),
        };
        if events.len() > BATCH {
            return refuse(&ctx, "gateway.injectAll takes 100 events at most");
        }
        // Looked at before the first one goes out: all of them or none.
        if let Some(wrong) = events
            .iter()
            .find(|one| !is_unsafe && secrets::is_session_event(&one.event))
        {
            return refuse(&ctx, &format!("{} can't be injected", wrong.event));
        }
        if !rate.take() {
            return refuse(&ctx, "too many calls of gateway.injectAll in a second");
        }
        for one in events {
            let sent = from.injector.inject(&one.event, one.data);
            sent.or_else(|error| refuse(&ctx, &error.to_string()))?;
        }
        Ok(())
    };
    table.set("injectAll", Function::new(ctx.clone(), inject_all)?)?;

    let (all, state) = (timers.clone(), health.clone());
    let set_timer = move |ctx: Ctx<'js>, id: u32, delay: f64| {
        if state.is_off() {
            return refuse(&ctx, "the plugin is off");
        }
        let mut all = all.borrow_mut();
        if all.len() >= TIMERS {
            return refuse(&ctx, "too many timers at once, 50 is the most");
        }
        // NaN becomes 0.
        let delay = Duration::from_millis(delay.clamp(0.0, LATEST) as u64).max(SOONEST);
        all.insert(id, Instant::now() + delay);
        Ok(())
    };
    table.set("setTimer", Function::new(ctx.clone(), set_timer)?)?;
    let all = timers.clone();
    let clear_timer = move |id: u32| {
        all.borrow_mut().remove(&id);
    };
    table.set("clearTimer", Function::new(ctx.clone(), clear_timer)?)?;

    let (from, state) = (host.clone(), health.clone());
    let rate = Rate::new(TOASTS, TOASTS_PERIOD);
    let toast = move |ctx: Ctx<'js>, json: String| {
        if state.is_off() {
            return refuse(&ctx, "the plugin is off");
        }
        if json.len() > crate::LARGEST {
            return refuse(&ctx, "the toast is too large");
        }
        let toast = match serde_json::from_str::<Toast>(&json) {
            Ok(toast) => toast.tidy(),
            Err(error) => return refuse(&ctx, &format!("ui.toast: {error}")),
        };
        let Some(toast) = toast else {
            return refuse(&ctx, "ui.toast needs a title");
        };
        if !rate.take() {
            return Ok(false);
        }
        Ok(toast.send(&from.home).unwrap_or_else(|error| {
            tracing::warn!(plugin = id, %error, "no toast");
            false
        }))
    };
    table.set("toast", Function::new(ctx.clone(), toast)?)?;

    let may = manifest.may(Permission::CurrentUser);
    let from = host.clone();
    let user = move |ctx: Ctx<'js>| {
        if !may {
            return refuse(
                &ctx,
                "state.currentUserId needs the permission current_user",
            );
        }
        Ok(from
            .user
            .lock()
            .unwrap_or_else(|broken| broken.into_inner())
            .clone())
    };
    table.set("currentUser", Function::new(ctx.clone(), user)?)?;

    let may = manifest.may(Permission::Names);
    let from = host.clone();
    let name = move |ctx: Ctx<'js>, kind: String, id: String| {
        if !may {
            return refuse(&ctx, &format!("state.{kind} needs the permission names"));
        }
        Ok(names::lock(&from.names).find(&kind, &id))
    };
    table.set("name", Function::new(ctx.clone(), name)?)?;

    let may = [Permission::Voice, Permission::Presence].map(|what| manifest.may(what));
    let from = host.clone();
    let known = move |ctx: Ctx<'js>, kind: String, id: String| {
        let [voice, presence] = may;
        let states = states::lock(&from.states);
        match kind.as_str() {
            "voiceState" if voice => Ok(states.voice_state(&id)),
            "voiceChannelUsers" if voice => Ok(Some(states.voice_channel_users(&id))),
            "presence" if presence => Ok(states.presence(&id)),
            "presence" => refuse(&ctx, "state.presence needs the permission presence"),
            _ => refuse(&ctx, &format!("state.{kind} needs the permission voice")),
        }
    };
    table.set("known", Function::new(ctx.clone(), known)?)?;

    let (from, state, may) = (host.clone(), health.clone(), manifest.sees_messages());
    let claim = move |ctx: Ctx<'js>, name: String, description: String, is_help: bool| {
        if state.is_off() {
            return refuse(&ctx, "the plugin is off");
        }
        if !may {
            return refuse(
                &ctx,
                "pawcord.commands needs this below [interests] in the manifest: \
                 requests = [{ method = \"POST\", path = \"/channels/*/messages\", body = true }]",
            );
        }
        let claimed = from.commands.claim(&name, &description, is_help);
        claimed.or_else(|error| refuse(&ctx, &error))
    };
    table.set("claimCommand", Function::new(ctx.clone(), claim)?)?;
    let from = host.clone();
    let commands = move || from.commands.list();
    table.set("commands", Function::new(ctx.clone(), commands)?)?;

    let (from, state, count) = (host.clone(), health.clone(), fetching.clone());
    let allowed = manifest.allowed_hosts.clone();
    let next = Cell::new(0_u32);
    let fetch = move |ctx: Ctx<'js>, asked: String| {
        if state.is_off() {
            return refuse(&ctx, "the plugin is off");
        }
        let Some(fetcher) = from.fetcher.clone().filter(|_| !allowed.is_empty()) else {
            return refuse(&ctx, "http.fetch needs allowed_hosts in the manifest");
        };
        let asked = serde_json::from_str::<Asked>(&asked).map_err(|error| error.to_string());
        let request = match asked.and_then(|asked| asked.check(&allowed)) {
            Ok(request) => request,
            Err(error) => return refuse(&ctx, &error),
        };
        if count.get() >= FETCHES {
            return refuse(&ctx, "too many requests at once");
        }
        count.set(count.get() + 1);
        next.set(next.get().wrapping_add(1));
        let (id, jobs) = (next.get(), jobs.clone());
        from.tokio.spawn(async move {
            let answer = fetcher.fetch(request).await;
            let _ = jobs.send(Job::Fetched(id, answer));
        });
        Ok(id)
    };
    table.set("fetch", Function::new(ctx.clone(), fetch)?)?;

    let replies = waiting.clone();
    let done = move |id: u32, json: String| {
        if let Some(reply) = replies.borrow_mut().remove(&id) {
            reply.send(Ok(json));
        }
    };
    table.set("done", Function::new(ctx.clone(), done)?)?;
    let (replies, state) = (waiting.clone(), health.clone());
    let fail = move |number: u32, error: String| match replies.borrow_mut().remove(&number) {
        Some(reply) => reply.send(Err(Fault::Script(error))),
        // An async `onStart`, or a call that no one waits for any more.
        None => state.failed(id, "async", &Fault::Script(error)),
    };
    table.set("fail", Function::new(ctx.clone(), fail)?)?;
    Ok(table)
}
