//! The gateway WebSocket. One task owns a connection with both its streams, so messages of ours can only
//! ever enter between two of Discord's.

use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use futures_util::stream::FuturesUnordered;
use futures_util::{SinkExt, StreamExt};
use http::{Request, Response, StatusCode, Uri, Version, header};
use http_body_util::{BodyExt, Empty};
use hyper::body::Incoming;
use hyper::upgrade::Upgraded;
use hyper_util::rt::TokioIo;
use pawcord_plugin_api::{BoxFuture, ClientOp, DEFER_LIMIT, DispatchEvent, Value};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use tokio::sync::mpsc;
use tokio::time::Instant;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, Message, Role, WebSocketConfig};

use crate::BoxError;
use crate::codec::{CodecError, Compression, StreamDecoder, StreamEncoder};
use crate::http_flow::{Body, Flow, strip_hop_headers};
use crate::registry::{Dispatched, Next, Registry, Told};

const IDENTIFY_READY: &str = "READY";
const OP_DISPATCH: u64 = 0;
const OP_IDENTIFY: u64 = 2;
const OP_PRESENCE: u64 = 3;
const OP_RESUME: u64 = 6;
/// Discord takes five presence updates in 20 seconds. This leaves room for Phoenix's own.
const PRESENCE_PAUSE: Duration = Duration::from_secs(5);
/// Makes Phoenix log in anew instead of resuming.
const INVALID_SESSION: &[u8] = br#"{"t":null,"s":null,"op":9,"d":false}"#;

pub fn is_upgrade<B>(request: &Request<B>) -> bool {
    request
        .headers()
        .get(header::UPGRADE)
        .is_some_and(|value| value.as_bytes().eq_ignore_ascii_case(b"websocket"))
}

/// Passes the handshake on as it is, then relays.
pub async fn open(
    flow: &Flow,
    host: &str,
    mut request: Request<Incoming>,
) -> Result<Response<Body>, BoxError> {
    let mode = Mode::of(request.uri(), &flow.registry);
    let phoenix = hyper::upgrade::on(&mut request);

    let stream = flow.upstream.connect(host).await?;
    let (mut sender, connection) = hyper::client::conn::http1::Builder::new()
        .preserve_header_case(true)
        .handshake(TokioIo::new(stream))
        .await?;
    tokio::spawn(connection.with_upgrades());

    let path = request
        .uri()
        .path_and_query()
        .map_or("/", |path| path.as_str())
        .to_owned();
    let mut ask = Request::new(Empty::<bytes::Bytes>::new());
    *ask.uri_mut() = path.parse()?;
    *ask.headers_mut() = request.headers().clone();
    // How Phoenix wrote the names is kept in here. Cloudflare refuses `origin` in small letters.
    *ask.extensions_mut() = request.extensions().clone();
    ask.headers_mut().insert(header::HOST, host.parse()?);
    // Compression per message would hide the messages from us. Discord doesn't use it.
    ask.headers_mut().remove(header::SEC_WEBSOCKET_EXTENSIONS);
    let mut answer = sender.send_request(ask).await?;

    if answer.status() != StatusCode::SWITCHING_PROTOCOLS {
        tracing::warn!(host, status = %answer.status(), "the gateway refused the connection");
        let (mut parts, body) = answer.into_parts();
        strip_hop_headers(&mut parts.headers);
        parts.extensions.clear();
        return Ok(Response::from_parts(parts, body.boxed()));
    }
    let discord = hyper::upgrade::on(&mut answer);
    let mut accepted = Response::new(Empty::new().map_err(|never| match never {}).boxed());
    *accepted.status_mut() = StatusCode::SWITCHING_PROTOCOLS;
    *accepted.version_mut() = Version::HTTP_11;
    *accepted.headers_mut() = answer.headers().clone();

    let registry = flow.registry.clone();
    let host = host.to_owned();
    tokio::spawn(async move {
        let result = async {
            let (phoenix, discord) = tokio::try_join!(phoenix, discord)?;
            tracing::info!(host, ?mode, "gateway connected");
            match mode {
                Mode::Opaque => {
                    let (mut a, mut b) = (TokioIo::new(phoenix), TokioIo::new(discord));
                    tokio::io::copy_bidirectional(&mut a, &mut b).await?;
                    Ok(())
                }
                Mode::Plugins(compression) => relay(phoenix, discord, compression, registry).await,
            }
        };
        match result.await {
            Ok::<(), BoxError>(()) => tracing::info!(host, "gateway closed"),
            // Both sockets close with the task. Phoenix reconnects, with fresh streams.
            Err(error) => tracing::warn!(host, %error, "gateway connection given up"),
        }
    });
    Ok(accepted)
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Mode {
    /// Byte for byte.
    Opaque,
    Plugins(Compression),
}

impl Mode {
    fn of(uri: &Uri, registry: &Registry) -> Self {
        let value = |key: &str| {
            let mut pairs = uri.query().unwrap_or_default().split('&');
            pairs.find_map(|pair| pair.strip_prefix(key)?.strip_prefix('='))
        };
        let encoding = value("encoding").unwrap_or("json");
        let compression = Compression::from_query(value("compress"));
        match compression {
            Some(compression) if encoding == "json" => {
                if registry.watches_gateway() {
                    Self::Plugins(compression)
                } else {
                    Self::Opaque
                }
            }
            _ => {
                tracing::warn!(
                    encoding,
                    compress = value("compress"),
                    "gateway format not supported, plugins see nothing of this connection"
                );
                Self::Opaque
            }
        }
    }
}

fn socket_config() -> WebSocketConfig {
    // READY can be larger than the defaults allow in one frame.
    WebSocketConfig::default()
        .max_message_size(Some(256 << 20))
        .max_frame_size(Some(256 << 20))
}

async fn relay(
    phoenix: Upgraded,
    discord: Upgraded,
    compression: Compression,
    registry: Arc<Registry>,
) -> Result<(), BoxError> {
    let config = Some(socket_config());
    let mut phoenix =
        WebSocketStream::from_raw_socket(TokioIo::new(phoenix), Role::Server, config).await;
    let mut discord =
        WebSocketStream::from_raw_socket(TokioIo::new(discord), Role::Client, config).await;
    let (join, mut injected) = mpsc::unbounded_channel();
    let mut join = Some(join);
    let mut decoder = StreamDecoder::new(compression)?;
    let mut session = Session::new(registry.clone(), StreamEncoder::new(compression)?);
    let mut waiting: FuturesUnordered<BoxFuture<Finished>> = FuturesUnordered::new();
    // When the presence goes out again, and the earliest time for the one after that.
    let mut presence_at: Option<Instant> = None;
    let mut next_presence = Instant::now();

    loop {
        tokio::select! {
            message = discord.next() => match message.transpose()? {
                Some(message @ (Message::Binary(_) | Message::Text(_))) => {
                    if let Some(text) = decoder.decode(&message.into_data())? {
                        session.receive_from_discord(&text)?;
                    }
                }
                Some(Message::Close(frame)) => {
                    log_close("Discord", frame.as_ref());
                    phoenix.send(Message::Close(frame)).await?;
                    return Ok(());
                }
                // Each side's pings are answered by the WebSocket itself.
                Some(_) => {}
                None => return Ok(()),
            },
            message = phoenix.next() => match message.transpose()? {
                Some(message @ (Message::Binary(_) | Message::Text(_))) => {
                    match from_phoenix(&registry, message) {
                        ToDiscord::Send(message) => discord.send(message).await?,
                        ToDiscord::Drop => {}
                        ToDiscord::Refuse => {
                            tracing::info!("the proxy is new: asked Phoenix to log in instead of resuming");
                            session.write(INVALID_SESSION)?;
                        }
                    }
                }
                Some(Message::Close(frame)) => {
                    log_close("Phoenix", frame.as_ref());
                    discord.send(Message::Close(frame)).await?;
                    return Ok(());
                }
                Some(_) => {}
                None => return Ok(()),
            },
            Some(told) = injected.recv() => match told {
                Told::Event(event) => session.place(event)?,
                Told::Presence => {
                    presence_at.get_or_insert(next_presence.max(Instant::now()));
                }
            },
            () = tokio::time::sleep_until(presence_at.unwrap_or(next_presence)), if presence_at.is_some() => {
                presence_at = None;
                next_presence = Instant::now() + PRESENCE_PAUSE;
                if let Some(message) = presence_again(&registry) {
                    discord.send(message).await?;
                }
            }
            Some(finished) = waiting.next() => session.finish(finished)?,
        }
        // Only now can Phoenix place an event of ours in its session.
        if session.last_seq.is_some()
            && let Some(join) = join.take()
        {
            registry.hub().join(join);
        }
        waiting.extend(session.started.drain(..));
        for frame in session.frames.drain(..) {
            let message = match compression {
                Compression::None => Message::Text(String::from_utf8(frame)?.into()),
                _ => Message::Binary(frame.into()),
            };
            phoenix.feed(message).await?;
        }
        phoenix.flush().await?;
    }
}

/// The code says why a session ended, such as 4004 for a refused login.
fn log_close(by: &str, frame: Option<&CloseFrame>) {
    let code = frame.map(|frame| u16::from(frame.code));
    let reason = frame.map_or("", |frame| frame.reason.as_str());
    tracing::info!(by, code, reason, "gateway close message");
}

enum ToDiscord {
    Send(Message),
    Drop,
    /// Not sent; Phoenix is told that its session is gone.
    Refuse,
}

fn from_phoenix(registry: &Registry, message: Message) -> ToDiscord {
    #[derive(Deserialize)]
    struct Sent<'a> {
        op: u64,
        #[serde(borrow, default)]
        d: Option<&'a RawValue>,
    }
    let data = message.clone().into_data();
    let Ok(sent) = serde_json::from_slice::<Sent>(&data) else {
        return ToDiscord::Send(message);
    };
    if sent.op == OP_RESUME && !registry.seen_ready.load(Ordering::Relaxed) {
        // A resumed session gets no READY, and without one the plugins would know nothing.
        return ToDiscord::Refuse;
    }
    match (sent.op, sent.d) {
        (OP_PRESENCE, Some(raw)) => {
            registry.keep_presence(serde_json::from_str(raw.get()).ok());
        }
        (OP_IDENTIFY, raw) => registry.keep_presence(raw.and_then(first_presence)),
        _ => {}
    }
    if !registry.wants_client_op(sent.op) {
        return ToDiscord::Send(message);
    }
    let value = sent
        .d
        .map_or(Ok(Value::Null), |raw| serde_json::from_str(raw.get()));
    let Ok(value) = value else {
        return ToDiscord::Send(message);
    };
    let mut op = ClientOp {
        op: sent.op,
        data: value,
    };
    match registry.client_op(&mut op) {
        None => ToDiscord::Drop,
        Some(false) => ToDiscord::Send(message),
        Some(true) => ToDiscord::Send(op_message(&op)),
    }
}

fn op_message(op: &ClientOp) -> Message {
    let message = serde_json::json!({ "op": op.op, "d": op.data });
    Message::Text(message.to_string().into())
}

/// The presence in a login. `None` if it leaves the status to Discord, which only a login may do.
fn first_presence(login: &RawValue) -> Option<Value> {
    #[derive(Deserialize)]
    struct Login {
        presence: Option<Value>,
    }
    let login: Login = serde_json::from_str(login.get()).ok()?;
    login
        .presence
        .filter(|presence| presence["status"].as_str().is_some_and(|s| s != "unknown"))
}

/// The last presence that Phoenix sent, as the plugins would have it now.
fn presence_again(registry: &Registry) -> Option<Message> {
    let Some(data) = registry.presence() else {
        tracing::info!(
            "Phoenix has not said yet whether you are online: the change shows with its next presence update"
        );
        return None;
    };
    let mut op = ClientOp {
        op: OP_PRESENCE,
        data,
    };
    registry.client_op(&mut op)?;
    Some(op_message(&op))
}

#[derive(Deserialize)]
struct Envelope<'a> {
    op: u64,
    #[serde(borrow, default)]
    t: Option<Cow<'a, str>>,
    #[serde(default)]
    s: Option<u64>,
    #[serde(borrow, default)]
    d: Option<&'a RawValue>,
}

#[derive(Serialize)]
struct Outgoing<'a> {
    t: &'a str,
    s: Option<u64>,
    op: u64,
    d: &'a Value,
}

/// An event waiting for its turn. A channel's queue exists only while its first event is not ready.
struct Held {
    number: u64,
    event: DispatchEvent,
    /// The plugins that still have to see it.
    next: Next,
    ready: bool,
}

struct Finished {
    queue: String,
    number: u64,
    result: Deferred,
}

enum Deferred {
    Data(Value),
    Drop,
    /// Too late, or the plugin panicked: the event goes out as it was.
    AsItWas,
}

/// The stream to Phoenix, without any sockets.
struct Session {
    registry: Arc<Registry>,
    encoder: StreamEncoder,
    last_seq: Option<u64>,
    held: HashMap<String, VecDeque<Held>>,
    next_number: u64,
    /// Compressed messages, in order.
    frames: Vec<Vec<u8>>,
    /// Deferred work that has to be polled.
    started: Vec<BoxFuture<Finished>>,
}

impl Session {
    fn new(registry: Arc<Registry>, encoder: StreamEncoder) -> Self {
        Self {
            registry,
            encoder,
            last_seq: None,
            held: HashMap::new(),
            next_number: 0,
            frames: Vec::new(),
            started: Vec::new(),
        }
    }

    fn write(&mut self, text: &[u8]) -> Result<(), CodecError> {
        let frame = self.encoder.encode(text)?;
        self.frames.push(frame);
        Ok(())
    }

    fn write_event(&mut self, event: &DispatchEvent) -> Result<(), BoxError> {
        // Phoenix may have seen newer events than the one this was made from, so it always gets the
        // latest number.
        let message = Outgoing {
            t: &event.name,
            s: self.last_seq,
            op: OP_DISPATCH,
            d: &event.data,
        };
        Ok(self.write(&serde_json::to_vec(&message)?)?)
    }

    fn receive_from_discord(&mut self, text: &[u8]) -> Result<(), BoxError> {
        let Ok(envelope) = serde_json::from_slice::<Envelope>(text) else {
            return Ok(self.write(text)?);
        };
        self.last_seq = envelope.s.or(self.last_seq);
        let (OP_DISPATCH, Some(name), Some(raw)) = (envelope.op, &envelope.t, envelope.d) else {
            return Ok(self.write(text)?);
        };
        if name == IDENTIFY_READY {
            self.registry.seen_ready.store(true, Ordering::Relaxed);
        }
        let wanted = self.registry.wants_event(name);
        if !wanted && self.held.is_empty() {
            return Ok(self.write(text)?);
        }
        let event = DispatchEvent {
            name: name.to_string(),
            data: serde_json::from_str(raw.get())?,
        };
        if !wanted {
            return self.place(event);
        }
        match self.registry.dispatch(event.clone(), Next::default()) {
            Dispatched::Unchanged if self.held.is_empty() => Ok(self.write(text)?),
            Dispatched::Unchanged => self.place(event),
            Dispatched::Changed(event) => self.place(event),
            Dispatched::Drop => Ok(()),
            Dispatched::Deferred {
                fallback,
                future,
                next,
            } => {
                self.hold(fallback, future, next);
                Ok(())
            }
        }
    }

    /// Sends the event, or queues it if one of its channel is held.
    fn place(&mut self, event: DispatchEvent) -> Result<(), BoxError> {
        if let Some(queue) = channel(&event).and_then(|id| self.held.get_mut(id)) {
            self.next_number += 1;
            queue.push_back(Held {
                number: self.next_number,
                event,
                next: Next::default(),
                ready: true,
            });
            return Ok(());
        }
        self.write_event(&event)
    }

    fn hold(&mut self, event: DispatchEvent, future: BoxFuture<Option<Value>>, next: Next) {
        self.next_number += 1;
        let number = self.next_number;
        // Without a channel there is nothing it could be out of order with.
        let queue = channel(&event).map_or_else(|| format!("#{number}"), str::to_owned);
        let held = Held {
            number,
            event,
            next,
            ready: false,
        };
        self.held.entry(queue.clone()).or_default().push_back(held);
        self.started.push(Box::pin(async move {
            // On a task of its own, a panic stays there.
            let work = tokio::spawn(future);
            let abort = work.abort_handle();
            let result = match tokio::time::timeout(DEFER_LIMIT, work).await {
                Ok(Ok(Some(data))) => Deferred::Data(data),
                Ok(Ok(None)) => Deferred::Drop,
                Ok(Err(error)) => {
                    tracing::error!(%error, "a plugin failed to finish an event");
                    Deferred::AsItWas
                }
                Err(_) => {
                    abort.abort();
                    Deferred::AsItWas
                }
            };
            Finished {
                queue,
                number,
                result,
            }
        }));
    }

    fn finish(&mut self, finished: Finished) -> Result<(), BoxError> {
        let Finished {
            queue: name,
            number,
            result,
        } = finished;
        let Some(queue) = self.held.get_mut(&name) else {
            return Ok(());
        };
        let Some(at) = queue.iter().position(|held| held.number == number) else {
            return Ok(());
        };
        match result {
            Deferred::Drop => drop(queue.remove(at)),
            Deferred::AsItWas => queue[at].ready = true,
            Deferred::Data(data) => {
                let held = &mut queue[at];
                held.event.data = data;
                held.ready = true;
                // A second plugin may change or drop it, but not hold it again.
                match self
                    .registry
                    .dispatch(held.event.clone(), held.next.clone())
                {
                    Dispatched::Changed(event) => held.event = event,
                    Dispatched::Drop => drop(queue.remove(at)),
                    Dispatched::Unchanged | Dispatched::Deferred { .. } => {}
                }
            }
        }
        let ready = queue.iter().take_while(|held| held.ready).count();
        let out: Vec<Held> = queue.drain(..ready).collect();
        if queue.is_empty() {
            self.held.remove(&name);
        }
        for held in out {
            self.write_event(&held.event)?;
        }
        Ok(())
    }
}

fn channel(event: &DispatchEvent) -> Option<&str> {
    event.data.get("channel_id")?.as_str()
}
