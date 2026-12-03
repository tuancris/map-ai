//! PostgreSQL (and wire-compatible: CockroachDB, TimescaleDB, YugabyteDB,
//! Redshift, Supabase, Neon …) over tokio-postgres.
//!
//! Everything runs on the simple-query protocol, whose results arrive as
//! text, so no per-type decoding is needed. Large SELECTs are paged with a
//! server-side cursor: the first page shows at once and memory stays bounded
//! however big the table is.

use super::{split, tidy, Cell, Column, ColumnInfo, Endpoint, Kind, Object, Outcome, ResultSet, SslMode, Structure};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_postgres::{AsyncMessage, Client, Connection, SimpleQueryMessage};

const CURSOR: &str = "mapai_cursor";

pub struct Pg {
    client: Client,
    version: String,
    ssl: SslMode,
    notices: Arc<Mutex<Vec<String>>>,
    /// A transaction the user opened (BEGIN … COMMIT) is in progress.
    in_tx: AtomicBool,
    /// Open paging cursor; `true` when we opened the transaction around it.
    cursor: Mutex<Option<bool>>,
    cursor_columns: Mutex<Vec<Column>>,
    /// Cursor paging uses session state (one transaction, one cursor name):
    /// runs on the same client take turns.
    turn: tokio::sync::Mutex<()>,
}

#[derive(Clone)]
pub struct Cancel {
    token: tokio_postgres::CancelToken,
    ssl: SslMode,
}

impl Cancel {
    pub async fn cancel(&self) -> Result<(), String> {
        if self.ssl == SslMode::Disable {
            self.token.cancel_query(tokio_postgres::NoTls).await.map_err(tidy)
        } else {
            let tls = tokio_postgres_rustls::MakeRustlsConnect::new(super::tls::client_config(self.ssl)?);
            self.token.cancel_query(tls).await.map_err(tidy)
        }
    }
}

fn spawn_connection<S, T>(mut connection: Connection<S, T>, notices: Arc<Mutex<Vec<String>>>)
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    T: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        loop {
            let message = std::future::poll_fn(|cx| connection.poll_message(cx)).await;
            match message {
                Some(Ok(AsyncMessage::Notice(notice))) => {
                    let mut text = format!("{}: {}", notice.severity(), notice.message());
                    if let Some(detail) = notice.detail() {
                        text.push_str(&format!("\n{detail}"));
                    }
                    if let Ok(mut list) = notices.lock() {
                        if list.len() < 500 {
                            list.push(text);
                        }
                    }
                }
                Some(Ok(_)) => {}
                Some(Err(_)) | None => break,
            }
        }
    });
}

fn numeric(type_name: &str) -> bool {
    matches!(
        type_name,
        "int2" | "int4" | "int8" | "numeric" | "float4" | "float8" | "oid" | "money" | "smallint"
            | "integer" | "bigint" | "real" | "double precision"
    )
}

/// Explains common connection failures in plain words.
fn connect_error(error: tokio_postgres::Error, endpoint: &Endpoint) -> String {
    let text = tidy(&error);
    if let Some(db) = error.as_db_error() {
        return match db.code().code() {
            "28P01" => "Sai mật khẩu.".into(),
            "28000" => format!("Máy chủ từ chối user “{}”: {}", endpoint.user, db.message()),
            "3D000" => format!("Database “{}” không tồn tại.", endpoint.database),
            _ => db.message().to_owned(),
        };
    }
    if text.contains("Connection refused") || text.contains("connection refused") {
        format!("{}:{} từ chối kết nối. PostgreSQL có đang chạy không?", endpoint.host, endpoint.port)
    } else if text.contains("server does not support TLS") || text.contains("TLS") && endpoint.ssl == SslMode::Require {
        "Máy chủ không hỗ trợ SSL. Đổi SSL sang “Tắt” hoặc “Ưu tiên”.".into()
    } else {
        text
    }
}

impl Pg {
    pub async fn connect(endpoint: &Endpoint) -> Result<Self, String> {
        let mut config = tokio_postgres::Config::new();
        config
            .host(&endpoint.host)
            .port(endpoint.port)
            .user(&endpoint.user)
            .dbname(if endpoint.database.is_empty() { "postgres" } else { &endpoint.database })
            .application_name(&endpoint.application_name)
            .connect_timeout(endpoint.connect_timeout);
        if !endpoint.password.is_empty() {
            config.password(endpoint.password.as_bytes());
        }
        let notices = Arc::new(Mutex::new(Vec::new()));
        let client = match endpoint.ssl {
            SslMode::Disable => {
                config.ssl_mode(tokio_postgres::config::SslMode::Disable);
                let (client, connection) =
                    config.connect(tokio_postgres::NoTls).await.map_err(|e| connect_error(e, endpoint))?;
                spawn_connection(connection, notices.clone());
                client
            }
            mode => {
                config.ssl_mode(if mode == SslMode::Prefer {
                    tokio_postgres::config::SslMode::Prefer
                } else {
                    tokio_postgres::config::SslMode::Require
                });
                let tls = tokio_postgres_rustls::MakeRustlsConnect::new(super::tls::client_config(mode)?);
                let (client, connection) = config.connect(tls).await.map_err(|e| connect_error(e, endpoint))?;
                spawn_connection(connection, notices.clone());
                client
            }
        };
        let pg = Self {
            client,
            version: String::new(),
            ssl: endpoint.ssl,
            notices,
            in_tx: AtomicBool::new(false),
            cursor: Mutex::new(None),
            cursor_columns: Mutex::new(Vec::new()),
            turn: tokio::sync::Mutex::new(()),
        };
        if endpoint.read_only {
            pg.client
                .batch_execute("SET default_transaction_read_only = on")
                .await
                .map_err(tidy)?;
        }
        if !endpoint.init_sql.trim().is_empty() {
            pg.client.batch_execute(&endpoint.init_sql).await.map_err(tidy)?;
        }
        let version = pg
            .scalar("SELECT current_setting('server_version')")
            .await
            .unwrap_or_default();
        Ok(Self { version, ..pg })
    }

    pub fn version(&self) -> String {
        format!("PostgreSQL {}", self.version.split_whitespace().next().unwrap_or(""))
    }

    /// Major server version (`16` from `16.4`), used to pick pg_dump.
    pub fn major(&self) -> u32 {
        self.version
            .split(|c: char| !c.is_ascii_digit())
            .next()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0)
    }

    pub fn client(&self) -> &Client {
        &self.client
    }

    async fn rows(&self, sql: &str) -> Result<Vec<Vec<Cell>>, String> {
        let messages = self.client.simple_query(sql).await.map_err(tidy)?;
        Ok(messages
            .into_iter()
            .filter_map(|message| match message {
                SimpleQueryMessage::Row(row) => {
                    Some((0..row.len()).map(|i| row.get(i).map(str::to_owned)).collect())
                }
                _ => None,
            })
            .collect())
    }

    async fn scalar(&self, sql: &str) -> Result<String, String> {
        Ok(self
            .rows(sql)
            .await?
            .into_iter()
            .next()
            .and_then(|row| row.into_iter().next().flatten())
            .unwrap_or_default())
    }

    fn lit(value: &str) -> String {
        format!("'{}'", value.replace('\'', "''"))
    }

    fn regclass(schema: &str, table: &str) -> String {
        let ident = |s: &str| format!("\"{}\"", s.replace('"', "\"\""));
        format!("{}::regclass", Self::lit(&format!("{}.{}", ident(schema), ident(table))))
    }

    pub async fn databases(&self) -> Result<Vec<String>, String> {
        Ok(self
            .rows("SELECT datname FROM pg_database WHERE NOT datistemplate AND datallowconn ORDER BY datname")
            .await?
            .into_iter()
            .filter_map(|row| row.into_iter().next().flatten())
            .collect())
    }

    pub async fn schemas(&self) -> Result<Vec<String>, String> {
        Ok(self
            .rows(
                "SELECT nspname FROM pg_namespace WHERE nspname NOT LIKE 'pg\\_%' ESCAPE '\\' \
                 AND nspname <> 'information_schema' ORDER BY nspname <> 'public', nspname",
            )
            .await?
            .into_iter()
            .filter_map(|row| row.into_iter().next().flatten())
            .collect())
    }

    pub async fn objects(&self, schema: &str) -> Result<Vec<Object>, String> {
        let s = Self::lit(schema);
        let sql = format!(
            "SELECT CASE c.relkind WHEN 'v' THEN 'view' WHEN 'm' THEN 'matview' WHEN 'S' THEN 'sequence' ELSE 'table' END, c.relname, ''
               FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
              WHERE n.nspname = {s} AND c.relkind IN ('r','p','f','v','m','S')
             UNION ALL
             SELECT CASE p.prokind WHEN 'p' THEN 'procedure' ELSE 'function' END, p.proname,
                    pg_get_function_identity_arguments(p.oid)
               FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace
              WHERE n.nspname = {s} AND p.prokind IN ('f','p')
             UNION ALL
             SELECT 'type', t.typname, ''
               FROM pg_type t JOIN pg_namespace n ON n.oid = t.typnamespace
              WHERE n.nspname = {s} AND (t.typtype IN ('e','d')
                 OR (t.typtype = 'c' AND (SELECT relkind FROM pg_class WHERE oid = t.typrelid) = 'c'))
             UNION ALL
             SELECT 'trigger', tg.tgname, c.relname
               FROM pg_trigger tg JOIN pg_class c ON c.oid = tg.tgrelid JOIN pg_namespace n ON n.oid = c.relnamespace
              WHERE n.nspname = {s} AND NOT tg.tgisinternal
             ORDER BY 1, 2"
        );
        Ok(self
            .rows(&sql)
            .await?
            .into_iter()
            .filter_map(|row| {
                let mut row = row.into_iter();
                let kind = match row.next()??.as_str() {
                    "table" => Kind::Table,
                    "view" => Kind::View,
                    "matview" => Kind::MatView,
                    "sequence" => Kind::Sequence,
                    "function" => Kind::Function,
                    "procedure" => Kind::Procedure,
                    "type" => Kind::Type,
                    _ => Kind::Trigger,
                };
                Some(Object {
                    kind,
                    name: row.next()??,
                    detail: row.next().flatten().unwrap_or_default(),
                })
            })
            .collect())
    }

    pub async fn structure(&self, schema: &str, table: &str) -> Result<Structure, String> {
        let rel = Self::regclass(schema, table);
        let columns = self
            .rows(&format!(
                "SELECT a.attname, format_type(a.atttypid, a.atttypmod), NOT a.attnotnull,
                        pg_get_expr(d.adbin, d.adrelid),
                        EXISTS (SELECT 1 FROM pg_index i WHERE i.indrelid = a.attrelid AND i.indisprimary AND a.attnum = ANY(i.indkey)),
                        COALESCE(col_description(a.attrelid, a.attnum), '')
                   FROM pg_attribute a LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum
                  WHERE a.attrelid = {rel} AND a.attnum > 0 AND NOT a.attisdropped
                  ORDER BY a.attnum"
            ))
            .await?
            .into_iter()
            .map(|row| {
                let get = |i: usize| row.get(i).cloned().flatten();
                ColumnInfo {
                    name: get(0).unwrap_or_default(),
                    data_type: get(1).unwrap_or_default(),
                    nullable: get(2).as_deref() == Some("t"),
                    default: get(3),
                    primary_key: get(4).as_deref() == Some("t"),
                    comment: get(5).unwrap_or_default(),
                }
            })
            .collect();
        let pairs = |rows: Vec<Vec<Cell>>| -> Vec<(String, String)> {
            rows.into_iter()
                .map(|row| {
                    let mut row = row.into_iter();
                    (row.next().flatten().unwrap_or_default(), row.next().flatten().unwrap_or_default())
                })
                .collect()
        };
        let indexes = pairs(
            self.rows(&format!(
                "SELECT c.relname, pg_get_indexdef(i.indexrelid) FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid
                  WHERE i.indrelid = {rel} ORDER BY i.indisprimary DESC, c.relname"
            ))
            .await?,
        );
        let constraints = pairs(
            self.rows(&format!(
                "SELECT conname, pg_get_constraintdef(oid, true) FROM pg_constraint WHERE conrelid = {rel}
                  ORDER BY CASE contype WHEN 'p' THEN 0 WHEN 'u' THEN 1 WHEN 'f' THEN 2 ELSE 3 END, conname"
            ))
            .await?,
        );
        let triggers = pairs(
            self.rows(&format!(
                "SELECT tgname, pg_get_triggerdef(oid, true) FROM pg_trigger WHERE tgrelid = {rel} AND NOT tgisinternal ORDER BY tgname"
            ))
            .await?,
        );
        Ok(Structure {
            columns,
            indexes,
            constraints,
            triggers,
        })
    }

    pub async fn ddl(&self, schema: &str, object: &Object) -> Result<String, String> {
        let ident = |s: &str| format!("\"{}\"", s.replace('"', "\"\""));
        let qualified = format!("{}.{}", ident(schema), ident(&object.name));
        let rel = Self::regclass(schema, &object.name);
        match object.kind {
            Kind::Table => {
                let structure = self.structure(schema, &object.name).await?;
                let mut lines: Vec<String> = structure
                    .columns
                    .iter()
                    .map(|column| {
                        let mut line = format!("    {} {}", ident(&column.name), column.data_type);
                        if let Some(default) = &column.default {
                            line.push_str(&format!(" DEFAULT {default}"));
                        }
                        if !column.nullable {
                            line.push_str(" NOT NULL");
                        }
                        line
                    })
                    .collect();
                for (name, definition) in &structure.constraints {
                    lines.push(format!("    CONSTRAINT {} {definition}", ident(name)));
                }
                let mut ddl = format!("CREATE TABLE {qualified} (\n{}\n);\n", lines.join(",\n"));
                let constraint_indexes: Vec<String> = self
                    .rows(&format!(
                        "SELECT c.relname FROM pg_constraint k JOIN pg_class c ON c.oid = k.conindid WHERE k.conrelid = {rel}"
                    ))
                    .await?
                    .into_iter()
                    .filter_map(|row| row.into_iter().next().flatten())
                    .collect();
                for (name, definition) in &structure.indexes {
                    if !constraint_indexes.contains(name) {
                        ddl.push_str(&format!("{definition};\n"));
                    }
                }
                for (_, definition) in &structure.triggers {
                    ddl.push_str(&format!("{definition};\n"));
                }
                let comment = self.scalar(&format!("SELECT COALESCE(obj_description({rel}, 'pg_class'), '')")).await?;
                if !comment.is_empty() {
                    ddl.push_str(&format!("COMMENT ON TABLE {qualified} IS {};\n", Self::lit(&comment)));
                }
                for column in &structure.columns {
                    if !column.comment.is_empty() {
                        ddl.push_str(&format!(
                            "COMMENT ON COLUMN {qualified}.{} IS {};\n",
                            ident(&column.name),
                            Self::lit(&column.comment)
                        ));
                    }
                }
                Ok(ddl)
            }
            Kind::View => Ok(format!(
                "CREATE OR REPLACE VIEW {qualified} AS\n{}",
                self.scalar(&format!("SELECT pg_get_viewdef({rel}, true)")).await?
            )),
            Kind::MatView => Ok(format!(
                "CREATE MATERIALIZED VIEW {qualified} AS\n{}\nWITH DATA;",
                self.scalar(&format!("SELECT pg_get_viewdef({rel}, true)")).await?.trim_end_matches(';')
            )),
            Kind::Function | Kind::Procedure => {
                let definition = self
                    .scalar(&format!(
                        "SELECT pg_get_functiondef(p.oid) FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace
                          WHERE n.nspname = {} AND p.proname = {} AND pg_get_function_identity_arguments(p.oid) = {} LIMIT 1",
                        Self::lit(schema),
                        Self::lit(&object.name),
                        Self::lit(&object.detail)
                    ))
                    .await?;
                Ok(format!("{};", definition.trim_end()))
            }
            Kind::Sequence => {
                let row = self
                    .rows(&format!(
                        "SELECT start_value, increment_by, min_value, max_value, cache_size, cycle, last_value
                           FROM pg_sequences WHERE schemaname = {} AND sequencename = {}",
                        Self::lit(schema),
                        Self::lit(&object.name)
                    ))
                    .await?
                    .into_iter()
                    .next()
                    .unwrap_or_default();
                let get = |i: usize| row.get(i).cloned().flatten().unwrap_or_default();
                Ok(format!(
                    "CREATE SEQUENCE {qualified}\n    START WITH {}\n    INCREMENT BY {}\n    MINVALUE {}\n    MAXVALUE {}\n    CACHE {}{};\n-- last_value: {}",
                    get(0),
                    get(1),
                    get(2),
                    get(3),
                    get(4),
                    if get(5) == "t" { "\n    CYCLE" } else { "" },
                    if get(6).is_empty() { "chưa dùng".to_owned() } else { get(6) }
                ))
            }
            Kind::Type => {
                let row = self
                    .rows(&format!(
                        "SELECT t.typtype, t.oid, format_type(t.typbasetype, t.typtypmod), t.typrelid
                           FROM pg_type t JOIN pg_namespace n ON n.oid = t.typnamespace
                          WHERE n.nspname = {} AND t.typname = {}",
                        Self::lit(schema),
                        Self::lit(&object.name)
                    ))
                    .await?
                    .into_iter()
                    .next()
                    .unwrap_or_default();
                let get = |i: usize| row.get(i).cloned().flatten().unwrap_or_default();
                match get(0).as_str() {
                    "e" => {
                        let labels = self
                            .rows(&format!(
                                "SELECT enumlabel FROM pg_enum WHERE enumtypid = {} ORDER BY enumsortorder",
                                get(1)
                            ))
                            .await?
                            .into_iter()
                            .filter_map(|r| r.into_iter().next().flatten())
                            .map(|label| Self::lit(&label))
                            .collect::<Vec<_>>()
                            .join(", ");
                        Ok(format!("CREATE TYPE {qualified} AS ENUM ({labels});"))
                    }
                    "d" => Ok(format!("CREATE DOMAIN {qualified} AS {};", get(2))),
                    _ => {
                        let attributes = self
                            .rows(&format!(
                                "SELECT attname, format_type(atttypid, atttypmod) FROM pg_attribute
                                  WHERE attrelid = {} AND attnum > 0 AND NOT attisdropped ORDER BY attnum",
                                get(3)
                            ))
                            .await?
                            .into_iter()
                            .map(|r| {
                                format!(
                                    "    {} {}",
                                    ident(&r.first().cloned().flatten().unwrap_or_default()),
                                    r.get(1).cloned().flatten().unwrap_or_default()
                                )
                            })
                            .collect::<Vec<_>>()
                            .join(",\n");
                        Ok(format!("CREATE TYPE {qualified} AS (\n{attributes}\n);"))
                    }
                }
            }
            Kind::Trigger => Ok(format!(
                "{};",
                self.scalar(&format!(
                    "SELECT pg_get_triggerdef(tg.oid, true) FROM pg_trigger tg
                      WHERE tg.tgname = {} AND tg.tgrelid = {} LIMIT 1",
                    Self::lit(&object.name),
                    Self::regclass(schema, &object.detail)
                ))
                .await?
            )),
        }
    }

    /// Column names and types of a single statement, without running it.
    async fn describe(&self, statement: &str) -> Vec<Column> {
        match self.client.prepare(statement).await {
            Ok(prepared) => prepared
                .columns()
                .iter()
                .map(|column| Column {
                    name: column.name().to_owned(),
                    type_name: column.type_().name().to_owned(),
                    numeric: numeric(column.type_().name()),
                })
                .collect(),
            Err(_) => Vec::new(),
        }
    }

    fn collect(messages: Vec<SimpleQueryMessage>, limit: usize, typed: &[Column]) -> Vec<ResultSet> {
        let mut sets = Vec::new();
        let mut current: Option<ResultSet> = None;
        for message in messages {
            match message {
                SimpleQueryMessage::RowDescription(columns) => {
                    let columns = columns
                        .iter()
                        .enumerate()
                        .map(|(i, column)| {
                            let typed = typed.get(i).filter(|t| t.name == column.name());
                            Column {
                                name: column.name().to_owned(),
                                type_name: typed.map(|t| t.type_name.clone()).unwrap_or_default(),
                                numeric: typed.is_some_and(|t| t.numeric),
                            }
                        })
                        .collect();
                    current = Some(ResultSet {
                        columns,
                        ..ResultSet::default()
                    });
                }
                SimpleQueryMessage::Row(row) => {
                    let set = current.get_or_insert_with(|| ResultSet {
                        columns: row
                            .columns()
                            .iter()
                            .map(|c| Column {
                                name: c.name().to_owned(),
                                type_name: String::new(),
                                numeric: false,
                            })
                            .collect(),
                        ..ResultSet::default()
                    });
                    if set.rows.len() < limit {
                        set.rows.push((0..row.len()).map(|i| row.get(i).map(str::to_owned)).collect());
                    } else {
                        set.more = true;
                    }
                }
                SimpleQueryMessage::CommandComplete(count) => {
                    let mut set = current.take().unwrap_or_default();
                    if set.columns.is_empty() {
                        set.affected = Some(count);
                    }
                    set.command = if set.columns.is_empty() {
                        format!("{count} dòng bị ảnh hưởng")
                    } else {
                        format!("{count} dòng")
                    };
                    sets.push(set);
                }
                _ => {}
            }
        }
        if let Some(set) = current {
            sets.push(set);
        }
        sets
    }

    fn take_notices(&self) -> Vec<String> {
        self.notices.lock().map(|mut list| std::mem::take(&mut *list)).unwrap_or_default()
    }

    fn track_transaction(&self, statement: &str) {
        let keyword = split::keyword(statement);
        let upper = statement.trim().to_uppercase();
        match keyword.as_str() {
            "BEGIN" | "START" => self.in_tx.store(true, Ordering::Relaxed),
            "COMMIT" | "END" | "ABORT" => self.in_tx.store(false, Ordering::Relaxed),
            "ROLLBACK" if !upper.contains(" TO ") => self.in_tx.store(false, Ordering::Relaxed),
            _ => {}
        }
    }

    pub async fn run(&self, sql: &str, limit: usize) -> Result<Outcome, String> {
        let _turn = self.turn.lock().await;
        self.close_cursor().await;
        self.take_notices();
        let statements = split::split(sql, super::Family::Postgres);
        let last_rows = statements.iter().rposition(|s| split::returns_rows(&s.text));
        let mut outcome = Outcome::default();
        for (index, statement) in statements.iter().enumerate() {
            let text = statement.text.trim_end_matches(';');
            if Some(index) == last_rows && split::keyword(text) != "EXPLAIN" && split::keyword(text) != "SHOW" {
                match self.paged(text, limit).await {
                    Ok(set) => {
                        outcome.sets.push(set);
                        continue;
                    }
                    Err(error) => {
                        outcome.notices.extend(self.take_notices());
                        return Err(Self::with_position(error, statements.len() > 1, index));
                    }
                }
            }
            let typed = if split::returns_rows(text) { self.describe(text).await } else { Vec::new() };
            match self.client.simple_query(text).await {
                Ok(messages) => {
                    self.track_transaction(text);
                    outcome.sets.extend(Self::collect(messages, limit, &typed));
                }
                Err(error) => {
                    let message = Self::error_text(&error);
                    return Err(Self::with_position(message, statements.len() > 1, index));
                }
            }
        }
        outcome.notices = self.take_notices();
        Ok(outcome)
    }

    fn with_position(message: String, many: bool, index: usize) -> String {
        if many {
            format!("Câu lệnh {}: {message}", index + 1)
        } else {
            message
        }
    }

    fn error_text(error: &tokio_postgres::Error) -> String {
        match error.as_db_error() {
            Some(db) => {
                let mut text = format!("{}: {}", db.severity(), db.message());
                if let Some(detail) = db.detail() {
                    text.push_str(&format!("\nChi tiết: {detail}"));
                }
                if let Some(hint) = db.hint() {
                    text.push_str(&format!("\nGợi ý: {hint}"));
                }
                if let Some(tokio_postgres::error::ErrorPosition::Original(position)) = db.position() {
                    text.push_str(&format!("\nVị trí: ký tự {position}"));
                }
                text
            }
            None => tidy(error),
        }
    }

    /// SELECT through a cursor; falls back to a plain run for statements a
    /// cursor cannot wrap (EXPLAIN, data-modifying WITH …).
    async fn paged(&self, statement: &str, limit: usize) -> Result<ResultSet, String> {
        let columns = self.describe(statement).await;
        let own = !self.in_tx.load(Ordering::Relaxed);
        let open = if own { "BEGIN" } else { "SAVEPOINT mapai_cursor" };
        self.client.batch_execute(open).await.map_err(|e| Self::error_text(&e))?;
        let declare = format!("DECLARE {CURSOR} NO SCROLL CURSOR FOR {statement}");
        if let Err(error) = self.client.batch_execute(&declare).await {
            let undo = if own { "ROLLBACK" } else { "ROLLBACK TO SAVEPOINT mapai_cursor; RELEASE SAVEPOINT mapai_cursor" };
            let _ = self.client.batch_execute(undo).await;
            // Not a cursor-able statement: syntax errors surface from the plain run.
            let _ = error;
            let messages = self.client.simple_query(statement).await.map_err(|e| Self::error_text(&e))?;
            return Ok(Self::collect(messages, limit, &columns).pop().unwrap_or_default());
        }
        *self.cursor.lock().unwrap() = Some(own);
        *self.cursor_columns.lock().unwrap() = columns.clone();
        let page = self.fetch(limit).await;
        match page {
            Ok(mut set) => {
                if set.columns.is_empty() {
                    set.columns = columns;
                }
                if !set.more {
                    self.close_cursor().await;
                }
                Ok(set)
            }
            Err(error) => {
                self.close_cursor().await;
                Err(error)
            }
        }
    }

    async fn fetch(&self, limit: usize) -> Result<ResultSet, String> {
        let typed = self.cursor_columns.lock().unwrap().clone();
        // "Everything" (data pages already carry their own LIMIT).
        let count = if limit >= 1_000_000_000 { "ALL".to_owned() } else { limit.to_string() };
        let messages = self
            .client
            .simple_query(&format!("FETCH FORWARD {count} FROM {CURSOR}"))
            .await
            .map_err(|e| Self::error_text(&e))?;
        let mut set = Self::collect(messages, usize::MAX, &typed).pop().unwrap_or_default();
        if set.columns.is_empty() {
            set.columns = typed;
        }
        set.more = limit < 1_000_000_000 && set.rows.len() == limit;
        set.command = format!("{} dòng", set.rows.len());
        Ok(set)
    }

    pub async fn more(&self, limit: usize) -> Result<Option<ResultSet>, String> {
        let _turn = self.turn.lock().await;
        if self.cursor.lock().unwrap().is_none() {
            return Ok(None);
        }
        let set = self.fetch(limit).await?;
        if !set.more {
            self.close_cursor().await;
        }
        Ok(Some(set))
    }

    pub async fn finish(&self) {
        let _turn = self.turn.lock().await;
        self.close_cursor().await;
    }

    async fn close_cursor(&self) {
        let open = self.cursor.lock().unwrap().take();
        if let Some(own) = open {
            let close = if own {
                format!("CLOSE {CURSOR}; COMMIT")
            } else {
                format!("CLOSE {CURSOR}; RELEASE SAVEPOINT mapai_cursor")
            };
            if self.client.batch_execute(&close).await.is_err() && own {
                let _ = self.client.batch_execute("ROLLBACK").await;
            }
        }
    }

    pub fn canceller(&self) -> Cancel {
        Cancel {
            token: self.client.cancel_token(),
            ssl: self.ssl,
        }
    }

    pub async fn activity(&self) -> Result<ResultSet, String> {
        let sql = "SELECT pid, usename AS \"user\", datname AS database, state,
                          COALESCE(wait_event_type || ': ' || wait_event, '') AS wait,
                          date_trunc('second', now() - query_start)::text AS duration,
                          COALESCE(client_addr::text, 'local') AS client, left(query, 400) AS query
                     FROM pg_stat_activity WHERE pid <> pg_backend_pid() AND backend_type = 'client backend'
                    ORDER BY state = 'active' DESC, query_start NULLS LAST";
        let typed = self.describe(sql).await;
        let messages = self.client.simple_query(sql).await.map_err(|e| Self::error_text(&e))?;
        Ok(Self::collect(messages, 10_000, &typed).pop().unwrap_or_default())
    }

    pub async fn terminate(&self, pid: &str) -> Result<(), String> {
        let pid: i64 = pid.trim().parse().map_err(|_| "pid không hợp lệ".to_owned())?;
        self.client
            .batch_execute(&format!("SELECT pg_terminate_backend({pid})"))
            .await
            .map_err(|e| Self::error_text(&e))
    }

    pub async fn stream(
        &self,
        sql: &str,
        sink: &mut (dyn FnMut(&[Column], Vec<Vec<Cell>>) -> Result<(), String> + Send),
    ) -> Result<u64, String> {
        let _turn = self.turn.lock().await;
        let statement = sql.trim().trim_end_matches(';');
        let columns = self.describe(statement).await;
        self.client.batch_execute("BEGIN").await.map_err(|e| Self::error_text(&e))?;
        let result = async {
            self.client
                .batch_execute(&format!("DECLARE mapai_export NO SCROLL CURSOR FOR {statement}"))
                .await
                .map_err(|e| Self::error_text(&e))?;
            let mut total = 0u64;
            loop {
                let messages = self
                    .client
                    .simple_query("FETCH FORWARD 5000 FROM mapai_export")
                    .await
                    .map_err(|e| Self::error_text(&e))?;
                let set = Self::collect(messages, usize::MAX, &columns).pop().unwrap_or_default();
                let count = set.rows.len();
                let header = if set.columns.is_empty() { columns.clone() } else { set.columns };
                if count > 0 || total == 0 {
                    sink(&header, set.rows)?;
                }
                total += count as u64;
                if count < 5000 {
                    break;
                }
            }
            Ok::<u64, String>(total)
        }
        .await;
        let _ = self.client.batch_execute(if result.is_ok() { "COMMIT" } else { "ROLLBACK" }).await;
        result
    }
}
