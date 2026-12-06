//! "Miễn phí" provider: a small built-in coding agent that talks to Kilo's
//! public AI Gateway (OpenAI-compatible). Kilo allows unauthenticated calls to
//! its free models (rate limited per IP, ~200 requests/hour), so this provider
//! needs no account, no API key and no CLI.
//!
//! Docs: https://kilo.ai/docs/gateway — free models are routed by the
//! `kilo-auto/free` alias or picked explicitly from the `:free` catalog rows.
//! Free upstreams may log prompts; the UI tells the user so.
//!
//! Map AI runs the tools itself (shell, read/write/edit files, search) in the
//! chat's working folder, keeps the conversation in a local session file and
//! streams replies through the same `Update` events as the CLI agents.

use crate::provider::{Catalog, Model, Update};
use crate::run::Request;
use serde_json::{json, Value};
use std::{
    fs,
    io::{self, BufRead, BufReader, Read},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, OnceLock,
    },
    thread,
    time::{Duration, Instant},
};

pub const API_BASE: &str = "https://api.kilo.ai/api/gateway";
pub const AUTO_MODEL: &str = "kilo-auto/free";
pub const DOCS: &str = "https://kilo.ai/docs/gateway";
pub const PRIVACY: &str = "Dùng model miễn phí qua Kilo AI Gateway, không cần tài khoản. \
Giới hạn khoảng 200 lượt gọi mỗi giờ cho mỗi địa chỉ IP. Nhà cung cấp model miễn phí có thể \
lưu lại nội dung gửi đi để cải thiện dịch vụ, nên đừng gửi mật khẩu, khóa API hay dữ liệu bí mật.";

const MAX_STEPS: usize = 60;
const OUTPUT_LIMIT: usize = 30_000;
const HISTORY_LIMIT: usize = 400_000;
const COMMAND_TIMEOUT: u64 = 120;
const COMMAND_TIMEOUT_MAX: u64 = 900;

fn agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let tls = ureq::tls::TlsConfig::builder()
            .provider(ureq::tls::TlsProvider::Rustls)
            .root_certs(ureq::tls::RootCerts::WebPki)
            .unversioned_rustls_crypto_provider(provider)
            .build();
        ureq::Agent::config_builder()
            .tls_config(tls)
            .http_status_as_error(false)
            .timeout_connect(Some(Duration::from_secs(20)))
            .user_agent(concat!("MapAI/", env!("CARGO_PKG_VERSION")))
            .build()
            .into()
    })
}

/// Shared HTTPS client (also used by the release check).
pub fn http() -> &'static ureq::Agent {
    agent()
}

// ---- catalog ---------------------------------------------------------------

fn is_free(row: &Value) -> bool {
    let price = |key: &str| {
        let value = &row["pricing"][key];
        value
            .as_str()
            .map(str::to_owned)
            .or_else(|| value.as_f64().map(|n| n.to_string()))
            .and_then(|text| text.parse::<f64>().ok())
    };
    price("prompt") == Some(0.0) && price("completion") == Some(0.0)
}

fn supports_tools(row: &Value) -> bool {
    row["supported_parameters"]
        .as_array()
        .is_some_and(|items| items.iter().any(|item| item == "tools"))
}

/// Zero-priced chat models that accept tool calls, auto router first.
pub fn models_from(body: &Value) -> Vec<Model> {
    let mut models = vec![Model {
        id: AUTO_MODEL.into(),
        label: "Tự động (Kilo Auto Free)".into(),
        efforts: Vec::new(),
        default_effort: String::new(),
    }];
    for row in body["data"].as_array().into_iter().flatten() {
        let Some(id) = row["id"].as_str() else { continue };
        if id == AUTO_MODEL || !is_free(row) || !supports_tools(row) {
            continue;
        }
        // Routers other than Kilo's own pick random backends; keep the list explicit.
        if id.contains("/auto") || id == "openrouter/free" {
            continue;
        }
        let label = row["name"].as_str().unwrap_or(id).to_owned();
        models.push(Model {
            id: id.into(),
            label,
            efforts: Vec::new(),
            default_effort: String::new(),
        });
    }
    models
}

pub fn catalog() -> io::Result<Catalog> {
    let mut models = Vec::new();
    if let Ok(mut response) = agent()
        .get(&format!("{API_BASE}/models"))
        .config()
        .timeout_global(Some(Duration::from_secs(20)))
        .build()
        .call()
    {
        if response.status().is_success() {
            if let Ok(body) = response.body_mut().read_json::<Value>() {
                models = models_from(&body);
            }
        }
    }
    if models.is_empty() {
        // Offline catalog: the auto router is always there.
        models = models_from(&Value::Null);
    }
    Ok(Catalog {
        default_model: AUTO_MODEL.into(),
        models,
        email: None,
        signed_in: Some(true),
    })
}

/// Free model ids to rotate to when the chosen one is rate limited.
fn rotation() -> Vec<String> {
    static CACHE: std::sync::Mutex<Option<(Instant, Vec<String>)>> = std::sync::Mutex::new(None);
    let mut slot = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, ids)) = slot.as_ref() {
        if at.elapsed() < Duration::from_secs(600) {
            return ids.clone();
        }
    }
    let ids: Vec<String> = catalog()
        .map(|catalog| catalog.models.into_iter().map(|m| m.id).collect())
        .unwrap_or_default();
    *slot = Some((Instant::now(), ids.clone()));
    ids
}

// ---- sessions --------------------------------------------------------------

fn sessions_dir(root: &Path) -> PathBuf {
    root.join("free-sessions")
}

fn valid_session(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

fn new_session_id() -> String {
    let mut bytes = [0u8; 12];
    let _ = getrandom::getrandom(&mut bytes);
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("free-{hex}")
}

fn load_session(root: &Path, id: &str) -> Option<Vec<Value>> {
    if !valid_session(id) {
        return None;
    }
    let bytes = fs::read(sessions_dir(root).join(format!("{id}.json"))).ok()?;
    serde_json::from_slice::<Vec<Value>>(&bytes).ok()
}

fn save_session(root: &Path, id: &str, messages: &[Value]) {
    let dir = sessions_dir(root);
    if fs::create_dir_all(&dir).is_err() {
        return;
    }
    let _ = crate::provider::private(&dir, 0o700);
    let path = dir.join(format!("{id}.json"));
    let temp = dir.join(format!(".{id}.tmp"));
    if let Ok(bytes) = serde_json::to_vec(messages) {
        if fs::write(&temp, bytes).is_ok() {
            let _ = crate::provider::private(&temp, 0o600);
            let _ = fs::rename(&temp, &path);
        }
    }
}

pub fn delete_session(root: &Path, id: &str) {
    if valid_session(id) {
        let _ = fs::remove_file(sessions_dir(root).join(format!("{id}.json")));
    }
}

/// Keeps the conversation under the context budget: old tool outputs shrink
/// first, then the oldest exchanges go (the system prompt always stays).
fn trim_history(messages: &mut Vec<Value>) {
    let size = |messages: &[Value]| -> usize { messages.iter().map(|m| m.to_string().len()).sum() };
    if size(messages) <= HISTORY_LIMIT {
        return;
    }
    let keep_recent = messages.len().saturating_sub(12);
    for message in messages.iter_mut().take(keep_recent).skip(1) {
        if message["role"] == "tool" {
            if let Some(text) = message["content"].as_str() {
                if text.len() > 2_000 {
                    let short = format!("{}\n…(đã rút gọn)", truncate(text, 2_000));
                    message["content"] = Value::String(short);
                }
            }
        }
    }
    while size(messages) > HISTORY_LIMIT && messages.len() > 4 {
        // Drop from the first user message up to (not including) the next one,
        // so tool calls never lose their results.
        let next_user = messages
            .iter()
            .enumerate()
            .skip(2)
            .find(|(_, m)| m["role"] == "user")
            .map(|(i, _)| i);
        match next_user {
            Some(end) if end > 1 => {
                messages.drain(1..end);
            }
            _ => break,
        }
    }
}

// ---- prompt and tools ------------------------------------------------------

fn system_prompt(workspace: &Path) -> String {
    let os = if cfg!(windows) {
        "Windows (lệnh chạy bằng PowerShell)"
    } else if cfg!(target_os = "macos") {
        "macOS (lệnh chạy bằng /bin/sh)"
    } else {
        "Linux (lệnh chạy bằng /bin/sh)"
    };
    format!(
        "You are Map AI Free, a capable software engineering agent running inside the Map AI desktop app.\n\
         Working directory: {}\nOperating system: {os}\n\n\
         You can use tools to inspect and change files and to run shell commands in the working directory. \
         Prefer reading files before editing them, make focused changes, and verify your work (build, tests) when it makes sense. \
         Use edit_file for small changes and write_file for new files. Do not invent file contents you have not read. \
         When the task is done, reply with a short summary of what you did. \
         Always answer in the same language the user writes in (often Vietnamese). Use Markdown.",
        workspace.display()
    )
}

fn tools() -> Value {
    json!([
        {"type":"function","function":{
            "name":"run_command",
            "description":"Run a shell command in the working directory and return its combined stdout/stderr and exit code. Avoid interactive commands.",
            "parameters":{"type":"object","properties":{
                "command":{"type":"string","description":"The command line to run."},
                "timeout_seconds":{"type":"integer","description":"Optional timeout, default 120, max 900."}
            },"required":["command"]}}},
        {"type":"function","function":{
            "name":"read_file",
            "description":"Read a text file. Returns numbered lines. Use offset/limit for large files.",
            "parameters":{"type":"object","properties":{
                "path":{"type":"string","description":"File path, relative to the working directory or absolute."},
                "offset":{"type":"integer","description":"First line to read (1-based)."},
                "limit":{"type":"integer","description":"Maximum number of lines (default 2000)."}
            },"required":["path"]}}},
        {"type":"function","function":{
            "name":"write_file",
            "description":"Create or overwrite a file with the given content. Parent folders are created.",
            "parameters":{"type":"object","properties":{
                "path":{"type":"string"},
                "content":{"type":"string"}
            },"required":["path","content"]}}},
        {"type":"function","function":{
            "name":"edit_file",
            "description":"Replace an exact text snippet in a file. old_string must match exactly once unless replace_all is true.",
            "parameters":{"type":"object","properties":{
                "path":{"type":"string"},
                "old_string":{"type":"string"},
                "new_string":{"type":"string"},
                "replace_all":{"type":"boolean"}
            },"required":["path","old_string","new_string"]}}},
        {"type":"function","function":{
            "name":"list_dir",
            "description":"List the entries of a directory (folders end with /).",
            "parameters":{"type":"object","properties":{
                "path":{"type":"string","description":"Directory, default is the working directory."}
            }}}},
        {"type":"function","function":{
            "name":"search",
            "description":"Search text files under a folder for a literal string (case-insensitive). Skips .git, node_modules, target and build folders.",
            "parameters":{"type":"object","properties":{
                "pattern":{"type":"string"},
                "path":{"type":"string","description":"Folder or file to search, default is the working directory."}
            },"required":["pattern"]}}}
    ])
}

fn truncate(text: &str, limit: usize) -> &str {
    if text.len() <= limit {
        return text;
    }
    let mut end = limit;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn clip(text: String) -> String {
    if text.len() <= OUTPUT_LIMIT {
        return text;
    }
    let head = truncate(&text, OUTPUT_LIMIT / 2).to_owned();
    let mut start = text.len() - OUTPUT_LIMIT / 2;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    format!(
        "{head}\n…(bỏ bớt {} byte ở giữa)…\n{}",
        text.len() - OUTPUT_LIMIT,
        &text[start..]
    )
}

fn resolve(workspace: &Path, path: &str) -> PathBuf {
    let path = path.trim();
    if path.is_empty() || path == "." {
        return workspace.to_path_buf();
    }
    let candidate = PathBuf::from(path);
    if candidate.is_absolute() {
        candidate
    } else {
        workspace.join(candidate)
    }
}

fn shell(command: &str) -> Command {
    #[cfg(windows)]
    {
        let mut shell = Command::new(crate::platform::system32(
            "WindowsPowerShell\\v1.0\\powershell.exe",
        ));
        shell.args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command", command]);
        shell
    }
    #[cfg(not(windows))]
    {
        let mut shell = Command::new("/bin/sh");
        shell.args(["-c", command]);
        shell
    }
}

fn run_command(workspace: &Path, command: &str, timeout: u64, stop: &AtomicBool) -> String {
    let mut process = shell(command);
    process
        .current_dir(workspace)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    crate::run::add_cli_paths(&mut process, Path::new(""));
    crate::platform::background(&mut process);
    let mut child = match process.spawn() {
        Ok(child) => child,
        Err(error) => return format!("Không chạy được lệnh: {error}"),
    };
    let output = Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
    let readers: Vec<_> = [
        child.stdout.take().map(|s| Box::new(s) as Box<dyn Read + Send>),
        child.stderr.take().map(|s| Box::new(s) as Box<dyn Read + Send>),
    ]
    .into_iter()
    .flatten()
    .map(|mut reader| {
        let output = Arc::clone(&output);
        thread::spawn(move || {
            let mut buffer = [0u8; 8192];
            while let Ok(n) = reader.read(&mut buffer) {
                if n == 0 {
                    break;
                }
                let mut out = output.lock().unwrap_or_else(|e| e.into_inner());
                if out.len() < 4 * OUTPUT_LIMIT {
                    out.extend_from_slice(&buffer[..n]);
                }
            }
        })
    })
    .collect();
    let deadline = Instant::now() + Duration::from_secs(timeout);
    let status = loop {
        if stop.load(Ordering::Acquire) {
            crate::platform::kill_tree(&mut child);
            return "Lệnh bị dừng theo yêu cầu.".into();
        }
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() >= deadline => {
                crate::platform::kill_tree(&mut child);
                break None;
            }
            Ok(None) => thread::sleep(Duration::from_millis(50)),
            Err(error) => return format!("Lỗi khi chờ lệnh: {error}"),
        }
    };
    for reader in readers {
        let _ = reader.join();
    }
    let bytes = output.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let footer = match status {
        Some(status) => match status.code() {
            Some(code) => format!("[exit code {code}]"),
            None => format!("[{status}]"),
        },
        None => format!("[hết thời gian sau {timeout}s, đã dừng lệnh]"),
    };
    clip(format!("{text}\n{footer}"))
}

fn read_file(workspace: &Path, args: &Value) -> String {
    let path = resolve(workspace, args["path"].as_str().unwrap_or_default());
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) => return format!("Không đọc được {}: {error}", path.display()),
    };
    if bytes.iter().take(8000).any(|&b| b == 0) {
        return format!("{} là tệp nhị phân ({} byte).", path.display(), bytes.len());
    }
    let text = String::from_utf8_lossy(&bytes);
    let offset = args["offset"].as_u64().unwrap_or(1).max(1) as usize;
    let limit = args["limit"].as_u64().unwrap_or(2000).clamp(1, 5000) as usize;
    let total = text.lines().count();
    let mut out = String::new();
    for (index, line) in text.lines().enumerate().skip(offset - 1).take(limit) {
        out.push_str(&format!("{:>6}\t{}\n", index + 1, truncate(line, 2000)));
        if out.len() > 3 * OUTPUT_LIMIT {
            out.push_str("…(dừng vì quá dài, hãy đọc tiếp bằng offset)\n");
            break;
        }
    }
    if offset - 1 + limit < total {
        out.push_str(&format!("…(tệp có {total} dòng)\n"));
    }
    if out.is_empty() {
        out = "(tệp rỗng hoặc offset vượt quá số dòng)".into();
    }
    out
}

fn write_file(workspace: &Path, args: &Value) -> String {
    let path = resolve(workspace, args["path"].as_str().unwrap_or_default());
    let content = args["content"].as_str().unwrap_or_default();
    if let Some(parent) = path.parent() {
        if let Err(error) = fs::create_dir_all(parent) {
            return format!("Không tạo được thư mục {}: {error}", parent.display());
        }
    }
    match fs::write(&path, content) {
        Ok(()) => format!("Đã ghi {} ({} byte).", path.display(), content.len()),
        Err(error) => format!("Không ghi được {}: {error}", path.display()),
    }
}

fn edit_file(workspace: &Path, args: &Value) -> String {
    let path = resolve(workspace, args["path"].as_str().unwrap_or_default());
    let old = args["old_string"].as_str().unwrap_or_default();
    let new = args["new_string"].as_str().unwrap_or_default();
    let all = args["replace_all"].as_bool().unwrap_or(false);
    if old.is_empty() {
        return "old_string không được rỗng. Dùng write_file để tạo tệp mới.".into();
    }
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) => return format!("Không đọc được {}: {error}", path.display()),
    };
    let count = text.matches(old).count();
    if count == 0 {
        return format!("Không tìm thấy old_string trong {}. Hãy đọc lại tệp.", path.display());
    }
    if count > 1 && !all {
        return format!(
            "old_string xuất hiện {count} lần trong {}. Thêm ngữ cảnh để duy nhất hoặc đặt replace_all.",
            path.display()
        );
    }
    let updated = if all { text.replace(old, new) } else { text.replacen(old, new, 1) };
    match fs::write(&path, updated) {
        Ok(()) => format!("Đã sửa {} ({count} chỗ).", path.display()),
        Err(error) => format!("Không ghi được {}: {error}", path.display()),
    }
}

fn list_dir(workspace: &Path, args: &Value) -> String {
    let path = resolve(workspace, args["path"].as_str().unwrap_or_default());
    let entries = match fs::read_dir(&path) {
        Ok(entries) => entries,
        Err(error) => return format!("Không mở được {}: {error}", path.display()),
    };
    let mut names: Vec<String> = entries
        .flatten()
        .map(|entry| {
            let mut name = entry.file_name().to_string_lossy().into_owned();
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                name.push('/');
            }
            name
        })
        .collect();
    names.sort();
    let total = names.len();
    names.truncate(500);
    let mut out = names.join("\n");
    if total > 500 {
        out.push_str(&format!("\n…({total} mục)"));
    }
    if out.is_empty() {
        out = "(thư mục rỗng)".into();
    }
    out
}

fn search(workspace: &Path, args: &Value, stop: &AtomicBool) -> String {
    let pattern = args["pattern"].as_str().unwrap_or_default().to_lowercase();
    if pattern.is_empty() {
        return "pattern không được rỗng.".into();
    }
    let start = resolve(workspace, args["path"].as_str().unwrap_or_default());
    let mut stack = vec![start];
    let mut hits = Vec::new();
    let mut scanned = 0usize;
    while let Some(path) = stack.pop() {
        if stop.load(Ordering::Acquire) || hits.len() >= 200 || scanned > 20_000 {
            break;
        }
        if path.is_dir() {
            let skip = path.file_name().and_then(|n| n.to_str()).is_some_and(|name| {
                matches!(name, ".git" | "node_modules" | "target" | "build" | "dist" | ".next" | "__pycache__" | ".venv" | "venv")
            });
            if skip {
                continue;
            }
            if let Ok(entries) = fs::read_dir(&path) {
                stack.extend(entries.flatten().map(|entry| entry.path()));
            }
            continue;
        }
        scanned += 1;
        let Ok(meta) = fs::metadata(&path) else { continue };
        if meta.len() > 2_000_000 {
            continue;
        }
        let Ok(bytes) = fs::read(&path) else { continue };
        if bytes.iter().take(4000).any(|&b| b == 0) {
            continue;
        }
        let text = String::from_utf8_lossy(&bytes);
        for (index, line) in text.lines().enumerate() {
            if line.to_lowercase().contains(&pattern) {
                let shown = path.strip_prefix(workspace).unwrap_or(&path);
                hits.push(format!("{}:{}: {}", shown.display(), index + 1, truncate(line.trim(), 300)));
                if hits.len() >= 200 {
                    break;
                }
            }
        }
    }
    if hits.is_empty() {
        return "Không có kết quả.".into();
    }
    clip(hits.join("\n"))
}

fn describe(name: &str, args: &Value) -> String {
    let field = |key: &str| args[key].as_str().unwrap_or_default().to_owned();
    match name {
        "run_command" => field("command"),
        "read_file" | "write_file" | "edit_file" => field("path"),
        "list_dir" => {
            let path = field("path");
            if path.is_empty() { ".".into() } else { path }
        }
        "search" => field("pattern"),
        _ => String::new(),
    }
}

fn call_tool(workspace: &Path, name: &str, args: &Value, stop: &AtomicBool) -> String {
    match name {
        "run_command" => {
            let command = args["command"].as_str().unwrap_or_default();
            if command.trim().is_empty() {
                return "command không được rỗng.".into();
            }
            let timeout = args["timeout_seconds"]
                .as_u64()
                .unwrap_or(COMMAND_TIMEOUT)
                .clamp(1, COMMAND_TIMEOUT_MAX);
            run_command(workspace, command, timeout, stop)
        }
        "read_file" => read_file(workspace, args),
        "write_file" => write_file(workspace, args),
        "edit_file" => edit_file(workspace, args),
        "list_dir" => list_dir(workspace, args),
        "search" => search(workspace, args, stop),
        other => format!("Công cụ không tồn tại: {other}"),
    }
}

// ---- streaming -------------------------------------------------------------

enum Chunk {
    Text(String),
    Done { message: Value, tokens: u64, model: String },
    Failed { status: u16, message: String },
}

#[derive(Default)]
struct ToolCall {
    id: String,
    name: String,
    arguments: String,
}

/// One streamed completion on a helper thread, so Stop never waits on the network.
fn stream(model: String, messages: Vec<Value>) -> mpsc::Receiver<Chunk> {
    let (send, receive) = mpsc::channel();
    thread::spawn(move || {
        let body = json!({
            "model": model,
            "messages": messages,
            "tools": tools(),
            "tool_choice": "auto",
            "stream": true,
            "stream_options": {"include_usage": true},
        });
        let response = agent()
            .post(&format!("{API_BASE}/chat/completions"))
            .header("Accept", "text/event-stream")
            .config()
            .timeout_recv_body(Some(Duration::from_secs(600)))
            .timeout_recv_response(Some(Duration::from_secs(180)))
            .build()
            .send_json(&body);
        let mut response = match response {
            Ok(response) => response,
            Err(error) => {
                let _ = send.send(Chunk::Failed { status: 0, message: error.to_string() });
                return;
            }
        };
        let status = response.status().as_u16();
        if status >= 400 {
            let text = response
                .body_mut()
                .with_config()
                .limit(64 * 1024)
                .read_to_string()
                .unwrap_or_default();
            let detail = serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|v| {
                    v["error"]["message"]
                        .as_str()
                        .or_else(|| v["message"].as_str())
                        .map(str::to_owned)
                })
                .unwrap_or_else(|| truncate(text.trim(), 300).to_owned());
            let _ = send.send(Chunk::Failed { status, message: detail });
            return;
        }
        let reader = BufReader::new(response.into_body().into_reader());
        let mut content = String::new();
        let mut calls: Vec<ToolCall> = Vec::new();
        let mut tokens = 0u64;
        let mut served_by = model.clone();
        for line in reader.lines() {
            let Ok(line) = line else {
                let _ = send.send(Chunk::Failed { status: 0, message: "Kết nối bị ngắt giữa chừng.".into() });
                return;
            };
            let Some(data) = line.strip_prefix("data:") else { continue };
            let data = data.trim();
            if data == "[DONE]" {
                break;
            }
            let Ok(event) = serde_json::from_str::<Value>(data) else { continue };
            if let Some(message) = event["error"]["message"].as_str() {
                let code = event["error"]["code"].as_u64().unwrap_or(0) as u16;
                let _ = send.send(Chunk::Failed { status: code, message: message.to_owned() });
                return;
            }
            if let Some(name) = event["model"].as_str() {
                served_by = name.to_owned();
            }
            if let Some(total) = event["usage"]["total_tokens"].as_u64() {
                tokens = total;
            }
            let delta = &event["choices"][0]["delta"];
            if let Some(text) = delta["content"].as_str() {
                if !text.is_empty() {
                    content.push_str(text);
                    if send.send(Chunk::Text(text.to_owned())).is_err() {
                        return;
                    }
                }
            }
            for call in delta["tool_calls"].as_array().into_iter().flatten() {
                let index = call["index"].as_u64().unwrap_or(calls.len() as u64) as usize;
                if index >= 64 {
                    continue;
                }
                while calls.len() <= index {
                    calls.push(ToolCall::default());
                }
                let slot = &mut calls[index];
                if let Some(id) = call["id"].as_str() {
                    slot.id = id.to_owned();
                }
                if let Some(name) = call["function"]["name"].as_str() {
                    slot.name.push_str(name);
                }
                if let Some(arguments) = call["function"]["arguments"].as_str() {
                    slot.arguments.push_str(arguments);
                }
            }
        }
        let mut message = json!({"role": "assistant", "content": content});
        let calls: Vec<Value> = calls
            .into_iter()
            .filter(|call| !call.name.is_empty())
            .enumerate()
            .map(|(i, call)| {
                let id = if call.id.is_empty() { format!("call_{i}") } else { call.id };
                let arguments = if call.arguments.trim().is_empty() { "{}".into() } else { call.arguments };
                json!({"id": id, "type": "function", "function": {"name": call.name, "arguments": arguments}})
            })
            .collect();
        if !calls.is_empty() {
            message["tool_calls"] = Value::Array(calls);
        }
        let _ = send.send(Chunk::Done { message, tokens, model: served_by });
    });
    receive
}

fn friendly_error(status: u16, message: &str) -> String {
    match status {
        429 => format!(
            "Model miễn phí đang quá tải hoặc đã hết lượt (giới hạn ~200 lượt/giờ mỗi IP). Thử lại sau ít phút hoặc chọn model khác. ({message})"
        ),
        401 | 403 => format!("Kilo Gateway từ chối yêu cầu: {message}"),
        0 => format!("Không kết nối được Kilo Gateway: {message}"),
        _ => format!("Kilo Gateway lỗi {status}: {message}"),
    }
}

// ---- turn ------------------------------------------------------------------

pub fn run(req: &Request, stop: &AtomicBool, emit: &mut impl FnMut(Update)) -> Result<(), String> {
    if !req.images.is_empty() {
        return Err("Agent miễn phí chưa hỗ trợ gửi ảnh. Hãy gửi lại không kèm ảnh hoặc đổi sang agent khác.".into());
    }
    let (session, mut messages) = match req.session.as_deref().and_then(|id| Some((id, load_session(&req.root, id)?))) {
        Some((id, messages)) if !messages.is_empty() => {
            let mut messages = messages;
            messages[0] = json!({"role": "system", "content": system_prompt(&req.workspace)});
            messages.push(json!({"role": "user", "content": req.prompt}));
            (id.to_owned(), messages)
        }
        _ => (
            new_session_id(),
            vec![
                json!({"role": "system", "content": system_prompt(&req.workspace)}),
                json!({"role": "user", "content": req.fallback_prompt}),
            ],
        ),
    };
    emit(Update::Session(session.clone()));
    let chosen = if req.model.model.is_empty() { AUTO_MODEL.to_owned() } else { req.model.model.clone() };
    let mut model = chosen.clone();
    let mut tried = vec![model.clone()];
    let mut had_text = false;
    let mut tokens = 0u64;
    let mut retries = 0;
    let mut step = 0;
    while step < MAX_STEPS {
        trim_history(&mut messages);
        let receiver = stream(model.clone(), messages.clone());
        let mut started_text = false;
        let outcome = loop {
            if stop.load(Ordering::Acquire) {
                save_session(&req.root, &session, &messages);
                return Err("Đã dừng lượt chạy.".into());
            }
            match receiver.recv_timeout(Duration::from_millis(80)) {
                Ok(Chunk::Text(text)) => {
                    if !started_text && had_text {
                        emit(Update::Delta("\n\n".into()));
                    }
                    started_text = true;
                    had_text = true;
                    emit(Update::Delta(text));
                }
                Ok(done @ Chunk::Done { .. }) => break done,
                Ok(failed @ Chunk::Failed { .. }) => break failed,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    break Chunk::Failed { status: 0, message: "Luồng trả lời kết thúc bất thường.".into() }
                }
            }
        };
        match outcome {
            Chunk::Failed { status, message } => {
                // Free backends are rate limited per model: rotate before giving up.
                let retryable = matches!(status, 0 | 408 | 429 | 500..=599);
                if retryable && !started_text && retries < 4 {
                    retries += 1;
                    if status == 429 || status >= 500 {
                        if let Some(next) = rotation().into_iter().find(|id| !tried.contains(id)) {
                            emit(Update::Tool(format!("{model} đang bận, chuyển sang {next}")));
                            tried.push(next.clone());
                            model = next;
                            continue;
                        }
                    }
                    thread::sleep(Duration::from_millis(1500 * retries as u64));
                    continue;
                }
                save_session(&req.root, &session, &messages);
                if tokens > 0 {
                    emit(Update::Tokens(tokens));
                }
                return Err(friendly_error(status, &message));
            }
            Chunk::Done { message, tokens: used, model: served_by } => {
                tokens += used;
                if step == 0 && served_by != chosen && chosen == AUTO_MODEL {
                    emit(Update::Tool(format!("Model: {served_by}")));
                }
                let calls = message["tool_calls"].as_array().cloned().unwrap_or_default();
                messages.push(message);
                if calls.is_empty() {
                    break;
                }
                for call in calls {
                    if stop.load(Ordering::Acquire) {
                        save_session(&req.root, &session, &messages);
                        return Err("Đã dừng lượt chạy.".into());
                    }
                    let id = call["id"].as_str().unwrap_or_default().to_owned();
                    let name = call["function"]["name"].as_str().unwrap_or_default().to_owned();
                    let raw = call["function"]["arguments"].as_str().unwrap_or("{}");
                    let result = match serde_json::from_str::<Value>(raw) {
                        Ok(args) => {
                            emit(Update::Tool(name.clone()));
                            let detail = describe(&name, &args);
                            if !detail.is_empty() {
                                emit(Update::Tool(detail));
                            }
                            call_tool(&req.workspace, &name, &args, stop)
                        }
                        Err(error) => format!("Tham số JSON không hợp lệ: {error}"),
                    };
                    messages.push(json!({"role": "tool", "tool_call_id": id, "content": result}));
                }
                step += 1;
                retries = 0;
            }
            Chunk::Text(_) => unreachable!(),
        }
    }
    save_session(&req.root, &session, &messages);
    if tokens > 0 {
        emit(Update::Tokens(tokens));
    }
    if !had_text {
        if step >= MAX_STEPS {
            return Err(format!("Agent đã chạy {MAX_STEPS} bước mà chưa xong. Gửi \"tiếp tục\" để làm tiếp."));
        }
        return Err("Model miễn phí không trả lời. Thử lại hoặc chọn model khác.".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_only_free_tool_models_with_auto_first() {
        let body = json!({"data": [
            {"id": "kilo-auto/free", "pricing": {"prompt": "0", "completion": "0"}, "supported_parameters": ["tools"]},
            {"id": "a/free-one:free", "name": "Free One", "pricing": {"prompt": "0", "completion": "0"}, "supported_parameters": ["tools"]},
            {"id": "a/paid", "pricing": {"prompt": "0.000001", "completion": "0.000002"}, "supported_parameters": ["tools"]},
            {"id": "a/notools:free", "pricing": {"prompt": "0", "completion": "0"}, "supported_parameters": []},
            {"id": "kilo-auto/efficient", "pricing": {"prompt": "-1", "completion": "-1"}, "supported_parameters": ["tools"]}
        ]});
        let ids: Vec<_> = models_from(&body).into_iter().map(|m| m.id).collect();
        assert_eq!(ids, ["kilo-auto/free", "a/free-one:free"]);
    }

    #[test]
    fn edits_require_a_unique_match() {
        let dir = std::env::temp_dir().join(format!("mapai-free-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("a.txt"), "x x").unwrap();
        let result = edit_file(&dir, &json!({"path": "a.txt", "old_string": "x", "new_string": "y"}));
        assert!(result.contains("2 lần"));
        let result = edit_file(&dir, &json!({"path": "a.txt", "old_string": "x", "new_string": "y", "replace_all": true}));
        assert!(result.starts_with("Đã sửa"));
        assert_eq!(fs::read_to_string(dir.join("a.txt")).unwrap(), "y y");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn trimming_keeps_system_prompt_and_tool_pairs() {
        let big = "z".repeat(150_000);
        let mut messages = vec![json!({"role": "system", "content": "s"})];
        for _ in 0..5 {
            messages.push(json!({"role": "user", "content": big}));
            messages.push(json!({"role": "assistant", "content": "ok"}));
        }
        trim_history(&mut messages);
        assert_eq!(messages[0]["role"], "system");
        assert_eq!(messages[1]["role"], "user");
        assert!(messages.iter().map(|m| m.to_string().len()).sum::<usize>() <= HISTORY_LIMIT);
    }

    #[test]
    #[ignore = "calls the live Kilo gateway"]
    fn live_turn_writes_a_file() {
        let dir = std::env::temp_dir().join(format!("mapai-free-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let req = Request {
            provider: crate::provider::Provider::Free,
            workspace: dir.clone(),
            profile: String::new(),
            model: Default::default(),
            root: dir.join(".root"),
            session: None,
            prompt: "Create a file named hello.txt containing exactly: xin chao".into(),
            fallback_prompt: "Create a file named hello.txt containing exactly: xin chao".into(),
            images: Vec::new(),
            track_changes: false,
            private_claude: false,
            tools: None,
        };
        let stop = AtomicBool::new(false);
        let mut log = Vec::new();
        let result = run(&req, &stop, &mut |u| log.push(format!("{u:?}")));
        eprintln!("{result:?}\n{}", log.join("\n"));
        result.unwrap();
        assert_eq!(fs::read_to_string(dir.join("hello.txt")).unwrap().trim(), "xin chao");
    }
}
