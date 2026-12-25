//! Database workspace: connection tree, query tabs, data grid, structure,
//! import/export and fast backups.
//!
//! All database work runs on the shared background runtime; the UI thread
//! only sends requests and drains replies from one channel, so a slow
//! server or a long query never stalls drawing. Nothing starts until the
//! user opens the database screen.

pub mod backup;
pub mod dialogs;
pub mod driver;
pub mod editor;
pub mod grid;
pub mod keys;
pub mod menus;
pub mod model;
pub mod session;
pub mod transfer;
pub mod tunnel;
pub mod view;

#[cfg(test)]
mod live_tests;

use crate::design::{self, Feedback, Icon};
use crate::ssh::{self, conn as sshconn};
use driver::{Client, Endpoint, Family, Kind, Object, Outcome, ResultSet, Structure};
use eframe::egui::{self, pos2, vec2, Align, Align2, Color32, Frame, Layout, Margin, Rect, RichText, Sense, Stroke};
use model::{Connection, Connections, Engine};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{mpsc as std_mpsc, Arc},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::sync::mpsc;
use zeroize::Zeroizing;

pub type Key = (u64, String);

/// Replies from background tasks.
pub enum Msg {
    Client { key: Key, client: Arc<Client> },
    Failed { conn: u64, db: Option<String>, error: String },
    Databases { conn: u64, request: u64, version: String, result: Result<Vec<String>, String> },
    Schemas { key: Key, result: Result<Vec<String>, String> },
    Objects { key: Key, schema: String, result: Result<Vec<Object>, String> },
    Ssh { event: sshconn::Event },
    TabClient { tab: u64, result: Result<Arc<Client>, String> },
    Ran { tab: u64, result: Result<Outcome, String> },
    More { tab: u64, result: Result<Option<ResultSet>, String> },
    Page { tab: u64, result: Result<(ResultSet, Option<Structure>, Option<u64>), String> },
    Structure { tab: u64, result: Result<(Structure, String), String> },
    Ddl { key: Key, schema: String, title: String, result: Result<String, String> },
    Saved { tab: u64, result: Result<(), String> },
    Activity { tab: u64, result: Result<ResultSet, String> },
    Columns { key: Key, table: String, result: Result<Vec<String>, String> },
    RefreshTree { conn: u64, db: Option<String> },
    Done { refresh: Option<(u64, Option<String>)>, result: Result<String, String> },
    Tested { result: Result<String, String> },
    SchemaComments { key: Key, comments: Vec<(String, String)> },
    Extras { conn: u64, db: Option<String>, extra: Extra, result: Result<Vec<(String, String)>, String> },
    Copied { result: Result<String, String> },
}

/// Folders beside schemas (database level) and beside databases (server level).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Extra {
    Extensions,
    EventTriggers,
    Users,
}

impl Extra {
    pub fn label(self) -> &'static str {
        match self {
            Extra::Extensions => "Extensions",
            Extra::EventTriggers => "Event Triggers",
            Extra::Users => "Users & Privileges",
        }
    }
}

#[derive(Default)]
pub struct ExtraNode {
    pub open: bool,
    pub status: Option<Status>,
    pub items: Vec<(String, String)>,
}

/// A query saved under a database (the "Queries" folder).
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct SavedQuery {
    pub id: u64,
    pub conn: u64,
    pub db: String,
    pub name: String,
    pub sql: String,
}

#[derive(Clone, PartialEq)]
pub enum Status {
    Idle,
    Loading,
    Ready,
    Failed(String),
}

pub struct SchemaNode {
    pub name: String,
    pub open: bool,
    pub status: Status,
    pub objects: Vec<Object>,
    pub open_kinds: HashSet<Kind>,
    pub comment: String,
}

pub struct DbNode {
    pub name: String,
    pub open: bool,
    pub status: Status,
    pub schemas: Vec<SchemaNode>,
    pub extras: HashMap<Extra, ExtraNode>,
    pub queries_open: bool,
}

#[derive(Default)]
pub struct ConnNode {
    database_request: u64,
    pub open: bool,
    pub status: Option<Status>,
    pub version: String,
    pub dbs: Vec<DbNode>,
    pub users: ExtraNode,
}

pub enum TabKind {
    Query(Box<view::QueryTab>),
    Data(Box<view::DataTab>),
    Structure(Box<view::StructTab>),
    Activity(Box<view::ActivityTab>),
    Job(Arc<backup::Job>),
}

pub struct Tab {
    pub id: u64,
    pub conn: u64,
    pub db: String,
    pub kind: TabKind,
}

/// SSH login questions raised while opening a tunnel.
pub enum SshAsk {
    HostKey(sshconn::HostKeyQuestion),
    Secret(u64, ssh::SecretPrompt),
}

/// What an open file/save panel is for.
pub enum Pick {
    SqliteFile,
    ExportTo(dialogs::ExportPlan),
    ExportRows(ResultSet, transfer::Format),
    BackupFile,
    RestoreFile,
    ImportFile,
    OpenSql(u64),
    SaveSql(u64),
}

pub struct Workspace {
    pub conns: Connections,
    pub vault: ssh::vault::Vault,
    pub tree: HashMap<u64, ConnNode>,
    pub tabs: Vec<Tab>,
    pub active: Option<u64>,
    pub next_id: u64,
    pub filter: String,
    pub tx: mpsc::UnboundedSender<Msg>,
    rx: mpsc::UnboundedReceiver<Msg>,
    pub tunnels: tunnel::Registry,
    pub clients: HashMap<Key, Arc<Client>>,
    pub asks: Vec<SshAsk>,
    pub dialog: Option<dialogs::Dialog>,
    pub notice: Option<(Feedback, String)>,
    pub picking: Option<(Pick, std_mpsc::Receiver<std::io::Result<Option<PathBuf>>>)>,
    pub completions: HashMap<Key, editor::Completions>,
    pub selected: Option<(u64, String, String, String)>,
    /// Schemas to reopen after refreshing a database.
    pub reopen: HashMap<Key, Vec<String>>,
    pub data_root: PathBuf,
    /// Last session written to disk (to skip identical writes).
    pub saved_session: Option<session::Saved>,
    pub session_checked: Instant,
    /// Tree branches open before the last quit, per connection.
    pub restore_tree: HashMap<u64, Vec<(String, Vec<String>)>>,
    /// Data / structure tabs to load once the workspace is shown.
    pub restore_loads: Vec<u64>,
    pub restore_pending: bool,
    pub saved: Vec<SavedQuery>,
    #[cfg(debug_assertions)]
    pub debug_expand: Option<u64>,
    pub ctx: egui::Context,
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Everything a background task needs to open a client for one database.
#[derive(Clone)]
pub struct Spec {
    pub endpoint: Endpoint,
    pub ssh: Option<(u64, Arc<std::sync::Mutex<Option<sshconn::Target>>>)>,
    pub tunnels: tunnel::Registry,
    pub tx: mpsc::UnboundedSender<Msg>,
    pub ctx: egui::Context,
}

impl Spec {
    /// Connects (through the tunnel when configured).
    pub async fn open(&self) -> Result<Client, String> {
        let mut endpoint = self.endpoint.clone();
        if let Some(tunnel) = self.tunnel().await? {
            endpoint.host = "127.0.0.1".into();
            endpoint.port = tunnel.port;
        }
        Client::connect(&endpoint).await
    }

    /// The SSH tunnel of this connection (opened on first use).
    pub async fn tunnel(&self) -> Result<Option<Arc<tunnel::Tunnel>>, String> {
        let Some((ssh_host, target)) = &self.ssh else {
            return Ok(None);
        };
        let key = tunnel::key(*ssh_host, &self.endpoint.host, self.endpoint.port);
        let target = target.lock().unwrap().take();
        let (events, mut receiver) = mpsc::unbounded_channel();
        let forward = self.tx.clone();
        let ctx = self.ctx.clone();
        tokio::spawn(async move {
            while let Some(event) = receiver.recv().await {
                let _ = forward.send(Msg::Ssh { event });
                ctx.request_repaint();
            }
        });
        let registry = self.tunnels.clone();
        {
            let map = registry.lock().await;
            if let Some(existing) = map.get(&key) {
                if !existing.session.is_closed() {
                    return Ok(Some(existing.clone()));
                }
            }
        }
        let target = target.ok_or_else(|| "Không có thông tin đăng nhập SSH.".to_owned())?;
        tunnel::get_or_open(&registry, key, target, self.endpoint.host.clone(), self.endpoint.port, events, self.ctx.clone())
            .await
            .map(Some)
    }
}

impl Workspace {
    pub fn new(root: &std::path::Path, ctx: &egui::Context) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        let mut workspace = Self {
            conns: Connections::load(root),
            vault: ssh::vault::Vault::open_named(root, "db_vault.json"),
            tree: HashMap::new(),
            tabs: Vec::new(),
            active: None,
            next_id: 1,
            filter: String::new(),
            tx,
            rx,
            tunnels: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
            clients: HashMap::new(),
            asks: Vec::new(),
            dialog: None,
            notice: None,
            picking: None,
            completions: HashMap::new(),
            selected: None,
            reopen: HashMap::new(),
            data_root: root.to_path_buf(),
            saved_session: None,
            session_checked: Instant::now(),
            restore_tree: HashMap::new(),
            restore_loads: Vec::new(),
            restore_pending: false,
            #[cfg(debug_assertions)]
            debug_expand: None,
            saved: std::fs::read(root.join("db_queries.json")).ok().and_then(|d| serde_json::from_slice(&d).ok()).unwrap_or_default(),
            ctx: ctx.clone(),
        };
        workspace.load_session();
        workspace
    }

    /// Dev builds only (screenshots): `conn` (dialog), `query:<id>`,
    /// `data:<id>:<db>:<schema>:<table>`, `struct:…`, `backup:<id>:<db>`.
    #[cfg(debug_assertions)]
    pub fn debug_start(&mut self, spec: &str, ssh: &mut ssh::Workspace) {
        let parts: Vec<&str> = spec.split(':').collect();
        let id = |i: usize| parts.get(i).and_then(|v| v.parse::<u64>().ok()).unwrap_or(1);
        let text = |i: usize| parts.get(i).copied().unwrap_or("").to_owned();
        match parts.first().copied().unwrap_or("") {
            "tree" => {
                self.open_connection(id(1), ssh);
                self.debug_expand = Some(id(1));
            }
            "conn" => self.dialog = Some(dialogs::Dialog::Connection(Box::new(dialogs::ConnEditor::new(Connection::default(), false)))),
            "query" => {
                self.open_connection(id(1), ssh);
                let db = self.conn(id(1)).map(|c| c.initial_database()).unwrap_or_default();
                let sql = std::env::var("MAPAI_START_SQL").unwrap_or_default();
                self.open_query(id(1), &db, "public", sql.clone(), None);
                if !sql.is_empty() {
                    let tab = self.active.unwrap_or(0);
                    view::run_query(self, tab, sql, ssh);
                }
            }
            "data" | "struct" => {
                self.open_connection(id(1), ssh);
                let object = Object { kind: Kind::Table, name: text(4), detail: String::new() };
                if parts[0] == "data" {
                    self.open_data(id(1), &text(2), &text(3), object, ssh);
                } else {
                    self.open_structure(id(1), &text(2), &text(3), object, ssh);
                }
            }
            "backup" => {
                self.open_connection(id(1), ssh);
                self.dialog = Some(dialogs::Dialog::backup(self, id(1), &text(2)));
            }
            "backup-go" => {
                self.open_connection(id(1), ssh);
                if let dialogs::Dialog::Backup(mut b) = dialogs::Dialog::backup(self, id(1), &text(2)) {
                    b.target = Some(id(3));
                    b.to_local = true;
                    b.new_name = text(4);
                    b.replace = true;
                    dialogs::start_backup(self, &b, ssh);
                }
            }
            _ => {}
        }
    }

    pub fn running(&self) -> usize {
        self.tabs
            .iter()
            .filter(|tab| match &tab.kind {
                TabKind::Query(q) => q.running,
                TabKind::Job(job) => !job.stage().finished(),
                _ => false,
            })
            .count()
    }

    pub fn next(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    pub fn spawn<F>(&self, future: F)
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        sshconn::runtime().spawn(future);
    }

    pub fn send(&self) -> (mpsc::UnboundedSender<Msg>, egui::Context) {
        (self.tx.clone(), self.ctx.clone())
    }

    pub fn conn(&self, id: u64) -> Option<&Connection> {
        self.conns.get(id)
    }

    pub fn family(&self, id: u64) -> Family {
        self.conn(id).map(|c| c.family()).unwrap_or(Family::Postgres)
    }

    /// Builds the endpoint (decrypting the password) and SSH plan for a database.
    pub fn spec(&mut self, conn_id: u64, database: &str, ssh: &mut ssh::Workspace) -> Result<Spec, String> {
        let connection = self.conns.get(conn_id).cloned().ok_or("Kết nối đã bị xoá.")?;
        let password = if self.vault.has(conn_id) {
            self.vault.get(conn_id)?.map(|s| s.password.clone()).unwrap_or_default()
        } else {
            String::new()
        };
        let database = if database.is_empty() { connection.initial_database() } else { database.to_owned() };
        let endpoint = Endpoint {
            family: connection.family(),
            host: connection.host.trim().to_owned(),
            port: if connection.port == 0 { connection.engine.default_port() } else { connection.port },
            user: connection.user.trim().to_owned(),
            password: Zeroizing::new(password),
            database,
            ssl: connection.ssl,
            connect_timeout: Duration::from_secs(connection.timeout_secs.max(3) as u64),
            init_sql: connection.init_sql.clone(),
            read_only: connection.read_only,
            application_name: "Map AI".into(),
        };
        let ssh_plan = match connection.ssh_host {
            Some(host) if connection.family() != Family::Sqlite => {
                Some((host, Arc::new(std::sync::Mutex::new(Some(ssh.tunnel_target(host)?)))))
            }
            _ => None,
        };
        Ok(Spec {
            endpoint,
            ssh: ssh_plan,
            tunnels: self.tunnels.clone(),
            tx: self.tx.clone(),
            ctx: self.ctx.clone(),
        })
    }

    /// Runs `work` with the metadata client of (conn, db), connecting first if needed.
    pub fn with_client<F, Fut>(&mut self, conn: u64, db: &str, ssh: &mut ssh::Workspace, work: F)
    where
        F: FnOnce(Arc<Client>, mpsc::UnboundedSender<Msg>) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = ()> + Send + 'static,
    {
        let key: Key = (conn, db.to_owned());
        let cached = self.clients.get(&key).cloned();
        let spec = if cached.is_none() {
            match self.spec(conn, db, ssh) {
                Ok(spec) => Some(spec),
                Err(error) => {
                    let _ = self.tx.send(Msg::Failed { conn, db: Some(db.to_owned()), error });
                    return;
                }
            }
        } else {
            None
        };
        let (tx, ctx) = self.send();
        self.spawn(async move {
            let client = match cached {
                Some(client) => client,
                None => match spec.expect("spec").open().await {
                    Ok(client) => {
                        let client = Arc::new(client);
                        let _ = tx.send(Msg::Client { key: key.clone(), client: client.clone() });
                        client
                    }
                    Err(error) => {
                        let _ = tx.send(Msg::Failed { conn: key.0, db: Some(key.1.clone()), error });
                        ctx.request_repaint();
                        return;
                    }
                },
            };
            work(client, tx.clone()).await;
            ctx.request_repaint();
        });
    }

    // ───────────────────────────── Tree loading ─────────────────────────────

    pub fn open_connection(&mut self, conn: u64, ssh: &mut ssh::Workspace) {
        let Some(connection) = self.conns.get(conn).cloned() else { return };
        let request = self.next();
        let node = self.tree.entry(conn).or_default();
        node.open = true;
        if matches!(node.status, Some(Status::Loading) | Some(Status::Ready)) {
            return;
        }
        node.status = Some(Status::Loading);
        node.database_request = request;
        let db = connection.initial_database();
        self.with_client(conn, &db, ssh, move |client, tx| async move {
            let version = client.version();
            let result = client.databases().await;
            let _ = tx.send(Msg::Databases { conn, request, version, result });
        });
        if let Some(connection) = self.conns.get_mut(conn) {
            connection.last_used = now();
        }
        let _ = self.conns.save();
    }

    pub fn open_database(&mut self, conn: u64, db: &str, ssh: &mut ssh::Workspace) {
        let Some(node) = self.tree.get_mut(&conn).and_then(|n| n.dbs.iter_mut().find(|d| d.name == db)) else { return };
        node.open = true;
        if matches!(node.status, Status::Loading | Status::Ready) {
            return;
        }
        node.status = Status::Loading;
        let key: Key = (conn, db.to_owned());
        self.with_client(conn, db, ssh, move |client, tx| async move {
            let result = client.schemas().await;
            let _ = tx.send(Msg::Schemas { key: key.clone(), result });
            if client.family() == Family::Postgres {
                let sql = "SELECT nspname, COALESCE(obj_description(oid, 'pg_namespace'), '') FROM pg_namespace";
                if let Ok(outcome) = client.run(sql, 10_000).await {
                    let comments = outcome
                        .sets
                        .into_iter()
                        .flat_map(|s| s.rows)
                        .filter_map(|r| Some((r.first()?.clone()?, r.get(1)?.clone().unwrap_or_default())))
                        .collect();
                    let _ = tx.send(Msg::SchemaComments { key, comments });
                }
            }
        });
    }

    pub fn open_schema(&mut self, conn: u64, db: &str, schema: &str, ssh: &mut ssh::Workspace) {
        let Some(node) = self
            .tree
            .get_mut(&conn)
            .and_then(|n| n.dbs.iter_mut().find(|d| d.name == db))
            .and_then(|d| d.schemas.iter_mut().find(|s| s.name == schema))
        else {
            return;
        };
        node.open = true;
        if matches!(node.status, Status::Loading | Status::Ready) {
            return;
        }
        node.status = Status::Loading;
        let key: Key = (conn, db.to_owned());
        let schema = schema.to_owned();
        self.with_client(conn, db, ssh, move |client, tx| async move {
            let result = client.objects(&schema).await;
            let _ = tx.send(Msg::Objects { key, schema, result });
        });
    }

    /// Reloads a connection (all databases) or one database.
    pub fn refresh(&mut self, conn: u64, db: Option<&str>, ssh: &mut ssh::Workspace) {
        match db {
            None => {
                if let Some(node) = self.tree.get_mut(&conn) {
                    node.status = None;
                }
                self.open_connection(conn, ssh);
            }
            Some(db) => {
                let mut open_schemas = Vec::new();
                if let Some(node) = self.tree.get_mut(&conn).and_then(|n| n.dbs.iter_mut().find(|d| d.name == db)) {
                    open_schemas = node.schemas.iter().filter(|s| s.open).map(|s| s.name.clone()).collect();
                    node.status = Status::Idle;
                    node.schemas.clear();
                }
                self.completions.remove(&(conn, db.to_owned()));
                self.open_database(conn, db, ssh);
                if !open_schemas.is_empty() {
                    self.reopen.insert((conn, db.to_owned()), open_schemas);
                }
            }
        }
    }

    pub fn disconnect(&mut self, conn: u64) {
        self.tree.remove(&conn);
        self.clients.retain(|key, _| key.0 != conn);
        self.completions.retain(|key, _| key.0 != conn);
        for tab in &mut self.tabs {
            if tab.conn == conn {
                if let TabKind::Query(query) = &mut tab.kind {
                    query.client = None;
                }
            }
        }
        if let Some(connection) = self.conns.get(conn) {
            if let Some(host) = connection.ssh_host {
                let key = tunnel::key(host, connection.host.trim(), connection.port);
                let registry = self.tunnels.clone();
                self.spawn(async move {
                    registry.lock().await.remove(&key);
                });
            }
        }
    }

    // ───────────────────────────── Messages ─────────────────────────────

    pub fn poll(&mut self, ssh: &mut ssh::Workspace) {
        self.resume(ssh);
        self.save_session_soon();
        #[cfg(debug_assertions)]
        if let Some(conn) = self.debug_expand {
            let ready = self.tree.get(&conn).and_then(|n| n.dbs.iter().find(|d| d.status == Status::Ready).map(|d| d.name.clone()));
            if let Some(db) = ready {
                self.debug_expand = None;
                self.toggle_extra(conn, Some(db.clone()), Extra::Extensions, ssh);
                self.toggle_extra(conn, None, Extra::Users, ssh);
                if let Some(node) = self.tree.get_mut(&conn).and_then(|n| n.dbs.iter_mut().find(|d| d.name == db)) {
                    node.queries_open = true;
                    for schema in &mut node.schemas {
                        schema.open_kinds.clear();
                    }
                }
            }
        }
        while let Ok(message) = self.rx.try_recv() {
            self.handle(message, ssh);
        }
        let ready = self.picking.as_ref().and_then(|(_, receiver)| receiver.try_recv().ok());
        if let Some(result) = ready {
            let (pick, _) = self.picking.take().expect("picking");
            match result {
                Ok(Some(path)) => dialogs::picked(self, pick, path, ssh),
                Ok(None) => {}
                Err(error) => self.notice = Some((Feedback::Error, error.to_string())),
            }
        }
        // Keep job tabs animating while work is in flight.
        if self.running() > 0 {
            self.ctx.request_repaint_after(Duration::from_millis(250));
        }
    }

    fn handle(&mut self, message: Msg, ssh: &mut ssh::Workspace) {
        match message {
            Msg::Client { key, client } => {
                self.clients.insert(key, client);
            }
            Msg::Failed { conn, db, error } => {
                let node = self.tree.entry(conn).or_default();
                match db.and_then(|db| node.dbs.iter_mut().find(|d| d.name == db)) {
                    Some(db) if node.status == Some(Status::Ready) => db.status = Status::Failed(error),
                    _ => node.status = Some(Status::Failed(error)),
                }
            }
            Msg::Databases { conn, request, version, result } => {
                if self.tree.get(&conn).is_none_or(|node| node.database_request != request) {
                    return;
                }
                let show_system = self.conns.get(conn).is_some_and(|c| c.show_system);
                let family = self.family(conn);
                let initial = self.conns.get(conn).map(|c| c.initial_database()).unwrap_or_default();
                let restored = self.restored_dbs(conn);
                let node = self.tree.entry(conn).or_default();
                match result {
                    Ok(names) => {
                        node.version = version;
                        node.status = Some(Status::Ready);
                        let names: Vec<String> = names
                            .into_iter()
                            .filter(|name| show_system || !is_system_db(family, name) || *name == initial)
                            .collect();
                        let mut previous: HashMap<_, _> = std::mem::take(&mut node.dbs)
                            .into_iter().map(|db| (db.name.clone(), db)).collect();
                        let first_load = previous.is_empty();
                        node.dbs = names
                            .into_iter()
                            .map(|name| {
                                previous.remove(&name).unwrap_or_else(|| DbNode { name, open: false, status: Status::Idle, schemas: Vec::new(), extras: HashMap::new(), queries_open: false })
                            })
                            .collect();
                        // Open the default database right away (like DBX).
                        let reopen: Vec<String> = match restored {
                            // After a restart: exactly the databases that were open.
                            Some(dbs) => node.dbs.iter().filter(|d| dbs.contains(&d.name)).map(|d| d.name.clone()).collect(),
                            None => node
                                .dbs
                                .iter()
                                .filter(|d| d.open || (node.dbs.len() == 1 || d.name == initial) && first_load)
                                .map(|d| d.name.clone())
                                .collect(),
                        };
                        for db in reopen {
                            self.open_database(conn, &db, ssh);
                        }
                    }
                    Err(error) => node.status = Some(Status::Failed(error)),
                }
            }
            Msg::Schemas { key, result } => {
                let family = self.family(key.0);
                let restored = if result.is_ok() { self.restored_schemas(key.0, &key.1) } else { None };
                let Some(db) = self.tree.get_mut(&key.0).and_then(|n| n.dbs.iter_mut().find(|d| d.name == key.1)) else { return };
                match result {
                    Ok(mut names) => {
                        db.status = Status::Ready;
                        if names.is_empty() {
                            // Two-level databases: objects sit right under the database.
                            names.push(String::new());
                        }
                        db.schemas = names
                            .into_iter()
                            .map(|name| SchemaNode {
                                name,
                                open: false,
                                status: Status::Idle,
                                objects: Vec::new(),
                                open_kinds: HashSet::new(),
                                comment: String::new(),
                            })
                            .collect();
                        let reopen = self.reopen.remove(&key).unwrap_or_default();
                        let first = db.schemas.first().map(|s| s.name.clone());
                        let to_open: Vec<String> = if !reopen.is_empty() {
                            reopen
                        } else if let Some(schemas) = restored {
                            schemas
                        } else if db.schemas.len() == 1 || family == Family::Postgres {
                            first.into_iter().collect()
                        } else {
                            Vec::new()
                        };
                        for schema in to_open {
                            self.open_schema(key.0, &key.1, &schema, ssh);
                        }
                    }
                    Err(error) => db.status = Status::Failed(error),
                }
            }
            Msg::Objects { key, schema, result } => {
                let Some(node) = self
                    .tree
                    .get_mut(&key.0)
                    .and_then(|n| n.dbs.iter_mut().find(|d| d.name == key.1))
                    .and_then(|d| d.schemas.iter_mut().find(|s| s.name == schema))
                else {
                    return;
                };
                match result {
                    Ok(objects) => {
                        node.status = Status::Ready;
                        node.objects = objects;
                        let tables: Vec<String> = node.objects.iter().filter(|o| o.kind.has_rows()).map(|o| o.name.clone()).collect();
                        let completions = self.completions.entry(key).or_default();
                        for table in tables {
                            if !completions.tables.contains(&table) {
                                completions.tables.push(table);
                            }
                        }
                    }
                    Err(error) => node.status = Status::Failed(error),
                }
            }
            Msg::Ssh { event } => match event {
                sshconn::Event::HostKey(question) => self.asks.push(SshAsk::HostKey(question)),
                sshconn::Event::Secret(question) => self.asks.push(SshAsk::Secret(0, ssh::SecretPrompt::new(question))),
                sshconn::Event::Trust(known) => ssh.trust_key(known),
                _ => {}
            },
            Msg::Columns { key, table, result } => {
                if let Ok(columns) = result {
                    self.completions.entry(key).or_default().columns.insert(table.to_lowercase(), columns);
                }
            }
            Msg::RefreshTree { conn, db } => {
                if self.tree.get(&conn).is_some_and(|node| node.open || node.status.is_some()) {
                    let open = self.tree[&conn].open;
                    self.refresh(conn, db.as_deref(), ssh);
                    if let Some(node) = self.tree.get_mut(&conn) {
                        node.open = open;
                    }
                }
            }
            Msg::Done { refresh, result } => {
                let succeeded = result.is_ok();
                match result {
                    Ok(text) => self.notice = Some((Feedback::Success, text)),
                    Err(error) => self.notice = Some((Feedback::Error, error)),
                }
                if let Some((conn, db)) = refresh.filter(|_| succeeded) {
                    self.handle(Msg::RefreshTree { conn, db }, ssh);
                }
            }
            Msg::Copied { result } => match result {
                Ok(text) => {
                    self.ctx.copy_text(text);
                    self.notice = Some((Feedback::Success, "Đã sao chép.".into()));
                }
                Err(error) => self.notice = Some((Feedback::Error, error)),
            },
            Msg::SchemaComments { key, comments } => {
                if let Some(db) = self.tree.get_mut(&key.0).and_then(|n| n.dbs.iter_mut().find(|d| d.name == key.1)) {
                    for schema in &mut db.schemas {
                        if let Some((_, comment)) = comments.iter().find(|(name, _)| *name == schema.name) {
                            schema.comment = comment.clone();
                        }
                    }
                }
            }
            Msg::Extras { conn, db, extra, result } => {
                if let Some(node) = self.extra_mut(conn, db.as_deref(), extra) {
                    match result {
                        Ok(items) => {
                            node.items = items;
                            node.status = Some(Status::Ready);
                        }
                        Err(error) => node.status = Some(Status::Failed(error)),
                    }
                }
            }
            Msg::Tested { result } => {
                if let Some(dialogs::Dialog::Connection(editor)) = &mut self.dialog {
                    editor.testing = false;
                    editor.test = Some(result);
                }
            }
            Msg::Ddl { key, schema, title, result } => match result {
                Ok(sql) => self.open_query(key.0, &key.1, &schema, sql, Some(title)),
                Err(error) => self.notice = Some((Feedback::Error, error)),
            },
            other => view::handle(self, other, ssh),
        }
    }

    // ───────────────────────────── Tabs ─────────────────────────────

    pub fn open_query(&mut self, conn: u64, db: &str, schema: &str, sql: String, title: Option<String>) {
        let id = self.next();
        let count = self.tabs.iter().filter(|t| matches!(t.kind, TabKind::Query(_))).count() + 1;
        let tab = view::QueryTab::new(sql, schema, title.unwrap_or_else(|| format!("Query {count}")));
        self.tabs.push(Tab { id, conn, db: db.to_owned(), kind: TabKind::Query(Box::new(tab)) });
        self.active = Some(id);
    }

    pub fn open_data(&mut self, conn: u64, db: &str, schema: &str, object: Object, ssh: &mut ssh::Workspace) {
        if let Some(tab) = self.tabs.iter().find(|t| {
            t.conn == conn && t.db == db && matches!(&t.kind, TabKind::Data(d) if d.schema == schema && d.object.name == object.name)
        }) {
            self.active = Some(tab.id);
            return;
        }
        let id = self.next();
        self.tabs.push(Tab {
            id,
            conn,
            db: db.to_owned(),
            kind: TabKind::Data(Box::new(view::DataTab::new(schema, object))),
        });
        self.active = Some(id);
        view::load_page(self, id, ssh);
    }

    pub fn open_structure(&mut self, conn: u64, db: &str, schema: &str, object: Object, ssh: &mut ssh::Workspace) {
        let id = self.next();
        self.tabs.push(Tab {
            id,
            conn,
            db: db.to_owned(),
            kind: TabKind::Structure(Box::new(view::StructTab::new(schema, object))),
        });
        self.active = Some(id);
        view::load_structure(self, id, ssh);
    }

    pub fn open_activity(&mut self, conn: u64, db: &str, ssh: &mut ssh::Workspace) {
        let id = self.next();
        self.tabs.push(Tab { id, conn, db: db.to_owned(), kind: TabKind::Activity(Box::default()) });
        self.active = Some(id);
        view::load_activity(self, id, ssh);
    }

    pub fn open_job(&mut self, conn: u64, db: &str, job: Arc<backup::Job>) {
        self.tabs.push(Tab { id: job.id, conn, db: db.to_owned(), kind: TabKind::Job(job.clone()) });
        self.active = Some(job.id);
    }

    pub fn close_tab(&mut self, id: u64) {
        if let Some(index) = self.tabs.iter().position(|t| t.id == id) {
            let tab = self.tabs.remove(index);
            match tab.kind {
                TabKind::Query(query) => {
                    if let Some(client) = query.client.clone() {
                        let canceller = client.canceller();
                        let running = query.running;
                        // Cancel a running statement and close any paging cursor
                        // (an open cursor keeps a transaction and its locks).
                        self.spawn(async move {
                            if running {
                                let _ = canceller.cancel().await;
                            }
                            client.finish().await;
                        });
                    }
                }
                TabKind::Job(job) if !job.stage().finished() => job.cancel.store(true, std::sync::atomic::Ordering::Relaxed),
                _ => {}
            }
            if self.active == Some(id) {
                self.active = self.tabs.get(index.min(self.tabs.len().saturating_sub(1))).map(|t| t.id);
            }
        }
    }

    pub fn tab_mut(&mut self, id: u64) -> Option<&mut Tab> {
        self.tabs.iter_mut().find(|t| t.id == id)
    }

    /// Opens a file/save panel; the answer arrives in `poll`.
    pub fn pick(&mut self, pick: Pick, save_name: Option<String>, picker: crate::run::Picker) {
        if self.picking.is_some() {
            return;
        }
        let (send, receive) = std_mpsc::channel();
        let ctx = self.ctx.clone();
        let finish = move |result| {
            let _ = send.send(result);
            ctx.request_repaint();
        };
        match save_name {
            Some(name) => crate::run::save_path("Chọn nơi lưu tệp", &name, finish),
            None => crate::run::choose_path(picker, finish),
        }
        self.picking = Some((pick, receive));
    }
}

fn is_system_db(family: Family, name: &str) -> bool {
    match family {
        Family::Postgres => matches!(name, "postgres" | "rdsadmin" | "azure_maintenance" | "azure_sys" | "cloudsqladmin"),
        Family::SqlServer => matches!(name, "master" | "tempdb" | "model" | "msdb"),
        Family::ClickHouse => matches!(name, "system" | "INFORMATION_SCHEMA" | "information_schema"),
        _ => false,
    }
}

// ───────────────────────────── Sidebar ─────────────────────────────

/// One visible row of the connection tree.
#[derive(Clone)]
enum Row {
    Conn(u64),
    Db(u64, String),
    Schema(u64, String, String),
    Group(u64, String, String, Kind, usize),
    Object(u64, String, String, Object),
    Message(usize, String, bool),
    Extra(u64, Option<String>, Extra, Option<usize>),
    ExtraItem(u64, Option<String>, Extra, String, String),
    Queries(u64, String, usize),
    Saved(u64, String),
}

pub enum TreeAct {
    ToggleConn(u64),
    ToggleDb(u64, String),
    ToggleSchema(u64, String, String),
    ToggleGroup(u64, String, String, Kind),
    Query(u64, String, String),
    Data(u64, String, String, Object),
    Structure(u64, String, String, Object),
    Ddl(u64, String, String, Object),
    Refresh(u64, Option<String>),
    Edit(u64),
    Duplicate(u64),
    Remove(u64),
    Disconnect(u64),
    Activity(u64, String),
    Backup(u64, String),
    Restore(u64, Option<String>),
    CreateDb(u64),
    DropDb(u64, String),
    DropObject(u64, String, String, Object),
    Truncate(u64, String, String, Object),
    Export(u64, String, String, Object),
    Import(u64, String, String, Object),
    Template(u64, String, String, Kind),
    Select(u64, String, String, String),
    ToggleExtra(u64, Option<String>, Extra),
    DataNewTab(u64, String, String, Object),
    StructureAt(u64, String, String, Object, usize),
    Generate(u64, String, String, Object, menus::Gen, bool),
    RunSql(u64, String, String, String),
    Scalar(u64, String, String, String),
    OpenSql(u64, String, String, String, String),
    DropCascade(u64, String, String, Object),
    DropSchema(u64, String, String, bool),
    ExtraDdl(u64, Option<String>, Extra, String),
    ExtraTemplate(u64, Option<String>, Extra, Option<String>),
    DropExtra(u64, Option<String>, Extra, String),
    ToggleQueries(u64, String),
    OpenSaved(u64),
    RenameSaved(u64),
    DeleteSaved(u64),
}

impl Workspace {
    fn rows(&self) -> Vec<Row> {
        let query = self.filter.trim().to_lowercase();
        let mut rows = Vec::new();
        let mut connections: Vec<&Connection> = self.conns.list.iter().collect();
        connections.sort_by(|a, b| a.group.cmp(&b.group).then(a.title().to_lowercase().cmp(&b.title().to_lowercase())));
        for connection in connections {
            let node = self.tree.get(&connection.id);
            let conn_match = connection.matches(&query);
            let object_hits = !query.is_empty()
                && node.is_some_and(|n| n.dbs.iter().any(|d| d.schemas.iter().any(|s| s.objects.iter().any(|o| o.name.to_lowercase().contains(&query)))));
            if !conn_match && !object_hits {
                continue;
            }
            rows.push(Row::Conn(connection.id));
            let Some(node) = node else { continue };
            if !node.open && query.is_empty() {
                continue;
            }
            if let Some(Status::Failed(error)) = &node.status {
                rows.push(Row::Message(1, error.clone(), true));
                continue;
            }
            if node.status == Some(Status::Loading) {
                rows.push(Row::Message(1, "Đang kết nối…".into(), false));
            }
            for db in &node.dbs {
                rows.push(Row::Db(connection.id, db.name.clone()));
                if !db.open && query.is_empty() {
                    continue;
                }
                match &db.status {
                    Status::Loading => rows.push(Row::Message(2, "Đang tải…".into(), false)),
                    Status::Failed(error) => rows.push(Row::Message(2, error.clone(), true)),
                    _ => {}
                }
                let flat = db.schemas.len() == 1 && db.schemas[0].name.is_empty();
                for schema in &db.schemas {
                    let depth = if flat { 2 } else { 3 };
                    if !flat {
                        rows.push(Row::Schema(connection.id, db.name.clone(), schema.name.clone()));
                        if !schema.open && query.is_empty() {
                            continue;
                        }
                    }
                    match &schema.status {
                        Status::Loading => rows.push(Row::Message(depth, "Đang tải…".into(), false)),
                        Status::Failed(error) => rows.push(Row::Message(depth, error.clone(), true)),
                        _ => {}
                    }
                    let family = connection.family();
                    for &kind in Kind::shown(family) {
                        let objects: Vec<&Object> = schema
                            .objects
                            .iter()
                            .filter(|o| o.kind == kind && (query.is_empty() || o.name.to_lowercase().contains(&query)))
                            .collect();
                        // Like DBX: every group is listed, even empty ones (not while filtering).
                        if objects.is_empty() && (!query.is_empty() || schema.status != Status::Ready) {
                            continue;
                        }
                        rows.push(Row::Group(connection.id, db.name.clone(), schema.name.clone(), kind, objects.len()));
                        if !schema.open_kinds.contains(&kind) && query.is_empty() {
                            continue;
                        }
                        for object in objects {
                            rows.push(Row::Object(connection.id, db.name.clone(), schema.name.clone(), object.clone()));
                        }
                    }
                }
                if !query.is_empty() || db.status != Status::Ready {
                    continue;
                }
                let mut extras = Vec::new();
                if connection.family() == Family::Postgres {
                    extras.extend([Extra::Extensions, Extra::EventTriggers]);
                }
                for extra in extras {
                    let state = db.extras.get(&extra);
                    rows.push(Row::Extra(connection.id, Some(db.name.clone()), extra, state.filter(|s| s.status == Some(Status::Ready)).map(|s| s.items.len())));
                    self.extra_rows(&mut rows, connection.id, Some(&db.name), extra, state, 3);
                }
                let saved: Vec<&SavedQuery> = self.saved.iter().filter(|q| q.conn == connection.id && q.db == db.name).collect();
                rows.push(Row::Queries(connection.id, db.name.clone(), saved.len()));
                if db.queries_open {
                    for query in saved {
                        rows.push(Row::Saved(query.id, query.name.clone()));
                    }
                }
            }
            if query.is_empty() && node.status == Some(Status::Ready) && matches!(connection.family(), Family::Postgres | Family::MySql | Family::SqlServer) {
                let users = &node.users;
                rows.push(Row::Extra(connection.id, None, Extra::Users, (users.status == Some(Status::Ready)).then_some(users.items.len())));
                self.extra_rows(&mut rows, connection.id, None, Extra::Users, Some(users), 2);
            }
        }
        rows
    }

    pub fn sidebar(&mut self, ui: &mut egui::Ui, ssh: &mut ssh::Workspace) {
        let palette = design::colors(ui.ctx());
        let mut acts = Vec::new();
        ui.horizontal(|ui| {
            ui.add_space(4.0);
            let (icon, _) = ui.allocate_exact_size(vec2(24.0, 24.0), Sense::hover());
            ui.painter().rect_filled(icon, 6, palette.accent_soft);
            design::paint_icon(ui.painter(), icon.shrink(4.0), Icon::Database, palette.accent);
            ui.add_space(2.0);
            ui.label(design::headline("Database", 17.0));
        });
        ui.add_space(19.0);
        if design::primary_row(ui, Icon::Plus, "Kết nối mới").clicked() {
            self.dialog = Some(dialogs::Dialog::Connection(Box::new(dialogs::ConnEditor::new(Connection::default(), false))));
        }
        ui.add_space(8.0);
        // Filter box.
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::hover());
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
        let edit = child.add(
            egui::TextEdit::singleline(&mut self.filter)
                .hint_text("Lọc kết nối, bảng…")
                .desired_width(rect.width())
                .margin(Margin { left: 28, right: 8, top: 6, bottom: 6 }),
        );
        design::paint_icon(
            ui.painter(),
            Rect::from_center_size(pos2(rect.left() + 15.0, rect.center().y), vec2(13.0, 13.0)),
            Icon::Search,
            if edit.has_focus() { palette.ink } else { palette.faint },
        );
        ui.add_space(8.0);
        let rows = self.rows();
        if self.conns.list.is_empty() {
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                ui.add_space(10.0);
                ui.label(design::note("Chưa có kết nối nào."));
            });
        }
        egui::ScrollArea::vertical()
            .id_salt("db-tree")
            .auto_shrink([false, false])
            .max_height((ui.available_height() - 50.0).max(60.0))
            .show_rows(ui, 27.0, rows.len(), |ui, range| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for row in &rows[range] {
                    self.tree_row(ui, row, &mut acts);
                }
            });
        for act in acts {
            self.tree_act(act, ssh);
        }
    }

    fn tree_row(&self, ui: &mut egui::Ui, row: &Row, acts: &mut Vec<TreeAct>) {
        let palette = design::colors(ui.ctx());
        let width = ui.available_width();
        let (rect, response) = ui.allocate_exact_size(vec2(width, 27.0), Sense::click());
        let depth = match row {
            Row::Conn(_) => 0,
            Row::Db(..) => 1,
            Row::Schema(..) => 2,
            Row::Group(c, d, s, ..) | Row::Object(c, d, s, ..) => {
                let flat = s.is_empty();
                let _ = (c, d);
                if flat {
                    if matches!(row, Row::Group(..)) { 2 } else { 3 }
                } else if matches!(row, Row::Group(..)) {
                    3
                } else {
                    4
                }
            }
            Row::Message(depth, ..) => *depth,
            Row::Extra(_, Some(_), ..) | Row::Queries(..) => 2,
            Row::Extra(_, None, ..) => 1,
            Row::ExtraItem(_, Some(_), ..) | Row::Saved(..) => 3,
            Row::ExtraItem(_, None, ..) => 2,
        };
        let selected = match (row, &self.selected) {
            (Row::Object(c, d, s, o), Some((sc, sd, ss, so))) => c == sc && d == sd && s == ss && &o.name == so,
            _ => false,
        };
        let hovered = response.hovered();
        if selected {
            ui.painter().rect_filled(rect, 7, palette.selected);
        } else if hovered && !matches!(row, Row::Message(..)) {
            ui.painter().rect_filled(rect, 7, palette.hover);
        }
        let x0 = rect.left() + 4.0 + depth as f32 * 13.0;
        let cy = rect.center().y;
        let open = match row {
            Row::Conn(id) => Some(self.tree.get(id).is_some_and(|n| n.open)),
            Row::Db(c, d) => Some(self.db_node(*c, d).is_some_and(|n| n.open)),
            Row::Schema(c, d, s) => Some(self.schema_node(*c, d, s).is_some_and(|n| n.open)),
            Row::Group(c, d, s, k, _) => Some(self.schema_node(*c, d, s).is_some_and(|n| n.open_kinds.contains(k))),
            Row::Extra(c, d, e, _) => Some(self.extra_node(*c, d.as_deref(), *e).is_some_and(|n| n.open)),
            Row::Queries(c, d, _) => Some(self.db_node(*c, d).is_some_and(|n| n.queries_open)),
            _ => None,
        };
        if let Some(open) = open {
            // Disclosure chevron.
            let c = pos2(x0 + 5.0, cy);
            let pen = Stroke::new(1.3_f32, palette.faint);
            if open {
                ui.painter().line(vec![c + vec2(-3.0, -1.5), c + vec2(0.0, 1.5), c + vec2(3.0, -1.5)], pen);
            } else {
                ui.painter().line(vec![c + vec2(-1.5, -3.0), c + vec2(1.5, 0.0), c + vec2(-1.5, 3.0)], pen);
            }
        }
        let icon_rect = Rect::from_center_size(pos2(x0 + 22.0, cy), vec2(15.0, 15.0));
        let text_x = x0 + 34.0;
        let right = rect.right() - 8.0;
        let text = |label: &str, font: egui::FontId, color: Color32, max: f32| {
            let mut job = egui::text::LayoutJob::simple_singleline(label.to_owned(), font, color);
            job.wrap = egui::text::TextWrapping::truncate_at_width(max.max(20.0));
            let galley = ui.fonts(|f| f.layout_job(job));
            let width = galley.size().x;
            ui.painter().galley(pos2(text_x, cy - galley.size().y / 2.0), galley, color);
            width
        };
        match row {
            Row::Conn(id) => {
                let Some(connection) = self.conn(*id) else { return };
                engine_badge(ui.painter(), icon_rect.expand(1.5), connection.engine);
                let node = self.tree.get(id);
                let width = text(&connection.title(), design::medium_font(13.0), palette.ink, right - text_x - 14.0);
                if let Some(tag) = model::tag_color(connection.color) {
                    ui.painter().circle_filled(pos2(text_x + width + 8.0, cy), 3.0, tag);
                }
                let dot = match node.and_then(|n| n.status.as_ref()) {
                    Some(Status::Ready) => Some(palette.success),
                    Some(Status::Loading) => Some(palette.warning),
                    Some(Status::Failed(_)) => Some(palette.accent),
                    _ => None,
                };
                if let Some(dot) = dot {
                    ui.painter().circle_filled(pos2(right - 2.0, cy), 3.2, dot);
                }
                let response = response.on_hover_text(format!(
                    "{}{}",
                    connection.subtitle(),
                    node.filter(|n| !n.version.is_empty()).map(|n| format!("\n{}", n.version)).unwrap_or_default()
                ));
                if response.clicked() {
                    acts.push(TreeAct::ToggleConn(*id));
                }
                if response.double_clicked() {
                    acts.push(TreeAct::Query(*id, connection.initial_database(), String::new()));
                }
                let id = *id;
                let family = connection.family();
                let db = connection.initial_database();
                response.context_menu(|ui| {
                                        menu(ui, "New Query", || acts.push(TreeAct::Query(id, db.clone(), String::new())));
                    menu(ui, "Refresh", || acts.push(TreeAct::Refresh(id, None)));
                    menus::separator(ui);
                    if family != Family::Sqlite {
                        menu(ui, "Create Database…", || acts.push(TreeAct::CreateDb(id)));
                    }
                    menu(ui, "Backup…", || acts.push(TreeAct::Backup(id, db.clone())));
                    if matches!(family, Family::Postgres) {
                        menu(ui, "Restore from File…", || acts.push(TreeAct::Restore(id, None)));
                    }
                    if family != Family::Sqlite {
                        menu(ui, "Sessions", || acts.push(TreeAct::Activity(id, db.clone())));
                    }
                    menus::separator(ui);
                    menu(ui, "Edit Connection", || acts.push(TreeAct::Edit(id)));
                    menu(ui, "Duplicate", || acts.push(TreeAct::Duplicate(id)));
                    menu(ui, "Disconnect", || acts.push(TreeAct::Disconnect(id)));
                    danger(ui, "Delete Connection", || acts.push(TreeAct::Remove(id)));
                });
            }
            Row::Db(conn, db) => {
                design::paint_icon(ui.painter(), icon_rect, Icon::Database, palette.muted);
                let width = text(db, design::font(13.0), palette.ink, right - text_x - 12.0);
                if self.clients.contains_key(&(*conn, db.clone())) {
                    ui.painter().circle_filled(pos2(text_x + width + 7.0, cy), 3.0, palette.success);
                }
                if response.clicked() {
                    acts.push(TreeAct::ToggleDb(*conn, db.clone()));
                }
                if response.double_clicked() {
                    acts.push(TreeAct::Query(*conn, db.clone(), String::new()));
                }
                let family = self.family(*conn);
                let (conn, db) = (*conn, db.clone());
                response.context_menu(|ui| {
                                        menu(ui, "New Query", || acts.push(TreeAct::Query(conn, db.clone(), String::new())));
                    menu(ui, "Refresh", || acts.push(TreeAct::Refresh(conn, Some(db.clone()))));
                    let ctx = ui.ctx().clone();
                    menu(ui, "Copy Name", || ctx.copy_text(db.clone()));
                    menus::separator(ui);
                    menu(ui, "Backup…", || acts.push(TreeAct::Backup(conn, db.clone())));
                    if family == Family::Postgres {
                        menu(ui, "Restore into This Database…", || acts.push(TreeAct::Restore(conn, Some(db.clone()))));
                    }
                    if family != Family::Sqlite {
                        menu(ui, "Sessions", || acts.push(TreeAct::Activity(conn, db.clone())));
                        menus::separator(ui);
                        danger(ui, "Drop Database…", || acts.push(TreeAct::DropDb(conn, db.clone())));
                    }
                });
            }
            Row::Schema(conn, db, schema) => {
                design::paint_icon(ui.painter(), icon_rect, Icon::Folder, palette.warning);
                let width = text(schema, design::font(13.0), palette.ink, right - text_x);
                let comment = self.schema_node(*conn, db, schema).map(|s| s.comment.clone()).unwrap_or_default();
                if !comment.is_empty() && text_x + width + 24.0 < right {
                    let mut job = egui::text::LayoutJob::simple_singleline(comment, design::font(11.5), palette.faint);
                    job.wrap = egui::text::TextWrapping::truncate_at_width(right - text_x - width - 8.0);
                    let galley = ui.fonts(|f| f.layout_job(job));
                    ui.painter().galley(pos2(text_x + width + 8.0, cy - galley.size().y / 2.0), galley, palette.faint);
                }
                if response.clicked() {
                    acts.push(TreeAct::ToggleSchema(*conn, db.clone(), schema.clone()));
                }
                let family = self.family(*conn);
                let (conn, db, schema) = (*conn, db.clone(), schema.clone());
                response.context_menu(|ui| menus::schema_menu(ui, family, conn, &db, &schema, acts));
            }
            Row::Group(conn, db, schema, kind, count) => {
                paint_kind(ui.painter(), icon_rect, *kind);
                let width = text(kind.label(), design::font(13.0), palette.muted, right - text_x - 30.0);
                ui.painter().text(pos2(text_x + width + 6.0, cy), Align2::LEFT_CENTER, count.to_string(), design::font(11.5), palette.faint);
                if response.clicked() {
                    acts.push(TreeAct::ToggleGroup(*conn, db.clone(), schema.clone(), *kind));
                }
                let (conn, db, schema, kind) = (*conn, db.clone(), schema.clone(), *kind);
                response.context_menu(|ui| {
                                        if matches!(kind, Kind::Table | Kind::View | Kind::Function | Kind::Procedure) {
                        menu(ui, "Create New…", || acts.push(TreeAct::Template(conn, db.clone(), schema.clone(), kind)));
                    }
                    menu(ui, "Refresh", || acts.push(TreeAct::Refresh(conn, Some(db.clone()))));
                });
            }
            Row::Object(conn, db, schema, object) => {
                paint_kind(ui.painter(), icon_rect, object.kind);
                let detail = if object.kind == Kind::Function || object.kind == Kind::Procedure {
                    format!("({})", object.detail)
                } else {
                    String::new()
                };
                let width = text(&object.name, design::font(13.0), palette.ink, right - text_x);
                if !detail.is_empty() && text_x + width + 20.0 < right {
                    let mut job = egui::text::LayoutJob::simple_singleline(detail, design::font(11.5), palette.faint);
                    job.wrap = egui::text::TextWrapping::truncate_at_width(right - text_x - width - 6.0);
                    let galley = ui.fonts(|f| f.layout_job(job));
                    ui.painter().galley(pos2(text_x + width + 4.0, cy - galley.size().y / 2.0), galley, palette.faint);
                }
                let response = response.on_hover_text(if object.detail.is_empty() {
                    object.name.clone()
                } else {
                    format!("{} {}", object.name, object.detail)
                });
                if response.clicked() {
                    acts.push(TreeAct::Select(*conn, db.clone(), schema.clone(), object.name.clone()));
                }
                if response.double_clicked() {
                    if object.kind.has_rows() {
                        acts.push(TreeAct::Data(*conn, db.clone(), schema.clone(), object.clone()));
                    } else {
                        acts.push(TreeAct::Ddl(*conn, db.clone(), schema.clone(), object.clone()));
                    }
                }
                let family = self.family(*conn);
                let (conn, db, schema) = (*conn, db.clone(), schema.clone());
                response.context_menu(|ui| menus::object_menu(ui, family, conn, &db, &schema, object, acts));
            }
            Row::Extra(conn, db, extra, count) => {
                paint_extra(ui.painter(), icon_rect, *extra, palette);
                let width = text(extra.label(), design::font(13.0), palette.ink, right - text_x - 30.0);
                if let Some(count) = count {
                    ui.painter().text(pos2(text_x + width + 6.0, cy), Align2::LEFT_CENTER, count.to_string(), design::font(11.5), palette.faint);
                }
                if response.clicked() {
                    acts.push(TreeAct::ToggleExtra(*conn, db.clone(), *extra));
                }
                let (conn, db, extra) = (*conn, db.clone(), *extra);
                response.context_menu(|ui| {
                                        let label = match extra {
                        Extra::Extensions => "Add Extension…",
                        Extra::EventTriggers => "New Event Trigger…",
                        Extra::Users => "New User…",
                    };
                    menu(ui, label, || acts.push(TreeAct::ExtraTemplate(conn, db.clone(), extra, None)));
                    menu(ui, "Refresh", || {
                        acts.push(TreeAct::ToggleExtra(conn, db.clone(), extra));
                        acts.push(TreeAct::ToggleExtra(conn, db.clone(), extra));
                    });
                });
            }
            Row::ExtraItem(conn, db, extra, name, detail) => {
                paint_extra(ui.painter(), icon_rect, *extra, palette);
                let width = text(name, design::font(13.0), palette.ink, right - text_x);
                if !detail.is_empty() && text_x + width + 20.0 < right {
                    let mut job = egui::text::LayoutJob::simple_singleline(detail.clone(), design::font(11.5), palette.faint);
                    job.wrap = egui::text::TextWrapping::truncate_at_width(right - text_x - width - 8.0);
                    let galley = ui.fonts(|f| f.layout_job(job));
                    ui.painter().galley(pos2(text_x + width + 6.0, cy - galley.size().y / 2.0), galley, palette.faint);
                }
                if response.double_clicked() {
                    acts.push(TreeAct::ExtraDdl(*conn, db.clone(), *extra, name.clone()));
                }
                let (conn, db, extra, name) = (*conn, db.clone(), *extra, name.clone());
                response.context_menu(|ui| {
                                        menu(ui, "Open DDL", || acts.push(TreeAct::ExtraDdl(conn, db.clone(), extra, name.clone())));
                    if extra == Extra::Users {
                        menu(ui, "Change Password…", || acts.push(TreeAct::ExtraTemplate(conn, db.clone(), extra, Some(name.clone()))));
                    }
                    let ctx = ui.ctx().clone();
                    menu(ui, "Copy Name", || ctx.copy_text(name.clone()));
                    menus::separator(ui);
                    danger(ui, "Drop…", || acts.push(TreeAct::DropExtra(conn, db.clone(), extra, name.clone())));
                });
            }
            Row::Queries(conn, db, count) => {
                design::paint_icon(ui.painter(), icon_rect, Icon::Folder, Color32::from_rgb(70, 130, 220));
                let width = text("Queries", design::font(13.0), palette.ink, right - text_x - 30.0);
                ui.painter().text(pos2(text_x + width + 6.0, cy), Align2::LEFT_CENTER, count.to_string(), design::font(11.5), palette.faint);
                if response.clicked() {
                    acts.push(TreeAct::ToggleQueries(*conn, db.clone()));
                }
                let (conn, db) = (*conn, db.clone());
                response.context_menu(|ui| {
                                        menu(ui, "New Query", || acts.push(TreeAct::Query(conn, db.clone(), String::new())));
                });
            }
            Row::Saved(id, name) => {
                design::paint_icon(ui.painter(), icon_rect, Icon::File, palette.muted);
                text(name, design::font(13.0), palette.ink, right - text_x);
                if response.double_clicked() {
                    acts.push(TreeAct::OpenSaved(*id));
                }
                let id = *id;
                response.context_menu(|ui| {
                                        menu(ui, "Open", || acts.push(TreeAct::OpenSaved(id)));
                    menu(ui, "Rename…", || acts.push(TreeAct::RenameSaved(id)));
                    menus::separator(ui);
                    danger(ui, "Delete", || acts.push(TreeAct::DeleteSaved(id)));
                });
            }
            Row::Message(_, message, error) => {
                let mut job = egui::text::LayoutJob::simple_singleline(message.clone(), design::font(12.0), if *error { palette.accent } else { palette.faint });
                job.wrap = egui::text::TextWrapping::truncate_at_width(right - x0 - 8.0);
                let galley = ui.fonts(|f| f.layout_job(job));
                ui.painter().galley(pos2(x0 + 8.0, cy - galley.size().y / 2.0), galley, palette.ink);
                if *error {
                    response.on_hover_text(message);
                }
            }
        }
    }

    pub fn db_node(&self, conn: u64, db: &str) -> Option<&DbNode> {
        self.tree.get(&conn)?.dbs.iter().find(|d| d.name == db)
    }

    pub fn schema_node(&self, conn: u64, db: &str, schema: &str) -> Option<&SchemaNode> {
        self.db_node(conn, db)?.schemas.iter().find(|s| s.name == schema)
    }

    pub fn tree_act(&mut self, act: TreeAct, ssh: &mut ssh::Workspace) {
        match act {
            TreeAct::ToggleConn(id) => {
                let open = self.tree.get(&id).is_some_and(|n| n.open);
                if open {
                    self.tree.get_mut(&id).expect("node").open = false;
                } else {
                    self.open_connection(id, ssh);
                }
            }
            TreeAct::ToggleDb(conn, db) => {
                let open = self.db_node(conn, &db).is_some_and(|n| n.open);
                if open {
                    if let Some(node) = self.tree.get_mut(&conn).and_then(|n| n.dbs.iter_mut().find(|d| d.name == db)) {
                        node.open = false;
                    }
                } else {
                    self.open_database(conn, &db, ssh);
                }
            }
            TreeAct::ToggleSchema(conn, db, schema) => {
                let open = self.schema_node(conn, &db, &schema).is_some_and(|n| n.open);
                if open {
                    if let Some(node) = self.schema_mut(conn, &db, &schema) {
                        node.open = false;
                    }
                } else {
                    self.open_schema(conn, &db, &schema, ssh);
                }
            }
            TreeAct::ToggleGroup(conn, db, schema, kind) => {
                if let Some(node) = self.schema_mut(conn, &db, &schema) {
                    if !node.open_kinds.remove(&kind) {
                        node.open_kinds.insert(kind);
                    }
                    if node.status == Status::Idle {
                        self.open_schema(conn, &db, &schema, ssh);
                    }
                }
            }
            TreeAct::Query(conn, db, schema) => {
                let schema = if schema.is_empty() && self.family(conn) == Family::Postgres { "public".to_owned() } else { schema };
                self.open_query(conn, &db, &schema, String::new(), None);
            }
            TreeAct::Select(conn, db, schema, name) => {
                if name.starts_with("SELECT ") {
                    // Fill the query tab just opened.
                    if let Some(TabKind::Query(query)) = self.tabs.last_mut().map(|t| &mut t.kind) {
                        query.sql = name;
                    }
                } else {
                    self.selected = Some((conn, db, schema, name));
                }
            }
            TreeAct::Data(conn, db, schema, object) => self.open_data(conn, &db, &schema, object, ssh),
            TreeAct::Structure(conn, db, schema, object) => self.open_structure(conn, &db, &schema, object, ssh),
            TreeAct::Ddl(conn, db, schema, object) => {
                let key: Key = (conn, db.clone());
                let title = object.name.clone();
                let schema_name = schema.clone();
                self.with_client(conn, &db, ssh, move |client, tx| async move {
                    let result = client.ddl(&schema_name, &object).await;
                    let _ = tx.send(Msg::Ddl { key, schema: schema_name, title, result });
                });
            }
            TreeAct::Refresh(conn, db) => self.refresh(conn, db.as_deref(), ssh),
            TreeAct::Edit(id) => {
                if let Some(connection) = self.conns.get(id).cloned() {
                    let saved = connection.saved_password;
                    self.dialog = Some(dialogs::Dialog::Connection(Box::new(dialogs::ConnEditor::new(connection, saved))));
                }
            }
            TreeAct::Duplicate(id) => {
                if let Some(mut connection) = self.conns.get(id).cloned() {
                    connection.id = 0;
                    connection.name = format!("{} (bản sao)", connection.title());
                    connection.saved_password = false;
                    self.dialog = Some(dialogs::Dialog::Connection(Box::new(dialogs::ConnEditor::new(connection, false))));
                }
            }
            TreeAct::Remove(id) => self.dialog = Some(dialogs::Dialog::confirm_remove(self, id)),
            TreeAct::Disconnect(id) => self.disconnect(id),
            TreeAct::Activity(conn, db) => self.open_activity(conn, &db, ssh),
            TreeAct::Backup(conn, db) => self.dialog = Some(dialogs::Dialog::backup(self, conn, &db)),
            TreeAct::Restore(conn, db) => self.dialog = Some(dialogs::Dialog::restore(self, conn, db)),
            TreeAct::CreateDb(conn) => self.dialog = Some(dialogs::Dialog::CreateDb { conn, name: String::new() }),
            TreeAct::DropDb(conn, db) => self.dialog = Some(dialogs::Dialog::drop_db(conn, &db)),
            TreeAct::DropObject(conn, db, schema, object) => self.dialog = Some(dialogs::Dialog::drop_object(self, conn, &db, &schema, object)),
            TreeAct::Truncate(conn, db, schema, object) => self.dialog = Some(dialogs::Dialog::truncate(self, conn, &db, &schema, object)),
            TreeAct::Export(conn, db, schema, object) => {
                let family = self.family(conn);
                let table = family.qualified(&schema, &object.name);
                self.dialog = Some(dialogs::Dialog::Export(dialogs::ExportPlan {
                    conn,
                    db,
                    setup: None,
                    sql: format!("SELECT * FROM {table}"),
                    table,
                    name: object.name.clone(),
                    format: transfer::Format::Csv,
                }));
            }
            TreeAct::Import(conn, db, schema, object) => {
                self.dialog = Some(dialogs::Dialog::Import(Box::new(dialogs::ImportPlan::new(conn, &db, &schema, &object.name))));
                self.pick(Pick::ImportFile, None, crate::run::Picker::File);
            }
            TreeAct::Template(conn, db, schema, kind) => {
                let sql = view::template(self.family(conn), &schema, kind);
                self.open_query(conn, &db, &schema, sql, Some(format!("{} mới", kind.noun())));
            }
            TreeAct::ToggleExtra(conn, db, extra) => self.toggle_extra(conn, db, extra, ssh),
            TreeAct::DataNewTab(conn, db, schema, object) => {
                let id = self.next();
                self.tabs.push(Tab { id, conn, db: db.clone(), kind: TabKind::Data(Box::new(view::DataTab::new(&schema, object))) });
                self.active = Some(id);
                view::load_page(self, id, ssh);
            }
            TreeAct::StructureAt(conn, db, schema, object, section) => {
                self.open_structure(conn, &db, &schema, object, ssh);
                if let Some(TabKind::Structure(s)) = self.tabs.last_mut().map(|t| &mut t.kind) {
                    s.section = section;
                }
            }
            TreeAct::Generate(conn, db, schema, object, gen, copy) => {
                let family = self.family(conn);
                if gen == menus::Gen::Call {
                    let text = menus::generate(family, &schema, &object, None, gen, None);
                    if copy {
                        self.ctx.copy_text(text);
                    } else {
                        self.open_query(conn, &db, &schema, text, Some(object.name.clone()));
                    }
                    return;
                }
                let key: Key = (conn, db.clone());
                let title = object.name.clone();
                let schema_name = schema.clone();
                self.with_client(conn, &db, ssh, move |client, tx| async move {
                    let needs_columns = object.kind.has_rows() && gen != menus::Gen::Create;
                    let structure = if needs_columns { client.structure(&schema_name, &object.name).await.ok() } else { None };
                    let ddl = if gen == menus::Gen::Create { Some(client.ddl(&schema_name, &object).await) } else { None };
                    let result = match ddl {
                        Some(Err(error)) => Err(error),
                        Some(Ok(ddl)) => Ok(menus::generate(family, &schema_name, &object, None, gen, Some(ddl))),
                        None => Ok(menus::generate(family, &schema_name, &object, structure.as_ref(), gen, None)),
                    };
                    if copy {
                        let _ = tx.send(Msg::Copied { result });
                    } else {
                        let _ = tx.send(Msg::Ddl { key, schema: schema_name, title, result });
                    }
                });
            }
            TreeAct::RunSql(conn, db, sql, done) => {
                self.with_client(conn, &db, ssh, move |client, tx| async move {
                    let result = client.run(&sql, 1).await.map(|_| done);
                    let _ = tx.send(Msg::Done { refresh: None, result });
                });
            }
            TreeAct::Scalar(conn, db, sql, label) => {
                self.with_client(conn, &db, ssh, move |client, tx| async move {
                    let result = client.run(&sql, 1).await.map(|outcome| {
                        let value = outcome
                            .sets
                            .iter()
                            .rev()
                            .find_map(|s| s.rows.first().and_then(|r| r.first().cloned().flatten()))
                            .unwrap_or_else(|| "NULL".into());
                        label.replacen("{}", &value, 1)
                    });
                    let _ = tx.send(Msg::Done { refresh: None, result });
                });
            }
            TreeAct::OpenSql(conn, db, schema, title, sql) => self.open_query(conn, &db, &schema, sql, Some(title)),
            TreeAct::DropCascade(conn, db, schema, object) => {
                let mut dialog = dialogs::Dialog::drop_object(self, conn, &db, &schema, object);
                if let dialogs::Dialog::Confirm { body, action: dialogs::ConfirmAction::Run { sql, .. }, .. } = &mut dialog {
                    sql.push_str(" CASCADE");
                    *body = format!("Xoá luôn mọi đối tượng phụ thuộc. Không thể hoàn tác.\n\n{sql};");
                }
                self.dialog = Some(dialog);
            }
            TreeAct::DropSchema(conn, db, schema, cascade) => {
                let family = self.family(conn);
                let sql = format!("DROP SCHEMA {}{}", family.quote_ident(&schema), if cascade { " CASCADE" } else { "" });
                self.dialog = Some(dialogs::Dialog::Confirm {
                    title: format!("Xoá schema {schema}?"),
                    body: format!("Chạy lệnh sau? Không thể hoàn tác.\n\n{sql};"),
                    button: "Xoá schema".into(),
                    typed: if cascade { Some((schema.clone(), String::new())) } else { None },
                    action: dialogs::ConfirmAction::Run { conn, db: db.clone(), sql, refresh: Some((conn, Some(db))), done: format!("Đã xoá schema {schema}") },
                });
            }
            TreeAct::ExtraDdl(conn, db, extra, name) => self.extra_ddl(conn, db, extra, name, ssh),
            TreeAct::ExtraTemplate(conn, db, extra, name) => {
                let family = self.family(conn);
                let target = db.clone().unwrap_or_else(|| self.conn(conn).map(|c| c.initial_database()).unwrap_or_default());
                let sql = extra_template(family, extra, name.as_deref(), &target);
                let title = match (&extra, &name) {
                    (Extra::Users, Some(name)) => format!("Mật khẩu {name}"),
                    _ => format!("{} mới", extra.label()),
                };
                self.open_query(conn, &target, if family == Family::Postgres { "public" } else { "" }, sql, Some(title));
            }
            TreeAct::DropExtra(conn, db, extra, name) => {
                let family = self.family(conn);
                let target = db.clone().unwrap_or_else(|| self.conn(conn).map(|c| c.initial_database()).unwrap_or_default());
                let sql = match (family, extra) {
                    (_, Extra::Extensions) => format!("DROP EXTENSION {}", family.quote_ident(&name)),
                    (_, Extra::EventTriggers) => format!("DROP EVENT TRIGGER {}", family.quote_ident(&name)),
                    (Family::MySql, Extra::Users) => {
                        let (user, host) = name.rsplit_once('@').unwrap_or((&name, "%"));
                        format!("DROP USER {}@{}", family.quote_literal(user), family.quote_literal(host))
                    }
                    (Family::SqlServer, Extra::Users) => format!("DROP LOGIN {}", family.quote_ident(&name)),
                    (_, Extra::Users) => format!("DROP ROLE {}", family.quote_ident(&name)),
                };
                self.dialog = Some(dialogs::Dialog::Confirm {
                    title: format!("Xoá {}?", name),
                    body: format!("Chạy lệnh sau? Không thể hoàn tác.\n\n{sql};"),
                    button: "Xoá".into(),
                    typed: None,
                    action: dialogs::ConfirmAction::Run { conn, db: target, sql, refresh: None, done: format!("Đã xoá {name}") },
                });
                if let Some(node) = self.extra_mut(conn, db.as_deref(), extra) {
                    node.status = None;
                    node.open = false;
                }
            }
            TreeAct::ToggleQueries(conn, db) => {
                if let Some(node) = self.tree.get_mut(&conn).and_then(|n| n.dbs.iter_mut().find(|d| d.name == db)) {
                    node.queries_open = !node.queries_open;
                }
            }
            TreeAct::OpenSaved(id) => {
                if let Some(tab) = self.tabs.iter().find(|t| matches!(&t.kind, TabKind::Query(q) if q.saved_id == Some(id))) {
                    self.active = Some(tab.id);
                } else if let Some(saved) = self.saved.iter().find(|q| q.id == id).cloned() {
                    let schema = if self.family(saved.conn) == Family::Postgres { "public" } else { "" };
                    self.open_query(saved.conn, &saved.db, schema, saved.sql.clone(), Some(saved.name.clone()));
                    if let Some(TabKind::Query(query)) = self.tabs.last_mut().map(|t| &mut t.kind) {
                        query.saved_id = Some(id);
                    }
                }
            }
            TreeAct::RenameSaved(id) => {
                if let Some(saved) = self.saved.iter().find(|q| q.id == id) {
                    self.dialog = Some(dialogs::Dialog::SaveQuery { tab: None, id: Some(id), name: saved.name.clone() });
                }
            }
            TreeAct::DeleteSaved(id) => {
                self.saved.retain(|q| q.id != id);
                self.save_queries();
                for tab in &mut self.tabs {
                    if let TabKind::Query(query) = &mut tab.kind {
                        if query.saved_id == Some(id) {
                            query.saved_id = None;
                        }
                    }
                }
            }
        }
    }

    pub fn extra_node(&self, conn: u64, db: Option<&str>, extra: Extra) -> Option<&ExtraNode> {
        let node = self.tree.get(&conn)?;
        match db {
            None => Some(&node.users),
            Some(db) => node.dbs.iter().find(|d| d.name == db)?.extras.get(&extra),
        }
    }

    pub fn extra_mut(&mut self, conn: u64, db: Option<&str>, extra: Extra) -> Option<&mut ExtraNode> {
        let node = self.tree.get_mut(&conn)?;
        match db {
            None => Some(&mut node.users),
            Some(db) => Some(node.dbs.iter_mut().find(|d| d.name == db)?.extras.entry(extra).or_default()),
        }
    }

    fn extra_rows(&self, rows: &mut Vec<Row>, conn: u64, db: Option<&str>, extra: Extra, state: Option<&ExtraNode>, depth: usize) {
        let Some(state) = state.filter(|s| s.open) else { return };
        match &state.status {
            Some(Status::Loading) => rows.push(Row::Message(depth, "Đang tải…".into(), false)),
            Some(Status::Failed(error)) => rows.push(Row::Message(depth, error.clone(), true)),
            _ => {
                for (name, detail) in &state.items {
                    rows.push(Row::ExtraItem(conn, db.map(str::to_owned), extra, name.clone(), detail.clone()));
                }
            }
        }
    }

    fn toggle_extra(&mut self, conn: u64, db: Option<String>, extra: Extra, ssh: &mut ssh::Workspace) {
        let family = self.family(conn);
        let target = db.clone().unwrap_or_else(|| self.conn(conn).map(|c| c.initial_database()).unwrap_or_default());
        let Some(node) = self.extra_mut(conn, db.as_deref(), extra) else { return };
        node.open = !node.open;
        if !node.open || matches!(node.status, Some(Status::Loading) | Some(Status::Ready)) {
            return;
        }
        node.status = Some(Status::Loading);
        let sql = extra_list_sql(family, extra).to_owned();
        self.with_client(conn, &target, ssh, move |client, tx| async move {
            let result = client.run(&sql, 100_000).await.map(|outcome| {
                outcome
                    .sets
                    .into_iter()
                    .flat_map(|s| s.rows)
                    .filter_map(|r| Some((r.first()?.clone()?, r.get(1).cloned().flatten().unwrap_or_default())))
                    .collect()
            });
            let _ = tx.send(Msg::Extras { conn, db, extra, result });
        });
    }

    fn extra_ddl(&mut self, conn: u64, db: Option<String>, extra: Extra, name: String, ssh: &mut ssh::Workspace) {
        let family = self.family(conn);
        let target = db.clone().unwrap_or_else(|| self.conn(conn).map(|c| c.initial_database()).unwrap_or_default());
        let detail = self.extra_node(conn, db.as_deref(), extra).and_then(|n| n.items.iter().find(|(n2, _)| *n2 == name).map(|(_, d)| d.clone())).unwrap_or_default();
        if extra == Extra::Extensions {
            let sql = format!("CREATE EXTENSION IF NOT EXISTS {} VERSION {};\n", family.quote_ident(&name), family.quote_literal(&detail));
            self.open_query(conn, &target, "public", sql, Some(name));
            return;
        }
        let key: Key = (conn, target.clone());
        let schema = if family == Family::Postgres { "public".to_owned() } else { String::new() };
        let statements = extra_ddl_sql(family, extra, &name);
        let title = name.clone();
        self.with_client(conn, &target, ssh, move |client, tx| async move {
            let mut lines = Vec::new();
            let mut error = None;
            for statement in statements {
                match client.run(&statement, 10_000).await {
                    Ok(outcome) => {
                        for set in outcome.sets {
                            for row in set.rows {
                                if let Some(Some(line)) = row.into_iter().last() {
                                    lines.push(line);
                                }
                            }
                        }
                    }
                    Err(e) => error = Some(e),
                }
            }
            let result = if lines.is_empty() { Err(error.unwrap_or_else(|| "Không đọc được định nghĩa.".into())) } else { Ok(lines.join("\n") + "\n") };
            let _ = tx.send(Msg::Ddl { key, schema, title, result });
        });
    }

    pub fn save_queries(&self) {
        if let Ok(data) = serde_json::to_vec_pretty(&self.saved) {
            let _ = crate::ssh::vault::write_private(&self.data_root.join("db_queries.json"), &data);
        }
    }

    fn schema_mut(&mut self, conn: u64, db: &str, schema: &str) -> Option<&mut SchemaNode> {
        self.tree.get_mut(&conn)?.dbs.iter_mut().find(|d| d.name == db)?.schemas.iter_mut().find(|s| s.name == schema)
    }

    // ───────────────────────────── Main area ─────────────────────────────

    /// Connection / database / schema the user is working in.
    fn context(&self) -> Option<(u64, String, String)> {
        if let Some(tab) = self.active.and_then(|id| self.tabs.iter().find(|t| t.id == id)) {
            let schema = match &tab.kind {
                TabKind::Query(q) => q.schema.clone(),
                TabKind::Data(d) => d.schema.clone(),
                TabKind::Structure(s) => s.schema.clone(),
                _ => String::new(),
            };
            if self.conn(tab.conn).is_some() {
                return Some((tab.conn, tab.db.clone(), schema));
            }
        }
        if let Some((conn, db, schema, _)) = &self.selected {
            return Some((*conn, db.clone(), schema.clone()));
        }
        let mut open: Vec<(&u64, &ConnNode)> = self.tree.iter().filter(|(_, n)| n.open).collect();
        open.sort_by_key(|(id, _)| **id);
        if let Some((conn, node)) = open.first() {
            if let Some(db) = node.dbs.iter().find(|d| d.open).or(node.dbs.first()) {
                return Some((**conn, db.name.clone(), String::new()));
            }
        }
        let connection = self.conns.list.first()?;
        Some((connection.id, connection.initial_database(), String::new()))
    }

    /// The object selected in the tree, if it is loaded.
    fn selected_object(&self) -> Option<(u64, String, String, Object)> {
        let (conn, db, schema, name) = self.selected.clone()?;
        let object = self.db_node(conn, &db)?.schemas.iter().find(|s| s.name == schema)?.objects.iter().find(|o| o.name == name)?.clone();
        Some((conn, db, schema, object))
    }

    /// DataGrip-style shortcuts that work anywhere in the workspace.
    fn shortcuts(&mut self, ctx: &egui::Context, ssh: &mut ssh::Workspace) {
        use keys::Action as A;
        if self.dialog.is_some() {
            return;
        }
        if keys::pressed(ctx, A::Help) {
            self.dialog = Some(dialogs::Dialog::Shortcuts);
            return;
        }
        if keys::pressed(ctx, A::GoTo) {
            self.dialog = Some(dialogs::Dialog::GoTo { query: String::new(), selected: 0 });
            return;
        }
        if keys::pressed(ctx, A::NewQuery) {
            if let Some((conn, db, schema)) = self.context() {
                self.tree_act(TreeAct::Query(conn, db, schema), ssh);
            }
        }
        if keys::pressed(ctx, A::CloseTab) {
            if let Some(id) = self.active {
                self.close_tab(id);
            }
        }
        let step = if keys::pressed(ctx, A::NextTab) {
            Some(true)
        } else if keys::pressed(ctx, A::PrevTab) {
            Some(false)
        } else {
            None
        };
        if let (Some(forward), false) = (step, self.tabs.is_empty()) {
            let n = self.tabs.len();
            let index = self.active.and_then(|id| self.tabs.iter().position(|t| t.id == id));
            let next = match (index, forward) {
                (Some(i), true) => (i + 1) % n,
                (Some(i), false) => (i + n - 1) % n,
                (None, true) => 0,
                (None, false) => n - 1,
            };
            self.active = Some(self.tabs[next].id);
        }
        if ctx.wants_keyboard_input() {
            return;
        }
        // Data and session tabs refresh themselves.
        let own_refresh = self.active.and_then(|id| self.tabs.iter().find(|t| t.id == id)).is_some_and(|t| matches!(t.kind, TabKind::Data(_) | TabKind::Activity(_)));
        if !own_refresh && keys::pressed(ctx, A::Refresh) {
            match self.selected.clone() {
                Some((conn, db, _, _)) => self.tree_act(TreeAct::Refresh(conn, Some(db)), ssh),
                None => {
                    let open: Vec<u64> = self.tree.iter().filter(|(_, n)| n.open).map(|(id, _)| *id).collect();
                    for conn in open {
                        self.tree_act(TreeAct::Refresh(conn, None), ssh);
                    }
                }
            }
        }
        if keys::pressed(ctx, A::OpenData) {
            if let Some((conn, db, schema, object)) = self.selected_object() {
                if object.kind.has_rows() {
                    self.tree_act(TreeAct::Data(conn, db, schema, object), ssh);
                } else {
                    self.tree_act(TreeAct::Ddl(conn, db, schema, object), ssh);
                }
            }
        }
        if keys::pressed(ctx, A::OpenDdl) {
            if let Some((conn, db, schema, object)) = self.selected_object() {
                self.tree_act(TreeAct::Ddl(conn, db, schema, object), ssh);
            }
        }
    }

    /// Objects already loaded in the tree that match `query` (best first).
    pub fn find_objects(&self, query: &str, limit: usize) -> Vec<(u64, String, String, Object)> {
        let needle = query.trim().to_lowercase();
        let mut hits: Vec<(u8, bool, usize, (u64, String, String, Object))> = Vec::new();
        for (conn, node) in &self.tree {
            for db in &node.dbs {
                for schema in &db.schemas {
                    for object in &schema.objects {
                        let name = object.name.to_lowercase();
                        let rank = if needle.is_empty() {
                            3
                        } else if name == needle {
                            0
                        } else if name.starts_with(&needle) {
                            1
                        } else if name.contains(&needle) {
                            2
                        } else if !needle.contains('_') && name.replace('_', "").contains(&needle) {
                            3
                        } else {
                            continue;
                        };
                        // Tables and views before sequences and routines.
                        hits.push((rank, !object.kind.has_rows(), name.len(), (*conn, db.name.clone(), schema.name.clone(), object.clone())));
                    }
                }
            }
        }
        hits.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)).then(a.3 .3.name.cmp(&b.3 .3.name)));
        hits.into_iter().take(limit).map(|(_, _, _, hit)| hit).collect()
    }

    pub fn show(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, ssh: &mut ssh::Workspace) {
        self.poll(ssh);
        self.shortcuts(ctx, ssh);
        let palette = design::colors(ctx);
        egui::TopBottomPanel::top("db-tabs")
            .frame(Frame::new().fill(palette.canvas).inner_margin(Margin::symmetric(12, 8)))
            .show_separator_line(true)
            .show_inside(ui, |ui| self.tab_strip(ui));
        let active = self.active.and_then(|id| self.tabs.iter().position(|t| t.id == id));
        match active {
            None => {
                egui::CentralPanel::default()
                    .frame(Frame::new().fill(palette.canvas))
                    .show_inside(ui, |ui| self.home(ui, ssh));
            }
            Some(index) => view::show_tab(self, ui, ctx, index, ssh),
        }
        dialogs::show(self, ctx, ssh);
        self.ssh_dialogs(ctx, ssh);
        if let Some((kind, text)) = self.notice.clone() {
            egui::Area::new(egui::Id::new("db-notice"))
                .order(egui::Order::Foreground)
                .anchor(Align2::CENTER_BOTTOM, vec2(0.0, -22.0))
                .show(ctx, |ui| {
                    design::panel(ctx).shadow(design::soft_shadow()).inner_margin(Margin::same(4)).show(ui, |ui| {
                        ui.set_max_width(520.0);
                        if design::feedback(ui, kind, &text, true) {
                            self.notice = None;
                        }
                    });
                });
        }
    }

    fn ssh_dialogs(&mut self, ctx: &egui::Context, ssh: &mut ssh::Workspace) {
        let Some(ask) = self.asks.first_mut() else { return };
        match ask {
            SshAsk::HostKey(question) => {
                if let Some(trust) = ssh::host_key_modal(ctx, question) {
                    if let SshAsk::HostKey(question) = self.asks.remove(0) {
                        let _ = question.reply.send(trust);
                    }
                }
            }
            SshAsk::Secret(host, prompt) => {
                let host = *host;
                if let Some(action) = ssh::secret_modal(ctx, prompt) {
                    if let SshAsk::Secret(_, prompt) = self.asks.remove(0) {
                        match action {
                            ssh::SecretAction::Submit => {
                                let answer = Zeroizing::new(prompt.input.clone());
                                if prompt.save && host != 0 {
                                    ssh.remember_secret(host, prompt.question.kind, &prompt.input);
                                }
                                ssh::answer_secret(prompt, Some(answer));
                            }
                            ssh::SecretAction::Cancel => ssh::answer_secret(prompt, None),
                        }
                    }
                }
            }
        }
    }

    fn tab_strip(&mut self, ui: &mut egui::Ui) {
        let palette = design::colors(ui.ctx());
        let mut activate = None;
        let mut close = None;
        ui.horizontal(|ui| {
            ui.set_min_height(30.0);
            ui.spacing_mut().item_spacing.x = 4.0;
            let home = self.active.is_none();
            let (rect, response) = ui.allocate_exact_size(vec2(118.0, 30.0), Sense::click());
            paint_tab(ui, rect, home, response.hovered());
            design::paint_icon(ui.painter(), Rect::from_center_size(pos2(rect.left() + 18.0, rect.center().y), vec2(15.0, 15.0)), Icon::Grid, if home { palette.accent } else { palette.muted });
            ui.painter().text(pos2(rect.left() + 32.0, rect.center().y), Align2::LEFT_CENTER, "Tổng quan", if home { design::medium_font(13.0) } else { design::font(13.0) }, if home { palette.ink } else { palette.muted });
            if response.clicked() {
                activate = Some(None);
            }
            if !self.tabs.is_empty() {
                let (sep, _) = ui.allocate_exact_size(vec2(9.0, 30.0), Sense::hover());
                ui.painter().vline(sep.center().x, sep.y_range().shrink(7.0), Stroke::new(1.0_f32, palette.border));
            }
            egui::ScrollArea::horizontal()
                .id_salt("db-tab-scroll")
                .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        for tab in &self.tabs {
                            let (title, icon_kind) = view::tab_title(self, tab);
                            let active = self.active == Some(tab.id);
                            let text_width = ui.fonts(|f| f.layout_no_wrap(title.clone(), design::font(13.0), palette.ink).size().x);
                            let width = (text_width + 64.0).clamp(120.0, 240.0);
                            let (rect, response) = ui.allocate_exact_size(vec2(width, 30.0), Sense::click());
                            let close_rect = Rect::from_center_size(pos2(rect.right() - 15.0, rect.center().y), vec2(20.0, 20.0));
                            let close_response = ui.interact(close_rect, ui.id().with(("db-close", tab.id)), Sense::click());
                            paint_tab(ui, rect, active, response.hovered() || close_response.hovered());
                            if let Some(color) = self.conn(tab.conn).and_then(|c| model::tag_color(c.color)) {
                                ui.painter().hline(rect.x_range().shrink(8.0), rect.bottom() - 1.5, Stroke::new(2.0_f32, color));
                            }
                            let icon = Rect::from_center_size(pos2(rect.left() + 16.0, rect.center().y), vec2(14.0, 14.0));
                            match icon_kind {
                                Some(kind) => paint_kind(ui.painter(), icon, kind),
                                None => {
                                    let running = match &tab.kind {
                                        TabKind::Query(q) => q.running,
                                        TabKind::Job(job) => !job.stage().finished(),
                                        _ => false,
                                    };
                                    if running {
                                        let t = ui.input(|i| i.time) as f32;
                                        design::paint_refresh(ui.painter(), icon, palette.accent, (t * 6.0) % std::f32::consts::TAU);
                                    } else {
                                        let glyph = match &tab.kind {
                                            TabKind::Job(_) => Icon::Download,
                                            TabKind::Activity(_) => Icon::Display,
                                            _ => Icon::Terminal,
                                        };
                                        design::paint_icon(ui.painter(), icon, glyph, if active { palette.accent } else { palette.muted });
                                    }
                                }
                            }
                            let mut job = egui::text::LayoutJob::simple_singleline(title.clone(), if active { design::medium_font(13.0) } else { design::font(13.0) }, if active { palette.ink } else { palette.muted });
                            job.wrap = egui::text::TextWrapping::truncate_at_width(width - 60.0);
                            let galley = ui.fonts(|f| f.layout_job(job));
                            ui.painter().galley(pos2(rect.left() + 29.0, rect.center().y - galley.size().y / 2.0), galley, palette.ink);
                            if active || response.hovered() || close_response.hovered() {
                                if close_response.hovered() {
                                    ui.painter().rect_filled(close_rect, 5, palette.hover);
                                }
                                design::paint_icon(ui.painter(), close_rect.shrink(5.0), Icon::Close, if close_response.hovered() { palette.ink } else { palette.faint });
                            }
                            if close_response.clicked() || response.middle_clicked() {
                                close = Some(tab.id);
                            } else if response.clicked() {
                                activate = Some(Some(tab.id));
                            }
                            let connection = self.conn(tab.conn).map(|c| c.title()).unwrap_or_default();
                            response.on_hover_text(format!("{connection} · {}", tab.db));
                        }
                    });
                });
        });
        if let Some(id) = close {
            self.close_tab(id);
        } else if let Some(id) = activate {
            self.active = id;
        }
    }

    fn home(&mut self, ui: &mut egui::Ui, ssh: &mut ssh::Workspace) {
        let palette = design::colors(ui.ctx());
        let mut acts = Vec::new();
        if self.conns.list.is_empty() {
            ui.vertical_centered(|ui| {
                ui.add_space((ui.available_height() * 0.28).max(40.0));
                let (rect, _) = ui.allocate_exact_size(vec2(64.0, 64.0), Sense::hover());
                ui.painter().rect_filled(rect, 18, palette.accent_soft);
                design::paint_icon(ui.painter(), rect.shrink(16.0), Icon::Database, palette.accent);
                ui.add_space(16.0);
                ui.label(design::headline("Chưa có kết nối nào", 20.0));
                ui.add_space(18.0);
                if ui.add(design::primary(ui.ctx(), "Kết nối mới")).clicked() {
                    self.dialog = Some(dialogs::Dialog::Connection(Box::new(dialogs::ConnEditor::new(Connection::default(), false))));
                }
            });
            return;
        }
        egui::ScrollArea::vertical().id_salt("db-home").auto_shrink([false, false]).show(ui, |ui| {
            Frame::new().inner_margin(Margin { left: 28, right: 28, top: 24, bottom: 28 }).show(ui, |ui| {
                let width = ui.available_width().min(1100.0);
                ui.set_width(width);
                ui.horizontal(|ui| {
                    ui.label(design::headline("Database", 24.0));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.add(design::primary(ui.ctx(), "Kết nối mới")).clicked() {
                            self.dialog = Some(dialogs::Dialog::Connection(Box::new(dialogs::ConnEditor::new(Connection::default(), false))));
                        }
                    });
                });
                ui.add_space(18.0);
                // Stat cards.
                let connected = self.tree.values().filter(|n| n.status == Some(Status::Ready)).count();
                let kinds: HashSet<Engine> = self.conns.list.iter().map(|c| c.engine).collect();
                let jobs = self.tabs.iter().filter(|t| matches!(&t.kind, TabKind::Job(j) if !j.stage().finished())).count();
                let gap = 12.0;
                let card_w = (width - gap * 3.0) / 4.0;
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    for (label, value, icon) in [
                        ("Kết nối", self.conns.list.len(), Icon::Database),
                        ("Đang kết nối", connected, Icon::Check),
                        ("Loại database", kinds.len(), Icon::Grid),
                        ("Tác vụ đang chạy", jobs, Icon::Download),
                    ] {
                        let (rect, _) = ui.allocate_exact_size(vec2(card_w, 78.0), Sense::hover());
                        ui.painter().rect(rect, 12, palette.card, Stroke::new(1.0_f32, palette.border), egui::StrokeKind::Inside);
                        design::paint_icon(ui.painter(), Rect::from_min_size(rect.min + vec2(16.0, 16.0), vec2(14.0, 14.0)), icon, palette.muted);
                        ui.painter().text(rect.min + vec2(38.0, 23.0), Align2::LEFT_CENTER, label, design::font(12.5), palette.muted);
                        ui.painter().text(rect.min + vec2(16.0, 54.0), Align2::LEFT_CENTER, value.to_string(), design::bold_font(24.0), palette.ink);
                    }
                });
                ui.add_space(22.0);
                ui.label(design::caption("KẾT NỐI"));
                ui.add_space(8.0);
                let mut list: Vec<&Connection> = self.conns.list.iter().collect();
                list.sort_by(|a, b| b.last_used.cmp(&a.last_used).then(a.title().cmp(&b.title())));
                let columns = ((width + gap) / (300.0 + gap)).floor().max(1.0) as usize;
                let card_w = ((width - gap * (columns - 1) as f32) / columns as f32).floor();
                for row in list.chunks(columns) {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = gap;
                        for connection in row {
                            let (rect, response) = ui.allocate_exact_size(vec2(card_w, 66.0), Sense::click());
                            let hovered = response.hovered();
                            if hovered {
                                ui.painter().add(design::soft_shadow().as_shape(rect, 12));
                            }
                            ui.painter().rect(rect, 12, palette.card, Stroke::new(1.0_f32, if hovered { palette.border_strong } else { palette.border }), egui::StrokeKind::Inside);
                            engine_badge(ui.painter(), Rect::from_min_size(rect.min + vec2(14.0, 15.0), vec2(36.0, 36.0)), connection.engine);
                            let text_left = rect.left() + 62.0;
                            let mut job = egui::text::LayoutJob::simple_singleline(connection.title(), design::medium_font(14.0), palette.ink);
                            job.wrap = egui::text::TextWrapping::truncate_at_width(rect.right() - text_left - 30.0);
                            let galley = ui.fonts(|f| f.layout_job(job));
                            ui.painter().galley(pos2(text_left, rect.center().y - 17.0), galley, palette.ink);
                            let mut job = egui::text::LayoutJob::simple_singleline(connection.subtitle(), design::font(12.0), palette.faint);
                            job.wrap = egui::text::TextWrapping::truncate_at_width(rect.right() - text_left - 14.0);
                            let galley = ui.fonts(|f| f.layout_job(job));
                            ui.painter().galley(pos2(text_left, rect.center().y + 3.0), galley, palette.faint);
                            if let Some(tag) = model::tag_color(connection.color) {
                                ui.painter().circle_filled(pos2(rect.right() - 16.0, rect.top() + 16.0), 4.0, tag);
                            }
                            if self.tree.get(&connection.id).is_some_and(|n| n.status == Some(Status::Ready)) {
                                ui.painter().circle_filled(pos2(rect.left() + 48.0, rect.top() + 48.0), 4.5, palette.card);
                                ui.painter().circle_filled(pos2(rect.left() + 48.0, rect.top() + 48.0), 3.2, palette.success);
                            }
                            if response.clicked() {
                                acts.push(TreeAct::ToggleConn(connection.id));
                                acts.push(TreeAct::Query(connection.id, connection.initial_database(), String::new()));
                            }
                            let id = connection.id;
                            let db = connection.initial_database();
                            response.on_hover_cursor(egui::CursorIcon::PointingHand).context_menu(|ui| {
                                ui.set_min_width(200.0);
                                menu(ui, "New Query", || acts.push(TreeAct::Query(id, db.clone(), String::new())));
                                menu(ui, "Backup…", || acts.push(TreeAct::Backup(id, db.clone())));
                                menu(ui, "Edit Connection", || acts.push(TreeAct::Edit(id)));
                            });
                        }
                    });
                    ui.add_space(gap);
                }
                let finished: Vec<Arc<backup::Job>> = self
                    .tabs
                    .iter()
                    .filter_map(|t| match &t.kind {
                        TabKind::Job(job) => Some(job.clone()),
                        _ => None,
                    })
                    .collect();
                if !finished.is_empty() {
                    ui.add_space(12.0);
                    ui.label(design::caption("TÁC VỤ"));
                    ui.add_space(8.0);
                    for job in finished {
                        let stage = job.stage();
                        ui.horizontal(|ui| {
                            ui.label(design::medium(&job.title, 13.0));
                            ui.label(RichText::new(format!("{} · {:.0}s", stage.label(), job.elapsed().as_secs_f32())).size(12.0).color(match stage {
                                backup::Stage::Done => palette.success,
                                backup::Stage::Failed(_) => palette.accent,
                                _ => palette.muted,
                            }));
                        });
                    }
                }
            });
        });
        for act in acts {
            self.tree_act(act, ssh);
        }
    }
}

// ───────────────────────────── Painting helpers ─────────────────────────────

pub fn menu(ui: &mut egui::Ui, label: &str, mut on_click: impl FnMut()) {
    use menus::Glyph;
    ui.spacing_mut().item_spacing.y = 0.0;
    let glyph = match label {
        "New Query" => Glyph::I(Icon::Terminal),
        "Refresh" => Glyph::Refresh,
        "Create Database…" | "Create New…" | "Add Extension…" | "New Event Trigger…" | "New User…" => Glyph::I(Icon::Plus),
        "Backup…" => Glyph::I(Icon::Download),
        "Restore from File…" | "Restore into This Database…" => Glyph::I(Icon::Upload),
        "Sessions" => Glyph::I(Icon::Display),
        "Edit Connection" | "Rename…" | "Change Password…" => Glyph::I(Icon::Edit),
        "Duplicate" | "Copy Name" => Glyph::I(Icon::Copy),
        "Disconnect" => Glyph::I(Icon::Stop),
        "Open DDL" | "Open" => Glyph::Code,
        _ => Glyph::None,
    };
    let hint = match label {
        "New Query" => keys::label(keys::Action::NewQuery),
        "Refresh" => keys::label(keys::Action::Refresh),
        _ => String::new(),
    };
    if menus::item_hint(ui, glyph, label, &hint) {
        on_click();
    }
}

pub fn danger(ui: &mut egui::Ui, label: &str, mut on_click: impl FnMut()) {
    ui.spacing_mut().item_spacing.y = 0.0;
    if menus::danger_item(ui, menus::Glyph::I(Icon::Close), label) {
        on_click();
    }
}

pub fn paint_tab(ui: &egui::Ui, rect: Rect, active: bool, hovered: bool) {
    let palette = design::colors(ui.ctx());
    if active {
        ui.painter().rect(rect, 8, palette.card, Stroke::new(1.0_f32, palette.border), egui::StrokeKind::Inside);
    } else if hovered {
        ui.painter().rect_filled(rect, 8, palette.hover);
    }
}

/// Solid rounded square with the engine's letters (one letter when small).
pub fn engine_badge(painter: &egui::Painter, rect: Rect, engine: Engine) {
    let color = engine.color();
    painter.rect_filled(rect, rect.width() * 0.26, color);
    let small = rect.height() < 22.0;
    let text = if small { &engine.badge()[..1] } else { engine.badge() };
    painter.text(
        rect.center() + vec2(0.0, 0.5),
        Align2::CENTER_CENTER,
        text,
        design::bold_font(rect.height() * if small { 0.62 } else { 0.42 }),
        Color32::WHITE,
    );
}

/// Small colored glyph per object kind.
pub fn paint_kind(painter: &egui::Painter, rect: Rect, kind: Kind) {
    let c = rect.center();
    let s = rect.width() / 14.0;
    let p = |x: f32, y: f32| c + vec2(x * s, y * s);
    let (color, pen_w) = match kind {
        Kind::Table => (Color32::from_rgb(46, 160, 100), 1.3),
        Kind::View | Kind::MatView => (Color32::from_rgb(140, 100, 220), 1.3_f32),
        Kind::Function | Kind::Procedure => (Color32::from_rgb(222, 140, 40), 1.3),
        Kind::Sequence => (Color32::from_rgb(60, 140, 210), 1.3),
        Kind::Type => (Color32::from_rgb(190, 90, 160), 1.3),
        Kind::Trigger => (Color32::from_rgb(220, 90, 70), 1.3),
    };
    let pen = Stroke::new(pen_w, color);
    match kind {
        Kind::Table => {
            let r = Rect::from_min_max(p(-6.0, -5.0), p(6.0, 5.0));
            painter.rect_stroke(r, 1.5 * s, pen, egui::StrokeKind::Middle);
            painter.hline(r.x_range(), p(0.0, -1.7).y, pen);
            painter.hline(r.x_range(), p(0.0, 1.7).y, Stroke::new(0.9_f32, color.gamma_multiply(0.7)));
            painter.vline(p(-1.0, 0.0).x, (p(0.0, -1.7).y)..=r.bottom(), Stroke::new(0.9_f32, color.gamma_multiply(0.7)));
        }
        Kind::View | Kind::MatView => {
            design::paint_icon(painter, rect, Icon::Eye, color);
            if kind == Kind::MatView {
                painter.circle_filled(c, 1.6 * s, color);
            }
        }
        Kind::Function => {
            painter.text(c, Align2::CENTER_CENTER, "ƒ", egui::FontId::proportional(rect.height() * 1.05), color);
        }
        Kind::Procedure => {
            painter.rect_stroke(Rect::from_min_max(p(-6.0, -5.0), p(6.0, 5.0)), 2.0 * s, pen, egui::StrokeKind::Middle);
            painter.add(egui::Shape::convex_polygon(vec![p(-2.0, -3.0), p(3.5, 0.0), p(-2.0, 3.0)], color, Stroke::NONE));
        }
        Kind::Sequence => {
            painter.text(c, Align2::CENTER_CENTER, "123", egui::FontId::proportional(rect.height() * 0.62), color);
        }
        Kind::Type => {
            painter.text(c, Align2::CENTER_CENTER, "T", design::bold_font(rect.height() * 0.85), color);
        }
        Kind::Trigger => {
            painter.add(egui::Shape::convex_polygon(vec![p(1.5, -6.5), p(-4.5, 1.0), p(-0.5, 1.0), p(-1.5, 6.5), p(4.5, -1.0), p(0.5, -1.0)], color, Stroke::NONE));
        }
    }
}

fn paint_extra(painter: &egui::Painter, rect: Rect, extra: Extra, palette: &design::Palette) {
    match extra {
        Extra::Users => design::paint_icon(painter, rect, Icon::User, palette.muted),
        Extra::Extensions | Extra::EventTriggers => {
            // Cube.
            let color = Color32::from_rgb(140, 100, 220);
            let c = rect.center();
            let s = rect.width() / 14.0;
            let p = |x: f32, y: f32| c + vec2(x * s, y * s);
            let pen = Stroke::new(1.3_f32, color);
            painter.add(egui::Shape::closed_line(vec![p(0.0, -6.0), p(5.5, -3.0), p(5.5, 3.5), p(0.0, 6.5), p(-5.5, 3.5), p(-5.5, -3.0)], pen));
            painter.line(vec![p(-5.5, -3.0), p(0.0, 0.0), p(5.5, -3.0)], pen);
            painter.line_segment([p(0.0, 0.0), p(0.0, 6.5)], pen);
            if extra == Extra::EventTriggers {
                painter.circle_filled(p(4.5, 4.5), 2.2 * s, Color32::from_rgb(220, 90, 70));
            }
        }
    }
}

fn extra_list_sql(family: Family, extra: Extra) -> &'static str {
    match (family, extra) {
        (_, Extra::Extensions) => "SELECT extname, extversion FROM pg_extension ORDER BY 1",
        (_, Extra::EventTriggers) => "SELECT evtname, evtevent FROM pg_event_trigger ORDER BY 1",
        (Family::MySql, Extra::Users) => "SELECT CONCAT(user, '@', host), '' FROM mysql.user ORDER BY user, host",
        (Family::SqlServer, Extra::Users) => "SELECT name, LOWER(type_desc) FROM sys.server_principals WHERE type IN ('S','U','G') AND name NOT LIKE '##%' ORDER BY name",
        (_, Extra::Users) => "SELECT rolname, concat_ws(', ', CASE WHEN rolsuper THEN 'superuser' END, CASE WHEN rolcanlogin THEN 'login' ELSE 'role' END, CASE WHEN rolcreatedb THEN 'createdb' END) FROM pg_roles WHERE rolname !~ '^pg_' ORDER BY 1",
    }
}

/// Statements whose last column, row by row, forms the DDL of an object.
fn extra_ddl_sql(family: Family, extra: Extra, name: &str) -> Vec<String> {
    let lit = family.quote_literal(name);
    match (family, extra) {
        (_, Extra::Extensions) => Vec::new(),
        (_, Extra::EventTriggers) => vec![format!(
            "SELECT 'CREATE EVENT TRIGGER ' || quote_ident(evtname) || ' ON ' || evtevent || CASE WHEN evttags IS NOT NULL THEN E'\\n    WHEN TAG IN (' || array_to_string(ARRAY(SELECT quote_literal(t) FROM unnest(evttags) t), ', ') || ')' ELSE '' END || E'\\n    EXECUTE FUNCTION ' || evtfoid::regproc || '();' FROM pg_event_trigger WHERE evtname = {lit}"
        )],
        (Family::MySql, Extra::Users) => {
            let (user, host) = name.rsplit_once('@').unwrap_or((name, "%"));
            let account = format!("{}@{}", family.quote_literal(user), family.quote_literal(host));
            vec![format!("SHOW CREATE USER {account}"), format!("SHOW GRANTS FOR {account}")]
        }
        (Family::SqlServer, Extra::Users) => vec![format!(
            "SELECT 'CREATE LOGIN ' + QUOTENAME(name) + CASE type WHEN 'S' THEN ' WITH PASSWORD = N''...'';' ELSE ' FROM WINDOWS;' END FROM sys.server_principals WHERE name = {lit}"
        )],
        (_, Extra::Users) => vec![format!(
            "SELECT 'CREATE ROLE ' || quote_ident(rolname) || ' WITH ' || concat_ws(' ',
                CASE WHEN rolsuper THEN 'SUPERUSER' ELSE 'NOSUPERUSER' END,
                CASE WHEN rolcreatedb THEN 'CREATEDB' ELSE 'NOCREATEDB' END,
                CASE WHEN rolcreaterole THEN 'CREATEROLE' ELSE 'NOCREATEROLE' END,
                CASE WHEN rolinherit THEN 'INHERIT' ELSE 'NOINHERIT' END,
                CASE WHEN rolcanlogin THEN 'LOGIN' ELSE 'NOLOGIN' END,
                CASE WHEN rolreplication THEN 'REPLICATION' ELSE 'NOREPLICATION' END,
                CASE WHEN rolbypassrls THEN 'BYPASSRLS' ELSE 'NOBYPASSRLS' END,
                'CONNECTION LIMIT ' || rolconnlimit,
                CASE WHEN rolvaliduntil IS NOT NULL THEN 'VALID UNTIL ' || quote_literal(rolvaliduntil::text) END) || ';'
             FROM pg_roles WHERE rolname = {lit}
             UNION ALL
             SELECT 'GRANT ' || quote_ident(g.rolname) || ' TO ' || quote_ident(m.rolname) || ';'
               FROM pg_auth_members a JOIN pg_roles g ON g.oid = a.roleid JOIN pg_roles m ON m.oid = a.member WHERE m.rolname = {lit}
             UNION ALL
             SELECT 'GRANT ' || string_agg(privilege_type, ', ') || ' ON ' || quote_ident(table_schema) || '.' || quote_ident(table_name) || ' TO ' || quote_ident(grantee) || ';'
               FROM information_schema.role_table_grants WHERE grantee = {lit} AND grantor <> grantee GROUP BY table_schema, table_name, grantee"
        )],
    }
}

fn extra_template(family: Family, extra: Extra, name: Option<&str>, database: &str) -> String {
    match (family, extra, name) {
        (_, Extra::Extensions, _) => "CREATE EXTENSION IF NOT EXISTS pg_trgm;\n-- SELECT name, default_version, comment FROM pg_available_extensions ORDER BY name;\n".into(),
        (_, Extra::EventTriggers, _) => "CREATE EVENT TRIGGER new_event_trigger ON ddl_command_end\n    EXECUTE FUNCTION some_function();\n".into(),
        (Family::MySql, Extra::Users, Some(name)) => {
            let (user, host) = name.rsplit_once('@').unwrap_or((name, "%"));
            format!("ALTER USER {}@{} IDENTIFIED BY 'new_password';\n", family.quote_literal(user), family.quote_literal(host))
        }
        (Family::MySql, Extra::Users, None) => format!(
            "CREATE USER 'new_user'@'%' IDENTIFIED BY 'new_password';\nGRANT ALL PRIVILEGES ON {}.* TO 'new_user'@'%';\n",
            family.quote_ident(database)
        ),
        (Family::SqlServer, Extra::Users, Some(name)) => format!("ALTER LOGIN {} WITH PASSWORD = N'new_password';\n", family.quote_ident(name)),
        (Family::SqlServer, Extra::Users, None) => "CREATE LOGIN new_user WITH PASSWORD = N'new_password';\n".into(),
        (_, Extra::Users, Some(name)) => format!("ALTER ROLE {} WITH PASSWORD 'new_password';\n", family.quote_ident(name)),
        (_, Extra::Users, None) => format!(
            "CREATE ROLE new_user WITH LOGIN PASSWORD 'new_password';\nGRANT CONNECT ON DATABASE {} TO new_user;\nGRANT USAGE ON SCHEMA public TO new_user;\nGRANT SELECT ON ALL TABLES IN SCHEMA public TO new_user;\n",
            family.quote_ident(database)
        ),
    }
}

pub fn status_label(ui: &mut egui::Ui, started: Option<Instant>) {
    let palette = design::colors(ui.ctx());
    if let Some(started) = started {
        ui.add(egui::Spinner::new().size(13.0).color(palette.accent));
        ui.label(RichText::new(format!("{:.1}s", started.elapsed().as_secs_f32())).size(12.0).color(palette.muted));
        ui.ctx().request_repaint_after(Duration::from_millis(100));
    }
}
