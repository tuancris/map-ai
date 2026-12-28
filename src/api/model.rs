//! Saved requests, folders, variables and history, plus the step that turns a
//! request on screen into exactly what goes over the wire.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const METHODS: [&str; 7] = ["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"];
const HISTORY: usize = 60;
/// Requests with a larger body are sent but not copied into the history.
const HISTORY_BODY: usize = 256 * 1024;

#[derive(Clone, Default, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Pair {
    pub off: bool,
    pub key: String,
    pub value: String,
}

impl Pair {
    pub fn new(key: impl Into<String>, value: impl Into<String>) -> Self {
        Self { off: false, key: key.into(), value: value.into() }
    }

    pub fn is_blank(&self) -> bool {
        self.key.is_empty() && self.value.is_empty()
    }
}

#[derive(Clone, Default, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Field {
    pub off: bool,
    pub key: String,
    /// Text, or a file path when `file` is set.
    pub value: String,
    pub file: bool,
    /// Content type of this part (`;type=` in cURL). Empty = automatic.
    pub mime: String,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BodyKind {
    #[default]
    None,
    Raw,
    Form,
    Multipart,
    File,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Lang {
    #[default]
    Json,
    Xml,
    Text,
}

impl Lang {
    pub fn mime(self) -> &'static str {
        match self {
            Self::Json => "application/json",
            Self::Xml => "application/xml",
            Self::Text => "text/plain",
        }
    }
}

/// Every body type keeps its own content, so switching back and forth loses nothing.
#[derive(Clone, Default, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Body {
    pub kind: BodyKind,
    pub lang: Lang,
    pub text: String,
    pub form: Vec<Pair>,
    pub fields: Vec<Field>,
    pub file: String,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AuthKind {
    #[default]
    None,
    Bearer,
    Basic,
    Header,
}

#[derive(Clone, Default, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Auth {
    pub kind: AuthKind,
    pub token: String,
    pub user: String,
    pub password: String,
    pub key: String,
    pub value: String,
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Request {
    pub id: u64,
    /// Empty = named after the URL.
    pub name: String,
    pub folder: Option<u64>,
    pub method: String,
    pub url: String,
    /// Query parameters. Enabled ones mirror the URL; disabled ones live only here.
    pub params: Vec<Pair>,
    pub headers: Vec<Pair>,
    pub auth: Auth,
    pub body: Body,
    pub insecure: bool,
    pub no_redirect: bool,
    pub timeout: u32,
}

impl Default for Request {
    fn default() -> Self {
        Self {
            id: 0,
            name: String::new(),
            folder: None,
            method: "GET".into(),
            url: String::new(),
            params: Vec::new(),
            headers: Vec::new(),
            auth: Auth::default(),
            body: Body::default(),
            insecure: false,
            no_redirect: false,
            timeout: 60,
        }
    }
}

/// Byte range of the query inside `url` (without `?`), if it has one.
fn query_range(url: &str) -> Option<(usize, usize)> {
    let end = url.find('#').unwrap_or(url.len());
    url[..end].find('?').map(|q| (q + 1, end))
}

/// Escapes only what would change the structure of the query; the rest stays
/// as typed and is percent-encoded when sending.
fn query_part(text: &str, key: bool) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("%26"),
            '#' => out.push_str("%23"),
            '=' if key => out.push_str("%3D"),
            _ => out.push(c),
        }
    }
    out
}

impl Request {
    pub fn title(&self) -> String {
        if !self.name.trim().is_empty() {
            return self.name.trim().to_owned();
        }
        let url = self.url.trim();
        let url = url.split(['?', '#']).next().unwrap_or(url);
        if url.is_empty() {
            return "Request mới".into();
        }
        let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
        match rest.find('/') {
            Some(at) if rest.len() > at + 1 => rest[at..].to_owned(),
            Some(at) => rest[..at].to_owned(),
            None => rest.to_owned(),
        }
    }

    pub fn is_blank(&self) -> bool {
        Self { id: 0, folder: None, method: "GET".into(), ..self.clone() } == Self::default()
    }

    /// Same call regardless of name and place in the list.
    pub fn same_call(&self, other: &Self) -> bool {
        let bare = |r: &Self| Self { id: 0, name: String::new(), folder: None, ..r.clone() };
        bare(self) == bare(other)
    }

    /// The URL was edited: refresh the parameter table, keeping disabled rows in place.
    pub fn params_from_url(&mut self) {
        let mut fresh = query_range(&self.url)
            .map(|(a, b)| &self.url[a..b])
            .unwrap_or_default()
            .split('&')
            .filter(|part| !part.is_empty())
            .map(|part| {
                let (key, value) = part.split_once('=').unwrap_or((part, ""));
                Pair::new(key, value)
            });
        let mut merged = Vec::new();
        for old in std::mem::take(&mut self.params) {
            if old.off {
                merged.push(old);
            } else if let Some(pair) = fresh.next() {
                merged.push(pair);
            }
        }
        merged.extend(fresh);
        self.params = merged;
    }

    /// The parameter table was edited: rewrite the query in the URL.
    pub fn params_to_url(&mut self) {
        let query = self
            .params
            .iter()
            .filter(|p| !p.off && !p.is_blank())
            .map(|p| format!("{}={}", query_part(&p.key, true), query_part(&p.value, false)))
            .collect::<Vec<_>>()
            .join("&");
        let hash = self.url.find('#').unwrap_or(self.url.len());
        let start = self.url[..hash].find('?').unwrap_or(hash);
        let query = if query.is_empty() { query } else { format!("?{query}") };
        self.url.replace_range(start..hash, &query);
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|h| !h.off && h.key.trim().eq_ignore_ascii_case(name))
            .map(|h| h.value.as_str())
    }

    fn body_size(&self) -> usize {
        self.body.text.len() + self.body.form.iter().map(|p| p.value.len()).sum::<usize>()
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Folder {
    pub id: u64,
    pub name: String,
    pub closed: bool,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Past {
    /// Unix seconds.
    pub at: u64,
    /// 0 = the request failed before any response.
    pub status: u16,
    pub millis: u64,
    pub request: Request,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Library {
    pub next_id: u64,
    pub folders: Vec<Folder>,
    pub requests: Vec<Request>,
    pub open: Vec<u64>,
    pub active: Option<u64>,
    pub vars: Vec<Pair>,
    pub history: Vec<Past>,
    pub history_open: bool,
    pub show_curl: bool,
}

impl Library {
    pub fn load(path: &Path) -> Result<Self, String> {
        let mut library: Self = match std::fs::read(path) {
            Ok(data) => serde_json::from_slice(&data).map_err(|e| e.to_string())?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(e) => return Err(e.to_string()),
        };
        library.open.retain(|id| library.requests.iter().any(|r| r.id == *id));
        if library.active.is_none_or(|id| !library.open.contains(&id)) {
            library.active = library.open.last().copied();
        }
        Ok(library)
    }

    pub fn next(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    pub fn request(&self, id: u64) -> Option<&Request> {
        self.requests.iter().find(|r| r.id == id)
    }

    pub fn show(&mut self, id: u64) {
        if !self.open.contains(&id) {
            self.open.push(id);
        }
        self.active = Some(id);
    }

    /// Adds `request` to the list and opens it.
    pub fn add(&mut self, mut request: Request) -> u64 {
        request.id = self.next();
        let id = request.id;
        self.requests.push(request);
        self.show(id);
        id
    }

    pub fn close(&mut self, id: u64) {
        if let Some(at) = self.open.iter().position(|o| *o == id) {
            self.open.remove(at);
            if self.active == Some(id) {
                self.active = self.open.get(at).or(self.open.last()).copied();
            }
        }
        // An untouched request leaves nothing behind.
        self.requests.retain(|r| r.id != id || !r.is_blank());
    }

    pub fn remove(&mut self, id: u64) {
        self.close(id);
        self.requests.retain(|r| r.id != id);
    }

    pub fn remember(&mut self, request: &Request, status: u16, millis: u64) {
        if request.body_size() > HISTORY_BODY {
            return;
        }
        // Sending the same call again moves it to the top.
        self.history.retain(|past| !past.request.same_call(request));
        let at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let mut request = request.clone();
        request.folder = None;
        self.history.insert(0, Past { at, status, millis, request });
        self.history.truncate(HISTORY);
    }
}

/// `{{name}}` occurrences as (start, end, name).
pub fn placeholders(text: &str) -> Vec<(usize, usize, &str)> {
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(open) = text[from..].find("{{").map(|i| from + i) {
        let Some(close) = text[open + 2..].find("}}").map(|i| open + 2 + i) else { break };
        let name = &text[open + 2..close];
        let valid = !name.trim().is_empty()
            && name.len() <= 80
            && !name.contains(['{', '}', '"', '\n', ':', ',']);
        if valid {
            found.push((open, close + 2, name.trim()));
            from = close + 2;
        } else {
            from = open + 1;
        }
    }
    found
}

pub fn variable<'a>(vars: &'a [Pair], name: &str) -> Option<&'a str> {
    vars.iter().find(|v| !v.off && v.key.trim() == name).map(|v| v.value.as_str())
}

/// Replaces known variables; unknown ones stay as written.
pub fn expand(text: &str, vars: &[Pair]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for (start, end, name) in placeholders(text) {
        if let Some(value) = variable(vars, name) {
            out.push_str(&text[last..start]);
            out.push_str(value);
            last = end;
        }
    }
    out.push_str(&text[last..]);
    out
}

pub enum Payload {
    Empty,
    Text(String),
    Multipart(Vec<Field>),
    File(PathBuf),
}

/// A request with variables filled in and automatic headers added.
pub struct Prepared {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub payload: Payload,
    pub insecure: bool,
    pub follow: bool,
    pub timeout: u32,
}

impl Prepared {
    pub fn has(&self, name: &str) -> bool {
        self.headers.iter().any(|(key, _)| key.eq_ignore_ascii_case(name))
    }
}

/// application/x-www-form-urlencoded.
pub fn form_encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b' ' => out.push('+'),
            b'0'..=b'9' | b'A'..=b'Z' | b'a'..=b'z' | b'-' | b'_' | b'.' | b'*' => out.push(byte as char),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// None when the escapes are not valid UTF-8.
pub fn form_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = || std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok().and_then(|h| u8::from_str_radix(h, 16).ok());
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' => match hex() {
                Some(byte) => {
                    out.push(byte);
                    i += 2;
                }
                None => out.push(b'%'),
            },
            byte => out.push(byte),
        }
        i += 1;
    }
    String::from_utf8(out).ok()
}

/// Content type added when the user did not set one.
pub fn automatic_type(body: &Body) -> Option<&'static str> {
    match body.kind {
        BodyKind::None => None,
        BodyKind::Raw => Some(body.lang.mime()),
        BodyKind::Form => Some("application/x-www-form-urlencoded"),
        BodyKind::Multipart => Some("multipart/form-data"),
        BodyKind::File => Some("application/octet-stream"),
    }
}

pub fn prepare(request: &Request, vars: &[Pair]) -> Result<Prepared, String> {
    let mut url = expand(request.url.trim(), vars).trim().to_owned();
    if url.is_empty() {
        return Err("Hãy nhập địa chỉ API.".into());
    }
    if let Some((_, _, name)) = placeholders(&url).first() {
        return Err(format!("Chưa có giá trị cho biến {{{{{name}}}}}. Mở mục Biến để thêm."));
    }
    // Same default as curl and Postman.
    if !url.contains("://") {
        url.insert_str(0, "http://");
    }
    let mut headers: Vec<(String, String)> = request
        .headers
        .iter()
        .filter(|h| !h.off && !h.key.trim().is_empty())
        .map(|h| (expand(h.key.trim(), vars), expand(h.value.trim(), vars)))
        .collect();
    let has = |headers: &[(String, String)], name: &str| headers.iter().any(|(k, _)| k.eq_ignore_ascii_case(name));
    let auth = &request.auth;
    let credential = match auth.kind {
        AuthKind::None => None,
        AuthKind::Bearer => {
            let token = expand(auth.token.trim(), vars);
            (!token.is_empty()).then(|| ("Authorization".to_owned(), format!("Bearer {token}")))
        }
        AuthKind::Basic => {
            use base64::Engine;
            let pair = format!("{}:{}", expand(&auth.user, vars), expand(&auth.password, vars));
            let pair = base64::engine::general_purpose::STANDARD.encode(pair);
            Some(("Authorization".to_owned(), format!("Basic {pair}")))
        }
        AuthKind::Header => {
            let key = expand(auth.key.trim(), vars);
            (!key.is_empty()).then(|| (key, expand(auth.value.trim(), vars)))
        }
    };
    if let Some((key, value)) = credential {
        if !has(&headers, &key) {
            headers.push((key, value));
        }
    }
    let body = &request.body;
    let payload = match body.kind {
        BodyKind::None => Payload::Empty,
        BodyKind::Raw => Payload::Text(expand(&body.text, vars)),
        BodyKind::Form => Payload::Text(
            body.form
                .iter()
                .filter(|p| !p.off && !p.is_blank())
                .map(|p| format!("{}={}", form_encode(&expand(&p.key, vars)), form_encode(&expand(&p.value, vars))))
                .collect::<Vec<_>>()
                .join("&"),
        ),
        BodyKind::Multipart => Payload::Multipart(
            body.fields
                .iter()
                .filter(|f| !f.off && !f.key.is_empty())
                .map(|f| Field { key: expand(&f.key, vars), value: expand(&f.value, vars), ..f.clone() })
                .collect(),
        ),
        BodyKind::File => {
            let path = body.file.trim();
            if path.is_empty() {
                return Err("Hãy chọn tệp để gửi trong mục Body.".into());
            }
            Payload::File(PathBuf::from(path))
        }
    };
    if body.kind == BodyKind::Multipart {
        // The boundary is generated when sending; a pasted one would not match.
        headers.retain(|(key, _)| !key.eq_ignore_ascii_case("content-type"));
    } else if let Some(mime) = automatic_type(body) {
        if !has(&headers, "content-type") {
            headers.push(("Content-Type".into(), mime.into()));
        }
    }
    Ok(Prepared {
        method: request.method.trim().to_owned(),
        url,
        headers,
        payload,
        insecure: request.insecure,
        follow: !request.no_redirect,
        timeout: request.timeout.max(1),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn params_and_url_stay_in_step() {
        let mut r = Request { url: "https://a.vn/x?q=1&name=Sơn%20Hà#top".into(), ..Default::default() };
        r.params_from_url();
        assert_eq!(r.params, vec![Pair::new("q", "1"), Pair::new("name", "Sơn%20Hà")]);
        r.params[0].off = true;
        r.params.push(Pair::new("a=b", "x&y#z"));
        r.params_to_url();
        assert_eq!(r.url, "https://a.vn/x?name=Sơn%20Hà&a%3Db=x%26y%23z#top");
        // Editing the URL keeps the disabled row.
        r.url = "https://a.vn/x?name=B".into();
        r.params_from_url();
        assert_eq!(r.params.len(), 2);
        assert!(r.params[0].off);
        assert_eq!(r.params[1], Pair::new("name", "B"));
        r.params.remove(1);
        r.params_to_url();
        assert_eq!(r.url, "https://a.vn/x");
    }

    #[test]
    fn variables_fill_in_and_unknown_url_variable_is_reported() {
        let vars = vec![Pair::new("baseUrl", "https://a.vn"), Pair::new("t", "abc")];
        let mut r = Request { url: "{{baseUrl}}/x".into(), ..Default::default() };
        r.auth = Auth { kind: AuthKind::Bearer, token: "{{t}}".into(), ..Default::default() };
        r.body = Body { kind: BodyKind::Raw, text: r#"{"a":{"b":1},"c":"{{t}}","d":"{{no}}"}"#.into(), ..Default::default() };
        let p = prepare(&r, &vars).unwrap();
        assert_eq!(p.url, "https://a.vn/x");
        assert!(p.headers.contains(&("Authorization".into(), "Bearer abc".into())));
        assert!(p.headers.contains(&("Content-Type".into(), "application/json".into())));
        assert!(matches!(p.payload, Payload::Text(ref t) if t == r#"{"a":{"b":1},"c":"abc","d":"{{no}}"}"#));
        assert!(prepare(&r, &[]).err().unwrap().contains("{{baseUrl}}"));
    }

    #[test]
    fn closing_an_untouched_request_removes_it_and_history_is_unique() {
        let mut lib = Library::default();
        let a = lib.add(Request::default());
        let b = lib.add(Request { url: "http://x/y".into(), ..Default::default() });
        lib.close(a);
        assert!(lib.request(a).is_none());
        lib.close(b);
        assert!(lib.request(b).is_some());
        assert_eq!(lib.active, None);
        let r = lib.request(b).unwrap().clone();
        lib.remember(&r, 200, 5);
        lib.remember(&r, 500, 6);
        assert_eq!(lib.history.len(), 1);
        assert_eq!(lib.history[0].status, 500);
    }
}
