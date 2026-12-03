//! SSH connections on a small background runtime.
//!
//! The runtime (two worker threads) starts with the first connection, so Map AI
//! costs nothing extra until an SSH tab is opened. Each connection task owns
//! the russh session: it authenticates, opens a PTY shell, feeds the bytes it
//! receives straight into the shared terminal grid (parsing never blocks the
//! UI thread) and forwards keystrokes and resizes from the UI.

use super::{
    hosts::{Auth, KnownHost},
    term::{Listener, SharedTerm},
    vault::Secret,
};
use alacritty_terminal::vte::ansi::{Processor, StdSyncHandler};
use eframe::egui;
use russh::{
    client::{self, AuthResult, Handle, KeyboardInteractiveAuthResponse},
    keys::{decode_secret_key, HashAlg, PrivateKeyWithHashAlg, PublicKey, PublicKeyOrCertificate},
    ChannelMsg, Disconnect, MethodKind,
};
use std::{
    sync::{Arc, OnceLock},
    time::Duration,
};
use tokio::{
    runtime::Runtime,
    sync::{mpsc, oneshot},
};
use zeroize::Zeroizing;

pub fn runtime() -> &'static Runtime {
    static RUNTIME: OnceLock<Runtime> = OnceLock::new();
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("mapai-ssh")
            .enable_all()
            .build()
            .expect("SSH runtime")
    })
}

/// What a connection needs; secrets are moved in and wiped when dropped.
pub struct Target {
    pub address: String,
    pub port: u16,
    pub user: String,
    pub auth: Auth,
    pub secret: Secret,
    pub known: Vec<KnownHost>,
    pub cols: u16,
    pub rows: u16,
}

/// Keystrokes and window changes from the UI.
pub enum Command {
    Input(Vec<u8>),
    Resize { cols: u16, rows: u16, width: u32, height: u32 },
    Close,
}

pub struct HostKeyQuestion {
    pub address: String,
    pub port: u16,
    pub algorithm: String,
    pub fingerprint: String,
    /// The server presents a different key than the one trusted before.
    pub changed: bool,
    pub reply: oneshot::Sender<bool>,
}

pub struct SecretQuestion {
    /// Prompt shown to the user (`Password`, `Verification code:` …).
    pub prompt: String,
    pub echo: bool,
    /// Offer to save the answer as the host password / key passphrase.
    pub kind: SecretKind,
    pub reply: oneshot::Sender<Option<Zeroizing<String>>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SecretKind {
    Password,
    Passphrase,
    /// One-time codes and other keyboard-interactive prompts: never saved.
    Other,
}

pub type Session = Handle<Client>;

pub enum Event {
    Status(&'static str),
    HostKey(HostKeyQuestion),
    Secret(SecretQuestion),
    Trust(KnownHost),
    /// Shell is open; the handle lets SFTP open channels on the same connection.
    Ready(Arc<Session>),
    Failed(String),
    Closed,
}

pub struct Client {
    address: String,
    port: u16,
    known: Vec<KnownHost>,
    events: mpsc::UnboundedSender<Event>,
}

impl client::Handler for Client {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let public = match server_key {
            PublicKeyOrCertificate::PublicKey { key, .. } => key.clone(),
            PublicKeyOrCertificate::Certificate(certificate) => {
                PublicKey::new(certificate.public_key().clone(), "")
            }
        };
        let algorithm = public.algorithm().to_string();
        let fingerprint = public.fingerprint(HashAlg::Sha256).to_string();
        let mut changed = false;
        if let Some(known) = self.known.iter().find(|known| {
            known.address.eq_ignore_ascii_case(&self.address)
                && known.port == self.port
                && known.algorithm == algorithm
        }) {
            if known.fingerprint == fingerprint {
                return Ok(true);
            }
            changed = true;
        }
        if !changed {
            // Hosts the user already trusts in OpenSSH need no second prompt.
            match russh::keys::check_known_hosts(&self.address, self.port, &public) {
                Ok(true) => return Ok(true),
                Err(russh::keys::Error::KeyChanged { .. }) => changed = true,
                _ => {}
            }
        }
        let (reply, answer) = oneshot::channel();
        if self
            .events
            .send(Event::HostKey(HostKeyQuestion {
                address: self.address.clone(),
                port: self.port,
                algorithm: algorithm.clone(),
                fingerprint: fingerprint.clone(),
                changed,
                reply,
            }))
            .is_err()
        {
            return Ok(false);
        }
        let trusted = answer.await.unwrap_or(false);
        if trusted {
            let _ = self.events.send(Event::Trust(KnownHost {
                address: self.address.clone(),
                port: self.port,
                algorithm,
                fingerprint,
            }));
        }
        Ok(trusted)
    }
}

/// Starts a terminal connection. `term` keeps its scrollback across reconnects.
pub fn spawn_shell(
    target: Target,
    term: SharedTerm,
    ctx: egui::Context,
) -> (mpsc::UnboundedSender<Command>, mpsc::UnboundedReceiver<Event>) {
    let (commands, command_rx) = mpsc::unbounded_channel();
    let (event_tx, events) = mpsc::unbounded_channel();
    // The terminal answers queries (cursor position, colors) through this sender.
    Listener::attach(&term, commands.clone());
    let wake = ctx.clone();
    let notify = event_tx.clone();
    runtime().spawn(async move {
        let result = shell(target, term.clone(), ctx.clone(), command_rx, event_tx.clone()).await;
        let note = match result {
            Ok(()) => "\r\n\x1b[2m[Đã ngắt kết nối · nhấn Enter để kết nối lại]\x1b[0m\r\n".to_owned(),
            Err(message) => {
                let _ = notify.send(Event::Failed(message));
                String::new()
            }
        };
        if !note.is_empty() {
            let mut parser: Processor<StdSyncHandler> = Processor::new();
            let mut grid = term.lock();
            parser.advance(&mut *grid, note.as_bytes());
        }
        let _ = notify.send(Event::Closed);
        wake.request_repaint();
    });
    (commands, events)
}

async fn shell(
    target: Target,
    term: SharedTerm,
    ctx: egui::Context,
    mut commands: mpsc::UnboundedReceiver<Command>,
    events: mpsc::UnboundedSender<Event>,
) -> Result<(), String> {
    let wake = |ctx: &egui::Context| ctx.request_repaint();
    let session = connect(&target, &events, &ctx).await?;
    let _ = events.send(Event::Status("Đang mở phiên…"));
    wake(&ctx);
    let channel = session
        .channel_open_session()
        .await
        .map_err(|e| describe(&e))?;
    channel
        .request_pty(
            false,
            "xterm-256color",
            target.cols.max(2) as u32,
            target.rows.max(1) as u32,
            0,
            0,
            &[],
        )
        .await
        .map_err(|e| describe(&e))?;
    channel
        .request_shell(false)
        .await
        .map_err(|e| describe(&e))?;
    let session = Arc::new(session);
    let _ = events.send(Event::Ready(session.clone()));
    wake(&ctx);
    drop(target);

    let (mut reader, writer) = channel.split();
    let mut parser: Processor<StdSyncHandler> = Processor::new();
    loop {
        tokio::select! {
            command = commands.recv() => match command {
                Some(Command::Input(bytes)) => {
                    if writer.data_bytes(bytes).await.is_err() {
                        break;
                    }
                }
                Some(Command::Resize { cols, rows, width, height }) => {
                    let _ = writer.window_change(cols as u32, rows as u32, width, height).await;
                }
                Some(Command::Close) | None => {
                    let _ = writer.eof().await;
                    break;
                }
            },
            message = reader.wait() => match message {
                Some(ChannelMsg::Data { data }) | Some(ChannelMsg::ExtendedData { data, .. }) => {
                    {
                        let mut grid = term.lock();
                        parser.advance(&mut *grid, &data);
                    }
                    wake(&ctx);
                }
                Some(ChannelMsg::Eof) | Some(ChannelMsg::Close) | None => break,
                Some(_) => {}
            },
        }
    }
    let _ = session
        .disconnect(Disconnect::ByApplication, "", "en")
        .await;
    Ok(())
}

/// Opens the TCP connection, verifies the host key and authenticates.
pub async fn connect(
    target: &Target,
    events: &mpsc::UnboundedSender<Event>,
    ctx: &egui::Context,
) -> Result<Session, String> {
    let _ = events.send(Event::Status("Đang kết nối…"));
    ctx.request_repaint();
    let address = target.address.trim();
    let stream = tokio::time::timeout(
        Duration::from_secs(12),
        tokio::net::TcpStream::connect((address, target.port)),
    )
    .await
    .map_err(|_| format!("Hết thời gian chờ khi kết nối tới {address}:{}.", target.port))?
    .map_err(|e| network_error(&e, address, target.port))?;
    let _ = stream.set_nodelay(true);
    let config = Arc::new(client::Config {
        keepalive_interval: Some(Duration::from_secs(20)),
        keepalive_max: 4,
        inactivity_timeout: None,
        nodelay: true,
        ..Default::default()
    });
    let handler = Client {
        address: address.to_owned(),
        port: target.port,
        known: target.known.clone(),
        events: events.clone(),
    };
    let mut session = client::connect_stream(config, stream, handler)
        .await
        .map_err(|e| match e {
            russh::Error::UnknownKey => "Đã huỷ: khoá của máy chủ không được tin cậy.".to_owned(),
            other => describe(&other),
        })?;
    let _ = events.send(Event::Status("Đang xác thực…"));
    ctx.request_repaint();
    authenticate(&mut session, target, events, ctx).await?;
    Ok(session)
}

async fn ask(
    events: &mpsc::UnboundedSender<Event>,
    ctx: &egui::Context,
    prompt: String,
    echo: bool,
    kind: SecretKind,
) -> Option<Zeroizing<String>> {
    let (reply, answer) = oneshot::channel();
    events
        .send(Event::Secret(SecretQuestion {
            prompt,
            echo,
            kind,
            reply,
        }))
        .ok()?;
    ctx.request_repaint();
    answer.await.ok().flatten()
}

fn failure_allows(result: &AuthResult, method: MethodKind) -> bool {
    match result {
        AuthResult::Success => false,
        AuthResult::Failure {
            remaining_methods, ..
        } => remaining_methods.contains(&method),
    }
}

async fn authenticate(
    session: &mut Session,
    target: &Target,
    events: &mpsc::UnboundedSender<Event>,
    ctx: &egui::Context,
) -> Result<(), String> {
    let user = target.user.trim().to_owned();
    if user.is_empty() {
        return Err("Chưa nhập tên đăng nhập cho máy chủ này.".into());
    }
    let mut password: Option<Zeroizing<String>> = (!target.secret.password.is_empty())
        .then(|| Zeroizing::new(target.secret.password.clone()));

    match target.auth {
        Auth::Key => {
            if target.secret.key.trim().is_empty() {
                return Err("Chưa có khoá SSH cho máy chủ này. Mở Sửa để chọn tệp khoá.".into());
            }
            let mut passphrase = (!target.secret.passphrase.is_empty())
                .then(|| Zeroizing::new(target.secret.passphrase.clone()));
            let key = loop {
                match decode_secret_key(&target.secret.key, passphrase.as_deref().map(|s| s.as_str())) {
                    Ok(key) => break key,
                    Err(russh::keys::Error::KeyIsEncrypted) if passphrase.is_none() => {
                        passphrase = ask(
                            events,
                            ctx,
                            "Passphrase của khoá SSH".into(),
                            false,
                            SecretKind::Passphrase,
                        )
                        .await;
                        if passphrase.is_none() {
                            return Err("Đã huỷ nhập passphrase.".into());
                        }
                    }
                    Err(_) if passphrase.is_some() && target.secret.passphrase.is_empty() => {
                        return Err("Passphrase không đúng.".into());
                    }
                    Err(error) => return Err(format!("Không đọc được khoá SSH: {error}")),
                }
            };
            let hash = session
                .best_supported_rsa_hash()
                .await
                .map_err(|e| describe(&e))?
                .flatten();
            let result = session
                .authenticate_publickey(&user, PrivateKeyWithHashAlg::new(Arc::new(key), hash))
                .await
                .map_err(|e| describe(&e))?;
            if result.success() {
                return Ok(());
            }
            if password.is_none() || !failure_allows(&result, MethodKind::Password) {
                return Err("Máy chủ từ chối khoá SSH này.".into());
            }
        }
        Auth::Agent => {
            match agent_auth(session, &user).await {
                Ok(true) => return Ok(()),
                Ok(false) if password.is_none() => {
                    return Err("ssh-agent không có khoá nào được máy chủ chấp nhận.".into())
                }
                Err(message) if password.is_none() => return Err(message),
                _ => {}
            }
        }
        Auth::Password => {}
    }

    if password.is_none() {
        password = ask(
            events,
            ctx,
            format!("Mật khẩu của {user}@{}", target.address.trim()),
            false,
            SecretKind::Password,
        )
        .await;
        if password.is_none() {
            return Err("Đã huỷ đăng nhập.".into());
        }
    }
    let secret = password.expect("password present");
    let result = session
        .authenticate_password(&user, secret.as_str())
        .await
        .map_err(|e| describe(&e))?;
    if result.success() {
        return Ok(());
    }
    if failure_allows(&result, MethodKind::KeyboardInteractive) {
        return keyboard_interactive(session, &user, secret, events, ctx).await;
    }
    Err("Sai tên đăng nhập hoặc mật khẩu.".into())
}

/// Answers password prompts with the saved password; asks for anything else
/// (one-time codes) once per prompt.
async fn keyboard_interactive(
    session: &mut Session,
    user: &str,
    password: Zeroizing<String>,
    events: &mpsc::UnboundedSender<Event>,
    ctx: &egui::Context,
) -> Result<(), String> {
    let mut response = session
        .authenticate_keyboard_interactive_start(user, None)
        .await
        .map_err(|e| describe(&e))?;
    let mut used_password = false;
    for _ in 0..8 {
        match response {
            KeyboardInteractiveAuthResponse::Success => return Ok(()),
            KeyboardInteractiveAuthResponse::Failure { .. } => {
                return Err("Sai tên đăng nhập hoặc mật khẩu.".into())
            }
            KeyboardInteractiveAuthResponse::InfoRequest { prompts, .. } => {
                let mut answers = Vec::with_capacity(prompts.len());
                for prompt in prompts {
                    let asks_password = prompt.prompt.to_lowercase().contains("password");
                    if asks_password && !used_password {
                        used_password = true;
                        answers.push(password.to_string());
                    } else {
                        let answer = ask(
                            events,
                            ctx,
                            prompt.prompt.trim().to_owned(),
                            prompt.echo,
                            SecretKind::Other,
                        )
                        .await
                        .ok_or_else(|| "Đã huỷ đăng nhập.".to_owned())?;
                        answers.push(answer.to_string());
                    }
                }
                response = session
                    .authenticate_keyboard_interactive_respond(answers)
                    .await
                    .map_err(|e| describe(&e))?;
            }
        }
    }
    Err("Máy chủ yêu cầu quá nhiều bước xác thực.".into())
}

#[cfg(unix)]
async fn agent() -> Result<russh::keys::agent::client::AgentClient<Box<dyn russh::keys::agent::client::AgentStream + Send + Unpin>>, String> {
    russh::keys::agent::client::AgentClient::connect_env()
        .await
        .map(|agent| agent.dynamic())
        .map_err(|_| "Không tìm thấy ssh-agent đang chạy.".to_owned())
}

#[cfg(windows)]
async fn agent() -> Result<russh::keys::agent::client::AgentClient<Box<dyn russh::keys::agent::client::AgentStream + Send + Unpin>>, String> {
    use russh::keys::agent::client::AgentClient;
    if let Ok(agent) = AgentClient::connect_named_pipe(r"\\.\pipe\openssh-ssh-agent").await {
        return Ok(agent.dynamic());
    }
    AgentClient::connect_pageant()
        .await
        .map(|agent| agent.dynamic())
        .map_err(|_| "Không tìm thấy OpenSSH Agent hoặc Pageant đang chạy.".to_owned())
}

async fn agent_auth(session: &mut Session, user: &str) -> Result<bool, String> {
    let mut agent = agent().await?;
    let identities = agent
        .request_identities()
        .await
        .map_err(|e| format!("ssh-agent lỗi: {e}"))?;
    if identities.is_empty() {
        return Err("ssh-agent chưa nạp khoá nào (chạy ssh-add).".into());
    }
    let hash = session
        .best_supported_rsa_hash()
        .await
        .map_err(|e| describe(&e))?
        .flatten();
    for identity in identities {
        let key = identity.public_key().into_owned();
        match session
            .authenticate_publickey_with(user, key, hash, &mut agent)
            .await
        {
            Ok(result) if result.success() => return Ok(true),
            Ok(_) => {}
            Err(_) => {}
        }
    }
    Ok(false)
}

fn network_error(error: &std::io::Error, address: &str, port: u16) -> String {
    use std::io::ErrorKind;
    match error.kind() {
        ErrorKind::ConnectionRefused => {
            format!("{address}:{port} từ chối kết nối. Kiểm tra cổng SSH và tường lửa.")
        }
        ErrorKind::TimedOut => format!("Hết thời gian chờ khi kết nối tới {address}:{port}."),
        ErrorKind::HostUnreachable | ErrorKind::NetworkUnreachable => {
            format!("Không tới được {address}. Kiểm tra mạng hoặc VPN.")
        }
        _ if error.to_string().contains("lookup") || error.to_string().contains("resolve") => {
            format!("Không tìm thấy máy chủ “{address}”.")
        }
        _ => format!("Không kết nối được tới {address}:{port}: {error}"),
    }
}

pub fn describe(error: &russh::Error) -> String {
    match error {
        russh::Error::Disconnect | russh::Error::HUP => "Máy chủ đã đóng kết nối.".into(),
        russh::Error::KeepaliveTimeout | russh::Error::InactivityTimeout => {
            "Máy chủ không phản hồi.".into()
        }
        russh::Error::NoCommonAlgo { .. } => {
            "Máy chủ chỉ hỗ trợ thuật toán mã hoá cũ không an toàn.".into()
        }
        russh::Error::IO(io) => format!("Lỗi mạng: {io}"),
        other => format!("Lỗi SSH: {other}"),
    }
}
