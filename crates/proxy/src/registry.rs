//! Calls the plugins and keeps their mistakes away from the connection.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use futures_util::FutureExt;
use http::Method;
use pawcord_plugin_api::{
    ApiRequest, BoxFuture, ClientOp, DispatchEvent, EventInjector, GatewayAction, HttpAction,
    InjectError, Interests, Plugin, PluginContext, Value,
};
use tokio::sync::mpsc;

const READY: &str = "READY";

pub struct Registry {
    entries: Vec<Entry>,
    hub: Arc<Hub>,
    /// Whether this process has seen a READY. Without one the plugins know nothing about the session.
    pub seen_ready: AtomicBool,
}

struct Entry {
    plugin: Arc<dyn Plugin>,
    interests: Interests,
    /// The user's switch, which may change at any time.
    enabled: AtomicBool,
    crashed: AtomicBool,
}

impl Entry {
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
        /// The first plugin that has not seen the event yet.
        next: usize,
    },
}

impl Registry {
    pub fn new(plugins: Vec<Arc<dyn Plugin>>) -> Self {
        let entries = plugins
            .into_iter()
            .map(|plugin| Entry {
                interests: plugin.interests(),
                plugin,
                enabled: AtomicBool::new(true),
                crashed: AtomicBool::new(false),
            })
            .collect();
        Self {
            entries,
            hub: Arc::default(),
            seen_ready: AtomicBool::new(false),
        }
    }

    pub fn hub(&self) -> &Arc<Hub> {
        &self.hub
    }

    /// Returns whether that changed anything.
    pub fn switch(&self, name: &str, on: bool) -> bool {
        self.entries
            .iter()
            .filter(|entry| entry.plugin.name() == name)
            .any(|entry| entry.enabled.swap(on, Ordering::Relaxed) != on)
    }

    pub fn is_on(&self, name: &str) -> bool {
        self.entries
            .iter()
            .any(|entry| entry.plugin.name() == name && entry.on())
    }

    /// Plugins that are off count too: turned on, they have to work in the connection there is.
    pub fn watches_gateway(&self) -> bool {
        self.entries.iter().any(|entry| {
            !entry.interests.events.is_empty() || !entry.interests.client_ops.is_empty()
        })
    }

    pub async fn start(&self) {
        for entry in &self.entries {
            let context = PluginContext {
                injector: self.hub.clone(),
            };
            match AssertUnwindSafe(entry.plugin.start(context))
                .catch_unwind()
                .await
            {
                Ok(Ok(())) => tracing::info!(plugin = entry.plugin.name(), "started"),
                Ok(Err(error)) => {
                    entry.crashed.store(true, Ordering::Relaxed);
                    tracing::error!(plugin = entry.plugin.name(), %error, "plugin did not start");
                }
                Err(_) => entry.crash(),
            }
        }
    }

    /// Whether any plugin wants this request, and whether one needs its body.
    pub fn request_interest(&self, method: &Method, path: &str) -> Option<bool> {
        let mut routes = self
            .entries
            .iter()
            .filter(|entry| entry.on())
            .flat_map(|entry| &entry.interests.requests)
            .filter(|route| route.matches(method, path))
            .peekable();
        routes.peek()?;
        Some(routes.any(|route| route.wants_body()))
    }

    pub fn wants_response(&self, method: &Method, path: &str) -> bool {
        self.entries.iter().any(|entry| {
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
        for entry in self.entries.iter().filter(|entry| entry.on()) {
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
        for entry in self.entries.iter().filter(|entry| entry.on()) {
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
        self.entries
            .iter()
            .filter(|entry| entry.on() || entry.only_listens(name))
            .any(|entry| entry.interests.events.contains(&name))
    }

    /// Runs the plugins from number `first` on.
    pub fn dispatch(&self, mut event: DispatchEvent, first: usize) -> Dispatched {
        let name = event.name.clone();
        let mut changed = false;
        for (index, entry) in self.entries.iter().enumerate().skip(first) {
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
                        next: index + 1,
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

    pub fn wants_client_op(&self, op: u64) -> bool {
        self.entries
            .iter()
            .any(|entry| entry.on() && entry.interests.client_ops.contains(&op))
    }

    /// `None` to keep it from Discord, otherwise whether it was changed.
    pub fn client_op(&self, message: &mut ClientOp) -> Option<bool> {
        let op = message.op;
        let mut changed = false;
        for entry in self.entries.iter().filter(|entry| entry.on()) {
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

/// The open gateway connections, for events of our own.
#[derive(Default)]
pub struct Hub {
    connections: Mutex<Vec<mpsc::UnboundedSender<DispatchEvent>>>,
}

impl Hub {
    pub fn join(&self, connection: mpsc::UnboundedSender<DispatchEvent>) {
        self.connections
            .lock()
            .unwrap_or_else(|broken| broken.into_inner())
            .push(connection);
    }
}

impl EventInjector for Hub {
    fn inject(&self, event: &str, data: Value) -> Result<(), InjectError> {
        let mut connections = self
            .connections
            .lock()
            .unwrap_or_else(|broken| broken.into_inner());
        connections.retain(|connection| {
            connection
                .send(DispatchEvent {
                    name: event.to_owned(),
                    data: data.clone(),
                })
                .is_ok()
        });
        if connections.is_empty() {
            Err(InjectError::NotConnected)
        } else {
            Ok(())
        }
    }
}
