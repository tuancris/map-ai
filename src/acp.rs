//! Warm Agent Client Protocol connections for Cursor and Antigravity.
//!
//! `--print` pays for process start, login check and session setup on every
//! turn (≈2.5 s measured for both CLIs) and then waits for the CLI to exit
//! (0.3–1.4 s). Here one `acp` process per (agent, workspace, launch flags)
//! stays open between turns, can be started while the user is typing, and is
//! killed with its whole process group after a short idle period. Killing the
//! group also ends Cursor's per-workspace `worker-server` (~250 MB), which a
//! `--print` run otherwise leaves running.

use crate::provider::{self, Provider, Update};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    io::{self, BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc, Arc, Mutex, OnceLock,
    },
    thread,
    time::{Duration, Instant},
};

/// A warm agent costs RAM; release it after this long without a turn.
const IDLE: Duration = Duration::from_secs(180);
/// Upper bound on warm agents kept at once (each is a Node or Go process).
const MAX_WARM: usize = 2;
const SETUP_TIMEOUT: Duration = Duration::from_secs(45);
const LINE_LIMIT: usize = 4 * 1024 * 1024;

pub fn supported(provider: Provider) -> bool {
    matches!(provider, Provider::Cursor | Provider::Antigravity)
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Key {
    pub provider: Provider,
    pub workspace: PathBuf,
    pub launch: Vec<String>,
    /// Map AI data folder and account profile ("" = the CLI's own login).
    pub account: (PathBuf, String),
    /// Saved SSH servers / databases offered to this chat's agent.
    pub tools: Option<crate::tools::Access>,
}

impl Key {
    pub fn new(
        provider: Provider,
        workspace: PathBuf,
        model: &provider::ModelChoice,
        account: (PathBuf, String),
        tools: Option<crate::tools::Access>,
    ) -> Self {
        let mut launch: Vec<_> = provider.execution_flags().iter().map(|flag| (*flag).into()).collect();
        launch.extend(provider::model_args(provider, model));
        Self {
            provider,
            workspace,
            launch,
            account,
            tools,
        }
    }

    fn mcp_servers(&self) -> Value {
        Value::Array(self.tools.iter().map(crate::tools::Access::acp_server).collect())
    }

    fn mode(&self) -> Option<&'static str> {
        (self.provider == Provider::Cursor).then_some("agent")
    }
}

type Sink = mpsc::Sender<Value>;

struct Conn {
    child: Mutex<Child>,
    input: Mutex<ChildStdin>,
    pending: Mutex<HashMap<u64, Sink>>,
    /// Receives `session/update` notifications of the turn in flight.
    turn: Mutex<Option<Sink>>,
    next_id: AtomicU64,
    alive: Arc<AtomicBool>,
    load_session: AtomicBool,
    prompt_images: AtomicBool,
}

impl Conn {
    fn spawn(binary: &Path, key: &Key) -> io::Result<Arc<Self>> {
        let mut command = crate::platform::cli(binary);
        crate::run::configure_profile(&mut command, key.provider, &key.account.0, &key.account.1)?;
        command
            .args(&key.launch)
            .arg("acp")
            .current_dir(&key.workspace)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .env_remove(key.provider.secret_env());
        crate::run::add_cli_paths(&mut command, binary);
        crate::platform::background(&mut command);
        let mut child = command.spawn()?;
        let input = child.stdin.take().expect("piped stdin");
        let output = child.stdout.take().expect("piped stdout");
        let conn = Arc::new(Self {
            child: Mutex::new(child),
            input: Mutex::new(input),
            pending: Mutex::new(HashMap::new()),
            turn: Mutex::new(None),
            next_id: AtomicU64::new(1),
            alive: Arc::new(AtomicBool::new(true)),
            load_session: AtomicBool::new(false),
            prompt_images: AtomicBool::new(false),
        });
        let reader = Arc::downgrade(&conn);
        let alive = Arc::clone(&conn.alive);
        thread::spawn(move || {
            let mut output = BufReader::new(output);
            let mut line = Vec::new();
            loop {
                line.clear();
                match output
                    .by_ref()
                    .take(LINE_LIMIT as u64)
                    .read_until(b'\n', &mut line)
                {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                let Some(conn) = reader.upgrade() else { break };
                if let Ok(message) = serde_json::from_slice::<Value>(&line) {
                    conn.dispatch(message);
                }
            }
            alive.store(false, Ordering::Release);
            if let Some(conn) = reader.upgrade() {
                // Dropping senders wakes every waiter with Disconnected.
                conn.pending.lock().unwrap().clear();
                conn.turn.lock().unwrap().take();
            }
        });
        Ok(conn)
    }

    fn dispatch(&self, message: Value) {
        let id = message.get("id").filter(|id| !id.is_null());
        match (id, message["method"].as_str()) {
            (Some(id), Some(method)) => self.answer(id.clone(), method, &message["params"]),
            (Some(id), None) => {
                if let Some(sink) = id.as_u64().and_then(|id| self.pending.lock().unwrap().remove(&id))
                {
                    let _ = sink.send(message);
                }
            }
            (None, Some("session/update")) => {
                if let Some(sink) = self.turn.lock().unwrap().as_ref() {
                    let _ = sink.send(json!({"update": message["params"]["update"]}));
                }
            }
            _ => {}
        }
    }

    /// Answer tool confirmations for full-access sessions without changing stored rules.
    fn answer(&self, id: Value, method: &str, params: &Value) {
        let reply = if method == "session/request_permission" {
            let options = params["options"].as_array().cloned().unwrap_or_default();
            let wanted = &["allow_once", "allow_always"];
            let chosen = wanted.iter().find_map(|kind| {
                options
                    .iter()
                    .find(|option| option["kind"] == *kind)
                    .and_then(|option| option["optionId"].as_str())
            });
            match chosen {
                Some(option) => json!({"jsonrpc":"2.0","id":id,"result":{
                    "outcome":{"outcome":"selected","optionId":option}}}),
                None => json!({"jsonrpc":"2.0","id":id,"result":{"outcome":{"outcome":"cancelled"}}}),
            }
        } else {
            json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Method not supported by Map AI"}})
        };
        let _ = self.write(&reply);
    }

    fn write(&self, value: &Value) -> io::Result<()> {
        let mut input = self.input.lock().unwrap();
        writeln!(input, "{value}")?;
        input.flush()
    }

    fn alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }

    /// Sends a request; the reply arrives on the returned channel.
    fn call(&self, method: &str, params: Value) -> io::Result<mpsc::Receiver<Value>> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (send, receive) = mpsc::channel();
        self.pending.lock().unwrap().insert(id, send);
        self.write(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))?;
        Ok(receive)
    }

    fn request(&self, method: &str, params: Value, timeout: Duration) -> io::Result<Value> {
        let reply = self.call(method, params)?;
        let message = match reply.recv_timeout(timeout) {
            Ok(message) => message,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "Agent chưa phản hồi."))
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "Agent đã đóng kết nối."))
            }
        };
        result(message)
    }

    fn kill(&self) {
        self.alive.store(false, Ordering::Release);
        let mut child = self.child.lock().unwrap();
        crate::platform::kill_tree(&mut child);
    }
}

fn result(message: Value) -> io::Result<Value> {
    if let Some(error) = message.get("error").filter(|error| !error.is_null()) {
        let text = error["message"].as_str().unwrap_or("Agent báo lỗi.");
        let detail = error["data"]["message"]
            .as_str()
            .or_else(|| error["data"].as_str())
            .filter(|detail| !detail.is_empty() && *detail != text);
        return Err(io::Error::other(match detail {
            Some(detail) => format!("{text} {detail}"),
            None => text.to_owned(),
        }));
    }
    Ok(message["result"].clone())
}

struct Warm {
    key: Key,
    conn: Arc<Conn>,
    /// Session open on this connection, and whether a turn already used it.
    session: Option<(String, bool)>,
    last_used: Instant,
    busy: bool,
}

#[derive(Default)]
struct Pool {
    warm: Vec<Warm>,
    /// Keys being started in the background, so prewarm does not race itself.
    starting: Vec<Key>,
}

static POOL: OnceLock<Mutex<Pool>> = OnceLock::new();

fn pool() -> &'static Mutex<Pool> {
    POOL.get_or_init(|| {
        thread::spawn(|| loop {
            thread::sleep(Duration::from_secs(15));
            reap(false);
        });
        Mutex::new(Pool::default())
    })
}

fn reap(all: bool) {
    let stale: Vec<Arc<Conn>> = {
        let mut pool = pool().lock().unwrap();
        let mut stale = Vec::new();
        pool.warm.retain(|warm| {
            let drop = !warm.busy
                && (all || !warm.conn.alive() || warm.last_used.elapsed() >= IDLE);
            if drop {
                stale.push(Arc::clone(&warm.conn));
            }
            !drop
        });
        stale
    };
    for conn in stale {
        conn.kill();
    }
}

/// Ends every warm agent. Called when Map AI quits.
pub fn shutdown() {
    if POOL.get().is_some() {
        reap(true);
    }
}

/// Opens a connection and a session in the background so the next turn starts
/// without CLI startup. Safe to call every frame: repeated calls are ignored.
pub fn prewarm(binary: PathBuf, key: Key, session: Option<String>) {
    {
        let mut pool = pool().lock().unwrap();
        if pool.starting.contains(&key)
            || pool
                .warm
                .iter()
                .any(|warm| warm.key == key && warm.conn.alive())
        {
            return;
        }
        pool.starting.push(key.clone());
    }
    thread::spawn(move || {
        let warmed = open(&binary, &key).and_then(|conn| {
            let session = establish(&conn, &key, session.as_deref())
                .map(|(id, _)| id)
                .inspect_err(|_| conn.kill())?;
            Ok((conn, session))
        });
        let mut pool = pool().lock().unwrap();
        pool.starting.retain(|starting| *starting != key);
        if let Ok((conn, session)) = warmed {
            pool.warm.push(Warm {
                key,
                conn,
                session: Some((session, false)),
                last_used: Instant::now(),
                busy: false,
            });
            let excess = trim(&mut pool);
            drop(pool);
            for conn in excess {
                conn.kill();
            }
        }
    });
}

/// Keeps at most MAX_WARM idle agents, newest first.
fn trim(pool: &mut Pool) -> Vec<Arc<Conn>> {
    let mut excess = Vec::new();
    while pool.warm.iter().filter(|warm| !warm.busy).count() > MAX_WARM {
        let Some(oldest) = pool
            .warm
            .iter()
            .enumerate()
            .filter(|(_, warm)| !warm.busy)
            .min_by_key(|(_, warm)| warm.last_used)
            .map(|(index, _)| index)
        else {
            break;
        };
        excess.push(pool.warm.remove(oldest).conn);
    }
    excess
}

fn open(binary: &Path, key: &Key) -> io::Result<Arc<Conn>> {
    let conn = Conn::spawn(binary, key)?;
    let init = conn
        .request(
            "initialize",
            json!({
                "protocolVersion":1,
                "clientCapabilities":{"fs":{"readTextFile":false,"writeTextFile":false},"terminal":false},
                "clientInfo":{"name":"map-ai","version":env!("CARGO_PKG_VERSION")}
            }),
            Duration::from_secs(15),
        )
        .inspect_err(|_| conn.kill())?;
    let capabilities = &init["agentCapabilities"];
    conn.load_session.store(
        capabilities["loadSession"] == true || capabilities["load_session"] == true,
        Ordering::Release,
    );
    conn.prompt_images.store(
        capabilities["promptCapabilities"]["image"] == true,
        Ordering::Release,
    );
    Ok(conn)
}

/// Resumes `wanted` when given, otherwise opens a new session. Returns the
/// session id and whether the provider-side history was restored.
fn establish(conn: &Conn, key: &Key, wanted: Option<&str>) -> io::Result<(String, bool)> {
    let cwd = key.workspace.to_string_lossy();
    let mut restored = false;
    let mut id = None;
    if let Some(wanted) = wanted {
        if conn.load_session.load(Ordering::Acquire)
            && conn
                .request(
                    "session/load",
                    json!({"sessionId":wanted,"cwd":cwd,"mcpServers":key.mcp_servers()}),
                    SETUP_TIMEOUT,
                )
                .is_ok()
        {
            id = Some(wanted.to_owned());
            restored = true;
        }
    }
    let id = match id {
        Some(id) => id,
        None => conn
            .request(
                "session/new",
                json!({"cwd":cwd,"mcpServers":key.mcp_servers()}),
                SETUP_TIMEOUT,
            )?["sessionId"]
            .as_str()
            .ok_or_else(|| io::Error::other("Agent không trả về mã phiên."))?
            .to_owned(),
    };
    if let Some(mode) = key.mode() {
        // Restored Cursor sessions can retain Ask or Plan from earlier versions.
        conn.request(
            "session/set_mode",
            json!({"sessionId":id,"modeId":mode}),
            Duration::from_secs(10),
        )?;
    }
    Ok((id, restored))
}

pub struct Turn<'a> {
    pub binary: &'a Path,
    pub key: Key,
    pub session: Option<&'a str>,
    pub prompt: &'a str,
    /// Prompt with recent history, used when the saved session cannot be resumed.
    pub fallback_prompt: &'a str,
    pub images: &'a [PathBuf],
}

/// Runs one turn on a warm connection. `Err(None)` means ACP is unavailable
/// before anything was sent, so the caller may fall back to `--print`.
pub fn run(
    turn: Turn,
    stop: &AtomicBool,
    emit: &mut impl FnMut(Update),
) -> Result<(), Option<String>> {
    // Take a warm connection for this key, preferring one already on our session.
    let taken = {
        let mut pool = pool().lock().unwrap();
        let index = pool
            .warm
            .iter()
            .enumerate()
            .filter(|(_, warm)| warm.key == turn.key && !warm.busy && warm.conn.alive())
            .max_by_key(|(_, warm)| {
                let same = warm.session.as_ref().map(|(id, _)| Some(id.as_str())) == Some(turn.session);
                let unused_new = turn.session.is_none()
                    && warm.session.as_ref().is_some_and(|(_, used)| !used);
                (same || unused_new, warm.last_used)
            })
            .map(|(index, _)| index);
        index.map(|index| {
            let warm = &mut pool.warm[index];
            warm.busy = true;
            (Arc::clone(&warm.conn), warm.session.clone())
        })
    };
    let waited_for_prewarm = taken.is_none() && wait_for_prewarm(&turn.key, stop);
    let taken = match taken {
        Some(taken) => Some(taken),
        None if waited_for_prewarm => take(&turn.key, turn.session),
        None => None,
    };
    let (conn, warm_session) = match taken {
        Some(taken) => taken,
        None => {
            let conn = open(turn.binary, &turn.key).map_err(|_| None)?;
            let mut pool = pool().lock().unwrap();
            pool.warm.push(Warm {
                key: turn.key.clone(),
                conn: Arc::clone(&conn),
                session: None,
                last_used: Instant::now(),
                busy: true,
            });
            (conn, None)
        }
    };
    let outcome = run_on(&conn, &turn, warm_session, stop, emit);
    let mut pool = pool().lock().unwrap();
    if let Some(warm) = pool
        .warm
        .iter_mut()
        .find(|warm| Arc::ptr_eq(&warm.conn, &conn))
    {
        warm.busy = false;
        warm.last_used = Instant::now();
        warm.session = outcome.1.map(|id| (id, true));
    }
    let broken = outcome.0.is_err() && (!conn.alive() || stop.load(Ordering::Acquire));
    let excess = if broken {
        pool.warm.retain(|warm| !Arc::ptr_eq(&warm.conn, &conn));
        vec![conn]
    } else {
        trim(&mut pool)
    };
    drop(pool);
    for conn in excess {
        conn.kill();
    }
    outcome.0.map_err(Some)
}

fn take(key: &Key, session: Option<&str>) -> Option<(Arc<Conn>, Option<(String, bool)>)> {
    let mut pool = pool().lock().unwrap();
    let warm = pool.warm.iter_mut().find(|warm| {
        warm.key == *key
            && !warm.busy
            && warm.conn.alive()
            && (session.is_none() || warm.session.as_ref().map(|(id, _)| id.as_str()) == session)
    })?;
    warm.busy = true;
    Some((Arc::clone(&warm.conn), warm.session.clone()))
}

/// A prewarm still starting is faster to wait for than a second cold start.
fn wait_for_prewarm(key: &Key, stop: &AtomicBool) -> bool {
    let deadline = Instant::now() + SETUP_TIMEOUT;
    let mut waited = false;
    while Instant::now() < deadline && !stop.load(Ordering::Acquire) {
        if !pool().lock().unwrap().starting.contains(key) {
            return waited;
        }
        waited = true;
        thread::sleep(Duration::from_millis(30));
    }
    waited
}

fn prompt_blocks(text: &str, images: &[PathBuf]) -> io::Result<Vec<Value>> {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    let mut blocks = vec![json!({"type":"text","text":text})];
    for path in images {
        // Clipboard images are normalized to JPEG by pasted_image::save.
        let bytes = std::fs::read(path).map_err(|error| {
            io::Error::new(error.kind(), format!("Không đọc được ảnh đính kèm. {error}"))
        })?;
        blocks.push(json!({"type":"image","mimeType":"image/jpeg","data":STANDARD.encode(bytes)}));
    }
    Ok(blocks)
}

/// Returns the turn result and the session the connection is now on.
fn run_on(
    conn: &Conn,
    turn: &Turn,
    warm_session: Option<(String, bool)>,
    stop: &AtomicBool,
    emit: &mut impl FnMut(Update),
) -> (Result<(), String>, Option<String>) {
    if !turn.images.is_empty() && !conn.prompt_images.load(Ordering::Acquire) {
        return (Err(format!("CLI {} hiện tại không hỗ trợ gửi ảnh qua ACP. Hãy cập nhật CLI.",
            turn.key.provider.label())), warm_session.map(|(id, _)| id));
    }
    let reuse = match (&warm_session, turn.session) {
        (Some((id, _)), Some(wanted)) if id == wanted => Some((id.clone(), true)),
        (Some((id, false)), None) => Some((id.clone(), false)),
        _ => None,
    };
    let (session, restored) = match reuse {
        Some(found) => found,
        None => match establish(conn, &turn.key, turn.session) {
            Ok(found) => found,
            Err(error) => return (Err(error.to_string()), None),
        },
    };
    let prompt = if turn.session.is_some() && !restored {
        turn.fallback_prompt
    } else {
        turn.prompt
    };
    let prompt = match prompt_blocks(prompt, turn.images) {
        Ok(blocks) => blocks,
        Err(error) => return (Err(error.to_string()), Some(session)),
    };
    emit(Update::Session(session.clone()));
    let (updates, receive) = mpsc::channel();
    *conn.turn.lock().unwrap() = Some(updates.clone());
    let finish = |result| {
        conn.turn.lock().unwrap().take();
        (result, Some(session.clone()))
    };
    let id = conn.next_id.fetch_add(1, Ordering::Relaxed);
    conn.pending.lock().unwrap().insert(id, updates);
    if let Err(error) = conn.write(&json!({"jsonrpc":"2.0","id":id,"method":"session/prompt","params":{
        "sessionId":session,"prompt":prompt
    }})) {
        return finish(Err(error.to_string()));
    }
    let mut had_text = false;
    let mut cancel_sent: Option<Instant> = None;
    loop {
        if stop.load(Ordering::Acquire) {
            match cancel_sent {
                None => {
                    let _ = conn.write(&json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":session}}));
                    cancel_sent = Some(Instant::now());
                }
                Some(sent) if sent.elapsed() > Duration::from_secs(3) => {
                    conn.kill();
                    return finish(Err("Đã dừng lượt chạy.".into()));
                }
                Some(_) => {}
            }
        }
        let message = match receive.recv_timeout(Duration::from_millis(40)) {
            Ok(message) => message,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return finish(Err(if cancel_sent.is_some() {
                    "Đã dừng lượt chạy.".into()
                } else {
                    format!("{} đã dừng giữa chừng.", turn.key.provider.label())
                }))
            }
        };
        if let Some(update) = message.get("update") {
            for update in parse_update(update) {
                if let Update::Delta(text) = &update {
                    had_text |= !text.trim().is_empty();
                }
                emit(update);
            }
            continue;
        }
        // The session/prompt reply ends the turn.
        return finish(match result(message) {
            Err(error) => Err(crate::run::turn_error(turn.key.provider, &error.to_string())),
            Ok(_) if cancel_sent.is_some() => Err("Đã dừng lượt chạy.".into()),
            Ok(reply) => match reply["stopReason"].as_str() {
                Some("cancelled") => Err("Đã dừng lượt chạy.".into()),
                Some("refusal") => Err("Agent từ chối yêu cầu này.".into()),
                Some("max_tokens") if had_text => {
                    Err("Câu trả lời dừng vì chạm giới hạn độ dài.".into())
                }
                _ if !had_text => Err(format!(
                    "{} kết thúc mà chưa trả lời.",
                    turn.key.provider.label()
                )),
                _ => Ok(()),
            },
        });
    }
}

fn parse_update(update: &Value) -> Vec<Update> {
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    match update["sessionUpdate"].as_str().unwrap_or_default() {
        "agent_message_chunk" => {
            let chunk = text(&update["content"]["text"]);
            if chunk.is_empty() {
                Vec::new()
            } else {
                vec![Update::Delta(chunk)]
            }
        }
        "tool_call" => {
            let mut out = Vec::new();
            let title = update["title"]
                .as_str()
                .or_else(|| update["name"].as_str())
                .unwrap_or_default();
            if !title.is_empty() {
                out.push(Update::Tool(title.to_owned()));
            }
            let command = update["rawInput"]["command"]
                .as_str()
                .or_else(|| update["args"]["CommandLine"].as_str())
                .unwrap_or_default();
            if !command.is_empty() && command != title {
                out.push(Update::Tool(command.to_owned()));
            }
            out
        }
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_attachment_as_an_acp_image_block() {
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        let path = std::env::temp_dir().join(format!("mapai-acp-image-{}.jpg", std::process::id()));
        image::RgbImage::from_pixel(2, 2, image::Rgb([17, 81, 190])).save(&path).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let blocks = prompt_blocks("Xem ảnh", &[path.clone(), path.clone()]).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(blocks.len(), 3);
        assert_eq!(blocks[0], json!({"type":"text","text":"Xem ảnh"}));
        for block in &blocks[1..] {
            assert_eq!(block["type"], "image");
            assert_eq!(block["mimeType"], "image/jpeg");
            assert_eq!(STANDARD.decode(block["data"].as_str().unwrap()).unwrap(), bytes);
        }
        assert!(prompt_blocks("Ảnh đã bị xóa", &[path]).is_err());
        assert_eq!(prompt_blocks("Chỉ văn bản", &[]).unwrap().len(), 1);
    }

    #[test]
    fn maps_text_chunks_and_tool_calls() {
        let chunk = json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"chào"}});
        assert!(matches!(parse_update(&chunk).as_slice(), [Update::Delta(text)] if text == "chào"));
        let tool = json!({"sessionUpdate":"tool_call","title":"Run","rawInput":{"command":"ls"}});
        assert!(matches!(parse_update(&tool).as_slice(), [Update::Tool(a), Update::Tool(b)] if a == "Run" && b == "ls"));
        let thought = json!({"sessionUpdate":"agent_thought_chunk","content":{"text":"x"}});
        assert!(parse_update(&thought).is_empty());
    }

    #[test]
    fn acp_uses_full_access_and_explicit_cursor_agent_mode() {
        let model = provider::ModelChoice::default();
        let cursor = Key::new(Provider::Cursor, "/tmp".into(), &model, Default::default(), None);
        assert_eq!(cursor.mode(), Some("agent"));
        assert!(cursor.launch.windows(2).any(|pair| pair == ["--sandbox", "disabled"]));
        assert!(cursor.launch.iter().any(|arg| arg == "--force"));
        let agy = Key::new(Provider::Antigravity, "/tmp".into(), &model, Default::default(), None);
        assert!(agy.launch.iter().any(|arg| arg == "--sandbox=false"));
        assert!(agy.launch.iter().any(|arg| arg.contains("allowNonWorkspaceAccess")));
    }

    fn live_turns(provider: Provider) {
        let binary = provider.find().expect("installed agent");
        let workspace = std::env::temp_dir().join(format!("mapai-acp-{}-{}", provider.label(), std::process::id()));
        std::fs::create_dir_all(&workspace).unwrap();
        let key = Key::new(provider, workspace.clone(), &provider::ModelChoice::default(), Default::default(), None);
        let stop = AtomicBool::new(false);
        let started = Instant::now();
        prewarm(binary.clone(), key.clone(), None);
        thread::sleep(Duration::from_millis(50));
        let mut session = None;
        let mut session_id = None;
        for prompt in ["Reply with exactly: ONE", "Reply with exactly: TWO"] {
            let begin = Instant::now();
            let mut answer = String::new();
            let mut first = None;
            run(
                Turn { binary: &binary, key: key.clone(), session: session.as_deref(), prompt, fallback_prompt: prompt, images: &[] },
                &stop,
                &mut |update| match update {
                    Update::Delta(text) => {
                        first.get_or_insert_with(|| begin.elapsed());
                        answer.push_str(&text)
                    }
                    Update::Session(id) => session_id = Some(id),
                    _ => {}
                },
            )
            .expect("turn");
            eprintln!("{} {prompt:?}: first text {:?}, done {:?} → {answer:?}", provider.label(), first, begin.elapsed());
            assert!(!answer.trim().is_empty());
            session = session_id.clone();
        }
        eprintln!("total {:?}", started.elapsed());
        assert_eq!(pool().lock().unwrap().warm.len(), 1, "one warm process reused");
        shutdown();
        assert!(pool().lock().unwrap().warm.is_empty());
        let _ = std::fs::remove_dir_all(workspace);
    }

    #[test]
    #[ignore = "runs the signed-in Cursor agent and uses account quota"]
    fn authenticated_cursor_reuses_warm_agent() {
        live_turns(Provider::Cursor);
    }

    #[test]
    #[ignore = "runs the signed-in Antigravity agent and uses account quota"]
    fn authenticated_antigravity_reuses_warm_agent() {
        live_turns(Provider::Antigravity);
    }
}
