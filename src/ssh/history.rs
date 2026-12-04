//! Commands typed in SSH sessions, per saved host, shared by the desktop
//! terminal and the phone. Suggestions come from here: the host's own
//! commands first (newest first), then those of the other hosts.
//!
//! The file is private to the user: commands can carry secrets
//! (`mysql -pmatkhau`), just like a shell history.

use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
};

/// Commands kept per host.
const PER_HOST: usize = 400;
/// Longer lines are pasted scripts, not commands worth suggesting.
const MAX_LEN: usize = 1000;

#[derive(Default, Deserialize, Serialize)]
struct Data {
    /// host id → commands, oldest first.
    hosts: BTreeMap<u64, Vec<String>>,
}

pub struct History {
    path: PathBuf,
    data: Mutex<Data>,
}

impl History {
    /// One instance per data folder, so the SSH screen and the phone bridge
    /// never overwrite each other's additions.
    pub fn open(root: &Path) -> Arc<Self> {
        static OPEN: OnceLock<Mutex<HashMap<PathBuf, Arc<History>>>> = OnceLock::new();
        let mut open = OPEN.get_or_init(Mutex::default).lock().unwrap_or_else(|p| p.into_inner());
        Arc::clone(open.entry(root.to_path_buf()).or_insert_with(|| {
            let path = root.join("ssh_history.json");
            let data = std::fs::read(&path)
                .ok()
                .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                .unwrap_or_default();
            Arc::new(Self { path, data: Mutex::new(data) })
        }))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Data> {
        self.data.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Remembers a command run on `host`; a repeated one moves to the front.
    pub fn record(&self, host: u64, command: &str) {
        let Some(command) = clean(command) else { return };
        let mut data = self.lock();
        let list = data.hosts.entry(host).or_default();
        if list.last().is_some_and(|last| *last == command) {
            return;
        }
        list.retain(|known| *known != command);
        list.push(command);
        if list.len() > PER_HOST {
            let extra = list.len() - PER_HOST;
            list.drain(..extra);
        }
        let bytes = serde_json::to_vec(&*data).expect("history is serializable");
        if let Err(error) = crate::ssh::vault::write_private(&self.path, &bytes) {
            eprintln!("Map AI: không lưu được lịch sử lệnh SSH: {error}");
        }
    }

    /// Commands of `host`, newest first.
    pub fn recent(&self, host: u64, limit: usize) -> Vec<String> {
        let data = self.lock();
        data.hosts.get(&host).map_or_else(Vec::new, |list| list.iter().rev().take(limit).cloned().collect())
    }

    /// Up to `limit` commands for what the user has typed so far.
    pub fn suggest(&self, host: u64, typed: &str, limit: usize) -> Vec<String> {
        let data = self.lock();
        let own = data.hosts.get(&host).into_iter().flat_map(|list| list.iter().rev());
        let others = data
            .hosts
            .iter()
            .filter(|(id, _)| **id != host)
            .flat_map(|(_, list)| list.iter().rev());
        suggest(own.chain(others), typed, limit)
    }

    /// A removed host takes its commands with it.
    pub fn forget(&self, host: u64) {
        let mut data = self.lock();
        if data.hosts.remove(&host).is_some() {
            let bytes = serde_json::to_vec(&*data).expect("history is serializable");
            let _ = crate::ssh::vault::write_private(&self.path, &bytes);
        }
    }
}

fn clean(command: &str) -> Option<String> {
    let command = command.trim();
    // One-letter answers (`y`, `q`) are not commands.
    if command.chars().count() < 2 || command.len() > MAX_LEN || command.chars().any(|c| c.is_control()) {
        return None;
    }
    Some(command.to_owned())
}

/// Commands starting with `typed` come first, then commands containing it
/// (case-insensitive), each group in the given order. The exact text typed
/// is never suggested back.
pub fn suggest<'a>(commands: impl Iterator<Item = &'a String>, typed: &str, limit: usize) -> Vec<String> {
    let typed = typed.trim_start();
    if typed.is_empty() || limit == 0 {
        return Vec::new();
    }
    let needle = typed.to_lowercase();
    let mut prefix = Vec::new();
    let mut inside = Vec::new();
    for command in commands {
        if command == typed || prefix.contains(command) || inside.contains(command) {
            continue;
        }
        if command.starts_with(typed) {
            prefix.push(command.clone());
            if prefix.len() >= limit {
                break;
            }
        } else if inside.len() < limit && command.to_lowercase().contains(&needle) {
            inside.push(command.clone());
        }
    }
    prefix.extend(inside);
    prefix.truncate(limit);
    prefix
}

/// Bytes that turn the typed text into `choice` at a shell prompt with the
/// cursor at the end of the input: the rest of the line for a prefix match,
/// otherwise erase what was typed and write the whole command.
pub fn completion(typed: &str, choice: &str) -> Vec<u8> {
    if let Some(rest) = choice.strip_prefix(typed) {
        return rest.as_bytes().to_vec();
    }
    let mut bytes = vec![0x7f; typed.chars().count()];
    bytes.extend_from_slice(choice.as_bytes());
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefix_matches_come_before_matches_inside() {
        let list: Vec<String> = ["tail -f /var/log/odoo.log", "ls -la", "systemctl status odoo", "ls /var/log"]
            .map(String::from)
            .to_vec();
        assert_eq!(suggest(list.iter(), "ls", 5), ["ls -la", "ls /var/log"]);
        assert_eq!(suggest(list.iter(), "LOG", 5), ["tail -f /var/log/odoo.log", "ls /var/log"]);
        assert_eq!(suggest(list.iter(), "odoo", 1), ["tail -f /var/log/odoo.log"]);
        assert!(suggest(list.iter(), "ls -la", 5).is_empty());
        assert!(suggest(list.iter(), "  ", 5).is_empty());
    }

    #[test]
    fn completion_appends_or_retypes() {
        assert_eq!(completion("sys", "systemctl"), b"temctl");
        assert_eq!(completion("ố", "xem ố"), [&[0x7f][..], "xem ố".as_bytes()].concat());
    }

    #[test]
    fn records_newest_first_without_duplicates() {
        let root = std::env::temp_dir().join(format!("mapai-ssh-history-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let history = History::open(&root);
        history.record(1, "ls -la");
        history.record(1, "df -h");
        history.record(1, "ls -la  ");
        history.record(1, "y");
        history.record(2, "docker ps");
        assert_eq!(history.recent(1, 10), ["ls -la", "df -h"]);
        assert_eq!(history.suggest(1, "d", 5), ["df -h", "docker ps"]);
        let saved: Data = serde_json::from_slice(&std::fs::read(root.join("ssh_history.json")).unwrap()).unwrap();
        assert_eq!(saved.hosts[&1], ["df -h", "ls -la"]);
        history.forget(2);
        assert!(history.recent(2, 10).is_empty());
        let _ = std::fs::remove_dir_all(root);
    }
}
