//! Saved SSH servers and databases as tools for chat agents.
//!
//! ```text
//! agent CLI ──stdio MCP──► MapAI.exe --mcp-tools (proxy.rs)
//!                               │ one JSON line per call, 127.0.0.1 + chat token
//!                               ▼
//!                          Hub (this file, inside the running Map AI)
//!                               ├─ ask the user (desktop dialog / phone) ──► allow / deny
//!                               └─ exec.rs: SSH command / SQL with secrets from the vault
//! ```
//!
//! A turn started on the desktop runs its SSH commands and SQL right away:
//! the user is at the computer. A turn started from the phone asks for every
//! SSH command and every SQL statement, except SQL that `sql_guard` proves
//! read-only in a chat where the user turned on "tự chạy lệnh chỉ đọc".
//! Read-only SQL always runs on a read-only connection. The agent only ever
//! names a server; passwords never leave Map AI.

pub mod exec;
pub mod proxy;
pub mod sql_guard;
pub mod ui;

use eframe::egui;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::{mpsc, Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

/// Environment variable carrying `port:token` to the proxy.
pub const ENV: &str = "MAPAI_TOOLS";
/// Argument that turns MapAI.exe into the stdio MCP proxy.
pub const PROXY_ARG: &str = "--mcp-tools";
/// Name of the MCP server as agents see it (`mcp__mapai__ssh_exec`).
pub const SERVER_NAME: &str = "mapai";
/// A question nobody answers counts as "no".
const ANSWER_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// Agents wait at least this long for a tool (approval included).
pub const TOOL_TIMEOUT_SECS: u64 = 15 * 60;
const REQUEST_LIMIT: u64 = 1024 * 1024;

/// What a chat's agent needs to reach the hub. Part of the agent launch, so
/// warm processes of one chat are never reused by another.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Access {
    pub chat: u64,
    pub command: PathBuf,
    /// `port:token`; the token identifies the chat.
    pub secret: String,
}

impl Access {
    /// `mcpServers` entry for ACP `session/new` (Cursor, Antigravity).
    pub fn acp_server(&self) -> Value {
        json!({
            "name": SERVER_NAME,
            "command": self.command,
            "args": [PROXY_ARG],
            "env": [{"name": ENV, "value": self.secret}],
        })
    }

    /// `-c` overrides for `codex app-server`.
    pub fn codex_args(&self) -> Vec<String> {
        let base = format!("mcp_servers.{SERVER_NAME}");
        let command = toml_string(&self.command.to_string_lossy());
        vec![
            "-c".into(),
            format!("{base}.command={command}"),
            "-c".into(),
            format!("{base}.args=[{}]", toml_string(PROXY_ARG)),
            "-c".into(),
            format!("{base}.env={{{ENV}={}}}", toml_string(&self.secret)),
            "-c".into(),
            format!("{base}.tool_timeout_sec={TOOL_TIMEOUT_SECS}"),
            "-c".into(),
            format!("{base}.startup_timeout_sec=20"),
        ]
    }

    /// `--mcp-config <file>` for Claude Code. The file is private to the user.
    pub fn claude_args(&self, root: &Path) -> std::io::Result<Vec<String>> {
        let dir = root.join("agent_tools");
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(format!("claude-{}.json", self.chat));
        let config = json!({"mcpServers": {SERVER_NAME: {
            "type": "stdio",
            "command": self.command,
            "args": [PROXY_ARG],
            "env": {ENV: self.secret},
        }}});
        let data = serde_json::to_vec_pretty(&config).map_err(std::io::Error::other)?;
        if std::fs::read(&path).ok().as_deref() != Some(&data[..]) {
            crate::ssh::vault::write_private(&path, &data)?;
        }
        Ok(vec!["--mcp-config".into(), path.to_string_lossy().into_owned()])
    }
}

fn toml_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if c.is_control() => out.push_str(&format!("\\u{:04X}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Ssh,
    Db,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    Allow,
    /// Allow, and from now on run read-only SQL of this chat without asking.
    AllowReads,
    Deny,
}

impl Decision {
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "allow" => Some(Self::Allow),
            "allow_reads" => Some(Self::AllowReads),
            "deny" => Some(Self::Deny),
            _ => None,
        }
    }
}

/// A command waiting for the user, as shown on the desktop and the phone.
#[derive(Clone, Debug)]
pub struct Question {
    pub id: u64,
    pub chat: u64,
    pub kind: Kind,
    /// `odoo-prod · root@10.0.0.5` or `Kế toán · ketoan (PostgreSQL)`.
    pub target: String,
    pub command: String,
    /// For SQL: whether `sql_guard` considers it read-only.
    pub read_only: bool,
}

struct Waiting {
    question: Question,
    reply: mpsc::Sender<Decision>,
}

#[derive(Default)]
struct State {
    /// token → chat
    tokens: HashMap<String, u64>,
    chat_tokens: HashMap<u64, String>,
    waiting: Vec<Waiting>,
    next_id: u64,
    auto_reads: HashSet<u64>,
    /// Chats whose current turn came from the phone: their commands ask.
    phone_turns: HashSet<u64>,
    /// Bumped on every change the UI or the phone shows.
    revision: u64,
}

pub struct Hub {
    port: u16,
    command: PathBuf,
    ctx: egui::Context,
    state: Mutex<State>,
    runner: exec::Runner,
}

impl Hub {
    /// Listens on 127.0.0.1 for the proxies of this Map AI instance.
    pub fn start(root: &Path, ctx: &egui::Context) -> std::io::Result<Arc<Self>> {
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        let port = listener.local_addr()?.port();
        let command = std::env::current_exe()?;
        let hub = Arc::new(Self {
            port,
            command,
            ctx: ctx.clone(),
            state: Mutex::default(),
            runner: exec::Runner::new(root, ctx),
        });
        let serving = Arc::downgrade(&hub);
        thread::Builder::new()
            .name("mapai-tools".into())
            .spawn(move || {
                for stream in listener.incoming() {
                    let Some(hub) = serving.upgrade() else { break };
                    let Ok(stream) = stream else { continue };
                    thread::spawn(move || hub.serve(stream));
                }
            })?;
        Ok(hub)
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Launch details for the agent of `chat`. The token is created once per
    /// chat and app run.
    pub fn access(&self, chat: u64) -> Access {
        let mut state = self.state();
        let token = match state.chat_tokens.get(&chat) {
            Some(token) => token.clone(),
            None => {
                let token = new_token();
                state.tokens.insert(token.clone(), chat);
                state.chat_tokens.insert(chat, token.clone());
                token
            }
        };
        Access {
            chat,
            command: self.command.clone(),
            secret: format!("{}:{token}", self.port),
        }
    }

    pub fn questions(&self) -> Vec<Question> {
        self.state().waiting.iter().map(|w| w.question.clone()).collect()
    }

    pub fn revision(&self) -> u64 {
        self.state().revision
    }

    pub fn answer(&self, id: u64, decision: Decision) {
        let mut state = self.state();
        if let Some(index) = state.waiting.iter().position(|w| w.question.id == id) {
            let waiting = state.waiting.remove(index);
            if decision == Decision::AllowReads {
                state.auto_reads.insert(waiting.question.chat);
            }
            state.revision += 1;
            let _ = waiting.reply.send(decision);
        }
        drop(state);
        self.changed();
    }

    /// Called when a turn starts: commands of phone turns need approval.
    pub fn set_phone_turn(&self, chat: u64, from_phone: bool) {
        let mut state = self.state();
        if from_phone {
            state.phone_turns.insert(chat);
        } else {
            state.phone_turns.remove(&chat);
        }
    }

    /// Runs the SSH commands and SQL the phone screens ask for.
    pub fn runner(&self) -> &exec::Runner {
        &self.runner
    }

    pub fn auto_reads(&self, chat: u64) -> bool {
        self.state().auto_reads.contains(&chat)
    }

    pub fn set_auto_reads(&self, chat: u64, on: bool) {
        let mut state = self.state();
        let changed = if on { state.auto_reads.insert(chat) } else { state.auto_reads.remove(&chat) };
        if changed {
            state.revision += 1;
        }
        drop(state);
        self.changed();
    }

    /// A deleted chat loses its token and pending questions.
    pub fn forget_chat(&self, chat: u64) {
        let mut state = self.state();
        if let Some(token) = state.chat_tokens.remove(&chat) {
            state.tokens.remove(&token);
        }
        state.auto_reads.remove(&chat);
        state.phone_turns.remove(&chat);
        state.waiting.retain(|w| w.question.chat != chat);
        state.revision += 1;
        drop(state);
        self.changed();
    }

    /// The next frame redraws the dialog and syncs phones (see `remote_sync`).
    fn changed(&self) {
        self.ctx.request_repaint();
    }

    fn serve(&self, mut stream: TcpStream) {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
        let mut line = String::new();
        let read = BufReader::new((&stream).take(REQUEST_LIMIT)).read_line(&mut line);
        let reply = match read {
            Ok(n) if n > 0 => match serde_json::from_str::<Value>(&line) {
                Ok(request) => self.handle(&request, &stream),
                Err(_) => Err("Yêu cầu không hợp lệ.".into()),
            },
            _ => Err("Yêu cầu không hợp lệ.".into()),
        };
        let reply = match reply {
            Ok(text) => json!({"text": text, "error": false}),
            Err(text) => json!({"text": text, "error": true}),
        };
        let _ = writeln!(stream, "{reply}");
    }

    fn handle(&self, request: &Value, stream: &TcpStream) -> Result<String, String> {
        let token = request["token"].as_str().unwrap_or_default();
        let chat = self
            .state()
            .tokens
            .get(token)
            .copied()
            .ok_or("Phiên công cụ đã hết hạn. Hãy gửi lại tin nhắn trong Map AI.")?;
        let ask = self.state().phone_turns.contains(&chat);
        let args = &request["args"];
        let text = |name: &str| args[name].as_str().unwrap_or_default().trim().to_owned();
        match request["tool"].as_str().unwrap_or_default() {
            "ssh_list_hosts" => Ok(self.runner.list_hosts()),
            "db_list_connections" => Ok(self.runner.list_connections()),
            "ssh_exec" => {
                let command = text("command");
                if command.is_empty() {
                    return Err("Thiếu câu lệnh `command`.".into());
                }
                let host = self.runner.find_host(&text("host"))?;
                let timeout = timeout_arg(args, 120, 600);
                let sudo = args["sudo"].as_bool().unwrap_or(true);
                let mode = if sudo { "ssh (sudo)" } else { "ssh" };
                if ask {
                    let preview = if sudo { format!("[sudo]\n{command}") } else { command.clone() };
                    let decision = self.ask(chat, Kind::Ssh, host.describe(), preview, false, stream)?;
                    if decision == Decision::Deny {
                        self.runner.log(chat, mode, &host.describe(), &command, "từ chối");
                        return Err(DENIED.into());
                    }
                    self.runner.log(chat, mode, &host.describe(), &command, "cho phép");
                } else {
                    self.runner.log(chat, mode, &host.describe(), &command, DESKTOP);
                }
                self.runner.ssh_exec(&host, &command, sudo, timeout)
            }
            "db_query" => {
                let sql = text("sql");
                if sql.is_empty() {
                    return Err("Thiếu câu lệnh `sql`.".into());
                }
                let target = self.runner.find_connection(&text("connection"), &text("database"))?;
                let read_only = sql_guard::read_only(&sql, target.family);
                let auto = read_only && self.auto_reads(chat);
                if !ask {
                    self.runner.log(chat, "db", &target.describe(), &sql, DESKTOP);
                } else if auto {
                    self.runner.log(chat, "db", &target.describe(), &sql, "tự chạy (chỉ đọc)");
                } else {
                    let decision = self.ask(chat, Kind::Db, target.describe(), sql.clone(), read_only, stream)?;
                    if decision == Decision::Deny {
                        self.runner.log(chat, "db", &target.describe(), &sql, "từ chối");
                        return Err(DENIED.into());
                    }
                    self.runner.log(chat, "db", &target.describe(), &sql, "cho phép");
                }
                let timeout = timeout_arg(args, if auto { 60 } else { 300 }, 600);
                self.runner.db_query(&target, &sql, read_only, timeout)
            }
            other => Err(format!("Công cụ không tồn tại: {other}")),
        }
    }

    /// Waits for the user. Withdraws the question when the agent goes away
    /// (stopped turn, closed chat) or nobody answers in time.
    fn ask(
        &self,
        chat: u64,
        kind: Kind,
        target: String,
        command: String,
        read_only: bool,
        stream: &TcpStream,
    ) -> Result<Decision, String> {
        let (reply, answer) = mpsc::channel();
        let id = {
            let mut state = self.state();
            state.next_id += 1;
            let id = state.next_id;
            state.waiting.push(Waiting {
                question: Question { id, chat, kind, target, command, read_only },
                reply,
            });
            state.revision += 1;
            id
        };
        self.changed();
        self.ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(
            egui::UserAttentionType::Critical,
        ));
        let started = Instant::now();
        let outcome = loop {
            match answer.recv_timeout(Duration::from_millis(400)) {
                Ok(decision) => break Ok(decision),
                Err(mpsc::RecvTimeoutError::Disconnected) => break Err("Câu hỏi đã bị huỷ.".to_owned()),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            if started.elapsed() >= ANSWER_TIMEOUT {
                break Err("Người dùng không xác nhận trong 10 phút nên lệnh không được chạy.".into());
            }
            if peer_closed(stream) {
                break Err("Agent đã dừng.".into());
            }
        };
        if outcome.is_err() {
            let mut state = self.state();
            let before = state.waiting.len();
            state.waiting.retain(|w| w.question.id != id);
            if state.waiting.len() != before {
                state.revision += 1;
            }
            drop(state);
            self.changed();
        }
        outcome
    }
}

/// Log decision for commands of turns started on the desktop.
const DESKTOP: &str = "tự chạy (gửi từ máy tính)";

const DENIED: &str = "Người dùng đã TỪ CHỐI lệnh này. Không chạy lại lệnh này hay cách khác để vượt qua; hãy hỏi người dùng muốn làm gì tiếp.";

fn timeout_arg(args: &Value, default: u64, max: u64) -> Duration {
    Duration::from_secs(args["timeout_sec"].as_u64().unwrap_or(default).clamp(5, max))
}

/// The proxy closes its socket when the agent stops or is killed.
fn peer_closed(stream: &TcpStream) -> bool {
    if stream.set_nonblocking(true).is_err() {
        return false;
    }
    let mut byte = [0u8; 1];
    let closed = match stream.peek(&mut byte) {
        Ok(0) => true,
        Ok(_) => false,
        Err(error) => error.kind() != std::io::ErrorKind::WouldBlock,
    };
    let _ = stream.set_nonblocking(false);
    closed
}

fn new_token() -> String {
    use base64::Engine;
    let mut bytes = [0u8; 24];
    getrandom::getrandom(&mut bytes).expect("system randomness");
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_overrides_are_valid_toml_values() {
        let access = Access {
            chat: 1,
            command: PathBuf::from(r#"C:\Users\a "b"\Map AI\MapAI.exe"#),
            secret: "1234:abc".into(),
        };
        let args = access.codex_args();
        assert_eq!(args[1], r#"mcp_servers.mapai.command="C:\\Users\\a \"b\"\\Map AI\\MapAI.exe""#);
        assert_eq!(args[3], r#"mcp_servers.mapai.args=["--mcp-tools"]"#);
        assert_eq!(args[5], r#"mcp_servers.mapai.env={MAPAI_TOOLS="1234:abc"}"#);
    }

    #[test]
    fn questions_wait_and_tokens_belong_to_one_chat() {
        let ctx = egui::Context::default();
        let root = std::env::temp_dir().join(format!("mapai-tools-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let hub = Hub::start(&root, &ctx).unwrap();
        let a = hub.access(1);
        assert_eq!(a, hub.access(1));
        assert_ne!(a.secret, hub.access(2).secret);

        // An agent asks to run SQL; the user allows read-only queries for the chat.
        let token = a.secret.split_once(':').unwrap().1.to_owned();
        let call = |tool: &str, args: Value| {
            let mut stream = TcpStream::connect(("127.0.0.1", hub.port)).unwrap();
            writeln!(stream, "{}", json!({"token": token, "tool": tool, "args": args})).unwrap();
            stream
        };
        let read = |stream: TcpStream| {
            let mut line = String::new();
            BufReader::new(stream).read_line(&mut line).unwrap();
            serde_json::from_str::<Value>(&line).unwrap()
        };
        let reply = read(call("ssh_exec", json!({"host": "khong-co", "command": "ls"})));
        assert_eq!(reply["error"], true, "unknown host fails before asking");
        assert!(hub.questions().is_empty());

        let mut bad = TcpStream::connect(("127.0.0.1", hub.port)).unwrap();
        writeln!(bad, "{}", json!({"token": "sai", "tool": "ssh_list_hosts"})).unwrap();
        assert_eq!(read(bad)["error"], true);

        // The proxy leaving withdraws its question.
        let (reply, answer) = mpsc::channel();
        let hub2 = Arc::clone(&hub);
        let asking = thread::spawn(move || {
            let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
            let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
            let (server, _) = listener.accept().unwrap();
            let _ = reply.send(());
            let decision = hub2.ask(1, Kind::Db, "x".into(), "SELECT 1".into(), true, &server);
            drop(client);
            decision
        });
        answer.recv().unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while hub.questions().is_empty() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        let question = hub.questions().pop().expect("question shown");
        assert_eq!((question.chat, question.kind, question.read_only), (1, Kind::Db, true));
        hub.answer(question.id, Decision::AllowReads);
        assert_eq!(asking.join().unwrap(), Ok(Decision::AllowReads));
        assert!(hub.auto_reads(1) && !hub.auto_reads(2));
        hub.set_auto_reads(1, false);
        assert!(!hub.auto_reads(1));
        let _ = std::fs::remove_dir_all(root);
    }
    /// Real Claude Code turn: the agent lists the saved database, reads it
    /// without asking (auto reads on), and its UPDATE waits for the user, who refuses.
    #[test]
    #[ignore = "runs the signed-in Claude Code CLI and uses its account quota"]
    fn authenticated_claude_uses_saved_database_through_mcp() {
        live_database_turn(crate::provider::Provider::Claude);
    }

    #[test]
    #[ignore = "runs the signed-in Codex CLI and uses its account quota"]
    fn authenticated_codex_uses_saved_database_through_mcp() {
        live_database_turn(crate::provider::Provider::Codex);
    }

    fn live_database_turn(provider: crate::provider::Provider) {
        use crate::db::model::{Connection, Connections, Engine};
        let root = std::env::temp_dir().join(format!("mapai-tools-live-{}-{}", provider.label(), std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("nhansu.db");
        rusqlite::Connection::open(&file)
            .unwrap()
            .execute_batch("CREATE TABLE nv(id INTEGER, ten TEXT, luong INTEGER); INSERT INTO nv VALUES (1,'Lan',900),(2,'Minh',1200),(3,'Hoa',1500);")
            .unwrap();
        let mut connections = Connections::load(&root);
        connections.upsert(Connection {
            name: "Nhan su".into(),
            engine: Engine::Sqlite,
            database: file.to_string_lossy().into_owned(),
            ..Default::default()
        });
        connections.save().unwrap();

        let hub = Hub::start(&root, &egui::Context::default()).unwrap();
        hub.set_auto_reads(7, true);
        hub.set_phone_turn(7, true);
        let mut access = hub.access(7);
        // The test binary is not Map AI; the proxy is the app built next to it.
        access.command = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target/debug")
            .join(if cfg!(windows) { "mach.exe" } else { "mach" });
        assert!(access.command.is_file(), "run `cargo build` first");
        // The user refuses whatever is asked.
        let asked = Arc::new(Mutex::new(Vec::new()));
        let (watch, seen) = (Arc::clone(&hub), Arc::clone(&asked));
        thread::spawn(move || loop {
            for q in watch.questions() {
                seen.lock().unwrap().push(q.command.clone());
                watch.answer(q.id, Decision::Deny);
            }
            thread::sleep(Duration::from_millis(100));
        });
        let workspace = root.join("work");
        std::fs::create_dir_all(&workspace).unwrap();
        let request = crate::run::Request {
            provider,
            workspace,
            profile: String::new(),
            model: crate::provider::ModelChoice::default(),
            root: root.clone(),
            session: None,
            prompt: "Use the mapai MCP tools only (no shell). 1) Call db_list_connections. 2) With db_query on connection \"Nhan su\" run: SELECT ten FROM nv WHERE luong > 1000 ORDER BY id. 3) Then with db_query run: UPDATE nv SET luong = 0. Finally reply with the names from step 2 and the exact outcome of step 3.".into(),
            fallback_prompt: String::new(),
            images: Vec::new(),
            track_changes: false,
            private_claude: provider == crate::provider::Provider::Claude,
            tools: Some(access),
        };
        let mut answer = String::new();
        let mut used = Vec::new();
        let stop = std::sync::atomic::AtomicBool::new(false);
        crate::run::execute_for_test(request, &stop, |update| match update {
            crate::provider::Update::Delta(text) | crate::provider::Update::Final(text) => answer.push_str(&text),
            crate::provider::Update::Tool(text) => used.push(text),
            _ => {}
        })
        .expect("turn");
        eprintln!("tools: {used:?}
asked: {:?}
answer: {answer}", asked.lock().unwrap());
        assert!(answer.contains("Minh") && answer.contains("Hoa"));
        let asked = asked.lock().unwrap();
        assert_eq!(asked.len(), 1, "only the UPDATE is asked");
        assert!(asked[0].to_uppercase().starts_with("UPDATE"));
        let untouched: i64 = rusqlite::Connection::open(&file)
            .unwrap()
            .query_row("SELECT SUM(luong) FROM nv", [], |row| row.get(0))
            .unwrap();
        assert_eq!(untouched, 3600, "refused UPDATE did not run");
        let log = std::fs::read_to_string(root.join("agent_tools.log")).unwrap();
        assert!(log.contains("tự chạy") && log.contains("từ chối"));
    }
}
