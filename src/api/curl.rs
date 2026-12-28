//! cURL in and out: reads commands copied from browsers, Postman or docs
//! (bash, Windows cmd and PowerShell quoting) and writes them back.

use super::model::{form_decode, form_encode, Auth, AuthKind, Body, BodyKind, Field, Lang, Pair, Payload, Prepared, Request};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Shell {
    Bash,
    Cmd,
}

pub struct Imported {
    pub request: Request,
    /// Options that were skipped and could change the result.
    pub skipped: Vec<String>,
}

/// Does this look like a pasted cURL command?
pub fn is_curl(text: &str) -> bool {
    let text = text.trim_start().trim_start_matches("$ ");
    let word = text.split(|c: char| c.is_whitespace() || c == '^').next().unwrap_or_default();
    (word.eq_ignore_ascii_case("curl") || word.eq_ignore_ascii_case("curl.exe")) && text.len() > word.len() + 1
}

/// Removes cmd.exe caret escapes, following its own quote state.
fn strip_carets(text: &str) -> String {
    let text = text.replace("\r\n", "\n");
    let mut out = String::with_capacity(text.len());
    let mut quoted = false;
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            '^' if !quoted => match chars.next() {
                // Line continuation: the character after the newline is literal.
                Some('\n') => out.extend(chars.next()),
                Some(next) => out.push(next),
                None => {}
            },
            '"' => {
                quoted = !quoted;
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    out
}

/// Splits like the C runtime of Windows programs does.
fn windows_words(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut started = false;
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                let mut count = 1;
                while chars.next_if_eq(&'\\').is_some() {
                    count += 1;
                }
                started = true;
                if chars.peek() == Some(&'"') {
                    word.extend(std::iter::repeat_n('\\', count / 2));
                    if count % 2 == 1 {
                        chars.next();
                        word.push('"');
                    }
                } else {
                    word.extend(std::iter::repeat_n('\\', count));
                }
            }
            '"' => {
                started = true;
                if quoted && chars.next_if_eq(&'"').is_some() {
                    word.push('"');
                } else {
                    quoted = !quoted;
                }
            }
            c if c.is_whitespace() && !quoted => {
                if started {
                    words.push(std::mem::take(&mut word));
                    started = false;
                }
            }
            '|' | '>' if !quoted && !started => break,
            '&' if !quoted && chars.peek().is_none_or(|n| n.is_whitespace() || *n == '&') => break,
            _ => {
                started = true;
                word.push(c);
            }
        }
    }
    if started {
        words.push(word);
    }
    words
}

fn ansi_escape(chars: &mut std::iter::Peekable<std::str::Chars>, out: &mut Vec<u8>) {
    fn digits(chars: &mut std::iter::Peekable<std::str::Chars>, radix: u32, max: usize) -> Option<u32> {
        let mut value = None;
        for _ in 0..max {
            let Some(digit) = chars.peek().and_then(|c| c.to_digit(radix)) else { break };
            chars.next();
            value = Some(value.unwrap_or(0) * radix + digit);
        }
        value
    }
    let mut put = |c: char| out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
    let Some(c) = chars.next() else { return };
    match c {
        'n' => put('\n'),
        't' => put('\t'),
        'r' => put('\r'),
        'a' => put('\x07'),
        'b' => put('\x08'),
        'f' => put('\x0c'),
        'v' => put('\x0b'),
        'e' | 'E' => put('\x1b'),
        'x' => out.extend(digits(chars, 16, 2).map(|v| v as u8)),
        'u' | 'U' => {
            let max = if c == 'u' { 4 } else { 8 };
            let Some(mut value) = digits(chars, 16, max) else { return };
            // Browsers write emoji as a surrogate pair.
            if (0xD800..0xDC00).contains(&value) {
                let mut ahead = chars.clone();
                if ahead.next() == Some('\\') && ahead.next() == Some('u') {
                    if let Some(low) = digits(&mut ahead, 16, 4).filter(|low| (0xDC00..0xE000).contains(low)) {
                        value = 0x10000 + ((value - 0xD800) << 10) + (low - 0xDC00);
                        *chars = ahead;
                    }
                }
            }
            put(char::from_u32(value).unwrap_or('\u{FFFD}'));
        }
        '0'..='7' => {
            let first = c.to_digit(8).unwrap_or(0);
            let mut value = first;
            for _ in 0..2 {
                let Some(digit) = chars.peek().and_then(|c| c.to_digit(8)) else { break };
                chars.next();
                value = value * 8 + digit;
            }
            out.push(value as u8);
        }
        '\\' | '\'' | '"' | '?' => put(c),
        other => {
            put('\\');
            put(other);
        }
    }
}

fn bash_words(text: &str) -> Vec<String> {
    let mut words: Vec<Vec<u8>> = Vec::new();
    let mut word: Vec<u8> = Vec::new();
    let mut started = false;
    let mut chars = text.chars().peekable();
    let push = |word: &mut Vec<u8>, c: char| word.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next() {
                Some('\n') | None => {}
                Some('\r') => {
                    chars.next_if_eq(&'\n');
                }
                Some(next) => {
                    started = true;
                    push(&mut word, next);
                }
            },
            '\'' => {
                started = true;
                for c in chars.by_ref() {
                    if c == '\'' {
                        break;
                    }
                    push(&mut word, c);
                }
            }
            '$' if chars.peek() == Some(&'\'') => {
                chars.next();
                started = true;
                while let Some(c) = chars.next() {
                    match c {
                        '\'' => break,
                        '\\' => ansi_escape(&mut chars, &mut word),
                        c => push(&mut word, c),
                    }
                }
            }
            '"' => {
                started = true;
                while let Some(c) = chars.next() {
                    match c {
                        '"' => break,
                        '\\' => match chars.next() {
                            Some('\n') | None => {}
                            Some(next @ ('$' | '`' | '"' | '\\')) => push(&mut word, next),
                            Some(next) => {
                                word.push(b'\\');
                                push(&mut word, next);
                            }
                        },
                        c => push(&mut word, c),
                    }
                }
            }
            // PowerShell line continuation.
            '`' if matches!(chars.peek(), Some('\n' | '\r')) => {}
            c if c.is_whitespace() => {
                if started {
                    words.push(std::mem::take(&mut word));
                    started = false;
                }
            }
            // The rest belongs to another command (`| jq .`, `> out.json`).
            '|' | ';' | '>' => break,
            '&' if chars.peek().is_none_or(|n| n.is_whitespace() || *n == '&') => break,
            c => {
                started = true;
                push(&mut word, c);
            }
        }
    }
    if started {
        words.push(word);
    }
    words.into_iter().map(|w| String::from_utf8_lossy(&w).into_owned()).collect()
}

/// Long options that take a value and are not handled below.
const IGNORED_WITH_VALUE: &[&str] = &[
    "output", "connect-timeout", "cookie-jar", "retry", "retry-delay", "retry-max-time", "limit-rate", "max-redirs",
    "write-out", "tls-max", "ciphers", "dns-servers", "proto", "proto-redir", "proto-default", "noproxy",
    "max-filesize", "trace", "trace-ascii", "stderr", "dump-header", "expect100-timeout", "keepalive-time",
    "happy-eyeballs-timeout-ms", "local-port", "interface", "speed-limit", "speed-time", "output-dir", "parallel-max",
    "curves", "tls13-ciphers", "variable",
];
/// The same, but leaving them out may change the result, so the user is told.
const SKIPPED_WITH_VALUE: &[&str] = &[
    "proxy", "proxy-user", "proxy-header", "preproxy", "socks4", "socks5", "socks5-hostname", "cert", "cert-type", "key",
    "key-type", "pass", "cacert", "capath", "resolve", "connect-to", "config", "aws-sigv4", "unix-socket", "range",
    "time-cond", "engine", "pinnedpubkey",
];

fn long_name(short: char) -> &'static str {
    match short {
        'X' => "request",
        'H' => "header",
        'd' => "data",
        'F' => "form",
        'u' => "user",
        'A' => "user-agent",
        'e' => "referer",
        'b' => "cookie",
        'T' => "upload-file",
        'm' => "max-time",
        'k' => "insecure",
        'G' => "get",
        'I' => "head",
        'o' => "output",
        'c' => "cookie-jar",
        'w' => "write-out",
        'D' => "dump-header",
        'x' => "proxy",
        'U' => "proxy-user",
        'E' => "cert",
        'K' => "config",
        'r' => "range",
        'z' => "time-cond",
        'y' => "speed-time",
        'Y' => "speed-limit",
        _ => "",
    }
}

fn takes_value(name: &str) -> bool {
    matches!(
        name,
        "request" | "header" | "data" | "data-raw" | "data-ascii" | "data-binary" | "data-urlencode" | "json" | "form"
            | "form-string" | "user" | "user-agent" | "referer" | "cookie" | "upload-file" | "max-time" | "url"
            | "url-query" | "oauth2-bearer"
    ) || IGNORED_WITH_VALUE.contains(&name)
        || SKIPPED_WITH_VALUE.contains(&name)
}

fn form_field(spec: &str, literal: bool) -> Option<Field> {
    let (key, value) = spec.split_once('=')?;
    let mut field = Field { key: key.to_owned(), value: value.to_owned(), ..Default::default() };
    if literal {
        return Some(field);
    }
    let mut value = value;
    if let Some(at) = value.find(";type=") {
        field.mime = value[at + 6..].split(';').next().unwrap_or_default().trim().to_owned();
        value = &value[..at];
    }
    if let Some(path) = value.strip_prefix('@') {
        field.file = true;
        let path = path.split(";filename=").next().unwrap_or(path);
        value = path;
    }
    field.value = match value.strip_prefix('"').and_then(|v| v.strip_suffix('"')) {
        Some(inner) => inner.replace("\\\"", "\"").replace("\\\\", "\\"),
        None => value.to_owned(),
    };
    Some(field)
}

/// `a=1&b=2` as rows, only when nothing would be lost.
fn form_rows(data: &str) -> Option<Vec<Pair>> {
    if data.is_empty() || data.contains(['\n', '{', '<']) {
        return None;
    }
    data.split('&')
        .map(|part| {
            let (key, value) = part.split_once('=')?;
            Some(Pair::new(form_decode(key).filter(|k| !k.is_empty())?, form_decode(value)?))
        })
        .collect()
}

pub fn parse(text: &str) -> Result<Imported, String> {
    let text = text.trim().trim_start_matches("$ ");
    if !is_curl(text) {
        return Err("Nội dung này không bắt đầu bằng lệnh curl.".into());
    }
    let windows = text.contains("^\"") || text.contains("^\n") || text.contains("^\r\n");
    let words = if windows { windows_words(&strip_carets(text)) } else { bash_words(text) };

    let mut request = Request::default();
    let mut skipped = Vec::new();
    let mut method = None;
    let mut data: Vec<String> = Vec::new();
    let mut file = None;
    let mut get = false;
    let mut head = false;
    let mut upload = false;
    let mut json = false;
    let mut query: Vec<String> = Vec::new();
    let mut words = words.into_iter().skip(1);
    let mut options = true;

    while let Some(word) = words.next() {
        // One word can hold several short options: -sSLXPOST.
        let mut found: Vec<(String, Option<String>)> = Vec::new();
        if options && word == "--" {
            options = false;
            continue;
        } else if options && word.starts_with("--") {
            let name = &word[2..];
            match name.split_once('=') {
                Some((name, value)) if takes_value(name) => found.push((name.into(), Some(value.into()))),
                _ => found.push((name.into(), None)),
            }
        } else if options && word.len() > 1 && word.starts_with('-') {
            let mut rest = word[1..].chars();
            while let Some(c) = rest.next() {
                let name = long_name(c);
                if takes_value(name) {
                    let value = rest.as_str();
                    found.push((name.into(), (!value.is_empty()).then(|| value.to_owned())));
                    break;
                }
                found.push((name.into(), None));
            }
        } else {
            found.push(("url".into(), Some(word)));
        }
        for (name, value) in found {
            let value = match value {
                Some(value) => value,
                None if takes_value(&name) => words.next().ok_or_else(|| format!("Lệnh curl bị thiếu giá trị sau --{name}."))?,
                None => String::new(),
            };
            match name.as_str() {
                "url" if request.url.is_empty() => request.url = value,
                "url" => skipped.push(value),
                "request" => method = Some(value.to_ascii_uppercase()),
                "header" => {
                    if let Some((key, value)) = value.split_once(':').filter(|(key, _)| !key.is_empty()) {
                        // `Name:` tells curl to leave the header out.
                        if !value.trim().is_empty() {
                            request.headers.push(Pair::new(key.trim(), value.trim()));
                        }
                    } else if let Some(key) = value.strip_suffix(';') {
                        request.headers.push(Pair::new(key.trim(), ""));
                    }
                }
                "data" | "data-ascii" | "data-binary" if value.starts_with('@') => file = Some(value[1..].to_owned()),
                "data" | "data-ascii" | "data-binary" | "data-raw" => data.push(value),
                "json" => {
                    json = true;
                    match value.strip_prefix('@') {
                        Some(path) => file = Some(path.to_owned()),
                        None => data.push(value),
                    }
                }
                "data-urlencode" => match (value.find('='), value.find('@')) {
                    (Some(at), other) if other.is_none_or(|o| at < o) => {
                        let (key, text) = (&value[..at], form_encode(&value[at + 1..]));
                        data.push(if key.is_empty() { text } else { format!("{key}={text}") });
                    }
                    (_, Some(_)) => skipped.push(format!("--data-urlencode {value}")),
                    _ => data.push(form_encode(&value)),
                },
                "url-query" => query.push(value),
                "form" | "form-string" => {
                    if let Some(field) = form_field(&value, name == "form-string") {
                        request.body.fields.push(field);
                    }
                }
                "user" => {
                    let (user, password) = value.split_once(':').unwrap_or((&value, ""));
                    request.auth = Auth { kind: AuthKind::Basic, user: user.into(), password: password.into(), ..Default::default() };
                }
                "oauth2-bearer" => request.auth = Auth { kind: AuthKind::Bearer, token: value, ..Default::default() },
                "user-agent" => request.headers.push(Pair::new("User-Agent", value)),
                "referer" => request.headers.push(Pair::new("Referer", value)),
                "cookie" if value.contains('=') => request.headers.push(Pair::new("Cookie", value)),
                "cookie" => skipped.push(format!("--cookie {value}")),
                "upload-file" => {
                    upload = true;
                    file = Some(value);
                }
                "max-time" => {
                    if let Ok(seconds) = value.parse::<f64>() {
                        request.timeout = (seconds.ceil() as u32).clamp(1, 3600);
                    }
                }
                "insecure" => request.insecure = true,
                "get" => get = true,
                "head" => head = true,
                name if SKIPPED_WITH_VALUE.contains(&name) => skipped.push(format!("--{name}")),
                _ => {}
            }
        }
    }
    if request.url.is_empty() {
        return Err("Lệnh curl chưa có địa chỉ URL.".into());
    }
    if get {
        query.append(&mut data);
    }
    if !query.is_empty() {
        let hash = request.url.find('#').unwrap_or(request.url.len());
        let joiner = if request.url[..hash].contains('?') { '&' } else { '?' };
        request.url.insert_str(hash, &format!("{joiner}{}", query.join("&")));
    }

    let content_type = request.header("content-type").map(|v| v.trim().to_ascii_lowercase());
    let has_body = file.is_some() || !data.is_empty() || !request.body.fields.is_empty();
    if let Some(path) = file {
        if !data.is_empty() {
            skipped.push("--data".into());
        }
        request.body.kind = BodyKind::File;
        request.body.file = path;
    } else if !data.is_empty() {
        set_data(&mut request, data.join("&"), content_type.as_deref(), json);
    } else if !request.body.fields.is_empty() {
        request.body.kind = BodyKind::Multipart;
        request.headers.retain(|h| !h.key.eq_ignore_ascii_case("content-type"));
    }
    if json {
        if content_type.is_none() && request.body.kind == BodyKind::File {
            request.headers.push(Pair::new("Content-Type", "application/json"));
        }
        if request.header("accept").is_none() {
            request.headers.push(Pair::new("Accept", "application/json"));
        }
    } else if request.body.kind == BodyKind::File && content_type.is_none() && !upload {
        request.headers.push(Pair::new("Content-Type", "application/x-www-form-urlencoded"));
    }
    request.method = method.unwrap_or_else(|| {
        match (head, upload, has_body) {
            (true, ..) => "HEAD",
            (_, true, _) => "PUT",
            (_, _, true) => "POST",
            _ => "GET",
        }
        .into()
    });
    request.params_from_url();
    Ok(Imported { request, skipped })
}

/// Picks the body editor for `data`. A content type the editor adds by itself is
/// dropped from the header table so changing the body type later stays correct.
fn set_data(request: &mut Request, data: String, content_type: Option<&str>, json: bool) {
    const FORM: &str = "application/x-www-form-urlencoded";
    let mut body = Body { kind: BodyKind::Raw, lang: Lang::Text, ..Default::default() };
    let mime = content_type.map(|c| c.split(';').next().unwrap_or(c).trim().to_owned());
    match mime.as_deref() {
        None if json => body.lang = Lang::Json,
        Some(mime) if mime.ends_with("json") => body.lang = Lang::Json,
        Some(mime) if mime.ends_with("xml") => body.lang = Lang::Xml,
        None | Some(FORM) => {
            if let Some(rows) = form_rows(&data) {
                body.kind = BodyKind::Form;
                body.form = rows;
            } else if content_type.is_none() {
                // What curl itself would send.
                request.headers.push(Pair::new("Content-Type", FORM));
            }
        }
        _ => {}
    }
    if body.kind == BodyKind::Raw {
        body.text = data;
    }
    let automatic = super::model::automatic_type(&body);
    if content_type.is_some() && content_type == automatic {
        request.headers.retain(|h| !h.key.trim().eq_ignore_ascii_case("content-type"));
    }
    request.body = body;
}

fn quote(text: &str, shell: Shell) -> String {
    match shell {
        Shell::Bash => format!("'{}'", text.replace('\'', r"'\''")),
        Shell::Cmd => {
            // Quoted for the C runtime first, then every special character is
            // caret-escaped so cmd.exe passes it through untouched.
            let mut plain = String::from("\"");
            let mut slashes = 0;
            for c in text.chars() {
                match c {
                    '\\' => slashes += 1,
                    '"' => {
                        plain.extend(std::iter::repeat_n('\\', slashes * 2 + 1));
                        slashes = 0;
                    }
                    _ => {
                        plain.extend(std::iter::repeat_n('\\', slashes));
                        slashes = 0;
                    }
                }
                if c != '\\' {
                    plain.push(c);
                }
            }
            plain.extend(std::iter::repeat_n('\\', slashes * 2));
            plain.push('"');
            let mut out = String::with_capacity(plain.len() * 5 / 4);
            for c in plain.chars() {
                match c {
                    '\r' => {}
                    '\n' => out.push_str("^\n\n"),
                    '"' | '^' | '&' | '|' | '<' | '>' | '(' | ')' | '%' | '!' => {
                        out.push('^');
                        out.push(c);
                    }
                    c => out.push(c),
                }
            }
            out
        }
    }
}

pub fn write(request: &Prepared, shell: Shell) -> String {
    let q = |text: &str| quote(text, shell);
    let mut first = String::from("curl");
    if request.follow {
        first.push_str(" --location");
    }
    if request.insecure {
        first.push_str(" --insecure");
    }
    if request.url.contains(['[', ']', '{', '}']) {
        first.push_str(" --globoff");
    }
    if request.has("accept-encoding") {
        first.push_str(" --compressed");
    }
    let empty = matches!(request.payload, Payload::Empty);
    match request.method.as_str() {
        "GET" if empty => {}
        "HEAD" if empty => first.push_str(" --head"),
        method => {
            first.push_str(" --request ");
            let plain = !method.is_empty() && method.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
            first.push_str(&if plain { method.to_owned() } else { q(method) });
        }
    }
    // Spaces would end the URL on the request line.
    first.push_str(&format!(" {}", q(&request.url.replace(' ', "%20"))));
    let mut lines = vec![first];
    for (key, value) in &request.headers {
        let header = if value.is_empty() { format!("{key};") } else { format!("{key}: {value}") };
        lines.push(format!("--header {}", q(&header)));
    }
    match &request.payload {
        Payload::Empty => {}
        Payload::Text(text) => lines.push(format!("--data-raw {}", q(text))),
        Payload::File(path) => lines.push(format!("--data-binary {}", q(&format!("@{}", path.display())))),
        Payload::Multipart(fields) => {
            for field in fields {
                let mime = if field.mime.is_empty() { String::new() } else { format!(";type={}", field.mime) };
                let special = field.value.starts_with(['@', '<', '"']) || field.value.contains(';');
                let quoted = || format!("\"{}\"", field.value.replace('\\', "\\\\").replace('"', "\\\""));
                lines.push(if field.file {
                    format!("--form {}", q(&format!("{}=@{}{mime}", field.key, quoted())))
                } else if special && mime.is_empty() {
                    format!("--form-string {}", q(&format!("{}={}", field.key, field.value)))
                } else if special {
                    format!("--form {}", q(&format!("{}={}{mime}", field.key, quoted())))
                } else {
                    format!("--form {}", q(&format!("{}={}{mime}", field.key, field.value)))
                });
            }
        }
    }
    lines.join(match shell {
        Shell::Bash => " \\\n  ",
        Shell::Cmd => " ^\n  ",
    })
}

#[cfg(test)]
mod tests {
    use super::super::model::prepare;
    use super::*;

    fn read(text: &str) -> Request {
        parse(text).unwrap_or_else(|e| panic!("{e}: {text}")).request
    }

    #[test]
    fn reads_the_postman_command_with_nested_quotes() {
        let r = read(
            "curl --location --request PUT 'https://api.example.vn/api/mdm' \\\n--header 'Content-Type: application/json; charset=utf-8' \\\n--data '\"'\\''{\\\"ma\\\": \\\"200\\\", \\\"ten\\\": \\\"Vật tư/CCDC\\\"}'\\''\"'",
        );
        assert_eq!(r.method, "PUT");
        assert_eq!(r.url, "https://api.example.vn/api/mdm");
        assert_eq!(r.header("content-type"), Some("application/json; charset=utf-8"));
        assert_eq!(r.body.lang, Lang::Json);
        assert_eq!(r.body.text, r#""'{\"ma\": \"200\", \"ten\": \"Vật tư/CCDC\"}'""#);
    }

    #[test]
    fn reads_browser_commands_for_bash_and_cmd() {
        let bash = read("curl 'https://x.vn/a?b=1&c=2' \\\n  -H 'accept: */*' \\\n  -b 'sid=1; k=2' \\\n  --data-raw $'{\"t\":\"it\\'s \\u0021 \\ud83d\\ude00\\n\"}' \\\n  --compressed | jq .");
        assert_eq!(bash.method, "POST");
        assert_eq!(bash.params.len(), 2);
        assert_eq!(bash.header("cookie"), Some("sid=1; k=2"));
        assert_eq!(bash.body.text, "{\"t\":\"it's ! 😀\n\"}");

        let cmd = read("curl ^\"https://x.vn/a?b=1^&c=2^\" ^\r\n  -H ^\"content-type: application/json^\" ^\r\n  --data-raw ^\"^{^\\^\"ten^\\^\":^\\^\"H^à N^ội 100^%^\\^\"^}^\"");
        assert_eq!(cmd.url, "https://x.vn/a?b=1&c=2");
        assert_eq!(cmd.body.text, r#"{"ten":"Hà Nội 100%"}"#);
        assert!(cmd.headers.is_empty(), "the editor adds this content type itself");
        let old = read("curl \"https://x.vn\" ^\n -H \"A: b^c\"");
        assert_eq!(old.header("a"), Some("b^c"));
    }

    #[test]
    fn reads_common_options() {
        let r = read("$ curl -sSLkXPATCH -u admin:p:w -m 2.5 -HX-A:1 -H 'X-Empty;' -H 'Host:' example.com/a?x=1&y=2 -o out.json");
        assert_eq!((r.method.as_str(), r.insecure, r.timeout), ("PATCH", true, 3));
        assert_eq!((r.auth.user.as_str(), r.auth.password.as_str()), ("admin", "p:w"));
        assert_eq!(r.headers, vec![Pair::new("X-A", "1"), Pair::new("X-Empty", "")]);
        assert_eq!(r.url, "example.com/a?x=1&y=2");

        let r = read("curl -G https://x.vn/s?a=1 -d q=2 --data-urlencode 'n=Sơn Hà'");
        assert_eq!((r.method.as_str(), r.url.as_str()), ("GET", "https://x.vn/s?a=1&q=2&n=S%C6%A1n+H%C3%A0"));

        let r = read("curl https://x.vn -d a=1 -d 'b=x%20y+z'");
        assert_eq!(r.body.kind, BodyKind::Form);
        assert_eq!(r.body.form, vec![Pair::new("a", "1"), Pair::new("b", "x y z")]);

        let r = read("curl https://x.vn -F 'f=@\"C:/a b.png\";type=image/png' -F name=Tú --form-string 'at=@x'");
        assert_eq!(r.body.kind, BodyKind::Multipart);
        assert_eq!(r.body.fields[0], Field { key: "f".into(), value: "C:/a b.png".into(), file: true, mime: "image/png".into(), off: false });
        assert_eq!(r.body.fields[2].value, "@x");

        let r = read("curl --json '{\"a\":1}' https://x.vn");
        assert_eq!((r.method.as_str(), r.body.lang), ("POST", Lang::Json));
        assert_eq!(parse("curl -x http://p:1 https://x.vn").unwrap().skipped, vec!["--proxy"]);
        assert!(parse("curl -H").is_err());
        assert!(parse("curl -s").is_err());
        assert!(!is_curl("curly brace") && !is_curl("curl") && is_curl("  curl.exe -s x"));
    }

    #[test]
    fn written_commands_read_back_the_same_in_both_shells() {
        let nasty = "{\n  \"a\": \"it's 100% \\\"x\\\" ^ & | <b> C:\\\\tmp\\\\ !\",\n  \"t\": \"Tiếng Việt 😀 $HOME `id`\"\n}";
        let mut request = Request { method: "PUT".into(), url: "https://x.vn/a?q=%20x&t='1'".into(), ..Default::default() };
        request.headers = vec![Pair::new("X-Path", "C:\\dir\\"), Pair::new("X-Empty", "")];
        request.body = Body { kind: BodyKind::Raw, text: nasty.into(), ..Default::default() };
        for shell in [Shell::Bash, Shell::Cmd] {
            let text = write(&prepare(&request, &[]).unwrap(), shell);
            let back = read(&text);
            assert_eq!(back.url, request.url, "{text}");
            assert_eq!(back.method, "PUT");
            assert_eq!(back.body.text, nasty, "{text}");
            assert_eq!(back.headers, request.headers, "{text}");
        }
        request.body.kind = BodyKind::Multipart;
        request.body.fields = vec![
            Field { key: "f".into(), value: "C:\\a \"b\".png".into(), file: true, mime: "image/png".into(), off: false },
            Field { key: "s".into(), value: "@a;type=x".into(), ..Default::default() },
            Field { key: "j".into(), value: "{\"a\":1}".into(), mime: "application/json".into(), ..Default::default() },
        ];
        for shell in [Shell::Bash, Shell::Cmd] {
            let text = write(&prepare(&request, &[]).unwrap(), shell);
            assert_eq!(read(&text).body.fields, request.body.fields, "{text}");
        }
    }
}
