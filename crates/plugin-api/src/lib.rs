//! What a plugin sees: requests, gateway events, its settings, and a way to send Phoenix an event that
//! never leaves this PC.
#![forbid(unsafe_code)]

pub mod bridge;
pub mod catalog;
pub mod css;
pub mod folders;
pub mod hosts;
pub mod native;
pub mod page;
mod route;
pub mod setting;
pub mod theme;
pub mod toast;

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

pub use async_trait::async_trait;
use bytes::Bytes;
use http::{HeaderMap, Method, StatusCode, header};
use serde::Deserialize;
use serde::de::DeserializeOwned;
pub use serde_json::Value;

pub use route::{Route, api_path};

pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;

/// What happens to a request or a response.
#[derive(Debug)]
pub enum HttpAction {
    /// Unchanged by this plugin.
    Allow,
    /// The plugin edited it in place.
    Modify,
    /// Phoenix gets this instead. For a request, Discord never hears of it.
    RespondLocally(http::Response<Bytes>),
    /// Phoenix sees the request fail, as if the connection broke.
    Drop,
}

/// What happens to a gateway message.
pub enum GatewayAction {
    Allow,
    /// The plugin edited it in place.
    Modify,
    /// The other side never sees it.
    Drop,
    /// Holds the event until the future gives the data to send, or `None` to drop it. Later events of
    /// the same channel wait behind it. After [`DEFER_LIMIT`] the event goes out as it was. Only for
    /// events from Discord; anywhere else it counts as `Allow`.
    Defer(BoxFuture<Option<Value>>),
}

pub const DEFER_LIMIT: std::time::Duration = std::time::Duration::from_secs(2);

/// What a plugin wants to be called for. Everything else passes without being parsed.
#[derive(Debug, Default, Clone)]
pub struct Interests {
    pub requests: Vec<Route>,
    /// Successful JSON responses to these requests.
    pub responses: Vec<Route>,
    /// Dispatch names, such as `MESSAGE_CREATE`.
    pub events: Vec<&'static str>,
    /// Opcodes Phoenix sends to the gateway.
    pub client_ops: Vec<u64>,
}

/// A request to Discord's API.
#[derive(Debug, Clone)]
pub struct ApiRequest {
    pub method: Method,
    pub host: String,
    /// Without the API version: `/channels/1/typing`.
    pub path: String,
    pub query: Option<String>,
    pub headers: HeaderMap,
    /// Empty unless the matching [`Route`] asked for it with [`Route::with_body`].
    pub body: Bytes,
}

impl ApiRequest {
    pub fn segments(&self) -> impl Iterator<Item = &str> {
        self.path.split('/').skip(1)
    }

    /// As sent, without decoding.
    pub fn query_value(&self, key: &str) -> Option<&str> {
        self.query
            .as_deref()?
            .split('&')
            .filter_map(|pair| pair.split_once('='))
            .find_map(|(name, value)| (name == key).then_some(value))
    }
}

/// A gateway dispatch (op 0) on its way to Phoenix.
#[derive(Debug, Clone)]
pub struct DispatchEvent {
    /// May be changed, for example to show a deletion as an update.
    pub name: String,
    pub data: Value,
}

/// A message Phoenix sends to the gateway.
#[derive(Debug, Clone)]
pub struct ClientOp {
    pub op: u64,
    pub data: Value,
}

#[derive(Debug, thiserror::Error)]
pub enum InjectError {
    #[error("Phoenix has no gateway connection that is ready")]
    NotConnected,
}

/// Sends Phoenix events that Discord never sent, and a few things to Discord.
pub trait EventInjector: Send + Sync {
    /// Goes to every open gateway connection, in order with the real events.
    fn inject(&self, event: &str, data: Value) -> Result<(), InjectError>;

    /// Has the last presence that Phoenix sent go to Discord again, soon and through all plugins, for one that
    /// would now make something else of it. Does nothing if there was none.
    fn refresh_presence(&self) {}

    /// Asks Discord's API, without the user's login. The path has no version, as in [`ApiRequest`].
    fn get(&self, _path: &str) -> BoxFuture<Result<Value, PluginError>> {
        Box::pin(async { Err(PluginError("Discord can't be asked here".to_owned())) })
    }

    /// Has Discord take in the picture at this link, for an activity of this application. The answer is its path on
    /// Discord's media proxy. Uses the user's login, as Phoenix does for games, and waits until there is one.
    /// The caller never sees the login.
    fn external_asset(
        &self,
        _application: &str,
        _link: &str,
    ) -> BoxFuture<Result<String, PluginError>> {
        Box::pin(async { Err(PluginError("Discord can't be asked here".to_owned())) })
    }
}

#[derive(Clone)]
pub struct PluginContext {
    pub injector: Arc<dyn EventInjector>,
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct PluginError(pub String);

/// A plugin that panics is switched off until the next start; what it was looking at goes on unchanged.
#[async_trait]
pub trait Plugin: Send + Sync + 'static {
    fn name(&self) -> &'static str;

    /// Asked once, at the start.
    fn interests(&self) -> Interests;

    async fn start(&self, _context: PluginContext) -> Result<(), PluginError> {
        Ok(())
    }

    /// The settings file has changed, maybe not for this plugin. Its switch is set already.
    async fn configure(&self, _config: &PluginConfig, _on: bool) -> Result<(), PluginError> {
        Ok(())
    }

    async fn on_request(&self, _request: &mut ApiRequest) -> HttpAction {
        HttpAction::Allow
    }

    async fn on_response(&self, _request: &ApiRequest, _body: &mut Value) -> HttpAction {
        HttpAction::Allow
    }

    /// Runs on the connection's own task, so it must be quick. Return [`GatewayAction::Defer`] for
    /// anything that waits.
    fn on_dispatch(&self, _event: &mut DispatchEvent) -> GatewayAction {
        GatewayAction::Allow
    }

    fn on_client_op(&self, _op: &mut ClientOp) -> GatewayAction {
        GatewayAction::Allow
    }

    /// The links to the pictures that it shows on the user's profile, for the page: the large one, then the small one.
    fn pictures(&self) -> [Option<String>; 2] {
        [None, None]
    }

    /// Forgets what it has kept, in memory and on disk. Only after the user has asked for it. May wait for the disk.
    fn clear(&self) -> Result<(), PluginError> {
        Ok(())
    }
}

/// One `[plugins.Name]` table of `config.toml`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct PluginConfig {
    /// Absent: the plugin's own default.
    pub enabled: Option<bool>,
    #[serde(flatten)]
    pub settings: toml::Table,
}

impl PluginConfig {
    pub fn settings<T: DeserializeOwned>(&self) -> Result<T, toml::de::Error> {
        self.settings.clone().try_into()
    }
}

/// An answer without a body.
pub fn empty_response(status: StatusCode) -> http::Response<Bytes> {
    let mut response = http::Response::new(Bytes::new());
    *response.status_mut() = status;
    response
}

pub fn json_response(status: StatusCode, body: &Value) -> http::Response<Bytes> {
    let mut response = http::Response::new(Bytes::from(body.to_string()));
    *response.status_mut() = status;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        http::HeaderValue::from_static("application/json"),
    );
    response
}
