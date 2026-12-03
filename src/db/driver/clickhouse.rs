//! ClickHouse over its HTTP interface, with a minimal HTTP/1.1 client.
//!
//! Every query is one `POST` on a fresh connection (`Connection: close`);
//! results come back as `TabSeparatedWithNamesAndTypes` and are parsed while
//! they stream in, so a big SELECT stops reading — and drops the connection —
//! once the grid has enough rows.
//!
//! HTTP is stateless, so `SET name = value` and `USE db` are applied on the
//! client: settings travel as URL parameters and the database as
//! `?database=` on every later request. SSL `Prefer` tries a TLS handshake
//! once at connect time and falls back to plain HTTP if it fails.

use super::{split, Cell, Column, ColumnInfo, Endpoint, Family, Kind, Object, Outcome, ResultSet, SslMode, Structure};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc, Mutex,
};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use zeroize::Zeroizing;

/// Rows per batch handed to the export sink.
const STREAM_BATCH: usize = 5000;
/// Longest status / header / chunk-size line accepted.
const MAX_LINE: usize = 64 * 1024;
/// Cap on an error body read into memory.
const MAX_ERROR_BODY: usize = 1024 * 1024;

trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

/// How to reach the server; shared with the canceller.
struct Conf {
    host: String,
    port: u16,
    user: String,
    password: Zeroizing<String>,
    /// `None` = plain HTTP.
    tls: Option<SslMode>,
    timeout: Duration,
    read_only: bool,
}

#[derive(Clone, Default)]
struct Session {
    database: String,
    settings: Vec<(String, String)>,
}

pub struct Ch {
    conf: Arc<Conf>,
    session: Mutex<Session>,
    version: String,
    /// query_id of the statement in flight.
    current: Arc<Mutex<Option<String>>>,
}

#[derive(Clone)]
pub struct Cancel {
    conf: Arc<Conf>,
    current: Arc<Mutex<Option<String>>>,
}

impl Cancel {
    pub async fn cancel(&self) -> Result<(), String> {
        let id = self.current.lock().unwrap_or_else(|p| p.into_inner()).clone();
        match id {
            Some(id) => kill(&self.conf, &id).await,
            None => Ok(()),
        }
    }
}

// ---------------------------------------------------------------- helpers

fn lit(value: &str) -> String {
    Family::ClickHouse.quote_literal(value)
}

fn ident(value: &str) -> String {
    Family::ClickHouse.quote_ident(value)
}

fn encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// A random-looking, unique UUID-shaped id.
fn query_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or_default();
    let mix = |mut z: u64| {
        z = z.wrapping_add(0x9E37_79B9_7F4A_7C15);
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    };
    let seed = nanos ^ (u64::from(std::process::id()) << 32) ^ COUNTER.fetch_add(1, Ordering::Relaxed).wrapping_mul(0x1000_0001);
    let a = mix(seed);
    let b = mix(a ^ nanos);
    format!(
        "{:08x}-{:04x}-4{:03x}-{:04x}-{:012x}",
        a >> 32,
        (a >> 16) & 0xffff,
        a & 0x0fff,
        0x8000 | (b >> 48) & 0x3fff,
        b & 0xffff_ffff_ffff
    )
}

/// `Code: 60. DB::Exception: … (version 24.3.1.1)` without the version tail.
fn clean_error(text: &str) -> String {
    let mut text = text.trim().to_owned();
    if text.ends_with(')') {
        if let Some(at) = text.rfind(" (version ") {
            text.truncate(at);
        }
    }
    text
}

fn numeric(type_name: &str) -> bool {
    let mut t = type_name.trim();
    loop {
        if let Some(inner) = t.strip_prefix("Nullable(").or_else(|| t.strip_prefix("LowCardinality(")) {
            t = inner;
        } else {
            break;
        }
    }
    ["Int", "UInt", "Float", "Decimal"].iter().any(|p| t.starts_with(p))
}

fn with_position(message: String, many: bool, index: usize) -> String {
    if many {
        format!("Câu lệnh {}: {message}", index + 1)
    } else {
        message
    }
}

// ---------------------------------------------------------------- TSV

/// Undoes TabSeparated escaping; `\N` alone is NULL.
fn unescape(field: &[u8]) -> Cell {
    if field == b"\\N" {
        return None;
    }
    if !field.contains(&b'\\') {
        return Some(String::from_utf8_lossy(field).into_owned());
    }
    let mut out = Vec::with_capacity(field.len());
    let mut i = 0;
    while i < field.len() {
        let byte = field[i];
        if byte == b'\\' && i + 1 < field.len() {
            i += 1;
            out.push(match field[i] {
                b'b' => 0x08,
                b'f' => 0x0c,
                b'r' => b'\r',
                b'n' => b'\n',
                b't' => b'\t',
                b'0' => 0,
                b'a' => 0x07,
                b'v' => 0x0b,
                b'e' => 0x1b,
                other => other,
            });
        } else {
            out.push(byte);
        }
        i += 1;
    }
    Some(String::from_utf8_lossy(&out).into_owned())
}

fn fields(line: &[u8]) -> Vec<Cell> {
    line.split(|&b| b == b'\t').map(unescape).collect()
}

/// Incremental `TabSeparatedWithNamesAndTypes` parser.
#[derive(Default)]
struct Parser {
    pending: Vec<u8>,
    names: Option<Vec<String>>,
    columns: Option<Vec<Column>>,
    /// Inside a `__exception__` block (ClickHouse 24.11+ mid-stream errors).
    exception: Option<String>,
}

impl Parser {
    fn push(&mut self, bytes: &[u8], rows: &mut Vec<Vec<Cell>>) -> Result<(), String> {
        self.pending.extend_from_slice(bytes);
        let mut start = 0;
        while let Some(offset) = self.pending[start..].iter().position(|&b| b == b'\n') {
            let end = start + offset;
            let line = self.pending[start..end].to_vec();
            start = end + 1;
            self.line(&line, rows)?;
        }
        self.pending.drain(..start);
        Ok(())
    }

    /// Flushes a last line without a trailing newline.
    fn finish(&mut self, rows: &mut Vec<Vec<Cell>>) -> Result<(), String> {
        if !self.pending.is_empty() {
            let line = std::mem::take(&mut self.pending);
            self.line(&line, rows)?;
        }
        if let Some(message) = self.exception.take() {
            return Err(clean_error(&message));
        }
        Ok(())
    }

    fn line(&mut self, line: &[u8], rows: &mut Vec<Vec<Cell>>) -> Result<(), String> {
        let trimmed = line.strip_suffix(b"\r").unwrap_or(line);
        if trimmed == b"__exception__" {
            match self.exception.take() {
                Some(message) => return Err(clean_error(&message)),
                None => {
                    self.exception = Some(String::new());
                    return Ok(());
                }
            }
        }
        if let Some(message) = self.exception.as_mut() {
            let text = String::from_utf8_lossy(trimmed);
            // The block is: tag line, message, `<size> <tag>` line.
            if text.contains("Exception") || text.starts_with("Code:") || !message.is_empty() && !text.contains(' ') {
                if !message.is_empty() {
                    message.push('\n');
                }
                message.push_str(&text);
            }
            return Ok(());
        }
        if self.names.is_none() {
            self.names = Some(fields(line).into_iter().map(|c| c.unwrap_or_else(|| "NULL".into())).collect());
            return Ok(());
        }
        if self.columns.is_none() {
            let types: Vec<String> = fields(line).into_iter().map(Option::unwrap_or_default).collect();
            let names = self.names.clone().unwrap_or_default();
            self.columns = Some(
                names
                    .into_iter()
                    .enumerate()
                    .map(|(i, name)| {
                        let type_name = types.get(i).cloned().unwrap_or_default();
                        Column {
                            name,
                            numeric: numeric(&type_name),
                            type_name,
                        }
                    })
                    .collect(),
            );
            return Ok(());
        }
        let row = fields(line);
        let width = self.columns.as_ref().map_or(0, Vec::len);
        if (row.len() != width || width == 1) && line.starts_with(b"Code: ") && line.windows(13).any(|w| w == b"DB::Exception") {
            return Err(clean_error(&String::from_utf8_lossy(line)));
        }
        rows.push(row);
        Ok(())
    }

    fn columns(&self) -> Vec<Column> {
        match (&self.columns, &self.names) {
            (Some(columns), _) => columns.clone(),
            (None, Some(names)) => names
                .iter()
                .map(|name| Column {
                    name: name.clone(),
                    type_name: String::new(),
                    numeric: false,
                })
                .collect(),
            _ => Vec::new(),
        }
    }
}

// ---------------------------------------------------------------- HTTP

enum Mode {
    Length(u64),
    Chunked { left: u64, after_chunk: bool },
    Eof,
    Done,
}

/// Response body reader over any byte stream (sockets, or canned bytes in tests).
struct Body<R> {
    io: R,
    buf: Vec<u8>,
    pos: usize,
    mode: Mode,
}

impl<R: AsyncRead + Unpin> Body<R> {
    fn available(&self) -> usize {
        self.buf.len() - self.pos
    }

    /// Reads more bytes; `false` at end of stream.
    async fn fill(&mut self) -> Result<bool, String> {
        if self.pos > 0 && self.pos == self.buf.len() {
            self.buf.clear();
            self.pos = 0;
        } else if self.pos > 64 * 1024 {
            self.buf.drain(..self.pos);
            self.pos = 0;
        }
        let mut chunk = [0u8; 16 * 1024];
        let n = self.io.read(&mut chunk).await.map_err(|e| format!("Lỗi đọc dữ liệu từ máy chủ: {e}"))?;
        self.buf.extend_from_slice(&chunk[..n]);
        Ok(n > 0)
    }

    /// One CRLF- (or LF-) terminated line, without the terminator.
    async fn line(&mut self) -> Result<String, String> {
        loop {
            if let Some(offset) = self.buf[self.pos..].iter().position(|&b| b == b'\n') {
                let raw = &self.buf[self.pos..self.pos + offset];
                let raw = raw.strip_suffix(b"\r").unwrap_or(raw);
                let line = String::from_utf8_lossy(raw).into_owned();
                self.pos += offset + 1;
                return Ok(line);
            }
            if self.available() > MAX_LINE {
                return Err("Phản hồi HTTP không hợp lệ (dòng quá dài).".into());
            }
            if !self.fill().await? {
                return Err("Máy chủ đóng kết nối giữa chừng.".into());
            }
        }
    }

    /// Up to `max` buffered bytes, reading if none are buffered.
    async fn take(&mut self, max: usize) -> Result<Option<Vec<u8>>, String> {
        if self.available() == 0 && !self.fill().await? {
            return Ok(None);
        }
        let n = self.available().min(max);
        let out = self.buf[self.pos..self.pos + n].to_vec();
        self.pos += n;
        Ok(Some(out))
    }

    /// Next piece of the decoded body; `None` at its end.
    async fn next(&mut self) -> Result<Option<Vec<u8>>, String> {
        loop {
            match self.mode {
                Mode::Done => return Ok(None),
                Mode::Length(0) => {
                    self.mode = Mode::Done;
                    return Ok(None);
                }
                Mode::Length(left) => {
                    let max = usize::try_from(left).unwrap_or(usize::MAX);
                    return match self.take(max).await? {
                        Some(bytes) => {
                            self.mode = Mode::Length(left - bytes.len() as u64);
                            Ok(Some(bytes))
                        }
                        None => Err("Máy chủ đóng kết nối giữa chừng.".into()),
                    };
                }
                Mode::Eof => {
                    return match self.take(usize::MAX).await? {
                        Some(bytes) => Ok(Some(bytes)),
                        None => {
                            self.mode = Mode::Done;
                            Ok(None)
                        }
                    };
                }
                Mode::Chunked { left: 0, after_chunk } => {
                    if after_chunk {
                        let end = self.line().await?;
                        if !end.is_empty() {
                            return Err("Phản hồi chunked không hợp lệ.".into());
                        }
                    }
                    let size_line = self.line().await?;
                    let size_text = size_line.split(';').next().unwrap_or("").trim();
                    let size = u64::from_str_radix(size_text, 16)
                        .map_err(|_| format!("Kích thước chunk không hợp lệ: “{size_text}”."))?;
                    if size == 0 {
                        // Trailers, then the blank line.
                        while !self.line().await?.is_empty() {}
                        self.mode = Mode::Done;
                        return Ok(None);
                    }
                    self.mode = Mode::Chunked { left: size, after_chunk: true };
                }
                Mode::Chunked { left, .. } => {
                    let max = usize::try_from(left).unwrap_or(usize::MAX);
                    return match self.take(max).await? {
                        Some(bytes) => {
                            self.mode = Mode::Chunked {
                                left: left - bytes.len() as u64,
                                after_chunk: true,
                            };
                            Ok(Some(bytes))
                        }
                        None => Err("Máy chủ đóng kết nối giữa chừng.".into()),
                    };
                }
            }
        }
    }

    async fn text(&mut self, cap: usize) -> Result<String, String> {
        let mut all = Vec::new();
        while let Some(bytes) = self.next().await? {
            all.extend_from_slice(&bytes);
            if all.len() >= cap {
                all.truncate(cap);
                break;
            }
        }
        Ok(String::from_utf8_lossy(&all).into_owned())
    }
}

struct Response<R> {
    status: u16,
    headers: Vec<(String, String)>,
    body: Body<R>,
}

impl<R: AsyncRead + Unpin> Response<R> {
    async fn read(io: R) -> Result<Self, String> {
        let mut body = Body {
            io,
            buf: Vec::new(),
            pos: 0,
            mode: Mode::Eof,
        };
        let status_line = body.line().await?;
        let mut parts = status_line.split_whitespace();
        let protocol = parts.next().unwrap_or("");
        if !protocol.starts_with("HTTP/") {
            return Err("Máy chủ không trả lời bằng HTTP. Kiểm tra cổng (8123 HTTP, 8443 HTTPS) và SSL.".into());
        }
        let status: u16 = parts
            .next()
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| format!("Dòng trạng thái HTTP không hợp lệ: {status_line}"))?;
        let mut headers = Vec::new();
        loop {
            let line = body.line().await?;
            if line.is_empty() {
                break;
            }
            if let Some((name, value)) = line.split_once(':') {
                headers.push((name.trim().to_ascii_lowercase(), value.trim().to_owned()));
            }
        }
        let header = |name: &str| headers.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str());
        body.mode = if header("transfer-encoding").is_some_and(|v| v.to_ascii_lowercase().contains("chunked")) {
            Mode::Chunked { left: 0, after_chunk: false }
        } else if let Some(length) = header("content-length").and_then(|v| v.parse().ok()) {
            Mode::Length(length)
        } else {
            Mode::Eof
        };
        Ok(Self { status, headers, body })
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }

    /// `written_rows` from `X-ClickHouse-Summary`.
    fn written_rows(&self) -> Option<u64> {
        let summary: serde_json::Value = serde_json::from_str(self.header("x-clickhouse-summary")?).ok()?;
        let value = summary.get("written_rows")?;
        value.as_u64().or_else(|| value.as_str()?.parse().ok())
    }
}

fn bare_host(host: &str) -> &str {
    host.trim().trim_start_matches('[').trim_end_matches(']')
}

async fn tcp(conf: &Conf) -> Result<tokio::net::TcpStream, String> {
    let host = bare_host(&conf.host);
    let connect = tokio::net::TcpStream::connect((host, conf.port));
    let stream = tokio::time::timeout(conf.timeout.max(Duration::from_secs(1)), connect)
        .await
        .map_err(|_| format!("Hết thời gian chờ kết nối tới {}:{}.", conf.host, conf.port))?
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::ConnectionRefused {
                format!("{}:{} từ chối kết nối. ClickHouse có đang chạy không?", conf.host, conf.port)
            } else {
                format!("Không kết nối được {}:{}: {e}", conf.host, conf.port)
            }
        })?;
    let _ = stream.set_nodelay(true);
    Ok(stream)
}

async fn tls(conf: &Conf, mode: SslMode, stream: tokio::net::TcpStream) -> Result<Box<dyn Io>, String> {
    let config = super::tls::client_config(mode)?;
    let connector = tokio_rustls::TlsConnector::from(Arc::new(config));
    let name = rustls::pki_types::ServerName::try_from(bare_host(&conf.host).to_owned())
        .map_err(|e| format!("Tên máy chủ không hợp lệ cho TLS: {e}"))?;
    let handshake = connector.connect(name, stream);
    let stream = tokio::time::timeout(conf.timeout.max(Duration::from_secs(1)), handshake)
        .await
        .map_err(|_| "Hết thời gian chờ bắt tay TLS.".to_owned())?
        .map_err(|e| format!("Bắt tay TLS thất bại: {e}"))?;
    Ok(Box::new(stream))
}

async fn open(conf: &Conf) -> Result<Box<dyn Io>, String> {
    let stream = tcp(conf).await?;
    match conf.tls {
        None => Ok(Box::new(stream)),
        Some(mode) => tls(conf, mode, stream).await,
    }
}

/// Sends one query and reads the response head; non-200 becomes an error.
async fn request(conf: &Conf, params: &[(String, String)], sql: &str) -> Result<Response<Box<dyn Io>>, String> {
    let mut io = open(conf).await?;
    let query: Vec<String> = params.iter().map(|(k, v)| format!("{}={}", encode(k), encode(v))).collect();
    let host = if conf.host.contains(':') && !conf.host.starts_with('[') {
        format!("[{}]:{}", conf.host, conf.port)
    } else {
        format!("{}:{}", conf.host, conf.port)
    };
    let header_safe = |s: &str| s.chars().filter(|c| *c != '\r' && *c != '\n').collect::<String>();
    let user = if conf.user.is_empty() { "default".to_owned() } else { header_safe(&conf.user) };
    let head = Zeroizing::new(format!(
        "POST /?{} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: MapAI\r\nX-ClickHouse-User: {user}\r\nX-ClickHouse-Key: {}\r\n\
         Content-Type: text/plain; charset=UTF-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        query.join("&"),
        *Zeroizing::new(header_safe(&conf.password)),
        sql.len()
    ));
    let write = async {
        io.write_all(head.as_bytes()).await?;
        io.write_all(sql.as_bytes()).await?;
        io.flush().await
    };
    write.await.map_err(|e| format!("Lỗi gửi yêu cầu tới máy chủ: {e}"))?;
    let mut response = Response::read(io).await?;
    if response.status != 200 {
        let text = response.body.text(MAX_ERROR_BODY).await.unwrap_or_default();
        let text = clean_error(&text);
        return Err(match (text.is_empty(), response.status) {
            (false, _) => text,
            (true, 401 | 403) => "Sai user hoặc mật khẩu.".into(),
            (true, status) => format!("Máy chủ trả về HTTP {status}."),
        });
    }
    Ok(response)
}

async fn kill(conf: &Conf, id: &str) -> Result<(), String> {
    let params = vec![("query_id".to_owned(), query_id())];
    let mut response = request(conf, &params, &format!("KILL QUERY WHERE query_id = {} ASYNC", lit(id))).await?;
    response.body.text(MAX_ERROR_BODY).await.map(|_| ())
}

/// Clears the in-flight query id however the request ends.
struct Tracking<'a>(&'a Mutex<Option<String>>);

impl Drop for Tracking<'_> {
    fn drop(&mut self) {
        *self.0.lock().unwrap_or_else(|p| p.into_inner()) = None;
    }
}

// ---------------------------------------------------------------- driver

impl Ch {
    pub async fn connect(endpoint: &Endpoint) -> Result<Self, String> {
        let port = match (endpoint.port, endpoint.ssl) {
            (0, SslMode::Disable) => 8123,
            (0, _) => 8443,
            (port, _) => port,
        };
        let mut conf = Conf {
            host: if endpoint.host.trim().is_empty() { "localhost".into() } else { endpoint.host.trim().to_owned() },
            port,
            user: endpoint.user.clone(),
            password: endpoint.password.clone(),
            tls: match endpoint.ssl {
                SslMode::Disable => None,
                mode => Some(mode),
            },
            timeout: endpoint.connect_timeout,
            read_only: endpoint.read_only,
        };
        if endpoint.ssl == SslMode::Prefer {
            let stream = tcp(&conf).await?;
            if tls(&conf, SslMode::Prefer, stream).await.is_err() {
                conf.tls = None;
            }
        }
        let mut ch = Self {
            conf: Arc::new(conf),
            session: Mutex::new(Session {
                database: endpoint.database.trim().to_owned(),
                settings: Vec::new(),
            }),
            version: String::new(),
            current: Arc::new(Mutex::new(None)),
        };
        ch.version = ch.scalar("SELECT version()").await?;
        if !endpoint.init_sql.trim().is_empty() {
            ch.run(&endpoint.init_sql, 100).await?;
        }
        Ok(ch)
    }

    pub fn version(&self) -> String {
        format!("ClickHouse {}", self.version)
    }

    fn session(&self) -> Session {
        self.session.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    fn params(&self, session: &Session, id: &str) -> Vec<(String, String)> {
        let mut params = Vec::new();
        if !session.database.is_empty() {
            params.push(("database".to_owned(), session.database.clone()));
        }
        params.push(("query_id".to_owned(), id.to_owned()));
        params.push(("default_format".to_owned(), "TabSeparatedWithNamesAndTypes".to_owned()));
        if self.conf.read_only {
            // 2 = reads plus SET, so client-side settings keep working.
            params.push(("readonly".to_owned(), "2".to_owned()));
        }
        params.extend(session.settings.iter().cloned());
        params
    }

    async fn send(&self, session: &Session, sql: &str, id: &str) -> Result<Response<Box<dyn Io>>, String> {
        request(&self.conf, &self.params(session, id), sql).await
    }

    /// Runs one statement, keeping up to `limit` rows.
    async fn query_as(&self, sql: &str, limit: usize, id: String, session: &Session) -> Result<ResultSet, String> {
        *self.current.lock().unwrap_or_else(|p| p.into_inner()) = Some(id.clone());
        let _tracking = Tracking(&self.current);
        let mut response = self.send(session, sql, &id).await?;
        let written = response.written_rows();
        let mut parser = Parser::default();
        let mut rows = Vec::new();
        let mut more = false;
        while let Some(bytes) = response.body.next().await? {
            parser.push(&bytes, &mut rows)?;
            if rows.len() > limit {
                more = true;
                break;
            }
        }
        if more {
            rows.truncate(limit);
            drop(response);
            // The server keeps running a query whose client left; stop it.
            let conf = self.conf.clone();
            tokio::spawn(async move {
                let _ = kill(&conf, &id).await;
            });
        } else {
            parser.finish(&mut rows)?;
            if rows.len() > limit {
                rows.truncate(limit);
                more = true;
            }
        }
        if parser.names.is_none() {
            return Ok(ResultSet {
                affected: written,
                command: "OK".into(),
                ..ResultSet::default()
            });
        }
        Ok(ResultSet {
            columns: parser.columns(),
            command: format!("{} dòng", rows.len()),
            rows,
            more,
            affected: None,
        })
    }

    async fn query(&self, sql: &str, limit: usize) -> Result<ResultSet, String> {
        let session = self.session();
        self.query_as(sql, limit, query_id(), &session).await
    }

    async fn rows(&self, sql: &str) -> Result<Vec<Vec<Cell>>, String> {
        Ok(self.query(sql, usize::MAX).await?.rows)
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

    /// `database = '…'` target: the given schema, else the current database.
    fn database_expr(&self, schema: &str) -> String {
        if !schema.is_empty() {
            return lit(schema);
        }
        let database = self.session().database;
        if database.is_empty() {
            "currentDatabase()".into()
        } else {
            lit(&database)
        }
    }

    pub async fn databases(&self) -> Result<Vec<String>, String> {
        Ok(self
            .rows(
                "SELECT name FROM system.databases \
                  WHERE name NOT IN ('system', 'INFORMATION_SCHEMA', 'information_schema') ORDER BY name",
            )
            .await?
            .into_iter()
            .filter_map(|row| row.into_iter().next().flatten())
            .collect())
    }

    pub async fn schemas(&self) -> Result<Vec<String>, String> {
        Ok(Vec::new())
    }

    pub async fn objects(&self, schema: &str) -> Result<Vec<Object>, String> {
        let db = self.database_expr(schema);
        let mut objects: Vec<Object> = self
            .rows(&format!(
                "SELECT name, engine FROM system.tables \
                  WHERE database = {db} AND NOT is_temporary AND NOT startsWith(name, '.inner') ORDER BY name"
            ))
            .await?
            .into_iter()
            .map(|row| {
                let get = |i: usize| row.get(i).cloned().flatten().unwrap_or_default();
                Object {
                    kind: match get(1).as_str() {
                        "View" | "LiveView" | "WindowView" => Kind::View,
                        "MaterializedView" => Kind::MatView,
                        _ => Kind::Table,
                    },
                    name: get(0),
                    detail: String::new(),
                }
            })
            .collect();
        // `origin` is missing on old servers; functions are optional there.
        if let Ok(functions) = self
            .rows("SELECT name FROM system.functions WHERE origin = 'SQLUserDefined' ORDER BY name")
            .await
        {
            objects.extend(functions.into_iter().filter_map(|row| {
                Some(Object {
                    kind: Kind::Function,
                    name: row.into_iter().next().flatten()?,
                    detail: String::new(),
                })
            }));
        }
        objects.sort_by(|a, b| a.kind.cmp(&b.kind).then_with(|| a.name.cmp(&b.name)));
        Ok(objects)
    }

    pub async fn structure(&self, schema: &str, table: &str) -> Result<Structure, String> {
        let db = self.database_expr(schema);
        let t = lit(table);
        let columns = self
            .rows(&format!(
                "SELECT name, type, default_kind, default_expression, is_in_primary_key, comment \
                   FROM system.columns WHERE database = {db} AND table = {t} ORDER BY position"
            ))
            .await?
            .into_iter()
            .map(|row| {
                let get = |i: usize| row.get(i).cloned().flatten().unwrap_or_default();
                let data_type = get(1);
                let (kind, expression) = (get(2), get(3));
                ColumnInfo {
                    name: get(0),
                    nullable: data_type.starts_with("Nullable(") || data_type.starts_with("LowCardinality(Nullable("),
                    data_type,
                    default: if expression.is_empty() {
                        None
                    } else if kind.is_empty() || kind == "DEFAULT" {
                        Some(expression)
                    } else {
                        Some(format!("{kind} {expression}"))
                    },
                    primary_key: get(4) == "1",
                    comment: get(5),
                }
            })
            .collect();
        let indexes = self
            .rows(&format!(
                "SELECT name, expr, type, granularity FROM system.data_skipping_indices \
                  WHERE database = {db} AND table = {t} ORDER BY name"
            ))
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|row| {
                let get = |i: usize| row.get(i).cloned().flatten().unwrap_or_default();
                (get(0), format!("INDEX {} {} TYPE {} GRANULARITY {}", ident(&get(0)), get(1), get(2), get(3)))
            })
            .collect();
        let mut constraints = Vec::new();
        if let Some(row) = self
            .rows(&format!(
                "SELECT engine, partition_key, sorting_key, primary_key, sampling_key FROM system.tables \
                  WHERE database = {db} AND name = {t}"
            ))
            .await?
            .into_iter()
            .next()
        {
            for (i, label) in ["ENGINE", "PARTITION BY", "ORDER BY", "PRIMARY KEY", "SAMPLE BY"].iter().enumerate() {
                if let Some(value) = row.get(i).cloned().flatten().filter(|v| !v.is_empty()) {
                    constraints.push(((*label).to_owned(), value));
                }
            }
        }
        Ok(Structure {
            columns,
            indexes,
            constraints,
            triggers: Vec::new(),
        })
    }

    pub async fn ddl(&self, schema: &str, object: &Object) -> Result<String, String> {
        let statement = if object.kind == Kind::Function {
            self.scalar(&format!("SELECT create_query FROM system.functions WHERE name = {}", lit(&object.name)))
                .await?
        } else {
            let name = if schema.is_empty() {
                ident(&object.name)
            } else {
                format!("{}.{}", ident(schema), ident(&object.name))
            };
            self.scalar(&format!("SHOW CREATE TABLE {name}")).await?
        };
        Ok(format!("{};", statement.trim_end().trim_end_matches(';')))
    }

    /// `SET a = 1, b = 'x'` → settings sent with every later request.
    fn parse_set(statement: &str) -> Result<Vec<(String, String)>, String> {
        let body = statement.trim().trim_end_matches(';');
        let body = body.get(3..).unwrap_or("").trim();
        let mut parts = Vec::new();
        let mut current = String::new();
        let mut quoted = false;
        let mut chars = body.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '\\' if quoted => {
                    current.push(c);
                    if let Some(next) = chars.next() {
                        current.push(next);
                    }
                }
                '\'' => {
                    quoted = !quoted;
                    current.push(c);
                }
                ',' if !quoted => parts.push(std::mem::take(&mut current)),
                _ => current.push(c),
            }
        }
        parts.push(current);
        parts
            .into_iter()
            .filter(|p| !p.trim().is_empty())
            .map(|part| {
                let (name, value) = part
                    .split_once('=')
                    .ok_or_else(|| format!("Câu SET không hợp lệ: {}", part.trim()))?;
                let name = name.trim().trim_matches('`').trim_matches('"').to_owned();
                let value = value.trim();
                let value = match value.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')) {
                    Some(inner) => unescape(inner.replace("''", "'").as_bytes()).unwrap_or_default(),
                    None => value.to_owned(),
                };
                Ok((name, value))
            })
            .collect()
    }

    /// Applies `SET` / `USE` on the client after checking the server accepts them.
    async fn apply(&self, statement: &str, keyword: &str) -> Result<ResultSet, String> {
        let mut session = self.session();
        if keyword == "USE" {
            let name = statement.trim().trim_end_matches(';').get(3..).unwrap_or("").trim();
            session.database = name.trim_matches('`').trim_matches('"').to_owned();
        } else {
            for (name, value) in Self::parse_set(statement)? {
                session.settings.retain(|(n, _)| n != &name);
                session.settings.push((name, value));
            }
        }
        self.query_as("SELECT 1", 1, query_id(), &session).await?;
        *self.session.lock().unwrap_or_else(|p| p.into_inner()) = session;
        Ok(ResultSet {
            command: "OK".into(),
            ..ResultSet::default()
        })
    }

    pub async fn run(&self, sql: &str, limit: usize) -> Result<Outcome, String> {
        let statements = split::split(sql, Family::ClickHouse);
        let many = statements.len() > 1;
        let mut outcome = Outcome::default();
        for (index, statement) in statements.iter().enumerate() {
            let text = statement.text.trim().trim_end_matches(';');
            let keyword = split::keyword(text);
            let result = if keyword == "SET" || keyword == "USE" {
                self.apply(text, &keyword).await
            } else {
                self.query(text, limit).await
            };
            outcome.sets.push(result.map_err(|e| with_position(e, many, index))?);
        }
        Ok(outcome)
    }

    pub async fn more(&self, _limit: usize) -> Result<Option<ResultSet>, String> {
        Ok(None)
    }

    pub async fn finish(&self) {}

    pub fn canceller(&self) -> Cancel {
        Cancel {
            conf: self.conf.clone(),
            current: self.current.clone(),
        }
    }

    pub async fn activity(&self) -> Result<ResultSet, String> {
        let id = query_id();
        let sql = format!(
            "SELECT query_id, user, current_database AS database, round(elapsed, 1) AS elapsed, \
                    formatReadableSize(memory_usage) AS memory, read_rows, substring(query, 1, 400) AS query \
               FROM system.processes WHERE query_id != {} ORDER BY elapsed DESC",
            lit(&id)
        );
        let session = self.session();
        self.query_as(&sql, 10_000, id, &session).await
    }

    pub async fn terminate(&self, pid: &str) -> Result<(), String> {
        self.query(&format!("KILL QUERY WHERE query_id = {}", lit(pid.trim())), 100)
            .await
            .map(|_| ())
    }

    pub async fn stream(
        &self,
        sql: &str,
        sink: &mut (dyn FnMut(&[Column], Vec<Vec<Cell>>) -> Result<(), String> + Send),
    ) -> Result<u64, String> {
        let statement = sql.trim().trim_end_matches(';');
        let id = query_id();
        let session = self.session();
        *self.current.lock().unwrap_or_else(|p| p.into_inner()) = Some(id.clone());
        let _tracking = Tracking(&self.current);
        let mut response = self.send(&session, statement, &id).await?;
        let mut parser = Parser::default();
        let mut rows = Vec::new();
        let mut total = 0u64;
        let mut sent_any = false;
        let result = async {
            let mut done = false;
            while !done {
                match response.body.next().await? {
                    Some(bytes) => parser.push(&bytes, &mut rows)?,
                    None => {
                        parser.finish(&mut rows)?;
                        done = true;
                    }
                }
                while rows.len() >= STREAM_BATCH || done && !rows.is_empty() {
                    let take = rows.len().min(STREAM_BATCH);
                    let batch: Vec<Vec<Cell>> = rows.drain(..take).collect();
                    total += batch.len() as u64;
                    sent_any = true;
                    sink(&parser.columns(), batch)?;
                }
            }
            if !sent_any {
                sink(&parser.columns(), Vec::new())?;
            }
            Ok::<u64, String>(total)
        }
        .await;
        if result.is_err() {
            drop(response);
            let _ = kill(&self.conf, &id).await;
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block_on<F: std::future::Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(future)
    }

    fn parse_all(input: &[u8], piece: usize) -> Result<(Vec<Column>, Vec<Vec<Cell>>), String> {
        let mut parser = Parser::default();
        let mut rows = Vec::new();
        for chunk in input.chunks(piece) {
            parser.push(chunk, &mut rows)?;
        }
        parser.finish(&mut rows)?;
        Ok((parser.columns(), rows))
    }

    #[test]
    fn unescapes_tab_separated_fields() {
        assert_eq!(unescape(b"\\N"), None);
        assert_eq!(unescape(b"plain").unwrap(), "plain");
        assert_eq!(unescape(b"a\\tb\\nc\\\\d\\'e\\0").unwrap(), "a\tb\nc\\d'e\0");
        assert_eq!(unescape(b"\\\\N").unwrap(), "\\N");
        assert_eq!(unescape(b"").unwrap(), "");
        assert_eq!(unescape("Việt\\tNam".as_bytes()).unwrap(), "Việt\tNam");
    }

    #[test]
    fn parses_names_types_and_rows_across_chunk_boundaries() {
        let input = b"id\tname\tprice\tnote\nUInt64\tString\tNullable(Decimal(10, 2))\tLowCardinality(String)\n1\ta\\tb\t1.50\t\\N\n2\tline\\nbreak\t\\N\t\n";
        for piece in [1, 3, 7, input.len()] {
            let (columns, rows) = parse_all(input, piece).unwrap();
            assert_eq!(columns.len(), 4);
            assert_eq!(columns[0].name, "id");
            assert!(columns[0].numeric);
            assert!(!columns[1].numeric);
            assert!(columns[2].numeric);
            assert_eq!(columns[2].type_name, "Nullable(Decimal(10, 2))");
            assert!(!columns[3].numeric);
            assert_eq!(rows.len(), 2);
            assert_eq!(rows[0], vec![Some("1".into()), Some("a\tb".into()), Some("1.50".into()), None]);
            assert_eq!(rows[1], vec![Some("2".into()), Some("line\nbreak".into()), None, Some(String::new())]);
        }
    }

    #[test]
    fn empty_body_has_no_header() {
        let (columns, rows) = parse_all(b"", 10).unwrap();
        assert!(columns.is_empty() && rows.is_empty());
    }

    #[test]
    fn detects_mid_stream_exceptions() {
        let input = b"x\nUInt8\n1\nCode: 395. DB::Exception: Value passed to 'throwIf' function is non-zero. (FUNCTION_THROW_IF_VALUE_IS_NON_ZERO) (version 24.3.1.1)\n";
        let error = parse_all(input, 5).unwrap_err();
        assert!(error.starts_with("Code: 395."), "{error}");
        assert!(!error.contains("version 24"));
        let tagged = b"x\nUInt8\n1\n__exception__\nabcd\nCode: 60. DB::Exception: boom. (UNKNOWN_TABLE)\n52 abcd\n__exception__\n";
        let error = parse_all(tagged, 4).unwrap_err();
        assert!(error.contains("Code: 60. DB::Exception: boom."), "{error}");
    }

    #[test]
    fn decodes_chunked_bodies() {
        let raw: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Type: text/tab-separated-values\r\nTransfer-Encoding: chunked\r\n\
X-ClickHouse-Summary: {\"read_rows\":\"0\",\"written_rows\":\"3\"}\r\n\r\n\
6\r\nn\nUInt\r\n4;ext=1\r\n8\n7\n\r\nA\r\n8\n9\n10\n11\n\r\n0\r\nTrailer: x\r\n\r\n";
        let (status, written, body) = block_on(async {
            let mut response = Response::read(raw).await.unwrap();
            let written = response.written_rows();
            let mut all = Vec::new();
            while let Some(bytes) = response.body.next().await.unwrap() {
                all.extend(bytes);
            }
            (response.status, written, all)
        });
        assert_eq!(status, 200);
        assert_eq!(written, Some(3));
        assert_eq!(body, b"n\nUInt8\n7\n8\n9\n10\n11\n".to_vec());
        let (columns, rows) = parse_all(&body, 64).unwrap();
        assert_eq!(columns[0].type_name, "UInt8");
        assert_eq!(rows.len(), 5);
    }

    #[test]
    fn reads_content_length_and_errors() {
        let raw: &[u8] = b"HTTP/1.1 404 Not Found\r\nContent-Length: 71\r\n\r\nCode: 60. DB::Exception: Table default.x does not exist. (version 24.1)EXTRA";
        let (status, text) = block_on(async {
            let mut response = Response::read(raw).await.unwrap();
            let text = response.body.text(MAX_ERROR_BODY).await.unwrap();
            (response.status, text)
        });
        assert_eq!(status, 404);
        assert_eq!(text.len(), 71);
        assert_eq!(clean_error(&text), "Code: 60. DB::Exception: Table default.x does not exist.");

        let truncated: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nabc";
        let result = block_on(async {
            let mut response = Response::read(truncated).await.unwrap();
            response.body.text(100).await
        });
        assert!(result.is_err());

        let bad_chunk: &[u8] = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nzz\r\n";
        let result = block_on(async {
            let mut response = Response::read(bad_chunk).await.unwrap();
            response.body.text(100).await
        });
        assert!(result.is_err());

        let not_http: &[u8] = b"\x15\x03\x01\x00\x02\x02\x46\n";
        assert!(block_on(Response::read(not_http)).is_err());
    }

    #[test]
    fn helpers() {
        assert_eq!(encode("a b&c=d/é"), "a%20b%26c%3Dd%2F%C3%A9");
        let id = query_id();
        assert_eq!(id.len(), 36);
        assert_ne!(id, query_id());
        assert!(numeric("LowCardinality(Nullable(Float64))"));
        assert!(numeric("Int128") && numeric("UInt8") && numeric("Decimal(9, 2)"));
        assert!(!numeric("DateTime") && !numeric("String") && !numeric("Nullable(String)"));
        assert_eq!(
            Ch::parse_set("SET max_threads = 4, `log_comment` = 'a''b, c'").unwrap(),
            vec![("max_threads".to_owned(), "4".to_owned()), ("log_comment".to_owned(), "a'b, c".to_owned())]
        );
        assert!(Ch::parse_set("SET nonsense").is_err());
    }
}
