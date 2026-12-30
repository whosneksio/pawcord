//! A client that trusts our CA, the proxy, and a pretend Discord behind it with a CA of its own.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use flate2::{Compress, Decompress, FlushCompress, FlushDecompress};
use futures_util::{SinkExt, StreamExt};
use http::{Method, Request, Response, StatusCode, header};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper::upgrade::Upgraded;
use hyper_util::rt::{TokioExecutor, TokioIo};
use pawcord_cert::{CertAuthority, crypto_provider};
use pawcord_plugin_api::bridge::DELETED_MARK;
use pawcord_plugin_api::{
    ApiRequest, DispatchEvent, GatewayAction, HttpAction, Interests, Plugin, PluginContext,
    PluginError, Route, Value, async_trait,
};
use pawcord_proxy::{Banner, Proxy, Switches, Upstream};
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, RootCertStore, ServerConfig};
use serde_json::json;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio_rustls::client::TlsStream;
use tokio_rustls::{TlsAcceptor, TlsConnector};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, Message, Role};

type DiscordSocket = WebSocketStream<TokioIo<Upgraded>>;
type PhoenixSocket = WebSocketStream<TlsStream<TcpStream>>;

struct World {
    proxy: SocketAddr,
    trust_us: ClientConfig,
    switches: Switches,
    banner: Banner,
    /// "METHOD host/path" of each request that got through.
    reached: Arc<Mutex<Vec<String>>>,
    sockets: mpsc::UnboundedReceiver<DiscordSocket>,
}

fn trusting(authority: &CertAuthority) -> ClientConfig {
    let mut roots = RootCertStore::empty();
    roots.add(authority.certificate_der().clone()).unwrap();
    ClientConfig::builder_with_provider(crypto_provider())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth()
}

fn history() -> String {
    json!([{ "id": "10", "channel_id": "7", "content": "c", "author": { "id": "2" } }]).to_string()
}

async fn discord_answers(
    mut request: Request<Incoming>,
    reached: Arc<Mutex<Vec<String>>>,
    sockets: mpsc::UnboundedSender<DiscordSocket>,
) -> Result<Response<Full<Bytes>>, hyper::Error> {
    let host = match request.uri().authority() {
        Some(authority) => authority.to_string(),
        None => request.headers()[header::HOST].to_str().unwrap().to_owned(),
    };
    let path = request.uri().path_and_query().unwrap().to_string();
    if let Some(key) = request.headers().get(header::SEC_WEBSOCKET_KEY) {
        let accept = derive_accept_key(key.as_bytes());
        let upgrade = hyper::upgrade::on(&mut request);
        tokio::spawn(async move {
            let stream = TokioIo::new(upgrade.await.unwrap());
            sockets
                .send(WebSocketStream::from_raw_socket(stream, Role::Server, None).await)
                .ok();
        });
        return Ok(Response::builder()
            .status(101)
            .header(header::UPGRADE, "websocket")
            .header(header::CONNECTION, "Upgrade")
            .header(header::SEC_WEBSOCKET_ACCEPT, accept)
            .body(Full::default())
            .unwrap());
    }
    let method = request.method().clone();
    let gzip = request
        .headers()
        .get(header::ACCEPT_ENCODING)
        .is_some_and(|value| value == "gzip");
    let login = request.headers().get(header::AUTHORIZATION).cloned();
    let sent = request.into_body().collect().await?.to_bytes();
    reached
        .lock()
        .unwrap()
        .push(format!("{method} {host}{path}"));
    let body = if path.ends_with("/messages") && method == Method::GET {
        Bytes::from(history())
    } else if path.ends_with("/external-assets") {
        let login = login
            .as_ref()
            .map_or("nobody", |login| login.to_str().unwrap());
        let sent: Value = serde_json::from_slice(&sent).unwrap();
        let path = format!("external/{login}/{}", sent["urls"][0].as_str().unwrap());
        Bytes::from(json!([{ "url": sent["urls"][0], "external_asset_path": path }]).to_string())
    } else {
        Bytes::from(json!({ "sent": String::from_utf8_lossy(&sent) }).to_string())
    };
    let mut response = Response::builder()
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ALT_SVC, "h3=\":443\"");
    let body = if gzip {
        response = response.header(header::CONTENT_ENCODING, "gzip");
        let mut out = Vec::new();
        let mut encoder = flate2::read::GzEncoder::new(&body[..], flate2::Compression::fast());
        std::io::Read::read_to_end(&mut encoder, &mut out).unwrap();
        out.into()
    } else {
        body
    };
    Ok(response.body(Full::new(body)).unwrap())
}

async fn world(plugins: Vec<Arc<dyn Plugin>>) -> World {
    let real = CertAuthority::generate().unwrap();
    let mut resolver = rustls::server::ResolvesServerCertUsingSni::new();
    for host in ["discord.com", "cdn.discordapp.com", "gateway.discord.gg"] {
        resolver
            .add(host, (*real.leaf(host).unwrap()).clone())
            .unwrap();
    }
    let mut config = ServerConfig::builder_with_provider(crypto_provider())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(resolver));
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    let acceptor = TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let discord = listener.local_addr().unwrap();
    let reached = Arc::new(Mutex::new(Vec::new()));
    let (socket_sender, sockets) = mpsc::unbounded_channel();
    let seen = reached.clone();
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let (acceptor, seen, sockets) = (acceptor.clone(), seen.clone(), socket_sender.clone());
            tokio::spawn(async move {
                let Ok(stream) = acceptor.accept(stream).await else {
                    return;
                };
                let service = service_fn(move |request| {
                    discord_answers(request, seen.clone(), sockets.clone())
                });
                hyper_util::server::conn::auto::Builder::new(TokioExecutor::new())
                    .serve_connection_with_upgrades(TokioIo::new(stream), service)
                    .await
                    .ok();
            });
        }
    });

    let ours = Arc::new(CertAuthority::generate().unwrap());
    let trust_us = trusting(&ours);
    let upstream = Upstream::fixed(trusting(&real), discord);
    let proxy = Proxy::bind("127.0.0.1:0".parse().unwrap(), ours, plugins, upstream)
        .await
        .unwrap();
    let address = proxy.local_addr().unwrap();
    let switches = proxy.switches();
    let banner = proxy.banner();
    tokio::spawn(proxy.run());
    World {
        proxy: address,
        switches,
        banner,
        trust_us,
        reached,
        sockets,
    }
}

fn all_plugins() -> Vec<Arc<dyn Plugin>> {
    let plugins = pawcord_builtin::all(&Default::default(), None).unwrap();
    plugins.into_iter().map(|(plugin, _)| plugin).collect()
}

impl World {
    async fn tls(&self, host: &str, alpn: &[&str]) -> std::io::Result<TlsStream<TcpStream>> {
        let mut config = self.trust_us.clone();
        config.alpn_protocols = alpn.iter().map(|name| name.as_bytes().to_vec()).collect();
        let stream = TcpStream::connect(self.proxy).await?;
        let name = ServerName::try_from(host.to_owned()).unwrap();
        TlsConnector::from(Arc::new(config))
            .connect(name, stream)
            .await
    }

    async fn ask(
        &self,
        http2: bool,
        method: Method,
        host: &str,
        path: &str,
        body: &str,
    ) -> Result<Response<Bytes>, hyper::Error> {
        let sni = if host.contains("example") {
            "discord.com"
        } else {
            host
        };
        let stream = self
            .tls(sni, &[if http2 { "h2" } else { "http/1.1" }])
            .await
            .unwrap();
        let request = Request::builder()
            .method(method)
            .header(header::ACCEPT_ENCODING, "gzip, br")
            .header(header::AUTHORIZATION, "me");
        let body = Full::new(Bytes::from(body.to_owned()));
        let response = if http2 {
            let (mut sender, connection) =
                hyper::client::conn::http2::handshake(TokioExecutor::new(), TokioIo::new(stream))
                    .await?;
            tokio::spawn(connection);
            let request = request
                .uri(format!("https://{host}{path}"))
                .body(body)
                .unwrap();
            sender.send_request(request).await?
        } else {
            let (mut sender, connection) =
                hyper::client::conn::http1::handshake(TokioIo::new(stream)).await?;
            tokio::spawn(connection);
            let request = request
                .uri(path)
                .header(header::HOST, host)
                .body(body)
                .unwrap();
            sender.send_request(request).await?
        };
        let (parts, body) = response.into_parts();
        Ok(Response::from_parts(
            parts,
            body.collect().await?.to_bytes(),
        ))
    }

    async fn gateway(&mut self, query: &str) -> (PhoenixSocket, DiscordSocket) {
        let stream = self.tls("gateway.discord.gg", &[]).await.unwrap();
        let address = format!("wss://gateway.discord.gg/?v=9{query}");
        let (phoenix, _) = tokio_tungstenite::client_async(address, stream)
            .await
            .unwrap();
        (phoenix, self.sockets.recv().await.unwrap())
    }

    fn reached(&self) -> Vec<String> {
        std::mem::take(&mut self.reached.lock().unwrap())
    }
}

fn json_of(response: &Response<Bytes>) -> Value {
    serde_json::from_slice(response.body()).unwrap()
}

#[tokio::test]
async fn requests_pass_or_stay_here() {
    let world = world(all_plugins()).await;
    for http2 in [true, false] {
        for path in [
            "/api/v9/science",
            "/api/v10/metrics/v2",
            "/api/v9/channels/7/typing",
        ] {
            let answer = world
                .ask(http2, Method::POST, "discord.com", path, "{}")
                .await
                .unwrap();
            assert_eq!(answer.status(), StatusCode::NO_CONTENT, "{path}");
        }
        assert!(world.reached().is_empty());
        for (path, body) in [
            ("/api/v9/users/@me?a=b", "plain"),
            ("/api/v9/channels/7/messages", r#"{"content":"hi"}"#),
        ] {
            let answer = world
                .ask(http2, Method::POST, "discord.com", path, body)
                .await
                .unwrap();
            assert_eq!(answer.status(), StatusCode::OK);
            assert_eq!(json_of(&answer)["sent"], body);
            assert!(!answer.headers().contains_key(header::ALT_SVC));
            assert_eq!(world.reached(), [format!("POST discord.com{path}")]);
        }
        let picture = world
            .ask(
                http2,
                Method::GET,
                "cdn.discordapp.com",
                "/icons/1/a.png",
                "",
            )
            .await;
        assert_eq!(picture.unwrap().status(), StatusCode::OK);
        assert_eq!(world.reached(), ["GET cdn.discordapp.com/icons/1/a.png"]);
    }
}

#[tokio::test]
async fn our_folder_on_the_cdn_never_reaches_discord() {
    let world = world(vec![]).await;
    let file = std::env::temp_dir().join(format!("pawcord-proxy-{}.png", std::process::id()));
    std::fs::write(&file, b"\x89PNG\r\n\x1a\n").unwrap();
    world.banner.set(Some(file.clone()));
    let link = world.banner.link().unwrap();
    std::fs::remove_file(file).unwrap();
    let path = link.strip_prefix("https://cdn.discordapp.com").unwrap();
    let paths = [
        (path, StatusCode::OK),
        ("/pawcord/b", StatusCode::NOT_FOUND),
    ];
    for (path, status) in paths {
        for http2 in [false, true] {
            let answer = world
                .ask(http2, Method::GET, "cdn.discordapp.com", path, "")
                .await
                .unwrap();
            assert_eq!(answer.status(), status);
        }
    }
    assert!(world.reached().is_empty());
}

#[tokio::test]
async fn nothing_but_discord_is_reachable() {
    let world = world(vec![]).await;
    for host in ["example.com", "updates.discord.example"] {
        let answer = world.ask(false, Method::GET, host, "/", "").await.unwrap();
        assert_eq!(answer.status(), StatusCode::MISDIRECTED_REQUEST);
    }
    assert!(world.tls("example.com", &[]).await.is_err());
    assert!(world.reached().is_empty());
}

struct Awkward;

/// Has a picture taken in as soon as it starts.
struct Picture(mpsc::UnboundedSender<String>);

#[async_trait]
impl Plugin for Picture {
    fn name(&self) -> &'static str {
        "Picture"
    }

    fn interests(&self) -> Interests {
        Interests::default()
    }

    async fn start(&self, context: PluginContext) -> Result<(), PluginError> {
        let (sender, discord) = (self.0.clone(), context.injector);
        tokio::spawn(
            async move { sender.send(discord.external_asset("5", "a.png").await.unwrap()) },
        );
        Ok(())
    }
}

#[tokio::test]
async fn pictures_wait_for_the_users_login() {
    let (sender, mut paths) = mpsc::unbounded_channel();
    let world = world(vec![Arc::new(Picture(sender))]).await;
    // One for the CDN has no login that is meant for the API.
    world
        .ask(true, Method::GET, "cdn.discordapp.com", "/a", "")
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(world.reached(), ["GET cdn.discordapp.com/a"]);
    world
        .ask(true, Method::GET, "discord.com", "/api/v9/users/@me", "")
        .await
        .unwrap();
    assert_eq!(paths.recv().await.unwrap(), "external/me/a.png");
    let reached = world.reached();
    let asked = "POST discord.com/api/v9/applications/5/external-assets".to_owned();
    assert!(reached.contains(&asked), "{reached:?}");
}

#[async_trait]
impl Plugin for Awkward {
    fn name(&self) -> &'static str {
        "Awkward"
    }

    fn interests(&self) -> Interests {
        Interests {
            requests: vec![
                Route::any("/drop"),
                Route::any("/panic"),
                Route::any("/move/*").with_body(),
            ],
            events: vec!["SLOW", "NEVER", "BOOM"],
            client_ops: vec![3, 4],
            ..Interests::default()
        }
    }

    async fn on_request(&self, request: &mut ApiRequest) -> HttpAction {
        match request.path.as_str() {
            "/drop" => HttpAction::Drop,
            "/panic" => panic!("on purpose"),
            _ => {
                request.path = "/moved".into();
                request.body = "new".into();
                HttpAction::Modify
            }
        }
    }

    fn on_dispatch(&self, event: &mut DispatchEvent) -> GatewayAction {
        let mut data = event.data.clone();
        match event.name.as_str() {
            "SLOW" => GatewayAction::Defer(Box::pin(async move {
                tokio::time::sleep(Duration::from_millis(300)).await;
                data["late"] = true.into();
                Some(data)
            })),
            "NEVER" => GatewayAction::Defer(Box::pin(std::future::pending())),
            _ => {
                event.data = Value::Null;
                panic!("on purpose")
            }
        }
    }

    fn on_client_op(&self, op: &mut pawcord_plugin_api::ClientOp) -> GatewayAction {
        if op.op == 4 {
            return GatewayAction::Drop;
        }
        op.data["status"] = "invisible".into();
        GatewayAction::Modify
    }
}

#[tokio::test]
async fn plugins_can_drop_move_and_panic() {
    let world = world(vec![Arc::new(Awkward)]).await;
    assert!(
        world
            .ask(true, Method::GET, "discord.com", "/api/v9/drop", "")
            .await
            .is_err()
    );
    let answer = world
        .ask(
            true,
            Method::POST,
            "discord.com",
            "/api/v9/move/1?q=1",
            "old",
        )
        .await
        .unwrap();
    assert_eq!(json_of(&answer)["sent"], "new");
    assert_eq!(world.reached(), ["POST discord.com/api/v9/moved?q=1"]);
    let answer = world
        .ask(true, Method::GET, "discord.com", "/api/v9/panic", "")
        .await
        .unwrap();
    assert_eq!(answer.status(), StatusCode::OK);
    // It is off now, so this one goes through as well.
    assert!(
        world
            .ask(true, Method::GET, "discord.com", "/api/v9/drop", "")
            .await
            .is_ok()
    );
}

/// Both ends' compression, written apart from the proxy's own.
struct Streams {
    zlib: bool,
    deflate: Compress,
    inflate: Decompress,
    zstd_out: zstd::stream::write::Encoder<'static, Vec<u8>>,
    zstd_in: zstd::stream::write::Decoder<'static, Vec<u8>>,
}

impl Streams {
    fn new(zlib: bool) -> Self {
        Self {
            zlib,
            deflate: Compress::new(flate2::Compression::best(), true),
            inflate: Decompress::new(true),
            zstd_out: zstd::stream::write::Encoder::new(Vec::new(), 6).unwrap(),
            zstd_in: zstd::stream::write::Decoder::new(Vec::new()).unwrap(),
        }
    }

    async fn send(&mut self, socket: &mut DiscordSocket, seq: u64, name: &str, data: Value) {
        self.raw(socket, json!({ "t": name, "s": seq, "op": 0, "d": data }))
            .await;
    }

    async fn raw(&mut self, socket: &mut DiscordSocket, payload: Value) {
        use std::io::Write;
        let text = payload.to_string();
        if self.zlib {
            let mut out = Vec::with_capacity(text.len() + 1024);
            self.deflate
                .compress_vec(text.as_bytes(), &mut out, FlushCompress::Sync)
                .unwrap();
            let (a, b) = out.split_at(out.len() / 2);
            socket
                .send(Message::Binary(a.to_vec().into()))
                .await
                .unwrap();
            socket
                .send(Message::Binary(b.to_vec().into()))
                .await
                .unwrap();
        } else {
            self.zstd_out.write_all(text.as_bytes()).unwrap();
            self.zstd_out.flush().unwrap();
            let out = std::mem::take(self.zstd_out.get_mut());
            socket.send(Message::Binary(out.into())).await.unwrap();
        }
    }

    async fn receive(&mut self, socket: &mut PhoenixSocket) -> Value {
        use std::io::Write;
        let message = tokio::time::timeout(Duration::from_secs(5), socket.next()).await;
        let data = message.expect("nothing came").unwrap().unwrap().into_data();
        let out = if self.zlib {
            let mut out = Vec::with_capacity(1 << 20);
            self.inflate
                .decompress_vec(&data, &mut out, FlushDecompress::Sync)
                .unwrap();
            out
        } else {
            self.zstd_in.write_all(&data).unwrap();
            self.zstd_in.flush().unwrap();
            std::mem::take(self.zstd_in.get_mut())
        };
        serde_json::from_slice(&out).unwrap()
    }
}

fn message(id: &str, channel: &str, content: &str) -> Value {
    json!({ "id": id, "channel_id": channel, "content": content, "author": { "id": "2" } })
}

async fn gateway_story(zlib: bool) {
    let mut world = world(all_plugins()).await;
    let name = if zlib { "zlib-stream" } else { "zstd-stream" };
    let (mut phoenix, mut discord) = world
        .gateway(&format!("&encoding=json&compress={name}"))
        .await;
    let (mut sent, mut got) = (Streams::new(zlib), Streams::new(zlib));

    sent.raw(
        &mut discord,
        json!({ "t": null, "s": null, "op": 10, "d": { "heartbeat_interval": 1 } }),
    )
    .await;
    assert_eq!(got.receive(&mut phoenix).await["op"], 10);

    // The plugins haven't seen this session, so resuming it is refused here.
    phoenix
        .send(Message::Text(r#"{"op":6,"d":{}}"#.into()))
        .await
        .unwrap();
    let refused = got.receive(&mut phoenix).await;
    assert_eq!((&refused["op"], &refused["d"]), (&json!(9), &json!(false)));
    phoenix
        .send(Message::Text(r#"{"op":2,"d":{"x":1}}"#.into()))
        .await
        .unwrap();
    let identify = discord.next().await.unwrap().unwrap();
    assert_eq!(identify.to_text().unwrap(), r#"{"op":2,"d":{"x":1}}"#);

    let filler: String = (0..200_000u64)
        .map(|n| char::from(b'a' + (n * n % 23) as u8))
        .collect();
    let ready = json!({
        "user": { "id": "1" }, "filler": filler,
        "apex_experiments": { "assignments": { "1": { "1": { "assignments": [] } } } },
    });
    sent.send(&mut discord, 1, "READY", ready).await;
    let ready = got.receive(&mut phoenix).await;
    assert_eq!(ready["d"]["filler"], filler);
    let opened = &ready["d"]["apex_experiments"]["assignments"]["1"]["1"]["assignments"];
    assert!(!opened.as_array().unwrap().is_empty());

    sent.send(
        &mut discord,
        2,
        "MESSAGE_CREATE",
        message("20", "7", "hello"),
    )
    .await;
    assert_eq!(got.receive(&mut phoenix).await["d"]["content"], "hello");
    sent.send(
        &mut discord,
        3,
        "MESSAGE_DELETE",
        json!({ "id": "20", "channel_id": "7" }),
    )
    .await;
    let kept = got.receive(&mut phoenix).await;
    assert_eq!(
        (&kept["t"], &kept["s"]),
        (&json!("MESSAGE_UPDATE"), &json!(3))
    );
    assert_eq!(kept["d"]["content"], format!("hello{DELETED_MARK}"));

    // Dropped as a whole, with an update of ours in its place.
    sent.send(
        &mut discord,
        4,
        "MESSAGE_CREATE",
        message("21", "7", "again"),
    )
    .await;
    got.receive(&mut phoenix).await;
    sent.send(
        &mut discord,
        5,
        "MESSAGE_DELETE_BULK",
        json!({ "ids": ["21"], "channel_id": "7" }),
    )
    .await;
    let added = got.receive(&mut phoenix).await;
    assert_eq!(
        (&added["t"], &added["s"]),
        (&json!("MESSAGE_UPDATE"), &json!(5))
    );
    for seq in 6..40 {
        sent.send(&mut discord, seq, "PRESENCE_UPDATE", json!({ "n": seq }))
            .await;
        let seen = got.receive(&mut phoenix).await;
        assert_eq!((&seen["s"], &seen["d"]["n"]), (&json!(seq), &json!(seq)));
    }

    // The channel's history has both deleted messages again, and still reads as JSON.
    let page = world
        .ask(
            true,
            Method::GET,
            "discord.com",
            "/api/v9/channels/7/messages",
            "",
        )
        .await;
    let page = page.unwrap();
    assert!(!page.headers().contains_key(header::CONTENT_ENCODING));
    let ids: Vec<Value> = json_of(&page)
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].clone())
        .collect();
    assert_eq!(ids, ["21", "20", "10"]);
    let gone = world
        .ask(
            true,
            Method::DELETE,
            "discord.com",
            "/api/v9/channels/7/messages/20",
            "",
        )
        .await;
    assert_eq!(gone.unwrap().status(), StatusCode::NO_CONTENT);
    assert_eq!(got.receive(&mut phoenix).await["t"], "MESSAGE_DELETE");

    let bye = CloseFrame {
        code: 4004.into(),
        reason: "bye".into(),
    };
    discord.close(Some(bye.clone())).await.unwrap();
    assert_eq!(
        phoenix.next().await.unwrap().unwrap(),
        Message::Close(Some(bye))
    );
}

#[tokio::test]
async fn gateway_with_zlib() {
    gateway_story(true).await;
}

#[tokio::test]
async fn gateway_with_zstd() {
    gateway_story(false).await;
}

#[tokio::test]
async fn held_events_keep_their_channel_in_order() {
    let mut world = world(vec![Arc::new(Awkward)]).await;
    let (mut phoenix, mut discord) = world.gateway("&encoding=json&compress=zstd-stream").await;
    let (mut sent, mut got) = (Streams::new(false), Streams::new(false));
    sent.send(&mut discord, 1, "SLOW", json!({ "channel_id": "7" }))
        .await;
    sent.send(
        &mut discord,
        2,
        "MESSAGE_CREATE",
        message("1", "7", "behind it"),
    )
    .await;
    sent.send(
        &mut discord,
        3,
        "MESSAGE_CREATE",
        message("2", "8", "elsewhere"),
    )
    .await;
    assert_eq!(got.receive(&mut phoenix).await["d"]["content"], "elsewhere");
    let slow = got.receive(&mut phoenix).await;
    assert_eq!((&slow["t"], &slow["s"]), (&json!("SLOW"), &json!(3)));
    assert_eq!(slow["d"]["late"], true);
    assert_eq!(got.receive(&mut phoenix).await["d"]["content"], "behind it");

    sent.send(&mut discord, 4, "NEVER", json!({ "channel_id": "7" }))
        .await;
    assert_eq!(got.receive(&mut phoenix).await["t"], "NEVER"); // after the time limit

    phoenix
        .send(Message::Text(r#"{"op":4,"d":{}}"#.into()))
        .await
        .unwrap();
    phoenix
        .send(Message::Text(r#"{"op":3,"d":{"status":"online"}}"#.into()))
        .await
        .unwrap();
    let presence = discord.next().await.unwrap().unwrap();
    assert_eq!(
        presence.to_text().unwrap(),
        r#"{"op":3,"d":{"status":"invisible"}}"#
    );

    sent.send(&mut discord, 5, "BOOM", json!({ "whole": true }))
        .await;
    assert_eq!(got.receive(&mut phoenix).await["d"]["whole"], true);
}

#[tokio::test]
async fn unknown_formats_pass_byte_for_byte() {
    let mut world = world(all_plugins()).await;
    let (mut phoenix, mut discord) = world.gateway("&encoding=etf&compress=zstd-stream").await;
    let bytes = Message::Binary(vec![131, 0, 255, 7].into());
    discord.send(bytes.clone()).await.unwrap();
    assert_eq!(phoenix.next().await.unwrap().unwrap(), bytes);
    phoenix.send(bytes.clone()).await.unwrap();
    assert_eq!(discord.next().await.unwrap().unwrap(), bytes);
}

#[tokio::test]
async fn a_broken_stream_closes_the_connection() {
    let mut world = world(all_plugins()).await;
    let (mut phoenix, mut discord) = world.gateway("&encoding=json&compress=zstd-stream").await;
    discord
        .send(Message::Binary(b"not zstd at all".to_vec().into()))
        .await
        .unwrap();
    let end = tokio::time::timeout(Duration::from_secs(5), phoenix.next())
        .await
        .unwrap();
    assert!(matches!(end, None | Some(Err(_))));
}

/// Without hyper on either side, since it hides how a name was written.
#[tokio::test]
async fn the_gateway_handshake_keeps_its_header_names() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let real = CertAuthority::generate().unwrap();
    let mut certificates = rustls::server::ResolvesServerCertUsingSni::new();
    let host = "gateway.discord.gg";
    certificates
        .add(host, (*real.leaf(host).unwrap()).clone())
        .unwrap();
    let config = ServerConfig::builder_with_provider(crypto_provider())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(certificates));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let discord = listener.local_addr().unwrap();
    let received = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut stream = TlsAcceptor::from(Arc::new(config))
            .accept(stream)
            .await
            .unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            request.push(stream.read_u8().await.unwrap());
        }
        let answer = b"HTTP/1.1 403 Forbidden\r\ncontent-length: 0\r\n\r\n";
        stream.write_all(answer).await.unwrap();
        String::from_utf8(request).unwrap()
    });

    let ours = Arc::new(CertAuthority::generate().unwrap());
    let trust_us = trusting(&ours);
    let upstream = Upstream::fixed(trusting(&real), discord);
    let proxy = Proxy::bind("127.0.0.1:0".parse().unwrap(), ours, Vec::new(), upstream)
        .await
        .unwrap();
    let address = proxy.local_addr().unwrap();
    tokio::spawn(proxy.run());

    let stream = TcpStream::connect(address).await.unwrap();
    let mut stream = TlsConnector::from(Arc::new(trust_us))
        .connect(ServerName::try_from(host).unwrap(), stream)
        .await
        .unwrap();
    let names = [
        "Host: gateway.discord.gg",
        "Connection: Upgrade",
        "Upgrade: websocket",
        "Sec-WebSocket-Version: 13",
        "Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==",
        "Origin: https://discord.com",
        "x-smalL: 1",
    ];
    let request = format!(
        "GET /?v=10&encoding=json HTTP/1.1\r\n{}\r\n\r\n",
        names.join("\r\n")
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut answer = [0; 12];
    stream.read_exact(&mut answer).await.unwrap();
    assert_eq!(&answer, b"HTTP/1.1 403");
    let received = received.await.unwrap();
    for name in names {
        assert!(
            received.contains(&format!("\r\n{name}\r\n")),
            "{name} in {received}"
        );
    }
}

/// Hides typing, and puts what READY said into every other event.
#[derive(Default)]
struct Remembers(Mutex<Value>);

#[async_trait]
impl Plugin for Remembers {
    fn name(&self) -> &'static str {
        "Remembers"
    }

    fn interests(&self) -> Interests {
        Interests {
            requests: vec![Route::any("/drop")],
            events: vec!["READY", "OTHER"],
            ..Interests::default()
        }
    }

    async fn on_request(&self, _: &mut ApiRequest) -> HttpAction {
        HttpAction::Drop
    }

    fn on_dispatch(&self, event: &mut DispatchEvent) -> GatewayAction {
        let mut user = self.0.lock().unwrap();
        if event.name == "READY" {
            *user = event.data["user"].take();
        } else {
            event.data["user"] = user.clone();
        }
        GatewayAction::Modify
    }
}

#[tokio::test]
async fn plugins_turn_on_and_off_while_connected() {
    let mut world = world(vec![Arc::new(Remembers::default())]).await;
    let switches = world.switches.clone();
    assert!(switches.set("Remembers", false));
    assert!(!switches.set("Remembers", false));
    assert!(!switches.set("Nobody", true));

    let (mut phoenix, mut discord) = world.gateway("&encoding=json&compress=zlib-stream").await;
    let (mut sends, mut receives) = (Streams::new(true), Streams::new(true));
    // It is off: READY arrives as it was, though the plugin has seen it.
    sends
        .send(&mut discord, 1, "READY", json!({ "user": "me" }))
        .await;
    assert_eq!(receives.receive(&mut phoenix).await["d"]["user"], "me");
    for (seq, on) in [(2, false), (3, true), (4, false)] {
        switches.set("Remembers", on);
        sends.send(&mut discord, seq, "OTHER", json!({})).await;
        let expected = if on { json!("me") } else { Value::Null };
        assert_eq!(receives.receive(&mut phoenix).await["d"]["user"], expected);
        let answer = world
            .ask(true, Method::GET, "discord.com", "/api/v9/drop", "")
            .await;
        assert_eq!(answer.is_err(), on);
    }
}

#[tokio::test]
async fn an_own_activity_comes_and_goes_with_the_settings() {
    let config: pawcord_builtin::PluginConfigs =
        toml::from_str("[CustomRPC]\nenabled = true\nname = 'Trolley Surfer'").unwrap();
    let plugins = pawcord_builtin::all(&config, None).unwrap();
    let plugins: Vec<_> = plugins.into_iter().map(|(plugin, _)| plugin).collect();
    let find = |plugin: &&Arc<dyn Plugin>| plugin.name() == "CustomRPC";
    let plugin = plugins.iter().find(find).unwrap().clone();
    let mut world = world(plugins).await;
    let (mut phoenix, mut discord) = world.gateway("&encoding=json&compress=zlib-stream").await;
    let (mut sends, mut receives) = (Streams::new(true), Streams::new(true));

    let login = json!({ "op": 2, "d": { "token": "t", "presence": { "status": "unknown", "activities": [] } } });
    phoenix
        .send(Message::Text(login.to_string().into()))
        .await
        .unwrap();
    async fn told(discord: &mut DiscordSocket) -> Value {
        let message = tokio::time::timeout(Duration::from_secs(10), discord.next()).await;
        serde_json::from_str(message.unwrap().unwrap().unwrap().to_text().unwrap()).unwrap()
    }
    let got = told(&mut discord).await;
    assert_eq!(got["d"]["token"], "t");
    let activity = &got["d"]["presence"]["activities"][0];
    assert_eq!(activity["name"], "Trolley Surfer");

    sends.send(&mut discord, 1, "READY", json!({})).await;
    receives.receive(&mut phoenix).await;
    let presence = json!({ "op": 3, "d": { "status": "idle", "activities": [] } });
    phoenix
        .send(Message::Text(presence.to_string().into()))
        .await
        .unwrap();
    let got = told(&mut discord).await;
    assert_eq!(got["d"]["activities"].as_array().unwrap().len(), 1);

    // Without a word from Phoenix, and the first change is not lost to the second.
    let mut own = config["CustomRPC"].clone();
    for details in ["one", "two"] {
        own.settings.insert("details".into(), details.into());
        plugin.configure(&own, true).await.unwrap();
    }
    let mut got = told(&mut discord).await;
    if got["d"]["activities"][0]["details"] == "one" {
        got = told(&mut discord).await;
    }
    assert_eq!(
        (&got["op"], &got["d"]["status"]),
        (&json!(3), &json!("idle"))
    );
    assert_eq!(got["d"]["activities"].as_array().unwrap().len(), 1);
    assert_eq!(got["d"]["activities"][0]["details"], "two");

    world.switches.set("CustomRPC", false);
    plugin.configure(&own, false).await.unwrap();
    let mut got = told(&mut discord).await;
    if got["d"]["activities"] != json!([]) {
        got = told(&mut discord).await;
    }
    assert_eq!(got, presence);
}
