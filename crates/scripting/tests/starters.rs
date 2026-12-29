//! What the starter plugins without a test in `pipeline.rs` do.

mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use common::{Bench, Folder, event, request};
use http::{Method, Request, Response};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use pawcord_cert::crypto_provider;
use pawcord_plugin_api::toast::Toast;
use pawcord_plugin_api::{ApiRequest, GatewayAction, HttpAction, Plugin, Value};
use pawcord_scripting::fetch::Fetcher;
use pawcord_scripting::replay::{self, REPLAY_FILE, Recorder, Step};
use rcgen::{CertificateParams, KeyPair};
use rustls::pki_types::PrivateKeyDer;
use rustls::{ClientConfig, RootCertStore, ServerConfig};
use serde_json::json;
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;

async fn starter(id: &str, settings: &str) -> Bench {
    let folder = Folder::new();
    folder.starter(id);
    let config = format!("[user-plugins.{id}]\nenabled = true\n{settings}");
    Bench::start(folder, &config).await
}

async fn answer(plugin: &dyn Plugin, mut asked: ApiRequest) -> Option<Value> {
    match plugin.on_request(&mut asked).await {
        HttpAction::RespondLocally(response) => {
            Some(serde_json::from_slice(response.body()).unwrap())
        }
        _ => None,
    }
}

/// The text that goes out, and none if the plugin answers itself.
async fn sent(plugin: &dyn Plugin, content: &str) -> Option<String> {
    let body = json!({ "content": content, "nonce": "5" });
    let mut asked = request(Method::POST, "/channels/7/messages", &body);
    if let HttpAction::RespondLocally(_) = plugin.on_request(&mut asked).await {
        return None;
    }
    let body: Value = serde_json::from_slice(&asked.body).unwrap();
    Some(body["content"].as_str().unwrap().to_owned())
}

#[tokio::test]
async fn silent_read() {
    let bench = starter("silent-read", "report_in = [8]").await;
    let ack = |path| request(Method::POST, path, &json!({ "token": null }));
    let plugin = &*bench.plugins[0];
    assert_eq!(
        answer(plugin, ack("/channels/7/messages/1/ack")).await,
        Some(json!({ "token": null }))
    );
    assert_eq!(
        answer(plugin, ack("/channels/8/messages/1/ack")).await,
        None
    );
}

#[tokio::test]
async fn local_commands() {
    let bench = starter("local-commands", "").await;
    let plugin = &*bench.plugins[0];
    // The reply, or none if the text goes out.
    let say = async |content: &str| {
        let body = json!({ "content": content, "nonce": "5" });
        let asked = request(Method::POST, "/channels/7/messages", &body);
        answer(plugin, asked).await?;
        let (_, reply) = bench.injected.0.lock().unwrap().pop().unwrap();
        Some(reply["content"].as_str().unwrap().to_owned())
    };
    assert_eq!(say("hello").await, None);
    assert_eq!(say("/toString").await, None);
    assert_eq!(sent(plugin, "/lenny oh").await.unwrap(), "oh ( ͡° ͜ʖ ͡°)");
    assert_eq!(say("/note buy tea").await.unwrap(), "Noted as number 1.");
    assert_eq!(say("/notes").await.unwrap(), "1. buy tea");
    say("/unnote 1").await.unwrap();
    assert_eq!(say("/notes").await.unwrap(), "There are no notes.");
    assert_eq!(
        say("/link https://a.example/b?c=d%20e").await.unwrap(),
        "a.example/b\nc = d e"
    );
    let help = say("/pawcord").await.unwrap();
    assert!(help.contains("/note: Keeps a text\n"), "{help}");
    say("/remind 1s stretch").await.unwrap();
    bench
        .until(|bench| {
            Toast::take(&bench.folder.0)
                .iter()
                .any(|toast| toast.body.as_deref() == Some("stretch"))
        })
        .await;
}

#[tokio::test]
async fn snippets() {
    let bench = starter(
        "snippets",
        r#"snippets = ["addr => 1 Main St\\nTown", "wrong"]"#,
    )
    .await;
    let plugin = &*bench.plugins[0];
    assert_eq!(
        sent(plugin, "to ;addr  ;other a;addr").await.unwrap(),
        "to 1 Main St\nTown  ;other a;addr"
    );
}

#[tokio::test]
async fn hide_users() {
    let bench = starter("hide-users", "users = ['2']").await;
    let plugin = &*bench.plugins[0];
    let message = |from: &str| json!({ "id": "1", "content": "x", "author": { "id": from } });
    let seen = |name, data| plugin.on_dispatch(&mut event(name, data));
    assert!(matches!(
        seen("MESSAGE_CREATE", message("2")),
        GatewayAction::Drop
    ));
    assert!(matches!(
        seen("MESSAGE_CREATE", message("3")),
        GatewayAction::Allow
    ));
    assert!(matches!(
        seen("TYPING_START", json!({ "user_id": "2" })),
        GatewayAction::Drop
    ));
    let mut reply = message("3");
    reply["referenced_message"] = message("2");
    let mut page = json!([message("2"), message("3"), reply]);
    let asked = request(Method::GET, "/channels/7/messages", &Value::Null);
    plugin.on_response(&asked, &mut page).await;
    let texts: Vec<_> = page
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["content"].as_str().unwrap())
        .collect();
    assert_eq!(texts, ["-# hidden", "x", "x"]);
    assert_eq!(page[2]["referenced_message"]["content"], "-# hidden");
}

type Asked = Arc<Mutex<Vec<Value>>>;

/// A translation service that shouts, as `api.example.com`.
async fn service(asked: Asked) -> Fetcher {
    let key = KeyPair::generate().unwrap();
    let certificate = CertificateParams::new(["api.example.com".to_owned()])
        .unwrap()
        .self_signed(&key)
        .unwrap();
    let mut roots = RootCertStore::empty();
    roots.add(certificate.der().clone()).unwrap();
    let client = ClientConfig::builder_with_provider(crypto_provider())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let server = ServerConfig::builder_with_provider(crypto_provider())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![certificate.der().clone()],
            PrivateKeyDer::try_from(key.serialize_der()).unwrap(),
        )
        .unwrap();
    let acceptor = TlsAcceptor::from(Arc::new(server));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let Ok(stream) = acceptor.accept(stream).await else {
                continue;
            };
            let asked = asked.clone();
            let answer = service_fn(move |request: Request<Incoming>| {
                let asked = asked.clone();
                async move {
                    let body = request.into_body().collect().await?.to_bytes();
                    let body: Value = serde_json::from_slice(&body).unwrap();
                    let texts = body["q"].as_array().unwrap().iter();
                    let texts: Vec<_> = texts.map(|q| q.as_str().unwrap().to_uppercase()).collect();
                    let languages =
                        vec![json!({ "confidence": 90, "language": "de" }); texts.len()];
                    asked.lock().unwrap().push(body);
                    let json = json!({ "translatedText": texts, "detectedLanguage": languages });
                    Ok::<_, hyper::Error>(Response::new(Full::new(Bytes::from(json.to_string()))))
                }
            });
            tokio::spawn(
                hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), answer),
            );
        }
    });
    Fetcher::fixed(client, address)
}

#[tokio::test]
async fn translate() {
    let folder = Folder::new();
    folder.starter("translate");
    let manifest = folder.0.join("plugins/translate/manifest.toml");
    let text = std::fs::read_to_string(&manifest).unwrap();
    let text = text.replace("[\"libretranslate.com\"]", "[\"api.example.com\"]");
    std::fs::write(&manifest, text).unwrap();
    let handle = folder.load(
        "[user-plugins.translate]\nenabled = true\nchannels = ['7']\nhost = 'api.example.com'",
    );
    let asked = Asked::default();
    handle.fetch_with(service(asked.clone()).await);
    let bench = Bench::run(folder, handle).await;
    let [keeper, plugin] = &bench.plugins[..] else {
        panic!("the names are not kept")
    };
    let guild = json!({ "id": "4", "name": "G", "channels": [{ "id": "7", "name": "c" }] });
    keeper.on_dispatch(&mut event("GUILD_CREATE", guild));

    let message = |id: &str, channel: &str| json!({ "id": id, "channel_id": channel, "content": "hallo", "author": { "id": "2" } });
    plugin.on_dispatch(&mut event("MESSAGE_CREATE", message("1", "8")));
    let request = request(Method::GET, "/channels/7/messages", &Value::Null);
    let mut page = json!([message("2", "7"), { "id": "3", "content": "123" }]);
    assert!(matches!(
        plugin.on_response(&request, &mut page).await,
        HttpAction::Allow
    ));
    bench
        .until(|bench| !bench.injected.0.lock().unwrap().is_empty())
        .await;
    let updates = bench.injected.0.lock().unwrap().clone();
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0].0, "MESSAGE_UPDATE");
    assert_eq!(updates[0].1["content"], "hallo\n-# 🌐 HALLO");
    assert_eq!(updates[0].1["guild_id"], "4");
    // Only that channel's text left this PC.
    assert_eq!(asked.lock().unwrap()[0]["q"], json!(["hallo"]));

    // The next time it is known already.
    plugin.on_response(&request, &mut page).await;
    assert_eq!(page[0]["content"], "hallo\n-# 🌐 HALLO");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(asked.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_recording_has_no_secrets_and_can_be_played() {
    let folder = Folder::new();
    folder.plugin(
        "t",
        "unsafe = true\n[interests]\nevents = ['READY', 'E']\nclient_ops = [2, 4]\nrequests = [{ path = '/**', body = true }]",
        "",
    );
    let plugin = folder.0.join("plugins/t");
    let recorder = Recorder::new(&plugin).unwrap();
    // The session itself is not even asked for.
    assert_eq!(recorder.interests().events, ["E"]);
    assert_eq!(recorder.interests().client_ops, [4]);
    let body = json!({ "content": "hi", "token": "the-token" });
    for path in [
        "/auth/login",
        "/webhooks/1/the-token",
        "/channels/7/messages",
    ] {
        let mut asked = request(Method::POST, path, &body);
        asked.query = Some("token=the-token".to_owned());
        assert!(matches!(
            recorder.on_request(&mut asked).await,
            HttpAction::Allow
        ));
        assert_eq!(asked.body, body.to_string());
    }
    recorder.on_dispatch(&mut event(
        "E",
        json!({ "session_id": "the-token", "n": 1 }),
    ));
    let text = std::fs::read_to_string(plugin.join(REPLAY_FILE)).unwrap();
    assert!(
        !text.contains("the-token") && !text.contains("the-cookie"),
        "{text}"
    );
    let steps = replay::read(&text).unwrap();
    let titles: Vec<_> = steps.iter().map(Step::title).collect();
    assert_eq!(
        titles,
        [
            "request POST /webhooks/1/[redacted]",
            "request POST /channels/7/messages",
            "event E"
        ]
    );
}
