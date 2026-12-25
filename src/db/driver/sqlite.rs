//! SQLite over rusqlite (bundled library).
//!
//! rusqlite is blocking, so the connection lives behind a mutex and every
//! call runs on tokio's blocking pool. Cancelling uses SQLite's interrupt
//! handle, which is safe to call from any thread.

use super::{split, Cell, Column, ColumnInfo, Endpoint, Family, Kind, Object, Outcome, ResultSet, Structure};
use rusqlite::{types::ValueRef, Connection, ErrorCode, InterruptHandle, OpenFlags};
use std::sync::{Arc, Mutex};

/// Rows per batch handed to the export sink.
const STREAM_BATCH: usize = 5000;
/// Blob bytes shown before the display is cut with `…`.
const BLOB_PREVIEW: usize = 256;

pub struct Lite {
    conn: Arc<Mutex<Connection>>,
    interrupt: Arc<InterruptHandle>,
}

#[derive(Clone)]
pub struct Cancel {
    interrupt: Arc<InterruptHandle>,
}

impl Cancel {
    pub fn cancel(&self) -> Result<(), String> {
        self.interrupt.interrupt();
        Ok(())
    }
}

fn error_text(error: rusqlite::Error) -> String {
    if error.sqlite_error_code() == Some(ErrorCode::OperationInterrupted) {
        return "Câu lệnh đã bị huỷ.".into();
    }
    super::tidy(error)
}

fn numeric(type_name: &str) -> bool {
    ["int", "real", "numeric", "decimal", "float", "double"]
        .iter()
        .any(|t| type_name.contains(t))
}

fn hex(bytes: &[u8]) -> String {
    let shown = &bytes[..bytes.len().min(BLOB_PREVIEW)];
    let mut text = String::with_capacity(2 + shown.len() * 2 + 3);
    text.push_str("0x");
    for byte in shown {
        text.push_str(&format!("{byte:02x}"));
    }
    if bytes.len() > BLOB_PREVIEW {
        text.push('…');
    }
    text
}

fn cell(value: ValueRef<'_>) -> Cell {
    match value {
        ValueRef::Null => None,
        ValueRef::Integer(i) => Some(i.to_string()),
        ValueRef::Real(f) => Some(if f.is_finite() && f.fract() == 0.0 && f.abs() < 1e15 {
            format!("{f:.1}")
        } else {
            f.to_string()
        }),
        ValueRef::Text(t) => Some(String::from_utf8_lossy(t).into_owned()),
        ValueRef::Blob(b) => Some(hex(b)),
    }
}

/// Declared column types of a statement (rusqlite exposes them only behind a
/// feature we do not enable, so ask the C API on a throwaway prepare).
fn decltypes(conn: &Connection, sql: &str) -> Vec<String> {
    use rusqlite::ffi;
    let Ok(text) = std::ffi::CString::new(sql) else {
        return Vec::new();
    };
    let mut types = Vec::new();
    // SAFETY: the handle is valid while `conn` is borrowed; the statement is
    // prepared, read and finalized here and never escapes.
    unsafe {
        let db = conn.handle();
        let mut stmt: *mut ffi::sqlite3_stmt = std::ptr::null_mut();
        let rc = ffi::sqlite3_prepare_v2(db, text.as_ptr(), -1, &mut stmt, std::ptr::null_mut());
        if rc != ffi::SQLITE_OK || stmt.is_null() {
            if !stmt.is_null() {
                ffi::sqlite3_finalize(stmt);
            }
            return types;
        }
        let count = ffi::sqlite3_column_count(stmt);
        for i in 0..count {
            let ptr = ffi::sqlite3_column_decltype(stmt, i);
            types.push(if ptr.is_null() {
                String::new()
            } else {
                std::ffi::CStr::from_ptr(ptr).to_string_lossy().to_lowercase()
            });
        }
        ffi::sqlite3_finalize(stmt);
    }
    types
}

fn columns_of(conn: &Connection, stmt: &rusqlite::Statement<'_>, sql: &str) -> Vec<Column> {
    let types = decltypes(conn, sql);
    stmt.column_names()
        .enumerate()
        .map(|(i, name)| {
            let type_name = types.get(i).cloned().unwrap_or_default();
            Column {
                name: name.to_owned(),
                numeric: numeric(&type_name),
                type_name,
            }
        })
        .collect()
}

/// Every row of a metadata query, with positional text parameters.
fn rows(conn: &Connection, sql: &str, params: &[&str]) -> Result<Vec<Vec<Cell>>, String> {
    let mut stmt = conn.prepare(sql).map_err(error_text)?;
    let count = stmt.column_count();
    let mut rows = stmt
        .query(rusqlite::params_from_iter(params.iter()))
        .map_err(error_text)?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().map_err(error_text)? {
        out.push((0..count).map(|i| row.get_ref(i).ok().and_then(cell)).collect());
    }
    Ok(out)
}

fn text(row: &[Cell], i: usize) -> String {
    row.get(i).cloned().flatten().unwrap_or_default()
}

fn schema_name(schema: &str) -> &str {
    if schema.is_empty() {
        "main"
    } else {
        schema
    }
}

fn master(schema: &str) -> String {
    format!("{}.sqlite_master", Family::Sqlite.quote_ident(schema_name(schema)))
}

/// True when `sql` is one or more whole statements (a trigger body cut at an
/// inner `;` is not).
fn complete(sql: &str) -> bool {
    let Ok(text) = std::ffi::CString::new(format!("{sql}\n;")) else {
        return true;
    };
    // SAFETY: sqlite3_complete only reads the NUL-terminated string.
    unsafe { rusqlite::ffi::sqlite3_complete(text.as_ptr()) != 0 }
}

/// Splits a script, re-joining pieces the generic splitter cut inside a
/// `CREATE TRIGGER … BEGIN … END` body.
fn statements(script: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut start: Option<usize> = None;
    for piece in split::split(script, Family::Sqlite) {
        let from = *start.get_or_insert(piece.start);
        let text = &script[from..piece.end];
        if complete(text) {
            out.push(text.trim().to_owned());
            start = None;
        }
    }
    if let Some(from) = start {
        out.push(script[from..].trim().to_owned());
    }
    out
}

fn with_position(message: String, many: bool, index: usize) -> String {
    if many {
        format!("Câu lệnh {}: {message}", index + 1)
    } else {
        message
    }
}

/// Runs one statement; row-returning ones keep up to `limit` rows.
fn execute(conn: &Connection, sql: &str, limit: usize) -> Result<ResultSet, String> {
    let mut stmt = conn.prepare(sql).map_err(error_text)?;
    if stmt.column_count() > 0 {
        let columns = columns_of(conn, &stmt, sql);
        let count = columns.len();
        let mut set = ResultSet {
            columns,
            ..ResultSet::default()
        };
        let mut rows = stmt.query([]).map_err(error_text)?;
        while let Some(row) = rows.next().map_err(error_text)? {
            if set.rows.len() >= limit {
                set.more = true;
                break;
            }
            set.rows.push((0..count).map(|i| row.get_ref(i).ok().and_then(cell)).collect());
        }
        set.command = format!("{} dòng", set.rows.len());
        Ok(set)
    } else {
        let before = conn.total_changes();
        stmt.execute([]).map_err(error_text)?;
        // `changes()` keeps the last DML count across DDL; only trust it when
        // this statement changed something.
        let changed = if conn.total_changes() == before { 0 } else { conn.changes() };
        Ok(ResultSet {
            affected: Some(changed),
            command: format!("{changed} dòng bị ảnh hưởng"),
            ..ResultSet::default()
        })
    }
}

impl Lite {
    pub async fn connect(endpoint: &Endpoint) -> Result<Self, String> {
        let path = endpoint.database.trim().to_owned();
        if path.is_empty() {
            return Err("Chưa chọn tệp SQLite.".into());
        }
        let read_only = endpoint.read_only;
        let init_sql = endpoint.init_sql.clone();
        let conn = tokio::task::spawn_blocking(move || -> Result<Connection, String> {
            let flags = if read_only {
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI | OpenFlags::SQLITE_OPEN_NO_MUTEX
            } else {
                OpenFlags::SQLITE_OPEN_READ_WRITE
                    | OpenFlags::SQLITE_OPEN_CREATE
                    | OpenFlags::SQLITE_OPEN_URI
                    | OpenFlags::SQLITE_OPEN_NO_MUTEX
            };
            let conn = Connection::open_with_flags(&path, flags)
                .map_err(|e| format!("Không mở được “{path}”: {}", error_text(e)))?;
            conn.busy_timeout(std::time::Duration::from_secs(5)).map_err(error_text)?;
            conn.execute_batch("PRAGMA foreign_keys = ON").map_err(error_text)?;
            // Opening is lazy: touch the schema so a non-database file fails here.
            conn.query_row("SELECT count(*) FROM sqlite_master", [], |_| Ok(()))
                .map_err(error_text)?;
            if !init_sql.trim().is_empty() {
                conn.execute_batch(&init_sql).map_err(error_text)?;
            }
            Ok(conn)
        })
        .await
        .map_err(|e| e.to_string())??;
        let interrupt = Arc::new(conn.get_interrupt_handle());
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            interrupt,
        })
    }

    pub fn version(&self) -> String {
        format!("SQLite {}", rusqlite::version())
    }

    async fn call<T, F>(&self, f: F) -> Result<T, String>
    where
        T: Send + 'static,
        F: FnOnce(&Connection) -> Result<T, String> + Send + 'static,
    {
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || {
            let guard = conn.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            f(&guard)
        })
        .await
        .map_err(|e| e.to_string())?
    }

    pub async fn databases(&self) -> Result<Vec<String>, String> {
        self.call(|conn| {
            let mut names = vec!["main".to_owned()];
            for row in rows(conn, "SELECT name FROM pragma_database_list ORDER BY seq", &[])? {
                let name = text(&row, 0);
                if name != "main" && name != "temp" && !name.is_empty() {
                    names.push(name);
                }
            }
            Ok(names)
        })
        .await
    }

    pub async fn schemas(&self) -> Result<Vec<String>, String> {
        Ok(vec!["main".into()])
    }

    pub async fn objects(&self, schema: &str) -> Result<Vec<Object>, String> {
        let sql = format!(
            "SELECT type, name, tbl_name FROM {} \
              WHERE (type = 'table' AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\') OR type IN ('view', 'trigger') \
              ORDER BY CASE type WHEN 'table' THEN 0 WHEN 'view' THEN 1 ELSE 2 END, name",
            master(schema)
        );
        self.call(move |conn| {
            Ok(rows(conn, &sql, &[])?
                .into_iter()
                .map(|row| {
                    let kind = match text(&row, 0).as_str() {
                        "view" => Kind::View,
                        "trigger" => Kind::Trigger,
                        _ => Kind::Table,
                    };
                    Object {
                        kind,
                        name: text(&row, 1),
                        detail: if kind == Kind::Trigger { text(&row, 2) } else { String::new() },
                    }
                })
                .collect())
        })
        .await
    }

    pub async fn structure(&self, schema: &str, table: &str) -> Result<Structure, String> {
        let schema = schema_name(schema).to_owned();
        let table = table.to_owned();
        self.call(move |conn| structure(conn, &schema, &table)).await
    }

    pub async fn ddl(&self, schema: &str, object: &Object) -> Result<String, String> {
        let schema = schema_name(schema).to_owned();
        let name = object.name.clone();
        let kind = object.kind;
        self.call(move |conn| {
            let table = master(&schema);
            let ty = match kind {
                Kind::View => "view",
                Kind::Trigger => "trigger",
                _ => "table",
            };
            let found = rows(conn, &format!("SELECT sql FROM {table} WHERE name = ?1 AND type = ?2"), &[&name, ty])?;
            let sql = found
                .first()
                .and_then(|row| row.first().cloned().flatten())
                .ok_or_else(|| format!("Không tìm thấy “{name}”."))?;
            let mut ddl = format!("{};\n", sql.trim_end().trim_end_matches(';'));
            if kind == Kind::Table {
                for row in rows(
                    conn,
                    &format!("SELECT sql FROM {table} WHERE type = 'index' AND tbl_name = ?1 AND sql IS NOT NULL ORDER BY name"),
                    &[&name],
                )? {
                    ddl.push_str(&format!("{};\n", text(&row, 0).trim_end().trim_end_matches(';')));
                }
            }
            Ok(ddl)
        })
        .await
    }

    pub async fn run(&self, sql: &str, limit: usize) -> Result<Outcome, String> {
        let statements = statements(sql);
        self.call(move |conn| {
            let many = statements.len() > 1;
            let mut outcome = Outcome::default();
            for (index, statement) in statements.iter().enumerate() {
                let set = execute(conn, statement, limit).map_err(|e| with_position(e, many, index))?;
                outcome.sets.push(set);
            }
            Ok(outcome)
        })
        .await
    }

    pub async fn more(&self, _limit: usize) -> Result<Option<ResultSet>, String> {
        Ok(None)
    }

    pub async fn finish(&self) {}

    pub fn canceller(&self) -> Cancel {
        Cancel {
            interrupt: self.interrupt.clone(),
        }
    }

    pub async fn activity(&self) -> Result<ResultSet, String> {
        Ok(ResultSet::default())
    }

    pub async fn terminate(&self, _pid: &str) -> Result<(), String> {
        Ok(())
    }

    pub async fn stream(
        &self,
        sql: &str,
        sink: &mut (dyn FnMut(&[Column], Vec<Vec<Cell>>) -> Result<(), String> + Send),
    ) -> Result<u64, String> {
        let statement = sql.trim().trim_end_matches(';').to_owned();
        let (tx, mut rx) = tokio::sync::mpsc::channel::<(Arc<Vec<Column>>, Vec<Vec<Cell>>)>(2);
        let conn = self.conn.clone();
        let task = tokio::task::spawn_blocking(move || -> Result<u64, String> {
            let conn = conn.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            let mut stmt = conn.prepare(&statement).map_err(error_text)?;
            let columns = Arc::new(columns_of(&conn, &stmt, &statement));
            let count = columns.len();
            let mut total = 0u64;
            let mut batch = Vec::with_capacity(STREAM_BATCH.min(1024));
            let mut rows = stmt.query([]).map_err(error_text)?;
            while let Some(row) = rows.next().map_err(error_text)? {
                batch.push((0..count).map(|i| row.get_ref(i).ok().and_then(cell)).collect());
                total += 1;
                if batch.len() == STREAM_BATCH {
                    if tx.blocking_send((columns.clone(), std::mem::take(&mut batch))).is_err() {
                        // The receiver gave up (sink error); it reports why.
                        return Ok(total);
                    }
                }
            }
            if !batch.is_empty() || total == 0 {
                let _ = tx.blocking_send((columns, batch));
            }
            Ok(total)
        });
        while let Some((columns, batch)) = rx.recv().await {
            if let Err(error) = sink(&columns, batch) {
                drop(rx);
                self.interrupt.interrupt();
                let _ = task.await;
                return Err(error);
            }
        }
        task.await.map_err(|e| e.to_string())?
    }
}

fn structure(conn: &Connection, schema: &str, table: &str) -> Result<Structure, String> {
    let columns = rows(
        conn,
        "SELECT name, type, \"notnull\", dflt_value, pk, hidden FROM pragma_table_xinfo(?1, ?2) ORDER BY cid",
        &[table, schema],
    )?
    .into_iter()
    .filter(|row| text(row, 5) != "1")
    .map(|row| ColumnInfo {
        name: text(&row, 0),
        data_type: text(&row, 1),
        nullable: text(&row, 2) == "0",
        default: row.get(3).cloned().flatten(),
        primary_key: text(&row, 4) != "0" && !text(&row, 4).is_empty(),
        comment: match text(&row, 5).as_str() {
            "2" => "GENERATED (VIRTUAL)".into(),
            "3" => "GENERATED (STORED)".into(),
            _ => String::new(),
        },
    })
    .collect();
    let ident = |s: &str| Family::Sqlite.quote_ident(s);
    let master = master(schema);

    let mut indexes = Vec::new();
    for row in rows(
        conn,
        "SELECT name, \"unique\", origin FROM pragma_index_list(?1, ?2) ORDER BY origin = 'pk' DESC, name",
        &[table, schema],
    )? {
        let name = text(&row, 0);
        let stored = rows(conn, &format!("SELECT sql FROM {master} WHERE type = 'index' AND name = ?1"), &[&name])?
            .into_iter()
            .next()
            .and_then(|r| r.into_iter().next().flatten());
        let definition = match stored {
            Some(sql) => sql,
            None => {
                let cols: Vec<String> = rows(conn, "SELECT name FROM pragma_index_info(?1, ?2) ORDER BY seqno", &[&name, schema])?
                    .into_iter()
                    .map(|r| ident(&text(&r, 0)))
                    .collect();
                let cols = cols.join(", ");
                match text(&row, 2).as_str() {
                    "pk" => format!("PRIMARY KEY ({cols})"),
                    "u" => format!("UNIQUE ({cols})"),
                    _ => format!(
                        "CREATE {}INDEX {} ON {} ({cols})",
                        if text(&row, 1) == "1" { "UNIQUE " } else { "" },
                        ident(&name),
                        ident(table)
                    ),
                }
            }
        };
        indexes.push((name, definition));
    }

    // Foreign keys: one row per column, grouped by id.
    let mut constraints: Vec<(String, String)> = Vec::new();
    let mut current: Option<(String, String, Vec<String>, Vec<String>, String, String)> = None;
    let flush = |entry: (String, String, Vec<String>, Vec<String>, String, String), out: &mut Vec<(String, String)>| {
        let (id, target, from, to, on_update, on_delete) = entry;
        let mut definition = format!("FOREIGN KEY ({}) REFERENCES {}", from.join(", "), ident(&target));
        if !to.is_empty() {
            definition.push_str(&format!(" ({})", to.join(", ")));
        }
        if !on_update.is_empty() && on_update != "NO ACTION" {
            definition.push_str(&format!(" ON UPDATE {on_update}"));
        }
        if !on_delete.is_empty() && on_delete != "NO ACTION" {
            definition.push_str(&format!(" ON DELETE {on_delete}"));
        }
        out.push((format!("fk_{table}_{id}"), definition));
    };
    for row in rows(
        conn,
        "SELECT id, \"table\", \"from\", \"to\", on_update, on_delete FROM pragma_foreign_key_list(?1, ?2) ORDER BY id, seq",
        &[table, schema],
    )? {
        let id = text(&row, 0);
        if current.as_ref().is_some_and(|c| c.0 != id) {
            flush(current.take().unwrap(), &mut constraints);
        }
        let entry = current.get_or_insert_with(|| (id, text(&row, 1), Vec::new(), Vec::new(), text(&row, 4), text(&row, 5)));
        entry.2.push(ident(&text(&row, 2)));
        if let Some(to) = row.get(3).cloned().flatten() {
            entry.3.push(ident(&to));
        }
    }
    if let Some(entry) = current {
        flush(entry, &mut constraints);
    }

    let triggers = rows(
        conn,
        &format!("SELECT name, sql FROM {master} WHERE type = 'trigger' AND tbl_name = ?1 ORDER BY name"),
        &[table],
    )?
    .into_iter()
    .map(|row| (text(&row, 0), text(&row, 1)))
    .collect();

    Ok(Structure {
        columns,
        indexes,
        constraints,
        triggers,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn endpoint(path: &str) -> Endpoint {
        Endpoint {
            family: Family::Sqlite,
            host: String::new(),
            port: 0,
            user: String::new(),
            password: Default::default(),
            database: path.to_owned(),
            ssl: super::super::SslMode::Disable,
            connect_timeout: Duration::from_secs(5),
            init_sql: String::new(),
            read_only: false,
            application_name: String::new(),
        }
    }

    fn temp_path(tag: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("mapai-sqlite-{tag}-{}-{nanos}.db", std::process::id()))
    }

    #[test]
    fn formats_values() {
        assert_eq!(cell(ValueRef::Null), None);
        assert_eq!(cell(ValueRef::Integer(-7)).unwrap(), "-7");
        assert_eq!(cell(ValueRef::Real(2.0)).unwrap(), "2.0");
        assert_eq!(cell(ValueRef::Real(1.25)).unwrap(), "1.25");
        assert_eq!(cell(ValueRef::Blob(&[0xde, 0xad])).unwrap(), "0xdead");
        let long = vec![0xabu8; 300];
        let shown = cell(ValueRef::Blob(&long)).unwrap();
        assert!(shown.ends_with('…'));
        assert_eq!(shown.len(), 2 + 512 + '…'.len_utf8());
        assert!(numeric("integer") && numeric("decimal(10,2)") && numeric("double precision"));
        assert!(!numeric("text") && !numeric(""));
    }

    #[tokio::test]
    async fn export_full_select_keeps_unicode_and_old_file_on_failure() {
        use crate::db::{driver::Client, transfer::{export, Format, Progress}};
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("export.db");
        let client = Client::Sqlite(Lite::connect(&endpoint(db.to_str().unwrap())).await.unwrap());
        let sql = r#"WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x<12006)
            SELECT x AS id, 'Bồn INOX Sơn Hà & Đặng <Việt>' AS "Tên hàng", '00123', '=1+1', NULL
            FROM n WHERE x%2=0 ORDER BY x DESC LIMIT 6001"#;
        let path = dir.path().join("test.xlsx");
        let p = Progress::default();
        assert_eq!(export(&client, sql, &path, Format::Xlsx, "t", &p).await.unwrap(), 6001);
        assert_eq!(p.rows.load(std::sync::atomic::Ordering::Relaxed), 6001);
        let bytes = std::fs::read(&path).unwrap();
        assert!(bytes.starts_with(b"PK"));
        if let Some(sample) = std::env::var_os("MAPAI_TEST_XLSX") {
            std::fs::copy(&path, sample).unwrap();
        }
        assert!(export(&client, "SELECT * FROM absent", &path, Format::Csv, "t", &p).await.is_err());
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        p.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(export(&client, sql, &path, Format::Xlsx, "t", &p).await.is_err());
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
    }

    #[tokio::test]
    async fn end_to_end() {
        let path = temp_path("e2e");
        let lite = Lite::connect(&endpoint(path.to_str().unwrap())).await.unwrap();
        assert!(lite.version().starts_with("SQLite 3."));

        let outcome = lite
            .run(
                "CREATE TABLE parent (id INTEGER PRIMARY KEY, label TEXT UNIQUE);
                 CREATE TABLE item (
                     id INTEGER PRIMARY KEY,
                     name TEXT NOT NULL DEFAULT 'x',
                     price REAL,
                     data BLOB,
                     parent_id INTEGER REFERENCES parent(id) ON DELETE CASCADE
                 );
                 CREATE INDEX item_name ON item (name);
                 CREATE VIEW cheap AS SELECT * FROM item WHERE price < 10;
                 CREATE TRIGGER item_touch AFTER UPDATE ON item BEGIN SELECT 1; END;
                 INSERT INTO parent (id, label) VALUES (1, 'p');
                 INSERT INTO item (name, price, data, parent_id) VALUES ('a', 1.5, x'00ff', 1), ('b', 2, NULL, NULL), ('c', NULL, NULL, 1);",
                100,
            )
            .await
            .unwrap();
        assert_eq!(outcome.sets.len(), 7);
        assert_eq!(outcome.sets[0].affected, Some(0));
        assert_eq!(outcome.sets[6].affected, Some(3));
        assert_eq!(outcome.sets[6].command, "3 dòng bị ảnh hưởng");

        let outcome = lite.run("SELECT id, name, price, data FROM item ORDER BY id", 2).await.unwrap();
        let set = &outcome.sets[0];
        assert_eq!(set.rows.len(), 2);
        assert!(set.more);
        assert_eq!(set.command, "2 dòng");
        assert_eq!(set.columns[0].type_name, "integer");
        assert!(set.columns[0].numeric);
        assert!(!set.columns[1].numeric);
        assert!(set.columns[2].numeric);
        assert_eq!(set.rows[0][3].as_deref(), Some("0x00ff"));
        assert_eq!(set.rows[1][2].as_deref(), Some("2.0"));
        assert_eq!(set.rows[1][3], None);
        assert!(lite.more(10).await.unwrap().is_none());

        let set = &lite.run("SELECT count(*) AS n FROM item", 10).await.unwrap().sets[0];
        assert!(!set.more);
        assert_eq!(set.rows[0][0].as_deref(), Some("3"));
        assert_eq!(set.columns[0].type_name, "");

        let error = lite.run("SELECT 1; SELECT * FROM missing", 10).await.unwrap_err();
        assert!(error.starts_with("Câu lệnh 2: "), "{error}");
        assert!(error.contains("missing"));

        assert_eq!(lite.databases().await.unwrap(), vec!["main".to_owned()]);
        assert_eq!(lite.schemas().await.unwrap(), vec!["main".to_owned()]);
        let objects = lite.objects("main").await.unwrap();
        let names: Vec<(Kind, &str, &str)> =
            objects.iter().map(|o| (o.kind, o.name.as_str(), o.detail.as_str())).collect();
        assert_eq!(
            names,
            vec![
                (Kind::Table, "item", ""),
                (Kind::Table, "parent", ""),
                (Kind::View, "cheap", ""),
                (Kind::Trigger, "item_touch", "item"),
            ]
        );

        let structure = lite.structure("main", "item").await.unwrap();
        assert_eq!(structure.columns.len(), 5);
        assert!(structure.columns[0].primary_key);
        assert!(!structure.columns[1].nullable);
        assert_eq!(structure.columns[1].default.as_deref(), Some("'x'"));
        assert_eq!(structure.columns[2].data_type, "REAL");
        assert!(structure.indexes.iter().any(|(n, d)| n == "item_name" && d.starts_with("CREATE INDEX")));
        assert_eq!(structure.constraints.len(), 1);
        assert!(structure.constraints[0].1.contains("REFERENCES \"parent\" (\"id\") ON DELETE CASCADE"));
        assert_eq!(structure.triggers.len(), 1);
        let parent = lite.structure("main", "parent").await.unwrap();
        assert!(parent.indexes.iter().any(|(_, d)| d == "UNIQUE (\"label\")"), "{:?}", parent.indexes);

        let ddl = lite.ddl("main", &objects[0]).await.unwrap();
        assert!(ddl.starts_with("CREATE TABLE item"));
        assert!(ddl.contains("CREATE INDEX item_name ON item (name);"));
        let view = lite.ddl("main", &objects[2]).await.unwrap();
        assert!(view.starts_with("CREATE VIEW cheap"));

        let mut seen = Vec::new();
        let total = lite
            .stream("SELECT id FROM item ORDER BY id;", &mut |columns, rows| {
                assert_eq!(columns[0].name, "id");
                seen.extend(rows);
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(total, 3);
        assert_eq!(seen.len(), 3);

        assert!(lite.canceller().cancel().is_ok());
        assert!(lite.activity().await.unwrap().rows.is_empty());
        drop(lite);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn read_only_rejects_writes() {
        let path = temp_path("ro");
        {
            let lite = Lite::connect(&endpoint(path.to_str().unwrap())).await.unwrap();
            lite.run("CREATE TABLE t (a INTEGER)", 10).await.unwrap();
        }
        let mut ep = endpoint(path.to_str().unwrap());
        ep.read_only = true;
        let lite = Lite::connect(&ep).await.unwrap();
        assert!(lite.run("INSERT INTO t VALUES (1)", 10).await.is_err());
        assert!(lite.run("SELECT * FROM t", 10).await.is_ok());
        drop(lite);
        let _ = std::fs::remove_file(&path);
    }
}
