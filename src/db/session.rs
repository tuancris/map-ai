//! Remembers the database workspace between launches: open tabs (query
//! text, schema, file), the active tab, which tree branches were open and the
//! last result of each query tab. Results live in `db_results/` (one owner-only
//! file per tab, written only when they change); nothing is re-run on start.

use super::driver::{Kind, Object, Outcome};
use super::{view, Tab, TabKind, Workspace};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, path::PathBuf, time::Instant};

const FILE: &str = "db_session.json";
const RESULTS: &str = "db_results";
/// Rows kept per result set; the grid shows them without a live cursor.
const MAX_ROWS: usize = 5_000;
/// Results larger than this on disk are not kept (they would slow saving).
const MAX_BYTES: usize = 24 * 1024 * 1024;

#[derive(Serialize, Deserialize, Clone, PartialEq)]
pub struct SavedObject {
    pub kind: Kind,
    pub name: String,
    pub detail: String,
}

#[derive(Serialize, Deserialize, Clone, PartialEq)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum SavedTab {
    Query {
        conn: u64,
        db: String,
        schema: String,
        title: String,
        sql: String,
        path: Option<PathBuf>,
        ratio: f32,
        #[serde(default)]
        saved_id: Option<u64>,
        #[serde(default)]
        result: Option<String>,
    },
    Data { conn: u64, db: String, schema: String, object: SavedObject },
    Structure { conn: u64, db: String, schema: String, object: SavedObject },
}

/// Open branches of one connection: databases and their open schemas.
#[derive(Serialize, Deserialize, Clone, PartialEq, Default)]
pub struct SavedTree {
    pub conn: u64,
    pub dbs: Vec<(String, Vec<String>)>,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Default)]
#[serde(default)]
pub struct Saved {
    pub tabs: Vec<SavedTab>,
    pub active: Option<usize>,
    pub tree: Vec<SavedTree>,
}

fn object(saved: &SavedObject) -> Object {
    Object { kind: saved.kind, name: saved.name.clone(), detail: saved.detail.clone() }
}

fn saved_object(object: &Object) -> SavedObject {
    SavedObject { kind: object.kind, name: object.name.clone(), detail: object.detail.clone() }
}

impl Workspace {
    fn snapshot(&self) -> Saved {
        let tabs: Vec<(u64, SavedTab)> = self
            .tabs
            .iter()
            .filter_map(|tab| {
                let saved = match &tab.kind {
                    TabKind::Query(q) => SavedTab::Query {
                        conn: tab.conn,
                        db: tab.db.clone(),
                        schema: q.schema.clone(),
                        title: q.title.clone(),
                        sql: q.sql.clone(),
                        path: q.path.clone(),
                        ratio: q.ratio,
                        saved_id: q.saved_id,
                        result: q.result_file.clone(),
                    },
                    TabKind::Data(d) => SavedTab::Data { conn: tab.conn, db: tab.db.clone(), schema: d.schema.clone(), object: saved_object(&d.object) },
                    TabKind::Structure(s) => SavedTab::Structure { conn: tab.conn, db: tab.db.clone(), schema: s.schema.clone(), object: saved_object(&s.object) },
                    // Sessions and jobs are live views: not restored.
                    TabKind::Activity(_) | TabKind::Job(_) => return None,
                };
                Some((tab.id, saved))
            })
            .collect();
        let active = self.active.and_then(|id| tabs.iter().position(|(tab, _)| *tab == id));
        let mut tree: Vec<SavedTree> = self
            .tree
            .iter()
            .filter(|(_, node)| node.open)
            .map(|(conn, node)| SavedTree {
                conn: *conn,
                dbs: node
                    .dbs
                    .iter()
                    .filter(|d| d.open)
                    .map(|d| (d.name.clone(), d.schemas.iter().filter(|s| s.open).map(|s| s.name.clone()).collect()))
                    .collect(),
            })
            .collect();
        // Connections still loading keep what was restored for them.
        for (conn, dbs) in &self.restore_tree {
            if !tree.iter().any(|t| t.conn == *conn) {
                tree.push(SavedTree { conn: *conn, dbs: dbs.clone() });
            }
        }
        tree.sort_by_key(|t| t.conn);
        Saved { tabs: tabs.into_iter().map(|(_, t)| t).collect(), active, tree }
    }

    /// Writes changed query results to `db_results/`.
    fn save_results(&mut self) {
        let dir = self.data_root.join(RESULTS);
        for tab in &mut self.tabs {
            let TabKind::Query(query) = &mut tab.kind else { continue };
            if !query.result_dirty || query.running {
                continue;
            }
            query.result_dirty = false;
            let data = query.outcome.as_ref().and_then(|outcome| {
                let mut kept = outcome.clone();
                for set in &mut kept.sets {
                    set.rows.truncate(MAX_ROWS);
                    // The server cursor is gone after a restart.
                    set.more = false;
                }
                serde_json::to_vec(&kept).ok().filter(|data| data.len() <= MAX_BYTES)
            });
            let Some(data) = data else {
                query.result_file = None;
                continue;
            };
            let name = query.result_file.clone().unwrap_or_else(|| result_name(tab.id));
            let written = std::fs::create_dir_all(&dir)
                .and_then(|()| crate::ssh::vault::write_private(&dir.join(&name), &data));
            query.result_file = written.is_ok().then_some(name);
        }
    }

    /// Deletes result files no open tab refers to (closed tabs, cleared results).
    fn prune_results(&self, keep: &Saved) {
        let used: Vec<&str> = keep
            .tabs
            .iter()
            .filter_map(|tab| match tab {
                SavedTab::Query { result, .. } => result.as_deref(),
                _ => None,
            })
            .collect();
        let Ok(entries) = std::fs::read_dir(self.data_root.join(RESULTS)) else { return };
        for entry in entries.flatten() {
            let name = entry.file_name();
            if !used.iter().any(|used| name.to_str() == Some(used)) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }

    /// Writes the session when it changed (called every few seconds and on exit).
    pub fn save_session(&mut self) {
        self.save_results();
        let snapshot = self.snapshot();
        if self.saved_session.as_ref() == Some(&snapshot) {
            return;
        }
        if let Ok(data) = serde_json::to_vec(&snapshot) {
            if crate::ssh::vault::write_private(&self.data_root.join(FILE), &data).is_ok() {
                self.prune_results(&snapshot);
                self.saved_session = Some(snapshot);
            }
        }
    }

    pub fn save_session_soon(&mut self) {
        if self.session_checked.elapsed().as_secs() >= 3 {
            self.session_checked = Instant::now();
            self.save_session();
        }
    }

    /// Rebuilds tabs from the last session; connections reopen on first show.
    pub fn load_session(&mut self) {
        let Some(saved) = std::fs::read(self.data_root.join(FILE)).ok().and_then(|d| serde_json::from_slice::<Saved>(&d).ok()) else {
            return;
        };
        let mut ids = Vec::new();
        for tab in &saved.tabs {
            let id = self.next();
            let built = match tab {
                SavedTab::Query { conn, db, schema, title, sql, path, ratio, saved_id, result } => {
                    let mut query = view::QueryTab::new(sql.clone(), schema, title.clone());
                    query.path = path.clone();
                    query.saved_id = *saved_id;
                    query.ratio = ratio.clamp(0.15, 0.85);
                    if let Some(outcome) = result.as_deref().and_then(|name| self.load_result(name)) {
                        query.active_set = outcome.sets.iter().rposition(|s| !s.columns.is_empty()).unwrap_or(0);
                        query.messages = outcome.sets.iter().all(|s| s.columns.is_empty()) && !outcome.notices.is_empty();
                        query.outcome = Some(outcome);
                        query.result_file = result.clone();
                        query.restored = true;
                    }
                    Tab { id, conn: *conn, db: db.clone(), kind: TabKind::Query(Box::new(query)) }
                }
                SavedTab::Data { conn, db, schema, object: o } => {
                    self.restore_loads.push(id);
                    Tab { id, conn: *conn, db: db.clone(), kind: TabKind::Data(Box::new(view::DataTab::new(schema, object(o)))) }
                }
                SavedTab::Structure { conn, db, schema, object: o } => {
                    self.restore_loads.push(id);
                    Tab { id, conn: *conn, db: db.clone(), kind: TabKind::Structure(Box::new(view::StructTab::new(schema, object(o)))) }
                }
            };
            // Drop tabs of connections that no longer exist.
            if self.conns.get(built.conn).is_some() {
                ids.push(id);
                self.tabs.push(built);
            } else {
                ids.push(0);
            }
        }
        self.active = saved.active.and_then(|i| ids.get(i).copied()).filter(|id| *id != 0);
        self.restore_tree = saved
            .tree
            .iter()
            .filter(|t| self.conns.get(t.conn).is_some())
            .map(|t| (t.conn, t.dbs.clone()))
            .collect::<HashMap<_, _>>();
        self.saved_session = Some(saved);
        self.restore_pending = true;
    }

    fn load_result(&self, name: &str) -> Option<Outcome> {
        // Only plain names written by `result_name` (never a path).
        if !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            return None;
        }
        let data = std::fs::read(self.data_root.join(RESULTS).join(name)).ok()?;
        serde_json::from_slice(&data).ok()
    }

    /// First frame with SSH access: reconnect open branches and reload data tabs.
    pub fn resume(&mut self, ssh: &mut crate::ssh::Workspace) {
        if !self.restore_pending {
            return;
        }
        self.restore_pending = false;
        let conns: Vec<u64> = self.restore_tree.keys().copied().collect();
        for conn in conns {
            self.open_connection(conn, ssh);
        }
        for id in std::mem::take(&mut self.restore_loads) {
            match self.tabs.iter().find(|t| t.id == id).map(|t| matches!(t.kind, TabKind::Data(_))) {
                Some(true) => view::load_page(self, id, ssh),
                Some(false) => view::load_structure(self, id, ssh),
                None => {}
            }
        }
    }

    /// Databases of `conn` to open after a restart (None = default behaviour).
    pub fn restored_dbs(&mut self, conn: u64) -> Option<Vec<String>> {
        let dbs = self.restore_tree.get(&conn)?;
        Some(dbs.iter().map(|(db, _)| db.clone()).collect())
    }

    /// Schemas of `(conn, db)` to open after a restart; consumed once.
    pub fn restored_schemas(&mut self, conn: u64, db: &str) -> Option<Vec<String>> {
        let entry = self.restore_tree.get_mut(&conn)?;
        let index = entry.iter().position(|(name, _)| name == db)?;
        let (_, schemas) = entry.remove(index);
        if entry.is_empty() {
            self.restore_tree.remove(&conn);
        }
        (!schemas.is_empty()).then_some(schemas)
    }
}

/// A file name unique to this tab and launch.
fn result_name(tab: u64) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    format!("q{nanos:x}-{tab}")
}

#[cfg(test)]
mod tests {
    use super::super::driver::{Column, ResultSet};
    use super::super::model::Connection;
    use super::*;

    fn outcome(rows: usize) -> Outcome {
        Outcome {
            sets: vec![ResultSet {
                columns: vec![Column { name: "id".into(), type_name: "int4".into(), numeric: true }],
                rows: (0..rows).map(|i| vec![Some(i.to_string())]).collect(),
                affected: None,
                command: "SELECT".into(),
                more: true,
            }],
            notices: vec!["xin chào".into()],
            elapsed: std::time::Duration::from_millis(12),
        }
    }

    fn query(ws: &Workspace) -> &view::QueryTab {
        match &ws.tabs[0].kind {
            TabKind::Query(q) => q,
            _ => panic!("expected a query tab"),
        }
    }

    #[test]
    fn query_result_survives_restart_and_closed_tab_drops_it() {
        let root = std::env::temp_dir().join(format!("mapai-session-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let ctx = eframe::egui::Context::default();

        let mut ws = Workspace::new(&root, &ctx);
        let conn = ws.conns.upsert(Connection { name: "Local".into(), ..Default::default() });
        ws.conns.save().unwrap();
        ws.open_query(conn, "ke_toan", "public", "select * from acc_tong_hop".into(), None);
        if let TabKind::Query(q) = &mut ws.tabs[0].kind {
            q.outcome = Some(outcome(MAX_ROWS + 10));
            q.result_dirty = true;
        }
        ws.save_session();

        let mut ws = Workspace::new(&root, &ctx);
        let q = query(&ws);
        assert_eq!(q.sql, "select * from acc_tong_hop");
        assert!(q.restored);
        let set = &q.outcome.as_ref().unwrap().sets[0];
        assert_eq!(set.rows.len(), MAX_ROWS);
        assert!(!set.more, "no cursor after a restart");
        assert_eq!(set.columns[0].type_name, "int4");
        assert_eq!(ws.active, Some(ws.tabs[0].id));

        let id = ws.tabs[0].id;
        ws.close_tab(id);
        ws.save_session();
        let left = std::fs::read_dir(root.join(RESULTS)).unwrap().count();
        assert_eq!(left, 0, "closing the tab removes its stored result");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn sessions_from_older_versions_still_load() {
        let old = r#"{"tabs":[{"type":"query","conn":1,"db":"d","schema":"","title":"Query 1","sql":"select 1","path":null,"ratio":0.4}],"active":0,"tree":[]}"#;
        let saved: Saved = serde_json::from_str(old).unwrap();
        assert!(matches!(&saved.tabs[0], SavedTab::Query { result: None, .. }));
    }
}
