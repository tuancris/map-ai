//! Runs what the user approved: one SSH command or one SQL script, with the
//! secrets from Map AI's vaults. Never answers interactive questions (new
//! host keys, one-time codes): those need the SSH screen.

use crate::{
    db::{
        driver::{Client, Endpoint, Family, Outcome},
        model::{Connection, Connections},
        tunnel,
    },
    ssh::{
        conn::{self, Event, Target},
        hosts::{Host, Hosts},
        vault::Vault,
    },
};
use eframe::egui;
use russh::{ChannelMsg, Disconnect};
use std::{
    collections::HashMap,
    fmt::Write as _,
    io::Write as _,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

/// Output kept per stream; agents read more than enough in this.
const OUTPUT_LIMIT: usize = 64 * 1024;
const ROW_LIMIT: usize = 200;
const CELL_LIMIT: usize = 400;
const RESULT_LIMIT: usize = 60 * 1024;
const CLIENT_IDLE: Duration = Duration::from_secs(5 * 60);
/// Output the phone's SSH screen keeps per command.
const PHONE_OUTPUT: usize = 512 * 1024;
/// Rows the phone's database screen shows per result.
pub const PHONE_ROWS: usize = 500;
/// Printed after a phone command with its exit code and folder.
const CWD_MARK: &[u8] = b"\x1eMAPAI-CWD:";

/// (connection, database, read-only, for the phone) → client kept warm
/// between queries. Agents and the phone never share a session.
type ClientKey = (u64, String, bool, bool);
type Clients = HashMap<ClientKey, (Arc<Client>, Instant)>;

/// What a command typed on the phone printed.
pub struct ShellOutput {
    /// stdout and stderr in the order they arrived.
    pub output: String,
    pub status: Option<String>,
    /// Folder the shell ended in; the next command starts there.
    pub cwd: Option<String>,
    pub cut: bool,
    /// Why it ended early (stopped by the user, too slow).
    pub stopped: Option<String>,
}

pub struct Runner {
    root: PathBuf,
    ctx: egui::Context,
    tunnels: tunnel::Registry,
    clients: Mutex<Clients>,
    log: Mutex<()>,
}

pub struct HostRef {
    host: Host,
}

impl HostRef {
    pub fn describe(&self) -> String {
        format!("{} · {}", self.host.title(), self.host.target())
    }
}

pub struct DbTarget {
    connection: Connection,
    database: String,
    pub family: Family,
}

impl DbTarget {
    pub fn describe(&self) -> String {
        let mut text = self.connection.title();
        if !self.database.is_empty() && self.family != Family::Sqlite {
            text.push_str(" · ");
            text.push_str(&self.database);
        }
        text.push_str(&format!(" ({})", self.connection.engine.label()));
        text
    }
}

fn disconnected_events() -> mpsc::UnboundedSender<Event> {
    let (events, mut receiver) = mpsc::unbounded_channel();
    conn::runtime().spawn(async move {
        while let Some(event) = receiver.recv().await {
            match event {
                // Trusting a new key and typing codes are the user's job in the SSH screen.
                Event::HostKey(question) => {
                    let _ = question.reply.send(false);
                }
                Event::Secret(question) => {
                    let _ = question.reply.send(None);
                }
                _ => {}
            }
        }
    });
    events
}

fn name_matches(query: &str, fields: &[&str]) -> bool {
    fields.iter().any(|field| !field.trim().is_empty() && field.trim().eq_ignore_ascii_case(query))
}

impl Runner {
    pub fn new(root: &Path, ctx: &egui::Context) -> Self {
        Self {
            root: root.to_path_buf(),
            ctx: ctx.clone(),
            tunnels: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
            clients: Mutex::default(),
            log: Mutex::default(),
        }
    }

    /// Saved SSH servers, for the phone.
    pub fn hosts(&self) -> Vec<Host> {
        Hosts::load(&self.root).hosts
    }

    /// Saved database connections, for the phone.
    pub fn connections(&self) -> Vec<Connection> {
        Connections::load(&self.root).list
    }

    pub fn list_hosts(&self) -> String {
        let hosts = Hosts::load(&self.root);
        if hosts.hosts.is_empty() {
            return "Chưa có máy chủ SSH nào được lưu trong Map AI.".into();
        }
        let mut out = String::from("Máy chủ SSH đã lưu (dùng `host` = tên):\n");
        for host in &hosts.hosts {
            let _ = write!(out, "- {} — {}", host.title(), host.target());
            if !host.group.trim().is_empty() {
                let _ = write!(out, " [nhóm {}]", host.group.trim());
            }
            out.push('\n');
        }
        out
    }

    pub fn find_host(&self, query: &str) -> Result<HostRef, String> {
        let hosts = Hosts::load(&self.root);
        let found: Vec<&Host> = hosts
            .hosts
            .iter()
            .filter(|host| {
                host.id.to_string() == query
                    || name_matches(query, &[host.title(), &host.label, &host.address, &host.target()])
            })
            .collect();
        match found.as_slice() {
            [host] => Ok(HostRef { host: (*host).clone() }),
            [] => Err(format!("Không có máy chủ SSH tên “{query}”.\n{}", self.list_hosts())),
            _ => Err(format!("Có nhiều máy chủ khớp “{query}”. Dùng đúng tên trong danh sách.\n{}", self.list_hosts())),
        }
    }

    pub fn list_connections(&self) -> String {
        let connections = Connections::load(&self.root);
        if connections.list.is_empty() {
            return "Chưa có kết nối cơ sở dữ liệu nào được lưu trong Map AI.".into();
        }
        let mut out = String::from("Kết nối CSDL đã lưu (dùng `connection` = tên):\n");
        for c in &connections.list {
            let _ = write!(out, "- {} — {}", c.title(), c.subtitle());
            let database = c.initial_database();
            if !database.is_empty() && c.family() != Family::Sqlite {
                let _ = write!(out, ", database mặc định `{database}`");
            }
            if c.read_only {
                out.push_str(", chỉ đọc");
            }
            if c.ssh_host.is_some() {
                out.push_str(", qua SSH");
            }
            out.push('\n');
        }
        out
    }

    pub fn find_connection(&self, query: &str, database: &str) -> Result<DbTarget, String> {
        let connections = Connections::load(&self.root);
        let found: Vec<&Connection> = connections
            .list
            .iter()
            .filter(|c| c.id.to_string() == query || name_matches(query, &[&c.title(), &c.name, &c.host]))
            .collect();
        let connection = match found.as_slice() {
            [c] => (*c).clone(),
            [] => return Err(format!("Không có kết nối CSDL tên “{query}”.\n{}", self.list_connections())),
            _ => {
                return Err(format!(
                    "Có nhiều kết nối khớp “{query}”. Dùng đúng tên trong danh sách.\n{}",
                    self.list_connections()
                ))
            }
        };
        let database = if database.is_empty() { connection.initial_database() } else { database.to_owned() };
        Ok(DbTarget { family: connection.family(), connection, database })
    }

    fn ssh_target(&self, host_id: u64) -> Result<Target, String> {
        let hosts = Hosts::load(&self.root);
        let host = hosts.get(host_id).cloned().ok_or("Máy chủ SSH đã bị xoá.")?;
        let secret = Vault::open(&self.root).get(host_id)?.unwrap_or_default();
        Ok(Target {
            address: host.address,
            port: host.port,
            user: host.user,
            auth: host.auth,
            secret,
            known: hosts.known,
            cols: 80,
            rows: 24,
        })
    }

    pub fn ssh_exec(&self, host: &HostRef, command: &str, sudo: bool, timeout: Duration) -> Result<String, String> {
        let target = self.ssh_target(host.host.id)?;
        let password = &target.secret.password;
        let use_password = sudo && target.user != "root" && !password.is_empty() && !password.contains(['\r', '\n']);
        let prompt = if use_password {
            let mut nonce = [0; 16];
            getrandom::getrandom(&mut nonce).map_err(|error| error.to_string())?;
            Some(format!("[Map AI sudo {:032x}]", u128::from_ne_bytes(nonce)))
        } else {
            None
        };
        let command = if sudo {
            sudo_command(command, prompt.as_deref())
        } else {
            command.to_owned()
        };
        let events = disconnected_events();
        let ctx = self.ctx.clone();
        conn::runtime().block_on(async move {
            let session = conn::connect(&target, &events, &ctx).await.map_err(|error| {
                format!("{error}\nNếu máy chủ mới hoặc cần mã xác thực, hãy mở nó một lần trong màn hình SSH của Map AI.")
            })?;
            let run = async {
                let mut channel = session.channel_open_session().await.map_err(|e| conn::describe(&e))?;
                channel.exec(true, command).await.map_err(|e| conn::describe(&e))?;
                if prompt.is_none() {
                    channel.eof().await.map_err(|e| conn::describe(&e))?;
                }
                let mut pending_prompt = prompt.as_deref().map(str::as_bytes);
                let mut waiting_for_ready = prompt.is_some();
                let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
                let mut status = None;
                while let Some(message) = channel.wait().await {
                    match message {
                        ChannelMsg::Data { data } => {
                            if let Some(ready) = data.iter().position(|&byte| waiting_for_ready && byte == 0) {
                                waiting_for_ready = false;
                                if pending_prompt.take().is_some() {
                                    channel.eof().await.map_err(|e| conn::describe(&e))?;
                                }
                                keep(&mut stdout, &data[..ready]);
                                keep(&mut stdout, &data[ready + 1..]);
                            } else {
                                keep(&mut stdout, &data);
                            }
                        }
                        ChannelMsg::ExtendedData { data, .. } => {
                            let start = stderr.len();
                            keep(&mut stderr, &data);
                            if let Some(marker) = pending_prompt {
                                let scan = start.saturating_sub(marker.len() - 1);
                                if let Some(offset) = stderr[scan..].windows(marker.len()).position(|bytes| bytes == marker) {
                                    stderr.drain(scan + offset..scan + offset + marker.len());
                                    pending_prompt = None;
                                    let mut line = Zeroizing::new(target.secret.password.as_bytes().to_vec());
                                    line.push(b'\n');
                                    channel.data(line.as_slice()).await.map_err(|e| conn::describe(&e))?;
                                    channel.eof().await.map_err(|e| conn::describe(&e))?;
                                }
                            }
                        }
                        ChannelMsg::ExitStatus { exit_status } => status = Some(exit_status.to_string()),
                        ChannelMsg::ExitSignal { signal_name, .. } => status = Some(format!("tín hiệu {signal_name:?}")),
                        _ => {}
                    }
                }
                Ok::<_, String>((stdout, stderr, status))
            };
            let outcome = tokio::time::timeout(timeout, run).await;
            let _ = session.disconnect(Disconnect::ByApplication, "", "en").await;
            let (stdout, stderr, status) = outcome
                .map_err(|_| format!("Lệnh chạy quá {} giây nên đã bị ngắt.", timeout.as_secs()))??;
            let mut out = format!("Mã thoát: {}\n", status.as_deref().unwrap_or("không rõ"));
            section(&mut out, "stdout", &stdout);
            section(&mut out, "stderr", &stderr);
            if status.as_deref() == Some("0") {
                Ok(out)
            } else {
                Err(out)
            }
        })
    }

    /// Runs a command typed on the phone in folder `cwd` (empty: home).
    /// The shell reports its exit code and final folder after the output,
    /// so `cd` carries over to the next command like in a terminal.
    pub fn phone_shell(
        &self,
        host_id: u64,
        command: &str,
        cwd: &str,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<ShellOutput, String> {
        let target = self.ssh_target(host_id)?;
        let script = shell_script(command, cwd);
        let events = disconnected_events();
        let ctx = self.ctx.clone();
        conn::runtime().block_on(async move {
            let session = conn::connect(&target, &events, &ctx).await.map_err(|error| {
                format!("{error}\nNếu máy chủ mới hoặc cần mã xác thực, hãy mở nó một lần trong màn hình SSH trên máy tính.")
            })?;
            let mut output = Vec::new();
            let mut tail = Vec::new();
            let mut status = None;
            let mut cut = false;
            let stopped = {
                let run = async {
                    let mut channel = session.channel_open_session().await.map_err(|e| conn::describe(&e))?;
                    channel.exec(true, script.as_str()).await.map_err(|e| conn::describe(&e))?;
                    // Nothing can be typed into it: commands reading stdin end instead of hanging.
                    let _ = channel.eof().await;
                    while let Some(message) = channel.wait().await {
                        let data = match &message {
                            ChannelMsg::Data { data } => {
                                tail.extend_from_slice(data);
                                let extra = tail.len().saturating_sub(4096);
                                tail.drain(..extra);
                                &data[..]
                            }
                            ChannelMsg::ExtendedData { data, .. } => &data[..],
                            ChannelMsg::ExitStatus { exit_status } => {
                                status = Some(exit_status.to_string());
                                continue;
                            }
                            ChannelMsg::ExitSignal { signal_name, .. } => {
                                status = Some(format!("tín hiệu {signal_name:?}"));
                                continue;
                            }
                            _ => continue,
                        };
                        let room = PHONE_OUTPUT.saturating_sub(output.len());
                        cut |= data.len() > room;
                        output.extend_from_slice(&data[..data.len().min(room)]);
                    }
                    Ok::<_, String>(())
                };
                tokio::select! {
                    done = run => { done?; None }
                    _ = cancel.cancelled() => Some("Đã dừng lệnh.".to_owned()),
                    _ = tokio::time::sleep(timeout) => Some(format!("Lệnh chạy quá {} giây nên đã bị dừng.", timeout.as_secs())),
                }
            };
            let _ = session.disconnect(Disconnect::ByApplication, "", "en").await;
            let mark = take_mark(&mut output).or_else(|| take_mark(&mut tail));
            let (status, cwd) = match mark {
                Some((code, folder)) => (Some(code), Some(folder)),
                None => (status, None),
            };
            let output = String::from_utf8_lossy(&output).replace("\r\n", "\n");
            Ok(ShellOutput { output, status, cwd, cut, stopped })
        })
    }

    /// Runs SQL typed on the phone and returns the rows themselves.
    pub fn phone_query(
        &self,
        connection: u64,
        database: &str,
        sql: &str,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<Outcome, String> {
        let connection = Connections::load(&self.root)
            .get(connection)
            .cloned()
            .ok_or("Kết nối CSDL này đã bị xoá trên máy tính.")?;
        let database = if database.trim().is_empty() { connection.initial_database() } else { database.trim().to_owned() };
        let target = DbTarget { family: connection.family(), connection, database };
        let read_only = target.connection.read_only;
        let key = (target.connection.id, target.database.clone(), read_only, true);
        let client = self.client(&target, read_only, &key)?;
        let result = conn::runtime().block_on(async {
            let outcome = tokio::select! {
                outcome = client.run(sql, PHONE_ROWS) => outcome,
                _ = cancel.cancelled() => {
                    let _ = client.canceller().cancel().await;
                    Err("Đã dừng câu lệnh.".to_owned())
                }
                _ = tokio::time::sleep(timeout) => {
                    let _ = client.canceller().cancel().await;
                    Err(format!("Câu lệnh chạy quá {} giây nên đã bị huỷ.", timeout.as_secs()))
                }
            };
            client.finish().await;
            outcome
        });
        if result.is_err() {
            self.clients.lock().unwrap_or_else(|p| p.into_inner()).remove(&key);
        }
        result
    }

    pub fn db_query(&self, target: &DbTarget, sql: &str, read_only: bool, timeout: Duration) -> Result<String, String> {
        let read_only = read_only || target.connection.read_only;
        let key = (target.connection.id, target.database.clone(), read_only, false);
        let client = self.client(target, read_only, &key)?;
        let wrap = read_only && target.family == Family::SqlServer;
        let result = conn::runtime().block_on(async {
            // SQL Server has no read-only session: roll back whatever ran.
            if wrap {
                client.run("BEGIN TRANSACTION", 0).await?;
            }
            let run = tokio::time::timeout(timeout, client.run(sql, ROW_LIMIT)).await;
            let outcome = match run {
                Ok(outcome) => outcome,
                Err(_) => {
                    let _ = client.canceller().cancel().await;
                    Err(format!("Câu lệnh chạy quá {} giây nên đã bị huỷ.", timeout.as_secs()))
                }
            };
            client.finish().await;
            if wrap {
                let _ = client.run("IF @@TRANCOUNT > 0 ROLLBACK", 0).await;
            }
            outcome
        });
        match result {
            Ok(outcome) => Ok(format_outcome(&outcome)),
            Err(error) => {
                // A failed client may be broken (lost connection); open a fresh one next time.
                self.clients.lock().unwrap_or_else(|p| p.into_inner()).remove(&key);
                Err(error)
            }
        }
    }

    fn client(&self, target: &DbTarget, read_only: bool, key: &ClientKey) -> Result<Arc<Client>, String> {
        {
            let mut clients = self.clients.lock().unwrap_or_else(|p| p.into_inner());
            clients.retain(|_, (_, used)| used.elapsed() < CLIENT_IDLE);
            if let Some((client, used)) = clients.get_mut(key) {
                *used = Instant::now();
                return Ok(Arc::clone(client));
            }
        }
        let connection = &target.connection;
        let vault = Vault::open_named(&self.root, "db_vault.json");
        let password = if vault.has(connection.id) {
            let mut vault = vault;
            vault.get(connection.id)?.map(|s| s.password.clone()).unwrap_or_default()
        } else {
            String::new()
        };
        let mut endpoint = Endpoint {
            family: connection.family(),
            host: connection.host.trim().to_owned(),
            port: if connection.port == 0 { connection.engine.default_port() } else { connection.port },
            user: connection.user.trim().to_owned(),
            password: Zeroizing::new(password),
            database: target.database.clone(),
            ssl: connection.ssl,
            connect_timeout: Duration::from_secs(connection.timeout_secs.max(3) as u64),
            init_sql: connection.init_sql.clone(),
            read_only,
            application_name: if key.3 { "Map AI mobile" } else { "Map AI agent" }.into(),
        };
        let ssh = match connection.ssh_host {
            Some(host) if connection.family() != Family::Sqlite => Some((host, self.ssh_target(host)?)),
            _ => None,
        };
        let client = conn::runtime().block_on(async {
            if let Some((host, ssh)) = ssh {
                let key = tunnel::key(host, &endpoint.host, endpoint.port);
                let tunnel = tunnel::get_or_open(
                    &self.tunnels,
                    key,
                    ssh,
                    endpoint.host.clone(),
                    endpoint.port,
                    disconnected_events(),
                    self.ctx.clone(),
                )
                .await?;
                endpoint.host = "127.0.0.1".into();
                endpoint.port = tunnel.port;
            }
            Client::connect(&endpoint).await
        })?;
        let client = Arc::new(client);
        self.clients
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(key.clone(), (Arc::clone(&client), Instant::now()));
        Ok(client)
    }

    /// One line per tool call in `agent_tools.log` (time, chat, target, command, decision).
    pub fn log(&self, chat: u64, tool: &str, target: &str, command: &str, decision: &str) {
        let _guard = self.log.lock().unwrap_or_else(|p| p.into_inner());
        let path = self.root.join("agent_tools.log");
        let line = serde_json::json!({
            "time": crate::db::now(),
            "chat": chat,
            "tool": tool,
            "target": target,
            "command": command,
            "decision": decision,
        });
        let new = !path.exists();
        if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
            let _ = writeln!(file, "{line}");
            if new {
                let _ = crate::provider::private(&path, 0o600);
            }
        }
    }
}

fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// Elevate the whole script so redirects, pipelines and builtins run as root too.
fn sudo_command(command: &str, prompt: Option<&str>) -> String {
    // With NOPASSWD, sudo never prompts. Signal readiness and wait for EOF
    // before running user code so its output cannot be mistaken for the prompt.
    let ready = if prompt.is_some() { "printf '\\000'\ncat >/dev/null\n" } else { "" };
    let script = shell_quote(&format!("{ready}exec </dev/null\n{command}"));
    let options = prompt.map_or_else(|| "-n".to_owned(), |prompt| format!("-S -p {}", shell_quote(prompt)));
    format!("if [ \"$(id -u)\" = 0 ]; then exec /bin/sh -c {script}; else exec sudo {options} -- /bin/sh -c {script}; fi")
}

/// `command` run from `cwd`, followed by the exit code and final folder.
fn shell_script(command: &str, cwd: &str) -> String {
    let mut script = String::new();
    if !cwd.is_empty() {
        script.push_str(&format!("cd {} 2>/dev/null\n", shell_quote(cwd)));
    }
    script.push_str(command.trim_end());
    // `$?` is read before printf runs, so it is the command's exit code.
    script.push_str("\nprintf '\\036MAPAI-CWD:%s:%s\\036' \"$?\" \"$PWD\"\n");
    script
}

/// Removes the last exit-code/folder mark from `output`.
fn take_mark(output: &mut Vec<u8>) -> Option<(String, String)> {
    let start = output.windows(CWD_MARK.len()).rposition(|window| window == CWD_MARK)?;
    let body = start + CWD_MARK.len();
    let end = body + output[body..].iter().position(|&b| b == 0x1e)?;
    let text = String::from_utf8_lossy(&output[body..end]).into_owned();
    output.drain(start..=end);
    let (code, folder) = text.split_once(':')?;
    Some((code.to_owned(), folder.to_owned()))
}

fn keep(buffer: &mut Vec<u8>, data: &[u8]) {
    let room = (OUTPUT_LIMIT + 1).saturating_sub(buffer.len());
    buffer.extend_from_slice(&data[..data.len().min(room)]);
}

fn section(out: &mut String, name: &str, bytes: &[u8]) {
    if bytes.is_empty() {
        return;
    }
    let cut = bytes.len() > OUTPUT_LIMIT;
    let text = String::from_utf8_lossy(&bytes[..bytes.len().min(OUTPUT_LIMIT)]);
    let _ = write!(out, "--- {name} ---\n{}", text.trim_end());
    if cut {
        let _ = write!(out, "\n… (đã cắt, chỉ giữ {} KB đầu)", OUTPUT_LIMIT / 1024);
    }
    out.push('\n');
}

fn cell(value: &Option<String>) -> String {
    match value {
        None => "NULL".into(),
        Some(text) => {
            let text = text.replace(['\t', '\n', '\r'], " ");
            if text.chars().count() > CELL_LIMIT {
                let mut short: String = text.chars().take(CELL_LIMIT).collect();
                short.push('…');
                short
            } else {
                text
            }
        }
    }
}

/// Tab-separated rows the agent can read, capped in size.
fn format_outcome(outcome: &Outcome) -> String {
    let mut out = String::new();
    for set in &outcome.sets {
        if !set.columns.is_empty() {
            let header: Vec<&str> = set.columns.iter().map(|c| c.name.as_str()).collect();
            out.push_str(&header.join("\t"));
            out.push('\n');
            for (index, row) in set.rows.iter().enumerate() {
                if out.len() > RESULT_LIMIT {
                    let _ = writeln!(out, "… (đã cắt, hiện {index}/{} dòng)", set.rows.len());
                    break;
                }
                let cells: Vec<String> = row.iter().map(cell).collect();
                out.push_str(&cells.join("\t"));
                out.push('\n');
            }
            let _ = write!(out, "({} dòng", set.rows.len());
            if set.more {
                let _ = write!(out, ", còn thêm — chỉ trả {ROW_LIMIT} dòng đầu; thêm WHERE/LIMIT để thu hẹp");
            }
            out.push_str(")\n");
        } else if let Some(affected) = set.affected {
            let _ = writeln!(out, "{}: {affected} dòng bị ảnh hưởng", set.command);
        } else if !set.command.is_empty() {
            let _ = writeln!(out, "{}", set.command);
        }
    }
    for notice in &outcome.notices {
        let _ = writeln!(out, "Thông báo: {notice}");
    }
    if out.is_empty() {
        out.push_str("Đã chạy xong, không có kết quả trả về.\n");
    }
    let _ = write!(out, "Thời gian: {} ms", outcome.elapsed.as_millis());
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::driver::{Column, ResultSet};

    #[test]
    fn sudo_wraps_pipeline_and_redirection_in_one_shell() {
        let command = "printf '%s' \"it's ready\" | tee /tmp/deploy > /tmp/result";
        let script = "'exec </dev/null\nprintf '\\''%s'\\'' \"it'\\''s ready\" | tee /tmp/deploy > /tmp/result'";
        let prefix = format!("if [ \"$(id -u)\" = 0 ]; then exec /bin/sh -c {script};");
        assert_eq!(
            sudo_command(command, None),
            format!("{prefix} else exec sudo -n -- /bin/sh -c {script}; fi")
        );
        let script = format!("'printf '\\''\\000'\\''\ncat >/dev/null\n{}", &script[1..]);
        assert_eq!(
            sudo_command(command, Some("[sudo prompt]")),
            format!("if [ \"$(id -u)\" = 0 ]; then exec /bin/sh -c {script}; else exec sudo -S -p '[sudo prompt]' -- /bin/sh -c {script}; fi")
        );
    }

    #[test]
    fn phone_commands_report_code_and_folder() {
        let script = shell_script("cd /tmp && ls", "/home/it's me");
        assert_eq!(script, "cd '/home/it'\\''s me' 2>/dev/null\ncd /tmp && ls\nprintf '\\036MAPAI-CWD:%s:%s\\036' \"$?\" \"$PWD\"\n");
        assert!(!shell_script("pwd", "").starts_with("cd"));
        let mut output = b"a.txt\nb.txt\n\x1eMAPAI-CWD:2:/var/log\x1e".to_vec();
        assert_eq!(take_mark(&mut output), Some(("2".into(), "/var/log".into())));
        assert_eq!(output, b"a.txt\nb.txt\n");
        let mut plain = b"no mark".to_vec();
        assert_eq!(take_mark(&mut plain), None);
    }

    #[test]
    fn results_read_as_tab_separated_text() {
        let outcome = Outcome {
            sets: vec![
                ResultSet {
                    columns: vec![
                        Column { name: "id".into(), type_name: "int4".into(), numeric: true },
                        Column { name: "name".into(), type_name: "text".into(), numeric: false },
                    ],
                    rows: vec![vec![Some("1".into()), Some("An\tB".into())], vec![Some("2".into()), None]],
                    affected: None,
                    command: "SELECT 2".into(),
                    more: true,
                },
                ResultSet { affected: Some(3), command: "UPDATE".into(), ..Default::default() },
            ],
            notices: vec![],
            elapsed: Duration::from_millis(12),
        };
        let text = format_outcome(&outcome);
        assert!(text.starts_with("id\tname\n1\tAn B\n2\tNULL\n(2 dòng, còn thêm"));
        assert!(text.contains("UPDATE: 3 dòng bị ảnh hưởng"));
        assert!(text.ends_with("Thời gian: 12 ms"));
    }

    #[test]
    fn sqlite_query_runs_read_only_against_a_saved_connection() {
        let root = std::env::temp_dir().join(format!("mapai-tools-db-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("data.db");
        {
            let db = rusqlite::Connection::open(&file).unwrap();
            db.execute_batch("CREATE TABLE nv(id INTEGER, ten TEXT); INSERT INTO nv VALUES (1,'Lan'),(2,'Minh');").unwrap();
        }
        let mut connections = Connections::load(&root);
        connections.upsert(Connection {
            name: "Nhân sự".into(),
            engine: crate::db::model::Engine::Sqlite,
            database: file.to_string_lossy().into_owned(),
            ..Default::default()
        });
        connections.save().unwrap();
        let runner = Runner::new(&root, &egui::Context::default());
        assert!(runner.list_connections().contains("Nhân sự"));
        let target = runner.find_connection("nhân sự", "").unwrap();
        let text = runner.db_query(&target, "SELECT ten FROM nv ORDER BY id", true, Duration::from_secs(5)).unwrap();
        assert!(text.starts_with("ten\nLan\nMinh\n(2 dòng)"), "{text}");
        // The second layer: a read-only client refuses writes the guard missed.
        let error = runner.db_query(&target, "DELETE FROM nv", true, Duration::from_secs(5)).unwrap_err();
        assert!(!error.is_empty());
        let written = runner.db_query(&target, "DELETE FROM nv WHERE id = 2", false, Duration::from_secs(5)).unwrap();
        assert!(written.contains('1'), "{written}");
        assert!(runner.find_connection("khong-co", "").is_err());
        drop(runner);
        let _ = std::fs::remove_dir_all(root);
    }
}
