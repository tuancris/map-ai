//! WebSocket listener for the phone. Runs on its own thread with a small
//! Tokio runtime and never touches app state: inbound commands go to the UI
//! thread through a channel, outbound messages come back through the [`Hub`].

use super::protocol::Command;
use futures_util::{SinkExt, StreamExt};
use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    process::Command as Process,
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc, Arc, Mutex,
    },
    thread,
    time::Duration,
};
use tokio::{net::TcpListener, sync::mpsc::UnboundedSender};
use tokio_tungstenite::tungstenite::{
    handshake::server::{ErrorResponse, Request, Response},
    http::StatusCode,
    protocol::WebSocketConfig,
    Message,
};
use tokio_util::sync::CancellationToken;

pub type ClientId = u64;

/// Sent as text, not a WebSocket ping, because Android's OkHttp answers
/// pings without telling the app. Must match `Connection.HEARTBEAT`.
const HEARTBEAT: &str = r#"{"type":"ping"}"#;
const HEARTBEAT_EVERY: Duration = Duration::from_secs(20);

/// What the UI thread receives from connected phones.
pub enum Inbound {
    Joined(ClientId),
    Command(ClientId, Command),
    Invalid(ClientId, String),
}

/// Connected phones and the chat each one is looking at.
#[derive(Default)]
pub struct Hub {
    clients: Mutex<HashMap<ClientId, Client>>,
    next: AtomicU64,
}

struct Client {
    outbox: UnboundedSender<String>,
    open: Option<u64>,
}

impl Hub {
    pub fn contains(&self, client: ClientId) -> bool {
        self.lock().contains_key(&client)
    }

    pub fn len(&self) -> usize {
        self.lock().len()
    }

    pub fn send(&self, client: ClientId, message: String) {
        if let Some(client) = self.lock().get(&client) {
            let _ = client.outbox.send(message);
        }
    }

    pub fn broadcast(&self, message: &str) {
        for client in self.lock().values() {
            let _ = client.outbox.send(message.to_owned());
        }
    }

    /// Sends to the phones that have `chat` open.
    pub fn to_viewers(&self, chat: u64, message: impl FnOnce() -> String) {
        let clients = self.lock();
        let mut viewers = clients.values().filter(|c| c.open == Some(chat)).peekable();
        if viewers.peek().is_none() {
            return;
        }
        let message = message();
        for client in viewers {
            let _ = client.outbox.send(message.clone());
        }
    }

    pub fn viewers(&self) -> Vec<u64> {
        let mut open: Vec<_> = self.lock().values().filter_map(|c| c.open).collect();
        open.sort_unstable();
        open.dedup();
        open
    }

    pub fn set_open(&self, client: ClientId, chat: Option<u64>) {
        if let Some(client) = self.lock().get_mut(&client) {
            client.open = chat;
        }
    }

    fn join(&self, outbox: UnboundedSender<String>) -> ClientId {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        self.lock().insert(id, Client { outbox, open: None });
        id
    }

    fn leave(&self, id: ClientId) {
        self.lock().remove(&id);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<ClientId, Client>> {
        self.clients.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[derive(Clone, PartialEq)]
pub enum Status {
    Starting,
    Listening(SocketAddr),
    Failed(String),
}

/// A running listener. Dropping it disconnects every phone.
pub struct Server {
    stop: CancellationToken,
    pub status: Arc<Mutex<Status>>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

pub struct Settings {
    pub port: u16,
    pub token: String,
    pub hub: Arc<Hub>,
    pub inbound: mpsc::Sender<Inbound>,
    pub wake: Arc<dyn Fn() + Send + Sync>,
}

pub fn start(settings: Settings) -> Server {
    let stop = CancellationToken::new();
    let status = Arc::new(Mutex::new(Status::Starting));
    let server = Server { stop: stop.clone(), status: Arc::clone(&status) };
    thread::Builder::new()
        .name("mapai-remote".into())
        .spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("remote runtime");
            runtime.block_on(listen(settings, stop, status));
        })
        .expect("remote thread");
    server
}

async fn listen(settings: Settings, stop: CancellationToken, status: Arc<Mutex<Status>>) {
    let settings = Arc::new(settings);
    let set = |value: Status| {
        *status.lock().unwrap_or_else(|p| p.into_inner()) = value;
        (settings.wake)();
    };
    loop {
        // Tailscale may still be starting with Windows: keep retrying.
        let listener = match bind_address(settings.port) {
            Ok(address) => TcpListener::bind(address)
                .await
                .map_err(|e| format!("Không mở được cổng {}. {e}", settings.port)),
            Err(error) => Err(error),
        };
        let listener = match listener {
            Ok(listener) => listener,
            Err(error) => {
                set(Status::Failed(error));
                tokio::select! {
                    _ = stop.cancelled() => return,
                    _ = tokio::time::sleep(Duration::from_secs(10)) => continue,
                }
            }
        };
        if let Ok(address) = listener.local_addr() {
            set(Status::Listening(address));
        }
        loop {
            let accepted = tokio::select! {
                _ = stop.cancelled() => return,
                accepted = listener.accept() => accepted,
            };
            match accepted {
                Ok((stream, _)) => {
                    let _ = stream.set_nodelay(true);
                    tokio::spawn(serve(stream, Arc::clone(&settings), stop.child_token()));
                }
                // The Tailscale address went away (logout, reconnect): bind again
                // after a pause instead of spinning on a dead listener.
                Err(error) => {
                    set(Status::Failed(format!("Mất kết nối Tailscale. {error}")));
                    tokio::select! {
                        _ = stop.cancelled() => return,
                        _ = tokio::time::sleep(Duration::from_secs(2)) => break,
                    }
                }
            }
        }
    }
}

async fn serve(stream: tokio::net::TcpStream, settings: Arc<Settings>, stop: CancellationToken) {
    // The handshake callback's error type is fixed by tungstenite.
    #[allow(clippy::result_large_err)]
    let authorize = |request: &Request, response: Response| -> Result<Response, ErrorResponse> {
        if request.uri().path() == "/v1" && presented_token(request).is_some_and(|t| same(t, &settings.token)) {
            Ok(response)
        } else {
            let mut denied = ErrorResponse::new(Some("unauthorized".into()));
            *denied.status_mut() = StatusCode::UNAUTHORIZED;
            Err(denied)
        }
    };
    // Room for a few phone photos in one message.
    let config = WebSocketConfig {
        max_message_size: Some(32 << 20),
        max_frame_size: Some(32 << 20),
        ..WebSocketConfig::default()
    };
    let handshake = tokio_tungstenite::accept_hdr_async_with_config(stream, authorize, Some(config));
    let Ok(Ok(socket)) = tokio::time::timeout(Duration::from_secs(10), handshake).await else {
        return;
    };
    let (mut sink, mut source) = socket.split();
    let (outbox, mut queued) = tokio::sync::mpsc::unbounded_channel();
    let id = settings.hub.join(outbox);
    let deliver = |inbound: Inbound| {
        let _ = settings.inbound.send(inbound);
        (settings.wake)();
    };
    deliver(Inbound::Joined(id));
    // Keeps the Tailscale relay and mobile NAT from dropping an idle socket,
    // and lets the phone notice a link that died without closing.
    let mut heartbeat = tokio::time::interval(HEARTBEAT_EVERY);
    loop {
        tokio::select! {
            _ = stop.cancelled() => {
                let _ = sink.send(Message::Close(None)).await;
                break;
            }
            message = queued.recv() => match message {
                Some(text) => if sink.send(Message::text(text)).await.is_err() { break },
                None => break,
            },
            _ = heartbeat.tick() => if sink.send(Message::text(HEARTBEAT)).await.is_err() { break },
            received = source.next() => match received {
                Some(Ok(Message::Text(text))) => match serde_json::from_str::<Command>(&text) {
                    Ok(command) => deliver(Inbound::Command(id, command)),
                    Err(error) => deliver(Inbound::Invalid(id, error.to_string())),
                },
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                Some(Ok(_)) => {}
            },
        }
    }
    settings.hub.leave(id);
    (settings.wake)();
}

fn presented_token(request: &Request) -> Option<&str> {
    let header = request
        .headers()
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "));
    header.or_else(|| {
        request
            .uri()
            .query()?
            .split('&')
            .find_map(|pair| pair.strip_prefix("token="))
    })
}

/// Constant-time comparison so the token cannot be guessed byte by byte.
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Listens only on the Tailscale address so the company LAN cannot reach
/// the agents. `MAPAI_REMOTE_BIND` overrides it for local testing.
fn bind_address(port: u16) -> Result<SocketAddr, String> {
    if let Ok(ip) = std::env::var("MAPAI_REMOTE_BIND") {
        let ip: IpAddr = ip.parse().map_err(|_| format!("MAPAI_REMOTE_BIND sai: {ip}"))?;
        return Ok(SocketAddr::new(ip, port));
    }
    tailscale_ip()
        .map(|ip| SocketAddr::new(ip, port))
        .ok_or_else(|| "Chưa thấy Tailscale. Mở Tailscale và đăng nhập trên máy này.".into())
}

pub fn tailscale_ip() -> Option<IpAddr> {
    let mut candidates = vec![std::path::PathBuf::from("tailscale")];
    #[cfg(windows)]
    candidates.push(r"C:\Program Files\Tailscale\tailscale.exe".into());
    #[cfg(target_os = "macos")]
    candidates.push("/Applications/Tailscale.app/Contents/MacOS/Tailscale".into());
    candidates.into_iter().find_map(|program| {
        let mut command = Process::new(program);
        command.args(["ip", "-4"]);
        let output = crate::platform::hidden(&mut command).output().ok()?;
        if !output.status.success() {
            return None;
        }
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .find_map(|line| line.trim().parse().ok())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_comes_from_header_or_query_and_compares_exactly() {
        let request = Request::builder()
            .uri("/v1?token=abc")
            .body(())
            .unwrap();
        assert_eq!(presented_token(&request), Some("abc"));
        let request = Request::builder()
            .uri("/v1")
            .header("Authorization", "Bearer xyz")
            .body(())
            .unwrap();
        assert_eq!(presented_token(&request), Some("xyz"));
        assert!(same("secret", "secret"));
        assert!(!same("secret", "secreT"));
        assert!(!same("secret", "secret2"));
    }
}
