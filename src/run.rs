use crate::provider::{self, Catalog, Model, ModelChoice, Provider, Update};
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    env,
    io::{self, BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    thread,
    time::{Duration, Instant},
};

/// Turn status after the user pressed Stop, and while a turn runs.
pub const STOPPED: &str = "Đã dừng lượt chạy.";
pub const RUNNING: &str = "Đang chạy";
const POLL: Duration = Duration::from_millis(40);
const LINE_LIMIT: usize = 2 * 1024 * 1024;

pub enum Event {
    Update(Update),
    Files(Vec<crate::file_diff::FileDiff>),
    Done(Result<(), String>),
}

pub struct Request {
    pub provider: Provider,
    pub workspace: PathBuf,
    pub profile: String,
    pub model: ModelChoice,
    pub root: PathBuf,
    pub session: Option<String>,
    pub prompt: String,
    /// Prompt with recent history, for a provider session that cannot be resumed.
    pub fallback_prompt: String,
    pub images: Vec<PathBuf>,
    pub track_changes: bool,
    /// Saved SSH servers / databases as MCP tools for this chat's agent.
    pub tools: Option<crate::tools::Access>,
}

pub struct Run {
    events: Option<mpsc::Receiver<Event>>,
    worker: Option<thread::JoinHandle<()>>,
    stop: Arc<AtomicBool>,
}

impl Run {
    pub fn start(request: Request, wake: impl Fn() + Send + 'static) -> Self {
        let (send, events) = mpsc::sync_channel(128);
        let stop = Arc::new(AtomicBool::new(false));
        let cancelled = Arc::clone(&stop);
        let worker = thread::spawn(move || {
            let workspace = request.track_changes.then(|| request.workspace.clone());
            let before = workspace
                .as_deref()
                .map(|root| crate::file_diff::Snapshot::capture(root, &cancelled));
            let result = execute(request, &cancelled, |event| {
                let _ = send.send(Event::Update(event));
                wake();
            });
            if let Some((before, root)) = before.zip(workspace) {
                let _ = send.send(Event::Files(before.changes(&root)));
            }
            let _ = send.send(Event::Done(result));
            wake();
        });
        Self {
            events: Some(events),
            worker: Some(worker),
            stop,
        }
    }

    pub fn events(&self) -> impl Iterator<Item = Event> + '_ {
        self.events.iter().flat_map(mpsc::Receiver::try_iter)
    }

    pub fn cancel(&self) {
        self.stop.store(true, Ordering::Release);
    }

    pub fn is_cancelling(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub fn simulated() -> (Self, mpsc::Sender<Event>) {
        let (sender, events) = mpsc::channel();
        (
            Self {
                events: Some(events),
                worker: None,
                stop: Arc::new(AtomicBool::new(false)),
            },
            sender,
        )
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        self.cancel();
        self.events.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

enum Pipe {
    Line(Vec<u8>, bool),
}

fn read_pipe(reader: impl Read + Send + 'static, stderr: bool, sender: mpsc::SyncSender<Pipe>) {
    thread::spawn(move || {
        let mut reader = BufReader::new(reader);
        let mut line = Vec::new();
        loop {
            line.clear();
            let Ok(n) = reader
                .by_ref()
                .take(LINE_LIMIT as u64)
                .read_until(b'\n', &mut line)
            else {
                break;
            };
            if n == 0 {
                break;
            }
            if n == LINE_LIMIT && !line.ends_with(b"\n") {
                // Discard the rest without allocating based on agent output size.
                let _ = reader.skip_until(b'\n');
                continue;
            }
            if sender.send(Pipe::Line(line.clone(), stderr)).is_err() {
                break;
            }
        }
    });
}

fn terminate(child: &mut Child) {
    // The CLI starts in its own group, so Stop also reaches its shell commands.
    crate::platform::kill_tree(child);
}

#[cfg(test)]
pub(crate) fn execute_for_test(req: Request, stop: &AtomicBool, emit: impl FnMut(Update)) -> Result<(), String> {
    execute(req, stop, emit)
}

fn execute(req: Request, stop: &AtomicBool, mut emit: impl FnMut(Update)) -> Result<(), String> {
    let provider = req.provider;
    if provider == Provider::Free {
        return crate::free::run(&req, stop, &mut emit);
    }
    let bin = provider.find().ok_or_else(|| {
        format!(
            "Chưa tìm thấy CLI của {}. Mở mục Tài khoản để cài.",
            provider.label()
        )
    })?;
    if provider == Provider::Codex {
        match CodexServer::open(&bin, &req.root, &req.profile, Some(&req.workspace), req.tools.as_ref(), stop) {
            Ok(mut server) => return server.run_turn(&req, &mut emit).map_err(|e| e.to_string()),
            Err(error) if stop.load(Ordering::Acquire) || !req.images.is_empty() => {
                return Err(error.to_string())
            }
            // Old CLI builds may lack a compatible app server. No turn has started yet.
            Err(_) => {}
        }
    }
    if crate::acp::supported(provider) {
        let key = crate::acp::Key::new(
            provider,
            req.workspace.clone(),
            &req.model,
            (req.root.clone(), req.profile.clone()),
            req.tools.clone(),
        );
        let turn = crate::acp::Turn {
            binary: &bin,
            key,
            session: req.session.as_deref(),
            prompt: &req.prompt,
            fallback_prompt: &req.fallback_prompt,
            images: &req.images,
        };
        match crate::acp::run(turn, stop, &mut emit) {
            Ok(()) => return Ok(()),
            Err(Some(error)) => return Err(error),
            // This CLI build has no usable ACP server; nothing was sent yet.
            Err(None) if stop.load(Ordering::Acquire) => return Err(STOPPED.into()),
            Err(None) if !req.images.is_empty() => return Err(format!(
                "Không mở được kết nối gửi ảnh của {}. Hãy kiểm tra hoặc cập nhật CLI rồi thử lại.",
                provider.label()
            )),
            Err(None) => {}
        }
    }
    if let Some(id) = &req.session {
        wait_closed(id);
    }
    let command = cli_command(&req, &bin).map_err(|error| error.to_string())?;
    let stdin = if provider == Provider::Claude {
        // Claude always reads stream-json, so a prestarted process can take the prompt.
        claude_image_message(&req.prompt, &req.images).map_err(|error| error.to_string())?
    } else {
        req.prompt.clone().into_bytes()
    };
    let mut child = match take_spare(&command) {
        Some(child) => child,
        None => {
            let mut command = command;
            command.spawn().map_err(|e| e.to_string())?
        }
    };
    let (send, receive) = mpsc::sync_channel(16);
    read_pipe(
        child.stdout.take().expect("piped stdout"),
        false,
        send.clone(),
    );
    read_pipe(child.stderr.take().expect("piped stderr"), true, send);
    if let Some(mut child_stdin) = child.stdin.take() {
        let input = stdin;
        thread::spawn(move || {
            let _ = child_stdin.write_all(&input);
        });
    }
    let mut had_text = false;
    let mut error = None;
    let mut last_stderr = String::new();
    let mut exited = None;
    let mut pipes_closed = false;
    let mut result_at: Option<Instant> = None;
    let mut usage_reported = false;
    let mut session = req.session.clone();
    loop {
        if stop.load(Ordering::Acquire) {
            terminate(&mut child);
            return Err(STOPPED.into());
        }
        // The final result is complete; do not make the user wait for CLI teardown
        // (measured 0.3–1.4 s). The child is reaped off the turn's thread.
        if exited.is_none() && result_at.is_some_and(|at| at.elapsed() > Duration::from_millis(150))
        {
            let cleanup = provider == Provider::Grok;
            if let Some(id) = &session {
                CLOSING.lock().unwrap().push(id.clone());
            }
            thread::spawn(move || {
                if cleanup {
                    // Cursor leaves a per-workspace worker-server (~250 MB) in its group.
                    terminate(&mut child);
                } else {
                    let _ = child.wait();
                }
                if let Some(id) = session {
                    let mut closing = CLOSING.lock().unwrap();
                    if let Some(index) = closing.iter().position(|open| *open == id) {
                        closing.swap_remove(index);
                    }
                }
            });
            if !had_text {
                let message: String =
                    error.unwrap_or_else(|| "Agent kết thúc mà chưa trả lời.".to_owned());
                return Err(turn_error(provider, &message));
            }
            return error.map_or(Ok(()), |message| Err(turn_error(provider, &message)));
        }
        if !pipes_closed {
            match receive.recv_timeout(POLL) {
                Ok(Pipe::Line(line, true)) => {
                    let line = String::from_utf8_lossy(&line);
                    if !line.trim().is_empty() {
                        last_stderr = line.trim().chars().take(500).collect();
                    }
                }
                Ok(Pipe::Line(line, false)) => {
                    if let Ok(value) = serde_json::from_slice(&line) {
                        if !usage_reported {
                            if let Some(tokens) = crate::usage::cli_tokens(provider, &value, req.session.is_none()) {
                                usage_reported = true;
                                emit(Update::Tokens(tokens));
                            }
                        }
                        for update in provider::parse(provider, &value, had_text) {
                            match &update {
                                Update::Session(id) => session = Some(id.clone()),
                                Update::Delta(text) => {
                                    had_text |= !text.trim().is_empty();
                                }
                                Update::Final(text) => {
                                    had_text |= !text.trim().is_empty();
                                    result_at.get_or_insert_with(Instant::now);
                                }
                                Update::Error(message) => {
                                    error = Some(message.clone());
                                }
                                _ => {}
                            }
                            emit(update);
                        }
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => pipes_closed = true,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        } else {
            thread::sleep(POLL);
        }
        if exited.is_none() {
            match child.try_wait() {
                Ok(Some(status)) => exited = Some((status, Instant::now())),
                Ok(None) => {}
                Err(e) => {
                    terminate(&mut child);
                    return Err(e.to_string());
                }
            }
        }
        if let Some((status, end)) = exited {
            // A descendant may keep stdout open after the CLI exits.
            if !pipes_closed && end.elapsed() < Duration::from_millis(400) {
                continue;
            }
            if provider == Provider::Grok {
                terminate(&mut child);
            }
            if !status.success() || !had_text {
                let missing = |text: &str| text.contains("No conversation found");
                if provider == Provider::Claude
                    && req.session.is_some()
                    && !had_text
                    && (missing(&last_stderr) || error.as_deref().is_some_and(missing))
                {
                    // The CLI cleans up old sessions by itself. Nothing was sent yet.
                    return execute(req.restarted(), stop, emit);
                }
                let message = error
                    .or_else(|| (!last_stderr.is_empty()).then_some(last_stderr))
                    .unwrap_or_else(|| format!("Agent kết thúc ({status}) mà chưa trả lời."));
                return Err(turn_error(provider, &message));
            }
            return error.map_or(Ok(()), |message| Err(turn_error(provider, &message)));
        }
    }
}

impl Request {
    /// The same turn in a new session that starts from the recent history.
    fn restarted(mut self) -> Self {
        self.session = None;
        self.prompt = self.fallback_prompt.clone();
        self
    }
}

/// Sessions whose CLI already answered but may still be writing its last lines.
static CLOSING: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

fn wait_closed(id: &str) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline && CLOSING.lock().unwrap().iter().any(|open| open == id) {
        thread::sleep(POLL);
    }
}

/// Builds the one-shot CLI invocation for a turn (prompt excluded for Claude).
fn cli_command(req: &Request, bin: &Path) -> io::Result<Command> {
    let provider = req.provider;
    let pipe_prompt = matches!(provider, Provider::Claude | Provider::Codex);
    let mut command = crate::platform::cli(bin);
    configure_profile(&mut command, provider, &req.root, &req.profile)?;
    command
        .current_dir(&req.workspace)
        .args(provider::model_args(provider, &req.model))
        .args(provider.args(&req.prompt, req.session.as_deref()))
        .stdin(if pipe_prompt {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if provider == Provider::Claude {
        command.args(["--input-format", "stream-json"]);
        if let Some(tools) = &req.tools {
            command
                .args(tools.claude_args(&req.root)?)
                .env("MCP_TOOL_TIMEOUT", (crate::tools::TOOL_TIMEOUT_SECS * 1000).to_string());
        }
    }
    add_cli_paths(&mut command, bin);
    crate::platform::background(&mut command);
    Ok(command)
}

/// One Claude process started ahead of time (it loads in ~1.2 s, then waits on
/// stdin). Reused only when the next turn's command line is identical.
struct Spare {
    signature: String,
    child: Child,
    started: Instant,
}

static SPARE: std::sync::Mutex<Option<Spare>> = std::sync::Mutex::new(None);
const SPARE_IDLE: Duration = Duration::from_secs(90);

fn take_spare(command: &Command) -> Option<Child> {
    let signature = format!("{command:?}");
    let mut slot = SPARE.lock().unwrap();
    let mut spare = slot.take()?;
    if spare.signature == signature
        && spare.started.elapsed() < SPARE_IDLE
        && matches!(spare.child.try_wait(), Ok(None))
    {
        return Some(spare.child);
    }
    thread::spawn(move || terminate(&mut spare.child));
    None
}

/// Starts Claude for `req` in the background while the user is still typing.
pub fn prewarm_claude(req: Request) {
    thread::spawn(move || {
        let Some(bin) = Provider::Claude.find() else {
            return;
        };
        let Ok(mut command) = cli_command(&req, &bin) else {
            return;
        };
        let signature = format!("{command:?}");
        {
            let slot = SPARE.lock().unwrap();
            if slot.as_ref().is_some_and(|spare| {
                spare.signature == signature && spare.started.elapsed() < SPARE_IDLE
            }) {
                return;
            }
        }
        if let Some(id) = &req.session {
            wait_closed(id);
        }
        let Ok(child) = command.spawn() else { return };
        let old = SPARE.lock().unwrap().replace(Spare {
            signature,
            child,
            started: Instant::now(),
        });
        if let Some(mut old) = old {
            terminate(&mut old.child);
        }
        // Release the spare if it is not used soon.
        thread::sleep(SPARE_IDLE);
        let stale = {
            let mut slot = SPARE.lock().unwrap();
            if slot
                .as_ref()
                .is_some_and(|spare| spare.started.elapsed() >= SPARE_IDLE)
            {
                slot.take()
            } else {
                None
            }
        };
        if let Some(mut stale) = stale {
            terminate(&mut stale.child);
        }
    });
}

pub fn drop_spare() {
    if let Some(mut spare) = SPARE.lock().unwrap().take() {
        terminate(&mut spare.child);
    }
}

pub(crate) fn turn_error(provider: Provider, message: &str) -> String {
    if provider == Provider::Grok && message.contains("--trust") {
        return "Grok (Cursor CLI) từ chối chạy công cụ do chính sách tin cậy của CLI.".into();
    }
    if provider == Provider::Antigravity {
        if message.contains("print timeout") {
            return "Antigravity đã hết thời gian chờ phản hồi. Hãy thử lại hoặc chọn một model Gemini Flash khác.".into();
        }
        if message.contains("headless mode cannot prompt") {
            return "Antigravity từ chối chạy công cụ do chính sách quyền của CLI.".into();
        }
    }
    message.to_owned()
}

fn claude_image_message(prompt: &str, files: &[PathBuf]) -> io::Result<Vec<u8>> {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    let mut blocks = vec![json!({"type":"text","text":prompt})];
    for file in files {
        let data = std::fs::read(file)?;
        blocks.push(json!({"type":"image","source":{"type":"base64","media_type":"image/jpeg","data":STANDARD.encode(data)}}));
    }
    let mut message = serde_json::to_vec(&json!({
        "type":"user","message":{"role":"user","content":blocks},
        "parent_tool_use_id":null,"session_id":""
    }))
    .map_err(io::Error::other)?;
    message.push(b'\n');
    Ok(message)
}

pub(crate) fn add_cli_paths(command: &mut Command, binary: &Path) {
    let mut paths: Vec<PathBuf> = binary.parent().into_iter().map(Path::to_path_buf).collect();
    paths.extend(
        crate::platform::agent_dirs()
            .into_iter()
            .filter(|dir| dir.is_dir()),
    );
    paths.extend(env::split_paths(&env::var_os("PATH").unwrap_or_default()));
    #[cfg(windows)]
    {
        let openssh = crate::platform::system32("OpenSSH");
        if openssh.join("ssh.exe").is_file() && !paths.contains(&openssh) {
            paths.push(openssh);
        }
    }
    if let Ok(path) = env::join_paths(paths) {
        command.env("PATH", path);
    }
}

pub(crate) fn configure_profile(
    command: &mut Command,
    provider: Provider,
    root: &Path,
    profile: &str,
) -> io::Result<()> {
    if let Some(vars) = provider.config(root, profile)? {
        command.envs(vars);
        if !profile.is_empty() {
            command.env_remove(provider.secret_env());
        }
        if provider == Provider::Codex {
            command.args(["-c", "cli_auth_credentials_store=\"file\""]);
        }
        if provider == Provider::Claude {
            command
                .env_remove("ANTHROPIC_AUTH_TOKEN")
                .env_remove("CLAUDE_CODE_OAUTH_TOKEN");
        }
    }
    Ok(())
}

pub fn read_usage(
    root: &Path,
    provider: Provider,
    profile: &str,
) -> io::Result<crate::usage::Report> {
    use crate::usage;
    if provider == Provider::Free {
        return Ok(usage::Report::default());
    }
    let binary = provider
        .find()
        .ok_or_else(|| io::Error::other("Chưa tìm thấy agent."))?;
    if !antigravity_may_be_signed_in(root, provider, profile) {
        return Err(io::Error::other("Hồ sơ này chưa đăng nhập Google."));
    }
    if provider == Provider::Codex {
        let stop = AtomicBool::new(false);
        let mut server = CodexServer::open(&binary, root, profile, None, None, &stop)?;
        let reply = server.request(2, "account/rateLimits/read", json!(null))?;
        return Ok(usage::codex(&reply["result"]));
    }
    let mut command = crate::platform::cli(&binary);
    configure_profile(&mut command, provider, root, profile)?;
    add_cli_paths(&mut command, &binary);
    match provider {
        Provider::Claude => {
            command.args([
                "--print",
                "--no-session-persistence",
                "--output-format",
                "stream-json",
                "--verbose",
                "--permission-mode",
                "plan",
                "/usage",
            ]);
            Ok(usage::claude(&collect_cli_output(&mut command, true)?))
        }
        Provider::Antigravity => {
            command.args([
                "--mode",
                "plan",
                "--print-timeout",
                "8s",
                "--print",
                "/usage",
            ]);
            Ok(usage::antigravity(&collect_cli_output(&mut command, true)?))
        }
        _ => Ok(usage::Report::default()),
    }
}

pub fn catalog(root: &Path, provider: Provider, profile: &str) -> io::Result<Catalog> {
    if provider == Provider::Free {
        return crate::free::catalog();
    }
    let binary = provider
        .find()
        .ok_or_else(|| io::Error::other("Chưa cài CLI."))?;
    if provider == Provider::Codex {
        let stop = AtomicBool::new(false);
        let mut server = CodexServer::open(&binary, root, profile, None, None, &stop)?;
        return server.catalog();
    }
    let mut command = crate::platform::cli(&binary);
    configure_profile(&mut command, provider, root, profile)?;
    add_cli_paths(&mut command, &binary);
    let mut catalog = Catalog::default();
    match provider {
        Provider::Claude => {
            command.args(["auth", "status", "--json"]);
            let metadata = collect_cli_output(&mut command, false)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                .unwrap_or(Value::Null);
            let signed_in = metadata["loggedIn"].as_bool();
            let account_email = metadata["email"].as_str().map(str::to_owned);
            if signed_in == Some(false) {
                return Ok(Catalog {
                    signed_in,
                    ..Catalog::default()
                });
            }
            command = crate::platform::cli(&binary);
            configure_profile(&mut command, provider, root, profile)?;
            add_cli_paths(&mut command, &binary);

            command.args([
                "--print",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--verbose",
                "--no-session-persistence",
                "--permission-mode",
                "plan",
            ]);
            catalog = read_catalog(&mut command, |child, receiver, deadline| {
                writeln!(
                    child.stdin.as_mut().expect("piped stdin"),
                    "{}",
                    json!({
                        "type":"control_request","request_id":"map-ai-models",
                        "request":{"subtype":"initialize"}
                    })
                )?;
                while let Ok(Pipe::Line(line, _)) =
                    receiver.recv_timeout(deadline.saturating_duration_since(Instant::now()))
                {
                    let Ok(msg) = serde_json::from_slice::<Value>(&line) else {
                        continue;
                    };
                    let reply = &msg["response"];
                    if reply["request_id"] != "map-ai-models" {
                        continue;
                    }
                    let data = &reply["response"];
                    let models = data["models"]
                        .as_array()
                        .ok_or_else(|| io::Error::other("Claude CLI chưa trả danh sách model."))?;
                    let email = data["account"]["email"]
                        .as_str()
                        .map(str::to_owned)
                        .or(account_email);
                    return Ok(Catalog {
                        email,
                        signed_in,
                        models: models
                            .iter()
                            .filter_map(|model| {
                                let id = model["value"].as_str()?;
                                if id == "default" {
                                    return None;
                                }
                                Some(Model {
                                    id: id.into(),
                                    label: model["displayName"].as_str().unwrap_or(id).into(),
                                    efforts: model["supportedEffortLevels"]
                                        .as_array()
                                        .into_iter()
                                        .flatten()
                                        .filter_map(Value::as_str)
                                        .map(str::to_owned)
                                        .collect(),
                                    default_effort: String::new(),
                                })
                            })
                            .collect(),
                        ..Catalog::default()
                    });
                }
                Err(io::Error::other(
                    "Claude CLI chưa phản hồi. Hãy kiểm tra đăng nhập hoặc cập nhật CLI.",
                ))
            })?;
        }
        Provider::Free => unreachable!(),
        Provider::Grok | Provider::Antigravity => {
            if provider == Provider::Grok {
                let status = command.args(["status", "--format", "json"]);
                if let Ok(output) = collect_cli_output(status, false) {
                    if let Ok(value) = serde_json::from_slice::<Value>(&output) {
                        catalog.signed_in = value["isAuthenticated"].as_bool();
                        catalog.email = value["email"]
                            .as_str()
                            .or_else(|| value["userInfo"]["email"].as_str())
                            .or_else(|| value["account"]["email"].as_str())
                            .or_else(|| value["user"]["email"].as_str())
                            .map(str::to_owned);
                    }
                }
                if catalog.signed_in == Some(false) {
                    return Ok(catalog);
                }
                command = crate::platform::cli(&binary);
                configure_profile(&mut command, provider, root, profile)?;
                add_cli_paths(&mut command, &binary);
                command.arg("--list-models");
            } else {
                if !antigravity_may_be_signed_in(root, provider, profile) {
                    // A signed-out agy opens a browser on any call; never do that unasked.
                    catalog.signed_in = Some(false);
                    return Ok(catalog);
                }
                if let Ok(report) = read_usage(root, provider, profile) {
                    if report.has_data() {
                        catalog.signed_in = Some(true);
                    }
                }
                catalog.email = provider
                    .home(root, profile)
                    .and_then(|home| antigravity_email(&home));
                command.arg("models");
            }
            let output = collect_cli_output(&mut command, true)?;
            if let Ok(value) = serde_json::from_slice::<Value>(&output) {
                let models = value.as_array().or_else(|| value["models"].as_array());
                catalog.models = models
                    .into_iter()
                    .flatten()
                    .filter_map(|model| {
                        let id = model
                            .as_str()
                            .or_else(|| model["id"].as_str())
                            .or_else(|| model["slug"].as_str())
                            .or_else(|| model["model"].as_str())
                            .or_else(|| model["name"].as_str())?;
                        let label = model["displayName"].as_str().unwrap_or(id);
                        bare_model(id, label)
                    })
                    .collect();
            } else {
                for line in String::from_utf8_lossy(&output).lines() {
                    let line = strip_terminal_colors(line);
                    let line = line.trim().trim_start_matches(['•', '→', '*']).trim_start();
                    if let Some((id, label)) = line
                        .split_once('\t')
                        .or_else(|| line.split_once(" - "))
                        .or_else(|| line.split_once("  "))
                    {
                        if let Some(model) = bare_model(id.trim(), label.trim()) {
                            catalog.models.push(model);
                        }
                    }
                }
            }
        }
        Provider::Codex => unreachable!(),
    }
    if catalog.models.is_empty() {
        return Err(io::Error::other(
            "CLI chưa báo model khả dụng. Hãy đăng nhập hoặc thử lại.",
        ));
    }
    Ok(catalog)
}

/// An extra Antigravity profile counts as signed in once its own logs record a
/// sign-in. The default profile is also isolated in Map AI.
fn antigravity_may_be_signed_in(root: &Path, provider: Provider, profile: &str) -> bool {
    provider != Provider::Antigravity
        || antigravity_email(&provider.profile_path(root, profile)).is_some()
}

/// Antigravity has no command that prints the signed-in account; its own logs
/// record it on every sign-in ("authenticated successfully as …").
fn antigravity_email(home: &Path) -> Option<String> {
    let dir = home.join(".gemini/antigravity-cli/log");
    let mut logs: Vec<_> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .filter_map(|entry| Some((entry.metadata().ok()?.modified().ok()?, entry.path())))
        .collect();
    logs.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, path) in logs.into_iter().take(20) {
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        let text = String::from_utf8_lossy(&bytes);
        let found = ["applyAuthResult: email=", "authenticated successfully as "]
            .iter()
            .filter_map(|marker| {
                text.rfind(marker)
                    .map(|at| (at, &text[at + marker.len()..]))
            })
            .max_by_key(|(at, _)| *at)
            .map(|(_, rest)| {
                rest.split(|c: char| c == ',' || c.is_whitespace())
                    .next()
                    .unwrap_or_default()
                    .to_owned()
            });
        if let Some(email) = found.filter(|email| email.contains('@') && email.len() < 200) {
            return Some(email);
        }
    }
    None
}

fn bare_model(id: &str, label: &str) -> Option<Model> {
    if id.is_empty()
        || !id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_./:".contains(&c))
    {
        return None;
    }
    Some(Model {
        id: id.into(),
        label: label.into(),
        efforts: Vec::new(),
        default_effort: String::new(),
    })
}

fn strip_terminal_colors(line: &str) -> String {
    let mut chars = line.chars();
    let mut text = String::new();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' && chars.next() == Some('[') {
            for code in chars.by_ref() {
                if ('@'..='~').contains(&code) {
                    break;
                }
            }
        } else {
            text.push(c);
        }
    }
    text
}

fn collect_cli_output(command: &mut Command, require_success: bool) -> io::Result<Vec<u8>> {
    read_catalog(command, |child, receiver, deadline| {
        let mut output = Vec::new();
        loop {
            match receiver.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(Pipe::Line(line, _)) if output.len() + line.len() <= LINE_LIMIT => {
                    output.extend(line)
                }
                Ok(_) => return Err(io::Error::other("Phản hồi của agent quá lớn.")),
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    while Instant::now() < deadline {
                        if let Some(status) = child.try_wait()? {
                            return if status.success() || !require_success {
                                Ok(output)
                            } else {
                                Err(io::Error::other("Không lấy được dữ liệu từ agent. Kiểm tra đăng nhập rồi thử lại."))
                            };
                        }
                        thread::sleep(POLL);
                    }
                    break;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => break,
            }
        }
        Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "Agent chưa phản hồi.",
        ))
    })
}

fn read_catalog<T>(
    command: &mut Command,
    read: impl FnOnce(&mut Child, mpsc::Receiver<Pipe>, Instant) -> io::Result<T>,
) -> io::Result<T> {
    let mut child = crate::platform::hidden(command)
        .current_dir(env::temp_dir())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let (send, receive) = mpsc::sync_channel(4);
    read_pipe(child.stdout.take().expect("piped stdout"), false, send);
    let result = read(
        &mut child,
        receive,
        Instant::now() + Duration::from_secs(10),
    );
    let _ = child.kill();
    let _ = child.wait();
    result
}

pub fn browser_auth(
    root: &Path,
    provider: Provider,
    profile: &str,
    logout: bool,
    stop: &AtomicBool,
    codes: mpsc::Receiver<String>,
) -> io::Result<()> {
    if provider == Provider::Codex {
        return codex_sign_in(root, profile, logout, stop);
    }
    let binary = provider
        .find()
        .ok_or_else(|| io::Error::other("Chưa tìm thấy agent."))?;
    let mut command = crate::platform::cli(&binary);
    configure_profile(&mut command, provider, root, profile)?;
    add_cli_paths(&mut command, &binary);
    command.current_dir(env::temp_dir());
    let deadline = Instant::now() + Duration::from_secs(300);
    if provider == Provider::Antigravity {
        if logout {
            return Err(io::Error::other(
                "Antigravity chưa cung cấp đăng xuất từ trình tích hợp.",
            ));
        }
        command.arg("acp");
        let mut server = CodexServer::spawn(command, stop)?;
        let result = server.acp_request(
            1,
            "initialize",
            json!({
                "protocolVersion":1, "clientCapabilities":{},
                "clientInfo":{"name":"map-ai","version":env!("CARGO_PKG_VERSION")}
            }),
            Instant::now() + Duration::from_secs(10),
        )?;
        if !result["authMethods"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|item| item["id"] == "oauth-personal")
        {
            return Err(io::Error::other(
                "Phiên bản Antigravity này chưa hỗ trợ đăng nhập Google qua trình duyệt.",
            ));
        }
        server.acp_request(
            2,
            "authenticate",
            json!({"methodId":"oauth-personal"}),
            deadline,
        )?;
        if stop.load(Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "Đã hủy xác thực.",
            ));
        }
        if read_usage(root, provider, profile).is_ok_and(|report| report.has_data()) {
            return Ok(());
        }
        return Err(io::Error::other("Google chưa cung cấp hạn mức để xác nhận kết nối. Kiểm tra tài khoản trong Antigravity rồi thử lại."));
    }

    command
        .args(provider.auth(logout))
        .env_remove("NO_OPEN_BROWSER")
        .env_remove("BROWSER")
        .stdin(if provider == Provider::Claude && !logout {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    crate::platform::background(&mut command);
    let mut child = command.spawn()?;
    let result = (|| loop {
        if let Some(status) = child.try_wait()? {
            return if status.success() {
                Ok(())
            } else {
                Err(io::Error::other(format!(
                    "{} chưa hoàn tất xác thực. Hãy thử đăng nhập lại.",
                    provider.label()
                )))
            };
        }
        if stop.load(Ordering::Acquire) || Instant::now() >= deadline {
            return Err(io::Error::other(
                "Phiên đăng nhập đã kết thúc. Hãy thử lại.",
            ));
        }
        if let (Some(input), Ok(code)) = (child.stdin.as_mut(), codes.try_recv()) {
            writeln!(input, "{code}")?;
            input.flush()?;
        }
        thread::sleep(Duration::from_millis(100));
    })();
    if result.is_err() && child.try_wait().ok().flatten().is_none() {
        terminate(&mut child);
    }
    result
}

fn codex_sign_in(root: &Path, profile: &str, logout: bool, stop: &AtomicBool) -> io::Result<()> {
    let binary = Provider::Codex
        .find()
        .ok_or_else(|| io::Error::other("Chưa cài Codex CLI."))?;
    let mut server = CodexServer::open(&binary, root, profile, None, None, stop)?;
    if logout {
        server.request(2, "account/logout", json!(null))?;
        return Ok(());
    }
    let reply = server.request(2, "account/login/start", json!({"type":"chatgpt"}))?;
    let login = &reply["result"];
    let url = login["authUrl"]
        .as_str()
        .filter(|url| {
            url.starts_with("https://auth.openai.com/") || url.starts_with("https://chatgpt.com/")
        })
        .ok_or_else(|| io::Error::other("Codex không trả về trang đăng nhập ChatGPT."))?;
    let id = login["loginId"]
        .as_str()
        .ok_or_else(|| io::Error::other("Thiếu mã phiên đăng nhập."))?;
    crate::platform::open(url).map_err(|_| io::Error::other("Không mở được trình duyệt."))?;
    let deadline = Instant::now() + Duration::from_secs(300);
    loop {
        let event = server.next(Some(deadline))?;
        let status = &event["params"];
        if event["method"] != "account/login/completed" || status["loginId"] != id {
            continue;
        }
        if status["success"] == true {
            return Ok(());
        }
        return Err(io::Error::other(
            "Codex chưa xác thực được tài khoản. Hãy thử lại.",
        ));
    }
}

#[derive(Clone, Copy)]
pub enum Picker {
    Project,
    File,
    Folder,
    /// Private SSH key: hidden files shown, opens in ~/.ssh.
    SshKey,
}

#[cfg(target_os = "macos")]
pub fn choose_path(kind: Picker, finish: impl Fn(io::Result<Option<PathBuf>>) + 'static) {
    use block2::RcBlock;
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSModalResponse, NSModalResponseOK, NSOpenPanel};
    use objc2_foundation::NSString;

    let Some(main) = MainThreadMarker::new() else {
        finish(Err(io::Error::other("Không mở được hộp chọn tệp.")));
        return;
    };
    let panel = NSOpenPanel::openPanel(main);
    let file = matches!(kind, Picker::File | Picker::SshKey);
    panel.setCanChooseFiles(file);
    panel.setCanChooseDirectories(!file);
    panel.setAllowsMultipleSelection(false);
    if matches!(kind, Picker::SshKey) {
        panel.setShowsHiddenFiles(true);
        if let Some(ssh) = crate::platform::home().map(|home| home.join(".ssh")) {
            if ssh.is_dir() {
                let url = objc2_foundation::NSURL::fileURLWithPath(&NSString::from_str(
                    &ssh.to_string_lossy(),
                ));
                panel.setDirectoryURL(Some(&url));
            }
        }
    }
    panel.setMessage(Some(&NSString::from_str(match kind {
        Picker::Project => "Chọn thư mục làm việc cho agent",
        Picker::File => "Chọn tệp để đính kèm đường dẫn",
        Picker::Folder => "Chọn thư mục để đính kèm đường dẫn",
        Picker::SshKey => "Chọn tệp khoá SSH riêng tư (ví dụ id_ed25519)",
    })));
    let selection = panel.clone();
    let completion = RcBlock::new(move |result: NSModalResponse| {
        let path = if result == NSModalResponseOK {
            selection
                .URL()
                .and_then(|url| url.path())
                .map(|path| PathBuf::from(path.to_string()))
        } else {
            None
        };
        finish(Ok(path));
    });
    panel.beginWithCompletionHandler(&completion);
}

/// Native "Save as" panel; `finish` gets the chosen path (or None).
#[cfg(target_os = "macos")]
pub fn save_path(title: &str, file_name: &str, finish: impl Fn(io::Result<Option<PathBuf>>) + 'static) {
    use block2::RcBlock;
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSModalResponse, NSModalResponseOK, NSSavePanel};
    use objc2_foundation::NSString;

    let Some(main) = MainThreadMarker::new() else {
        finish(Err(io::Error::other("Không mở được hộp lưu tệp.")));
        return;
    };
    let panel = NSSavePanel::savePanel(main);
    panel.setMessage(Some(&NSString::from_str(title)));
    panel.setNameFieldStringValue(&NSString::from_str(file_name));
    panel.setCanCreateDirectories(true);
    let selection = panel.clone();
    let completion = RcBlock::new(move |result: NSModalResponse| {
        let path = if result == NSModalResponseOK {
            selection.URL().and_then(|url| url.path()).map(|path| PathBuf::from(path.to_string()))
        } else {
            None
        };
        finish(Ok(path));
    });
    panel.beginWithCompletionHandler(&completion);
}

#[cfg(windows)]
pub fn save_path(title: &str, file_name: &str, finish: impl Fn(io::Result<Option<PathBuf>>) + Send + 'static) {
    let title = title.to_owned();
    let file_name = file_name.to_owned();
    thread::spawn(move || {
        let mut dialog = rfd::FileDialog::new().set_title(title).set_file_name(&file_name);
        if let Some(ext) = Path::new(&file_name)
            .extension()
            .and_then(|e| e.to_str())
            .filter(|e| !e.is_empty())
        {
            dialog = dialog.add_filter(ext.to_ascii_uppercase(), &[ext]);
        }
        let path = dialog.save_file();
        finish(Ok(path));
    });
}

/// Native Windows file dialog. It is modal on its own thread so the UI keeps
/// drawing; the result arrives through `finish`.
#[cfg(windows)]
pub fn choose_path(kind: Picker, finish: impl Fn(io::Result<Option<PathBuf>>) + Send + 'static) {
    thread::spawn(move || {
        let mut dialog = rfd::FileDialog::new().set_title(match kind {
            Picker::Project => "Chọn thư mục làm việc cho agent",
            Picker::File => "Chọn tệp để đính kèm đường dẫn",
            Picker::Folder => "Chọn thư mục để đính kèm đường dẫn",
            Picker::SshKey => "Chọn tệp khoá SSH riêng tư (ví dụ id_ed25519)",
        });
        if matches!(kind, Picker::SshKey) {
            if let Some(ssh) = crate::platform::home().map(|home| home.join(".ssh")) {
                if ssh.is_dir() {
                    dialog = dialog.set_directory(ssh);
                }
            }
        }
        let path = match kind {
            Picker::File | Picker::SshKey => dialog.pick_file(),
            Picker::Project | Picker::Folder => dialog.pick_folder(),
        };
        finish(Ok(path));
    });
}

struct CodexServer<'a> {
    child: Child,
    input: ChildStdin,
    receiver: mpsc::Receiver<Pipe>,
    stop: &'a AtomicBool,
}

impl<'a> CodexServer<'a> {
    fn open(
        binary: &Path,
        root: &Path,
        profile: &str,
        workspace: Option<&Path>,
        tools: Option<&crate::tools::Access>,
        stop: &'a AtomicBool,
    ) -> io::Result<Self> {
        let mut command = crate::platform::cli(binary);
        configure_profile(&mut command, Provider::Codex, root, profile)?;
        if let Some(tools) = tools {
            command.args(tools.codex_args());
        }
        command.arg("app-server");
        if let Some(workspace) = workspace {
            command.current_dir(workspace);
        }
        add_cli_paths(&mut command, binary);
        let mut server = Self::spawn(command, stop)?;
        server.request(1, "initialize", json!({
            "clientInfo": {"name":"map_ai","version":env!("CARGO_PKG_VERSION")},
            "capabilities": {"optOutNotificationMethods": [
                "item/commandExecution/outputDelta", "item/reasoning/textDelta", "item/reasoning/summaryTextDelta"
            ]}
        }))?;
        server.send(json!({"method":"initialized"}))?;
        Ok(server)
    }

    fn spawn(mut command: Command, stop: &'a AtomicBool) -> io::Result<Self> {
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        crate::platform::background(&mut command);
        let mut child = command.spawn()?;
        let input = child.stdin.take().expect("piped stdin");
        let (sender, receiver) = mpsc::sync_channel(16);
        read_pipe(child.stdout.take().expect("piped stdout"), false, sender);
        Ok(Self {
            child,
            input,
            receiver,
            stop,
        })
    }

    fn acp_request(
        &mut self,
        id: u64,
        method: &str,
        params: Value,
        deadline: Instant,
    ) -> io::Result<Value> {
        self.send(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))?;
        loop {
            let message = self.next(Some(deadline))?;
            if message["id"].as_u64() == Some(id) {
                return Self::response(&message).cloned();
            }
        }
    }

    fn send(&mut self, value: Value) -> io::Result<()> {
        writeln!(self.input, "{value}")
    }

    fn next(&mut self, deadline: Option<Instant>) -> io::Result<Value> {
        loop {
            if self.stop.load(Ordering::Acquire) {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    STOPPED,
                ));
            }
            if deadline.is_some_and(|time| Instant::now() >= time) {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Codex không phản hồi kịp.",
                ));
            }
            match self.receiver.recv_timeout(POLL) {
                Ok(Pipe::Line(line, _)) => {
                    if let Ok(message) = serde_json::from_slice::<Value>(&line) {
                        if message.get("id").is_some() && message.get("method").is_some() {
                            // This client does not answer interactive prompts or grant extra approvals.
                            let mut reply = json!({"id":message["id"],"error":{"code":-32601,"message":"Interactive client request unavailable"}});
                            if message["jsonrpc"] == "2.0" {
                                reply["jsonrpc"] = json!("2.0");
                            }
                            self.send(reply)?;
                        } else {
                            return Ok(message);
                        }
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "Codex đã đóng kết nối.",
                    ));
                }
            }
        }
    }

    fn response(message: &Value) -> io::Result<&Value> {
        if let Some(reason) = message["error"]["message"].as_str() {
            Err(io::Error::other(reason.to_owned()))
        } else {
            message
                .get("result")
                .ok_or_else(|| io::Error::other("Codex không xác nhận kết quả."))
        }
    }

    fn request(&mut self, id: u64, method: &str, params: Value) -> io::Result<Value> {
        self.request_within(id, method, params, Duration::from_secs(8))
    }

    fn request_within(&mut self, id: u64, method: &str, params: Value, limit: Duration) -> io::Result<Value> {
        self.send(json!({"id":id,"method":method,"params":params}))?;
        let deadline = Instant::now() + limit;
        loop {
            let message = self.next(Some(deadline))?;
            if message["id"].as_u64() == Some(id) {
                Self::response(&message)?;
                return Ok(message);
            }
        }
    }

    fn catalog(&mut self) -> io::Result<Catalog> {
        let reply = self.request(2, "account/read", json!({"refreshToken":false}))?;
        let account = &reply["result"]["account"];
        let signed_in = account["type"].as_str().is_some();
        let mut catalog = Catalog {
            email: account["email"].as_str().map(str::to_owned),
            signed_in: Some(signed_in),
            ..Catalog::default()
        };
        if !signed_in {
            return Ok(catalog);
        }
        let mut cursor = Value::Null;
        for id in 3..8 {
            let reply = self.request(
                id,
                "model/list",
                json!({
                    "limit":100, "includeHidden":false, "cursor":cursor,
                }),
            )?;
            let result = &reply["result"];
            for entry in result["data"].as_array().into_iter().flatten() {
                let Some(id) = entry["model"].as_str() else {
                    continue;
                };
                if entry["hidden"] == true || catalog.models.iter().any(|m| m.id == id) {
                    continue;
                }
                if entry["isDefault"] == true {
                    catalog.default_model = id.into();
                }
                catalog.models.push(Model {
                    id: id.into(),
                    label: entry["displayName"].as_str().unwrap_or(id).into(),
                    efforts: entry["supportedReasoningEfforts"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|option| option["reasoningEffort"].as_str())
                        .map(str::to_owned)
                        .collect(),
                    default_effort: entry["defaultReasoningEffort"]
                        .as_str()
                        .unwrap_or_default()
                        .into(),
                });
            }
            cursor = result["nextCursor"].clone();
            if cursor.is_null() {
                break;
            }
        }
        Ok(catalog)
    }

    fn run_turn(&mut self, req: &Request, emit: &mut impl FnMut(Update)) -> io::Result<()> {
        let mut params = json!({
            "cwd": req.workspace,
            "approvalPolicy": "never",
            "sandbox": "danger-full-access"
        });
        let mut resumed = None;
        if let Some(id) = &req.session {
            let mut params = params.clone();
            params["threadId"] = json!(id);
            params["excludeTurns"] = json!(true);
            // A long thread takes a while to load.
            match self.request_within(2, "thread/resume", params, Duration::from_secs(30)) {
                Ok(thread) => resumed = Some(thread),
                Err(error) if self.stop.load(Ordering::Acquire) => return Err(error),
                // The thread is gone. No turn has started, so use the history instead.
                Err(_) => {}
            }
        }
        let continued = resumed.is_some();
        let thread = match resumed {
            Some(thread) => thread,
            None => {
                params["serviceName"] = json!("map_ai");
                self.request(4, "thread/start", params)?
            }
        };
        let prompt = if req.session.is_some() && !continued { &req.fallback_prompt } else { &req.prompt };
        let thread_id = thread["result"]["thread"]["id"]
            .as_str()
            .ok_or_else(|| io::Error::other("Codex không trả về mã phiên."))?;
        emit(Update::Session(thread_id.into()));
        let mut input = vec![json!({"type":"text","text":prompt,"text_elements":[]})];
        input.extend(
            req.images
                .iter()
                .map(|image| json!({"type":"localImage","path":image})),
        );
        let mut turn_params = json!({"threadId":thread_id,"input":input});
        if !req.model.model.is_empty() {
            turn_params["model"] = json!(req.model.model);
        }
        if !req.model.effort.is_empty() {
            turn_params["effort"] = json!(req.model.effort);
        }
        self.send(json!({"id":3,"method":"turn/start","params":turn_params}))?;

        let mut text_items = HashSet::new();
        let mut token_counter = crate::usage::CodexTokens::new(continued);
        let mut turn_id = None;
        let turn_start_deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let message = self.next(turn_id.is_none().then_some(turn_start_deadline))?;
            if message["id"].as_u64() == Some(3) {
                let result = Self::response(&message)?;
                turn_id = result["turn"]["id"].as_str().map(str::to_owned);
                continue;
            }
            let event = &message["params"];
            if event["threadId"].as_str() != Some(thread_id)
                || turn_id
                    .as_ref()
                    .zip(event["turnId"].as_str())
                    .is_some_and(|(id, event_id)| id != event_id)
            {
                continue;
            }
            let item = &event["item"];
            match message["method"].as_str().unwrap_or_default() {
                "thread/tokenUsage/updated" if event["turnId"].is_string() => {
                    if let Some(tokens) = token_counter.observe(&event["tokenUsage"]) {
                        emit(Update::Tokens(tokens));
                    }
                    let last = &event["tokenUsage"]["last"];
                    if let (Some(input), Some(output)) = (last["inputTokens"].as_u64(), last["outputTokens"].as_u64()) {
                        emit(Update::Context(input.saturating_add(output)));
                    }
                }
                "item/agentMessage/delta" => {
                    if let (Some(id), Some(text)) =
                        (event["itemId"].as_str(), event["delta"].as_str())
                    {
                        Self::emit_text(&mut text_items, id, text, emit);
                    }
                }
                "item/started" => match item["type"].as_str() {
                    Some("commandExecution") => {
                        if let Some(command) = item["command"].as_str() {
                            emit(Update::Tool(command.into()));
                        }
                    }
                    Some("webSearch") => {
                        if let Some(query) = item["query"].as_str().filter(|text| !text.is_empty())
                        {
                            emit(Update::Tool(format!("Tìm kiếm web · {query}")));
                        }
                    }
                    _ => {}
                },
                "item/completed" => match item["type"].as_str() {
                    Some("agentMessage") => {
                        if let (Some(id), Some(text)) = (item["id"].as_str(), item["text"].as_str())
                        {
                            if !text_items.contains(id) {
                                Self::emit_text(&mut text_items, id, text, emit);
                            }
                        }
                    }
                    Some("fileChange") => {
                        for change in item["changes"].as_array().into_iter().flatten() {
                            if let Some(path) = change["path"].as_str() {
                                emit(Update::Tool(path.into()));
                            }
                        }
                    }
                    _ => {}
                },
                "turn/completed" => {
                    let turn = &event["turn"];
                    if turn_id
                        .as_ref()
                        .is_some_and(|id| turn["id"].as_str() != Some(id.as_str()))
                    {
                        continue;
                    }
                    return match turn["status"].as_str() {
                        Some("completed") if !text_items.is_empty() => Ok(()),
                        Some("interrupted") => Err(io::Error::new(
                            io::ErrorKind::Interrupted,
                            STOPPED,
                        )),
                        _ => Err(io::Error::other(
                            turn["error"]["message"]
                                .as_str()
                                .unwrap_or("Codex kết thúc mà chưa trả lời.")
                                .to_owned(),
                        )),
                    };
                }
                _ => {}
            }
        }
    }

    fn emit_text(items: &mut HashSet<String>, id: &str, text: &str, emit: &mut impl FnMut(Update)) {
        if text.is_empty() {
            return;
        }
        if !items.contains(id) {
            if !items.is_empty() {
                emit(Update::Delta("\n\n".into()));
            }
            items.insert(id.into());
        }
        emit(Update::Delta(text.into()));
    }
}

impl Drop for CodexServer<'_> {
    fn drop(&mut self) {
        if self.stop.load(Ordering::Acquire) {
            terminate(&mut self.child);
        } else {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

/// Removes what Claude Code stored for one session, in every project folder.
pub fn delete_claude_session(root: &Path, profile: &str, id: &str) -> io::Result<()> {
    // The ID becomes part of a path that is deleted.
    if id.len() < 32 || !id.bytes().all(|byte| byte.is_ascii_hexdigit() || byte == b'-') {
        return Err(io::Error::other("Mã phiên Claude không hợp lệ."));
    }
    let home = if profile.is_empty() {
        match env::var_os("CLAUDE_CONFIG_DIR") {
            Some(dir) => PathBuf::from(dir),
            None => crate::platform::home()
                .ok_or_else(|| io::Error::other("Không tìm thấy thư mục người dùng."))?
                .join(".claude"),
        }
    } else {
        Provider::Claude.profile_path(root, profile)
    };
    let mut targets: Vec<PathBuf> = ["file-history", "session-env", "tasks"]
        .iter()
        .map(|folder| home.join(folder).join(id))
        .collect();
    targets.push(home.join("debug").join(format!("{id}.txt")));
    for project in std::fs::read_dir(home.join("projects")).into_iter().flatten().flatten() {
        targets.push(project.path().join(format!("{id}.jsonl")));
        targets.push(project.path().join(id));
    }
    for target in targets {
        let removed = if target.is_dir() {
            std::fs::remove_dir_all(&target)
        } else {
            std::fs::remove_file(&target)
        };
        match removed {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
    }
    Ok(())
}

pub fn delete_codex_thread(root: &Path, profile: &str, thread: &str) -> io::Result<()> {
    let binary = Provider::Codex
        .find()
        .ok_or_else(|| io::Error::other("Chưa tìm thấy Codex CLI."))?;
    let stop = AtomicBool::new(false);
    let mut server = CodexServer::open(&binary, root, profile, None, None, &stop)?;
    match server.request(2, "thread/delete", json!({"threadId":thread})) {
        // Already deleted, for example from the Codex app.
        Err(error) if !error.to_string().contains("no rollout found") => Err(error),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_stream_keeps_text_and_image_in_one_message() {
        let path = env::temp_dir().join(format!("mapai-image-input-{}", std::process::id()));
        std::fs::write(&path, [1, 2, 3]).unwrap();
        let data = claude_image_message("Ảnh gì đây?", &[path.clone()]).unwrap();
        std::fs::remove_file(path).unwrap();
        let message: Value = serde_json::from_slice(&data).unwrap();
        assert_eq!(message["type"], "user");
        let content = &message["message"]["content"];
        assert_eq!(content[0]["text"], "Ảnh gì đây?");
        assert_eq!(content[1]["source"]["media_type"], "image/jpeg");
        assert_eq!(content[1]["source"]["data"], "AQID");
    }

    #[test]
    #[ignore = "runs against the authenticated Codex CLI and uses its account quota"]
    fn authenticated_codex_edits_in_an_ephemeral_thread() {
        let project = env::temp_dir().join(format!("mach-codex-test-{}", std::process::id()));
        fs_setup(&project);
        let mut answer = String::new();
        let stop = AtomicBool::new(false);
        execute(Request {
            provider: Provider::Codex, workspace: project.clone(), root: project.clone(),
            profile: String::new(), model: ModelChoice::default(), session: None, track_changes: true, images: Vec::new(), fallback_prompt: String::new(), tools: None,
            prompt: "In this empty test workspace only, use terminal commands to create proof.txt containing exactly MACH-READY followed by a newline. Then use the terminal to read it back and report the result. Do not touch any other paths.".into(),
        }, &stop, |event| match event {
            Update::Delta(text) => answer.push_str(&text),
            _ => {}
        }).expect("Codex edit");
        assert_eq!(
            std::fs::read_to_string(project.join("proof.txt")).unwrap(),
            "MACH-READY\n"
        );
        assert!(!answer.trim().is_empty());
    }

    #[test]
    #[ignore = "runs against the authenticated Claude Code CLI and uses its account quota"]
    fn authenticated_claude_edits_and_resumes() {
        let project = env::temp_dir().join(format!("mapai-claude-test-{}", std::process::id()));
        fs_setup(&project);
        let stop = AtomicBool::new(false);
        let request = |session, track_changes, prompt: &str| Request {
            provider: Provider::Claude,
            workspace: project.clone(),
            root: project.clone(),
            profile: String::new(),
            model: ModelChoice::default(),
            session,
            track_changes,
            images: Vec::new(),
            fallback_prompt: String::new(),
            prompt: prompt.into(),
            tools: None,
        };
        let mut session = None;
        let mut answer = String::new();
        execute(
            request(None, true, "Use the Write tool in this test directory to create proof.txt containing the exact text MAPAI-CLAUDE-READY followed by one newline. Then reply with the marker. Do not access other files."),
            &stop,
            |event| match event {
                Update::Session(id) => session = Some(id),
                Update::Delta(text) | Update::Final(text) => answer.push_str(&text),
                _ => {}
            },
        )
        .expect("Claude edit");
        assert_eq!(
            std::fs::read_to_string(project.join("proof.txt")).unwrap(),
            "MAPAI-CLAUDE-READY\n"
        );
        assert!(answer.contains("MAPAI-CLAUDE-READY"), "{answer}");
        answer.clear();
        execute(
            request(
                Some(session.expect("Claude session id")),
                false,
                "Reply with the exact marker from our last turn, one line only.",
            ),
            &stop,
            |event| {
                if let Update::Delta(text) | Update::Final(text) = event {
                    answer.push_str(&text);
                }
            },
        )
        .expect("Claude resume");
        assert!(answer.contains("MAPAI-CLAUDE-READY"), "{answer}");
    }

    #[test]
    fn deleting_a_claude_session_leaves_the_others() {
        let root = env::temp_dir().join(format!("mapai-claude-delete-{}", std::process::id()));
        let home = Provider::Claude.profile_path(&root, "phu");
        let (id, other) = ("1e24c8a7-d3d1-406b-838a-6ab2514196fd", "2e24c8a7-d3d1-406b-838a-6ab2514196fd");
        for id in [id, other] {
            std::fs::create_dir_all(home.join("projects/p").join(id).join("tool-results")).unwrap();
            std::fs::create_dir_all(home.join("file-history").join(id)).unwrap();
            std::fs::write(home.join("projects/p").join(format!("{id}.jsonl")), "x").unwrap();
        }
        assert!(delete_claude_session(&root, "phu", "../../../../../../../../../../secret").is_err());
        delete_claude_session(&root, "phu", id).unwrap();
        delete_claude_session(&root, "phu", id).expect("already gone");
        let names = |dir: &str| -> Vec<_> {
            let mut names: Vec<_> = std::fs::read_dir(home.join(dir)).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
            names.sort();
            names
        };
        assert_eq!(names("projects/p"), [other.to_owned(), format!("{other}.jsonl")]);
        assert_eq!(names("file-history"), [other]);
        std::fs::remove_dir_all(root).unwrap();
    }

    /// Continue, lose the session, stop mid-turn, delete: against the real CLI.
    fn live_session(provider: Provider, model: &str) {
        let project = env::temp_dir().join(format!("mapai-live-{}-{}", provider.executable(), std::process::id()));
        fs_setup(&project);
        let turn = |session: Option<String>, prompt: &str, fallback: &str, stop_early: bool| {
            let stop = AtomicBool::new(false);
            let (mut id, mut answer, mut context, mut tokens) = (None, String::new(), 0, 0);
            let started = Instant::now();
            let result = execute(
                Request {
                    provider, workspace: project.clone(), root: project.clone(), profile: String::new(),
                    model: ModelChoice { model: model.into(), effort: String::new() },
                    session, prompt: prompt.into(), fallback_prompt: fallback.into(),
                    images: Vec::new(), track_changes: false, tools: None,
                },
                &stop,
                |event| match event {
                    Update::Session(new) => id = Some(new),
                    Update::Delta(text) => {
                        answer.push_str(&text);
                        if stop_early { stop.store(true, Ordering::Release); }
                    }
                    Update::Context(n) => context = n,
                    Update::Tokens(n) => tokens = n,
                    _ => {}
                },
            );
            eprintln!("{provider:?} {:.1}s context={context} tokens={tokens} {result:?} {answer:?}", started.elapsed().as_secs_f32());
            (id.expect("session id"), answer, context, result)
        };
        let (first, _, context, result) = turn(None, "Remember the word MANGO-77. Do not use tools or save memories. Reply OK.", "", false);
        result.unwrap();
        assert!(context > 0);
        // Immediately, like a queued message.
        let (second, answer, _, result) = turn(Some(first.clone()), "Which word? Reply with it only.", "FALLBACK", false);
        result.unwrap();
        assert_eq!(first, second);
        assert!(answer.contains("MANGO-77"));
        let (_, _, _, result) = turn(Some(first.clone()), "Count from 1 to 300 in words. No tools.", "FALLBACK", true);
        assert_eq!(result.unwrap_err(), STOPPED);
        let (_, answer, _, result) = turn(Some(first.clone()), "Which word did I ask you to remember? Reply with it only.", "FALLBACK", false);
        result.unwrap();
        assert!(answer.contains("MANGO-77"));
        let delete = |id: &str| match provider {
            Provider::Claude => delete_claude_session(&project, "", id),
            _ => delete_codex_thread(&project, "", id),
        };
        thread::sleep(Duration::from_secs(2));
        delete(&first).unwrap();
        delete(&first).expect("already deleted");
        let (third, answer, _, result) = turn(Some(first.clone()), "WRONG", "Reply with exactly KIWI-5. No tools.", false);
        result.unwrap();
        assert!(answer.contains("KIWI-5"));
        assert_ne!(third, first);
        thread::sleep(Duration::from_secs(2));
        delete(&third).unwrap();
    }

    #[test]
    #[ignore = "runs against the authenticated Claude Code CLI and uses its account quota"]
    fn live_claude_session() {
        live_session(Provider::Claude, "haiku");
    }

    #[test]
    #[ignore = "runs against the authenticated Codex CLI and uses its account quota"]
    fn live_codex_session() {
        live_session(Provider::Codex, "");
    }

    #[test]
    #[ignore = "reads the local Antigravity CLI logs"]
    fn finds_antigravity_account_email() {
        let email = antigravity_email(&crate::platform::home().unwrap())
            .expect("signed-in Antigravity email");
        let (name, domain) = email.split_once('@').unwrap();
        eprintln!("{}***@{domain}", &name[..2.min(name.len())]);
    }

    #[test]
    #[ignore = "runs the installed Cursor and Antigravity CLIs"]
    fn new_profiles_are_isolated_from_the_default_login() {
        let root = env::temp_dir().join(format!("mapai-profiles-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let cursor = catalog(&root, Provider::Grok, "probe").unwrap();
        assert_eq!(
            cursor.signed_in,
            Some(false),
            "fresh Cursor profile must be signed out"
        );
        let home = Provider::Grok.profile_path(&root, "probe");
        assert!(
            home.join(".ssh").exists() || !crate::platform::home().unwrap().join(".ssh").exists()
        );
        assert!(!home.join(".cursor").is_symlink());
        let default = catalog(&root, Provider::Grok, "").unwrap();
        assert_eq!(
            default.signed_in,
            Some(true),
            "default Cursor login untouched"
        );
        // A fresh agy profile is reported signed out without starting the CLI.
        assert_eq!(
            catalog(&root, Provider::Antigravity, "probe")
                .unwrap()
                .signed_in,
            Some(false)
        );
        assert!(read_usage(&root, Provider::Antigravity, "probe").is_err());
        assert!(read_usage(&root, Provider::Antigravity, "")
            .unwrap()
            .has_data());
        let _ = std::fs::remove_dir_all(root);
    }

    fn fs_setup(project: &Path) {
        std::fs::create_dir(project).expect("fresh test directory");
    }
}
