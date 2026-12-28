use std::sync::Arc;

use pawcord_cert::{CertAuthority, crypto_provider};
use pawcord_plugin_api::hosts;
use rustls::ServerConfig;
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;

/// Phoenix speaks HTTP/2 to the API and HTTP/1.1 to the gateway.
pub fn server_config(authority: Arc<CertAuthority>) -> Result<Arc<ServerConfig>, rustls::Error> {
    let mut config = ServerConfig::builder_with_provider(crypto_provider())
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(BySni(authority)));
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok(Arc::new(config))
}

struct BySni(Arc<CertAuthority>);

impl std::fmt::Debug for BySni {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("BySni")
    }
}

impl ResolvesServerCert for BySni {
    fn resolve(&self, hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        let host = hello.server_name().filter(|host| hosts::is_routed(host))?;
        self.0
            .leaf(host)
            .inspect_err(|error| tracing::error!(%error, "no certificate"))
            .ok()
    }
}
