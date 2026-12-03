//! SSH tunnels for database connections, on the same russh stack as the SSH
//! screen. One tunnel per (SSH host, database host, port) is shared by every
//! client of that connection and lives as long as the workspace keeps it.

use crate::ssh::conn::{self, Event, Session, Target};
use eframe::egui;
use std::{collections::HashMap, sync::Arc};
use tokio::{net::TcpListener, sync::mpsc, task::JoinHandle};

pub struct Tunnel {
    pub port: u16,
    pub session: Arc<Session>,
    accept: JoinHandle<()>,
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        self.accept.abort();
    }
}

pub type Registry = Arc<tokio::sync::Mutex<HashMap<String, Arc<Tunnel>>>>;

pub fn key(ssh_host: u64, host: &str, port: u16) -> String {
    format!("{ssh_host}|{}|{port}", host.to_lowercase())
}

/// Returns a live tunnel from the registry or opens a new one.
pub async fn get_or_open(
    registry: &Registry,
    key: String,
    target: Target,
    remote_host: String,
    remote_port: u16,
    events: mpsc::UnboundedSender<Event>,
    ctx: egui::Context,
) -> Result<Arc<Tunnel>, String> {
    let mut map = registry.lock().await;
    if let Some(tunnel) = map.get(&key) {
        if tunnel.session.is_closed() {
            map.remove(&key);
        } else {
            return Ok(tunnel.clone());
        }
    }
    let session = Arc::new(conn::connect(&target, &events, &ctx).await?);
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .map_err(|e| format!("Không mở được cổng tunnel: {e}"))?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let accepting = session.clone();
    let accept = tokio::spawn(async move {
        loop {
            let Ok((mut socket, peer)) = listener.accept().await else {
                break;
            };
            let session = accepting.clone();
            let host = remote_host.clone();
            tokio::spawn(async move {
                let _ = socket.set_nodelay(true);
                let channel = match session
                    .channel_open_direct_tcpip(host, remote_port as u32, peer.ip().to_string(), peer.port() as u32)
                    .await
                {
                    Ok(channel) => channel,
                    Err(_) => return,
                };
                let mut stream = channel.into_stream();
                let _ = tokio::io::copy_bidirectional(&mut socket, &mut stream).await;
            });
        }
    });
    let tunnel = Arc::new(Tunnel { port, session, accept });
    map.insert(key, tunnel.clone());
    Ok(tunnel)
}
