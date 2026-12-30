use std::io::Read;
use std::sync::Arc;

use bytes::Bytes;
use http::header::{self, HeaderName};
use http::{HeaderMap, HeaderValue, Request, Response, StatusCode, Uri, Version};
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper_rustls::HttpsConnector;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use pawcord_plugin_api::{ApiRequest, Value, api_path, empty_response, hosts};

use crate::BoxError;
use crate::banner::Banner;
use crate::gateway;
use crate::registry::{HttpOutcome, Registry};
use crate::upstream::{Resolver, Upstream};

pub type Body = BoxBody<Bytes, hyper::Error>;

/// Resets the request's stream.
#[derive(Debug, thiserror::Error)]
pub enum FlowError {
    #[error("dropped by a plugin")]
    Dropped,
    #[error("a body broke off: {0}")]
    Body(#[from] hyper::Error),
    #[error("a plugin made a bad address: {0}")]
    Address(#[from] http::uri::InvalidUri),
    #[error("could not write an answer: {0}")]
    Json(#[from] serde_json::Error),
}

const MAX_JSON: u64 = 256 << 20;

pub struct Flow {
    pub registry: Arc<Registry>,
    pub upstream: Upstream,
    banner: Banner,
    client: Client<HttpsConnector<HttpConnector<Resolver>>, Body>,
}

impl Flow {
    pub fn new(registry: Arc<Registry>, upstream: Upstream, banner: Banner) -> Self {
        let client = Client::builder(TokioExecutor::new())
            // Over HTTP/1.1, Cloudflare refuses names in small letters, as HTTP/2 has them.
            .http1_title_case_headers(true)
            .build(upstream.http_connector());
        Self {
            registry,
            upstream,
            banner,
            client,
        }
    }

    /// An error resets the stream, which is how Phoenix sees a dropped request.
    pub async fn handle(&self, request: Request<Incoming>) -> Result<Response<Body>, FlowError> {
        let Some(host) = asked_host(&request).filter(|host| hosts::is_routed(host)) else {
            tracing::warn!("refused a request to a host that isn't Discord's");
            return Ok(full(empty_response(StatusCode::MISDIRECTED_REQUEST)));
        };
        if hosts::is_gateway(&host) && gateway::is_upgrade(&request) {
            return Ok(gateway::open(self, &host, request)
                .await
                .unwrap_or_else(|error| {
                    tracing::warn!(%error, "could not reach the gateway");
                    full(empty_response(StatusCode::BAD_GATEWAY))
                }));
        }
        if hosts::is_cdn(&host)
            && let Some(response) = self.banner.answer(request.uri().path())
        {
            return Ok(full(response));
        }
        let path = api_path(request.uri().path()).filter(|_| hosts::is_api(&host));
        let Some(path) = path.map(str::to_owned) else {
            return Ok(self.send(&host, request.map(streamed)).await);
        };
        self.registry.hub().note_login(request.headers());
        let wants_response = self.registry.wants_response(request.method(), &path);
        let Some(wants_body) = self
            .registry
            .request_interest(request.method(), &path)
            .or(wants_response.then_some(false))
        else {
            return Ok(self.send(&host, request.map(streamed)).await);
        };
        self.through_plugins(host, path, request, wants_body, wants_response)
            .await
    }

    async fn through_plugins(
        &self,
        host: String,
        path: String,
        request: Request<Incoming>,
        wants_body: bool,
        wants_response: bool,
    ) -> Result<Response<Body>, FlowError> {
        let (mut parts, body) = request.into_parts();
        let (buffered, mut streaming) = if wants_body {
            (body.collect().await?.to_bytes(), None)
        } else {
            (Bytes::new(), Some(streamed(body)))
        };
        let mut seen = ApiRequest {
            method: parts.method.clone(),
            host: host.clone(),
            path,
            query: parts.uri.query().map(str::to_owned),
            headers: parts.headers.clone(),
            body: buffered,
        };
        let asked = (seen.path.clone(), seen.query.clone());
        match self.registry.request(&mut seen).await {
            HttpOutcome::Unchanged => {}
            HttpOutcome::Changed => {
                parts.method = seen.method.clone();
                parts.headers = seen.headers.clone();
                if asked != (seen.path.clone(), seen.query.clone()) {
                    parts.uri = moved(&parts.uri, &asked.0, &seen)?;
                }
                if wants_body {
                    parts.headers.remove(header::CONTENT_LENGTH);
                }
            }
            HttpOutcome::Respond(response) => {
                tracing::debug!(method = %seen.method, path = %masked(&seen.path), status = response.status().as_u16(), "answered here");
                // A streamed body has to be read, or an HTTP/1.1 connection could not be used again.
                if let Some(rest) = streaming.take() {
                    let _ = rest.collect().await;
                }
                return Ok(full(response));
            }
            HttpOutcome::Drop => return Err(FlowError::Dropped),
        }
        if wants_response {
            // Gzip is the one compression we undo below. Phoenix may still get the answer as it came, so
            // only if Phoenix can read it too.
            let gzip = parts
                .headers
                .get_all(header::ACCEPT_ENCODING)
                .iter()
                .any(|value| {
                    value
                        .to_str()
                        .is_ok_and(|value| value.split(',').any(|name| name.trim() == "gzip"))
                });
            let accepted = if gzip { "gzip" } else { "identity" };
            parts
                .headers
                .insert(header::ACCEPT_ENCODING, HeaderValue::from_static(accepted));
        }
        let body = streaming.unwrap_or_else(|| bytes_body(seen.body.clone()));
        let response = self.send(&host, Request::from_parts(parts, body)).await;
        if wants_response && response.status() == StatusCode::OK && is_json(response.headers()) {
            self.plugins_on_response(&seen, response).await
        } else {
            Ok(response)
        }
    }

    async fn plugins_on_response(
        &self,
        request: &ApiRequest,
        response: Response<Body>,
    ) -> Result<Response<Body>, FlowError> {
        let (mut parts, body) = response.into_parts();
        let raw = body.collect().await?.to_bytes();
        let value = plain(&parts.headers, &raw)
            .and_then(|text| serde_json::from_slice::<Value>(&text).map_err(Into::into));
        let mut value = match value {
            Ok(value) => value,
            Err(error) => {
                tracing::warn!(%error, path = %masked(&request.path), "could not read an answer; passed on as it is");
                return Ok(Response::from_parts(parts, bytes_body(raw)));
            }
        };
        match self.registry.response(request, &mut value).await {
            HttpOutcome::Unchanged => Ok(Response::from_parts(parts, bytes_body(raw))),
            HttpOutcome::Changed => {
                parts.headers.remove(header::CONTENT_ENCODING);
                parts.headers.remove(header::CONTENT_LENGTH);
                // It names Discord's version of the body, not ours.
                parts.headers.remove(header::ETAG);
                Ok(Response::from_parts(
                    parts,
                    bytes_body(serde_json::to_vec(&value)?.into()),
                ))
            }
            HttpOutcome::Respond(response) => Ok(full(response)),
            HttpOutcome::Drop => Err(FlowError::Dropped),
        }
    }

    /// Never an error: Phoenix gets a 502, which it knows how to retry.
    async fn send(&self, host: &str, request: Request<Body>) -> Response<Body> {
        let (mut parts, body) = request.into_parts();
        let path = parts.uri.path_and_query().map_or("/", |path| path.as_str());
        parts.uri = match Uri::builder()
            .scheme("https")
            .authority(host)
            .path_and_query(path)
            .build()
        {
            Ok(uri) => uri,
            Err(_) => return full(empty_response(StatusCode::BAD_REQUEST)),
        };
        // The connection to Discord negotiates its own version; the client upgrades this by itself.
        parts.version = Version::HTTP_11;
        parts.extensions.clear();
        strip_hop_headers(&mut parts.headers);
        parts.headers.remove(header::HOST);
        join_cookies(&mut parts.headers);
        match self.client.request(Request::from_parts(parts, body)).await {
            Ok(response) => {
                let (mut parts, body) = response.into_parts();
                strip_hop_headers(&mut parts.headers);
                // Would invite Phoenix to HTTP/3, which goes past us.
                parts.headers.remove(header::ALT_SVC);
                parts.version = Version::HTTP_11;
                parts.extensions.clear();
                Response::from_parts(parts, streamed(body))
            }
            Err(error) => {
                tracing::warn!(error = %chain(&error), host, "Discord did not answer");
                full(empty_response(StatusCode::BAD_GATEWAY))
            }
        }
    }
}

fn asked_host(request: &Request<Incoming>) -> Option<String> {
    let authority = match request.uri().authority() {
        Some(authority) => authority.clone(),
        None => request
            .headers()
            .get(header::HOST)?
            .to_str()
            .ok()?
            .parse()
            .ok()?,
    };
    authority
        .port_u16()
        .is_none_or(|port| port == 443)
        .then(|| authority.host().to_ascii_lowercase())
}

/// The address with the path a plugin wrote, under the same `/api/v9`.
fn moved(uri: &Uri, before: &str, now: &ApiRequest) -> Result<Uri, http::uri::InvalidUri> {
    let version = uri.path().strip_suffix(before).unwrap_or("/api");
    let query = now
        .query
        .as_deref()
        .map(|query| format!("?{query}"))
        .unwrap_or_default();
    format!("{version}{}{query}", now.path).parse()
}

pub fn strip_hop_headers(headers: &mut HeaderMap) {
    let named: Vec<HeaderName> = headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .filter_map(|name| name.trim().parse().ok())
        .collect();
    for name in named {
        headers.remove(name);
    }
    for name in [
        header::CONNECTION,
        header::PROXY_AUTHENTICATE,
        header::PROXY_AUTHORIZATION,
        header::TE,
        header::TRAILER,
        header::TRANSFER_ENCODING,
        header::UPGRADE,
        HeaderName::from_static("keep-alive"),
        HeaderName::from_static("proxy-connection"),
    ] {
        headers.remove(name);
    }
}

/// HTTP/2 may split cookies over several headers, HTTP/1.1 may not.
fn join_cookies(headers: &mut HeaderMap) {
    let cookies: Vec<&[u8]> = headers
        .get_all(header::COOKIE)
        .iter()
        .map(|c| c.as_bytes())
        .collect();
    if cookies.len() > 1
        && let Ok(mut joined) = HeaderValue::from_bytes(&cookies.join(&b"; "[..]))
    {
        joined.set_sensitive(true);
        headers.insert(header::COOKIE, joined);
    }
}

fn is_json(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|kind| kind.starts_with("application/json"))
}

fn plain(headers: &HeaderMap, raw: &Bytes) -> Result<Bytes, BoxError> {
    match headers
        .get(header::CONTENT_ENCODING)
        .map(HeaderValue::as_bytes)
    {
        None | Some(b"identity") => Ok(raw.clone()),
        Some(b"gzip") => {
            let mut out = Vec::new();
            flate2::read::GzDecoder::new(&raw[..])
                .take(MAX_JSON)
                .read_to_end(&mut out)?;
            Ok(out.into())
        }
        Some(_) => Err("an unexpected content-encoding".into()),
    }
}

/// Ids and tokens out of a path, so that logs can be shared.
fn masked(path: &str) -> String {
    let private =
        |part: &str| part.len() > 32 || part.bytes().any(|b| b.is_ascii_digit() || b == b'%');
    path.split('/')
        .map(|part| if private(part) { "*" } else { part })
        .collect::<Vec<_>>()
        .join("/")
}

fn chain(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut next = error.source();
    while let Some(cause) = next {
        text = format!("{text}: {cause}");
        next = cause.source();
    }
    text
}

fn streamed(body: Incoming) -> Body {
    body.boxed()
}

fn bytes_body(bytes: Bytes) -> Body {
    Full::new(bytes).map_err(|never| match never {}).boxed()
}

pub fn full(response: Response<Bytes>) -> Response<Body> {
    response.map(bytes_body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logged_paths_hold_no_ids_or_tokens() {
        assert_eq!(
            masked("/channels/123/messages/456/ack"),
            "/channels/*/messages/*/ack"
        );
        assert_eq!(
            masked("/webhooks/1/abcdefghijklmnopqrstuvwxyzabcdefghij"),
            "/webhooks/*/*"
        );
    }

    #[test]
    fn cookies_are_joined() {
        let mut headers = HeaderMap::new();
        headers.append(header::COOKIE, HeaderValue::from_static("a=1"));
        headers.append(header::COOKIE, HeaderValue::from_static("b=2"));
        join_cookies(&mut headers);
        assert_eq!(
            headers.get_all(header::COOKIE).iter().collect::<Vec<_>>(),
            ["a=1; b=2"]
        );
    }
}
