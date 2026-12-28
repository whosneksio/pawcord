//! HTTPS requests of plugins, to the hosts their manifests name.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http::header::{self, HeaderName};
use http::{HeaderValue, Method, Request, Uri};
use http_body_util::{BodyExt, Full, Limited};
use hyper_util::rt::TokioIo;
use pawcord_cert::crypto_provider;
use rustls::ClientConfig;
use rustls::pki_types::ServerName;
use rustls_platform_verifier::BuilderVerifierExt;
use serde::{Deserialize, Serialize};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;

const LIMIT: usize = 1 << 20;
const PATIENCE: Duration = Duration::from_secs(10);

/// What a plugin asks for, not yet checked.
#[derive(Debug, Deserialize)]
pub struct Asked {
    url: String,
    method: String,
    headers: BTreeMap<String, String>,
    body: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct Answer {
    status: u16,
    headers: BTreeMap<String, String>,
    text: String,
}

impl Asked {
    pub fn check(self, allowed: &[String]) -> Result<Request<Full<Bytes>>, String> {
        let uri: Uri = self.url.parse().map_err(|_| "this is no URL".to_owned())?;
        let host = uri.host().unwrap_or_default().to_ascii_lowercase();
        let plain = uri
            .authority()
            .is_some_and(|authority| authority.as_str().eq_ignore_ascii_case(&host));
        if uri.scheme_str() != Some("https") || !plain {
            return Err("the URL has to be https://host/path, without a port or a user".to_owned());
        }
        if !allowed.contains(&host) {
            return Err(format!("{host} is not in allowed_hosts"));
        }
        let method = match self.method.as_str() {
            "GET" => Method::GET,
            "HEAD" => Method::HEAD,
            "POST" => Method::POST,
            other => return Err(format!("the method {other} is not supported")),
        };
        let mut request = Request::new(Full::from(self.body.unwrap_or_default()));
        for (name, value) in self.headers {
            let bad = |_| format!("the header {name} is not valid");
            let key = HeaderName::try_from(&name).map_err(|_| bad(()))?;
            let value = HeaderValue::try_from(value).map_err(|_| bad(()))?;
            if [
                header::HOST,
                header::CONTENT_LENGTH,
                header::TRANSFER_ENCODING,
                header::CONNECTION,
                header::UPGRADE,
            ]
            .contains(&key)
            {
                return Err(format!("the header {name} can't be set"));
            }
            request.headers_mut().insert(key, value);
        }
        *request.method_mut() = method;
        *request.uri_mut() = uri;
        Ok(request)
    }
}

#[derive(Clone)]
pub struct Fetcher {
    tls: Arc<ClientConfig>,
    fixed: Option<SocketAddr>,
}

type BoxError = Box<dyn std::error::Error + Send + Sync>;

impl Fetcher {
    /// The internet, with Windows judging the certificates.
    pub fn system() -> Result<Self, rustls::Error> {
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

    pub async fn fetch(self, request: Request<Full<Bytes>>) -> Result<Answer, String> {
        tokio::time::timeout(PATIENCE, self.ask(request))
            .await
            .map_err(|_| "no answer in 10 seconds".to_owned())?
            .map_err(|error| error.to_string())
    }

    /// Redirects are not followed: they could lead to a host that is not allowed.
    async fn ask(self, mut request: Request<Full<Bytes>>) -> Result<Answer, BoxError> {
        let host = request.uri().host().unwrap_or_default().to_owned();
        let stream = match self.fixed {
            Some(address) => TcpStream::connect(address).await?,
            None => TcpStream::connect((host.as_str(), 443)).await?,
        };
        let name = ServerName::try_from(host.clone())?;
        let stream = TlsConnector::from(self.tls).connect(name, stream).await?;
        let (mut sender, connection) =
            hyper::client::conn::http1::handshake(TokioIo::new(stream)).await?;

        let path = request
            .uri()
            .path_and_query()
            .map_or("/", |path| path.as_str());
        *request.uri_mut() = path.parse()?;
        let headers = request.headers_mut();
        headers.insert(header::HOST, host.parse()?);
        headers.insert(
            header::ACCEPT_ENCODING,
            HeaderValue::from_static("identity"),
        );
        let answer = async {
            let (parts, body) = sender.send_request(request).await?.into_parts();
            let body = Limited::new(body, LIMIT).collect().await?.to_bytes();
            Ok(Answer {
                status: parts.status.as_u16(),
                headers: parts
                    .headers
                    .iter()
                    .filter_map(|(name, value)| {
                        Some((name.to_string(), value.to_str().ok()?.to_owned()))
                    })
                    .collect(),
                text: String::from_utf8_lossy(&body).into_owned(),
            })
        };
        // Polled together and dropped together, so nothing outlives the time limit.
        let mut connection = std::pin::pin!(connection);
        let mut answer = std::pin::pin!(answer);
        tokio::select! {
            answer = &mut answer => answer,
            ended = &mut connection => {
                ended?;
                answer.await
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_allowed_hosts() {
        let check = |url: &str, header: &str| {
            Asked {
                url: url.to_owned(),
                method: "GET".to_owned(),
                headers: BTreeMap::from([(header.to_owned(), "x".to_owned())]),
                body: None,
            }
            .check(&["api.example.com".to_owned()])
            .map(|_| ())
        };
        check("https://api.example.com/a?b=c", "accept").unwrap();
        check("https://API.example.com", "authorization").unwrap();
        for bad in [
            "http://api.example.com/",
            "https://api.example.com:8443/",
            "https://me@api.example.com/",
            "https://example.com/",
            "https://api.example.com.evil.net/",
            "file:///C:/x",
            "/x",
        ] {
            assert!(check(bad, "accept").is_err(), "{bad}");
        }
        assert!(check("https://api.example.com/", "Host").is_err());
        assert!(check("https://api.example.com/", "a b").is_err());
    }
}
