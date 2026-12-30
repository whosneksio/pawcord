//! A folder like `%LocalAppData%\pawcord`, deleted at the end.
#![allow(dead_code, reason = "not every test file uses all of it")]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use http::{HeaderMap, HeaderValue, Method, header};
use pawcord_plugin_api::{
    ApiRequest, DispatchEvent, EventInjector, InjectError, Plugin, PluginContext, Value,
};
use pawcord_scripting::{Status, UserPlugins};

pub struct Folder(pub PathBuf);

impl Folder {
    pub fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let name = format!(
            "pawcord-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let folder = std::env::temp_dir().join(name);
        std::fs::create_dir_all(folder.join("plugins")).unwrap();
        pawcord_plugin_api::folders::make(&folder).unwrap();
        Self(folder)
    }

    /// `more` goes below the five required lines.
    pub fn plugin(&self, id: &str, more: &str, script: &str) {
        let folder = self.0.join("plugins").join(id);
        std::fs::create_dir_all(&folder).unwrap();
        let head = format!(
            "id = '{id}'\nname = 'N'\nversion = '1'\nauthor = 'a'\ndescription = 'd'\n{more}"
        );
        std::fs::write(folder.join("manifest.toml"), head).unwrap();
        std::fs::write(folder.join("index.js"), script).unwrap();
    }

    pub fn starter(&self, id: &str) {
        let from = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../examples/plugins")
            .join(id);
        let to = self.0.join("plugins").join(id);
        std::fs::create_dir_all(&to).unwrap();
        for name in ["manifest.toml", "index.js"] {
            std::fs::copy(from.join(name), to.join(name)).unwrap();
        }
    }

    /// `config` has the tables of the plugins, such as `[user-plugins.x]`.
    pub fn configure(&self, config: &str) {
        std::fs::write(self.0.join("config.toml"), config).unwrap();
    }

    pub fn load(&self, config: &str) -> UserPlugins {
        self.configure(config);
        let mut all: toml::Table = toml::from_str(config).unwrap();
        let all_unsafe = all
            .get("general")
            .and_then(|general| general.get("allow_unsafe_plugins")?.as_bool());
        let configs = all
            .remove("user-plugins")
            .map(|table| table.try_into().unwrap());
        pawcord_scripting::load(
            &self.0,
            &configs.unwrap_or_default(),
            all_unsafe.unwrap_or_default(),
        )
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[derive(Default)]
pub struct Injected(pub Mutex<Vec<(String, Value)>>);

impl EventInjector for Injected {
    fn inject(&self, event: &str, data: Value) -> Result<(), InjectError> {
        self.0.lock().unwrap().push((event.to_owned(), data));
        Ok(())
    }
}

/// Plugins that run, without a proxy.
pub struct Bench {
    pub handle: UserPlugins,
    pub plugins: Vec<Arc<dyn Plugin>>,
    pub injected: Arc<Injected>,
    pub folder: Folder,
}

impl Bench {
    pub async fn start(folder: Folder, config: &str) -> Self {
        let handle = folder.load(config);
        Self::run(folder, handle).await
    }

    pub async fn run(folder: Folder, handle: UserPlugins) -> Self {
        let plugins = handle.join(Vec::new());
        let injected = Arc::new(Injected::default());
        for plugin in &plugins {
            let injector = injected.clone();
            plugin.start(PluginContext { injector }).await.unwrap();
        }
        Self {
            handle,
            plugins,
            injected,
            folder,
        }
    }

    /// One plugin with `id = "t"`, turned on.
    pub async fn one(more: &str, script: &str) -> Self {
        let folder = Folder::new();
        folder.plugin("t", more, script);
        Self::start(folder, "[user-plugins.t]\nenabled = true").await
    }

    pub fn status(&self, id: &str) -> Status {
        let found = self.handle.list().find(|(known, ..)| *known == id);
        found.unwrap().2
    }

    pub fn failure(&self) -> String {
        match self.status("t") {
            Status::Failed(why) => why,
            other => panic!("{other:?}"),
        }
    }

    pub async fn until(&self, what: impl Fn(&Self) -> bool) {
        let start = Instant::now();
        while !what(self) {
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "it never happened"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

pub fn request(method: Method, path: &str, body: &Value) -> ApiRequest {
    let mut headers = HeaderMap::new();
    for (name, value) in [
        (header::AUTHORIZATION, "the-token"),
        (header::COOKIE, "the-cookie"),
        (header::CONTENT_TYPE, "application/json"),
        (header::USER_AGENT, "Phoenix"),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    ApiRequest {
        method,
        host: "discord.com".to_owned(),
        path: path.to_owned(),
        query: None,
        headers,
        body: body.to_string().into(),
    }
}

pub fn event(name: &str, data: Value) -> DispatchEvent {
    DispatchEvent {
        name: name.to_owned(),
        data,
    }
}
