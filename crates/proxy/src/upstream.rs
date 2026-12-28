use std::future::{Ready, ready};
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::task::{Context, Poll};

use hyper_rustls::{HttpsConnector, HttpsConnectorBuilder};
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::client::legacy::connect::dns::{GaiResolver, Name};
use pawcord_cert::crypto_provider;
use rustls::ClientConfig;
use rustls::pki_types::ServerName;
use rustls_platform_verifier::BuilderVerifierExt;
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

/// How the proxy reaches the real servers.
#[derive(Clone)]
pub struct Upstream {
    tls: Arc<ClientConfig>,
    fixed: Option<SocketAddr>,
}

impl Upstream {
    /// Discord, with Windows judging its certificates.
    pub fn discord() -> Result<Self, rustls::Error> {
        let tls = ClientConfig::builder_with_provider(crypto_provider())
            .with_safe_default_protocol_versions()?
            .with_platform_verifier()?
            .with_no_client_auth();
        Ok(Self {
            tls: Arc::new(tls),
            fixed: None,
        })
    }

    /// Every host at one address, for tests.
    pub fn fixed(tls: ClientConfig, address: SocketAddr) -> Self {
        Self {
            tls: Arc::new(tls),
            fixed: Some(address),
        }
    }

    pub(crate) fn http_connector(&self) -> HttpsConnector<HttpConnector<Resolver>> {
        let mut tcp = HttpConnector::new_with_resolver(Resolver(self.fixed));
        tcp.enforce_http(false);
        tcp.set_nodelay(true);
        HttpsConnectorBuilder::new()
            .with_tls_config((*self.tls).clone())
            .https_only()
            .enable_all_versions()
            .wrap_connector(tcp)
    }

    /// A connection for a WebSocket, which needs HTTP/1.1 and one of its own.
    pub(crate) async fn connect(&self, host: &str) -> io::Result<TlsStream<TcpStream>> {
        let stream = match self.fixed {
            Some(address) => TcpStream::connect(address).await?,
            None => TcpStream::connect((host, 443)).await?,
        };
        stream.set_nodelay(true)?;
        let name = ServerName::try_from(host.to_owned()).map_err(io::Error::other)?;
        TlsConnector::from(self.tls.clone())
            .connect(name, stream)
            .await
    }
}

#[derive(Clone)]
pub(crate) struct Resolver(Option<SocketAddr>);

type Addresses = Box<dyn Iterator<Item = SocketAddr> + Send>;

impl tower_service::Service<Name> for Resolver {
    type Response = Addresses;
    type Error = io::Error;
    type Future = futures_util::future::Either<
        Ready<io::Result<Addresses>>,
        std::pin::Pin<Box<dyn Future<Output = io::Result<Addresses>> + Send>>,
    >;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, name: Name) -> Self::Future {
        use futures_util::future::Either;
        match self.0 {
            Some(address) => Either::Left(ready(Ok(Box::new(std::iter::once(address)) as _))),
            None => Either::Right(Box::pin(async move {
                Ok(Box::new(GaiResolver::new().call(name).await?) as _)
            })),
        }
    }
}
