//! Microsoft SQL Server (and Azure SQL) over tiberius.
//!
//! TDS values arrive typed, so each is turned into display text here: dates
//! are decoded from their raw day / tick counts, decimals keep the server's
//! scale exactly and binary is shown as `0x…`, like SSMS.
//!
//! Scripts are split on `;` and `GO`. Statements run one by one (so INSERT /
//! UPDATE / DELETE report their row counts), except when a GO batch declares
//! variables, uses control flow or creates a procedure / function / trigger /
//! view: then the whole batch is sent at once, as T-SQL requires.

use super::{split, tidy, Cell, Column, ColumnInfo, Endpoint, Family, Kind, Object, Outcome, ResultSet, SslMode, Structure};
use futures_util::TryStreamExt;
use tiberius::{AuthMethod, Client, ColumnData, ColumnType, Config, EncryptionLevel, QueryItem, QueryStream};
use tokio::net::TcpStream;
use tokio::sync::Mutex;
use tokio_util::compat::{Compat, TokioAsyncWriteCompatExt};

/// Rows per sink call when streaming an export.
const STREAM_BATCH: usize = 5000;

/// Days from 0001-01-01 (`date`, `datetime2`) to 1970-01-01.
const DAYS_0001_TO_1970: i64 = 719_162;
/// Days from 1900-01-01 (`datetime`, `smalldatetime`) to 1970-01-01.
const DAYS_1900_TO_1970: i64 = 25_567;

type Connection = Client<Compat<TcpStream>>;

pub struct Ms {
    client: Mutex<Connection>,
    version: String,
}

/// SQL Server statements are not cancelled from the outside (the enum
/// dispatch reports that); kept for a uniform driver shape.
#[derive(Clone)]
#[allow(dead_code)]
pub struct Cancel;

#[allow(dead_code)]
impl Cancel {
    pub async fn cancel(&self) -> Result<(), String> {
        Err("SQL Server chưa hỗ trợ huỷ câu lệnh đang chạy.".into())
    }
}

fn type_name(column_type: ColumnType) -> &'static str {
    match column_type {
        ColumnType::Null => "null",
        ColumnType::Bit | ColumnType::Bitn => "bit",
        ColumnType::Int1 => "tinyint",
        ColumnType::Int2 => "smallint",
        ColumnType::Int4 | ColumnType::Intn => "int",
        ColumnType::Int8 => "bigint",
        ColumnType::Float4 => "real",
        ColumnType::Float8 | ColumnType::Floatn => "float",
        ColumnType::Money => "money",
        ColumnType::Money4 => "smallmoney",
        ColumnType::Datetime | ColumnType::Datetimen => "datetime",
        ColumnType::Datetime4 => "smalldatetime",
        ColumnType::Guid => "uniqueidentifier",
        ColumnType::Decimaln => "decimal",
        ColumnType::Numericn => "numeric",
        ColumnType::Daten => "date",
        ColumnType::Timen => "time",
        ColumnType::Datetime2 => "datetime2",
        ColumnType::DatetimeOffsetn => "datetimeoffset",
        ColumnType::BigVarBin => "varbinary",
        ColumnType::BigVarChar => "varchar",
        ColumnType::BigBinary => "binary",
        ColumnType::BigChar => "char",
        ColumnType::NVarchar => "nvarchar",
        ColumnType::NChar => "nchar",
        ColumnType::Xml => "xml",
        ColumnType::Udt => "udt",
        ColumnType::Text => "text",
        ColumnType::Image => "image",
        ColumnType::NText => "ntext",
        ColumnType::SSVariant => "sql_variant",
    }
}

fn numeric(column_type: ColumnType) -> bool {
    matches!(
        column_type,
        ColumnType::Int1
            | ColumnType::Int2
            | ColumnType::Int4
            | ColumnType::Int8
            | ColumnType::Intn
            | ColumnType::Float4
            | ColumnType::Float8
            | ColumnType::Floatn
            | ColumnType::Money
            | ColumnType::Money4
            | ColumnType::Decimaln
            | ColumnType::Numericn
    )
}

fn header(columns: &[tiberius::Column]) -> Vec<Column> {
    columns
        .iter()
        .map(|column| Column {
            name: column.name().to_owned(),
            type_name: type_name(column.column_type()).to_owned(),
            numeric: numeric(column.column_type()),
        })
        .collect()
}

/// (year, month, day) of a day count relative to 1970-01-01.
fn civil(days: i64) -> (i64, u32, u32) {
    // Howard Hinnant's `civil_from_days`.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(month <= 2), month, day)
}

fn date_text(days_since_1970: i64) -> String {
    let (year, month, day) = civil(days_since_1970);
    format!("{year:04}-{month:02}-{day:02}")
}

/// `HH:MM:SS[.fff…]` from `units` of 10^-`scale` seconds since midnight;
/// trailing zero digits of the fraction are dropped.
fn time_text(units: u64, scale: u8) -> String {
    let per_second = 10u64.pow(scale as u32);
    let seconds = units / per_second;
    let fraction = units % per_second;
    let mut text = format!("{:02}:{:02}:{:02}", seconds / 3600, seconds / 60 % 60, seconds % 60);
    if fraction != 0 {
        let digits = format!("{fraction:0width$}", width = scale as usize);
        text.push('.');
        text.push_str(digits.trim_end_matches('0'));
    }
    text
}

/// Date plus time, the time left out when it is midnight.
fn datetime_text(days_since_1970: i64, units: u64, scale: u8) -> String {
    if units == 0 {
        date_text(days_since_1970)
    } else {
        format!("{} {}", date_text(days_since_1970), time_text(units, scale))
    }
}

/// `datetimeoffset`: the wire value is UTC; shown in its own offset.
fn offset_text(days: u32, units: u64, scale: u8, offset_minutes: i16) -> String {
    let per_day = 86_400i128 * 10i128.pow(scale as u32);
    let shift = offset_minutes as i128 * 60 * 10i128.pow(scale as u32);
    let total = (days as i128 - DAYS_0001_TO_1970 as i128) * per_day + units as i128 + shift;
    let day = total.div_euclid(per_day) as i64;
    let rest = total.rem_euclid(per_day) as u64;
    let sign = if offset_minutes < 0 { '-' } else { '+' };
    let offset = offset_minutes.unsigned_abs();
    format!(
        "{} {}{sign}{:02}:{:02}",
        date_text(day),
        time_text(rest, scale),
        offset / 60,
        offset % 60
    )
}

/// Exact decimal text of `value` × 10^-`scale`.
fn decimal_text(value: i128, scale: u8) -> String {
    let digits = value.unsigned_abs().to_string();
    let sign = if value < 0 { "-" } else { "" };
    let scale = scale as usize;
    if scale == 0 {
        return format!("{sign}{digits}");
    }
    let digits = format!("{digits:0>width$}", width = scale + 1);
    let (int, fraction) = digits.split_at(digits.len() - scale);
    format!("{sign}{int}.{fraction}")
}

fn hex(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(2 + bytes.len() * 2);
    text.push_str("0x");
    for byte in bytes {
        text.push_str(&format!("{byte:02X}"));
    }
    text
}

/// Display text of one value; `money` columns keep their four decimals.
fn cell(data: &ColumnData<'_>, money: bool) -> Cell {
    Some(match data {
        ColumnData::U8(v) => v.as_ref()?.to_string(),
        ColumnData::I16(v) => v.as_ref()?.to_string(),
        ColumnData::I32(v) => v.as_ref()?.to_string(),
        ColumnData::I64(v) => v.as_ref()?.to_string(),
        ColumnData::F32(v) => v.as_ref()?.to_string(),
        ColumnData::F64(v) if money => format!("{:.4}", v.as_ref()?),
        ColumnData::F64(v) => v.as_ref()?.to_string(),
        ColumnData::Bit(v) => if (*v)? { "1" } else { "0" }.to_owned(),
        ColumnData::String(v) => v.as_ref()?.to_string(),
        ColumnData::Guid(v) => v.as_ref()?.to_string().to_uppercase(),
        ColumnData::Binary(v) => hex(v.as_ref()?),
        ColumnData::Numeric(v) => {
            let n = (*v)?;
            decimal_text(n.value(), n.scale())
        }
        ColumnData::Xml(v) => v.as_ref()?.to_string(),
        ColumnData::DateTime(v) => {
            let v = (*v)?;
            // 1/300 s ticks → milliseconds.
            let millis = (v.seconds_fragments() as u64 * 1000 + 150) / 300;
            datetime_text(v.days() as i64 - DAYS_1900_TO_1970, millis, 3)
        }
        ColumnData::SmallDateTime(v) => {
            let v = (*v)?;
            datetime_text(v.days() as i64 - DAYS_1900_TO_1970, v.seconds_fragments() as u64 * 60, 0)
        }
        ColumnData::Time(v) => {
            let v = (*v)?;
            time_text(v.increments(), v.scale())
        }
        ColumnData::Date(v) => date_text(v.as_ref()?.days() as i64 - DAYS_0001_TO_1970),
        ColumnData::DateTime2(v) => {
            let v = (*v)?;
            let time = v.time();
            datetime_text(v.date().days() as i64 - DAYS_0001_TO_1970, time.increments(), time.scale())
        }
        ColumnData::DateTimeOffset(v) => {
            let v = (*v)?;
            let dt = v.datetime2();
            offset_text(dt.date().days(), dt.time().increments(), dt.time().scale(), v.offset())
        }
    })
}

fn row_cells(row: &tiberius::Row, money: &[bool]) -> Vec<Cell> {
    row.cells()
        .enumerate()
        .map(|(i, (_, data))| cell(data, money.get(i).copied().unwrap_or(false)))
        .collect()
}

fn money_flags(columns: &[tiberius::Column]) -> Vec<bool> {
    columns
        .iter()
        .map(|c| matches!(c.column_type(), ColumnType::Money | ColumnType::Money4))
        .collect()
}

/// Message for a failed statement, in the style of SSMS.
fn error_text(error: &tiberius::error::Error) -> String {
    match error {
        tiberius::error::Error::Server(e) => {
            format!("Msg {}, Level {}, Line {}: {}", e.code(), e.class(), e.line(), e.message())
        }
        other => tidy(other),
    }
}

/// Explains common connection failures in plain words.
fn connect_error(error: &tiberius::error::Error, endpoint: &Endpoint) -> String {
    match error {
        tiberius::error::Error::Server(e) => match e.code() {
            18456 => "Sai tên đăng nhập hoặc mật khẩu.".into(),
            4060 => format!(
                "Không mở được database “{}” (không tồn tại hoặc user không có quyền).",
                endpoint.database
            ),
            _ => e.message().to_owned(),
        },
        tiberius::error::Error::Tls(text) if endpoint.ssl == SslMode::VerifyFull => {
            format!("Chứng chỉ SSL của máy chủ không hợp lệ: {text}. Đổi SSL sang “Bắt buộc” để bỏ qua kiểm tra.")
        }
        other => tidy(other),
    }
}

/// Reads every result set of a query, keeping at most `limit` rows of each.
async fn collect(mut stream: QueryStream<'_>, limit: usize) -> Result<Vec<ResultSet>, tiberius::error::Error> {
    let mut sets = Vec::new();
    let mut current: Option<(ResultSet, Vec<bool>, u64)> = None;
    let close = |(mut set, _, count): (ResultSet, Vec<bool>, u64)| {
        set.command = format!("{count} dòng");
        set
    };
    while let Some(item) = stream.try_next().await? {
        match item {
            QueryItem::Metadata(meta) => {
                if let Some(done) = current.take() {
                    sets.push(close(done));
                }
                let set = ResultSet {
                    columns: header(meta.columns()),
                    ..ResultSet::default()
                };
                current = Some((set, money_flags(meta.columns()), 0));
            }
            QueryItem::Row(row) => {
                let (set, money, count) = current.get_or_insert_with(|| {
                    let set = ResultSet {
                        columns: header(row.columns()),
                        ..ResultSet::default()
                    };
                    (set, money_flags(row.columns()), 0)
                });
                *count += 1;
                if set.rows.len() < limit {
                    set.rows.push(row_cells(&row, money));
                } else {
                    set.more = true;
                }
            }
        }
    }
    if let Some(done) = current.take() {
        sets.push(close(done));
    }
    Ok(sets)
}

/// One request sent to the server while running a script.
#[derive(Debug, PartialEq, Eq)]
struct Unit {
    text: String,
    /// A whole GO batch (several statements sent together).
    batch: bool,
}

/// Statements that only work together with the rest of their batch.
fn needs_batch(statement: &str) -> bool {
    let keyword = split::keyword(statement);
    if statement.contains('@')
        || matches!(
            keyword.as_str(),
            "DECLARE" | "BEGIN" | "IF" | "WHILE" | "ELSE" | "END" | "RETURN" | "GOTO" | "BREAK" | "CONTINUE"
        )
    {
        return true;
    }
    if keyword == "CREATE" || keyword == "ALTER" {
        let upper = statement.to_uppercase();
        return upper
            .split_whitespace()
            .take(4)
            .any(|word| matches!(word, "PROC" | "PROCEDURE" | "FUNCTION" | "TRIGGER" | "VIEW"));
    }
    false
}

/// Groups the statements of a script into the requests to send.
fn units(script: &str) -> Vec<Unit> {
    let statements = split::split(script, Family::SqlServer);
    // GO batches: consecutive statements not separated by a GO line.
    let mut batches: Vec<Vec<&split::Statement>> = Vec::new();
    let mut previous_end: Option<usize> = None;
    for statement in &statements {
        let new_batch = match previous_end {
            None => true,
            Some(end) => script[end..statement.start]
                .lines()
                .any(|line| line.trim().eq_ignore_ascii_case("go")),
        };
        if new_batch {
            batches.push(Vec::new());
        }
        if let Some(batch) = batches.last_mut() {
            batch.push(statement);
        }
        previous_end = Some(statement.end);
    }
    let mut units = Vec::new();
    for batch in batches {
        if batch.len() > 1 && batch.iter().any(|s| needs_batch(&s.text)) {
            let (first, last) = (batch[0], batch[batch.len() - 1]);
            units.push(Unit {
                text: script[first.start..last.end].to_owned(),
                batch: true,
            });
        } else {
            units.extend(batch.into_iter().map(|s| Unit {
                text: s.text.clone(),
                batch: false,
            }));
        }
    }
    units
}

/// INSERT / UPDATE / DELETE / MERGE without OUTPUT: run through
/// `sp_executesql`, whose reply carries the row count.
fn counts_rows(statement: &str) -> bool {
    matches!(split::keyword(statement).as_str(), "INSERT" | "UPDATE" | "DELETE" | "MERGE")
        && !statement.to_uppercase().contains("OUTPUT")
}

impl Ms {
    fn config(endpoint: &Endpoint) -> Config {
        let mut config = Config::new();
        config.host(&endpoint.host);
        config.port(endpoint.port);
        if !endpoint.database.is_empty() {
            config.database(&endpoint.database);
        }
        if !endpoint.application_name.is_empty() {
            config.application_name(&endpoint.application_name);
        }
        config.authentication(AuthMethod::sql_server(&endpoint.user, endpoint.password.as_str()));
        match endpoint.ssl {
            SslMode::Disable => config.encryption(EncryptionLevel::NotSupported),
            SslMode::Prefer => {
                config.encryption(EncryptionLevel::On);
                config.trust_cert();
            }
            SslMode::Require => {
                config.encryption(EncryptionLevel::Required);
                config.trust_cert();
            }
            SslMode::VerifyFull => config.encryption(EncryptionLevel::Required),
        }
        if endpoint.read_only {
            config.readonly(true);
        }
        config.handshake_timeout(Some(endpoint.connect_timeout.max(std::time::Duration::from_secs(3))));
        // Long queries are the user's call; they can always close the tab.
        config.command_timeout(None);
        config
    }

    async fn open(config: Config, endpoint: &Endpoint) -> Result<Connection, tiberius::error::Error> {
        let addr = config.get_addr();
        let tcp = TcpStream::connect(&addr).await.map_err(|e| tiberius::error::Error::Io {
            kind: e.kind(),
            message: if e.kind() == std::io::ErrorKind::ConnectionRefused {
                format!("{}:{} từ chối kết nối. SQL Server có đang chạy không?", endpoint.host, endpoint.port)
            } else {
                e.to_string()
            },
        })?;
        tcp.set_nodelay(true).ok();
        Client::connect(config, tcp.compat_write()).await
    }

    pub async fn connect(endpoint: &Endpoint) -> Result<Self, String> {
        let mut config = Self::config(endpoint);
        let client = match Self::open(config.clone(), endpoint).await {
            Ok(client) => client,
            // Azure SQL gateways redirect to the node that holds the database.
            Err(tiberius::error::Error::Routing { host, port }) => {
                config.host(&host);
                config.port(port);
                Self::open(config, endpoint).await.map_err(|e| connect_error(&e, endpoint))?
            }
            Err(tiberius::error::Error::Io { message, .. }) => return Err(message),
            Err(error) => return Err(connect_error(&error, endpoint)),
        };
        let mut ms = Self {
            client: Mutex::new(client),
            version: String::new(),
        };
        if !endpoint.init_sql.trim().is_empty() {
            let mut client = ms.client.lock().await;
            for unit in units(&endpoint.init_sql) {
                let stream = client.simple_query(unit.text).await.map_err(|e| error_text(&e))?;
                collect(stream, 0).await.map_err(|e| error_text(&e))?;
            }
        }
        let version = ms
            .scalar("SELECT CAST(SERVERPROPERTY('ProductVersion') AS nvarchar(128))")
            .await
            .unwrap_or_default();
        let edition = ms
            .scalar("SELECT CAST(SERVERPROPERTY('EngineEdition') AS int)")
            .await
            .unwrap_or_default();
        ms.version = if edition == "5" {
            format!("Azure SQL {version}")
        } else {
            format!("SQL Server {version}")
        };
        Ok(ms)
    }

    pub fn version(&self) -> String {
        self.version.clone()
    }

    async fn rows(&self, sql: &str) -> Result<Vec<Vec<Cell>>, String> {
        let mut client = self.client.lock().await;
        let stream = client.simple_query(sql).await.map_err(|e| error_text(&e))?;
        let sets = collect(stream, usize::MAX).await.map_err(|e| error_text(&e))?;
        Ok(sets.into_iter().next().map(|set| set.rows).unwrap_or_default())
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
        Family::SqlServer.quote_ident(name)
    }

    fn lit(value: &str) -> String {
        Family::SqlServer.quote_literal(value)
    }

    /// `[schema].[name]` (the connection's default schema when `schema` is empty).
    fn qualified(schema: &str, name: &str) -> String {
        Family::SqlServer.qualified(schema, name)
    }

    /// `OBJECT_ID(N'[schema].[name]')`.
    fn object_id(schema: &str, name: &str) -> String {
        format!("OBJECT_ID({})", Self::lit(&Self::qualified(schema, name)))
    }

    /// Schema filter: the named schema, or the user's default one.
    fn schema_filter(schema: &str) -> String {
        if schema.is_empty() {
            "SCHEMA_NAME()".to_owned()
        } else {
            Self::lit(schema)
        }
    }

    pub async fn databases(&self) -> Result<Vec<String>, String> {
        Ok(self
            .rows("SELECT name FROM sys.databases WHERE state = 0 ORDER BY name")
            .await?
            .into_iter()
            .filter_map(|row| row.into_iter().next().flatten())
            .collect())
    }

    pub async fn schemas(&self) -> Result<Vec<String>, String> {
        Ok(self
            .rows(
                "SELECT name FROM sys.schemas
                  WHERE schema_id < 16384 AND name NOT IN ('sys', 'INFORMATION_SCHEMA', 'guest')
                  ORDER BY CASE WHEN name = 'dbo' THEN 0 ELSE 1 END, name",
            )
            .await?
            .into_iter()
            .filter_map(|row| row.into_iter().next().flatten())
            .collect())
    }

    pub async fn objects(&self, schema: &str) -> Result<Vec<Object>, String> {
        let s = Self::schema_filter(schema);
        let sql = format!(
            "SELECT CASE o.type WHEN 'U' THEN 'table' WHEN 'V' THEN 'view' WHEN 'P' THEN 'procedure'
                                WHEN 'SO' THEN 'sequence' WHEN 'TR' THEN 'trigger' ELSE 'function' END,
                    o.name,
                    CASE WHEN o.type = 'TR' THEN COALESCE(OBJECT_NAME(o.parent_object_id), '')
                         WHEN o.type IN ('P', 'FN', 'IF', 'TF') THEN COALESCE(STUFF((
                              SELECT ', ' + p.name + ' ' + TYPE_NAME(p.user_type_id)
                                     + CASE WHEN p.is_output = 1 THEN ' OUTPUT' ELSE '' END
                                FROM sys.parameters p
                               WHERE p.object_id = o.object_id AND p.parameter_id > 0
                               ORDER BY p.parameter_id
                                 FOR XML PATH(''), TYPE).value('.', 'nvarchar(max)'), 1, 2, ''), '')
                         ELSE '' END
               FROM sys.objects o JOIN sys.schemas s ON s.schema_id = o.schema_id
              WHERE s.name = {s} AND o.is_ms_shipped = 0
                AND o.type IN ('U', 'V', 'P', 'FN', 'IF', 'TF', 'SO', 'TR')
              ORDER BY o.name"
        );
        let mut objects: Vec<Object> = self
            .rows(&sql)
            .await?
            .into_iter()
            .filter_map(|row| {
                let mut row = row.into_iter();
                let kind = match row.next()??.as_str() {
                    "table" => Kind::Table,
                    "view" => Kind::View,
                    "procedure" => Kind::Procedure,
                    "sequence" => Kind::Sequence,
                    "trigger" => Kind::Trigger,
                    _ => Kind::Function,
                };
                Some(Object {
                    kind,
                    name: row.next()??,
                    detail: row.next().flatten().unwrap_or_default(),
                })
            })
            .collect();
        objects.sort_by(|a, b| a.kind.cmp(&b.kind).then_with(|| a.name.cmp(&b.name)));
        Ok(objects)
    }

    pub async fn structure(&self, schema: &str, table: &str) -> Result<Structure, String> {
        let id = Self::object_id(schema, table);
        let columns = self
            .rows(&format!(
                "SELECT c.name,
                        CASE WHEN cc.definition IS NOT NULL THEN 'AS ' + cc.definition ELSE
                        TYPE_NAME(c.user_type_id) +
                        CASE WHEN TYPE_NAME(c.user_type_id) IN ('varchar', 'char', 'varbinary', 'binary')
                                  THEN '(' + CASE WHEN c.max_length = -1 THEN 'max' ELSE CAST(c.max_length AS varchar(10)) END + ')'
                             WHEN TYPE_NAME(c.user_type_id) IN ('nvarchar', 'nchar')
                                  THEN '(' + CASE WHEN c.max_length = -1 THEN 'max' ELSE CAST(c.max_length / 2 AS varchar(10)) END + ')'
                             WHEN TYPE_NAME(c.user_type_id) IN ('decimal', 'numeric')
                                  THEN '(' + CAST(c.precision AS varchar(5)) + ', ' + CAST(c.scale AS varchar(5)) + ')'
                             WHEN TYPE_NAME(c.user_type_id) IN ('datetime2', 'time', 'datetimeoffset')
                                  THEN '(' + CAST(c.scale AS varchar(5)) + ')'
                             ELSE '' END +
                        CASE WHEN ic.column_id IS NOT NULL
                                  THEN ' IDENTITY(' + CAST(ic.seed_value AS varchar(40)) + ', ' + CAST(ic.increment_value AS varchar(40)) + ')'
                             ELSE '' END END,
                        CAST(c.is_nullable AS int),
                        dc.definition,
                        CASE WHEN EXISTS (SELECT 1 FROM sys.index_columns x JOIN sys.indexes i
                                            ON i.object_id = x.object_id AND i.index_id = x.index_id
                                         WHERE i.is_primary_key = 1 AND x.object_id = c.object_id AND x.column_id = c.column_id)
                             THEN 1 ELSE 0 END,
                        COALESCE(CAST(ep.value AS nvarchar(4000)), '')
                   FROM sys.columns c
                   LEFT JOIN sys.computed_columns cc ON cc.object_id = c.object_id AND cc.column_id = c.column_id
                   LEFT JOIN sys.identity_columns ic ON ic.object_id = c.object_id AND ic.column_id = c.column_id
                   LEFT JOIN sys.default_constraints dc ON dc.parent_object_id = c.object_id AND dc.parent_column_id = c.column_id
                   LEFT JOIN sys.extended_properties ep ON ep.class = 1 AND ep.major_id = c.object_id
                         AND ep.minor_id = c.column_id AND ep.name = 'MS_Description'
                  WHERE c.object_id = {id}
                  ORDER BY c.column_id"
            ))
            .await?
            .into_iter()
            .map(|row| {
                let get = |i: usize| row.get(i).cloned().flatten();
                ColumnInfo {
                    name: get(0).unwrap_or_default(),
                    data_type: get(1).unwrap_or_default(),
                    nullable: get(2).as_deref() == Some("1"),
                    default: get(3),
                    primary_key: get(4).as_deref() == Some("1"),
                    comment: get(5).unwrap_or_default(),
                }
            })
            .collect();

        // Indexes: one row per column, grouped here.
        struct Index {
            name: String,
            unique: bool,
            primary: bool,
            constraint: bool,
            kind: String,
            keys: Vec<String>,
            include: Vec<String>,
        }
        let mut list: Vec<Index> = Vec::new();
        for row in self
            .rows(&format!(
                "SELECT i.name, CAST(i.is_unique AS int), CAST(i.is_primary_key AS int),
                        CAST(i.is_unique_constraint AS int), i.type_desc, c.name,
                        CAST(x.is_descending_key AS int), CAST(x.is_included_column AS int)
                   FROM sys.indexes i
                   JOIN sys.index_columns x ON x.object_id = i.object_id AND x.index_id = i.index_id
                   JOIN sys.columns c ON c.object_id = x.object_id AND c.column_id = x.column_id
                  WHERE i.object_id = {id} AND i.name IS NOT NULL
                  ORDER BY i.is_primary_key DESC, i.name, x.is_included_column, x.key_ordinal, x.index_column_id"
            ))
            .await?
        {
            let get = |i: usize| row.get(i).cloned().flatten().unwrap_or_default();
            if list.last().is_none_or(|index| index.name != get(0)) {
                list.push(Index {
                    name: get(0),
                    unique: get(1) == "1",
                    primary: get(2) == "1",
                    constraint: get(3) == "1",
                    kind: get(4),
                    keys: Vec::new(),
                    include: Vec::new(),
                });
            }
            if let Some(index) = list.last_mut() {
                let column = Self::ident(&get(5));
                if get(7) == "1" {
                    index.include.push(column);
                } else if get(6) == "1" {
                    index.keys.push(format!("{column} DESC"));
                } else {
                    index.keys.push(column);
                }
            }
        }
        let table_name = Self::qualified(schema, table);
        let mut indexes = Vec::new();
        let mut constraints = Vec::new();
        for index in &list {
            let clustered = if index.kind.starts_with("CLUSTERED") { "CLUSTERED " } else { "NONCLUSTERED " };
            let keys = index.keys.join(", ");
            if index.primary {
                constraints.push((index.name.clone(), format!("PRIMARY KEY {clustered}({keys})")));
            } else if index.constraint {
                constraints.push((index.name.clone(), format!("UNIQUE {clustered}({keys})")));
            }
            let mut definition = if index.primary {
                format!("PRIMARY KEY {clustered}({keys})")
            } else {
                format!(
                    "CREATE {}{clustered}INDEX {} ON {table_name} ({keys})",
                    if index.unique { "UNIQUE " } else { "" },
                    Self::ident(&index.name)
                )
            };
            if !index.include.is_empty() {
                definition.push_str(&format!(" INCLUDE ({})", index.include.join(", ")));
            }
            indexes.push((index.name.clone(), definition));
        }

        // Foreign keys, grouped by constraint.
        let mut fks: Vec<(String, Vec<String>, String, Vec<String>, String, String)> = Vec::new();
        for row in self
            .rows(&format!(
                "SELECT fk.name, COL_NAME(k.parent_object_id, k.parent_column_id),
                        OBJECT_SCHEMA_NAME(fk.referenced_object_id), OBJECT_NAME(fk.referenced_object_id),
                        COL_NAME(k.referenced_object_id, k.referenced_column_id),
                        fk.delete_referential_action_desc, fk.update_referential_action_desc
                   FROM sys.foreign_keys fk
                   JOIN sys.foreign_key_columns k ON k.constraint_object_id = fk.object_id
                  WHERE fk.parent_object_id = {id}
                  ORDER BY fk.name, k.constraint_column_id"
            ))
            .await?
        {
            let get = |i: usize| row.get(i).cloned().flatten().unwrap_or_default();
            if fks.last().is_none_or(|fk| fk.0 != get(0)) {
                fks.push((get(0), Vec::new(), Self::qualified(&get(2), &get(3)), Vec::new(), get(5), get(6)));
            }
            if let Some(fk) = fks.last_mut() {
                fk.1.push(Self::ident(&get(1)));
                fk.3.push(Self::ident(&get(4)));
            }
        }
        for (name, cols, target, refs, on_delete, on_update) in fks {
            let mut definition = format!("FOREIGN KEY ({}) REFERENCES {target} ({})", cols.join(", "), refs.join(", "));
            if !on_delete.is_empty() && on_delete != "NO_ACTION" {
                definition.push_str(&format!(" ON DELETE {}", on_delete.replace('_', " ")));
            }
            if !on_update.is_empty() && on_update != "NO_ACTION" {
                definition.push_str(&format!(" ON UPDATE {}", on_update.replace('_', " ")));
            }
            constraints.push((name, definition));
        }
        for row in self
            .rows(&format!(
                "SELECT name, definition FROM sys.check_constraints WHERE parent_object_id = {id} ORDER BY name"
            ))
            .await?
        {
            let get = |i: usize| row.get(i).cloned().flatten().unwrap_or_default();
            constraints.push((get(0), format!("CHECK {}", get(1))));
        }

        let triggers = self
            .rows(&format!(
                "SELECT name, COALESCE(OBJECT_DEFINITION(object_id), '') FROM sys.triggers
                  WHERE parent_id = {id} ORDER BY name"
            ))
            .await?
            .into_iter()
            .map(|row| {
                let get = |i: usize| row.get(i).cloned().flatten().unwrap_or_default();
                (get(0), get(1).trim().to_owned())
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
        let qualified = Self::qualified(schema, &object.name);
        match object.kind {
            Kind::Table => {
                let structure = self.structure(schema, &object.name).await?;
                let mut lines: Vec<String> = structure
                    .columns
                    .iter()
                    .map(|column| {
                        let mut line = format!("    {} {}", Self::ident(&column.name), column.data_type);
                        if !column.data_type.starts_with("AS ") {
                            line.push_str(if column.nullable { " NULL" } else { " NOT NULL" });
                        }
                        if let Some(default) = &column.default {
                            line.push_str(&format!(" DEFAULT {default}"));
                        }
                        line
                    })
                    .collect();
                for (name, definition) in &structure.constraints {
                    lines.push(format!("    CONSTRAINT {} {definition}", Self::ident(name)));
                }
                let mut ddl = format!("CREATE TABLE {qualified} (\n{}\n);\n", lines.join(",\n"));
                let constraint_names: Vec<&String> = structure.constraints.iter().map(|(name, _)| name).collect();
                for (name, definition) in &structure.indexes {
                    if !constraint_names.contains(&name) {
                        ddl.push_str(&format!("{definition};\n"));
                    }
                }
                for (_, definition) in &structure.triggers {
                    ddl.push_str(&format!("GO\n{definition}\nGO\n"));
                }
                Ok(ddl)
            }
            Kind::View | Kind::Procedure | Kind::Function | Kind::Trigger => {
                let definition = self
                    .rows(&format!("SELECT OBJECT_DEFINITION({})", Self::object_id(schema, &object.name)))
                    .await?
                    .into_iter()
                    .next()
                    .and_then(|row| row.into_iter().next().flatten());
                match definition {
                    Some(text) => Ok(text.trim().to_owned()),
                    None => Err("Không đọc được định nghĩa (được mã hoá WITH ENCRYPTION hoặc thiếu quyền VIEW DEFINITION).".into()),
                }
            }
            Kind::Sequence => {
                let row = self
                    .rows(&format!(
                        "SELECT TYPE_NAME(user_type_id), CAST(start_value AS nvarchar(50)),
                                CAST(increment AS nvarchar(50)), CAST(minimum_value AS nvarchar(50)),
                                CAST(maximum_value AS nvarchar(50)), CAST(is_cycling AS int),
                                CAST(current_value AS nvarchar(50))
                           FROM sys.sequences WHERE object_id = {}",
                        Self::object_id(schema, &object.name)
                    ))
                    .await?
                    .into_iter()
                    .next()
                    .unwrap_or_default();
                let get = |i: usize| row.get(i).cloned().flatten().unwrap_or_default();
                Ok(format!(
                    "CREATE SEQUENCE {qualified} AS {}\n    START WITH {}\n    INCREMENT BY {}\n    MINVALUE {}\n    MAXVALUE {}\n    {};\n-- current_value: {}",
                    get(0),
                    get(1),
                    get(2),
                    get(3),
                    get(4),
                    if get(5) == "1" { "CYCLE" } else { "NO CYCLE" },
                    get(6)
                ))
            }
            Kind::MatView | Kind::Type => Err(format!("Chưa hỗ trợ xem DDL của {}.", object.kind.label())),
        }
    }

    pub async fn run(&self, sql: &str, limit: usize) -> Result<Outcome, String> {
        let units = units(sql);
        let many = units.len() > 1;
        let mut outcome = Outcome::default();
        let mut client = self.client.lock().await;
        for (index, unit) in units.iter().enumerate() {
            let result = if !unit.batch && counts_rows(&unit.text) {
                match client.execute(unit.text.as_str(), &[]).await {
                    Ok(done) => {
                        // Trigger counts come first; the statement's own is last.
                        let affected = done.rows_affected().last().copied().unwrap_or(0);
                        Ok(vec![ResultSet {
                            affected: Some(affected),
                            command: format!("{affected} dòng bị ảnh hưởng"),
                            ..ResultSet::default()
                        }])
                    }
                    Err(error) => Err(error),
                }
            } else {
                match client.simple_query(unit.text.as_str()).await {
                    Ok(stream) => collect(stream, limit).await,
                    Err(error) => Err(error),
                }
            };
            match result {
                Ok(sets) if sets.is_empty() => outcome.sets.push(ResultSet {
                    command: "Đã thực thi".into(),
                    ..ResultSet::default()
                }),
                Ok(sets) => outcome.sets.extend(sets),
                Err(error) => {
                    let message = error_text(&error);
                    return Err(if many {
                        format!("Câu lệnh {}: {message}", index + 1)
                    } else {
                        message
                    });
                }
            }
        }
        Ok(outcome)
    }

    /// Results are read in full by `run`; there is no cursor to page.
    pub async fn more(&self, _limit: usize) -> Result<Option<ResultSet>, String> {
        Ok(None)
    }

    pub async fn finish(&self) {}

    #[allow(dead_code)]
    pub fn canceller(&self) -> Cancel {
        Cancel
    }

    pub async fn activity(&self) -> Result<ResultSet, String> {
        let sql = "SELECT s.session_id AS pid, s.login_name AS [user], DB_NAME(s.database_id) AS [database],
                          COALESCE(r.status, s.status) AS state, COALESCE(r.wait_type, '') AS wait,
                          CASE WHEN r.start_time IS NULL THEN ''
                               ELSE CAST(DATEDIFF(SECOND, r.start_time, GETDATE()) AS varchar(20)) + ' s' END AS duration,
                          COALESCE(s.host_name, '') AS client, LEFT(COALESCE(t.text, ''), 400) AS query
                     FROM sys.dm_exec_sessions s
                     LEFT JOIN sys.dm_exec_requests r ON r.session_id = s.session_id
                     OUTER APPLY sys.dm_exec_sql_text(r.sql_handle) t
                    WHERE s.is_user_process = 1 AND s.session_id <> @@SPID
                    ORDER BY CASE WHEN r.session_id IS NULL THEN 1 ELSE 0 END, r.start_time";
        let mut client = self.client.lock().await;
        let stream = client.simple_query(sql).await.map_err(|e| error_text(&e))?;
        Ok(collect(stream, 10_000)
            .await
            .map_err(|e| error_text(&e))?
            .into_iter()
            .next()
            .unwrap_or_default())
    }

    pub async fn terminate(&self, pid: &str) -> Result<(), String> {
        let pid: u32 = pid.trim().parse().map_err(|_| "pid không hợp lệ".to_owned())?;
        let mut client = self.client.lock().await;
        let stream = client.simple_query(format!("KILL {pid}")).await.map_err(|e| error_text(&e))?;
        collect(stream, 0).await.map_err(|e| error_text(&e))?;
        Ok(())
    }

    pub async fn stream(
        &self,
        sql: &str,
        sink: &mut (dyn FnMut(&[Column], Vec<Vec<Cell>>) -> Result<(), String> + Send),
    ) -> Result<u64, String> {
        let statement = sql.trim().trim_end_matches(';');
        let mut client = self.client.lock().await;
        let mut stream = client.simple_query(statement).await.map_err(|e| error_text(&e))?;
        let mut columns: Option<(Vec<Column>, Vec<bool>)> = None;
        // Only the first result set is exported; later ones are drained.
        let mut first_done = false;
        let mut total = 0u64;
        let mut batch = Vec::with_capacity(STREAM_BATCH);
        let mut failure = None;
        while let Some(item) = stream.try_next().await.map_err(|e| error_text(&e))? {
            match item {
                QueryItem::Metadata(meta) => {
                    if columns.is_some() {
                        first_done = true;
                    } else {
                        columns = Some((header(meta.columns()), money_flags(meta.columns())));
                    }
                }
                QueryItem::Row(row) if !first_done && failure.is_none() => {
                    let (header, money) = columns.get_or_insert_with(|| (header(row.columns()), money_flags(row.columns())));
                    batch.push(row_cells(&row, money));
                    total += 1;
                    if batch.len() == STREAM_BATCH {
                        if let Err(error) = sink(header, std::mem::take(&mut batch)) {
                            failure = Some(error);
                        }
                    }
                }
                QueryItem::Row(_) => {}
            }
        }
        if let Some(error) = failure {
            return Err(error);
        }
        let header = columns.map(|(header, _)| header).unwrap_or_default();
        if !batch.is_empty() || total == 0 {
            sink(&header, batch)?;
        }
        Ok(total)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_day_counts() {
        assert_eq!(date_text(0), "1970-01-01");
        assert_eq!(date_text(19_753), "2024-01-31");
        assert_eq!(date_text(-DAYS_0001_TO_1970), "0001-01-01");
        assert_eq!(date_text(-DAYS_1900_TO_1970), "1900-01-01");
        assert_eq!(date_text(11_016), "2000-02-29");
    }

    #[test]
    fn formats_times_with_their_scale() {
        assert_eq!(time_text(0, 7), "00:00:00");
        assert_eq!(time_text(12 * 3600 * 10_000_000 + 5_000_000, 7), "12:00:00.5");
        assert_eq!(time_text(3_723, 0), "01:02:03");
        assert_eq!(datetime_text(19_753, 12 * 3600 * 1000, 3), "2024-01-31 12:00:00");
        assert_eq!(datetime_text(19_753, 0, 3), "2024-01-31");
    }

    #[test]
    fn shifts_datetimeoffset_into_its_zone() {
        // 2024-01-31 23:30 UTC at +07:00 is 2024-02-01 06:30.
        let days = (19_753 + DAYS_0001_TO_1970) as u32;
        let units = (23 * 3600 + 30 * 60) as u64;
        assert_eq!(offset_text(days, units, 0, 420), "2024-02-01 06:30:00+07:00");
        assert_eq!(offset_text(days, units, 0, -90), "2024-01-31 22:00:00-01:30");
    }

    #[test]
    fn keeps_decimals_exact() {
        assert_eq!(decimal_text(12345, 2), "123.45");
        assert_eq!(decimal_text(-5, 3), "-0.005");
        assert_eq!(decimal_text(42, 0), "42");
        assert_eq!(decimal_text(0, 2), "0.00");
    }

    #[test]
    fn formats_typed_values() {
        assert_eq!(cell(&ColumnData::I32(None), false), None);
        assert_eq!(cell(&ColumnData::Bit(Some(true)), false).unwrap(), "1");
        assert_eq!(cell(&ColumnData::F64(Some(12.5)), true).unwrap(), "12.5000");
        assert_eq!(cell(&ColumnData::Binary(Some(vec![0xde, 0xad].into())), false).unwrap(), "0xDEAD");
        let legacy = tiberius::time::DateTime::new(45_320, 300 * 3600 * 12);
        assert_eq!(cell(&ColumnData::DateTime(Some(legacy)), false).unwrap(), "2024-01-31 12:00:00");
    }

    #[test]
    fn groups_batches_that_need_to_stay_together() {
        let script = "SELECT 1; UPDATE t SET a = 1\nGO\nCREATE PROCEDURE p AS BEGIN SELECT 1; SELECT 2; END\nGO\nDECLARE @a int = 1; SELECT @a";
        let units = units(script);
        assert_eq!(units.len(), 4);
        assert!(!units[0].batch && !units[1].batch);
        assert_eq!(units[2].text, "CREATE PROCEDURE p AS BEGIN SELECT 1; SELECT 2; END");
        assert!(units[2].batch);
        assert_eq!(units[3].text, "DECLARE @a int = 1; SELECT @a");
        assert!(counts_rows("delete from t"));
        assert!(!counts_rows("INSERT INTO t OUTPUT inserted.id VALUES (1)"));
    }
}
