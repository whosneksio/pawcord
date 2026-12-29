//! Calls the plugins and keeps their mistakes away from the connection.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::time::Duration;

use bytes::Bytes;
use futures_util::FutureExt;
use http::header::{self, HeaderMap, HeaderName};
use http::{Method, Request};
use http_body_util::{BodyExt, Full, Limited};
use hyper_rustls::HttpsConnector;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use pawcord_plugin_api::{
    ApiRequest, BoxFuture, ClientOp, DispatchEvent, EventInjector, GatewayAction, HttpAction,
    InjectError, Interests, Plugin, PluginContext, PluginError, Value,
};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::{mpsc, watch};

use crate::BoxError;
use crate::upstream::{Resolver, Upstream};

const API: &str = "https://discord.com/api/v9";
const READY: &str = "READY";
/// For what a plugin asks Discord's API itself. Phoenix may have to wait for it.
const PATIENCE: Duration = Duration::from_secs(5);
const MAX_ANSWER: usize = 1 << 20;
/// What Phoenix says about itself and the user with each request.
const LOGIN: [HeaderName; 5] = [
    header::AUTHORIZATION,
    header::USER_AGENT,
    HeaderName::from_static("x-super-properties"),
    HeaderName::from_static("x-discord-locale"),
    HeaderName::from_static("x-discord-timezone"),
];

/// In the order in which they are called.
type Entries = Arc<Vec<Arc<Entry>>>;

pub struct Registry {
    /// Replaced as a whole, so that whoever goes through them is not disturbed.
    entries: RwLock<Entries>,
    hub: Arc<Hub>,
    /// Whether this process has seen a READY. Without one the plugins know nothing about the session.
    pub seen_ready: AtomicBool,
    /// The last one from Phoenix, as it was before the plugins. A resumed connection doesn't send it again.
    presence: Mutex<Option<Value>>,
}

struct Entry {
    plugin: Arc<dyn Plugin>,
    interests: Interests,
    /// The user's switch, which may change at any time.
    enabled: AtomicBool,
    crashed: AtomicBool,
}

impl Entry {
    fn new(plugin: Arc<dyn Plugin>) -> Arc<Self> {
        Arc::new(Self {
            interests: plugin.interests(),
            plugin,
            enabled: AtomicBool::new(true),
            crashed: AtomicBool::new(false),
        })
    }

    async fn start(&self, injector: Arc<Hub>) {
        let context = PluginContext { injector };
        match AssertUnwindSafe(self.plugin.start(context))
            .catch_unwind()
            .await
        {
            Ok(Ok(())) => tracing::info!(plugin = self.plugin.name(), "started"),
            Ok(Err(error)) => {
                self.crashed.store(true, Ordering::Relaxed);
                tracing::error!(plugin = self.plugin.name(), %error, "plugin did not start");
            }
            Err(_) => self.crash(),
        }
    }

    fn on(&self) -> bool {
        self.enabled.load(Ordering::Relaxed) && !self.crashed.load(Ordering::Relaxed)
    }

    /// READY comes once per session and says who the user is. A plugin that is off gets it too, but can't
    /// change it: it may be turned on later in the session.
    fn only_listens(&self, event: &str) -> bool {
        event == READY
            && !self.enabled.load(Ordering::Relaxed)
            && !self.crashed.load(Ordering::Relaxed)
    }

    fn crash(&self) {
        self.crashed.store(true, Ordering::Relaxed);
        tracing::error!(
            plugin = self.plugin.name(),
            "plugin panicked and is off until the next start"
        );
    }
}

/// What the plugins made of a request or a response.
pub enum HttpOutcome {
    Unchanged,
    Changed,
    Respond(http::Response<Bytes>),
    Drop,
}

/// What the plugins made of an event.
pub enum Dispatched {
    Unchanged,
    Changed(DispatchEvent),
    Drop,
    Deferred {
        /// Goes out if the plugin takes too long.
        fallback: DispatchEvent,
        future: BoxFuture<Option<Value>>,
        next: Next,
    },
}

/// The plugins that have not seen an event yet. All, by default.
#[derive(Clone, Default)]
pub struct Next {
    /// As they were when the event came, with the number of the first one.
    rest: Option<(Entries, usize)>,
}

impl Registry {
    pub fn new(plugins: Vec<Arc<dyn Plugin>>, upstream: &Upstream) -> Self {
        let entries = plugins.into_iter().map(Entry::new).collect();
        Self {
            entries: RwLock::new(Arc::new(entries)),
            hub: Hub::new(upstream),
            seen_ready: AtomicBool::new(false),
            presence: Mutex::default(),
        }
    }

    fn entries(&self) -> Entries {
        self.entries
            .read()
            .unwrap_or_else(|broken| broken.into_inner())
            .clone()
    }

    /// Puts these behind the first `keep` plugins, in the place of all others, and starts them. The others are not
    /// told. Events that came before a new one are lost to it.
    pub async fn replace(&self, keep: usize, plugins: Vec<Arc<dyn Plugin>>) {
        let new: Vec<_> = plugins.into_iter().map(Entry::new).collect();
        for entry in &new {
            entry.start(self.hub.clone()).await;
        }
        let mut entries = self
            .entries
            .write()
            .unwrap_or_else(|broken| broken.into_inner());
        let kept = entries.iter().take(keep).cloned();
        *entries = Arc::new(kept.chain(new).collect());
    }

    pub fn hub(&self) -> &Arc<Hub> {
        &self.hub
    }

    /// Returns whether that changed anything.
    pub fn switch(&self, name: &str, on: bool) -> bool {
        self.entries()
            .iter()
            .filter(|entry| entry.plugin.name() == name)
            .any(|entry| entry.enabled.swap(on, Ordering::Relaxed) != on)
    }

    pub fn is_on(&self, name: &str) -> bool {
        self.entries()
            .iter()
            .any(|entry| entry.plugin.name() == name && entry.on())
    }

    /// Plugins that are off count too: turned on, they have to work in the connection there is.
    pub fn watches_gateway(&self) -> bool {
        self.entries().iter().any(|entry| {
            !entry.interests.events.is_empty() || !entry.interests.client_ops.is_empty()
        })
    }

    pub async fn start(&self) {
        for entry in self.entries().iter() {
            entry.start(self.hub.clone()).await;
        }
    }

    /// Whether any plugin wants this request, and whether one needs its body.
    pub fn request_interest(&self, method: &Method, path: &str) -> Option<bool> {
        let entries = self.entries();
        let mut routes = entries
            .iter()
            .filter(|entry| entry.on())
            .flat_map(|entry| &entry.interests.requests)
            .filter(|route| route.matches(method, path))
            .peekable();
        routes.peek()?;
        Some(routes.any(|route| route.wants_body()))
    }

    pub fn wants_response(&self, method: &Method, path: &str) -> bool {
        self.entries().iter().any(|entry| {
            entry.on()
                && entry
                    .interests
                    .responses
                    .iter()
                    .any(|route| route.matches(method, path))
        })
    }

    pub async fn request(&self, request: &mut ApiRequest) -> HttpOutcome {
        let (method, path) = (request.method.clone(), request.path.clone());
        let mut changed = false;
        for entry in self.entries().iter().filter(|entry| entry.on()) {
            if !entry
                .interests
                .requests
                .iter()
                .any(|route| route.matches(&method, &path))
            {
                continue;
            }
            let before = request.clone();
            match AssertUnwindSafe(entry.plugin.on_request(request))
                .catch_unwind()
                .await
            {
                Ok(HttpAction::Allow) => {}
                Ok(HttpAction::Modify) => changed = true,
                Ok(HttpAction::RespondLocally(response)) => return HttpOutcome::Respond(response),
                Ok(HttpAction::Drop) => return HttpOutcome::Drop,
                Err(_) => {
                    entry.crash();
                    *request = before;
                }
            }
        }
        if changed {
            HttpOutcome::Changed
        } else {
            HttpOutcome::Unchanged
        }
    }

    pub async fn response(&self, request: &ApiRequest, body: &mut Value) -> HttpOutcome {
        let mut changed = false;
        for entry in self.entries().iter().filter(|entry| entry.on()) {
            let routes = &entry.interests.responses;
            if !routes
                .iter()
                .any(|route| route.matches(&request.method, &request.path))
            {
                continue;
            }
            let before = body.clone();
            match AssertUnwindSafe(entry.plugin.on_response(request, body))
                .catch_unwind()
                .await
            {
                Ok(HttpAction::Allow) => {}
                Ok(HttpAction::Modify) => changed = true,
                Ok(HttpAction::RespondLocally(response)) => return HttpOutcome::Respond(response),
                Ok(HttpAction::Drop) => return HttpOutcome::Drop,
                Err(_) => {
                    entry.crash();
                    *body = before;
                }
            }
        }
        if changed {
            HttpOutcome::Changed
        } else {
            HttpOutcome::Unchanged
        }
    }

    pub fn wants_event(&self, name: &str) -> bool {
        self.entries()
            .iter()
            .filter(|entry| entry.on() || entry.only_listens(name))
            .any(|entry| entry.interests.events.contains(&name))
    }

    pub fn dispatch(&self, mut event: DispatchEvent, next: Next) -> Dispatched {
        let (entries, first) = next.rest.unwrap_or_else(|| (self.entries(), 0));
        let name = event.name.clone();
        let mut changed = false;
        for (index, entry) in entries.iter().enumerate().skip(first) {
            let listens = entry.only_listens(&name);
            if !(entry.on() || listens) || !entry.interests.events.contains(&name.as_str()) {
                continue;
            }
            let before = event.clone();
            if listens {
                let mut copy = before;
                if catch_unwind(AssertUnwindSafe(|| entry.plugin.on_dispatch(&mut copy))).is_err() {
                    entry.crash();
                }
                continue;
            }
            match catch_unwind(AssertUnwindSafe(|| entry.plugin.on_dispatch(&mut event))) {
                Ok(GatewayAction::Allow) => {}
                Ok(GatewayAction::Modify) => changed = true,
                Ok(GatewayAction::Drop) => return Dispatched::Drop,
                Ok(GatewayAction::Defer(future)) => {
                    return Dispatched::Deferred {
                        fallback: event,
                        future,
                        next: Next {
                            rest: Some((entries.clone(), index + 1)),
                        },
                    };
                }
                Err(_) => {
                    entry.crash();
                    event = before;
                }
            }
        }
        if changed {
            Dispatched::Changed(event)
        } else {
            Dispatched::Unchanged
        }
    }

    pub fn keep_presence(&self, presence: Option<Value>) {
        *self
            .presence
            .lock()
            .unwrap_or_else(|broken| broken.into_inner()) = presence;
    }

    pub fn presence(&self) -> Option<Value> {
        self.presence
            .lock()
            .unwrap_or_else(|broken| broken.into_inner())
            .clone()
    }

    pub fn wants_client_op(&self, op: u64) -> bool {
        self.entries()
            .iter()
            .any(|entry| entry.on() && entry.interests.client_ops.contains(&op))
    }

    /// `None` to keep it from Discord, otherwise whether it was changed.
    pub fn client_op(&self, message: &mut ClientOp) -> Option<bool> {
        let op = message.op;
        let mut changed = false;
        for entry in self.entries().iter().filter(|entry| entry.on()) {
            if !entry.interests.client_ops.contains(&op) {
                continue;
            }
            let before = message.clone();
            match catch_unwind(AssertUnwindSafe(|| entry.plugin.on_client_op(message))) {
                Ok(GatewayAction::Allow | GatewayAction::Defer(_)) => {}
                Ok(GatewayAction::Modify) => changed = true,
                Ok(GatewayAction::Drop) => return None,
                Err(_) => {
                    entry.crash();
                    *message = before;
                }
            }
        }
        Some(changed)
    }
}

/// What a gateway connection is told by plugins.
#[derive(Clone)]
pub enum Told {
    /// Phoenix gets this.
    Event(DispatchEvent),
    /// Discord gets the presence again.
    Presence,
}

type Answer = BoxFuture<Result<Value, PluginError>>;

/// The open gateway connections, for events of our own, and a way to ask Discord.
pub struct Hub {
    this: Weak<Self>,
    connections: Mutex<Vec<mpsc::UnboundedSender<Told>>>,
    client: Client<HttpsConnector<HttpConnector<Resolver>>, Full<Bytes>>,
    /// The headers in [`LOGIN`] of Phoenix's last login. Only in memory, and only for [`Hub::external_asset`].
    login: watch::Sender<Option<HeaderMap>>,
}

impl Hub {
    fn new(upstream: &Upstream) -> Arc<Self> {
        Arc::new_cyclic(|this| Self {
            this: this.clone(),
            connections: Mutex::default(),
            client: Client::builder(TokioExecutor::new())
                .http1_title_case_headers(true)
                .build(upstream.http_connector()),
            login: watch::Sender::new(None),
        })
    }

    /// To be called with the headers of what Phoenix asks Discord's API.
    pub fn note_login(&self, headers: &HeaderMap) {
        let Some(login) = headers.get(header::AUTHORIZATION) else {
            return;
        };
        self.login.send_if_modified(|known| {
            let known_login = known.as_ref().and_then(|k| k.get(header::AUTHORIZATION));
            if known_login == Some(login) {
                return false;
            }
            let named = |name: HeaderName| {
                let mut value = headers.get(&name)?.clone();
                // Keeps it out of debug output.
                value.set_sensitive(true);
                Some((name, value))
            };
            *known = Some(LOGIN.into_iter().filter_map(named).collect());
            true
        });
    }

    fn ask(&self, request: http::Result<Request<Full<Bytes>>>) -> Answer {
        let client = self.client.clone();
        let ask = async move {
            let answer = client.request(request?).await?;
            let status = answer.status();
            if !status.is_success() {
                return Err(format!("Discord answered {status}").into());
            }
            let body = Limited::new(answer.into_body(), MAX_ANSWER)
                .collect()
                .await?;
            Ok::<Value, BoxError>(serde_json::from_slice(&body.to_bytes())?)
        };
        Box::pin(async move {
            match tokio::time::timeout(PATIENCE, ask).await {
                Ok(answer) => answer.map_err(|error| PluginError(error.to_string())),
                Err(_) => Err(PluginError("Discord did not answer in time".to_owned())),
            }
        })
    }

    /// Returns whether there is any.
    fn tell(&self, what: &Told) -> bool {
        let mut connections = self
            .connections
            .lock()
            .unwrap_or_else(|broken| broken.into_inner());
        connections.retain(|connection| connection.send(what.clone()).is_ok());
        !connections.is_empty()
    }

    pub fn join(&self, connection: mpsc::UnboundedSender<Told>) {
        self.connections
            .lock()
            .unwrap_or_else(|broken| broken.into_inner())
            .push(connection);
    }
}

impl EventInjector for Hub {
    fn inject(&self, event: &str, data: Value) -> Result<(), InjectError> {
        let event = DispatchEvent {
            name: event.to_owned(),
            data,
        };
        if self.tell(&Told::Event(event)) {
            Ok(())
        } else {
            Err(InjectError::NotConnected)
        }
    }

    fn refresh_presence(&self) {
        self.tell(&Told::Presence);
    }

    fn get(&self, path: &str) -> Answer {
        self.ask(Request::get(format!("{API}{path}")).body(Full::default()))
    }

    fn external_asset(
        &self,
        application: &str,
        link: &str,
    ) -> BoxFuture<Result<String, PluginError>> {
        #[derive(Deserialize)]
        struct Asset {
            external_asset_path: String,
        }
        let hub = self.this.upgrade();
        let address = format!("{API}/applications/{application}/external-assets");
        let body = json!({ "urls": [link] }).to_string();
        Box::pin(async move {
            let gone = || PluginError("pawcord is closing".to_owned());
            let hub = hub.ok_or_else(gone)?;
            let mut login = hub.login.subscribe();
            let login = login.wait_for(Option::is_some).await;
            let login = login.map_err(|_| gone())?.clone().ok_or_else(gone)?;
            let mut request = Request::post(address)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Full::from(body));
            if let Ok(request) = &mut request {
                request.headers_mut().extend(login);
            }
            let answer = hub.ask(request).await?;
            let assets: Vec<Asset> =
                serde_json::from_value(answer).map_err(|error| PluginError(error.to_string()))?;
            let asset = assets.into_iter().next();
            asset
                .map(|asset| asset.external_asset_path)
                .ok_or_else(|| PluginError("Discord did not take it".to_owned()))
        })
    }
}
