use crate::provider::{private, ModelChoice, Provider};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, VecDeque},
    fs, io,
    io::{BufWriter, Write},
    path::{Path, PathBuf},
};

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
pub struct State {
    pub chats: Vec<Chat>,
    pub active: Option<u64>,
    pub next_chat_id: u64,
    pub appearance: crate::design::Appearance,
    /// Workspace shown when the app last closed: "chat", "db", "ssh" or "api".
    pub workspace: String,
    isolated_agent_history: bool,
    pub profiles: Vec<(Provider, String)>,
    pub models: Vec<(Provider, String, ModelChoice)>,
    pub account_emails: Vec<(Provider, String, String)>,
    pub preferred_profiles: Vec<(Provider, String)>,
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    pub pending: HashMap<u64, VecDeque<PendingMessage>>,
}

#[derive(Deserialize, Hash, Serialize)]
pub struct PendingMessage {
    pub prompt: String,
    pub attachments: Vec<PathBuf>,
    pub images: Vec<PathBuf>,
    /// Sent from the phone: the agent's SSH/SQL commands of this turn ask first.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub from_phone: bool,
}

impl State {
    pub fn preferred_profile(&self, provider: Provider) -> &str {
        self.preferred_profiles
            .iter()
            .find(|(p, _)| *p == provider)
            .map(|(_, profile)| profile.as_str())
            .unwrap_or_default()
    }

    pub fn prefer_profile(&mut self, provider: Provider, profile: &str) {
        self.preferred_profiles.retain(|(p, _)| *p != provider);
        if !profile.is_empty() {
            self.preferred_profiles.push((provider, profile.to_owned()));
        }
    }

    pub fn account_email(&self, provider: Provider, profile: &str) -> Option<&str> {
        self.account_emails
            .iter()
            .find(|(p, alias, _)| *p == provider && alias == profile)
            .map(|(_, _, email)| email.as_str())
    }

    pub fn remember_email(&mut self, provider: Provider, profile: &str, email: &str) -> bool {
        if email.is_empty() {
            return false;
        }
        if let Some(old) = self.account_email(provider, profile) {
            if old == email {
                return false;
            }
            if !old.eq_ignore_ascii_case(email) {
                self.set_model(provider, profile.to_owned(), ModelChoice::default());
                self.detach_sessions(provider, profile);
            }
        }
        self.account_emails
            .retain(|(p, alias, _)| *p != provider || alias != profile);
        self.account_emails
            .push((provider, profile.to_owned(), email.to_owned()));
        true
    }

    pub fn detach_sessions(&mut self, provider: Provider, profile: &str) {
        for chat in &mut self.chats {
            if chat.provider == provider && chat.profile == profile {
                chat.remote = None;
            }
            chat.previous_sessions
                .retain(|session| session.provider != provider || session.profile != profile);
        }
    }

    pub fn forget_profile(&mut self, provider: Provider, profile: &str) {
        self.profiles
            .retain(|(p, alias)| *p != provider || alias != profile);
        self.models
            .retain(|(p, alias, _)| *p != provider || alias != profile);
        self.account_emails
            .retain(|(p, alias, _)| *p != provider || alias != profile);
        self.preferred_profiles
            .retain(|(p, alias)| *p != provider || alias != profile);
        self.detach_sessions(provider, profile);
        for chat in &mut self.chats {
            if chat.provider == provider && chat.profile == profile {
                chat.profile.clear();
            }
        }
    }

    pub fn model(&self, provider: Provider, profile: &str) -> ModelChoice {
        self.models
            .iter()
            .find(|(p, alias, _)| *p == provider && alias == profile)
            .map(|(_, _, choice)| choice.clone())
            .unwrap_or_default()
    }

    pub fn set_model(&mut self, provider: Provider, profile: String, choice: ModelChoice) {
        self.models
            .retain(|(p, alias, _)| *p != provider || alias != &profile);
        if choice != ModelChoice::default() {
            self.models.push((provider, profile, choice));
        }
    }
}

#[derive(Deserialize, Serialize)]
pub struct Chat {
    pub id: u64,
    pub title: String,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub renamed: bool,
    #[serde(default)]
    pub previous_sessions: Vec<Session>,
    pub provider: Provider,
    pub profile: String,
    pub directory: Option<PathBuf>,
    pub remote: Option<String>,
    pub turns: Vec<Turn>,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Session {
    pub provider: Provider,
    pub profile: String,
    pub id: String,
}

#[derive(Deserialize, Serialize)]
pub struct Turn {
    pub prompt: String,
    #[serde(default)]
    pub provider: Option<Provider>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<PathBuf>,
    pub answer: String,
    pub tools: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changes: Vec<crate::file_diff::FileDiff>,
    pub status: Option<String>,
}

pub fn root() -> PathBuf {
    crate::platform::data_root()
}

pub fn initialize(dir: &Path) -> io::Result<State> {
    fs::create_dir_all(dir)?;
    private(dir, 0o700)?;
    match fs::read(dir.join("sessions.json")) {
        Ok(data) => {
            let mut state: State = serde_json::from_slice(&data).map_err(io::Error::other)?;
            for chat in &mut state.chats {
                for turn in &mut chat.turns {
                    turn.provider.get_or_insert(chat.provider);
                }
            }
            if !state.isolated_agent_history {
                for chat in &mut state.chats {
                    match chat.provider {
                        Provider::Codex => {
                            // Keep the old ID for deletion without resuming the thread.
                            if let Some(id) = chat.remote.take() {
                                chat.previous_sessions.push(Session {
                                    provider: chat.provider,
                                    profile: chat.profile.clone(),
                                    id,
                                });
                            }
                        }
                        Provider::Grok | Provider::Antigravity if chat.profile.is_empty() => {
                            chat.remote = None;
                        }
                        _ => {}
                    }
                    chat.previous_sessions.retain(|session| {
                        !session.profile.is_empty()
                            || !matches!(session.provider, Provider::Grok | Provider::Antigravity)
                    });
                }
                state.isolated_agent_history = true;
            }
            sort_chats(&mut state);
            Ok(state)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(State {
            isolated_agent_history: true,
            ..State::default()
        }),
        Err(e) => Err(e),
    }
}

pub fn save(dir: &Path, state: &State) -> io::Result<()> {
    let temporary = dir.join("sessions.pending");
    let file = fs::File::create(&temporary)?;
    private(&temporary, 0o600)?;
    let mut writer = BufWriter::new(file);
    serde_json::to_writer(&mut writer, state).map_err(io::Error::other)?;
    writer.flush()?;
    fs::rename(temporary, dir.join("sessions.json"))
}

pub fn sort_chats(state: &mut State) {
    state
        .chats
        .sort_unstable_by_key(|chat| (chat.pinned, chat.id));
}

impl Chat {
    pub fn switch_agent(&mut self, provider: Provider, profile: String) {
        if let Some(id) = self.remote.take() {
            self.previous_sessions.push(Session {
                provider: self.provider,
                profile: std::mem::take(&mut self.profile),
                id,
            });
        }
        self.provider = provider;
        self.profile = profile;
    }

    pub fn sessions(&self) -> impl Iterator<Item = Session> + '_ {
        self.previous_sessions
            .iter()
            .cloned()
            .chain(self.remote.as_ref().map(|id| Session {
                provider: self.provider,
                profile: self.profile.clone(),
                id: id.clone(),
            }))
    }
}

pub fn workspace(root: &Path, chat: &Chat) -> io::Result<PathBuf> {
    if let Some(project) = &chat.directory {
        return if project.is_dir() {
            Ok(project.clone())
        } else {
            Err(io::Error::new(
                io::ErrorKind::NotFound,
                "Hãy chọn lại thư mục dự án.",
            ))
        };
    }
    let workspace = root.join("chat-workspaces").join(chat.id.to_string());
    fs::create_dir_all(&workspace)?;
    private(&workspace, 0o700)?;
    Ok(workspace)
}

pub fn remove_chat(dir: &Path, state: &mut State, id: u64) -> io::Result<bool> {
    let Some(index) = state.chats.iter().position(|chat| chat.id == id) else {
        return Ok(false);
    };
    let chat = state.chats.remove(index);
    let pending = state.pending.remove(&id);
    let previous = state.active;
    if state.active == Some(id) {
        state.active = state
            .chats
            .iter()
            .max_by_key(|chat| chat.id)
            .map(|chat| chat.id);
    }
    if let Err(error) = save(dir, state) {
        state.chats.insert(index, chat);
        if let Some(pending) = pending {
            state.pending.insert(id, pending);
        }
        state.active = previous;
        return Err(error);
    }
    Ok(true)
}

pub fn with_paths(prompt: &str, paths: &[PathBuf]) -> String {
    if paths.is_empty() {
        return prompt.to_owned();
    }
    let paths: Vec<_> = paths.iter().map(|path| path.to_string_lossy()).collect();
    format!(
        "{prompt}\n\nĐường dẫn cục bộ đính kèm (chỉ mở khi cần cho yêu cầu):\n{}",
        serde_json::to_string(&paths).expect("serializable paths")
    )
}

pub fn with_recent_history(chat: &Chat, prompt: &str, paths: &[PathBuf]) -> String {
    const HISTORY_BYTES: usize = 96 * 1024;
    const ANCHOR_BYTES: usize = 8 * 1024;
    let prompt = with_paths(prompt, paths);
    let mut snippets = Vec::new();
    let mut remaining = HISTORY_BYTES - ANCHOR_BYTES;
    for turn in chat.turns.iter().rev() {
        let excerpt = turn_excerpt(turn, chat.provider, 4 * 1024, 12 * 1024);
        if excerpt.len() > remaining {
            break;
        }
        remaining -= excerpt.len();
        snippets.push(excerpt);
    }
    if snippets.is_empty() {
        return prompt;
    }

    let omitted = chat.turns.len().saturating_sub(snippets.len());
    let mut history = String::new();
    if omitted > 0 {
        // Keep the original goal even when recent turns use most of the transfer budget.
        history.push_str(&turn_excerpt(&chat.turns[0], chat.provider, 4096, 3072));
        if omitted > 1 {
            history.push_str(&format!(
                "[{} intermediate turns omitted from this context transfer.]\n",
                omitted - 1
            ));
        }
    }
    for excerpt in snippets.iter().rev() {
        history.push_str(excerpt);
    }
    format!("Previous conversation for context only:\n{history}\nCurrent user request:\n{prompt}")
}

fn turn_excerpt(
    turn: &Turn,
    provider: Provider,
    prompt_bytes: usize,
    answer_bytes: usize,
) -> String {
    let previous = with_paths(&turn.prompt, &turn.attachments);
    let mut excerpt = String::new();
    for (label, text, max_bytes) in [
        ("User", previous.as_str(), prompt_bytes),
        (
            turn.provider.unwrap_or(provider).label(),
            turn.answer.as_str(),
            answer_bytes,
        ),
    ] {
        if text.is_empty() {
            continue;
        }
        let mut end = text.len().min(max_bytes);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        excerpt.push_str(label);
        excerpt.push_str(": ");
        excerpt.push_str(&text[..end]);
        if end < text.len() {
            excerpt.push_str("…");
        }
        excerpt.push('\n');
    }
    excerpt
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transfer_keeps_more_than_ten_turns_and_preserves_original_goal_when_trimmed() {
        let mut chat: Chat = serde_json::from_value(serde_json::json!({
            "id":1,"title":"Example","provider":"Codex","profile":"",
            "directory":null,"remote":null,"turns":[]
        }))
        .unwrap();
        for i in 0..20 {
            chat.turns.push(Turn {
                prompt: format!("checkpoint-{i}"),
                provider: Some(Provider::Codex),
                images: Vec::new(),
                attachments: Vec::new(),
                answer: "Đã ghi nhận".into(),
                tools: Vec::new(),
                changes: Vec::new(),
                status: None,
            });
        }
        let transfer = with_recent_history(&chat, "tiếp tục", &[]);
        assert!(transfer.contains("checkpoint-0"));
        assert!(transfer.contains("checkpoint-19"));
        assert_eq!(transfer.matches("User: checkpoint-").count(), 20);
        for turn in &mut chat.turns {
            turn.answer = "nội dung dài ".repeat(1500);
        }
        let trimmed = with_recent_history(&chat, "tiếp tục", &[]);
        assert!(trimmed.contains("checkpoint-0"));
        assert!(trimmed.contains("checkpoint-19"));
        assert!(trimmed.contains("intermediate turns omitted"));
        assert!(trimmed.len() <= 96 * 1024 + 256);
    }

    #[test]
    fn upgrade_preserves_history_and_codex_cleanup_without_resuming_old_sessions() {
        let root = std::env::temp_dir().join(format!("mach-migrate-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let mut state: State = serde_json::from_value(serde_json::json!({
            "chats": [
                {"id":1,"title":"Chat","provider":"Codex","profile":"",
                 "remote":"old-codex","turns":[{"prompt":"hello","answer":"hi","tools":[]}]},
                {"id":2,"title":"Cursor","provider":"Cursor","profile":"","remote":"old-default","turns":[]},
                {"id":3,"title":"Cursor work","provider":"Cursor","profile":"work",
                 "remote":"named-session","turns":[]}
            ]
        })).unwrap();
        save(&root, &state).unwrap();
        state = initialize(&root).unwrap();
        let codex = state.chats.iter().find(|chat| chat.id == 1).unwrap();
        assert!(codex.remote.is_none());
        assert_eq!(codex.sessions().next().unwrap().id, "old-codex");
        assert_eq!(codex.turns[0].answer, "hi");
        let cursor = state.chats.iter_mut().find(|chat| chat.id == 2).unwrap();
        assert!(cursor.remote.is_none());
        cursor.remote = Some("new-default".into());
        save(&root, &state).unwrap();

        let reloaded = initialize(&root).unwrap();
        let current_session = |id| {
            reloaded.chats.iter().find(|chat| chat.id == id).unwrap().remote.as_deref()
        };
        assert_eq!(current_session(2), Some("new-default"));
        assert_eq!(current_session(3), Some("named-session"));
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn email_change_clears_old_cli_session_but_preserves_local_history() {
        let mut state: State = serde_json::from_value(serde_json::json!({
            "chats":[{"id":1,"title":"Chat","provider":"Codex","profile":"",
                      "directory":null,"remote":"old","turns":[{"prompt":"hello","answer":"hi","tools":[],"status":null}]}]
        })).unwrap();
        assert!(state.remember_email(Provider::Codex, "", "paid@example.test"));
        state.set_model(
            Provider::Codex,
            String::new(),
            ModelChoice {
                model: "gpt-6.2-sol".into(),
                effort: "medium".into(),
            },
        );
        assert!(state.remember_email(Provider::Codex, "", "free@example.test"));
        assert!(state.chats[0].remote.is_none());
        assert_eq!(state.chats[0].turns[0].answer, "hi");
        assert_eq!(state.model(Provider::Codex, ""), ModelChoice::default());
        let saved = serde_json::to_vec(&state).unwrap();
        let loaded: State = serde_json::from_slice(&saved).unwrap();
        assert_eq!(
            loaded.account_email(Provider::Codex, ""),
            Some("free@example.test")
        );
    }

    #[test]
    fn switches_provider_without_erasing_history_or_project() {
        let mut chat: Chat = serde_json::from_value(serde_json::json!({
            "id":1, "title":"Ghi chú", "provider":"Codex", "profile":"ca-nhan",
            "directory":"/tmp/work", "remote":"old-session", "turns":[
                {"prompt":"Mã dự án là MẬP-42.", "answer":"Đã ghi nhận.",
                 "provider":"Codex", "tools":[], "status":null}
            ]
        }))
        .unwrap();
        chat.switch_agent(Provider::Claude, "cong-viec".into());
        assert!(chat.remote.is_none());
        assert_eq!(chat.directory, Some(PathBuf::from("/tmp/work")));
        assert_eq!(chat.sessions().next().unwrap().id, "old-session");
        let prompt = with_recent_history(&chat, "Mã gì?", &[]);
        assert!(prompt.contains("MẬP-42"));
        assert!(prompt.contains("Codex: Đã ghi nhận."));
        assert!(prompt.ends_with("Mã gì?"));
    }

    #[test]
    fn model_preferences_survive_reload_and_are_separate_per_account() {
        let mut state = State::default();
        let choice = ModelChoice {
            model: "gpt-6.2-sol".into(),
            effort: "medium".into(),
        };
        state.set_model(Provider::Codex, "ca-nhan".into(), choice.clone());
        let mut state: State =
            serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
        assert_eq!(state.model(Provider::Codex, "ca-nhan"), choice);
        assert_eq!(state.model(Provider::Codex, ""), ModelChoice::default());
        assert_eq!(
            state.model(Provider::Claude, "ca-nhan"),
            ModelChoice::default()
        );
        state.set_model(Provider::Codex, "ca-nhan".into(), ModelChoice::default());
        assert!(state.models.is_empty());
    }

    #[test]
    fn removes_only_the_target_chat_and_preserves_linked_files() {
        let root =
            std::env::temp_dir().join(format!("mapai-delete-fixture-{}", std::process::id()));
        let mut state = initialize(&root).expect("create scratch store");
        let attachment = root.join("example.txt");
        fs::write(&attachment, "keep this file").unwrap();
        for id in [1, 2] {
            state.chats.push(Chat {
                id,
                title: format!("Test {id}"),
                pinned: false,
                renamed: false,
                previous_sessions: Vec::new(),
                provider: Provider::Claude,
                profile: String::new(),
                directory: None,
                remote: None,
                turns: vec![Turn {
                    prompt: "fixture".into(),
                    provider: Some(Provider::Claude),
                    images: Vec::new(),
                    attachments: vec![attachment.clone()],
                    answer: "fixture".into(),
                    tools: Vec::new(),
                    changes: Vec::new(),
                    status: None,
                }],
            });
        }
        state.active = Some(1);
        state.next_chat_id = 3;
        assert!(remove_chat(&root, &mut state, 1).unwrap());
        let loaded = initialize(&root).unwrap();
        assert_eq!(loaded.active, Some(2));
        assert_eq!(loaded.next_chat_id, 3);
        assert_eq!(loaded.chats.len(), 1);
        assert_eq!(loaded.chats[0].turns[0].attachments, [attachment.clone()]);
        assert_eq!(fs::read_to_string(&attachment).unwrap(), "keep this file");
        fs::remove_dir_all(root).unwrap();
    }
}
