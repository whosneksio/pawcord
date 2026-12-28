//! The starter plugins and `http.fetch`, in the real proxy with a pretend Discord behind it.

mod common;

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use common::Folder;
use futures_util::{SinkExt, StreamExt};
use http::{Method, Request, Response, StatusCode, header};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper::upgrade::Upgraded;
use hyper_util::rt::TokioIo;
use pawcord_builtin::{MessageLogger, NoTrack};
use pawcord_cert::{CertAuthority, crypto_provider};
use pawcord_plugin_api::Value;
use pawcord_plugin_api::toast::{Level, Toast};
use pawcord_proxy::{Proxy, Switches, Upstream};
use pawcord_scripting::UserPlugins;
use pawcord_scripting::fetch::Fetcher;
use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use rustls::sign::CertifiedKey;
use rustls::{ClientConfig, RootCertStore, ServerConfig};
use serde_json::json;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio_rustls::client::TlsStream;
use tokio_rustls::{TlsAcceptor, TlsConnector};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
use tokio_tungstenite::tungstenite::protocol::{Message, Role};

type DiscordSocket = WebSocketStream<TokioIo<Upgraded>>;
type PhoenixSocket = WebSocketStream<TlsStream<TcpStream>>;
/// Path, authorization and body.
type Seen = Arc<Mutex<Vec<(String, String, Value)>>>;

struct World {
    proxy: SocketAddr,
    trust_us: ClientConfig,
    seen: Seen,
    sockets: mpsc::UnboundedReceiver<DiscordSocket>,
    switches: Switches,
    // Last, so that the plugins stop before their folder goes.
    handle: UserPlugins,
    folder: Folder,
}

fn trusting(root: &CertificateDer<'static>) -> ClientConfig {
    let mut roots = RootCertStore::empty();
    roots.add(root.clone()).unwrap();
    ClientConfig::builder_with_provider(crypto_provider())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth()
}

/// A host that isn't Discord's, which [`CertAuthority`] would not sign, with a CA of its own.
fn elsewhere() -> (CertificateDer<'static>, CertifiedKey) {
    let mut params = CertificateParams::default();
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let root_key = KeyPair::generate().unwrap();
    let root = params.self_signed(&root_key).unwrap().der().clone();
    let issuer = Issuer::new(params, root_key);
    let key = KeyPair::generate().unwrap();
    let leaf = CertificateParams::new(["api.example.com".to_owned()])
        .unwrap()
        .signed_by(&key, &issuer)
        .unwrap();
    let key = PrivateKeyDer::try_from(key.serialize_der()).unwrap();
    let leaf = CertifiedKey::from_der(vec![leaf.der().clone()], key, &crypto_provider());
    (root, leaf.unwrap())
}

async fn discord_answers(
    mut request: Request<Incoming>,
    seen: Seen,
    sockets: mpsc::UnboundedSender<DiscordSocket>,
) -> Result<Response<Full<Bytes>>, hyper::Error> {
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
            .status(StatusCode::SWITCHING_PROTOCOLS)
            .header(header::UPGRADE, "websocket")
            .header(header::CONNECTION, "Upgrade")
            .header(header::SEC_WEBSOCKET_ACCEPT, accept)
            .body(Full::default())
            .unwrap());
    }
    let path = request.uri().path().to_owned();
    let token = request.headers().get(header::AUTHORIZATION);
    let token = token.map_or("", |token| token.to_str().unwrap()).to_owned();
    let answer = if request.method() == Method::GET {
        json!([{ "id": "1", "content": "see https://a.com/?utm_source=x&b=1" }])
    } else {
        json!({ "ok": true })
    };
    let body = request.into_body().collect().await?.to_bytes();
    let body = serde_json::from_slice(&body).unwrap_or_default();
    seen.lock().unwrap().push((path.clone(), token, body));
    if path == "/slow" {
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
    let mut response = Response::new(Full::from(answer.to_string()));
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
    Ok(response)
}

impl World {
    async fn new(folder: Folder, config: &str) -> Self {
        let real = CertAuthority::generate().unwrap();
        let mut resolver = rustls::server::ResolvesServerCertUsingSni::new();
        for host in ["discord.com", "gateway.discord.gg"] {
            resolver
                .add(host, (*real.leaf(host).unwrap()).clone())
                .unwrap();
        }
        let (other_root, other_leaf) = elsewhere();
        resolver.add("api.example.com", other_leaf).unwrap();
        let config_tls = ServerConfig::builder_with_provider(crypto_provider())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_cert_resolver(Arc::new(resolver));
        let acceptor = TlsAcceptor::from(Arc::new(config_tls));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let discord = listener.local_addr().unwrap();
        let seen = Seen::default();
        let (sender, sockets) = mpsc::unbounded_channel();
        let reached = seen.clone();
        tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                let (acceptor, seen, sockets) = (acceptor.clone(), reached.clone(), sender.clone());
                tokio::spawn(async move {
                    let Ok(stream) = acceptor.accept(stream).await else {
                        return;
                    };
                    let service =
                        service_fn(move |r| discord_answers(r, seen.clone(), sockets.clone()));
                    hyper::server::conn::http1::Builder::new()
                        .serve_connection(TokioIo::new(stream), service)
                        .with_upgrades()
                        .await
                        .ok();
                });
            }
        });

        let handle = folder.load(config);
        handle.fetch_with(Fetcher::fixed(trusting(&other_root), discord));
        let ours = Arc::new(CertAuthority::generate().unwrap());
        let trust_us = trusting(ours.certificate_der());
        let upstream = Upstream::fixed(trusting(real.certificate_der()), discord);
        // Behind built-in ones, as in pawcord.
        let plugins = handle.join(vec![
            Arc::new(NoTrack::default()),
            Arc::new(MessageLogger::default()),
        ]);
        let address = "127.0.0.1:0".parse().unwrap();
        let proxy = Proxy::bind(address, ours, plugins, upstream).await.unwrap();
        let address = proxy.local_addr().unwrap();
        let switches = proxy.switches();
        tokio::spawn(proxy.run());
        Self {
            proxy: address,
            trust_us,
            seen,
            sockets,
            switches,
            handle,
            folder,
        }
    }

    async fn starter(id: &str, settings: &str) -> Self {
        let folder = Folder::new();
        folder.starter(id);
        Self::new(
            folder,
            &format!("[user-plugins.{id}]\nenabled = true\n{settings}"),
        )
        .await
    }

    async fn tls(&self, host: &str) -> TlsStream<TcpStream> {
        let stream = TcpStream::connect(self.proxy).await.unwrap();
        let name = ServerName::try_from(host.to_owned()).unwrap();
        TlsConnector::from(Arc::new(self.trust_us.clone()))
            .connect(name, stream)
            .await
            .unwrap()
    }

    /// Phoenix asks, and gets status and JSON.
    async fn ask(&self, method: Method, path: &str, body: &Value) -> (StatusCode, Value) {
        let stream = TokioIo::new(self.tls("discord.com").await);
        let (mut sender, connection) = hyper::client::conn::http1::handshake(stream).await.unwrap();
        tokio::spawn(connection);
        let request = Request::builder()
            .method(method)
            .uri(format!("/api/v9{path}"))
            .header(header::HOST, "discord.com")
            .header(header::AUTHORIZATION, "the-token")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Full::new(Bytes::from(body.to_string())))
            .unwrap();
        let (parts, body) = sender.send_request(request).await.unwrap().into_parts();
        let body = body.collect().await.unwrap().to_bytes();
        (
            parts.status,
            serde_json::from_slice(&body).unwrap_or_default(),
        )
    }

    /// What Discord gets when Phoenix sends this.
    async fn sent(&self, path: &str, body: Value) -> Value {
        assert_eq!(self.ask(Method::POST, path, &body).await.0, StatusCode::OK);
        let (_, token, body) = self.seen.lock().unwrap().pop().unwrap();
        assert_eq!(token, "the-token");
        body
    }

    async fn sent_text(&self, content: &str) -> String {
        let body = json!({ "content": content, "nonce": "5" });
        let sent = self.sent("/channels/7/messages", body).await;
        assert_eq!(sent["nonce"], "5");
        sent["content"].as_str().unwrap().to_owned()
    }

    async fn gateway(&mut self) -> (PhoenixSocket, DiscordSocket) {
        let stream = self.tls("gateway.discord.gg").await;
        let address = "wss://gateway.discord.gg/?v=9&encoding=json";
        let (phoenix, _) = tokio_tungstenite::client_async(address, stream)
            .await
            .unwrap();
        (phoenix, self.sockets.recv().await.unwrap())
    }
}

async fn send<S>(socket: &mut WebSocketStream<S>, message: Value)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    socket
        .send(Message::Text(message.to_string().into()))
        .await
        .unwrap();
}

async fn receive<S>(socket: &mut WebSocketStream<S>) -> Value
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let message = tokio::time::timeout(Duration::from_secs(5), socket.next()).await;
    serde_json::from_slice(&message.unwrap().unwrap().unwrap().into_data()).unwrap()
}

#[tokio::test]
async fn a_reload_finds_new_and_changed_plugins() {
    let folder = Folder::new();
    let config = "[user-plugins.old]\nenabled = true\n[user-plugins.new]\nenabled = true\n[user-plugins.gone]\nenabled = true";
    let none = "export const onDispatch = () => {};";
    let events = "[interests]\nevents = ['A']";
    folder.plugin("old", events, none);
    folder.plugin("gone", events, "export const onDispatch = () => drop();");
    let mut world = World::new(folder, config).await;
    let (mut phoenix, mut discord) = world.gateway().await;
    let event = |name: &str| json!({ "op": 0, "s": 1, "t": name, "d": { "by": [] } });
    send(&mut discord, event("B")).await;
    assert_eq!(receive(&mut phoenix).await["d"]["by"], json!([]));

    // Another interest, a plugin that was not there, one that is gone, and one that can't be read.
    let adds = |name: &str| {
        format!(
            "export const onDispatch = (e) => modify({{ data: {{ by: [...e.data.by, '{name}'] }} }});"
        )
    };
    let events = "[interests]\nevents = ['B']";
    world.folder.plugin("old", events, &adds("old"));
    world.folder.plugin("new", events, &adds("new"));
    std::fs::remove_dir_all(world.folder.0.join("plugins").join("gone")).unwrap();
    std::fs::create_dir_all(world.folder.0.join("plugins").join("bad")).unwrap();
    let mut found = world.handle.reload_all().unwrap();
    assert_eq!((found.all, found.broken), (2, 1));
    assert_eq!(found.new.len(), 1);
    let plugins = std::mem::take(&mut found.plugins);
    world.switches.replace(2, plugins).await;
    let ids: Vec<_> = world.handle.list().map(|(id, ..)| id).collect();
    assert_eq!(ids, ["new", "old"]);
    // In the connection that is open.
    send(&mut discord, event("B")).await;
    assert_eq!(
        receive(&mut phoenix).await["d"]["by"],
        json!(["new", "old"])
    );
    send(&mut discord, event("A")).await;
    assert_eq!(receive(&mut phoenix).await["t"], "A");
    // The built-in ones are still there.
    assert!(world.switches.is_on("NoTrack") && !world.switches.is_on("gone"));

    // Nothing is stopped for settings that can't be read.
    world.folder.configure("[user-plugins");
    assert!(world.handle.reload_all().is_err());
    send(&mut discord, event("B")).await;
    assert_eq!(
        receive(&mut phoenix).await["d"]["by"],
        json!(["new", "old"])
    );
}

#[tokio::test]
async fn clear_urls() {
    let world = World::starter("clear-urls", "extra = 'junk, more'\nclean_history = true").await;
    for (before, after) in [
        ("no link? a=b&utm_source=x", "no link? a=b&utm_source=x"),
        ("https://a.com/?b=1&c=%20#d", "https://a.com/?b=1&c=%20#d"),
        (
            "https://a.com/x?utm_source=1&utm_medium=2",
            "https://a.com/x",
        ),
        (
            "hi <https://a.com/?b=1&fbclid=2#top> there",
            "hi <https://a.com/?b=1#top> there",
        ),
        (
            "[x](https://youtu.be/abc?si=123)",
            "[x](https://youtu.be/abc)",
        ),
        (
            "https://www.youtube.com/watch?v=1&si=2&t=3",
            "https://www.youtube.com/watch?v=1&t=3",
        ),
        ("https://a.com/?si=kept", "https://a.com/?si=kept"),
        (
            "https://a.com/?junk=1&more=2 https://x.com/a?s=20&t=x",
            "https://a.com/ https://x.com/a",
        ),
    ] {
        assert_eq!(world.sent_text(before).await, after);
    }
    let (_, history) = world
        .ask(Method::GET, "/channels/7/messages", &json!(null))
        .await;
    assert_eq!(history[0]["content"], "see https://a.com/?b=1");
}

#[tokio::test]
async fn text_replace() {
    let settings = r#"rules = '''
# a comment
teh => the
:shrug: => costs $1
/(\d+) ?eur/i => $1 €
/[/ => broken
nothing here
'''"#;
    let world = World::starter("text-replace", settings).await;
    for (before, after) in [
        ("teh cat, teh dog", "the cat, the dog"),
        (":shrug:", "costs $1"),
        ("5 EUR and 7eur", "5 € and 7 €"),
        ("teh `teh` ```\nteh``` teh", "the `teh` ```\nteh``` the"),
        ("same", "same"),
    ] {
        assert_eq!(world.sent_text(before).await, after);
    }
}

#[tokio::test]
async fn anonymise_filenames() {
    let world = World::starter("anonymise-filenames", "length = 6").await;
    let files = json!({ "files": [
        { "id": "0", "filename": "SPOILER_my secret.tar.gz", "file_size": 5 },
        { "id": "1", "filename": "noending", "file_size": 6 },
    ] });
    let sent = world.sent("/channels/7/attachments", files).await;
    let name = |sent: &Value, index: usize| {
        sent["files"][index]["filename"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let first = name(&sent, 0);
    assert!(
        first.starts_with("SPOILER_") && first.ends_with(".tar.gz"),
        "{first}"
    );
    assert_eq!(first.len(), "SPOILER_".len() + 6 + ".tar.gz".len());
    assert_eq!(name(&sent, 1).len(), 6);
    assert_eq!(sent["files"][0]["file_size"], 5);

    let message = json!({ "content": "x", "attachments": [
        { "id": "0", "filename": "holiday.png", "uploaded_filename": "u/abc/holiday.png" }
    ] });
    let sent = world.sent("/channels/7/messages", message).await;
    let file = &sent["attachments"][0];
    assert_eq!(file["uploaded_filename"], "u/abc/holiday.png");
    let new = file["filename"].as_str().unwrap();
    assert!(new.ends_with(".png") && new != "holiday.png", "{new}");
    assert_eq!(world.sent_text("no files").await, "no files");
}

fn message(id: &str, author: Value, content: &str) -> Value {
    json!({ "op": 0, "t": "MESSAGE_CREATE", "s": 2, "d": {
        "id": id, "channel_id": "7", "content": content, "author": author
    } })
}

#[tokio::test]
async fn keyword_notify() {
    let mut world = World::starter("keyword-notify", "keywords = 'paw, Cord'").await;
    let (mut phoenix, mut discord) = world.gateway().await;
    let ready = json!({ "op": 0, "t": "READY", "s": 1, "d": {
        "user": { "id": "42" }, "session_id": "S"
    } });
    send(&mut discord, ready.clone()).await;
    assert_eq!(receive(&mut phoenix).await, ready);

    let friend = json!({ "id": "5", "username": "ann" });
    for (author, content) in [
        (json!({ "id": "42", "username": "me" }), "paw"),
        (
            json!({ "id": "6", "username": "robot", "bot": true }),
            "paw",
        ),
        (friend.clone(), "paws and cordial"),
    ] {
        send(&mut discord, message("1", author, content)).await;
        assert_eq!(receive(&mut phoenix).await["d"]["content"], content);
    }
    send(&mut discord, message("2", friend, "a cord!")).await;
    assert_eq!(receive(&mut phoenix).await["d"]["id"], "2");
    // Only that one is worth a toast, which is there before Phoenix has the message.
    assert_eq!(
        Toast::take(&world.folder.0),
        [Toast {
            body: Some("a cord!".into()),
            ..Toast::new(Level::Info, "ann wrote \"cord\"")
        }]
    );
}

#[tokio::test]
async fn keyword_notify_with_a_message() {
    let settings = "keywords = 'cord'\nalert = 'message'";
    let mut world = World::starter("keyword-notify", settings).await;
    let (mut phoenix, mut discord) = world.gateway().await;
    let ready = json!({ "op": 0, "t": "READY", "s": 1, "d": {
        "user": { "id": "42" }, "session_id": "S"
    } });
    send(&mut discord, ready.clone()).await;
    assert_eq!(receive(&mut phoenix).await, ready);
    let friend = json!({ "id": "5", "username": "ann" });
    send(&mut discord, message("2", friend, "a cord!")).await;
    assert_eq!(receive(&mut phoenix).await["d"]["id"], "2");
    let alert = receive(&mut phoenix).await;
    assert_eq!(
        (&alert["t"], &alert["d"]["channel_id"]),
        (&json!("MESSAGE_CREATE"), &json!("7"))
    );
    assert_eq!(alert["d"]["content"], "🔔 ann wrote **cord**");
    assert_eq!(alert["d"]["flags"], 64);
    assert!(alert["d"]["id"].as_str().unwrap().parse::<u64>().unwrap() > 1 << 60);
    assert_eq!(Toast::take(&world.folder.0), []);
}

#[tokio::test]
async fn fake_deafen() {
    let mut world = World::starter("fake-deafen", "muted = false").await;
    let (mut phoenix, mut discord) = world.gateway().await;
    let voice = |channel: Value, deaf: bool| {
        json!({ "op": 4, "d": {
            "guild_id": "1", "channel_id": channel, "self_mute": false, "self_deaf": deaf
        } })
    };
    send(&mut phoenix, voice(json!("7"), false)).await;
    assert_eq!(receive(&mut discord).await, voice(json!("7"), true));
    send(&mut phoenix, voice(json!(null), false)).await;
    assert_eq!(receive(&mut discord).await, voice(json!(null), false));
    // IDENTIFY goes past the plugins.
    let identify = json!({ "op": 2, "d": { "token": "the-token" } });
    send(&mut phoenix, identify.clone()).await;
    assert_eq!(receive(&mut discord).await, identify);
}

#[tokio::test]
async fn fetch_reaches_allowed_hosts_only() {
    let folder = Folder::new();
    folder.plugin(
        "t",
        "allowed_hosts = ['api.example.com']\n[interests]\nrequests = [{ path = '/x/*' }]",
        "export async function onRequest(req) {
           const url = { a: 'https://api.example.com/data', b: 'https://discord.com/x',
                         c: 'https://api.example.com/slow' }[req.path.at(-1)];
           try {
             const answer = await pawcord.http.fetch(url);
             return respond(200, [answer.status, answer.json()[0].id]);
           } catch (error) {
             return respond(403, [error.message]);
           }
         }",
    );
    let world = World::new(folder, "[user-plugins.t]\nenabled = true").await;
    let ask = |path| world.ask(Method::POST, path, &Value::Null);
    assert_eq!(ask("/x/a").await, (StatusCode::OK, json!([200, "1"])));
    // Without the user's token.
    assert_eq!(world.seen.lock().unwrap().pop().unwrap().1, "");
    let (status, why) = ask("/x/b").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(why[0].as_str().unwrap().contains("allowed_hosts"), "{why}");
    assert!(world.seen.lock().unwrap().is_empty());
    // Nobody waits longer than 2 seconds: the request goes on to Discord.
    let start = std::time::Instant::now();
    assert_eq!(ask("/x/c").await, (StatusCode::OK, json!({ "ok": true })));
    assert!(start.elapsed() < Duration::from_secs(4));
}
