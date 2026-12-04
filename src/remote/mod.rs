//! Control Map AI from the Android app.
//!
//! ```text
//! phone ──WebSocket (Tailscale)──► server.rs ──Inbound──► app.rs (UI thread)
//!       ◄──────────── Hub outboxes ◄──────── Outgoing ◄──┘
//! ```
//!
//! The UI thread stays the only owner of chats and runs. The server thread
//! only moves JSON between the socket and two channels, so the desktop and
//! the phone always see the same queue and the same turns.

mod app;
mod panel;
pub mod protocol;
mod server;

use serde::{Deserialize, Serialize};
use server::{Hub, Inbound, Server, Status};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{mpsc, Arc, Mutex},
};
use tokio_util::sync::CancellationToken;

const DEFAULT_PORT: u16 = 8765;

/// SSH commands and SQL the phones are running, by (phone, job).
type Jobs = Arc<Mutex<HashMap<(server::ClientId, u64), CancellationToken>>>;

#[derive(Clone, Deserialize, Serialize)]
#[serde(default)]
struct Config {
    enabled: bool,
    port: u16,
    token: String,
}

impl Default for Config {
    fn default() -> Self {
        Self { enabled: false, port: DEFAULT_PORT, token: new_token() }
    }
}

pub struct Remote {
    path: PathBuf,
    config: Config,
    hub: Arc<Hub>,
    inbound: mpsc::Receiver<Inbound>,
    sender: mpsc::Sender<Inbound>,
    wake: Arc<dyn Fn() + Send + Sync>,
    server: Option<Server>,
    /// Fingerprint of each chat as last sent, to push only real changes.
    sent: HashMap<u64, u64>,
    list_sent: u64,
    /// Revision of the agent questions phones last received.
    questions_sent: Option<u64>,
    computer: String,
    qr: Option<(String, eframe::egui::TextureHandle)>,
    /// Last settings error, shown in the panel.
    error: Option<String>,
    jobs: Jobs,
    pending_jobs: HashMap<(server::ClientId, u64), (std::time::Instant, protocol::Command)>,
}

impl Remote {
    pub fn new(root: &Path, wake: impl Fn() + Send + Sync + 'static) -> Self {
        let path = root.join("remote.json");
        let config: Config = fs::read(&path)
            .ok()
            .and_then(|data| serde_json::from_slice(&data).ok())
            .unwrap_or_default();
        let (sender, inbound) = mpsc::channel();
        let mut remote = Self {
            path,
            config,
            hub: Arc::default(),
            inbound,
            sender,
            wake: Arc::new(wake),
            server: None,
            sent: HashMap::new(),
            list_sent: 0,
            questions_sent: None,
            computer: std::env::var("COMPUTERNAME")
                .or_else(|_| std::env::var("HOSTNAME"))
                .unwrap_or_else(|_| "Map AI".into()),
            qr: None,
            error: None,
            jobs: Jobs::default(),
            pending_jobs: HashMap::new(),
        };
        if remote.config.enabled {
            remote.start();
        }
        remote
    }

    pub fn enabled(&self) -> bool {
        self.config.enabled
    }

    pub fn set_enabled(&mut self, enabled: bool) -> Result<(), String> {
        if enabled == self.config.enabled {
            return Ok(());
        }
        self.config.enabled = enabled;
        if enabled {
            self.start();
        } else {
            self.stop();
        }
        self.persist()
    }

    /// Issues a new pairing code. Phones paired with the old one disconnect.
    pub fn rotate_token(&mut self) -> Result<(), String> {
        self.config.token = new_token();
        self.qr = None;
        if self.config.enabled {
            self.stop();
            self.start();
        }
        self.persist()
    }

    pub fn status(&self) -> Option<Status> {
        let server = self.server.as_ref()?;
        Some(server.status.lock().unwrap_or_else(|p| p.into_inner()).clone())
    }

    pub fn connected(&self) -> usize {
        self.hub.len()
    }

    /// `mapai://pair?…` link encoded in the QR code, once the server listens.
    pub fn pairing_link(&self) -> Option<String> {
        let Some(Status::Listening(address)) = self.status() else {
            return None;
        };
        Some(format!(
            "mapai://pair?host={}&port={}&token={}&name={}",
            address.ip(),
            address.port(),
            self.config.token,
            percent(&self.computer),
        ))
    }

    fn start(&mut self) {
        self.server = Some(server::start(server::Settings {
            port: self.config.port,
            token: self.config.token.clone(),
            hub: Arc::clone(&self.hub),
            inbound: self.sender.clone(),
            wake: Arc::clone(&self.wake),
        }));
        crate::platform::keep_awake(true);
    }

    fn stop(&mut self) {
        self.server = None;
        self.pending_jobs.clear();
        for (_, job) in self.jobs.lock().unwrap_or_else(|p| p.into_inner()).drain() {
            job.cancel();
        }
        self.sent.clear();
        self.list_sent = 0;
        self.questions_sent = None;
        crate::platform::keep_awake(false);
    }

    fn persist(&self) -> Result<(), String> {
        let data = serde_json::to_vec_pretty(&self.config).expect("serializable config");
        fs::write(&self.path, data)
            .and_then(|()| crate::provider::private(&self.path, 0o600))
            .map_err(|e| format!("Không lưu được cài đặt điện thoại. {e}"))
    }
}

fn new_token() -> String {
    use base64::Engine;
    let mut bytes = [0u8; 24];
    getrandom::getrandom(&mut bytes).expect("system randomness");
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn percent(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_url_safe_and_unique() {
        let (a, b) = (new_token(), new_token());
        assert_eq!(a.len(), 32);
        assert_ne!(a, b);
        assert!(a.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_'));
        assert_eq!(percent("MÁY cris"), "M%C3%81Y%20cris");
    }
}
