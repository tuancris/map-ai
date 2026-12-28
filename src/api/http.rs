//! Sends one prepared request on a worker thread and gathers the response.

use super::{
    cookies::{self, Cookie},
    model::{Field, Lang, Payload, Prepared},
};
use std::{
    io::{Read, Write},
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};
use ureq::http::{header, HeaderName, HeaderValue, Method, Request, StatusCode};

/// More than this is cut off; the app stays responsive and the user is told.
const MAX_BODY: usize = 64 * 1024 * 1024;
const MAX_REDIRECTS: usize = 10;

pub struct Reply {
    pub status: u16,
    pub reason: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// Decoded body, None when it is binary.
    pub text: Option<String>,
    /// Indented version, when the body is JSON.
    pub pretty: Option<String>,
    pub lang: Lang,
    /// Bytes received, before decompression.
    pub wire: usize,
    pub first_byte: Duration,
    pub total: Duration,
    /// Every Set-Cookie accepted on the way, oldest first.
    pub cookies: Vec<Cookie>,
    /// Set when redirects led somewhere else.
    pub final_url: Option<String>,
    /// The body is incomplete for this reason.
    pub cut: Option<String>,
}

pub struct Failure {
    pub text: String,
    /// The server certificate was rejected; sending without the check may help.
    pub certificate: bool,
    pub elapsed: Duration,
}

fn agent(insecure: bool) -> &'static ureq::Agent {
    static AGENTS: [OnceLock<ureq::Agent>; 2] = [OnceLock::new(), OnceLock::new()];
    AGENTS[insecure as usize].get_or_init(|| {
        let tls = ureq::tls::TlsConfig::builder()
            .provider(ureq::tls::TlsProvider::Rustls)
            .root_certs(ureq::tls::RootCerts::WebPki)
            .unversioned_rustls_crypto_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .disable_verification(insecure)
            .build();
        ureq::Agent::config_builder()
            .tls_config(tls)
            .http_status_as_error(false)
            .allow_non_standard_methods(true)
            // Redirects are followed here so 307/308 can repeat the body.
            .max_redirects(0)
            .max_response_header_size(256 * 1024)
            .user_agent(concat!("MapAI/", env!("CARGO_PKG_VERSION")))
            .build()
            .into()
    })
}

fn mime_for(path: &str) -> &'static str {
    let extension = path.rsplit('.').next().unwrap_or_default().to_ascii_lowercase();
    match extension.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "pdf" => "application/pdf",
        "json" => "application/json",
        "xml" => "application/xml",
        "csv" => "text/csv",
        "txt" | "log" => "text/plain",
        "html" | "htm" => "text/html",
        "zip" => "application/zip",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "mp4" => "video/mp4",
        "mp3" => "audio/mpeg",
        _ => "application/octet-stream",
    }
}

fn read_file(path: &std::path::Path) -> Result<Vec<u8>, String> {
    std::fs::read(path).map_err(|e| format!("Không đọc được tệp {}: {e}", path.display()))
}

fn multipart(fields: &[Field], boundary: &str) -> Result<Vec<u8>, String> {
    let escape = |text: &str| text.replace('"', "%22").replace('\r', "%0D").replace('\n', "%0A");
    let mut out = Vec::new();
    for field in fields {
        let _ = write!(out, "--{boundary}\r\nContent-Disposition: form-data; name=\"{}\"", escape(&field.key));
        if field.file {
            let path = std::path::Path::new(field.value.trim());
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let mime = if field.mime.is_empty() { mime_for(&name) } else { &field.mime };
            let _ = write!(out, "; filename=\"{}\"\r\nContent-Type: {mime}\r\n\r\n", escape(&name));
            out.extend(read_file(path)?);
        } else {
            if !field.mime.is_empty() {
                let _ = write!(out, "\r\nContent-Type: {}", field.mime);
            }
            let _ = write!(out, "\r\n\r\n{}", field.value);
        }
        out.extend_from_slice(b"\r\n");
    }
    let _ = write!(out, "--{boundary}--\r\n");
    Ok(out)
}

pub fn send(request: Prepared) -> Result<Reply, Failure> {
    let start = Instant::now();
    run(request, start).map_err(|(text, certificate)| Failure { text, certificate, elapsed: start.elapsed() })
}

type Problem = (String, bool);

fn plain(text: impl Into<String>) -> Problem {
    (text.into(), false)
}

fn run(request: Prepared, start: Instant) -> Result<Reply, Problem> {
    let mut url = url::Url::parse(&request.url).map_err(|e| plain(format!("Địa chỉ không hợp lệ: {e}.")))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(plain("Địa chỉ phải bắt đầu bằng http:// hoặc https://."));
    }
    let mut method = Method::from_bytes(request.method.as_bytes())
        .map_err(|_| plain(format!("Method “{}” không hợp lệ.", request.method)))?;
    let mut headers = Vec::new();
    for (key, value) in &request.headers {
        // Computed for this connection; pasted values would break the request.
        let own = ["content-length", "transfer-encoding", "connection", "accept-encoding"];
        if key.starts_with(':') || own.iter().any(|name| key.eq_ignore_ascii_case(name)) {
            continue;
        }
        let name = HeaderName::from_bytes(key.as_bytes()).map_err(|_| plain(format!("Tên header “{key}” không hợp lệ.")))?;
        let value = HeaderValue::from_bytes(value.as_bytes())
            .map_err(|_| plain(format!("Giá trị của header “{key}” chứa ký tự không hợp lệ.")))?;
        headers.push((name, value));
    }
    // Credentials in the address (http://user:pass@host) become a header.
    if !url.username().is_empty() && !headers.iter().any(|(k, _)| *k == header::AUTHORIZATION) {
        use base64::Engine;
        let decode = |text: &str| super::model::form_decode(&text.replace('+', "%2B")).unwrap_or_default();
        let pair = format!("{}:{}", decode(url.username()), decode(url.password().unwrap_or_default()));
        let pair = base64::engine::general_purpose::STANDARD.encode(pair);
        if let Ok(value) = HeaderValue::from_str(&format!("Basic {pair}")) {
            headers.push((header::AUTHORIZATION, value));
        }
    }
    let _ = url.set_username("");
    let _ = url.set_password(None);
    let mut body = match &request.payload {
        Payload::Empty => None,
        Payload::Text(text) => Some(text.clone().into_bytes()),
        Payload::File(path) => Some(read_file(path).map_err(plain)?),
        Payload::Multipart(fields) => {
            let mut random = [0u8; 12];
            let _ = getrandom::getrandom(&mut random);
            let boundary = format!("----MapAI{}", random.iter().map(|b| format!("{b:02x}")).collect::<String>());
            let bytes = multipart(fields, &boundary).map_err(plain)?;
            if let Ok(value) = HeaderValue::from_str(&format!("multipart/form-data; boundary={boundary}")) {
                headers.push((header::CONTENT_TYPE, value));
            }
            Some(bytes)
        }
    };
    let deadline = start + Duration::from_secs(request.timeout.into());
    let mut redirects = 0;
    let mut jar = request.cookies.clone();
    let mut received = Vec::new();
    let response = loop {
        let mut builder = Request::builder().method(method.clone()).uri(url.as_str());
        for (name, value) in headers.iter().filter(|(name, _)| *name != header::COOKIE) {
            builder = builder.header(name, value);
        }
        // Typed cookies win over stored ones of the same name.
        let typed = headers.iter().filter(|(name, _)| *name == header::COOKIE).map(|(_, value)| value.as_bytes());
        let typed = typed.collect::<Vec<_>>().join(&b"; "[..]);
        let cookie = cookies::header(typed, jar.as_deref().unwrap_or_default(), &url);
        if let Some(value) = HeaderValue::from_bytes(&cookie).ok().filter(|_| !cookie.is_empty()) {
            builder = builder.header(header::COOKIE, value);
        }
        if !headers.iter().any(|(name, _)| *name == header::ACCEPT) {
            builder = builder.header(header::ACCEPT, "*/*");
        }
        builder = builder.header(header::ACCEPT_ENCODING, "gzip, deflate");
        let left = deadline.saturating_duration_since(Instant::now()).max(Duration::from_millis(1));
        let result = match body.as_ref() {
            Some(bytes) => execute(builder.body(bytes.as_slice()), request.insecure, left),
            // These methods announce an empty body instead of none at all.
            None if matches!(method, Method::POST | Method::PUT | Method::PATCH) => {
                execute(builder.body(&[][..]), request.insecure, left)
            }
            None => execute(builder.body(()), request.insecure, left),
        };
        let response = result.map_err(|e| explain(&e, request.timeout))?;
        let status = response.status();
        if let Some(jar) = &mut jar {
            for value in response.headers().get_all(header::SET_COOKIE) {
                if let Some(cookie) = cookies::parse(&String::from_utf8_lossy(value.as_bytes()), &url) {
                    cookies::store(jar, cookie.clone());
                    received.push(cookie);
                }
            }
        }
        let target = matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308)
            .then(|| response.headers().get(header::LOCATION))
            .flatten()
            .and_then(|location| url.join(&String::from_utf8_lossy(location.as_bytes())).ok())
            .filter(|next| matches!(next.scheme(), "http" | "https"));
        let Some(next) = target.filter(|_| request.follow) else { break response };
        redirects += 1;
        if redirects > MAX_REDIRECTS {
            return Err(plain(format!("Máy chủ chuyển hướng quá {MAX_REDIRECTS} lần.")));
        }
        let to_get = status == StatusCode::SEE_OTHER && method != Method::HEAD
            || matches!(status.as_u16(), 301 | 302) && method == Method::POST;
        if to_get {
            method = Method::GET;
            body = None;
            headers.retain(|(name, _)| *name != header::CONTENT_TYPE);
        }
        if next.origin() != url.origin() {
            // Secrets and the explicit host belong to the first server only.
            headers.retain(|(name, _)| ![header::AUTHORIZATION, header::COOKIE, header::HOST].contains(name));
        }
        url = next;
    };

    let first_byte = start.elapsed();
    let status = response.status();
    let list: Vec<(String, String)> = response
        .headers()
        .iter()
        .map(|(name, value)| (name.to_string(), String::from_utf8_lossy(value.as_bytes()).into_owned()))
        .collect();
    let find = |name: &str| list.iter().find(|(key, _)| key == name).map(|(_, value)| value.to_ascii_lowercase());
    let mut raw = Vec::new();
    let mut cut = None;
    let mut reader = response.into_body().into_reader();
    let mut chunk = vec![0; 64 * 1024];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => raw.extend_from_slice(&chunk[..n]),
            Err(e) if raw.is_empty() => return Err((io_problem(&e, request.timeout), false)),
            Err(e) => {
                cut = Some(io_problem(&e, request.timeout));
                break;
            }
        }
        if raw.len() >= MAX_BODY {
            cut = Some(format!("Phản hồi quá lớn, chỉ giữ {} MB đầu.", MAX_BODY >> 20));
            break;
        }
    }
    let total = start.elapsed();
    let wire = raw.len();
    let body = match find("content-encoding").as_deref().map(str::trim) {
        Some("gzip" | "x-gzip") => inflate(flate2::read::MultiGzDecoder::new(&raw[..]), &mut cut),
        Some("deflate") => {
            let mut inner = None;
            let decoded = inflate(flate2::read::ZlibDecoder::new(&raw[..]), &mut inner);
            // Some servers send a bare deflate stream.
            if inner.is_some() && decoded.is_empty() {
                inflate(flate2::read::DeflateDecoder::new(&raw[..]), &mut cut)
            } else {
                cut = cut.or(inner);
                decoded
            }
        }
        _ => raw,
    };
    let kind = find("content-type").unwrap_or_default();
    let text = decode(&body, &kind);
    let pretty = text
        .as_deref()
        .filter(|text| text.trim_start().starts_with(['{', '[', '"']) || kind.contains("json"))
        .filter(|text| super::json::is_valid(text))
        .map(super::json::pretty);
    let lang = if pretty.is_some() || kind.contains("json") {
        Lang::Json
    } else if kind.contains("html") {
        Lang::Html
    } else if kind.contains("xml") || text.as_deref().is_some_and(|t| t.trim_start().starts_with('<')) {
        Lang::Xml
    } else {
        Lang::Text
    };
    Ok(Reply {
        status: status.as_u16(),
        reason: status.canonical_reason().unwrap_or_default().to_owned(),
        headers: list,
        body,
        text,
        pretty,
        lang,
        wire,
        first_byte,
        total,
        cookies: received,
        final_url: (redirects > 0).then(|| url.to_string()),
        cut,
    })
}

fn execute<B: ureq::AsSendBody>(
    request: Result<Request<B>, ureq::http::Error>,
    insecure: bool,
    left: Duration,
) -> Result<ureq::http::Response<ureq::Body>, ureq::Error> {
    use ureq::RequestExt;
    request?.with_agent(agent(insecure)).configure().timeout_global(Some(left)).run()
}

/// Keeps whatever could be decompressed.
fn inflate(mut reader: impl Read, cut: &mut Option<String>) -> Vec<u8> {
    let mut out = Vec::new();
    let mut chunk = vec![0; 64 * 1024];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => out.extend_from_slice(&chunk[..n]),
            Err(_) => {
                cut.get_or_insert_with(|| "Không giải nén được hết phản hồi.".into());
                break;
            }
        }
        if out.len() >= MAX_BODY {
            *cut = Some(format!("Phản hồi quá lớn, chỉ giữ {} MB đầu.", MAX_BODY >> 20));
            break;
        }
    }
    out
}

fn decode(body: &[u8], kind: &str) -> Option<String> {
    let charset = kind.split("charset=").nth(1).map(|c| c.split(';').next().unwrap_or(c).trim().trim_matches('"'));
    let encoding = charset.and_then(|c| encoding_rs::Encoding::for_label(c.as_bytes())).unwrap_or(encoding_rs::UTF_8);
    let media = ["image/", "audio/", "video/", "font/"].iter().any(|m| kind.starts_with(m)) && !kind.contains("svg");
    let (text, _, broken) = encoding.decode(body);
    // A character split by a cut-off body is fine; many broken ones mean binary data.
    let binary = media
        || encoding == encoding_rs::UTF_8 && body.iter().take(8192).any(|b| *b == 0)
        || broken && text.chars().take(8192).filter(|c| *c == '\u{FFFD}').count() > 8;
    (!binary).then(|| text.into_owned())
}

fn io_problem(error: &std::io::Error, timeout: u32) -> String {
    use std::io::ErrorKind::*;
    if let Some(inner) = error.get_ref().and_then(|e| e.downcast_ref::<ureq::Error>()) {
        return explain(inner, timeout).0;
    }
    let text = error.to_string();
    // Windows: 11001 host not found, 11002-11004 no answer for that name.
    if matches!(error.raw_os_error(), Some(11001..=11004)) || text.contains("lookup address") || text.contains("os error 1100") {
        return "Không tìm thấy tên miền. Kiểm tra lại địa chỉ hoặc mạng.".into();
    }
    match error.kind() {
        ConnectionRefused => "Máy chủ từ chối kết nối. Kiểm tra cổng và xem dịch vụ đã chạy chưa.".into(),
        ConnectionReset | ConnectionAborted | BrokenPipe | UnexpectedEof => "Máy chủ đã ngắt kết nối giữa chừng.".into(),
        TimedOut | WouldBlock => format!("Quá thời gian chờ ({timeout} giây)."),
        HostUnreachable | NetworkUnreachable => "Không tới được máy chủ. Kiểm tra mạng hoặc VPN.".into(),
        _ => format!("Lỗi kết nối: {error}"),
    }
}

fn explain(error: &ureq::Error, timeout: u32) -> Problem {
    let text = error.to_string();
    let lower = text.to_ascii_lowercase();
    if lower.contains("certificate") || lower.contains("unknownissuer") {
        return (format!("Chứng chỉ SSL của máy chủ không được tin cậy ({text})."), true);
    }
    plain(match error {
        ureq::Error::Timeout(_) => format!("Quá thời gian chờ ({timeout} giây). Có thể tăng trong mục Settings."),
        ureq::Error::HostNotFound => "Không tìm thấy tên miền. Kiểm tra lại địa chỉ hoặc mạng.".into(),
        ureq::Error::ConnectionFailed => "Không kết nối được tới máy chủ.".into(),
        ureq::Error::Io(e) if lower.contains("corrupt message") || lower.contains("invalidcontenttype") => {
            format!("Cổng này không dùng HTTPS. Thử lại với http:// ({e}).")
        }
        ureq::Error::Io(e) => io_problem(e, timeout),
        ureq::Error::Protocol(_) => format!("Máy chủ trả lời sai chuẩn HTTP ({text})."),
        _ => text,
    })
}

#[cfg(test)]
mod tests {
    use super::super::model::{prepare, Body, BodyKind, Pair, Request as Saved};
    use super::*;
    use std::net::TcpListener;

    /// Answers each connection with one canned response and returns what was received.
    fn server(replies: Vec<Vec<u8>>) -> (String, std::thread::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let handle = std::thread::spawn(move || {
            replies
                .into_iter()
                .map(|reply| {
                    let (mut stream, _) = listener.accept().unwrap();
                    let mut got = Vec::new();
                    let mut chunk = [0; 4096];
                    loop {
                        let n = stream.read(&mut chunk).unwrap();
                        got.extend_from_slice(&chunk[..n]);
                        let text = String::from_utf8_lossy(&got).into_owned();
                        let Some(end) = text.find("\r\n\r\n") else { continue };
                        let length = text[..end]
                            .lines()
                            .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap()))
                            .unwrap_or(0);
                        if got.len() >= end + 4 + length || n == 0 {
                            stream.write_all(&reply).unwrap();
                            return_to_client(&stream);
                            break text;
                        }
                    }
                })
                .collect()
        });
        (base, handle)
    }

    fn return_to_client(stream: &std::net::TcpStream) {
        let _ = stream.shutdown(std::net::Shutdown::Write);
    }

    fn answer(head: &str, body: &[u8]) -> Vec<u8> {
        let mut out = format!("HTTP/1.1 {head}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n", body.len()).into_bytes();
        out.extend_from_slice(body);
        out
    }

    fn call(request: &Saved) -> Result<Reply, Failure> {
        send(prepare(request, &[]).unwrap())
    }

    #[test]
    fn sends_vietnamese_json_and_reads_an_error_status() {
        let (base, handle) = server(vec![answer("500 Internal Server Error\r\nContent-Type: application/json", r#"{"lỗi":"Hỏng","id":12345678901234567890}"#.as_bytes())]);
        let request = Saved {
            method: "PUT".into(),
            url: format!("{base}/api/hà nội?q=sơn hà"),
            headers: vec![Pair::new("X-Tên", "a")],
            body: Body { kind: BodyKind::Raw, text: r#"{"ten":"Vật tư"}"#.into(), ..Default::default() },
            ..Default::default()
        };
        assert!(call(&request).err().unwrap().text.contains("X-Tên"));
        let request = Saved { headers: vec![Pair::new("X-Note", "Sơn Hà"), Pair::new("Content-Length", "3")], ..request };
        let reply = call(&request).unwrap_or_else(|e| panic!("{}", e.text));
        assert_eq!((reply.status, reply.lang), (500, Lang::Json));
        assert_eq!(reply.pretty.as_deref(), Some("{\n  \"lỗi\": \"Hỏng\",\n  \"id\": 12345678901234567890\n}"));
        let got = handle.join().unwrap().remove(0);
        assert!(got.starts_with("PUT /api/h%C3%A0%20n%E1%BB%99i?q=s%C6%A1n%20h%C3%A0 HTTP/1.1\r\n"), "{got}");
        assert!(got.contains("content-type: application/json\r\n") && got.contains("x-note: Sơn Hà\r\n"), "{got}");
        assert_eq!(got.to_ascii_lowercase().matches("content-length:").count(), 1);
        assert!(got.ends_with(r#"{"ten":"Vật tư"}"#));
    }

    #[test]
    fn get_can_carry_a_body_and_empty_post_has_a_length() {
        let (base, handle) = server(vec![answer("204 No Content", b""), answer("200 OK", b"ok"), answer("200 OK", b"")]);
        let mut request = Saved { url: base.clone(), ..Default::default() };
        request.body = Body { kind: BodyKind::Raw, text: "{}".into(), ..Default::default() };
        assert_eq!(call(&request).ok().unwrap().status, 204);
        request = Saved { method: "POST".into(), url: base.clone(), ..Default::default() };
        assert_eq!(call(&request).ok().unwrap().text.as_deref(), Some("ok"));
        request.method = "PURGE".into();
        assert_eq!(call(&request).ok().unwrap().status, 200);
        let got = handle.join().unwrap();
        assert!(got[0].starts_with("GET / ") && got[0].ends_with("\r\n\r\n{}"), "{}", got[0]);
        assert!(got[1].to_ascii_lowercase().contains("content-length: 0"), "{}", got[1]);
        assert!(!got[1].to_ascii_lowercase().contains("chunked"));
        assert!(got[2].starts_with("PURGE / "));
    }

    #[test]
    fn redirects_repeat_or_drop_the_body_and_gzip_is_decoded() {
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all("Xin chào".as_bytes()).unwrap();
        let (base, handle) = server(vec![
            answer("307 Temporary Redirect\r\nLocation: /two", b""),
            answer("302 Found\r\nLocation: /three", b""),
            answer("200 OK\r\nContent-Encoding: gzip\r\nContent-Type: text/plain", &gz.finish().unwrap()),
        ]);
        let mut request = Saved { method: "POST".into(), url: format!("{base}/one"), ..Default::default() };
        request.body = Body { kind: BodyKind::Form, form: vec![Pair::new("a b", "1&2")], ..Default::default() };
        let reply = call(&request).unwrap_or_else(|e| panic!("{}", e.text));
        assert_eq!(reply.text.as_deref(), Some("Xin chào"));
        assert_eq!(reply.final_url, Some(format!("{base}/three")));
        let got = handle.join().unwrap();
        assert!(got[1].starts_with("POST /two") && got[1].ends_with("a+b=1%262"));
        assert!(got[2].starts_with("GET /three") && !got[2].contains("content-type"));
    }

    #[test]
    fn multipart_uploads_files_and_problems_are_readable() {
        let path = std::env::temp_dir().join(format!("mapai-api-{}.txt", std::process::id()));
        std::fs::write(&path, "nội dung").unwrap();
        let (base, handle) = server(vec![answer("200 OK", &[0, 159, 146, 150])]);
        let mut request = Saved { method: "POST".into(), url: base, ..Default::default() };
        request.body.kind = BodyKind::Multipart;
        request.body.fields = vec![
            Field { key: "ten".into(), value: "Tú".into(), ..Default::default() },
            Field { key: "tep".into(), value: path.display().to_string(), file: true, ..Default::default() },
        ];
        let reply = call(&request).unwrap_or_else(|e| panic!("{}", e.text));
        assert!(reply.text.is_none() && reply.body.len() == 4);
        let got = handle.join().unwrap().remove(0);
        assert!(got.contains("name=\"ten\"\r\n\r\nTú\r\n"), "{got}");
        assert!(got.contains("Content-Type: text/plain\r\n\r\nnội dung\r\n"), "{got}");
        std::fs::remove_file(&path).unwrap();
        assert!(call(&request).err().unwrap().text.contains("Không đọc được tệp"));
        // Nothing listens there any more.
        request.body.kind = BodyKind::None;
        let failure = call(&request).err().unwrap();
        assert!(failure.text.contains("từ chối"), "{}", failure.text);
        request.url = "ftp://x".into();
        assert!(call(&request).is_err());
    }

    #[test]
    fn cookies_survive_redirects_and_can_be_switched_off() {
        let (base, handle) = server(vec![
            answer("302 Found\r\nLocation: /home\r\nSet-Cookie: sid=abc; Path=/; HttpOnly", b""),
            answer("200 OK\r\nSet-Cookie: x=1", b"ok"),
            answer("200 OK\r\nSet-Cookie: x=1", b"ok"),
        ]);
        let mut request = Saved { url: format!("{base}/login"), headers: vec![Pair::new("Cookie", "a=1")], ..Default::default() };
        let reply = call(&request).unwrap_or_else(|e| panic!("{}", e.text));
        assert_eq!(reply.cookies.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["sid", "x"]);
        request.no_cookies = true;
        assert!(call(&request).unwrap_or_else(|e| panic!("{}", e.text)).cookies.is_empty());
        let got = handle.join().unwrap();
        assert!(got[0].contains("cookie: a=1\r\n"), "{}", got[0]);
        assert!(got[1].contains("cookie: a=1; sid=abc\r\n"), "{}", got[1]);
    }

    /// Real network: `cargo test api::http -- --ignored`.
    #[test]
    #[ignore]
    fn live_https_and_bad_certificate() {
        let mut request = Saved { url: "https://api.github.com/zen".into(), ..Default::default() };
        let reply = call(&request).unwrap_or_else(|e| panic!("{}", e.text));
        assert_eq!(reply.status, 200);
        request.url = "https://self-signed.badssl.com/".into();
        let failure = call(&request).err().unwrap();
        assert!(failure.certificate, "{}", failure.text);
        request.insecure = true;
        assert_eq!(call(&request).unwrap_or_else(|e| panic!("{}", e.text)).status, 200);
        request.url = "https://khong-ton-tai.invalid/".into();
        assert!(call(&request).err().unwrap().text.contains("tên miền"));
    }
}
