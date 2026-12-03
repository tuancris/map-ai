//! Native database drivers behind one small interface.
//!
//! Every driver returns values as display text (`None` = SQL NULL), which is
//! all the grid, editors and exporters need, and keeps each driver free of
//! per-type decoding tables. A [`Client`] is bound to one database; the
//! workspace opens one for metadata and one per query tab, so a long query
//! never blocks browsing.

pub mod clickhouse;
pub mod mssql;
pub mod mysql;
pub mod postgres;
pub mod split;
pub mod sqlite;
pub mod tls;

use std::time::Duration;
use zeroize::Zeroizing;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Family {
    Postgres,
    MySql,
    Sqlite,
    SqlServer,
    ClickHouse,
}

impl Family {
    /// Two-level databases (MySQL, ClickHouse) have no schemas below a database.
    pub fn has_schemas(self) -> bool {
        matches!(self, Family::Postgres | Family::SqlServer)
    }

    pub fn quote_ident(self, name: &str) -> String {
        match self {
            Family::MySql | Family::ClickHouse => format!("`{}`", name.replace('`', "``")),
            Family::SqlServer => format!("[{}]", name.replace(']', "]]")),
            Family::Postgres | Family::Sqlite => format!("\"{}\"", name.replace('"', "\"\"")),
        }
    }

    pub fn quote_literal(self, value: &str) -> String {
        match self {
            Family::MySql | Family::ClickHouse => {
                format!("'{}'", value.replace('\\', "\\\\").replace('\'', "\\'"))
            }
            Family::SqlServer => format!("N'{}'", value.replace('\'', "''")),
            Family::Postgres | Family::Sqlite => format!("'{}'", value.replace('\'', "''")),
        }
    }

    /// `schema.table` (or just `table` for two-level databases).
    pub fn qualified(self, schema: &str, name: &str) -> String {
        if schema.is_empty() || !self.has_schemas() && self != Family::Sqlite {
            self.quote_ident(name)
        } else if self == Family::Sqlite && schema == "main" {
            self.quote_ident(name)
        } else {
            format!("{}.{}", self.quote_ident(schema), self.quote_ident(name))
        }
    }

    /// Paged SELECT for the table data view.
    pub fn select_page(
        self,
        schema: &str,
        table: &str,
        filter: &str,
        order: &str,
        limit: usize,
        offset: usize,
    ) -> String {
        let table = self.qualified(schema, table);
        let filter = filter.trim();
        let filter = if filter.is_empty() {
            String::new()
        } else {
            format!(" WHERE {filter}")
        };
        let order_clause = if order.trim().is_empty() {
            String::new()
        } else {
            format!(" ORDER BY {}", order.trim())
        };
        match self {
            Family::SqlServer => {
                let order_clause = if order_clause.is_empty() {
                    " ORDER BY (SELECT NULL)".to_owned()
                } else {
                    order_clause
                };
                format!(
                    "SELECT * FROM {table}{filter}{order_clause} OFFSET {offset} ROWS FETCH NEXT {limit} ROWS ONLY"
                )
            }
            _ => format!("SELECT * FROM {table}{filter}{order_clause} LIMIT {limit} OFFSET {offset}"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SslMode {
    /// Plain TCP.
    Disable,
    /// TLS when the server offers it, certificate not verified (self-signed OK).
    #[default]
    Prefer,
    /// TLS required, certificate not verified.
    Require,
    /// TLS required and the certificate must chain to a trusted root and match the host.
    VerifyFull,
}

/// Where and how to connect. Secrets are wiped on drop.
#[derive(Clone)]
pub struct Endpoint {
    pub family: Family,
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: Zeroizing<String>,
    /// Database name (file path for SQLite).
    pub database: String,
    pub ssl: SslMode,
    pub connect_timeout: Duration,
    /// Statements run right after connecting (`SET search_path …`).
    pub init_sql: String,
    pub read_only: bool,
    pub application_name: String,
}

/// One result column.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Column {
    pub name: String,
    pub type_name: String,
    /// Right-aligned in the grid.
    pub numeric: bool,
}

pub type Cell = Option<String>;

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct ResultSet {
    pub columns: Vec<Column>,
    pub rows: Vec<Vec<Cell>>,
    /// Rows changed by INSERT/UPDATE/DELETE.
    pub affected: Option<u64>,
    /// Command tag or a short description (`SELECT 100`, `UPDATE 3`).
    pub command: String,
    /// More rows can be fetched with [`Client::more`].
    pub more: bool,
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Outcome {
    pub sets: Vec<ResultSet>,
    pub notices: Vec<String>,
    pub elapsed: Duration,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Table,
    View,
    MatView,
    Function,
    Procedure,
    Sequence,
    Type,
    Trigger,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Table => "Tables",
            Kind::View => "Views",
            Kind::MatView => "Materialized Views",
            Kind::Function => "Functions",
            Kind::Procedure => "Procedures",
            Kind::Sequence => "Sequences",
            Kind::Type => "Types",
            Kind::Trigger => "Triggers",
        }
    }

    /// Singular noun for dialogs ("Xoá table?", "View mới").
    pub fn noun(self) -> &'static str {
        match self {
            Kind::Table => "table",
            Kind::View => "view",
            Kind::MatView => "materialized view",
            Kind::Function => "function",
            Kind::Procedure => "procedure",
            Kind::Sequence => "sequence",
            Kind::Type => "type",
            Kind::Trigger => "trigger",
        }
    }

    /// Groups shown under a schema for each database family (even when empty).
    pub fn shown(family: Family) -> &'static [Kind] {
        match family {
            Family::Postgres => &[Kind::Table, Kind::View, Kind::MatView, Kind::Procedure, Kind::Function, Kind::Sequence, Kind::Type, Kind::Trigger],
            Family::MySql => &[Kind::Table, Kind::View, Kind::Procedure, Kind::Function, Kind::Sequence, Kind::Trigger],
            Family::SqlServer => &[Kind::Table, Kind::View, Kind::Procedure, Kind::Function, Kind::Sequence, Kind::Trigger],
            Family::Sqlite => &[Kind::Table, Kind::View, Kind::Trigger],
            Family::ClickHouse => &[Kind::Table, Kind::View, Kind::MatView, Kind::Function],
        }
    }

    /// Objects with row data that open in the data view.
    pub fn has_rows(self) -> bool {
        matches!(self, Kind::Table | Kind::View | Kind::MatView)
    }
}

#[derive(Clone, Debug)]
pub struct Object {
    pub kind: Kind,
    pub name: String,
    /// Signature for routines (`(a integer, b text)`), table for triggers.
    pub detail: String,
}

#[derive(Clone, Debug, Default)]
pub struct ColumnInfo {
    pub name: String,
    pub data_type: String,
    pub nullable: bool,
    pub default: Option<String>,
    pub primary_key: bool,
    pub comment: String,
}

#[derive(Clone, Debug, Default)]
pub struct Structure {
    pub columns: Vec<ColumnInfo>,
    /// (name, definition)
    pub indexes: Vec<(String, String)>,
    pub constraints: Vec<(String, String)>,
    pub triggers: Vec<(String, String)>,
}

/// Cancels the statement a client is running, from another task.
#[derive(Clone)]
pub enum Canceller {
    Postgres(postgres::Cancel),
    MySql(mysql::Cancel),
    Sqlite(sqlite::Cancel),
    SqlServer,
    ClickHouse(clickhouse::Cancel),
}

impl Canceller {
    pub async fn cancel(&self) -> Result<(), String> {
        match self {
            Canceller::Postgres(c) => c.cancel().await,
            Canceller::MySql(c) => c.cancel().await,
            Canceller::Sqlite(c) => c.cancel(),
            Canceller::SqlServer => Err("SQL Server chưa hỗ trợ huỷ câu lệnh đang chạy.".into()),
            Canceller::ClickHouse(c) => c.cancel().await,
        }
    }
}

pub enum Client {
    Postgres(postgres::Pg),
    MySql(mysql::My),
    Sqlite(sqlite::Lite),
    SqlServer(mssql::Ms),
    ClickHouse(clickhouse::Ch),
}

macro_rules! dispatch {
    ($self:ident, $c:ident => $body:expr) => {
        match $self {
            Client::Postgres($c) => $body,
            Client::MySql($c) => $body,
            Client::Sqlite($c) => $body,
            Client::SqlServer($c) => $body,
            Client::ClickHouse($c) => $body,
        }
    };
}

impl Client {
    pub async fn connect(endpoint: &Endpoint) -> Result<Client, String> {
        let timeout = endpoint.connect_timeout.max(Duration::from_secs(3));
        let connect = async {
            Ok::<_, String>(match endpoint.family {
                Family::Postgres => Client::Postgres(postgres::Pg::connect(endpoint).await?),
                Family::MySql => Client::MySql(mysql::My::connect(endpoint).await?),
                Family::Sqlite => Client::Sqlite(sqlite::Lite::connect(endpoint).await?),
                Family::SqlServer => Client::SqlServer(mssql::Ms::connect(endpoint).await?),
                Family::ClickHouse => Client::ClickHouse(clickhouse::Ch::connect(endpoint).await?),
            })
        };
        tokio::time::timeout(timeout, connect)
            .await
            .map_err(|_| format!("Hết thời gian chờ kết nối ({} giây).", timeout.as_secs()))?
    }

    pub fn family(&self) -> Family {
        match self {
            Client::Postgres(_) => Family::Postgres,
            Client::MySql(_) => Family::MySql,
            Client::Sqlite(_) => Family::Sqlite,
            Client::SqlServer(_) => Family::SqlServer,
            Client::ClickHouse(_) => Family::ClickHouse,
        }
    }

    pub fn version(&self) -> String {
        dispatch!(self, c => c.version())
    }

    pub async fn databases(&self) -> Result<Vec<String>, String> {
        dispatch!(self, c => c.databases().await)
    }

    pub async fn schemas(&self) -> Result<Vec<String>, String> {
        dispatch!(self, c => c.schemas().await)
    }

    pub async fn objects(&self, schema: &str) -> Result<Vec<Object>, String> {
        dispatch!(self, c => c.objects(schema).await)
    }

    pub async fn structure(&self, schema: &str, table: &str) -> Result<Structure, String> {
        dispatch!(self, c => c.structure(schema, table).await)
    }

    pub async fn ddl(&self, schema: &str, object: &Object) -> Result<String, String> {
        dispatch!(self, c => c.ddl(schema, object).await)
    }

    /// Runs a script; the last row-returning statement keeps up to `limit`
    /// rows and, where supported, a cursor for [`Client::more`].
    pub async fn run(&self, sql: &str, limit: usize) -> Result<Outcome, String> {
        let started = std::time::Instant::now();
        let mut outcome = dispatch!(self, c => c.run(sql, limit).await)?;
        outcome.elapsed = started.elapsed();
        Ok(outcome)
    }

    pub async fn more(&self, limit: usize) -> Result<Option<ResultSet>, String> {
        dispatch!(self, c => c.more(limit).await)
    }

    /// Closes an open cursor / transaction left by a paged SELECT.
    pub async fn finish(&self) {
        dispatch!(self, c => c.finish().await)
    }

    pub fn canceller(&self) -> Canceller {
        match self {
            Client::Postgres(c) => Canceller::Postgres(c.canceller()),
            Client::MySql(c) => Canceller::MySql(c.canceller()),
            Client::Sqlite(c) => Canceller::Sqlite(c.canceller()),
            Client::SqlServer(_) => Canceller::SqlServer,
            Client::ClickHouse(c) => Canceller::ClickHouse(c.canceller()),
        }
    }

    /// Sessions on the server (pid, user, database, state, query …).
    pub async fn activity(&self) -> Result<ResultSet, String> {
        dispatch!(self, c => c.activity().await)
    }

    pub async fn terminate(&self, pid: &str) -> Result<(), String> {
        dispatch!(self, c => c.terminate(pid).await)
    }

    /// Streams every row of `sql` to `sink` in batches (exports).
    pub async fn stream(
        &self,
        sql: &str,
        sink: &mut (dyn FnMut(&[Column], Vec<Vec<Cell>>) -> Result<(), String> + Send),
    ) -> Result<u64, String> {
        dispatch!(self, c => c.stream(sql, sink).await)
    }
}

/// Short, human message for an error from any driver.
pub fn tidy(error: impl std::fmt::Display) -> String {
    let text = error.to_string();
    text.trim().trim_start_matches("db error: ").to_owned()
}
