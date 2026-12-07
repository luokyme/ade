mod push;

use std::{
    collections::HashMap,
    net::SocketAddr,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use anyhow::{Context as _, Result, anyhow, bail};
use async_tungstenite::{
    WebSocketStream,
    tokio::TokioAdapter,
    tungstenite::{
        Message, handshake::derive_accept_key, protocol::Role, protocol::WebSocketConfig,
    },
};
use futures::StreamExt as _;
use serde::Deserialize;
use serde_json::value::RawValue;
use sha2::{Digest as _, Sha256};
use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    net::{TcpListener, TcpStream},
    sync::mpsc,
};

/// Sent well under the one-minute idle timeout of the proxy in front of the relay.
const PING_INTERVAL: Duration = Duration::from_secs(25);
const IDLE_TIMEOUT: Duration = Duration::from_secs(80);
const MAX_HEADER_BYTES: usize = 16 * 1024;
const MAX_MESSAGE_BYTES: usize = 32 * 1024 * 1024;
const MAX_DEVICES: usize = 256;
const MAX_CLIENTS_PER_DEVICE: usize = 8;
const OUTBOX_CAPACITY: usize = 4096;

struct StaticFile {
    path: &'static str,
    content_type: &'static str,
    body: &'static [u8],
}

const STATIC_FILES: &[StaticFile] = &[
    StaticFile {
        path: "/",
        content_type: "text/html; charset=utf-8",
        body: include_bytes!("../web/index.html"),
    },
    StaticFile {
        path: "/app.js",
        content_type: "text/javascript; charset=utf-8",
        body: include_bytes!("../web/app.js"),
    },
    StaticFile {
        path: "/markdown.js",
        content_type: "text/javascript; charset=utf-8",
        body: include_bytes!("../web/markdown.js"),
    },
    StaticFile {
        path: "/app.css",
        content_type: "text/css; charset=utf-8",
        body: include_bytes!("../web/app.css"),
    },
    StaticFile {
        path: "/sw.js",
        content_type: "text/javascript; charset=utf-8",
        body: include_bytes!("../web/sw.js"),
    },
    StaticFile {
        path: "/manifest.webmanifest",
        content_type: "application/manifest+json",
        body: include_bytes!("../web/manifest.webmanifest"),
    },
    StaticFile {
        path: "/icon-192.png",
        content_type: "image/png",
        body: include_bytes!("../web/icon-192.png"),
    },
    StaticFile {
        path: "/icon-512.png",
        content_type: "image/png",
        body: include_bytes!("../web/icon-512.png"),
    },
];

type Outbox = mpsc::Sender<Message>;

struct Peer {
    id: u64,
    outbox: Outbox,
}

#[derive(Default)]
struct Device {
    secret_hash: Option<[u8; 32]>,
    host: Option<Peer>,
    clients: HashMap<u64, (Outbox, [u8; 32])>,
}

struct Relay {
    devices: Mutex<HashMap<String, Device>>,
    next_peer: AtomicU64,
    vapid: push::Vapid,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Hello {
    role: PeerRole,
    device: String,
    secret: String,
}

#[derive(Deserialize, PartialEq, Clone, Copy)]
#[serde(rename_all = "lowercase")]
enum PeerRole {
    Host,
    Client,
}

#[derive(Deserialize)]
struct HostFrame<'a> {
    #[serde(default)]
    to: Option<u64>,
    #[serde(borrow, default)]
    msg: Option<&'a RawValue>,
    #[serde(default)]
    push: Option<push::PushRequest>,
}

fn main() -> Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let mut listen: SocketAddr = "127.0.0.1:18780".parse()?;
    let mut data_dir = PathBuf::from("/var/lib/ade-relay");
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--listen" => {
                listen = args
                    .next()
                    .context("--listen needs an address")?
                    .parse()
                    .context("invalid --listen address")?;
            }
            "--data" => data_dir = args.next().context("--data needs a directory")?.into(),
            other => {
                bail!("unknown argument {other}; usage: ade-relay [--listen ADDR] [--data DIR]")
            }
        }
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(serve(listen, data_dir))
}

async fn serve(listen: SocketAddr, data_dir: PathBuf) -> Result<()> {
    rustls::crypto::ring::default_provider()
        .install_default()
        .map_err(|_| anyhow!("failed to install the TLS crypto provider"))?;
    let vapid = push::Vapid::load_or_create(&data_dir).await?;
    let relay = Arc::new(Relay {
        devices: Mutex::new(HashMap::new()),
        next_peer: AtomicU64::new(1),
        vapid,
    });
    let listener = TcpListener::bind(listen)
        .await
        .with_context(|| format!("failed to listen on {listen}"))?;
    log::info!("listening on {listen}");
    loop {
        let (stream, address) = match listener.accept().await {
            Ok(accepted) => accepted,
            Err(error) => {
                log::warn!("accept failed: {error}");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let relay = relay.clone();
        tokio::spawn(async move {
            if let Err(error) = handle_connection(relay, stream).await {
                log::debug!("{address}: {error:#}");
            }
        });
    }
}

struct Request {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    rest: Vec<u8>,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

async fn read_request(stream: &mut TcpStream) -> Result<Request> {
    let mut buffer = Vec::with_capacity(1024);
    let mut chunk = [0u8; 2048];
    let end = loop {
        if let Some(end) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            break end;
        }
        if buffer.len() > MAX_HEADER_BYTES {
            bail!("request header too large");
        }
        let read = tokio::time::timeout(Duration::from_secs(15), stream.read(&mut chunk))
            .await
            .context("request header timed out")??;
        if read == 0 {
            bail!("connection closed before the request header ended");
        }
        buffer.extend_from_slice(chunk.get(..read).unwrap_or_default());
    };
    let rest = buffer.get(end + 4..).unwrap_or_default().to_vec();
    let header = std::str::from_utf8(buffer.get(..end).unwrap_or_default())
        .context("request header is not UTF-8")?;
    let mut lines = header.split("\r\n");
    let request_line = lines.next().context("empty request")?;
    let mut parts = request_line.split(' ');
    let method = parts.next().context("missing method")?.to_string();
    let target = parts.next().context("missing path")?;
    let path = target.split('?').next().unwrap_or(target).to_string();
    let headers = lines
        .filter_map(|line| {
            let (key, value) = line.split_once(':')?;
            Some((key.trim().to_string(), value.trim().to_string()))
        })
        .collect();
    Ok(Request {
        method,
        path,
        headers,
        rest,
    })
}

async fn handle_connection(relay: Arc<Relay>, mut stream: TcpStream) -> Result<()> {
    let request = read_request(&mut stream).await?;
    let wants_websocket = request
        .header("upgrade")
        .is_some_and(|value| value.eq_ignore_ascii_case("websocket"));
    if request.path == "/ws" && wants_websocket {
        let key = request
            .header("sec-websocket-key")
            .context("missing Sec-WebSocket-Key")?;
        let accept = derive_accept_key(key.as_bytes());
        let response = format!(
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
        );
        stream.write_all(response.as_bytes()).await?;
        let mut config = WebSocketConfig::default();
        config.max_message_size = Some(MAX_MESSAGE_BYTES);
        config.max_frame_size = Some(MAX_MESSAGE_BYTES);
        let socket = WebSocketStream::from_partially_read(
            TokioAdapter::new(stream),
            request.rest,
            Role::Server,
            Some(config),
        )
        .await;
        return handle_socket(relay, socket).await;
    }
    respond_http(&relay, &request, &mut stream).await
}

async fn respond_http(relay: &Relay, request: &Request, stream: &mut TcpStream) -> Result<()> {
    let (status, content_type, cache, body): (&str, &str, &str, std::borrow::Cow<[u8]>) =
        if request.method != "GET" && request.method != "HEAD" {
            (
                "405 Method Not Allowed",
                "text/plain",
                "no-store",
                b"method not allowed".as_slice().into(),
            )
        } else if request.path == "/vapid" {
            (
                "200 OK",
                "text/plain",
                "no-store",
                relay.vapid.public_key_base64().into_bytes().into(),
            )
        } else if let Some(file) = STATIC_FILES.iter().find(|file| file.path == request.path) {
            let cache = if file.content_type.starts_with("image/") {
                "public, max-age=86400"
            } else {
                "no-cache"
            };
            ("200 OK", file.content_type, cache, file.body.into())
        } else {
            (
                "404 Not Found",
                "text/plain",
                "no-store",
                b"not found".as_slice().into(),
            )
        };
    let header = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: {cache}\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(header.as_bytes()).await?;
    if request.method != "HEAD" {
        stream.write_all(&body).await?;
    }
    stream.shutdown().await?;
    Ok(())
}

fn hash_secret(secret: &str) -> [u8; 32] {
    Sha256::digest(secret.as_bytes()).into()
}

fn relay_event(event: &str, client: Option<u64>) -> Message {
    let text = match client {
        Some(client) => format!(r#"{{"relay":"{event}","client":{client}}}"#),
        None => format!(r#"{{"relay":"{event}"}}"#),
    };
    Message::text(text)
}

fn send(outbox: &Outbox, message: Message) -> bool {
    outbox.try_send(message).is_ok()
}

async fn handle_socket(
    relay: Arc<Relay>,
    socket: WebSocketStream<TokioAdapter<TcpStream>>,
) -> Result<()> {
    let (mut sink, mut stream) = socket.split();
    let hello = match tokio::time::timeout(Duration::from_secs(15), stream.next()).await {
        Ok(Some(Ok(Message::Text(text)))) => {
            serde_json::from_str::<Hello>(&text).context("invalid hello")?
        }
        _ => bail!("expected a hello message"),
    };
    if hello.device.len() < 16 || hello.device.len() > 128 || hello.secret.len() < 16 {
        sink.send(relay_event("unauthorized", None)).await?;
        bail!("rejected malformed credentials");
    }
    let secret_hash = hash_secret(&hello.secret);
    let id = relay.next_peer.fetch_add(1, Ordering::Relaxed);
    let (outbox, mut inbox) = mpsc::channel::<Message>(OUTBOX_CAPACITY);

    // The relay state holds the only sender, so dropping a peer from it ends its writer.
    let registered = register(&relay, &hello, id, secret_hash, outbox);
    if let Err(error) = registered {
        sink.send(relay_event("unauthorized", None)).await?;
        if let Err(close_error) = sink.close(None).await {
            log::debug!("closing a rejected connection failed: {close_error}");
        }
        return Err(error);
    }

    let writer = async {
        let mut ping = tokio::time::interval(PING_INTERVAL);
        ping.tick().await;
        loop {
            tokio::select! {
                message = inbox.recv() => {
                    let Some(message) = message else { break };
                    let closing = matches!(message, Message::Close(_));
                    sink.send(message).await?;
                    if closing {
                        break;
                    }
                }
                _ = ping.tick() => sink.send(Message::Ping(Vec::new().into())).await?,
            }
        }
        anyhow::Ok(())
    };
    let reader = async {
        loop {
            let message = match tokio::time::timeout(IDLE_TIMEOUT, stream.next()).await {
                Ok(Some(message)) => message?,
                Ok(None) => break,
                Err(_) => bail!("connection idle"),
            };
            let Message::Text(text) = message else {
                if matches!(message, Message::Close(_)) {
                    break;
                }
                continue;
            };
            match hello.role {
                PeerRole::Client => forward_from_client(&relay, &hello.device, id, &text)?,
                PeerRole::Host => forward_from_host(&relay, &hello.device, id, &text)?,
            }
        }
        anyhow::Ok(())
    };
    let result = tokio::select! {
        result = writer => result,
        result = reader => result,
    };
    unregister(&relay, &hello.device, hello.role, id);
    result
}

fn register(
    relay: &Relay,
    hello: &Hello,
    id: u64,
    secret_hash: [u8; 32],
    outbox: Outbox,
) -> Result<()> {
    let mut devices = relay
        .devices
        .lock()
        .map_err(|_| anyhow!("relay state poisoned"))?;
    if !devices.contains_key(&hello.device) && devices.len() >= MAX_DEVICES {
        bail!("too many devices");
    }
    let device = devices.entry(hello.device.clone()).or_default();
    match hello.role {
        PeerRole::Host => {
            if device.host.is_some() && device.secret_hash != Some(secret_hash) {
                bail!("device is in use by another host");
            }
            if let Some(previous) = device.host.take() {
                send(&previous.outbox, Message::Close(None));
            }
            device.secret_hash = Some(secret_hash);
            let mut joined = Vec::new();
            device.clients.retain(|client_id, (client, client_hash)| {
                if *client_hash == secret_hash {
                    joined.push(*client_id);
                    send(client, relay_event("hostOnline", None))
                } else {
                    send(client, relay_event("unauthorized", None));
                    false
                }
            });
            send(&outbox, relay_event("ready", None));
            for client in joined {
                send(&outbox, relay_event("clientJoined", Some(client)));
            }
            device.host = Some(Peer { id, outbox });
        }
        PeerRole::Client => {
            if device.clients.len() >= MAX_CLIENTS_PER_DEVICE {
                bail!("too many clients for this device");
            }
            match &device.host {
                Some(host) => {
                    if device.secret_hash != Some(secret_hash) {
                        bail!("wrong pairing secret");
                    }
                    send(&outbox, relay_event("hostOnline", None));
                    send(&host.outbox, relay_event("clientJoined", Some(id)));
                }
                None => {
                    send(&outbox, relay_event("hostOffline", None));
                }
            }
            device.clients.insert(id, (outbox, secret_hash));
        }
    }
    Ok(())
}

fn unregister(relay: &Relay, device_id: &str, role: PeerRole, id: u64) {
    let Ok(mut devices) = relay.devices.lock() else {
        return;
    };
    let Some(device) = devices.get_mut(device_id) else {
        return;
    };
    match role {
        PeerRole::Host => {
            if device.host.as_ref().is_some_and(|host| host.id == id) {
                device.host = None;
                for (client, _) in device.clients.values() {
                    send(client, relay_event("hostOffline", None));
                }
            }
        }
        PeerRole::Client => {
            if device.clients.remove(&id).is_some()
                && let Some(host) = &device.host
            {
                send(&host.outbox, relay_event("clientLeft", Some(id)));
            }
        }
    }
    if device.host.is_none() && device.clients.is_empty() {
        devices.remove(device_id);
    }
}

fn forward_from_client(relay: &Relay, device_id: &str, id: u64, text: &str) -> Result<()> {
    let message: &RawValue = serde_json::from_str(text).context("client sent invalid JSON")?;
    let devices = relay
        .devices
        .lock()
        .map_err(|_| anyhow!("relay state poisoned"))?;
    let Some(device) = devices.get(device_id) else {
        return Ok(());
    };
    let authorized = device
        .clients
        .get(&id)
        .is_some_and(|(_, hash)| Some(*hash) == device.secret_hash);
    if let Some(host) = device.host.as_ref().filter(|_| authorized) {
        let frame = format!(r#"{{"from":{id},"msg":{}}}"#, message.get());
        if !send(&host.outbox, Message::text(frame)) {
            log::warn!("host outbox for a device is full; dropping a client message");
        }
    }
    Ok(())
}

fn forward_from_host(relay: &Arc<Relay>, device_id: &str, id: u64, text: &str) -> Result<()> {
    let frame: HostFrame = serde_json::from_str(text).context("host sent an invalid frame")?;
    let mut devices = relay
        .devices
        .lock()
        .map_err(|_| anyhow!("relay state poisoned"))?;
    let Some(device) = devices.get_mut(device_id) else {
        return Ok(());
    };
    let Some(host) = device.host.as_ref().filter(|host| host.id == id) else {
        return Ok(());
    };
    if let Some(request) = frame.push {
        let vapid = relay.vapid.clone();
        let host = host.outbox.clone();
        tokio::spawn(async move {
            match push::send(&vapid, &request).await {
                // The browser dropped this subscription, so the host should forget it.
                Ok(404 | 410) => {
                    let event = serde_json::json!({
                        "relay": "pushGone",
                        "endpoint": request.subscription.endpoint,
                    });
                    send(&host, Message::text(event.to_string()));
                }
                Ok(_) => {}
                Err(error) => log::warn!("web push failed: {error:#}"),
            }
        });
    }
    let Some(message) = frame.msg else {
        return Ok(());
    };
    let message = Message::text(message.get().to_string());
    let mut overflowed = Vec::new();
    for (client_id, (client, _)) in &device.clients {
        if frame.to.is_none_or(|to| to == *client_id) && !send(client, message.clone()) {
            overflowed.push(*client_id);
        }
    }
    for client_id in overflowed {
        // Dropping the sender closes the connection; the client reconnects and gets a fresh snapshot.
        device.clients.remove(&client_id);
        if let Some(host) = &device.host {
            send(&host.outbox, relay_event("clientLeft", Some(client_id)));
        }
    }
    Ok(())
}
