//! JSON messages exchanged with the phone over the WebSocket.
//!
//! Every message is an object tagged by `type`. The phone sends [`Command`]s;
//! Map AI answers with [`Outgoing`] messages. All outgoing messages are
//! produced on the UI thread and queued per client, so a client always sees
//! them in the order the desktop applied the changes.

use crate::{provider::Provider, store::{Chat, Turn}};
use serde::{Deserialize, Serialize};

/// Bumped when a change would break older phone apps.
/// 2: SSH and database screens on the phone.
pub const VERSION: u32 = 2;

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Command {
    /// Show one chat on the phone: send its latest `turns` and stream it.
    Open {
        chat: u64,
        #[serde(default)]
        turns: Option<usize>,
    },
    /// The phone went back to the chat list.
    Close,
    /// Queue a message, exactly like pressing Enter in the desktop composer.
    Send {
        chat: u64,
        text: String,
        /// Base64-encoded JPEG or PNG pictures.
        #[serde(default)]
        images: Vec<String>,
    },
    Stop { chat: u64 },
    ConfigureChat { chat: u64, request: u64, change: ChatChange },
    /// One picture attached to turn `turn` (index in the full history).
    Image { chat: u64, turn: usize, index: usize },
    /// Removes a queued message that has not started yet.
    Unqueue { chat: u64, index: usize },
    /// Interrupts the current turn and prioritizes a message from the displayed queue.
    SendNow { chat: u64, index: usize, revision: String },
    /// Starts a chat with the agent, account and folder of `like`
    /// (or of the chat open on the desktop).
    NewChat {
        #[serde(default)]
        like: Option<u64>,
    },
    /// Allows or refuses an agent's SSH / SQL command (`allow`,
    /// `allow_reads`, `deny`), like the desktop dialog.
    Answer { id: u64, decision: String },
    /// Saved SSH servers for the phone's SSH screen.
    SshHosts,
    /// Commands typed earlier on `host` (desktop terminal and phone).
    SshHistory { host: u64 },
    /// Runs one command typed on the phone; `job` is chosen by the phone
    /// and comes back in [`Outgoing::SshResult`].
    SshRun {
        job: u64,
        host: u64,
        command: String,
        /// Folder of the previous command (empty: home).
        #[serde(default)]
        cwd: String,
    },
    /// Saved database connections for the phone's database screen.
    DbConnections,
    DbRun {
        job: u64,
        connection: u64,
        /// Empty: the connection's default database.
        #[serde(default)]
        database: String,
        sql: String,
    },
    /// Confirms the exact staged command from this phone.
    ApproveJob { job: u64, allow: bool },
    /// Stops a running `ssh_run` or `db_run`.
    Cancel { job: u64 },
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ChatChange {
    Account { provider: Provider, profile: String },
    Model { provider: Provider, profile: String, model: String },
    RefreshModels { provider: Provider, profile: String },
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Outgoing<'a> {
    Hello {
        version: u32,
        computer: &'a str,
    },
    Chats {
        chats: Vec<ChatSummary<'a>>,
        /// Last warning shown on the desktop, such as a blocked queue.
        notice: Option<&'a str>,
    },
    Chat {
        chat: ChatView<'a>,
    },
    ChatConfigured {
        request: u64,
        error: Option<&'a str>,
    },
    Delta {
        chat: u64,
        turn: usize,
        text: &'a str,
    },
    /// Replaces the whole answer of a turn.
    Answer {
        chat: u64,
        turn: usize,
        text: &'a str,
    },
    Tool {
        chat: u64,
        turn: usize,
        text: &'a str,
    },
    Status {
        chat: u64,
        turn: usize,
        text: Option<&'a str>,
    },
    Files {
        chat: u64,
        turn: usize,
        files: Vec<FileSummary>,
    },
    Created {
        chat: u64,
    },
    /// Answer to [`Command::Image`]: a base64 JPEG or PNG, or `None` when
    /// the file is gone from the computer.
    Image {
        chat: u64,
        turn: usize,
        index: usize,
        data: Option<&'a str>,
    },
    /// Every agent command waiting for approval; sent whenever it changes.
    Questions {
        questions: Vec<QuestionView<'a>>,
    },
    SshHosts {
        hosts: Vec<HostView>,
    },
    /// Newest first.
    SshHistory {
        host: u64,
        commands: Vec<String>,
    },
    SshResult {
        job: u64,
        host: u64,
        output: String,
        /// Exit code, or `None` when unknown (stopped, connection lost).
        status: Option<String>,
        /// Folder for the next command.
        cwd: Option<String>,
        /// Output was longer than the phone keeps.
        cut: bool,
        /// Why the command ended early.
        stopped: Option<String>,
        /// Could not run at all (connection, unknown host).
        error: Option<String>,
    },
    JobQuestion {
        job: u64,
        kind: &'static str,
        target: String,
        command: &'a str,
    },
    JobError {
        job: u64,
        message: &'a str,
    },
    DbConnections {
        connections: Vec<ConnectionView>,
    },
    DbResult {
        job: u64,
        result: Option<QueryView>,
        error: Option<String>,
    },
    Error {
        message: &'a str,
    },
}

#[derive(Serialize)]
pub struct HostView {
    pub id: u64,
    pub title: String,
    /// `user@address` (with `:port` when not 22).
    pub target: String,
    pub group: String,
}

#[derive(Serialize)]
pub struct ConnectionView {
    pub id: u64,
    pub title: String,
    pub subtitle: String,
    pub engine: &'static str,
    /// Default database (empty for SQLite and engines without one).
    pub database: String,
    pub read_only: bool,
}

#[derive(Serialize, Default)]
pub struct QueryView {
    pub sets: Vec<SetView>,
    pub notices: Vec<String>,
    pub elapsed_ms: u64,
    /// Rows or long cells were dropped to keep the message small.
    pub cut: bool,
}

#[derive(Serialize, Default)]
pub struct SetView {
    pub columns: Vec<String>,
    pub numeric: Vec<bool>,
    pub rows: Vec<Vec<Option<String>>>,
    pub affected: Option<u64>,
    pub command: String,
    /// The database has more rows than were fetched.
    pub more: bool,
}

/// Characters of one cell sent to the phone.
const CELL_CHARS: usize = 4000;
/// Characters of all cells of one result.
const RESULT_CHARS: usize = 4_000_000;

impl QueryView {
    pub fn new(outcome: crate::db::driver::Outcome) -> Self {
        let mut budget = RESULT_CHARS;
        let mut cut = false;
        let sets = outcome
            .sets
            .into_iter()
            .map(|set| {
                let mut rows = Vec::with_capacity(set.rows.len());
                let mut more = set.more;
                for row in set.rows {
                    let size: usize = row.iter().map(|cell| cell.as_ref().map_or(4, |text| text.len().min(CELL_CHARS * 4))).sum();
                    if size > budget {
                        more = true;
                        cut = true;
                        break;
                    }
                    budget -= size;
                    rows.push(
                        row.into_iter()
                            .map(|cell| {
                                cell.map(|text| {
                                    if text.chars().count() > CELL_CHARS {
                                        cut = true;
                                        let mut short: String = text.chars().take(CELL_CHARS).collect();
                                        short.push('…');
                                        short
                                    } else {
                                        text
                                    }
                                })
                            })
                            .collect(),
                    );
                }
                SetView {
                    numeric: set.columns.iter().map(|c| c.numeric).collect(),
                    columns: set.columns.into_iter().map(|c| c.name).collect(),
                    rows,
                    affected: set.affected,
                    command: set.command,
                    more,
                }
            })
            .collect();
        Self { sets, notices: outcome.notices, elapsed_ms: outcome.elapsed.as_millis() as u64, cut }
    }
}

#[derive(Serialize)]
pub struct QuestionView<'a> {
    pub id: u64,
    pub chat: u64,
    pub chat_title: &'a str,
    /// `ssh` or `db`.
    pub kind: &'static str,
    pub target: &'a str,
    pub command: &'a str,
    pub read_only: bool,
}

impl Outgoing<'_> {
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("remote messages are serializable")
    }
}

#[derive(Serialize)]
pub struct ChatSummary<'a> {
    pub id: u64,
    pub title: &'a str,
    pub agent: &'a str,
    pub folder: Option<String>,
    pub pinned: bool,
    pub running: bool,
    pub blocked: bool,
    pub queued: usize,
    pub turns: usize,
}

#[derive(Serialize)]
pub struct ChatView<'a> {
    pub id: u64,
    pub title: &'a str,
    pub agent: &'a str,
    pub folder: Option<String>,
    pub running: bool,
    pub blocked: bool,
    pub queued: Vec<&'a str>,
    /// Present while an active turn can be interrupted for this queue.
    pub send_now_revision: Option<String>,
    /// Index of `turns[0]` in the full history.
    pub first: usize,
    pub turns: Vec<TurnView<'a>>,
    pub settings: ChatSettings<'a>,
}

#[derive(Hash, Serialize)]
pub struct ChatSettings<'a> {
    pub account: AccountView<'a>,
    pub accounts: Vec<AccountView<'a>>,
    pub model: String,
    pub default_model: &'a str,
    pub models: Option<Vec<ModelView<'a>>>,
    pub model_status: Option<&'static str>,
    pub can_refresh: bool,
    pub editable: bool,
    pub loading: bool,
}

#[derive(Hash, Serialize)]
pub struct AccountView<'a> {
    pub provider: Provider,
    pub agent: &'static str,
    pub profile: &'a str,
    pub label: String,
    pub signed_out: bool,
}

#[derive(Hash, Serialize)]
pub struct ModelView<'a> {
    pub id: &'a str,
    pub label: &'a str,
}

#[derive(Serialize)]
pub struct TurnView<'a> {
    pub prompt: &'a str,
    pub answer: &'a str,
    pub tools: &'a [String],
    pub status: Option<&'a str>,
    pub images: usize,
    pub files: Vec<FileSummary>,
}

#[derive(Serialize)]
pub struct FileSummary {
    pub path: String,
    pub added: usize,
    pub removed: usize,
}

pub fn folder(chat: &Chat) -> Option<String> {
    let path = chat.directory.as_ref()?;
    Some(
        path.file_name()
            .map_or_else(|| path.to_string_lossy(), |name| name.to_string_lossy())
            .into_owned(),
    )
}

pub fn turn_view(turn: &Turn) -> TurnView<'_> {
    TurnView {
        prompt: &turn.prompt,
        answer: &turn.answer,
        tools: &turn.tools,
        status: turn.status.as_deref(),
        images: turn.images.len(),
        files: files(&turn.changes),
    }
}

pub fn files(changes: &[crate::file_diff::FileDiff]) -> Vec<FileSummary> {
    changes
        .iter()
        .map(|change| {
            let (mut added, mut removed) = (0, 0);
            for line in change.patch.lines() {
                if line.starts_with('+') && !line.starts_with("+++") {
                    added += 1;
                } else if line.starts_with('-') && !line.starts_with("---") {
                    removed += 1;
                }
            }
            FileSummary {
                path: change.path.to_string_lossy().replace('\\', "/"),
                added,
                removed,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_parse_from_phone_json() {
        let send: Command = serde_json::from_str(
            r#"{"type":"send","chat":7,"text":"xin chào","images":["aGk="]}"#,
        )
        .unwrap();
        assert!(matches!(send, Command::Send { chat: 7, ref images, .. } if images.len() == 1));
        let open: Command = serde_json::from_str(r#"{"type":"open","chat":3}"#).unwrap();
        assert!(matches!(open, Command::Open { chat: 3, turns: None }));
        let image: Command = serde_json::from_str(r#"{"type":"image","chat":1,"turn":4,"index":0}"#).unwrap();
        assert!(matches!(image, Command::Image { chat: 1, turn: 4, index: 0 }));
        let answer: Command = serde_json::from_str(r#"{"type":"answer","id":4,"decision":"allow_reads"}"#).unwrap();
        assert!(matches!(answer, Command::Answer { id: 4, ref decision } if decision == "allow_reads"));
        let new: Command = serde_json::from_str(r#"{"type":"new_chat"}"#).unwrap();
        assert!(matches!(new, Command::NewChat { like: None }));
        let run: Command =
            serde_json::from_str(r#"{"type":"ssh_run","job":3,"host":9,"command":"ls -la"}"#).unwrap();
        assert!(matches!(run, Command::SshRun { job: 3, host: 9, ref cwd, .. } if cwd.is_empty()));
        let query: Command =
            serde_json::from_str(r#"{"type":"db_run","job":4,"connection":2,"sql":"SELECT 1"}"#).unwrap();
        assert!(matches!(query, Command::DbRun { job: 4, connection: 2, .. }));
        let hosts: Command = serde_json::from_str(r#"{"type":"ssh_hosts"}"#).unwrap();
        assert!(matches!(hosts, Command::SshHosts));
        let cancel: Command = serde_json::from_str(r#"{"type":"cancel","job":4}"#).unwrap();
        assert!(matches!(cancel, Command::Cancel { job: 4 }));
        let approval: Command =
            serde_json::from_str(r#"{"type":"approve_job","job":4,"allow":false}"#).unwrap();
        assert!(matches!(approval, Command::ApproveJob { job: 4, allow: false }));
    }

    #[test]
    fn counts_changed_lines_without_file_headers() {
        let changes = [crate::file_diff::FileDiff {
            path: "src\\main.rs".into(),
            patch: "--- a/src/main.rs\n+++ b/src/main.rs\n@@ -1 +1,2 @@\n-old\n+new\n+more\n".into(),
        }];
        let summary = files(&changes);
        assert_eq!(summary[0].path, "src/main.rs");
        assert_eq!((summary[0].added, summary[0].removed), (2, 1));
    }

    #[test]
    fn query_results_keep_nulls_and_trim_huge_cells() {
        use crate::db::driver::{Column, Outcome, ResultSet};
        let outcome = Outcome {
            sets: vec![ResultSet {
                columns: vec![
                    Column { name: "id".into(), type_name: "int4".into(), numeric: true },
                    Column { name: "note".into(), type_name: "text".into(), numeric: false },
                ],
                rows: vec![vec![Some("1".into()), None], vec![Some("2".into()), Some("x".repeat(CELL_CHARS + 5))]],
                affected: None,
                command: "SELECT 2".into(),
                more: false,
            }],
            notices: vec![],
            elapsed: std::time::Duration::from_millis(7),
        };
        let view = QueryView::new(outcome);
        assert!(view.cut);
        let json = serde_json::to_value(&view).unwrap();
        assert_eq!(json["sets"][0]["columns"], serde_json::json!(["id", "note"]));
        assert_eq!(json["sets"][0]["numeric"], serde_json::json!([true, false]));
        assert_eq!(json["sets"][0]["rows"][0], serde_json::json!(["1", null]));
        assert_eq!(json["sets"][0]["rows"][1][1].as_str().unwrap().chars().count(), CELL_CHARS + 1);
        assert_eq!(json["elapsed_ms"], 7);
    }

    #[test]
    fn outgoing_messages_are_tagged() {
        let json = Outgoing::Delta { chat: 1, turn: 2, text: "a" }.to_json();
        assert_eq!(json, r#"{"type":"delta","chat":1,"turn":2,"text":"a"}"#);
    }
}
