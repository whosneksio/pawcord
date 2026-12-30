//! The local HTTPS and WebSocket proxy between Phoenix and Discord.
//!
//! It answers only for the hosts in [`pawcord_plugin_api::hosts`] and forwards to nothing else, so
//! other programs on this PC gain nothing by connecting to it.
#![forbid(unsafe_code)]

mod banner;
mod codec;
mod gateway;
mod http_flow;
mod registry;
mod tls;
mod upstream;

use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use hyper::service::service_fn;
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::server::conn::auto;
use pawcord_cert::CertAuthority;
use pawcord_plugin_api::Plugin;
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;

pub use banner::Banner;
pub use upstream::Upstream;

use http_flow::Flow;
use registry::Registry;

const HANDSHAKE_LIMIT: Duration = Duration::from_secs(10);

pub struct Proxy {
    listener: TcpListener,
    acceptor: TlsAcceptor,
    flow: Arc<Flow>,
    registry: Arc<Registry>,
    banner: Banner,
}

#[derive(Clone)]
pub struct Switches(Arc<Registry>);

impl Switches {
    /// Returns whether that changed anything.
    pub fn set(&self, plugin: &str, on: bool) -> bool {
        self.0.switch(plugin, on)
    }

    /// Puts these behind the first `keep` plugins, in the place of all others, and starts them. Open connections stay.
    pub async fn replace(&self, keep: usize, plugins: Vec<Arc<dyn Plugin>>) {
        self.0.replace(keep, plugins).await;
    }

    /// Whether it is on and has not crashed.
    pub fn is_on(&self, plugin: &str) -> bool {
        self.0.is_on(plugin)
    }
}

impl Proxy {
    /// Port 0 lets Windows pick a free one; see [`Self::local_addr`].
    pub async fn bind(
        address: SocketAddr,
        authority: Arc<CertAuthority>,
        plugins: Vec<Arc<dyn Plugin>>,
        upstream: Upstream,
    ) -> io::Result<Self> {
        let registry = Arc::new(Registry::new(plugins, &upstream));
        let banner = Banner::default();
        Ok(Self {
            listener: TcpListener::bind(address).await?,
            acceptor: TlsAcceptor::from(tls::server_config(authority).map_err(io::Error::other)?),
            flow: Arc::new(Flow::new(registry.clone(), upstream, banner.clone())),
            registry,
            banner,
        })
    }

    /// Turns plugins on and off, also while the proxy runs. All are on at first.
    pub fn switches(&self) -> Switches {
        Switches(self.registry.clone())
    }

    /// The picture for the pawcord page, which can change while the proxy runs. There is none at first.
    pub fn banner(&self) -> Banner {
        self.banner.clone()
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.listener.local_addr()
    }

    /// Serves until the future is dropped.
    pub async fn run(self) {
        self.registry.start().await;
        loop {
            match self.listener.accept().await {
                Ok((stream, _)) => {
                    let (acceptor, flow) = (self.acceptor.clone(), self.flow.clone());
                    tokio::spawn(async move {
                        if let Err(error) = serve(stream, acceptor, flow).await {
                            tracing::debug!(%error, "connection ended");
                        }
                    });
                }
                Err(error) => {
                    // Out of sockets, most likely. Trying again at once would only spin.
                    tracing::warn!(%error, "could not accept a connection");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
        }
    }
}

type BoxError = Box<dyn std::error::Error + Send + Sync>;

async fn serve(stream: TcpStream, acceptor: TlsAcceptor, flow: Arc<Flow>) -> Result<(), BoxError> {
    stream.set_nodelay(true)?;
    let stream = tokio::time::timeout(HANDSHAKE_LIMIT, acceptor.accept(stream)).await??;
    let service = service_fn(move |request| {
        let flow = flow.clone();
        async move { flow.handle(request).await }
    });
    auto::Builder::new(TokioExecutor::new())
        // For the gateway's handshake, see `gateway::open`.
        .preserve_header_case(true)
        .serve_connection_with_upgrades(TokioIo::new(stream), service)
        .await
}
