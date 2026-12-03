//! JSON messages exchanged with the phone over the WebSocket.
//!
//! Every message is an object tagged by `type`. The phone sends [`Command`]s;
//! Map AI answers with [`Outgoing`] messages. All outgoing messages are
//! produced on the UI thread and queued per client, so a client always sees
//! them in the order the desktop applied the changes.

use crate::store::{Chat, Turn};
use serde::{Deserialize, Serialize};

/// Bumped when a change would break older phone apps.
pub const VERSION: u32 = 1;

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
    /// One picture attached to turn `turn` (index in the full history).
    Image { chat: u64, turn: usize, index: usize },
    /// Removes a queued message that has not started yet.
    Unqueue { chat: u64, index: usize },
    /// Starts a chat with the agent, account and folder of `like`
    /// (or of the chat open on the desktop).
    NewChat {
        #[serde(default)]
        like: Option<u64>,
    },
    /// Allows or refuses an agent's SSH / SQL command (`allow`,
    /// `allow_reads`, `deny`), like the desktop dialog.
    Answer { id: u64, decision: String },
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
    Error {
        message: &'a str,
    },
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
    /// Index of `turns[0]` in the full history.
    pub first: usize,
    pub turns: Vec<TurnView<'a>>,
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
    fn outgoing_messages_are_tagged() {
        let json = Outgoing::Delta { chat: 1, turn: 2, text: "a" }.to_json();
        assert_eq!(json, r#"{"type":"delta","chat":1,"turn":2,"text":"a"}"#);
    }
}
