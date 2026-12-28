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
    /// Description column, never sent.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub note: String,
}

impl Pair {
    pub fn new(key: impl Into<String>, value: impl Into<String>) -> Self {
        Self { key: key.into(), value: value.into(), ..Default::default() }
    }

    pub fn is_blank(&self) -> bool {
        self.key.is_empty() && self.value.is_empty() && self.note.is_empty()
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
    Graphql,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Lang {
    #[default]
    Json,
    Xml,
    Text,
    Html,
    Javascript,
}

impl Lang {
    pub fn mime(self) -> &'static str {
        match self {
            Self::Json => "application/json",
            Self::Xml => "application/xml",
            Self::Text => "text/plain",
            Self::Html => "text/html",
            Self::Javascript => "application/javascript",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Json => "JSON",
            Self::Xml => "XML",
            Self::Text => "Text",
            Self::Html => "HTML",
            Self::Javascript => "JavaScript",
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
    /// GraphQL query and its JSON variables.
    pub query: String,
    pub variables: String,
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
    /// API key goes into the query string instead of a header.
    pub in_query: bool,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CheckKind {
    /// `200`, `2xx`, or several separated by commas.
    #[default]
    Status,
    /// Faster than `value` milliseconds.
    Time,
    /// The body contains `value`.
    Contains,
    /// JSON at `target` equals `value`; an empty `value` only requires it to exist.
    Json,
    /// Header `target` contains `value`.
    Header,
}

/// One automatic check of the response.
#[derive(Clone, Default, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Check {
    pub off: bool,
    pub kind: CheckKind,
    pub target: String,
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
    /// Neither send nor store cookies.
    pub no_cookies: bool,
    pub docs: String,
    pub checks: Vec<Check>,
    /// Variable name = path into the JSON response, saved after each success.
    pub captures: Vec<Pair>,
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
            no_cookies: false,
            docs: String::new(),
            checks: Vec::new(),
            captures: Vec::new(),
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
        let bare = |r: &Self| Self {
            id: 0,
            name: String::new(),
            folder: None,
            docs: String::new(),
            checks: Vec::new(),
            captures: Vec::new(),
            ..r.clone()
        };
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
        let live = |p: &Pair| !p.off && !(p.key.is_empty() && p.value.is_empty());
        let mut merged = Vec::new();
        for old in std::mem::take(&mut self.params) {
            if !live(&old) {
                merged.push(old);
            } else if let Some(pair) = fresh.next() {
                merged.push(Pair { note: old.note, ..pair });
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
            .filter(|p| !p.off && !(p.key.is_empty() && p.value.is_empty()))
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
        self.body.text.len() + self.body.query.len() + self.body.variables.len() + self.body.form.iter().map(|p| p.value.len()).sum::<usize>()
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Folder {
    pub id: u64,
    pub name: String,
    pub closed: bool,
    pub parent: Option<u64>,
}

/// A named set of variables, e.g. Dev and Production.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Environment {
    pub id: u64,
    pub name: String,
    pub vars: Vec<Pair>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Item {
    Request(u64),
    Folder(u64),
}

/// Where a dragged item lands.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Spot {
    /// At the end of a folder, or of the top level.
    Into(Option<u64>),
    Before(Item),
    After(Item),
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
    /// Shared by every environment.
    pub vars: Vec<Pair>,
    pub environments: Vec<Environment>,
    pub environment: Option<u64>,
    pub cookies: Vec<super::cookies::Cookie>,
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
        // Nothing may end up under a folder that does not exist or contains itself.
        let ids: Vec<u64> = library.folders.iter().map(|f| f.id).collect();
        for request in &mut library.requests {
            request.folder = request.folder.filter(|f| ids.contains(f));
        }
        for at in 0..library.folders.len() {
            let folder = &library.folders[at];
            if folder.parent.is_some_and(|p| !ids.contains(&p) || library.is_inside(p, folder.id)) {
                library.folders[at].parent = None;
            }
        }
        Ok(library)
    }

    pub fn folder(&self, id: u64) -> Option<&Folder> {
        self.folders.iter().find(|f| f.id == id)
    }

    /// Is `folder` the folder `root` itself or somewhere below it?
    pub fn is_inside(&self, folder: u64, root: u64) -> bool {
        let mut at = Some(folder);
        for _ in 0..=self.folders.len() {
            match at {
                Some(id) if id == root => return true,
                Some(id) => at = self.folder(id).and_then(|f| f.parent),
                None => return false,
            }
        }
        false
    }

    /// Names from the outermost folder down to `folder`.
    pub fn trail(&self, folder: Option<u64>) -> Vec<&str> {
        let mut names = Vec::new();
        let mut at = folder;
        while let Some(folder) = at.and_then(|id| self.folder(id)).filter(|_| names.len() <= self.folders.len()) {
            names.push(folder.name.as_str());
            at = folder.parent;
        }
        names.reverse();
        names
    }

    fn home_of(&self, item: Item) -> Option<u64> {
        match item {
            Item::Request(id) => self.request(id)?.folder,
            Item::Folder(id) => self.folder(id)?.parent,
        }
    }

    /// Moves an item. False when it cannot go there (a folder into itself).
    pub fn place(&mut self, item: Item, spot: Spot) -> bool {
        let (home, anchor) = match spot {
            Spot::Into(folder) => (folder, None),
            Spot::Before(other) | Spot::After(other) if other == item => return false,
            Spot::Before(other) => (self.home_of(other), Some((other, 0))),
            Spot::After(other) => (self.home_of(other), Some((other, 1))),
        };
        match item {
            Item::Request(id) => {
                let Some(from) = self.requests.iter().position(|r| r.id == id) else { return false };
                let mut request = self.requests.remove(from);
                request.folder = home;
                let at = match anchor {
                    Some((Item::Request(other), step)) => self.requests.iter().position(|r| r.id == other).map(|at| at + step),
                    _ => None,
                };
                self.requests.insert(at.unwrap_or(self.requests.len()), request);
            }
            Item::Folder(id) => {
                if home.is_some_and(|home| self.is_inside(home, id)) {
                    return false;
                }
                let Some(from) = self.folders.iter().position(|f| f.id == id) else { return false };
                let mut folder = self.folders.remove(from);
                folder.parent = home;
                let at = match anchor {
                    Some((Item::Folder(other), step)) => self.folders.iter().position(|f| f.id == other).map(|at| at + step),
                    _ => None,
                };
                self.folders.insert(at.unwrap_or(self.folders.len()), folder);
            }
        }
        // Show where it went.
        let mut open = home;
        while let Some(folder) = open.and_then(|id| self.folders.iter_mut().find(|f| f.id == id)) {
            folder.closed = false;
            open = folder.parent;
        }
        true
    }

    /// Variables in effect: the chosen environment first, then the shared ones.
    pub fn active_vars(&self) -> Vec<Pair> {
        let chosen = self.environments.iter().find(|e| Some(e.id) == self.environment);
        chosen.map(|e| e.vars.as_slice()).unwrap_or_default().iter().chain(&self.vars).cloned().collect()
    }

    /// Updates the variable where it is defined, else adds it to the chosen environment.
    pub fn set_variable(&mut self, name: &str, value: String) {
        let live = |v: &Pair| !v.off && v.key.trim() == name;
        let chosen = self.environments.iter_mut().find(|e| Some(e.id) == self.environment);
        let mut home = &mut self.vars;
        if let Some(chosen) = chosen {
            if chosen.vars.iter().any(live) || !home.iter().any(live) {
                home = &mut chosen.vars;
            }
        }
        match home.iter_mut().find(|v| live(v)) {
            Some(pair) => pair.value = value,
            None => home.push(Pair::new(name, value)),
        }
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

/// `{{$guid}}` and friends, new on every send.
pub fn dynamic(name: &str) -> Option<String> {
    let random = || {
        let mut bytes = [0u8; 16];
        let _ = getrandom::getrandom(&mut bytes);
        bytes
    };
    let now = || std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    Some(match name {
        "$guid" | "$randomUUID" => {
            let mut b = random();
            b[6] = b[6] & 0x0F | 0x40;
            b[8] = b[8] & 0x3F | 0x80;
            let hex: String = b.iter().map(|b| format!("{b:02x}")).collect();
            format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..])
        }
        "$timestamp" => now().as_secs().to_string(),
        "$isoTimestamp" => super::cookies::iso_time(now()),
        "$randomInt" => (u32::from_le_bytes(random()[..4].try_into().unwrap_or_default()) % 1001).to_string(),
        _ => return None,
    })
}

pub fn is_known(vars: &[Pair], name: &str) -> bool {
    variable(vars, name).is_some() || dynamic(name).is_some()
}

pub fn variable<'a>(vars: &'a [Pair], name: &str) -> Option<&'a str> {
    vars.iter().find(|v| !v.off && v.key.trim() == name).map(|v| v.value.as_str())
}

/// Replaces known variables; unknown ones stay as written.
pub fn expand(text: &str, vars: &[Pair]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for (start, end, name) in placeholders(text) {
        if let Some(value) = variable(vars, name).map(str::to_owned).or_else(|| dynamic(name)) {
            out.push_str(&text[last..start]);
            out.push_str(&value);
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
    /// None = cookies are switched off for this request.
    pub cookies: Option<Vec<super::cookies::Cookie>>,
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
        BodyKind::Graphql => Some("application/json"),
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
        AuthKind::Header if auth.in_query => {
            let key = expand(auth.key.trim(), vars);
            if !key.is_empty() {
                let hash = url.find('#').unwrap_or(url.len());
                let mark = if url[..hash].contains('?') { '&' } else { '?' };
                url.insert_str(hash, &format!("{mark}{}={}", form_encode(&key), form_encode(&expand(auth.value.trim(), vars))));
            }
            None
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
        BodyKind::Graphql => {
            let variables = expand(body.variables.trim(), vars);
            let variables = if variables.is_empty() { "{}".into() } else { variables };
            if !super::json::is_valid(&variables) {
                return Err("GraphQL Variables chưa phải JSON hợp lệ.".into());
            }
            let query = serde_json::Value::from(expand(&body.query, vars));
            Payload::Text(format!("{{\"query\":{query},\"variables\":{variables}}}"))
        }
        BodyKind::Form => Payload::Text(
            body.form
                .iter()
                .filter(|p| !p.off && !(p.key.is_empty() && p.value.is_empty()))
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
        cookies: (!request.no_cookies).then(Vec::new),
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

    #[test]
    fn items_move_between_folders_and_never_into_themselves() {
        let mut lib = Library::default();
        for (id, parent) in [(100, None), (101, Some(100)), (102, None)] {
            lib.folders.push(Folder { id, name: format!("f{id}"), closed: true, parent });
        }
        let [a, b, c] = ["a", "b", "c"].map(|n| lib.add(Request { url: n.into(), ..Default::default() }));
        let order = |lib: &Library| lib.requests.iter().map(|r| (r.id, r.folder)).collect::<Vec<_>>();
        assert!(lib.place(Item::Request(c), Spot::Before(Item::Request(a))));
        assert_eq!(order(&lib), [(c, None), (a, None), (b, None)]);
        assert!(lib.place(Item::Request(a), Spot::Into(Some(101))));
        assert_eq!(order(&lib), [(c, None), (b, None), (a, Some(101))]);
        assert!(!lib.folders[0].closed && !lib.folders[1].closed && lib.folders[2].closed);
        assert_eq!(lib.trail(Some(101)), ["f100", "f101"]);
        assert!(lib.place(Item::Request(b), Spot::After(Item::Request(a))));
        assert_eq!(order(&lib)[2], (b, Some(101)));
        assert!(!lib.place(Item::Folder(100), Spot::Into(Some(101))));
        assert!(!lib.place(Item::Folder(100), Spot::Before(Item::Folder(101))));
        assert!(!lib.place(Item::Folder(100), Spot::After(Item::Folder(100))));
        assert_eq!(lib.folders.len(), 3);
        assert!(lib.place(Item::Folder(102), Spot::Before(Item::Folder(101))));
        assert_eq!(lib.folders.iter().map(|f| (f.id, f.parent)).collect::<Vec<_>>(), [(100, None), (102, Some(100)), (101, Some(100))]);
    }

    #[test]
    fn environment_wins_and_captured_values_go_where_they_belong() {
        let mut lib = Library { vars: vec![Pair::new("host", "g"), Pair::new("only", "1")], ..Default::default() };
        lib.set_variable("token", "t0".into());
        lib.environments.push(Environment { id: 9, name: "Dev".into(), vars: vec![Pair::new("host", "dev")] });
        assert_eq!(expand("{{host}}", &lib.active_vars()), "g");
        lib.environment = Some(9);
        assert_eq!(expand("{{host}}{{only}}", &lib.active_vars()), "dev1");
        lib.set_variable("token", "t1".into());
        lib.set_variable("host", "dev2".into());
        lib.set_variable("new", "n".into());
        assert_eq!(expand("{{token}}{{host}}{{new}}", &lib.active_vars()), "t1dev2n");
        assert_eq!((lib.vars.len(), lib.environments[0].vars.len()), (3, 2));
        assert_eq!(expand("{{$guid}}", &[]).len(), 36);
    }

    #[test]
    fn graphql_and_query_keys_are_prepared() {
        let mut r = Request { url: "a.vn/x?q=1#h".into(), ..Default::default() };
        r.auth = Auth { kind: AuthKind::Header, key: "api key".into(), value: "a&b".into(), in_query: true, ..Default::default() };
        r.body = Body { kind: BodyKind::Graphql, query: "{ a(b: \"c\") }".into(), ..Default::default() };
        let p = prepare(&r, &[]).unwrap();
        assert_eq!(p.url, "http://a.vn/x?q=1&api+key=a%26b#h");
        assert!(matches!(p.payload, Payload::Text(ref t) if t == r#"{"query":"{ a(b: \"c\") }","variables":{}}"#));
        r.body.variables = "{x".into();
        assert!(prepare(&r, &[]).is_err());
    }
}
