//! MySQL and wire-compatible servers (MariaDB, TiDB, OceanBase, Doris,
//! StarRocks …) over mysql_async.
//!
//! Everything runs on the text protocol, whose values arrive as text, so the
//! only decoding needed is telling binary strings (shown as `0x…`) and BIT
//! columns apart from ordinary text. Two-level: databases, no schemas; the
//! `schema` argument of the metadata calls is the database name (empty = the
//! connected one).

use super::{split, tidy, Cell, Column, ColumnInfo, Endpoint, Family, Kind, Object, Outcome, ResultSet, SslMode, Structure};
use mysql_async::consts::{ColumnFlags, ColumnType};
use mysql_async::prelude::Queryable;
use mysql_async::{Conn, Opts, OptsBuilder, SslOpts, Value};
use tokio::sync::Mutex;

/// Rows per sink call when streaming an export.
const STREAM_BATCH: usize = 5000;

/// Charset id of binary strings (and of numbers / dates on the text protocol).
const BINARY_CHARSET: u16 = 63;

pub struct My {
    conn: Mutex<Conn>,
    /// Options the connection was opened with (re-used by [`Cancel`]).
    opts: Opts,
    /// Server thread id, the target of `KILL QUERY`.
    id: u32,
    version: String,
}

/// Cancels the running statement by sending `KILL QUERY <id>` over a fresh
/// connection opened with the same options.
#[derive(Clone)]
pub struct Cancel {
    opts: Opts,
    id: u32,
}

impl Cancel {
    pub async fn cancel(&self) -> Result<(), String> {
        let mut conn = Conn::new(self.opts.clone()).await.map_err(|e| error_text(&e))?;
        let result = conn.query_drop(format!("KILL QUERY {}", self.id)).await.map_err(|e| error_text(&e));
        let _ = conn.disconnect().await;
        result
    }
}

/// How a column's raw text is turned into display text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shape {
    Text,
    /// Binary string: text when it is clean UTF-8, `0x…` otherwise.
    Binary,
    /// BIT(n): big-endian bytes shown as a number.
    Bit,
}

fn shape(column: &mysql_async::Column) -> Shape {
    match column.column_type() {
        ColumnType::MYSQL_TYPE_BIT => Shape::Bit,
        ColumnType::MYSQL_TYPE_GEOMETRY => Shape::Binary,
        ColumnType::MYSQL_TYPE_TINY_BLOB
        | ColumnType::MYSQL_TYPE_MEDIUM_BLOB
        | ColumnType::MYSQL_TYPE_LONG_BLOB
        | ColumnType::MYSQL_TYPE_BLOB
        | ColumnType::MYSQL_TYPE_VAR_STRING
        | ColumnType::MYSQL_TYPE_VARCHAR
        | ColumnType::MYSQL_TYPE_STRING
            if column.character_set() == BINARY_CHARSET =>
        {
            Shape::Binary
        }
        _ => Shape::Text,
    }
}

/// Lower-case SQL type name for a result column.
fn type_name(column: &mysql_async::Column) -> String {
    let flags = column.flags();
    let binary = column.character_set() == BINARY_CHARSET;
    let name = match column.column_type() {
        ColumnType::MYSQL_TYPE_TINY => "tinyint",
        ColumnType::MYSQL_TYPE_SHORT => "smallint",
        ColumnType::MYSQL_TYPE_INT24 => "mediumint",
        ColumnType::MYSQL_TYPE_LONG => "int",
        ColumnType::MYSQL_TYPE_LONGLONG => "bigint",
        ColumnType::MYSQL_TYPE_FLOAT => "float",
        ColumnType::MYSQL_TYPE_DOUBLE => "double",
        ColumnType::MYSQL_TYPE_DECIMAL | ColumnType::MYSQL_TYPE_NEWDECIMAL => "decimal",
        ColumnType::MYSQL_TYPE_DATE | ColumnType::MYSQL_TYPE_NEWDATE => "date",
        ColumnType::MYSQL_TYPE_TIME | ColumnType::MYSQL_TYPE_TIME2 => "time",
        ColumnType::MYSQL_TYPE_DATETIME | ColumnType::MYSQL_TYPE_DATETIME2 => "datetime",
        ColumnType::MYSQL_TYPE_TIMESTAMP | ColumnType::MYSQL_TYPE_TIMESTAMP2 => "timestamp",
        ColumnType::MYSQL_TYPE_YEAR => "year",
        ColumnType::MYSQL_TYPE_BIT => "bit",
        ColumnType::MYSQL_TYPE_JSON => "json",
        ColumnType::MYSQL_TYPE_GEOMETRY => "geometry",
        ColumnType::MYSQL_TYPE_VECTOR => "vector",
        ColumnType::MYSQL_TYPE_NULL => "null",
        ColumnType::MYSQL_TYPE_ENUM => "enum",
        ColumnType::MYSQL_TYPE_SET => "set",
        _ if flags.contains(ColumnFlags::ENUM_FLAG) => "enum",
        _ if flags.contains(ColumnFlags::SET_FLAG) => "set",
        ColumnType::MYSQL_TYPE_STRING => {
            if binary {
                "binary"
            } else {
                "char"
            }
        }
        ColumnType::MYSQL_TYPE_VAR_STRING | ColumnType::MYSQL_TYPE_VARCHAR => {
            if binary {
                "varbinary"
            } else {
                "varchar"
            }
        }
        ColumnType::MYSQL_TYPE_TINY_BLOB
        | ColumnType::MYSQL_TYPE_MEDIUM_BLOB
        | ColumnType::MYSQL_TYPE_LONG_BLOB
        | ColumnType::MYSQL_TYPE_BLOB => {
            if binary {
                "blob"
            } else {
                "text"
            }
        }
        _ => "unknown",
    };
    if flags.contains(ColumnFlags::UNSIGNED_FLAG) && column.column_type().is_numeric_type() {
        format!("{name} unsigned")
    } else {
        name.to_owned()
    }
}

fn header(columns: &[mysql_async::Column]) -> Vec<Column> {
    columns
        .iter()
        .map(|column| Column {
            name: column.name_str().into_owned(),
            type_name: type_name(column),
            numeric: column.column_type().is_numeric_type(),
        })
        .collect()
}

/// `0x0A1B…` for bytes that are not text.
fn hex(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(2 + bytes.len() * 2);
    text.push_str("0x");
    for byte in bytes {
        text.push_str(&format!("{byte:02X}"));
    }
    text
}

/// Valid UTF-8 without control characters (tabs and newlines allowed).
fn readable(bytes: &[u8]) -> Option<&str> {
    std::str::from_utf8(bytes)
        .ok()
        .filter(|text| !text.chars().any(|c| c.is_control() && !matches!(c, '\t' | '\n' | '\r')))
}

/// Display text of a raw column value.
fn bytes_text(bytes: &[u8], shape: Shape) -> String {
    match shape {
        Shape::Text => String::from_utf8_lossy(bytes).into_owned(),
        Shape::Binary => match readable(bytes) {
            Some(text) => text.to_owned(),
            None => hex(bytes),
        },
        Shape::Bit if bytes.len() <= 16 => bytes.iter().fold(0u128, |n, b| n << 8 | *b as u128).to_string(),
        Shape::Bit => hex(bytes),
    }
}

/// `2024-01-31 12:00:00[.123456]`; the time part is left out for a bare date.
fn datetime_text(year: u16, month: u8, day: u8, hour: u8, minute: u8, second: u8, micros: u32) -> String {
    let mut text = format!("{year:04}-{month:02}-{day:02}");
    if hour != 0 || minute != 0 || second != 0 || micros != 0 {
        text.push_str(&format!(" {hour:02}:{minute:02}:{second:02}"));
        if micros != 0 {
            text.push_str(&format!(".{micros:06}"));
        }
    }
    text
}

/// `-838:59:59[.000001]` style TIME text.
fn time_text(negative: bool, days: u32, hour: u8, minute: u8, second: u8, micros: u32) -> String {
    let hours = days as u64 * 24 + hour as u64;
    let mut text = format!("{}{hours:02}:{minute:02}:{second:02}", if negative { "-" } else { "" });
    if micros != 0 {
        text.push_str(&format!(".{micros:06}"));
    }
    text
}

fn cell(value: &Value, shape: Shape) -> Cell {
    Some(match value {
        Value::NULL => return None,
        Value::Bytes(bytes) => bytes_text(bytes, shape),
        Value::Int(n) => n.to_string(),
        Value::UInt(n) => n.to_string(),
        Value::Float(n) => n.to_string(),
        Value::Double(n) => n.to_string(),
        Value::Date(y, mo, d, h, mi, s, us) => datetime_text(*y, *mo, *d, *h, *mi, *s, *us),
        Value::Time(neg, d, h, mi, s, us) => time_text(*neg, *d, *h, *mi, *s, *us),
    })
}

fn row_cells(row: &mysql_async::Row, shapes: &[Shape]) -> Vec<Cell> {
    (0..row.len())
        .map(|i| row.as_ref(i).and_then(|value| cell(value, shapes.get(i).copied().unwrap_or(Shape::Text))))
        .collect()
}

/// Message for a failed statement, in the style of the mysql client.
fn error_text(error: &mysql_async::Error) -> String {
    match error {
        mysql_async::Error::Server(e) => format!("ERROR {} ({}): {}", e.code, e.state, e.message),
        other => tidy(other),
    }
}

/// Explains common connection failures in plain words.
fn connect_error(error: &mysql_async::Error, endpoint: &Endpoint) -> String {
    if let mysql_async::Error::Server(e) = error {
        return match e.code {
            1045 => "Sai user hoặc mật khẩu.".into(),
            1044 => format!("User “{}” không có quyền vào database “{}”.", endpoint.user, endpoint.database),
            1049 => format!("Database “{}” không tồn tại.", endpoint.database),
            1130 => format!("Máy chủ không cho phép kết nối từ máy này: {}", e.message),
            _ => e.message.clone(),
        };
    }
    let text = tidy(error);
    if text.contains("Connection refused") || text.contains("connection refused") {
        format!("{}:{} từ chối kết nối. MySQL có đang chạy không?", endpoint.host, endpoint.port)
    } else if matches!(error, mysql_async::Error::Driver(mysql_async::DriverError::NoClientSslFlagFromServer)) {
        "Máy chủ không hỗ trợ SSL. Đổi SSL sang “Tắt” hoặc “Ưu tiên”.".into()
    } else {
        text
    }
}

/// `MySQL 8.0.36`, `MariaDB 11.2.2`, `TiDB v7.5.0` … from `VERSION()` and
/// `@@version_comment`.
fn product(version: &str, comment: &str) -> String {
    let base = version.split('-').next().unwrap_or(version).trim();
    // First token of `text` that carries a version number (`doris-2.0.3` → `2.0.3`).
    let number = |text: &str| -> Option<String> {
        text.split_whitespace()
            .map(|token| token.trim_start_matches(|c: char| c.is_ascii_alphabetic() || c == '-'))
            .find(|token| token.starts_with(|c: char| c.is_ascii_digit()) && token.contains('.'))
            .map(|token| token.split(|c: char| c == '-' || c == ' ').next().unwrap_or(token).to_owned())
    };
    if version.contains("MariaDB") {
        format!("MariaDB {base}")
    } else if let Some(tidb) = version.split("TiDB-").nth(1) {
        format!("TiDB {}", tidb.split(|c: char| c.is_whitespace()).next().unwrap_or(tidb))
    } else if version.contains("TiDB") {
        format!("TiDB {base}")
    } else {
        for name in ["OceanBase", "StarRocks", "Doris"] {
            if comment.contains(name) || version.contains(name) {
                return match number(comment) {
                    Some(n) => format!("{name} {n}"),
                    None => name.to_owned(),
                };
            }
        }
        format!("MySQL {base}")
    }
}

/// Runs `sql` and reads every result set, keeping at most `limit` rows of each.
async fn collect(conn: &mut Conn, sql: &str, limit: usize) -> Result<Vec<ResultSet>, mysql_async::Error> {
    let mut result = conn.query_iter(sql).await?;
    let mut sets = Vec::new();
    // Each pending set (rows or an OK packet) shows up as a column list.
    while let Some(columns) = result.columns() {
        let affected = result.affected_rows();
        let shapes: Vec<Shape> = columns.iter().map(shape).collect();
        let mut set = ResultSet {
            columns: header(&columns),
            ..ResultSet::default()
        };
        let mut count = 0u64;
        // Reading past the last row also moves on to the next set.
        while let Some(row) = result.next().await? {
            count += 1;
            if set.rows.len() < limit {
                set.rows.push(row_cells(&row, &shapes));
            } else {
                set.more = true;
            }
        }
        if columns.is_empty() {
            // The OK packet closing a CALL adds nothing after its row sets.
            if affected == 0 && !sets.is_empty() {
                continue;
            }
            set.affected = Some(affected);
            set.command = format!("{affected} dòng bị ảnh hưởng");
        } else {
            set.command = format!("{count} dòng");
        }
        sets.push(set);
    }
    // Surfaces an error held by a later result set and leaves the connection clean.
    result.drop_result().await?;
    Ok(sets)
}

impl My {
    fn options(endpoint: &Endpoint, ssl: Option<SslOpts>) -> Opts {
        let mut builder = OptsBuilder::default()
            .ip_or_hostname(endpoint.host.clone())
            .tcp_port(endpoint.port)
            .user(Some(endpoint.user.clone()))
            .pass((!endpoint.password.is_empty()).then(|| endpoint.password.to_string()))
            .db_name((!endpoint.database.is_empty()).then(|| endpoint.database.clone()))
            .prefer_socket(false)
            .tcp_nodelay(true)
            .ssl_opts(ssl);
        if !endpoint.application_name.is_empty() {
            builder = builder.connect_attribute("program_name", endpoint.application_name.clone());
        }
        Opts::from(builder)
    }

    pub async fn connect(endpoint: &Endpoint) -> Result<Self, String> {
        let ssl = match endpoint.ssl {
            SslMode::Disable => None,
            SslMode::Prefer | SslMode::Require => Some(
                SslOpts::default()
                    .with_danger_accept_invalid_certs(true)
                    .with_danger_skip_domain_validation(true),
            ),
            SslMode::VerifyFull => Some(SslOpts::default()),
        };
        if ssl.is_some() {
            // Only ring is compiled in; make it the process default for rustls.
            let _ = rustls::crypto::ring::default_provider().install_default();
        }
        let mut opts = Self::options(endpoint, ssl);
        let conn = match Conn::new(opts.clone()).await {
            Ok(conn) => conn,
            // "Prefer": fall back to plain TCP when the server has no TLS.
            Err(mysql_async::Error::Driver(mysql_async::DriverError::NoClientSslFlagFromServer))
                if endpoint.ssl == SslMode::Prefer =>
            {
                opts = Self::options(endpoint, None);
                Conn::new(opts.clone()).await.map_err(|e| connect_error(&e, endpoint))?
            }
            Err(error) => return Err(connect_error(&error, endpoint)),
        };
        let mut my = Self {
            id: conn.id(),
            conn: Mutex::new(conn),
            opts,
            version: String::new(),
        };
        {
            let mut conn = my.conn.lock().await;
            if endpoint.read_only {
                conn.query_drop("SET SESSION TRANSACTION READ ONLY").await.map_err(|e| error_text(&e))?;
            }
            for statement in split::split(&endpoint.init_sql, Family::MySql) {
                collect(&mut conn, &statement.text, 0).await.map_err(|e| error_text(&e))?;
            }
        }
        let version = my.scalar("SELECT VERSION()").await.unwrap_or_default();
        let comment = my.scalar("SELECT @@version_comment").await.unwrap_or_default();
        my.version = product(&version, &comment);
        Ok(my)
    }

    pub fn version(&self) -> String {
        self.version.clone()
    }

    async fn rows(&self, sql: &str) -> Result<Vec<Vec<Cell>>, String> {
        let mut conn = self.conn.lock().await;
        let sets = collect(&mut conn, sql, usize::MAX).await.map_err(|e| error_text(&e))?;
        Ok(sets.into_iter().find(|set| !set.columns.is_empty()).map(|set| set.rows).unwrap_or_default())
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

    fn ident(name: &str) -> String {
        Family::MySql.quote_ident(name)
    }

    fn lit(value: &str) -> String {
        Family::MySql.quote_literal(value)
    }

    /// SQL expression for the database `schema` names (empty = connected one).
    fn db(schema: &str) -> String {
        if schema.is_empty() {
            "DATABASE()".to_owned()
        } else {
            Self::lit(schema)
        }
    }

    fn qualified(schema: &str, name: &str) -> String {
        if schema.is_empty() {
            Self::ident(name)
        } else {
            format!("{}.{}", Self::ident(schema), Self::ident(name))
        }
    }

    pub async fn databases(&self) -> Result<Vec<String>, String> {
        Ok(self
            .rows("SHOW DATABASES")
            .await?
            .into_iter()
            .filter_map(|row| row.into_iter().next().flatten())
            .filter(|name| {
                !matches!(
                    name.to_lowercase().as_str(),
                    "information_schema" | "performance_schema" | "mysql" | "sys"
                )
            })
            .collect())
    }

    pub async fn schemas(&self) -> Result<Vec<String>, String> {
        Ok(Vec::new())
    }

    pub async fn objects(&self, schema: &str) -> Result<Vec<Object>, String> {
        let db = Self::db(schema);
        let mut objects: Vec<Object> = self
            .rows(&format!(
                "SELECT TABLE_TYPE, TABLE_NAME FROM information_schema.TABLES WHERE TABLE_SCHEMA = {db}"
            ))
            .await?
            .into_iter()
            .filter_map(|row| {
                let mut row = row.into_iter();
                let kind = match row.next().flatten().unwrap_or_default().as_str() {
                    "VIEW" | "SYSTEM VIEW" => Kind::View,
                    "SEQUENCE" => Kind::Sequence,
                    _ => Kind::Table,
                };
                Some(Object {
                    kind,
                    name: row.next()??,
                    detail: String::new(),
                })
            })
            .collect();
        // Routines and triggers are missing on some compatible engines
        // (Doris, StarRocks): treat a failing query as "none".
        let routines = self
            .rows(&format!(
                "SELECT r.ROUTINE_TYPE, r.ROUTINE_NAME,
                        (SELECT GROUP_CONCAT(CONCAT_WS(' ', IF(p.PARAMETER_MODE = 'IN', NULL, p.PARAMETER_MODE),
                                                       p.PARAMETER_NAME, p.DTD_IDENTIFIER)
                                             ORDER BY p.ORDINAL_POSITION SEPARATOR ', ')
                           FROM information_schema.PARAMETERS p
                          WHERE p.SPECIFIC_SCHEMA = r.ROUTINE_SCHEMA AND p.SPECIFIC_NAME = r.ROUTINE_NAME
                            AND p.ORDINAL_POSITION > 0)
                   FROM information_schema.ROUTINES r WHERE r.ROUTINE_SCHEMA = {db}"
            ))
            .await
            .unwrap_or_default();
        objects.extend(routines.into_iter().filter_map(|row| {
            let mut row = row.into_iter();
            let kind = if row.next().flatten()?.eq_ignore_ascii_case("PROCEDURE") {
                Kind::Procedure
            } else {
                Kind::Function
            };
            Some(Object {
                kind,
                name: row.next()??,
                detail: row.next().flatten().unwrap_or_default(),
            })
        }));
        let triggers = self
            .rows(&format!(
                "SELECT TRIGGER_NAME, EVENT_OBJECT_TABLE FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = {db}"
            ))
            .await
            .unwrap_or_default();
        objects.extend(triggers.into_iter().filter_map(|row| {
            let mut row = row.into_iter();
            Some(Object {
                kind: Kind::Trigger,
                name: row.next()??,
                detail: row.next().flatten().unwrap_or_default(),
            })
        }));
        objects.sort_by(|a, b| a.kind.cmp(&b.kind).then_with(|| a.name.cmp(&b.name)));
        Ok(objects)
    }

    pub async fn structure(&self, schema: &str, table: &str) -> Result<Structure, String> {
        let db = Self::db(schema);
        let t = Self::lit(table);
        let columns = self
            .rows(&format!(
                "SELECT COLUMN_NAME, COLUMN_TYPE, IS_NULLABLE, COLUMN_DEFAULT, COLUMN_KEY, COLUMN_COMMENT, EXTRA
                   FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = {db} AND TABLE_NAME = {t}
                  ORDER BY ORDINAL_POSITION"
            ))
            .await?
            .into_iter()
            .map(|row| {
                let get = |i: usize| row.get(i).cloned().flatten();
                let extra = get(6).unwrap_or_default();
                let mut data_type = get(1).unwrap_or_default();
                if extra.to_lowercase().contains("auto_increment") {
                    data_type.push_str(" AUTO_INCREMENT");
                }
                ColumnInfo {
                    name: get(0).unwrap_or_default(),
                    data_type,
                    nullable: get(2).as_deref() == Some("YES"),
                    default: get(3),
                    primary_key: get(4).as_deref() == Some("PRI"),
                    comment: get(5).unwrap_or_default(),
                }
            })
            .collect();

        // Indexes: one row per column, grouped here in index order.
        let mut indexes: Vec<(String, String)> = Vec::new();
        let mut current: Option<(String, bool, String, Vec<String>)> = None;
        let flush = |current: Option<(String, bool, String, Vec<String>)>, indexes: &mut Vec<(String, String)>| {
            if let Some((name, unique, kind, cols)) = current {
                let cols = cols.join(", ");
                let definition = if name == "PRIMARY" {
                    format!("PRIMARY KEY ({cols})")
                } else {
                    let prefix = match kind.as_str() {
                        "FULLTEXT" => "FULLTEXT ",
                        "SPATIAL" => "SPATIAL ",
                        _ if unique => "UNIQUE ",
                        _ => "",
                    };
                    format!(
                        "CREATE {prefix}INDEX {} ON {} ({cols})",
                        Self::ident(&name),
                        Self::qualified(schema, table)
                    )
                };
                indexes.push((name, definition));
            }
        };
        let index_rows = self
            .rows(&format!(
                "SELECT INDEX_NAME, NON_UNIQUE, INDEX_TYPE, COLUMN_NAME, SUB_PART
                   FROM information_schema.STATISTICS WHERE TABLE_SCHEMA = {db} AND TABLE_NAME = {t}
                  ORDER BY INDEX_NAME <> 'PRIMARY', INDEX_NAME, SEQ_IN_INDEX"
            ))
            .await?;
        for row in index_rows {
            let get = |i: usize| row.get(i).cloned().flatten().unwrap_or_default();
            let name = get(0);
            if current.as_ref().is_none_or(|c| c.0 != name) {
                flush(current.take(), &mut indexes);
                current = Some((name, get(1) == "0", get(2).to_uppercase(), Vec::new()));
            }
            let column = get(3);
            let mut entry = if column.is_empty() { "(expression)".to_owned() } else { Self::ident(&column) };
            if !get(4).is_empty() {
                entry.push_str(&format!("({})", get(4)));
            }
            if let Some(c) = current.as_mut() {
                c.3.push(entry);
            }
        }
        flush(current.take(), &mut indexes);

        // Foreign keys, grouped by constraint.
        let mut constraints: Vec<(String, String)> = Vec::new();
        let fk_rows = self
            .rows(&format!(
                "SELECT k.CONSTRAINT_NAME, k.COLUMN_NAME, k.REFERENCED_TABLE_SCHEMA, k.REFERENCED_TABLE_NAME,
                        k.REFERENCED_COLUMN_NAME, r.UPDATE_RULE, r.DELETE_RULE
                   FROM information_schema.KEY_COLUMN_USAGE k
                   JOIN information_schema.REFERENTIAL_CONSTRAINTS r
                     ON r.CONSTRAINT_SCHEMA = k.CONSTRAINT_SCHEMA AND r.CONSTRAINT_NAME = k.CONSTRAINT_NAME
                    AND r.TABLE_NAME = k.TABLE_NAME
                  WHERE k.TABLE_SCHEMA = {db} AND k.TABLE_NAME = {t} AND k.REFERENCED_TABLE_NAME IS NOT NULL
                  ORDER BY k.CONSTRAINT_NAME, k.ORDINAL_POSITION"
            ))
            .await
            .unwrap_or_default();
        let mut fks: Vec<(String, Vec<String>, String, Vec<String>, String, String)> = Vec::new();
        for row in fk_rows {
            let get = |i: usize| row.get(i).cloned().flatten().unwrap_or_default();
            if fks.last().is_none_or(|fk| fk.0 != get(0)) {
                let target_schema = get(2);
                let target = if target_schema == schema || schema.is_empty() && target_schema.is_empty() {
                    Self::ident(&get(3))
                } else {
                    Self::qualified(&target_schema, &get(3))
                };
                fks.push((get(0), Vec::new(), target, Vec::new(), get(5), get(6)));
            }
            if let Some(fk) = fks.last_mut() {
                fk.1.push(Self::ident(&get(1)));
                fk.3.push(Self::ident(&get(4)));
            }
        }
        for (name, cols, target, refs, on_update, on_delete) in fks {
            let mut definition = format!("FOREIGN KEY ({}) REFERENCES {target} ({})", cols.join(", "), refs.join(", "));
            if !on_delete.is_empty() && on_delete != "RESTRICT" && on_delete != "NO ACTION" {
                definition.push_str(&format!(" ON DELETE {on_delete}"));
            }
            if !on_update.is_empty() && on_update != "RESTRICT" && on_update != "NO ACTION" {
                definition.push_str(&format!(" ON UPDATE {on_update}"));
            }
            constraints.push((name, definition));
        }
        // CHECK constraints (MySQL 8.0.16+, MariaDB 10.2+).
        let checks = self
            .rows(&format!(
                "SELECT c.CONSTRAINT_NAME, c.CHECK_CLAUSE
                   FROM information_schema.CHECK_CONSTRAINTS c
                   JOIN information_schema.TABLE_CONSTRAINTS t
                     ON t.CONSTRAINT_SCHEMA = c.CONSTRAINT_SCHEMA AND t.CONSTRAINT_NAME = c.CONSTRAINT_NAME
                  WHERE t.TABLE_SCHEMA = {db} AND t.TABLE_NAME = {t} AND t.CONSTRAINT_TYPE = 'CHECK'
                  ORDER BY c.CONSTRAINT_NAME"
            ))
            .await
            .unwrap_or_default();
        for row in checks {
            let get = |i: usize| row.get(i).cloned().flatten().unwrap_or_default();
            constraints.push((get(0), format!("CHECK ({})", get(1))));
        }

        let triggers = self
            .rows(&format!(
                "SELECT TRIGGER_NAME, ACTION_TIMING, EVENT_MANIPULATION, ACTION_STATEMENT
                   FROM information_schema.TRIGGERS WHERE EVENT_OBJECT_SCHEMA = {db} AND EVENT_OBJECT_TABLE = {t}
                  ORDER BY TRIGGER_NAME"
            ))
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|row| {
                let get = |i: usize| row.get(i).cloned().flatten().unwrap_or_default();
                let definition = format!(
                    "CREATE TRIGGER {} {} {} ON {} FOR EACH ROW {}",
                    Self::ident(&get(0)),
                    get(1),
                    get(2),
                    Self::qualified(schema, table),
                    get(3)
                );
                (get(0), definition)
            })
            .collect();
        Ok(Structure {
            columns,
            indexes,
            constraints,
            triggers,
        })
    }

    pub async fn ddl(&self, schema: &str, object: &Object) -> Result<String, String> {
        let keyword = match object.kind {
            Kind::Table => "TABLE",
            Kind::View => "VIEW",
            Kind::Procedure => "PROCEDURE",
            Kind::Function => "FUNCTION",
            Kind::Trigger => "TRIGGER",
            Kind::Sequence => "SEQUENCE",
            Kind::MatView | Kind::Type => return Err(format!("MySQL không có {}.", object.kind.label())),
        };
        let mut conn = self.conn.lock().await;
        let sql = format!("SHOW CREATE {keyword} {}", Self::qualified(schema, &object.name));
        let set = collect(&mut conn, &sql, 1)
            .await
            .map_err(|e| error_text(&e))?
            .into_iter()
            .find(|set| !set.columns.is_empty())
            .unwrap_or_default();
        // The definition column: `Create Table`, `Create View`, `SQL Original Statement` …
        let index = set
            .columns
            .iter()
            .position(|c| {
                let name = c.name.to_lowercase();
                name.starts_with("create ") || name == "sql original statement"
            })
            .unwrap_or(1);
        let text = set
            .rows
            .into_iter()
            .next()
            .and_then(|row| row.into_iter().nth(index).flatten())
            .ok_or_else(|| "Không đọc được định nghĩa (thiếu quyền xem?).".to_owned())?;
        let text = text.trim_end();
        Ok(if text.ends_with(';') { text.to_owned() } else { format!("{text};") })
    }

    pub async fn run(&self, sql: &str, limit: usize) -> Result<Outcome, String> {
        let statements = split::split(sql, Family::MySql);
        let mut outcome = Outcome::default();
        let mut conn = self.conn.lock().await;
        for (index, statement) in statements.iter().enumerate() {
            match collect(&mut conn, &statement.text, limit).await {
                Ok(sets) => outcome.sets.extend(sets),
                Err(error) => {
                    let message = error_text(&error);
                    return Err(if statements.len() > 1 {
                        format!("Câu lệnh {}: {message}", index + 1)
                    } else {
                        message
                    });
                }
            }
            let warnings = conn.get_warnings();
            if warnings > 0 {
                outcome.notices.push(format!("{warnings} cảnh báo (SHOW WARNINGS để xem)."));
            }
        }
        Ok(outcome)
    }

    /// Results are read in full by `run`; there is no cursor to page.
    pub async fn more(&self, _limit: usize) -> Result<Option<ResultSet>, String> {
        Ok(None)
    }

    pub async fn finish(&self) {}

    pub fn canceller(&self) -> Cancel {
        Cancel {
            opts: self.opts.clone(),
            id: self.id,
        }
    }

    pub async fn activity(&self) -> Result<ResultSet, String> {
        let mut conn = self.conn.lock().await;
        Ok(collect(&mut conn, "SHOW FULL PROCESSLIST", 10_000)
            .await
            .map_err(|e| error_text(&e))?
            .into_iter()
            .next()
            .unwrap_or_default())
    }

    pub async fn terminate(&self, pid: &str) -> Result<(), String> {
        let pid: u64 = pid.trim().parse().map_err(|_| "pid không hợp lệ".to_owned())?;
        let mut conn = self.conn.lock().await;
        conn.query_drop(format!("KILL {pid}")).await.map_err(|e| error_text(&e))
    }

    pub async fn stream(
        &self,
        sql: &str,
        sink: &mut (dyn FnMut(&[Column], Vec<Vec<Cell>>) -> Result<(), String> + Send),
    ) -> Result<u64, String> {
        let statement = sql.trim().trim_end_matches(';');
        let mut conn = self.conn.lock().await;
        let mut result = conn.query_iter(statement).await.map_err(|e| error_text(&e))?;
        let raw = result.columns().unwrap_or_else(|| Vec::new().into());
        let columns = header(&raw);
        let shapes: Vec<Shape> = raw.iter().map(shape).collect();
        let mut total = 0u64;
        let mut batch = Vec::with_capacity(STREAM_BATCH);
        let mut failure = None;
        while let Some(row) = result.next().await.map_err(|e| error_text(&e))? {
            batch.push(row_cells(&row, &shapes));
            total += 1;
            if batch.len() == STREAM_BATCH {
                if let Err(error) = sink(&columns, std::mem::take(&mut batch)) {
                    failure = Some(error);
                    break;
                }
            }
        }
        // Drain whatever is left (other result sets, or rows after a sink error).
        result.drop_result().await.map_err(|e| error_text(&e))?;
        if let Some(error) = failure {
            return Err(error);
        }
        if !batch.is_empty() || total == 0 {
            sink(&columns, batch)?;
        }
        Ok(total)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binary_values_become_hex_unless_readable() {
        assert_eq!(bytes_text(b"hello", Shape::Binary), "hello");
        assert_eq!(bytes_text(&[0x00, 0xff, 0x10], Shape::Binary), "0x00FF10");
        assert_eq!(bytes_text(&[0xC3, 0x28], Shape::Text), "\u{FFFD}(");
        assert_eq!(bytes_text("Việt".as_bytes(), Shape::Text), "Việt");
    }

    #[test]
    fn bit_values_are_numbers() {
        assert_eq!(bytes_text(&[1], Shape::Bit), "1");
        assert_eq!(bytes_text(&[0x01, 0x00], Shape::Bit), "256");
        assert_eq!(bytes_text(&[], Shape::Bit), "0");
    }

    #[test]
    fn binary_protocol_values_format_like_text() {
        assert_eq!(cell(&Value::NULL, Shape::Text), None);
        assert_eq!(cell(&Value::Int(-5), Shape::Text).unwrap(), "-5");
        assert_eq!(cell(&Value::Date(2024, 1, 31, 12, 0, 0, 0), Shape::Text).unwrap(), "2024-01-31 12:00:00");
        assert_eq!(cell(&Value::Date(2024, 1, 31, 0, 0, 0, 0), Shape::Text).unwrap(), "2024-01-31");
        assert_eq!(
            cell(&Value::Date(2024, 1, 31, 1, 2, 3, 4500), Shape::Text).unwrap(),
            "2024-01-31 01:02:03.004500"
        );
        assert_eq!(cell(&Value::Time(true, 1, 2, 3, 4, 0), Shape::Text).unwrap(), "-26:03:04");
    }

    #[test]
    fn names_the_server_product() {
        assert_eq!(product("8.0.36", "MySQL Community Server - GPL"), "MySQL 8.0.36");
        assert_eq!(product("8.0.36-0ubuntu0.22.04.1", "(Ubuntu)"), "MySQL 8.0.36");
        assert_eq!(product("11.2.2-MariaDB-1:11.2.2+maria~ubu2204", "mariadb.org binary distribution"), "MariaDB 11.2.2");
        assert_eq!(product("8.0.11-TiDB-v7.5.0", "TiDB Server (Apache License 2.0)"), "TiDB v7.5.0");
        assert_eq!(product("5.7.25", "OceanBase 4.2.1.0 (r100000) (Built Oct 2023)"), "OceanBase 4.2.1.0");
        assert_eq!(product("5.1.0", "StarRocks version 3.2.4"), "StarRocks 3.2.4");
        assert_eq!(product("5.7.99", "Doris version doris-2.0.3-rc06"), "Doris 2.0.3");
    }

    #[test]
    fn time_text_handles_fractions() {
        assert_eq!(time_text(false, 0, 1, 2, 3, 123), "01:02:03.000123");
        assert_eq!(datetime_text(1, 2, 3, 0, 0, 0, 0), "0001-02-03");
    }
}
