use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    env, fs, io,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub enum Provider {
    #[default]
    Codex,
    Claude,
    #[serde(alias = "Cursor")]
    Grok,
    Antigravity,
    #[serde(alias = "Kilo")]
    Free,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub struct ModelChoice {
    pub model: String,
    pub effort: String,
}

#[derive(Debug)]
pub struct Model {
    pub id: String,
    pub label: String,
    pub efforts: Vec<String>,
    pub default_effort: String,
}

#[derive(Debug, Default)]
pub struct Catalog {
    pub models: Vec<Model>,
    pub default_model: String,
    pub email: Option<String>,
    pub signed_in: Option<bool>,
}

impl Catalog {
    pub fn valid_choice(&self, mut choice: ModelChoice) -> ModelChoice {
        let id = if choice.model.is_empty() {
            &self.default_model
        } else {
            &choice.model
        };
        let Some(model) = self.models.iter().find(|model| &model.id == id) else {
            return ModelChoice::default();
        };
        if !model.efforts.contains(&choice.effort) {
            choice.effort.clear();
        }
        choice
    }
}

pub fn model_args(provider: Provider, choice: &ModelChoice) -> Vec<String> {
    let mut args = Vec::new();
    if !choice.model.is_empty() {
        args.extend(["--model".into(), choice.model.clone()]);
    }
    if !choice.effort.is_empty() {
        match provider {
            Provider::Codex => args.extend([
                "-c".into(),
                format!(
                    "model_reasoning_effort={}",
                    Value::String(choice.effort.clone())
                ),
            ]),
            Provider::Claude | Provider::Antigravity => {
                args.extend(["--effort".into(), choice.effort.clone()])
            }
            Provider::Grok | Provider::Free => {}
        }
    }
    args
}

impl Provider {
    pub const ALL: [Self; 5] = [Self::Codex, Self::Claude, Self::Grok, Self::Antigravity, Self::Free];

    /// Built-in agent that needs no CLI, account or API key.
    pub fn builtin(self) -> bool {
        self == Self::Free
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Codex => "Codex",
            Self::Claude => "Claude",
            Self::Grok => "Grok",
            Self::Antigravity => "Antigravity",
            Self::Free => "Miễn phí",
        }
    }

    pub fn account(self) -> &'static str {
        match self {
            Self::Codex => "Tài khoản ChatGPT",
            Self::Claude => "Tài khoản Claude",
            Self::Grok => "Tài khoản Grok (Cursor)",
            Self::Antigravity => "Tài khoản Google",
            Self::Free => "Không cần tài khoản (Kilo AI Gateway)",
        }
    }

    pub fn executable(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Claude => "claude",
            Self::Grok => "cursor-agent",
            Self::Antigravity => "agy",
            Self::Free => "kilo-free",
        }
    }

    pub fn docs(self) -> &'static str {
        match self {
            Self::Codex => "https://developers.openai.com/codex/cli",
            Self::Claude => "https://code.claude.com/docs/en/quickstart",
            Self::Grok => "https://cursor.com/docs/cli/installation",
            Self::Antigravity => "https://antigravity.google/docs/cli-install",
            Self::Free => crate::free::DOCS,
        }
    }

    pub fn find(self) -> Option<PathBuf> {
        if self.builtin() {
            // Runs inside Map AI itself.
            return env::current_exe().ok();
        }
        if crate::engines::supported(self) {
            let binary = crate::engines::path(&crate::store::root(), self);
            if usable(&binary) {
                return Some(binary);
            }
        }
        let mut dirs =
            env::split_paths(&env::var_os("PATH").unwrap_or_default()).collect::<Vec<_>>();
        // Finder and the Start menu launch apps with a shorter PATH than a terminal.
        dirs.extend(crate::platform::agent_dirs());
        if self == Self::Codex && cfg!(target_os = "macos") {
            dirs.push(PathBuf::from(
                "/Applications/ChatGPT.app/Contents/Resources/codex-cli/bin",
            ));
            dirs.push(PathBuf::from(
                "/Applications/ChatGPT.app/Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS",
            ));
        }
        let mut names = crate::platform::executable_names(self.executable());
        if self == Self::Grok {
            // The official installer also links the CLI as `agent`.
            names.extend(crate::platform::executable_names("agent"));
        }
        dirs.into_iter().find_map(|dir| {
            names
                .iter()
                .map(|name| dir.join(name))
                .find(|path| usable(path))
        })
    }

    /// Every agent can keep extra signed-in accounts in Map AI's own folders.
    pub fn profile_env(self) -> Option<&'static str> {
        match self {
            Self::Codex => Some("CODEX_HOME"),
            Self::Claude => Some("CLAUDE_CONFIG_DIR"),
            // Both store login under the home folder (and a fixed Keychain item),
            // so a profile gets its own home plus a separate credential slot.
            Self::Grok | Self::Antigravity => Some("HOME"),
            Self::Free => None,
        }
    }

    pub fn profile_path(self, root: &Path, profile: &str) -> PathBuf {
        if profile.is_empty() && matches!(self, Self::Grok | Self::Antigravity) {
            return root.join("agent-homes").join(self.executable());
        }
        root.join("accounts").join(self.executable()).join(profile)
    }

    /// Home folder the CLI sees for the selected profile.
    pub fn home(self, root: &Path, profile: &str) -> Option<PathBuf> {
        if !matches!(self, Self::Grok | Self::Antigravity) {
            crate::platform::home()
        } else {
            Some(self.profile_path(root, profile))
        }
    }

    /// Environment that points the CLI at `profile`'s own login storage.
    pub fn config(
        self,
        root: &Path,
        profile: &str,
    ) -> io::Result<Option<Vec<(&'static str, std::ffi::OsString)>>> {
        if self.builtin() || (profile.is_empty() && !matches!(self, Self::Grok | Self::Antigravity)) {
            return Ok(None);
        }
        if profile.len() > 40
            || !profile
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
        {
            return Err(io::Error::other(
                "Tên hồ sơ chỉ dùng chữ, số, dấu gạch ngang hoặc gạch dưới.",
            ));
        }
        let path = self.profile_path(root, profile);
        fs::create_dir_all(&path)?;
        private(&path, 0o700)?;
        Ok(Some(match self {
            Self::Codex => vec![("CODEX_HOME", path.into_os_string())],
            Self::Claude => vec![("CLAUDE_CONFIG_DIR", path.into_os_string())],
            Self::Grok => {
                mirror_home(&path, ".cursor")?;
                let config = path.join(".cursor");
                fs::create_dir_all(&config)?;
                let mut vars = home_vars(&path);
                vars.extend([
                    ("CURSOR_CONFIG_DIR", config.into_os_string()),
                    // File storage under this home instead of the shared Keychain item.
                    ("AGENT_CLI_CREDENTIAL_STORE", "file".into()),
                ]);
                vars
            }
            Self::Antigravity => {
                mirror_home(&path, ".gemini")?;
                let mut vars = home_vars(&path);
                // Keeps this account's stored token apart from the default one.
                vars.push(("ANTIGRAVITY_CREDENTIAL_SCOPE", format!("mapai-{profile}").into()));
                vars
            }
            Self::Free => unreachable!(),
        }))
    }

    pub fn secret_env(self) -> &'static str {
        match self {
            Self::Codex => "OPENAI_API_KEY",
            Self::Claude => "ANTHROPIC_API_KEY",
            Self::Grok => "CURSOR_API_KEY",
            Self::Antigravity => "GOOGLE_API_KEY",
            Self::Free => "KILO_API_KEY",
        }
    }

    pub fn auth(self, logout: bool) -> &'static [&'static str] {
        match (self, logout) {
            (Self::Claude, false) => &["auth", "login"],
            (Self::Claude, true) => &["auth", "logout"],
            (Self::Antigravity | Self::Free, _) => &[],
            (_, true) => &["logout"],
            (_, false) => &["login"],
        }
    }

    pub fn execution_flags(self) -> &'static [&'static str] {
        match self {
            Self::Grok => &["--force", "--trust", "--sandbox", "disabled"],
            Self::Antigravity => &[
                "--dangerously-skip-permissions",
                "--sandbox=false",
                "--settings",
                r#"{"agentMode":"","enableTerminalSandbox":false,"allowNonWorkspaceAccess":true}"#,
            ],
            _ => &[],
        }
    }

    pub fn args(self, prompt: &str, session: Option<&str>) -> Vec<String> {
        let flags: &[&str] = match self {
            Self::Codex => &["-a", "never", "exec", "--json", "--skip-git-repo-check"],
            Self::Claude => &[
                "--print",
                "--output-format",
                "stream-json",
                "--verbose",
                "--include-partial-messages",
            ],
            Self::Grok => &[
                "--print",
                "--output-format",
                "stream-json",
                "--stream-partial-output",
            ],
            Self::Antigravity => &["--output-format", "stream-json"],
            Self::Free => &[],
        };
        let mut args: Vec<String> = flags.iter().map(|flag| (*flag).into()).collect();
        args.extend(self.execution_flags().iter().map(|flag| (*flag).into()));
        match self {
            Self::Codex => {
                if session.is_none() {
                    args.push("--ephemeral".into());
                }
                // Resume shares the parent subcommand's sandbox configuration via -c.
                args.extend(["-c".into(), "sandbox_mode=\"danger-full-access\"".into()]);
                if let Some(id) = session {
                    args.extend(["resume".into(), id.into()]);
                }
                args.push("-".into());
                return args;
            }
            Self::Claude => {
                args.extend([
                    "--permission-mode".into(),
                    "bypassPermissions".into(),
                    "--settings".into(),
                    r#"{"sandbox":{"enabled":false}}"#.into(),
                ]);
                if let Some(id) = session {
                    args.extend(["--resume".into(), id.into()]);
                }
                // The prompt is read from stdin to preserve multiline text and keep it off argv.
                return args;
            }
            Self::Grok => {
                if let Some(id) = session {
                    args.extend(["--resume".into(), id.into()]);
                }
                args.push("--".into());
            }
            Self::Antigravity => {
                if let Some(id) = session {
                    args.extend(["--conversation".into(), id.into()]);
                }
                args.push(format!("--print={prompt}"));
                return args;
            }
            Self::Free => {}
        }
        args.push(prompt.into());
        args
    }
}

fn home_vars(path: &Path) -> Vec<(&'static str, std::ffi::OsString)> {
    let mut vars = vec![
        ("HOME", path.as_os_str().to_owned()),
        ("XDG_CONFIG_HOME", path.join("xdg/config").into_os_string()),
        ("XDG_DATA_HOME", path.join("xdg/data").into_os_string()),
        ("XDG_STATE_HOME", path.join("xdg/state").into_os_string()),
        ("XDG_CACHE_HOME", path.join("xdg/cache").into_os_string()),
    ];
    if cfg!(windows) {
        vars.extend([
            ("USERPROFILE", path.as_os_str().to_owned()),
            ("APPDATA", path.join("AppData/Roaming").into_os_string()),
            ("LOCALAPPDATA", path.join("AppData/Local").into_os_string()),
        ]);
    }
    vars
}

/// Links one entry of the real home into the profile home: a symlink on Unix,
/// a directory junction or hard link on Windows (neither needs admin rights).
fn link_entry(target: &Path, link: &Path) {
    #[cfg(unix)]
    {
        let _ = std::os::unix::fs::symlink(target, link);
    }
    #[cfg(windows)]
    {
        if target.is_dir() {
            let _ = crate::platform::hidden(&mut std::process::Command::new(
                crate::platform::system32("cmd.exe"),
            ))
            .arg("/C")
            .arg("mklink")
            .arg("/J")
            .arg(link)
            .arg(target)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        } else {
            let _ = fs::hard_link(target, link);
        }
    }
}

/// Links every entry of the real home into a profile home, except the agent's
/// own login folder (`own`). Tools the agent runs keep the user's git, ssh and
/// shell settings while the login stays per profile.
fn mirror_home(profile_home: &Path, own: &str) -> io::Result<()> {
    let Some(real) = crate::platform::home() else {
        return Ok(());
    };
    if real == profile_home {
        return Ok(());
    }
    for entry in fs::read_dir(&real)?.flatten() {
        let name = entry.file_name();
        let name_text = name.to_string_lossy();
        // Windows: AppData holds per-account state; NTUSER files are locked.
        if name == own
            || name == ".Trash"
            || name == "xdg"
            || (cfg!(windows) && (name_text == "AppData" || name_text.starts_with("NTUSER")))
        {
            continue;
        }
        if name == "Library" {
            // Keep app state in the isolated home on macOS as well.
            fs::create_dir_all(profile_home.join("Library"))?;
            continue;
        }
        let link = profile_home.join(&name);
        if link.symlink_metadata().is_ok() {
            continue;
        }
        link_entry(&entry.path(), &link);
    }
    Ok(())
}

fn usable(path: &Path) -> bool {
    crate::platform::is_executable(path)
}

pub fn private(path: &Path, mode: u32) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
    }
    #[cfg(not(unix))]
    {
        let _ = (path, mode);
        Ok(())
    }
}

#[derive(Debug)]
pub enum Update {
    Delta(String),
    Final(String),
    Tool(String),
    Session(String),
    Error(String),
    Tokens(u64),
    /// Tokens held by the agent session after its latest model call.
    Context(u64),
}

fn field<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

fn push(out: &mut Vec<Update>, text: &str, create: impl FnOnce(String) -> Update) {
    if !text.is_empty() {
        out.push(create(text.into()));
    }
}

fn blocks(value: &Value) -> impl Iterator<Item = &Value> {
    value["message"]["content"].as_array().into_iter().flatten()
}

pub fn parse(provider: Provider, value: &Value, had_text: bool) -> Vec<Update> {
    let mut out = Vec::new();
    let kind = field(value, "type");
    if let Some(id) = value["session_id"].as_str() {
        push(&mut out, id, Update::Session);
    }
    match provider {
        Provider::Codex => {
            let item = &value["item"];
            match (kind, field(item, "type")) {
                ("thread.started", _) => push(&mut out, field(value, "thread_id"), Update::Session),
                ("item.completed", "agent_message") => {
                    if had_text {
                        out.push(Update::Delta("\n\n".into()));
                    }
                    push(&mut out, field(item, "text"), Update::Delta);
                }
                ("item.started", "command_execution") => {
                    push(&mut out, field(item, "command"), Update::Tool)
                }
                ("item.completed", "command_execution") => {
                    if let Some(exit) = item["exit_code"].as_i64() {
                        out.push(Update::Tool(format!("Mã thoát {exit}")));
                    }
                }
                ("item.completed", "file_change") => {
                    for change in item["changes"].as_array().into_iter().flatten() {
                        push(&mut out, field(change, "path"), Update::Tool);
                    }
                }
                ("error", _) => push(&mut out, field(value, "message"), Update::Error),
                ("turn.failed", _) => {
                    push(&mut out, field(&value["error"], "message"), Update::Error)
                }
                _ => {}
            }
        }
        Provider::Claude => match kind {
            "stream_event" => {
                let event = &value["event"];
                if field(event, "type") == "content_block_delta" {
                    push(&mut out, field(&event["delta"], "text"), Update::Delta);
                }
            }
            "assistant" => {
                let usage = &value["message"]["usage"];
                // Subagents have their own context.
                if value["parent_tool_use_id"].is_null() && usage.is_object() {
                    let tokens = ["input_tokens", "cache_read_input_tokens", "cache_creation_input_tokens", "output_tokens"]
                        .iter()
                        .filter_map(|key| usage[key].as_u64())
                        .fold(0, u64::saturating_add);
                    if tokens > 0 {
                        out.push(Update::Context(tokens));
                    }
                }
                for block in blocks(value) {
                    if field(block, "type") == "tool_use" {
                        push(&mut out, field(block, "name"), Update::Tool);
                        push(&mut out, field(&block["input"], "command"), Update::Tool);
                    }
                }
            }
            "result" if value["is_error"] == true => {
                let detail = value["errors"][0].as_str().unwrap_or_default();
                let result = field(value, "result");
                push(&mut out, if result.is_empty() { detail } else { result }, Update::Error);
            }
            "result" => push(&mut out, field(value, "result"), Update::Final),
            _ => {}
        },
        Provider::Grok => match kind {
            "assistant" if !value["timestamp_ms"].is_null() && value["model_call_id"].is_null() => {
                for block in blocks(value) {
                    push(&mut out, field(block, "text"), Update::Delta);
                }
            }
            "tool_call" if field(value, "subtype") == "started" => {
                if let Some(tools) = value["tool_call"].as_object() {
                    for (name, tool) in tools {
                        push(&mut out, name, Update::Tool);
                        push(&mut out, field(&tool["args"], "command"), Update::Tool);
                    }
                }
            }
            "result" if value["is_error"] == true => {
                push(&mut out, field(value, "result"), Update::Error)
            }
            "result" => push(&mut out, field(value, "result"), Update::Final),
            _ => {}
        },
        Provider::Free => {}
        Provider::Antigravity => match field(value, "event") {
            "init" => push(&mut out, field(value, "conversation_id"), Update::Session),
            "step_update" => {
                let step = &value["step_update"];
                match field(step, "step_type") {
                    "agent_response" => push(&mut out, field(step, "text_delta"), Update::Delta),
                    "tool" if field(step, "state") == "DONE" => {
                        push(&mut out, field(step, "tool_name"), Update::Tool);
                        push(
                            &mut out,
                            field(&step["tool_info"]["parameters"], "CommandLine"),
                            Update::Tool,
                        );
                    }
                    _ => {}
                }
            }
            "result" => {
                let result = &value["result"];
                push(&mut out, field(result, "conversation_id"), Update::Session);
                if field(result, "status") != "SUCCESS" {
                    push(&mut out, field(result, "error"), Update::Error);
                }
                push(&mut out, field(result, "response"), Update::Final);
            }
            _ => {}
        },
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rejects_a_model_or_effort_missing_from_the_current_account() {
        let catalog = Catalog {
            default_model: "gpt-6-luna".into(),
            models: vec![Model {
                id: "gpt-6-luna".into(),
                label: "GPT-6 Luna".into(),
                efforts: vec!["low".into()],
                default_effort: "low".into(),
            }],
            ..Catalog::default()
        };
        let old = ModelChoice {
            model: "gpt-6.2-sol".into(),
            effort: "medium".into(),
        };
        assert_eq!(catalog.valid_choice(old), ModelChoice::default());
        let allowed = ModelChoice {
            model: "gpt-6-luna".into(),
            effort: "medium".into(),
        };
        assert_eq!(catalog.valid_choice(allowed).effort, "");
    }

    #[test]
    fn recognized_stream_shapes_and_tool_calls() {
        assert!(matches!(parse(Provider::Codex, &json!({
            "type": "thread.started", "thread_id": "1"
        }), false).as_slice(), [Update::Session(id)] if id=="1"));
        assert!(matches!(parse(Provider::Claude, &json!({
            "type": "stream_event", "event": {"type": "content_block_delta", "delta": {"text": "chào"}}
        }), false).as_slice(), [Update::Delta(text)] if text=="chào"));
        let cursor_message = json!({"type":"assistant","timestamp_ms":1,"message":{"content":[{"type":"text","text":"a"}]}});
        assert!(
            matches!(parse(Provider::Grok, &cursor_message, false).as_slice(), [Update::Delta(text)] if text=="a")
        );
        let mut duplicate = cursor_message;
        duplicate["model_call_id"] = json!("call-1");
        assert!(parse(Provider::Grok, &duplicate, true).is_empty());
        assert!(matches!(parse(Provider::Antigravity, &json!({
            "event":"step_update", "step_update":{"step_type":"tool","state":"DONE","tool_name":"run_command",
            "tool_info":{"parameters":{"CommandLine":"echo ok"}}}
        }), false).as_slice(), [Update::Tool(name), Update::Tool(command)] if name=="run_command" && command=="echo ok"));
    }

    #[test]
    fn resumes_explicit_sessions_in_full_agent_mode() {
        for provider in Provider::ALL.into_iter().filter(|p| !p.builtin()) {
            let args = provider.args("hello", Some("same-session"));
            assert!(args.iter().any(|a| a == "same-session"));
            let expected = match provider {
                Provider::Codex => "sandbox_mode=\"danger-full-access\"",
                Provider::Claude => "bypassPermissions",
                Provider::Grok => "--force",
                Provider::Antigravity => "--dangerously-skip-permissions",
                Provider::Free => unreachable!(),
            };
            assert!(args.iter().any(|arg| arg == expected));
        }
    }
}
