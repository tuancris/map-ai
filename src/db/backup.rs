//! Backups and restores with the official PostgreSQL tools.
//!
//! Fast path ("Sao lưu về local"):
//! 1. When the connection goes through SSH and the server has pg_dump, the
//!    dump runs *on the server* with zstd (then lz4, then gzip) compression,
//!    so only compressed bytes cross the network, and the archive streams to
//!    disk while it is being produced.
//! 2. Otherwise pg_dump runs here, in directory format with parallel jobs.
//! 3. A new local database is created and pg_restore runs with one job per
//!    CPU core, with synchronous_commit off and a large maintenance_work_mem
//!    for that session only (index builds dominate restore time).
//! 4. Statistics are rebuilt with vacuumdb --analyze-only in parallel.

use super::driver::{Client, Endpoint, Family};
use crate::ssh::conn::Session;
use russh::ChannelMsg;
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

// ───────────────────────────── Tools ─────────────────────────────

#[derive(Clone, Debug)]
pub struct Tools {
    pub bin: PathBuf,
    pub major: u32,
    pub version: String,
}

impl Tools {
    pub fn tool(&self, name: &str) -> PathBuf {
        self.bin.join(format!("{name}{}", std::env::consts::EXE_SUFFIX))
    }
}

fn candidate_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(path) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path));
    }
    let globs: &[&str] = if cfg!(windows) {
        &[r"C:\Program Files\PostgreSQL", r"C:\Program Files (x86)\PostgreSQL", r"C:\Program Files\pgAdmin 4\runtime"]
    } else {
        &[
            "/opt/homebrew/opt",
            "/usr/local/opt",
            "/Applications/Postgres.app/Contents/Versions",
            "/Library/PostgreSQL",
            "/usr/lib/postgresql",
        ]
    };
    for root in globs {
        let root = Path::new(root);
        if root.ends_with("runtime") {
            dirs.push(root.to_path_buf());
            continue;
        }
        if let Ok(entries) = std::fs::read_dir(root) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if root.ends_with("opt") && !name.starts_with("postgresql") && !name.starts_with("libpq") {
                    continue;
                }
                dirs.push(entry.path().join("bin"));
            }
        }
    }
    if cfg!(target_os = "macos") {
        dirs.push("/Applications/pgAdmin 4.app/Contents/SharedSupport".into());
        dirs.push("/opt/homebrew/bin".into());
        dirs.push("/usr/local/bin".into());
    }
    dirs
}

fn version_of(binary: &Path) -> Option<(u32, String)> {
    let mut command = std::process::Command::new(binary);
    command.arg("--version").stdin(Stdio::null()).stderr(Stdio::null());
    crate::platform::hidden(&mut command);
    let output = command.output().ok()?;
    let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    // "pg_dump (PostgreSQL) 16.4 (Homebrew)"
    let number = text.split_whitespace().find(|w| w.chars().next().is_some_and(|c| c.is_ascii_digit()))?;
    let major = number.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()?;
    Some((major, number.to_owned()))
}

/// Installed PostgreSQL client tool sets, newest first.
pub fn find_pg_tools() -> Vec<Tools> {
    let mut found: Vec<Tools> = Vec::new();
    for dir in candidate_dirs() {
        let dump = dir.join(format!("pg_dump{}", std::env::consts::EXE_SUFFIX));
        let restore = dir.join(format!("pg_restore{}", std::env::consts::EXE_SUFFIX));
        if !dump.is_file() || !restore.is_file() {
            continue;
        }
        // The same install is often reachable through several directories
        // (PATH, /opt/homebrew/bin symlinks, the keg): compare real binaries.
        let canonical = std::fs::canonicalize(&dump).unwrap_or(dump.clone());
        if found.iter().any(|t| std::fs::canonicalize(t.tool("pg_dump")).unwrap_or(t.tool("pg_dump")) == canonical) {
            continue;
        }
        if let Some((major, version)) = version_of(&dump) {
            found.push(Tools { bin: dir, major, version });
        }
    }
    found.sort_by(|a, b| b.major.cmp(&a.major));
    found
}

/// pg_dump refuses servers newer than itself: pick the newest set ≥ server.
pub fn pick(tools: &[Tools], server_major: u32) -> Option<Tools> {
    tools.iter().find(|t| t.major >= server_major).cloned()
}

fn find_binary(name: &str) -> Option<PathBuf> {
    let file = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    let mut dirs = candidate_dirs();
    if cfg!(windows) {
        for root in [r"C:\Program Files\MySQL", r"C:\Program Files\MariaDB"] {
            if let Ok(entries) = std::fs::read_dir(root) {
                dirs.extend(entries.flatten().map(|e| e.path().join("bin")));
            }
        }
    } else {
        dirs.push("/usr/local/mysql/bin".into());
        dirs.push("/opt/homebrew/opt/mysql-client/bin".into());
        dirs.push("/opt/homebrew/opt/mariadb/bin".into());
    }
    dirs.into_iter().map(|d| d.join(&file)).find(|p| p.is_file())
}

// ───────────────────────────── Options ─────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DumpFormat {
    Custom,
    Directory,
    Tar,
    Plain,
}

impl DumpFormat {
    pub const ALL: [DumpFormat; 4] = [DumpFormat::Custom, DumpFormat::Directory, DumpFormat::Tar, DumpFormat::Plain];

    pub fn label(self) -> &'static str {
        match self {
            DumpFormat::Custom => "Custom (.dump)",
            DumpFormat::Directory => "Thư mục (song song)",
            DumpFormat::Tar => "Tar",
            DumpFormat::Plain => "SQL thuần (.sql)",
        }
    }

    fn flag(self) -> &'static str {
        match self {
            DumpFormat::Custom => "c",
            DumpFormat::Directory => "d",
            DumpFormat::Tar => "t",
            DumpFormat::Plain => "p",
        }
    }

}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sections {
    All,
    SchemaOnly,
    DataOnly,
}

/// pg_dump options, grouped like pgAdmin's dialog.
#[derive(Clone, Debug)]
pub struct DumpOptions {
    pub format: DumpFormat,
    /// 0 = automatic (fastest available).
    pub compress_level: u8,
    pub jobs: u32,
    pub sections: Sections,
    pub no_owner: bool,
    pub no_privileges: bool,
    pub no_tablespaces: bool,
    pub no_comments: bool,
    pub no_publications: bool,
    pub no_subscriptions: bool,
    pub no_security_labels: bool,
    pub no_unlogged_data: bool,
    pub no_blobs: bool,
    pub clean: bool,
    pub if_exists: bool,
    pub create: bool,
    pub inserts: bool,
    pub column_inserts: bool,
    pub on_conflict_do_nothing: bool,
    pub disable_triggers: bool,
    pub quote_all: bool,
    pub encoding: String,
    pub role: String,
    pub schemas: String,
    pub exclude_schemas: String,
    pub tables: String,
    pub exclude_tables: String,
    pub exclude_table_data: String,
}

impl Default for DumpOptions {
    /// The "về local để dev" preset: no owner, no privileges, no tablespaces.
    fn default() -> Self {
        Self {
            format: DumpFormat::Custom,
            compress_level: 0,
            jobs: 4,
            sections: Sections::All,
            no_owner: true,
            no_privileges: true,
            no_tablespaces: true,
            no_comments: false,
            no_publications: true,
            no_subscriptions: true,
            no_security_labels: true,
            no_unlogged_data: false,
            no_blobs: false,
            clean: false,
            if_exists: false,
            create: false,
            inserts: false,
            column_inserts: false,
            on_conflict_do_nothing: false,
            disable_triggers: false,
            quote_all: false,
            encoding: String::new(),
            role: String::new(),
            schemas: String::new(),
            exclude_schemas: String::new(),
            tables: String::new(),
            exclude_tables: String::new(),
            exclude_table_data: String::new(),
        }
    }
}

fn patterns(list: &str) -> impl Iterator<Item = String> + '_ {
    list.split([',', '\n']).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned)
}

impl DumpOptions {
    /// Every flag except connection, format, compression and output.
    fn flags(&self) -> Vec<String> {
        let mut args = vec!["--lock-wait-timeout=5s".into()];
        let mut flag = |on: bool, name: &str| {
            if on {
                args.push(name.to_owned());
            }
        };
        flag(self.sections == Sections::SchemaOnly, "--schema-only");
        flag(self.sections == Sections::DataOnly, "--data-only");
        flag(self.no_owner, "--no-owner");
        flag(self.no_privileges, "--no-privileges");
        flag(self.no_tablespaces, "--no-tablespaces");
        flag(self.no_comments, "--no-comments");
        flag(self.no_publications, "--no-publications");
        flag(self.no_subscriptions, "--no-subscriptions");
        flag(self.no_security_labels, "--no-security-labels");
        flag(self.no_unlogged_data, "--no-unlogged-table-data");
        flag(self.no_blobs, "--no-blobs");
        let plain = self.format == DumpFormat::Plain;
        flag(plain && self.clean, "--clean");
        flag(plain && self.clean && self.if_exists, "--if-exists");
        flag(plain && self.create, "--create");
        flag(self.inserts && !self.column_inserts, "--inserts");
        flag(self.column_inserts, "--column-inserts");
        flag((self.inserts || self.column_inserts) && self.on_conflict_do_nothing, "--on-conflict-do-nothing");
        flag(self.disable_triggers && self.sections == Sections::DataOnly, "--disable-triggers");
        flag(self.quote_all, "--quote-all-identifiers");
        if !self.encoding.trim().is_empty() {
            args.push(format!("--encoding={}", self.encoding.trim()));
        }
        if !self.role.trim().is_empty() {
            args.push(format!("--role={}", self.role.trim()));
        }
        for p in patterns(&self.schemas) {
            args.push(format!("--schema={p}"));
        }
        for p in patterns(&self.exclude_schemas) {
            args.push(format!("--exclude-schema={p}"));
        }
        for p in patterns(&self.tables) {
            args.push(format!("--table={p}"));
        }
        for p in patterns(&self.exclude_tables) {
            args.push(format!("--exclude-table={p}"));
        }
        for p in patterns(&self.exclude_table_data) {
            args.push(format!("--exclude-table-data={p}"));
        }
        args
    }
}

#[derive(Clone, Debug)]
pub struct RestoreOptions {
    pub clean: bool,
    pub if_exists: bool,
    pub no_owner: bool,
    pub no_privileges: bool,
    pub no_tablespaces: bool,
    pub no_comments: bool,
    pub single_transaction: bool,
    pub disable_triggers: bool,
    pub exit_on_error: bool,
    pub sections: Sections,
    pub jobs: u32,
    pub role: String,
}

impl Default for RestoreOptions {
    fn default() -> Self {
        Self {
            clean: false,
            if_exists: false,
            no_owner: true,
            no_privileges: true,
            no_tablespaces: true,
            no_comments: false,
            single_transaction: false,
            disable_triggers: false,
            exit_on_error: false,
            sections: Sections::All,
            jobs: cores(),
            role: String::new(),
        }
    }
}

pub fn cores() -> u32 {
    std::thread::available_parallelism().map(|n| n.get() as u32).unwrap_or(4).clamp(1, 16)
}

impl RestoreOptions {
    fn flags(&self, parallel_ok: bool) -> Vec<String> {
        let mut args = Vec::new();
        let mut flag = |on: bool, name: &str| {
            if on {
                args.push(name.to_owned());
            }
        };
        flag(self.clean, "--clean");
        flag(self.clean && self.if_exists, "--if-exists");
        flag(self.no_owner, "--no-owner");
        flag(self.no_privileges, "--no-privileges");
        flag(self.no_tablespaces, "--no-tablespaces");
        flag(self.no_comments, "--no-comments");
        flag(self.disable_triggers, "--disable-triggers");
        flag(self.exit_on_error, "--exit-on-error");
        flag(self.sections == Sections::SchemaOnly, "--schema-only");
        flag(self.sections == Sections::DataOnly, "--data-only");
        // --single-transaction and -j exclude each other.
        if self.single_transaction {
            args.push("--single-transaction".into());
        } else if parallel_ok && self.jobs > 1 {
            args.push(format!("--jobs={}", self.jobs));
        }
        if !self.role.trim().is_empty() {
            args.push(format!("--role={}", self.role.trim()));
        }
        args
    }
}

// ───────────────────────────── Jobs ─────────────────────────────

#[derive(Clone, Debug, PartialEq)]
pub enum Stage {
    Preparing,
    Dumping,
    Creating,
    /// Dump and restore running at the same time (piped).
    Streaming,
    Restoring,
    Analyzing,
    /// Export / import and other jobs with their own label.
    Working(&'static str),
    Done,
    Failed(String),
    Cancelled,
}

impl Stage {
    pub fn label(&self) -> String {
        match self {
            Stage::Preparing => "Chuẩn bị".into(),
            Stage::Dumping => "Đang sao lưu".into(),
            Stage::Creating => "Tạo database".into(),
            Stage::Streaming => "Sao lưu + khôi phục".into(),
            Stage::Restoring => "Đang khôi phục".into(),
            Stage::Analyzing => "Cập nhật thống kê".into(),
            Stage::Working(label) => (*label).into(),
            Stage::Done => "Hoàn tất".into(),
            Stage::Failed(_) => "Lỗi".into(),
            Stage::Cancelled => "Đã huỷ".into(),
        }
    }

    pub fn finished(&self) -> bool {
        matches!(self, Stage::Done | Stage::Failed(_) | Stage::Cancelled)
    }
}

/// Shared state of a running backup or restore, polled by the UI.
pub struct Job {
    pub id: u64,
    pub title: String,
    pub stage: Mutex<Stage>,
    pub started: Instant,
    pub finished: Mutex<Option<Instant>>,
    pub bytes: AtomicU64,
    pub is_export: bool,
    pub export_rows: Arc<AtomicU64>,
    /// Restore progress in thousandths (0–1000).
    pub permille: AtomicU64,
    pub log: Mutex<Vec<String>>,
    pub cancel: Arc<AtomicBool>,
    pub output: Mutex<Option<PathBuf>>,
    pub summary: Mutex<String>,
    pub ctx: eframe::egui::Context,
}

impl Job {
    pub fn new(id: u64, title: String, ctx: eframe::egui::Context) -> Arc<Self> {
        Self::create(id, title, ctx, false)
    }

    pub fn export(id: u64, title: String, ctx: eframe::egui::Context) -> Arc<Self> {
        Self::create(id, title, ctx, true)
    }

    fn create(id: u64, title: String, ctx: eframe::egui::Context, is_export: bool) -> Arc<Self> {
        Arc::new(Self {
            id,
            is_export,
            title,
            stage: Mutex::new(Stage::Preparing),
            started: Instant::now(),
            finished: Mutex::new(None),
            bytes: AtomicU64::new(0),
            export_rows: Arc::default(),
            permille: AtomicU64::new(0),
            log: Mutex::new(Vec::new()),
            cancel: Arc::default(),
            output: Mutex::new(None),
            summary: Mutex::new(String::new()),
            ctx,
        })
    }

    pub fn stage(&self) -> Stage {
        self.stage.lock().unwrap().clone()
    }

    pub fn set(&self, stage: Stage) {
        let finished = stage.finished();
        let label = stage.label();
        *self.stage.lock().unwrap() = stage;
        if finished {
            *self.finished.lock().unwrap() = Some(Instant::now());
        }
        self.note(format!("— {label}"));
    }

    pub fn note(&self, line: impl Into<String>) {
        let elapsed = self.started.elapsed().as_secs_f32();
        let mut log = self.log.lock().unwrap();
        if log.len() > 4000 {
            log.drain(..1000);
        }
        log.push(format!("[{elapsed:>6.1}s] {}", line.into()));
        drop(log);
        self.ctx.request_repaint();
    }

    pub fn elapsed(&self) -> Duration {
        self.finished.lock().unwrap().unwrap_or_else(Instant::now) - self.started
    }

    fn check(&self) -> Result<(), String> {
        if self.cancel.load(Ordering::Relaxed) {
            Err("Đã huỷ".into())
        } else {
            Ok(())
        }
    }

    pub fn finish(&self, result: Result<String, String>) {
        match result {
            Ok(summary) => {
                *self.summary.lock().unwrap() = summary.clone();
                self.note(summary);
                self.set(Stage::Done);
            }
            Err(_) if self.cancel.load(Ordering::Relaxed) => self.set(Stage::Cancelled),
            Err(error) => {
                self.note(format!("Lỗi: {error}"));
                self.set(Stage::Failed(error));
            }
        }
        self.ctx.request_repaint();
    }
}

// ───────────────────────────── Process helpers ─────────────────────────────

fn tool_command(program: &Path) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(program);
    command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000);
    command
}

fn connection_env(command: &mut tokio::process::Command, endpoint: &Endpoint) {
    command.env("PGPASSWORD", endpoint.password.as_str());
    command.env("PGAPPNAME", "Map AI");
    command.env(
        "PGSSLMODE",
        match endpoint.ssl {
            super::driver::SslMode::Disable => "disable",
            super::driver::SslMode::Prefer => "prefer",
            super::driver::SslMode::Require => "require",
            super::driver::SslMode::VerifyFull => "verify-full",
        },
    );
}

fn connection_args(endpoint: &Endpoint, database: &str) -> Vec<String> {
    vec![
        format!("--host={}", endpoint.host),
        format!("--port={}", endpoint.port),
        format!("--username={}", endpoint.user),
        database_arg(database),
        "--no-password".into(),
    ]
}

fn database_arg(database: &str) -> String {
    // libpq accepts a connection string in --dbname. Quote the name as a
    // single value so it cannot supply a different server or port.
    let escaped = database.replace('\\', "\\\\").replace('\'', "\\'");
    format!("--dbname=dbname='{escaped}'")
}

/// Runs a child, logging stderr lines and watching for cancel.
async fn run_logged(
    job: &Job,
    mut child: tokio::process::Child,
    mut on_line: impl FnMut(&str),
) -> Result<(i32, Vec<String>), String> {
    let stderr = child.stderr.take();
    let stdout = child.stdout.take();
    let mut lines = Vec::new();
    let mut err_reader = stderr.map(|s| BufReader::new(s).lines());
    let mut out_reader = stdout.map(|s| BufReader::new(s).lines());
    loop {
        if job.cancel.load(Ordering::Relaxed) {
            let _ = child.kill().await;
            return Err("Đã huỷ".into());
        }
        tokio::select! {
            line = async { match &mut err_reader { Some(r) => r.next_line().await, None => std::future::pending().await } } => {
                match line {
                    Ok(Some(line)) => {
                        on_line(&line);
                        if lines.len() < 20_000 {
                            lines.push(line);
                        }
                    }
                    _ => err_reader = None,
                }
            }
            line = async { match &mut out_reader { Some(r) => r.next_line().await, None => std::future::pending().await } } => {
                match line {
                    Ok(Some(line)) => on_line(&line),
                    _ => out_reader = None,
                }
            }
            status = child.wait(), if err_reader.is_none() && out_reader.is_none() => {
                let status = status.map_err(|e| e.to_string())?;
                return Ok((status.code().unwrap_or(-1), lines));
            }
            _ = tokio::time::sleep(Duration::from_millis(200)) => {}
        }
    }
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn pgpass_escape(value: &str) -> String {
    value.replace('\\', "\\\\").replace(':', "\\:")
}

fn dir_size(path: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(path) else {
        return std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    };
    entries.flatten().map(|e| e.metadata().map(|m| m.len()).unwrap_or(0)).sum()
}

// ───────────────────────────── PostgreSQL ─────────────────────────────

/// Server side of a backup: where pg_dump connects.
pub struct Source {
    /// Endpoint as reachable from this machine (tunnel port when over SSH).
    pub endpoint: Endpoint,
    pub database: String,
    pub server_major: u32,
    /// SSH session + database host/port as seen from the SSH server.
    pub remote: Option<(Arc<Session>, String, u16)>,
}

pub struct LocalTarget {
    /// Local server, connected to its maintenance database.
    pub endpoint: Endpoint,
    pub database: String,
    pub replace: bool,
}

pub struct BackupPlan {
    pub options: DumpOptions,
    /// Where to keep the archive (`None` with a target = temporary).
    pub file: Option<PathBuf>,
    pub target: Option<LocalTarget>,
    pub restore: RestoreOptions,
}

/// Probes pg_dump on the SSH server: its major version, if installed.
async fn remote_pg_dump(session: &Session) -> Option<u32> {
    let (code, out, _) = exec_capture(session, "command -v pg_dump >/dev/null 2>&1 && pg_dump --version").await.ok()?;
    if code != 0 {
        return None;
    }
    let text = String::from_utf8_lossy(&out).to_string();
    let number = text.split_whitespace().find(|w| w.chars().next().is_some_and(|c| c.is_ascii_digit()))?;
    number.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()
}

async fn exec_capture(session: &Session, command: &str) -> Result<(u32, Vec<u8>, Vec<u8>), String> {
    let mut channel = session.channel_open_session().await.map_err(|e| e.to_string())?;
    channel.exec(true, command).await.map_err(|e| e.to_string())?;
    let (mut out, mut err, mut code) = (Vec::new(), Vec::new(), 255);
    while let Some(message) = channel.wait().await {
        match message {
            ChannelMsg::Data { data } => out.extend_from_slice(&data),
            ChannelMsg::ExtendedData { data, .. } => err.extend_from_slice(&data),
            ChannelMsg::ExitStatus { exit_status } => code = exit_status,
            _ => {}
        }
    }
    Ok((code, out, err))
}

/// Where dump bytes go: a file, a pg_restore stdin, or both.
struct Sink {
    file: Option<tokio::io::BufWriter<tokio::fs::File>>,
    pipe: Option<tokio::process::ChildStdin>,
}

impl Sink {
    async fn to_file(path: &Path) -> Result<Self, String> {
        let file = tokio::fs::File::create(path).await.map_err(|e| format!("Không tạo được {}: {e}", path.display()))?;
        Ok(Self { file: Some(tokio::io::BufWriter::with_capacity(1 << 20, file)), pipe: None })
    }

    async fn write(&mut self, data: &[u8]) -> Result<(), String> {
        if let Some(file) = &mut self.file {
            file.write_all(data).await.map_err(|e| e.to_string())?;
        }
        if let Some(pipe) = &mut self.pipe {
            pipe.write_all(data).await.map_err(|_| "pg_restore đã dừng (xem nhật ký).".to_owned())?;
        }
        Ok(())
    }

    async fn finish(&mut self) -> Result<(), String> {
        if let Some(file) = &mut self.file {
            file.flush().await.map_err(|e| e.to_string())?;
        }
        if let Some(mut pipe) = self.pipe.take() {
            let _ = pipe.shutdown().await;
        }
        Ok(())
    }
}

/// Streams `pg_dump -Fc` from the SSH server into `sink`.
async fn dump_remote(job: &Job, source: &Source, session: &Session, host: &str, port: u16, compression: &str, sink: &mut Sink, options: &DumpOptions) -> Result<(), String> {
    let mut args = vec![
        format!("--host={host}"),
        format!("--port={port}"),
        format!("--username={}", source.endpoint.user),
        database_arg(&source.database),
        "--no-password".to_owned(),
        "--format=c".to_owned(),
        format!("--compress={compression}"),
    ];
    args.extend(options.flags());
    let dump = format!("pg_dump {}", args.iter().map(|a| shell_quote(a)).collect::<Vec<_>>().join(" "));
    let has_password = !source.endpoint.password.is_empty();
    // The password travels on stdin into a private temp file: it never shows
    // up in the server's process list.
    let script = if has_password {
        format!(
            "umask 077; f=$(mktemp); IFS= read -r line; printf '%s\\n' \"$line\" > \"$f\"; PGPASSFILE=\"$f\" PGAPPNAME='Map AI' {dump}; s=$?; rm -f \"$f\"; exit $s"
        )
    } else {
        format!("PGAPPNAME='Map AI' {dump}")
    };
    let mut channel = session.channel_open_session().await.map_err(|e| e.to_string())?;
    channel.exec(true, format!("sh -c {}", shell_quote(&script))).await.map_err(|e| e.to_string())?;
    if has_password {
        let line = format!("*:*:*:*:{}\n", pgpass_escape(&source.endpoint.password));
        channel.data(line.as_bytes()).await.map_err(|e| e.to_string())?;
    }
    channel.eof().await.map_err(|e| e.to_string())?;
    let mut stderr = String::new();
    let mut code = None;
    loop {
        if job.cancel.load(Ordering::Relaxed) {
            let _ = channel.close().await;
            return Err("Đã huỷ".into());
        }
        let message = tokio::time::timeout(Duration::from_millis(500), channel.wait()).await;
        let Ok(message) = message else { continue };
        match message {
            Some(ChannelMsg::Data { data }) => {
                sink.write(&data).await?;
                job.bytes.fetch_add(data.len() as u64, Ordering::Relaxed);
                job.ctx.request_repaint_after(Duration::from_millis(150));
            }
            Some(ChannelMsg::ExtendedData { data, .. }) => {
                let text = String::from_utf8_lossy(&data);
                for line in text.lines() {
                    job.note(line.to_owned());
                }
                stderr.push_str(&text);
            }
            Some(ChannelMsg::ExitStatus { exit_status }) => code = Some(exit_status),
            Some(_) => {}
            None => break,
        }
    }
    match code {
        Some(0) => Ok(()),
        _ => Err(if stderr.trim().is_empty() { "pg_dump trên máy chủ dừng bất thường.".into() } else { stderr.trim().to_owned() }),
    }
}

/// `pg_dump -Fc` on this machine, its stdout copied into `sink` as it comes.
async fn dump_local_stream(job: &Arc<Job>, source: &Source, tools: &Tools, compression: &str, sink: &mut Sink, options: &DumpOptions) -> Result<(), String> {
    use tokio::io::AsyncReadExt;
    let mut command = tool_command(&tools.tool("pg_dump"));
    connection_env(&mut command, &source.endpoint);
    command.args(connection_args(&source.endpoint, &source.database));
    command.arg("--format=c").arg(format!("--compress={compression}"));
    command.args(options.flags());
    let mut child = command.spawn().map_err(|e| format!("Không chạy được pg_dump: {e}"))?;
    let mut stdout = child.stdout.take().ok_or("pg_dump không có stdout")?;
    let stderr = child.stderr.take();
    let log_job = job.clone();
    let errors = tokio::spawn(async move {
        let mut text = String::new();
        if let Some(stderr) = stderr {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                log_job.note(line.clone());
                text.push_str(&line);
                text.push('\n');
            }
        }
        text
    });
    let mut buffer = vec![0u8; 1 << 20];
    loop {
        if job.cancel.load(Ordering::Relaxed) {
            let _ = child.kill().await;
            return Err("Đã huỷ".into());
        }
        let read = stdout.read(&mut buffer).await.map_err(|e| e.to_string())?;
        if read == 0 {
            break;
        }
        sink.write(&buffer[..read]).await?;
        job.bytes.fetch_add(read as u64, Ordering::Relaxed);
        job.ctx.request_repaint_after(Duration::from_millis(150));
    }
    let status = child.wait().await.map_err(|e| e.to_string())?;
    let stderr = errors.await.unwrap_or_default();
    if !status.success() {
        return Err(if stderr.trim().is_empty() { format!("pg_dump thoát với mã {:?}", status.code()) } else { stderr.trim().to_owned() });
    }
    Ok(())
}

/// pg_restore reading the archive from stdin; returns the child, its stdin
/// and a task collecting (exit code, ignored error count, last error).
fn spawn_restore_stdin(
    job: &Arc<Job>,
    tools: &Tools,
    endpoint: &Endpoint,
    database: &str,
    options: &RestoreOptions,
) -> Result<(tokio::process::ChildStdin, tokio::task::JoinHandle<Result<u64, String>>), String> {
    let mut command = tool_command(&tools.tool("pg_restore"));
    command.stdin(Stdio::piped());
    connection_env(&mut command, endpoint);
    command.env("PGOPTIONS", "-c synchronous_commit=off -c maintenance_work_mem=512MB");
    command.args(connection_args(endpoint, database));
    command.arg("--verbose");
    command.args(options.flags(false));
    let mut child = command.spawn().map_err(|e| format!("Không chạy được pg_restore: {e}"))?;
    let stdin = child.stdin.take().ok_or("pg_restore không có stdin")?;
    let stderr = child.stderr.take();
    let job = job.clone();
    let task = tokio::spawn(async move {
        let mut ignored = 0u64;
        let mut last_error = String::new();
        let mut tables = 0u64;
        if let Some(stderr) = stderr {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let text = line.trim_start_matches("pg_restore: ");
                if text.starts_with("processing data for table") {
                    tables += 1;
                    job.permille.store(tables, Ordering::Relaxed);
                    job.note(text.to_owned());
                } else if text.contains("error") || text.starts_with("warning") {
                    if text.contains("error") {
                        last_error = text.to_owned();
                    }
                    job.note(text.to_owned());
                }
                if let Some(count) = text.strip_prefix("warning: errors ignored on restore: ") {
                    ignored = count.trim().parse().unwrap_or(0);
                }
            }
        }
        let status = child.wait().await.map_err(|e| e.to_string())?;
        if !status.success() && ignored == 0 {
            return Err(if last_error.is_empty() { format!("pg_restore thoát với mã {:?}", status.code()) } else { last_error });
        }
        Ok(ignored)
    });
    Ok((stdin, task))
}

async fn dump_local(job: &Job, source: &Source, tools: &Tools, format: DumpFormat, compression: &str, jobs: u32, output: &Path, options: &DumpOptions) -> Result<(), String> {
    let mut command = tool_command(&tools.tool("pg_dump"));
    connection_env(&mut command, &source.endpoint);
    command.args(connection_args(&source.endpoint, &source.database));
    command.arg(format!("--format={}", format.flag()));
    if format != DumpFormat::Plain || compression != "0" {
        command.arg(format!("--compress={compression}"));
    }
    if format == DumpFormat::Directory && jobs > 1 {
        command.arg(format!("--jobs={jobs}"));
    }
    command.arg(format!("--file={}", output.display()));
    command.arg("--verbose");
    command.args(options.flags());
    let child = command.spawn().map_err(|e| format!("Không chạy được pg_dump: {e}"))?;
    let watcher = {
        let output = output.to_path_buf();
        let job_bytes = Arc::new(AtomicU64::new(0));
        (output, job_bytes)
    };
    let mut last = Instant::now();
    let (code, lines) = run_logged(job, child, |line| {
        if last.elapsed() > Duration::from_millis(300) {
            job.bytes.store(dir_size(&watcher.0), Ordering::Relaxed);
            last = Instant::now();
        }
        if !line.contains("reading") && !line.contains("identifying") {
            job.note(line.trim_start_matches("pg_dump: ").to_owned());
        }
    })
    .await?;
    job.bytes.store(dir_size(output), Ordering::Relaxed);
    if code != 0 {
        let errors: Vec<&String> = lines.iter().filter(|l| l.contains("error")).collect();
        return Err(errors.last().map(|s| s.to_string()).unwrap_or_else(|| format!("pg_dump thoát với mã {code}")));
    }
    Ok(())
}

/// Number of TOC entries (for restore progress).
async fn toc_entries(tools: &Tools, archive: &Path) -> u64 {
    let mut command = tool_command(&tools.tool("pg_restore"));
    command.arg("--list").arg(archive);
    match command.output().await {
        Ok(output) => String::from_utf8_lossy(&output.stdout).lines().filter(|l| !l.starts_with(';') && !l.trim().is_empty()).count() as u64,
        Err(_) => 0,
    }
}

async fn create_database(target: &LocalTarget, job: &Job) -> Result<(), String> {
    let mut maintenance = target.endpoint.clone();
    maintenance.database = "postgres".into();
    let client = Client::connect(&maintenance).await?;
    let name = Family::Postgres.quote_ident(&target.database);
    let exists = client
        .run(&format!("SELECT 1 FROM pg_database WHERE datname = {}", Family::Postgres.quote_literal(&target.database)), 1)
        .await?
        .sets
        .first()
        .is_some_and(|s| !s.rows.is_empty());
    if exists {
        if !target.replace {
            return Err(format!("Database “{}” đã tồn tại ở máy local. Chọn tên khác hoặc bật “Ghi đè”.", target.database));
        }
        job.note(format!("Xoá database cũ {}", target.database));
        client.run(&format!("DROP DATABASE {name} WITH (FORCE)"), 1).await?;
    }
    client
        .run(&format!("CREATE DATABASE {name} TEMPLATE template0 ENCODING 'UTF8'"), 1)
        .await?;
    job.note(format!("Đã tạo database {}", target.database));
    Ok(())
}

/// pg_restore into `database`, with progress from the verbose log.
async fn restore_archive(job: &Job, tools: &Tools, endpoint: &Endpoint, database: &str, archive: &Path, options: &RestoreOptions) -> Result<u64, String> {
    let total = toc_entries(tools, archive).await.max(1);
    let mut command = tool_command(&tools.tool("pg_restore"));
    connection_env(&mut command, endpoint);
    // Session settings that make bulk loads and index builds much faster.
    command.env(
        "PGOPTIONS",
        "-c synchronous_commit=off -c maintenance_work_mem=1GB -c max_parallel_maintenance_workers=4 -c work_mem=64MB",
    );
    command.args(connection_args(endpoint, database));
    command.arg("--verbose");
    command.args(options.flags(true));
    command.arg(archive);
    let child = command.spawn().map_err(|e| format!("Không chạy được pg_restore: {e}"))?;
    let mut done = 0u64;
    let mut ignored = 0u64;
    let (code, lines) = run_logged(job, child, |line| {
        let text = line.trim_start_matches("pg_restore: ");
        if text.starts_with("creating ") || text.starts_with("processing data") || text.starts_with("launching item") || text.starts_with("processing item") {
            done += 1;
            job.permille.store((done * 1000 / total).min(999), Ordering::Relaxed);
            job.ctx.request_repaint_after(Duration::from_millis(150));
        }
        if text.starts_with("processing data") || text.starts_with("creating INDEX") || text.contains("error") || text.starts_with("warning") {
            job.note(text.to_owned());
        }
        if let Some(count) = text.strip_prefix("warning: errors ignored on restore: ") {
            ignored = count.trim().parse().unwrap_or(0);
        }
    })
    .await?;
    job.permille.store(1000, Ordering::Relaxed);
    if code != 0 && ignored == 0 {
        let errors: Vec<&String> = lines.iter().filter(|l| l.contains("error")).collect();
        return Err(errors.last().map(|s| s.to_string()).unwrap_or_else(|| format!("pg_restore thoát với mã {code}")));
    }
    Ok(ignored)
}

async fn analyze(job: &Job, tools: &Tools, endpoint: &Endpoint, database: &str) {
    let vacuumdb = tools.tool("vacuumdb");
    if vacuumdb.is_file() {
        let mut command = tool_command(&vacuumdb);
        connection_env(&mut command, endpoint);
        command.args(connection_args(endpoint, database));
        command.arg("--analyze-only").arg(format!("--jobs={}", cores()));
        if let Ok(child) = command.spawn() {
            let _ = run_logged(job, child, |_| {}).await;
            return;
        }
    }
    let mut endpoint = endpoint.clone();
    endpoint.database = database.to_owned();
    if let Ok(client) = Client::connect(&endpoint).await {
        let _ = client.run("ANALYZE", 1).await;
    }
}

fn human(bytes: u64) -> String {
    crate::ssh::sftp::human_size(bytes)
}

pub async fn backup_postgres(job: Arc<Job>, source: Source, plan: BackupPlan) {
    let result = backup_postgres_inner(&job, source, plan).await;
    job.finish(result);
}

/// Compression methods to try for a server-side dump, best first.
fn remote_methods(level: u8, remote_major: u32, restore_major: u32) -> Vec<String> {
    if level > 0 {
        return vec![level.to_string()];
    }
    let mut methods = Vec::new();
    if remote_major >= 16 && restore_major >= 16 {
        methods.push("zstd:3".to_owned());
        methods.push("lz4".to_owned());
    }
    methods.push("1".to_owned());
    methods
}

/// Backup straight into a new local database: the dump is piped into
/// pg_restore while it downloads, so restore time overlaps transfer time.
async fn stream_into_local(job: &Arc<Job>, source: &Source, plan: &BackupPlan, target: &LocalTarget, local: Option<Tools>, restorer: Tools, remote_major: Option<u32>, keep: Option<&Path>) -> Result<String, String> {
    job.set(Stage::Creating);
    create_database(target, job).await?;
    job.check()?;
    job.set(Stage::Streaming);
    let started = Instant::now();
    let methods = match (remote_major, &source.remote) {
        (Some(major), Some(_)) => remote_methods(plan.options.compress_level, major, restorer.major),
        _ => vec![if plan.options.compress_level > 0 { plan.options.compress_level.to_string() } else if local.as_ref().is_some_and(|t| t.major >= 16) { "lz4".into() } else { "1".into() }],
    };
    let mut last_error = String::new();
    for method in methods {
        let (stdin, restore) = spawn_restore_stdin(job, &restorer, &target.endpoint, &target.database, &plan.restore)?;
        let file = match keep {
            Some(path) => Sink::to_file(path).await?.file,
            None => None,
        };
        let mut sink = Sink { file, pipe: Some(stdin) };
        job.bytes.store(0, Ordering::Relaxed);
        let dumped = match (remote_major, &source.remote) {
            (Some(major), Some((session, host, port))) => {
                job.note(format!("pg_dump {major} chạy trên máy chủ (nén {method}), dữ liệu đổ thẳng vào pg_restore"));
                dump_remote(job, source, session, host, *port, &method, &mut sink, &plan.options).await
            }
            _ => {
                let tools = local.clone().ok_or_else(|| format!("Cần pg_dump phiên bản {} trở lên trên máy này.", source.server_major))?;
                job.note(format!("pg_dump {} chạy trên máy này, dữ liệu đổ thẳng vào pg_restore", tools.version));
                dump_local_stream(job, source, &tools, &method, &mut sink, &plan.options).await
            }
        };
        sink.finish().await?;
        let restored = restore.await.map_err(|e| e.to_string())?;
        match dumped {
            Ok(()) => {
                let ignored = restored?;
                let bytes = job.bytes.load(Ordering::Relaxed);
                job.note(format!("Sao lưu + khôi phục xong: {} trong {:.1}s", human(bytes), started.elapsed().as_secs_f32()));
                job.check()?;
                job.set(Stage::Analyzing);
                analyze(job, &restorer, &target.endpoint, &target.database).await;
                let mut summary = format!("Đã sao lưu và khôi phục vào “{}” sau {:.0}s ({} dữ liệu nén)", target.database, job.elapsed().as_secs_f32(), human(bytes));
                if ignored > 0 {
                    summary.push_str(&format!(" · {ignored} lỗi nhỏ đã bỏ qua (xem log)"));
                }
                return Ok(summary);
            }
            Err(error) if job.cancel.load(Ordering::Relaxed) => return Err(error),
            Err(error) if job.bytes.load(Ordering::Relaxed) == 0 && (error.contains("compress") || error.contains("not supported") || error.contains("unrecognized")) => {
                // Nothing reached pg_restore yet: try the next compression method.
                job.note(format!("Máy chủ không hỗ trợ nén {method}, thử cách khác"));
                last_error = error;
            }
            Err(error) => return Err(error),
        }
    }
    Err(last_error)
}

async fn backup_postgres_inner(job: &Arc<Job>, source: Source, mut plan: BackupPlan) -> Result<String, String> {
    if let Some(target) = &mut plan.target {
        target.replace = false;
    }
    let tools = find_pg_tools();
    let local = pick(&tools, source.server_major);
    job.note(format!(
        "Máy chủ PostgreSQL {} · công cụ trên máy này: {}",
        source.server_major,
        if tools.is_empty() { "chưa có".to_owned() } else { tools.iter().map(|t| t.version.clone()).collect::<Vec<_>>().join(", ") }
    ));
    let restorer = local.clone().or_else(|| tools.first().cloned());
    if plan.target.is_some() && restorer.is_none() {
        return Err("Máy này chưa có pg_restore. Cài PostgreSQL (Homebrew: brew install postgresql@16, Windows: bộ cài EnterpriseDB) rồi thử lại.".into());
    }
    let restore_major = restorer.as_ref().map(|t| t.major).unwrap_or(0);

    // 1. Where does pg_dump run?
    let mut remote_major = None;
    if let Some((session, _, _)) = &source.remote {
        if matches!(plan.options.format, DumpFormat::Custom) {
            job.note("Kiểm tra pg_dump trên máy chủ…");
            remote_major = remote_pg_dump(session).await.filter(|major| {
                *major >= source.server_major && (plan.target.is_none() || *major <= restore_major)
            });
        }
    }
    job.check()?;

    if let Some(target) = &plan.target {
        let restorer = restorer.clone().expect("checked above");
        if let Some(path) = &plan.file {
            *job.output.lock().unwrap() = Some(path.clone());
        }
        return stream_into_local(job, &source, &plan, target, local.clone(), restorer, remote_major, plan.file.as_deref()).await;
    }
    let keep = plan.file.is_some();
    let temp_root = std::env::temp_dir().join(format!("mapai-backup-{}-{}", std::process::id(), job.id));
    let _ = std::fs::create_dir_all(&temp_root);
    let parallel_local = remote_major.is_none() && !keep && plan.target.is_some();
    let archive: PathBuf = match &plan.file {
        Some(path) => path.clone(),
        None if parallel_local => temp_root.join("dump.dir"),
        None => temp_root.join("dump.custom"),
    };
    *job.output.lock().unwrap() = keep.then(|| archive.clone());

    job.set(Stage::Dumping);
    let dump_started = Instant::now();
    if let (Some(major), Some((session, host, port))) = (remote_major, &source.remote) {
        job.note(format!("pg_dump {major} chạy trên máy chủ, nén tại chỗ rồi truyền về"));
        let mut methods: Vec<String> = Vec::new();
        if plan.options.compress_level > 0 {
            methods.push(plan.options.compress_level.to_string());
        } else {
            if major >= 16 && restore_major >= 16 {
                methods.push("zstd:3".into());
                methods.push("lz4".into());
            }
            methods.push("1".into());
        }
        let mut last_error = String::new();
        let mut ok = false;
        for method in methods {
            job.bytes.store(0, Ordering::Relaxed);
            let mut sink = Sink::to_file(&archive).await?;
            let result = dump_remote(job, &source, session, host, *port, &method, &mut sink, &plan.options).await;
            sink.finish().await?;
            match result {
                Ok(()) => {
                    job.note(format!("Nén: {method}"));
                    ok = true;
                    break;
                }
                Err(error) if job.cancel.load(Ordering::Relaxed) => return Err(error),
                Err(error) if error.contains("compress") || error.contains("not supported") || error.contains("unrecognized") => {
                    job.note(format!("Máy chủ không hỗ trợ nén {method}, thử cách khác"));
                    last_error = error;
                }
                Err(error) => return Err(error),
            }
        }
        if !ok {
            return Err(last_error);
        }
    } else {
        let tools = local
            .clone()
            .ok_or_else(|| format!("Cần pg_dump phiên bản {} trở lên trên máy này (máy chủ là PostgreSQL {}).", source.server_major, source.server_major))?;
        let format = if parallel_local { DumpFormat::Directory } else { plan.options.format };
        let compression = if plan.options.compress_level > 0 {
            plan.options.compress_level.to_string()
        } else if format == DumpFormat::Plain {
            "0".into()
        } else if tools.major >= 16 {
            "lz4".into()
        } else {
            "1".into()
        };
        let jobs = if format == DumpFormat::Directory { plan.options.jobs.max(1) } else { 1 };
        job.note(format!("pg_dump {} chạy trên máy này ({}, {} luồng)", tools.version, format.label(), jobs));
        dump_local(job, &source, &tools, format, &compression, jobs, &archive, &plan.options).await?;
    }
    let dumped = job.bytes.load(Ordering::Relaxed).max(dir_size(&archive));
    job.note(format!("Sao lưu xong: {} trong {:.1}s", human(dumped), dump_started.elapsed().as_secs_f32()));
    job.check()?;

    let Some(target) = &plan.target else {
        return Ok(format!("Đã lưu {} ({}) sau {:.0}s", archive.display(), human(dumped), job.elapsed().as_secs_f32()));
    };
    let restorer = restorer.expect("checked above");
    job.set(Stage::Creating);
    create_database(target, job).await?;
    job.check()?;

    job.set(Stage::Restoring);
    let restore_started = Instant::now();
    let ignored = restore_archive(job, &restorer, &target.endpoint, &target.database, &archive, &plan.restore).await?;
    job.note(format!("Khôi phục xong trong {:.1}s", restore_started.elapsed().as_secs_f32()));
    job.check()?;

    job.set(Stage::Analyzing);
    analyze(job, &restorer, &target.endpoint, &target.database).await;
    if !keep {
        let _ = std::fs::remove_dir_all(&temp_root);
    }
    let mut summary = format!(
        "Đã sao lưu và khôi phục vào “{}” sau {:.0}s ({} dữ liệu nén)",
        target.database,
        job.elapsed().as_secs_f32(),
        human(dumped)
    );
    if ignored > 0 {
        summary.push_str(&format!(" · {ignored} lỗi nhỏ đã bỏ qua (xem log)"));
    }
    Ok(summary)
}

/// Restore an existing archive or .sql file into a database.
pub struct RestorePlan {
    pub file: PathBuf,
    pub endpoint: Endpoint,
    pub database: String,
    pub create: bool,
    pub replace: bool,
    pub options: RestoreOptions,
    pub server_major: u32,
}

fn is_plain_sql(path: &Path) -> bool {
    if path.is_dir() {
        return false;
    }
    let mut head = [0u8; 5];
    use std::io::Read;
    match std::fs::File::open(path).and_then(|mut f| f.read_exact(&mut head)) {
        Ok(()) => &head != b"PGDMP" && !path.extension().is_some_and(|e| e == "tar"),
        Err(_) => true,
    }
}

pub async fn restore_postgres(job: Arc<Job>, plan: RestorePlan) {
    let result = async {
        let tools = find_pg_tools();
        let tools = pick(&tools, plan.server_major)
            .or_else(|| tools.first().cloned())
            .ok_or_else(|| "Máy này chưa có pg_restore / psql. Cài PostgreSQL rồi thử lại.".to_owned())?;
        if plan.create {
            job.set(Stage::Creating);
            create_database(
                &LocalTarget {
                    endpoint: plan.endpoint.clone(),
                    database: plan.database.clone(),
                    replace: plan.replace,
                },
                &job,
            )
            .await?;
        }
        job.set(Stage::Restoring);
        if is_plain_sql(&plan.file) {
            let mut command = tool_command(&tools.tool("psql"));
            connection_env(&mut command, &plan.endpoint);
            command.args(connection_args(&plan.endpoint, &plan.database));
            command.arg("--quiet").arg("--file").arg(&plan.file);
            if plan.options.exit_on_error {
                command.arg("--set=ON_ERROR_STOP=1");
            }
            if plan.options.single_transaction {
                command.arg("--single-transaction");
            }
            let size = std::fs::metadata(&plan.file).map(|m| m.len()).unwrap_or(0);
            job.note(format!("psql -f {} ({})", plan.file.display(), human(size)));
            let child = command.spawn().map_err(|e| format!("Không chạy được psql: {e}"))?;
            let mut errors = 0u64;
            let (code, _) = run_logged(&job, child, |line| {
                if line.contains("ERROR") {
                    errors += 1;
                    job.note(line.to_owned());
                }
            })
            .await?;
            if code != 0 {
                return Err(format!("psql dừng với mã {code} ({errors} lỗi)"));
            }
            Ok(format!("Đã chạy file SQL vào “{}” sau {:.0}s · {errors} lỗi", plan.database, job.elapsed().as_secs_f32()))
        } else {
            let ignored = restore_archive(&job, &tools, &plan.endpoint, &plan.database, &plan.file, &plan.options).await?;
            job.set(Stage::Analyzing);
            analyze(&job, &tools, &plan.endpoint, &plan.database).await;
            Ok(format!(
                "Đã khôi phục vào “{}” sau {:.0}s{}",
                plan.database,
                job.elapsed().as_secs_f32(),
                if ignored > 0 { format!(" · {ignored} lỗi nhỏ đã bỏ qua") } else { String::new() }
            ))
        }
    }
    .await;
    job.finish(result);
}

// ───────────────────────────── Other databases ─────────────────────────────

/// MySQL / MariaDB: mysqldump to a file, optionally loaded into a local server.
pub async fn backup_mysql(job: Arc<Job>, endpoint: Endpoint, database: String, file: PathBuf, target: Option<LocalTarget>) {
    let result = async {
        let dump = find_binary("mysqldump").or_else(|| find_binary("mariadb-dump")).ok_or_else(|| {
            "Máy này chưa có mysqldump. Cài MySQL client (brew install mysql-client) rồi thử lại.".to_owned()
        })?;
        job.set(Stage::Dumping);
        let mut command = tool_command(&dump);
        command.env("MYSQL_PWD", endpoint.password.as_str());
        command.args([
            format!("--host={}", endpoint.host),
            format!("--port={}", endpoint.port),
            format!("--user={}", endpoint.user),
            "--single-transaction".into(),
            "--quick".into(),
            "--routines".into(),
            "--triggers".into(),
            "--events".into(),
            "--hex-blob".into(),
            format!("--result-file={}", file.display()),
            database.clone(),
        ]);
        let child = command.spawn().map_err(|e| format!("Không chạy được mysqldump: {e}"))?;
        let (code, lines) = run_logged(&job, child, |line| job.note(line.to_owned())).await?;
        if code != 0 {
            return Err(lines.last().cloned().unwrap_or_else(|| format!("mysqldump thoát với mã {code}")));
        }
        let size = std::fs::metadata(&file).map(|m| m.len()).unwrap_or(0);
        job.bytes.store(size, Ordering::Relaxed);
        *job.output.lock().unwrap() = Some(file.clone());
        let Some(target) = target else {
            return Ok(format!("Đã lưu {} ({})", file.display(), human(size)));
        };
        job.set(Stage::Creating);
        let client = Client::connect(&target.endpoint).await?;
        let name = Family::MySql.quote_ident(&target.database);
        if target.replace {
            client.run(&format!("DROP DATABASE IF EXISTS {name}"), 1).await?;
        }
        client.run(&format!("CREATE DATABASE {name} CHARACTER SET utf8mb4"), 1).await?;
        job.set(Stage::Restoring);
        let mysql = find_binary("mysql").or_else(|| find_binary("mariadb")).ok_or("Máy này chưa có mysql client.")?;
        let mut command = tool_command(&mysql);
        command.env("MYSQL_PWD", target.endpoint.password.as_str());
        command.args([
            format!("--host={}", target.endpoint.host),
            format!("--port={}", target.endpoint.port),
            format!("--user={}", target.endpoint.user),
            target.database.clone(),
            "-e".into(),
            format!("source {}", file.display()),
        ]);
        let child = command.spawn().map_err(|e| e.to_string())?;
        let (code, lines) = run_logged(&job, child, |line| job.note(line.to_owned())).await?;
        if code != 0 {
            return Err(lines.last().cloned().unwrap_or_else(|| format!("mysql thoát với mã {code}")));
        }
        Ok(format!("Đã sao lưu và nạp vào “{}” sau {:.0}s", target.database, job.elapsed().as_secs_f32()))
    }
    .await;
    job.finish(result);
}

/// SQLite: a consistent copy with `VACUUM INTO`.
pub async fn backup_sqlite(job: Arc<Job>, client: Arc<Client>, file: PathBuf) {
    let result = async {
        job.set(Stage::Dumping);
        let _ = std::fs::remove_file(&file);
        client
            .run(&format!("VACUUM INTO {}", Family::Sqlite.quote_literal(&file.to_string_lossy())), 1)
            .await?;
        let size = std::fs::metadata(&file).map(|m| m.len()).unwrap_or(0);
        job.bytes.store(size, Ordering::Relaxed);
        *job.output.lock().unwrap() = Some(file.clone());
        Ok(format!("Đã lưu {} ({})", file.display(), human(size)))
    }
    .await;
    job.finish(result);
}

/// SQL Server: server-side `BACKUP DATABASE … TO DISK` (path on the server).
pub async fn backup_sqlserver(job: Arc<Job>, client: Arc<Client>, database: String, server_path: String) {
    let result = async {
        job.set(Stage::Dumping);
        client
            .run(
                &format!(
                    "BACKUP DATABASE {} TO DISK = {} WITH COPY_ONLY, INIT, STATS = 10",
                    Family::SqlServer.quote_ident(&database),
                    Family::SqlServer.quote_literal(&server_path)
                ),
                1,
            )
            .await?;
        Ok(format!("Đã sao lưu vào {server_path} trên máy chủ"))
    }
    .await;
    job.finish(result);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dev_preset_flags_match_pgadmin_choices() {
        let flags = DumpOptions::default().flags();
        for flag in ["--no-owner", "--no-privileges", "--no-tablespaces"] {
            assert!(flags.contains(&flag.to_owned()), "{flag}");
        }
        assert!(!flags.iter().any(|f| f == "--clean"));
        let restore = RestoreOptions::default().flags(true);
        assert!(restore.iter().any(|f| f.starts_with("--jobs=")));
        let single = RestoreOptions { single_transaction: true, ..RestoreOptions::default() }.flags(true);
        assert!(single.contains(&"--single-transaction".to_owned()) && !single.iter().any(|f| f.starts_with("--jobs")));
    }

    #[test]
    fn quoting_is_shell_and_pgpass_safe() {
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
        assert_eq!(pgpass_escape("a:b\\c"), "a\\:b\\\\c");
    }

    #[test]
    fn finds_local_tools_when_installed() {
        let tools = find_pg_tools();
        if let Some(first) = tools.first() {
            assert!(first.major >= 9);
            assert!(first.tool("pg_restore").is_file());
        }
    }
}
