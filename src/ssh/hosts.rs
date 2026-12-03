//! Saved SSH hosts and trusted host keys. Only non-secret fields live here;
//! passwords and private keys go through [`super::vault`].

use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
};

const FILE: &str = "ssh_hosts.json";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Auth {
    /// Saved password (also answers keyboard-interactive prompts).
    #[default]
    Password,
    /// Private key stored in the vault, with an optional passphrase.
    Key,
    /// Keys offered by the running ssh-agent (or Pageant / OpenSSH agent on Windows).
    Agent,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default)]
pub struct Host {
    pub id: u64,
    pub label: String,
    pub group: String,
    pub address: String,
    pub port: u16,
    pub user: String,
    pub auth: Auth,
    /// File name the private key was imported from (display only).
    pub key_name: String,
    /// A password is sealed in the vault (known without decrypting it).
    pub saved_password: bool,
    /// Unix seconds of the last successful connection.
    pub last_used: u64,
    pub remote_dir: String,
}

impl Default for Host {
    fn default() -> Self {
        Self {
            id: 0,
            label: String::new(),
            group: String::new(),
            address: String::new(),
            port: 22,
            user: String::new(),
            auth: Auth::Password,
            key_name: String::new(),
            saved_password: false,
            last_used: 0,
            remote_dir: String::new(),
        }
    }
}

impl Host {
    pub fn title(&self) -> &str {
        if self.label.trim().is_empty() {
            &self.address
        } else {
            self.label.trim()
        }
    }

    pub fn target(&self) -> String {
        let mut target = String::new();
        if !self.user.is_empty() {
            target.push_str(&self.user);
            target.push('@');
        }
        target.push_str(&self.address);
        if self.port != 22 {
            target.push(':');
            target.push_str(&self.port.to_string());
        }
        target
    }

    pub fn matches(&self, query: &str) -> bool {
        let query = query.trim().to_lowercase();
        query.is_empty()
            || [&self.label, &self.address, &self.user, &self.group]
                .iter()
                .any(|field| field.to_lowercase().contains(&query))
    }
}

/// A host key the user accepted (SHA-256 fingerprint of the public key).
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct KnownHost {
    pub address: String,
    pub port: u16,
    pub algorithm: String,
    pub fingerprint: String,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Hosts {
    pub hosts: Vec<Host>,
    pub next_id: u64,
    pub known: Vec<KnownHost>,
    #[serde(skip)]
    path: PathBuf,
}

impl Hosts {
    pub fn load(root: &Path) -> Self {
        let path = root.join(FILE);
        let mut hosts: Hosts = fs::read(&path)
            .ok()
            .and_then(|data| serde_json::from_slice(&data).ok())
            .unwrap_or_default();
        hosts.next_id = hosts
            .next_id
            .max(hosts.hosts.iter().map(|host| host.id + 1).max().unwrap_or(1));
        hosts.path = path;
        hosts
    }

    pub fn save(&self) -> Result<(), String> {
        let data = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        super::vault::write_private(&self.path, &data)
            .map_err(|e| format!("Không lưu được danh sách máy chủ: {e}"))
    }

    pub fn get(&self, id: u64) -> Option<&Host> {
        self.hosts.iter().find(|host| host.id == id)
    }

    pub fn get_mut(&mut self, id: u64) -> Option<&mut Host> {
        self.hosts.iter_mut().find(|host| host.id == id)
    }

    /// Inserts a new host (id 0) or replaces the existing one; returns its id.
    pub fn upsert(&mut self, mut host: Host) -> u64 {
        if host.id == 0 {
            host.id = self.next_id.max(1);
            self.next_id = host.id + 1;
            let id = host.id;
            self.hosts.push(host);
            id
        } else {
            let id = host.id;
            match self.get_mut(id) {
                Some(existing) => *existing = host,
                None => self.hosts.push(host),
            }
            id
        }
    }

    pub fn remove(&mut self, id: u64) {
        self.hosts.retain(|host| host.id != id);
    }

    /// Groups in display order (alphabetical, ungrouped last).
    pub fn groups(&self) -> Vec<String> {
        let mut groups: Vec<String> = self
            .hosts
            .iter()
            .map(|host| host.group.trim().to_owned())
            .filter(|group| !group.is_empty())
            .collect();
        groups.sort_by_key(|group| group.to_lowercase());
        groups.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
        groups
    }

    pub fn trust(&mut self, known: KnownHost) {
        self.known.retain(|entry| {
            !(entry.address.eq_ignore_ascii_case(&known.address)
                && entry.port == known.port
                && entry.algorithm == known.algorithm)
        });
        self.known.push(known);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upsert_assigns_ids_and_replaces() {
        let mut hosts = Hosts::default();
        let a = hosts.upsert(Host {
            address: "a".into(),
            ..Host::default()
        });
        let b = hosts.upsert(Host {
            address: "b".into(),
            ..Host::default()
        });
        assert_ne!(a, b);
        let mut edited = hosts.get(a).unwrap().clone();
        edited.label = "Prod".into();
        hosts.upsert(edited);
        assert_eq!(hosts.hosts.len(), 2);
        assert_eq!(hosts.get(a).unwrap().title(), "Prod");
    }

    #[test]
    fn target_hides_the_default_port() {
        let host = Host {
            user: "root".into(),
            address: "10.0.0.1".into(),
            ..Host::default()
        };
        assert_eq!(host.target(), "root@10.0.0.1");
        let host = Host { port: 2222, ..host };
        assert_eq!(host.target(), "root@10.0.0.1:2222");
    }
}
