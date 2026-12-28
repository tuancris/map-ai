//! Postman collections (v2.0 and v2.1) and environments: reading and writing.

use super::model::{Auth, AuthKind, Body, BodyKind, Environment, Field, Folder, Lang, Library, Pair, Request};
use serde_json::{json, Value};

pub enum File {
    Collection(Collection),
    Environment(Environment),
}

/// Folder ids are local to this value: 1 is the collection itself.
#[derive(Default)]
pub struct Collection {
    pub folders: Vec<Folder>,
    pub requests: Vec<Request>,
    pub vars: Vec<Pair>,
    /// Requests and folders with scripts, which cannot run here.
    pub scripts: usize,
    /// Requests whose authentication type is not supported.
    pub auths: usize,
}

pub fn looks_like(text: &str) -> bool {
    text.trim_start_matches('\u{feff}').trim_start().starts_with('{')
}

fn text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => String::new(),
        // {"content": "...", "type": "text/markdown"}
        Value::Object(map) if map.contains_key("content") => text(&map["content"]),
        other => other.to_string(),
    }
}

fn list(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

fn pairs(value: &Value) -> Vec<Pair> {
    list(value)
        .iter()
        .map(|item| Pair {
            off: item["disabled"].as_bool().unwrap_or(false) || item["enabled"].as_bool() == Some(false),
            key: text(&item["key"]),
            value: text(&item["value"]),
            note: text(&item["description"]),
        })
        .filter(|p| !p.is_blank())
        .collect()
}

pub fn read(source: &str) -> Result<File, String> {
    let root: Value = serde_json::from_str(source.trim_start_matches('\u{feff}')).map_err(|e| format!("Tệp JSON bị lỗi: {e}"))?;
    // Some exports wrap the collection once more.
    let root = if root["collection"]["item"].is_array() { &root["collection"] } else { &root };
    if root["values"].is_array() {
        let name = text(&root["name"]);
        let name = if name.is_empty() { "Postman".into() } else { name };
        return Ok(File::Environment(Environment { id: 0, name, vars: pairs(&root["values"]) }));
    }
    if !root["item"].is_array() {
        return Err(if root["requests"].is_array() {
            "Đây là collection v1. Hãy xuất lại từ Postman với định dạng Collection v2.1.".into()
        } else {
            "Đây không phải collection hay environment của Postman.".into()
        });
    }
    let mut out = Collection { vars: pairs(&root["variable"]), ..Default::default() };
    let name = text(&root["info"]["name"]);
    out.folders.push(Folder { id: 1, name: if name.is_empty() { "Postman".into() } else { name }, ..Default::default() });
    walk(&mut out, root, 1, &Value::Null, 0);
    Ok(File::Collection(out))
}

fn walk(out: &mut Collection, node: &Value, folder: u64, inherited: &Value, depth: usize) {
    let has_script = |node: &Value| {
        list(&node["event"]).iter().any(|e| match &e["script"]["exec"] {
            Value::Array(lines) => lines.iter().any(|l| l.as_str().is_some_and(|l| !l.trim().is_empty())),
            Value::String(line) => !line.trim().is_empty(),
            _ => false,
        })
    };
    out.scripts += usize::from(has_script(node));
    let auth = if node["auth"].is_object() { &node["auth"] } else { inherited };
    for item in list(&node["item"]) {
        if item["item"].is_array() {
            if depth < 40 {
                let id = out.folders.len() as u64 + 1;
                out.folders.push(Folder { id, name: text(&item["name"]), closed: true, parent: Some(folder) });
                walk(out, item, id, auth, depth + 1);
            }
            continue;
        }
        out.scripts += usize::from(has_script(item));
        let source = &item["request"];
        let mut request = Request { folder: Some(folder), name: text(&item["name"]), ..Default::default() };
        if let Some(url) = source.as_str() {
            request.url = url.into();
        } else {
            read_request(&mut request, source);
            let auth = if source["auth"].is_object() { &source["auth"] } else { auth };
            match read_auth(auth) {
                Some(auth) => request.auth = auth,
                None => out.auths += 1,
            }
        }
        request.params_from_url();
        // Disabled parameters are listed beside the URL only.
        let rows = pairs(&source["url"]["query"]);
        for pair in &mut request.params {
            if let Some(row) = rows.iter().find(|r| r.key == pair.key && !r.note.is_empty()) {
                pair.note = row.note.clone();
            }
        }
        request.params.extend(rows.into_iter().filter(|r| r.off));
        let behavior = &item["protocolProfileBehavior"];
        request.insecure = behavior["strictSSL"].as_bool() == Some(false);
        request.no_redirect = behavior["followRedirects"].as_bool() == Some(false);
        request.no_cookies = behavior["disableCookies"].as_bool() == Some(true);
        out.requests.push(request);
    }
}

fn read_request(request: &mut Request, source: &Value) {
    if let Some(method) = source["method"].as_str().filter(|m| !m.is_empty()) {
        request.method = method.into();
    }
    request.docs = text(&source["description"]);
    request.headers = pairs(&source["header"]);
    let url = &source["url"];
    request.url = match url {
        Value::String(url) => url.clone(),
        url => text(&url["raw"]),
    };
    // Path variables (/users/:id) become their value, or an ordinary variable.
    for variable in list(&url["variable"]) {
        let key = text(&variable["key"]);
        if key.is_empty() {
            continue;
        }
        let value = text(&variable["value"]);
        let value = if value.is_empty() { format!("{{{{{key}}}}}") } else { value };
        let end = request.url.find(['?', '#']).unwrap_or(request.url.len());
        let (path, rest) = request.url.split_at(end);
        let wanted = format!(":{key}");
        let path: Vec<&str> = path.split('/').map(|part| if part == wanted { value.as_str() } else { part }).collect();
        request.url = path.join("/") + rest;
    }
    let body = &source["body"];
    let mut out = Body::default();
    match body["mode"].as_str() {
        Some("raw") => {
            out.kind = BodyKind::Raw;
            out.text = text(&body["raw"]);
            let kind = request.header("content-type").unwrap_or_default().to_ascii_lowercase();
            out.lang = match body["options"]["raw"]["language"].as_str() {
                Some("json") => Lang::Json,
                Some("xml") => Lang::Xml,
                Some("html") => Lang::Html,
                Some("javascript") => Lang::Javascript,
                _ if kind.contains("json") => Lang::Json,
                _ if kind.contains("xml") => Lang::Xml,
                _ => Lang::Text,
            };
            if out.text.is_empty() {
                out.kind = BodyKind::None;
            }
        }
        Some("urlencoded") => {
            out.kind = BodyKind::Form;
            out.form = pairs(&body["urlencoded"]);
        }
        Some("formdata") => {
            out.kind = BodyKind::Multipart;
            for item in list(&body["formdata"]) {
                let file = item["type"] == "file";
                let mut field = Field {
                    off: item["disabled"].as_bool().unwrap_or(false),
                    key: text(&item["key"]),
                    value: text(&item["value"]),
                    file,
                    mime: text(&item["contentType"]),
                };
                let files = match &item["src"] {
                    Value::Array(files) if file => files.iter().map(text).collect(),
                    src if file => vec![text(src)],
                    _ => vec![std::mem::take(&mut field.value)],
                };
                out.fields.extend(files.into_iter().map(|value| Field { value, ..field.clone() }));
            }
        }
        Some("file") => {
            out.kind = BodyKind::File;
            out.file = text(&body["file"]["src"]);
        }
        Some("graphql") => {
            out.kind = BodyKind::Graphql;
            out.query = text(&body["graphql"]["query"]);
            out.variables = text(&body["graphql"]["variables"]);
        }
        _ => {}
    }
    request.body = out;
}

/// None when the type is not supported.
fn read_auth(auth: &Value) -> Option<Auth> {
    let kind = auth["type"].as_str().unwrap_or("noauth");
    // v2.1 lists key/value pairs, v2.0 uses a plain object.
    let get = |name: &str| match &auth[kind] {
        Value::Array(items) => items.iter().find(|i| i["key"] == name).map(|i| text(&i["value"])).unwrap_or_default(),
        map => text(&map[name]),
    };
    Some(match kind {
        "noauth" => Auth::default(),
        "bearer" => Auth { kind: AuthKind::Bearer, token: get("token"), ..Default::default() },
        "basic" => Auth { kind: AuthKind::Basic, user: get("username"), password: get("password"), ..Default::default() },
        "apikey" => Auth { kind: AuthKind::Header, key: get("key"), value: get("value"), in_query: get("in") == "query", ..Default::default() },
        _ => return None,
    })
}

// ---- writing ---------------------------------------------------------------

/// A v2.1 collection of one folder, or of everything.
pub fn write(library: &Library, folder: Option<u64>) -> String {
    let name = folder.and_then(|id| library.folder(id)).map_or("Map AI", |f| f.name.as_str());
    let root = json!({
        "info": { "name": name, "schema": "https://schema.getpostman.com/json/collection/v2.1.0/collection.json" },
        "item": items(library, folder),
    });
    serde_json::to_string_pretty(&root).unwrap_or_default()
}

fn items(library: &Library, folder: Option<u64>) -> Vec<Value> {
    let inside = library.folders.iter().filter(|f| f.parent == folder);
    let mut out: Vec<Value> = inside.map(|f| json!({ "name": f.name, "item": items(library, Some(f.id)) })).collect();
    let requests = library.requests.iter().filter(|r| r.folder == folder && !r.is_blank());
    out.extend(requests.map(|r| {
        json!({
            "name": r.title(),
            "protocolProfileBehavior": { "strictSSL": !r.insecure, "followRedirects": !r.no_redirect, "disableCookies": r.no_cookies },
            "request": write_request(r),
        })
    }));
    out
}

fn write_pairs(pairs: &[Pair]) -> Vec<Value> {
    let live = pairs.iter().filter(|p| !p.is_blank());
    live.map(|p| json!({ "key": p.key, "value": p.value, "description": p.note, "disabled": p.off })).collect()
}

fn write_request(r: &Request) -> Value {
    let url = r.url.trim();
    let bare = url.split(['?', '#']).next().unwrap_or(url);
    let (scheme, rest) = bare.split_once("://").map_or((None, bare), |(s, rest)| (Some(s), rest));
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let mut target = json!({ "raw": url, "host": [host] });
    if let Some(scheme) = scheme {
        target["protocol"] = scheme.into();
    }
    if !path.is_empty() {
        target["path"] = path.split('/').collect::<Vec<_>>().into();
    }
    if !r.params.is_empty() {
        target["query"] = write_pairs(&r.params).into();
    }
    let mut out = json!({ "method": r.method, "header": write_pairs(&r.headers), "url": target });
    if !r.docs.is_empty() {
        out["description"] = r.docs.as_str().into();
    }
    let entry = |key: &str, value: &str| json!({ "key": key, "value": value, "type": "string" });
    let a = &r.auth;
    out["auth"] = match a.kind {
        AuthKind::None => json!({ "type": "noauth" }),
        AuthKind::Bearer => json!({ "type": "bearer", "bearer": [entry("token", &a.token)] }),
        AuthKind::Basic => json!({ "type": "basic", "basic": [entry("username", &a.user), entry("password", &a.password)] }),
        AuthKind::Header => {
            json!({ "type": "apikey", "apikey": [entry("key", &a.key), entry("value", &a.value), entry("in", if a.in_query { "query" } else { "header" })] })
        }
    };
    let b = &r.body;
    let body = match b.kind {
        BodyKind::None => return out,
        BodyKind::Raw => json!({ "mode": "raw", "raw": b.text, "options": { "raw": { "language": b.lang.label().to_lowercase() } } }),
        BodyKind::Form => json!({ "mode": "urlencoded", "urlencoded": write_pairs(&b.form) }),
        BodyKind::Multipart => {
            let fields: Vec<Value> = b.fields.iter().map(|f| {
                let mut field = json!({ "key": f.key, "type": if f.file { "file" } else { "text" }, "disabled": f.off });
                field[if f.file { "src" } else { "value" }] = f.value.as_str().into();
                if !f.mime.is_empty() {
                    field["contentType"] = f.mime.as_str().into();
                }
                field
            }).collect();
            json!({ "mode": "formdata", "formdata": fields })
        }
        BodyKind::File => json!({ "mode": "file", "file": { "src": b.file } }),
        BodyKind::Graphql => json!({ "mode": "graphql", "graphql": { "query": b.query, "variables": b.variables } }),
    };
    out["body"] = body;
    out
}

/// Adds an imported collection to the library and returns its folder.
pub fn insert(library: &mut Library, collection: Collection) -> u64 {
    let base = library.next_id;
    let count = collection.folders.len() as u64;
    library.next_id += count;
    library.folders.extend(collection.folders.into_iter().map(|f| Folder { id: base + f.id, parent: f.parent.map(|p| base + p), ..f }));
    for mut request in collection.requests {
        request.id = library.next();
        request.folder = request.folder.map(|f| base + f);
        library.requests.push(request);
    }
    if !collection.vars.is_empty() {
        let id = library.next();
        let name = library.folder(base + 1).map(|f| f.name.clone()).unwrap_or_default();
        library.environments.push(Environment { id, name, vars: collection.vars });
        library.environment.get_or_insert(id);
    }
    base + 1
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r##"{
      "info": { "name": "Sonha API", "schema": "https://schema.getpostman.com/json/collection/v2.1.0/collection.json" },
      "auth": { "type": "bearer", "bearer": [{ "key": "token", "value": "{{token}}", "type": "string" }] },
      "variable": [{ "key": "host", "value": "https://a.vn" }],
      "event": [{ "listen": "test", "script": { "exec": [""] } }],
      "item": [
        { "name": "Danh mục", "item": [
          { "name": "Sửa hàng", "event": [{ "listen": "test", "script": { "exec": ["pm.test()"] } }],
            "request": { "method": "PUT", "header": [{ "key": "X-A", "value": "1", "disabled": true }],
              "body": { "mode": "raw", "raw": "{\"ten\":\"Vật tư\"}", "options": { "raw": { "language": "json" } } },
              "url": { "raw": "{{host}}/api/:id/x?a=1", "variable": [{ "key": "id", "value": "" }],
                "query": [{ "key": "a", "value": "1", "description": "trang" }, { "key": "b", "value": "2", "disabled": true }] },
              "description": "Ghi chú" } },
          { "name": "Sâu", "item": [{ "name": "u", "request": "http://x/y" }] } ] },
        { "name": "Tải lên", "request": { "auth": { "type": "oauth2" }, "method": "POST", "url": "https://a.vn/up",
          "body": { "mode": "formdata", "formdata": [{ "key": "f", "type": "file", "src": ["/a.png", "/b.png"] }, { "key": "t", "value": "v", "type": "text" }] } } }
      ]
    }"##;

    fn collection(text: &str) -> Collection {
        match read(text).unwrap() {
            File::Collection(c) => c,
            File::Environment(_) => panic!(),
        }
    }

    #[test]
    fn reads_nested_collections_and_writes_them_back() {
        let found = collection(SAMPLE);
        assert_eq!((found.folders.len(), found.requests.len(), found.scripts, found.auths), (3, 3, 1, 1));
        let mut library = Library { next_id: 40, ..Default::default() };
        library.folders.push(Folder { id: 7, name: "cũ".into(), ..Default::default() });
        let root = insert(&mut library, found);
        assert_eq!(library.trail(library.requests[1].folder), ["Sonha API", "Danh mục", "Sâu"]);
        let first = &library.requests[0];
        assert_eq!((first.method.as_str(), first.url.as_str()), ("PUT", "{{host}}/api/{{id}}/x?a=1"));
        assert_eq!((first.auth.token.as_str(), first.docs.as_str()), ("{{token}}", "Ghi chú"));
        assert_eq!((first.params.len(), first.params[0].note.as_str(), first.params[1].off), (2, "trang", true));
        assert_eq!(library.requests[2].body.fields.len(), 3);
        assert!(library.environment.is_some() && library.active_vars()[0].key == "host");

        let again = collection(&write(&library, Some(root)));
        let bare = |r: &Request| Request { id: 0, folder: None, ..r.clone() };
        let sort = |list: &[Request]| {
            let mut list: Vec<Request> = list.iter().map(bare).collect();
            list.sort_by(|a, b| a.title().cmp(&b.title()));
            list
        };
        let (mut a, b) = (sort(&library.requests), sort(&again.requests));
        // An unnamed URL-only request comes back with explicit defaults.
        a.iter_mut().for_each(|r| r.name = r.title());
        assert_eq!(a, b);
    }

    #[test]
    fn reads_environments_and_explains_other_files() {
        let text = r#"{"name":"Dev","values":[{"key":"a","value":"1","enabled":true},{"key":"b","value":"2","enabled":false}],"_postman_variable_scope":"environment"}"#;
        let Ok(File::Environment(e)) = read(text) else { panic!() };
        assert_eq!((e.name.as_str(), e.vars.len(), e.vars[1].off), ("Dev", 2, true));
        assert!(read(r#"{"requests":[]}"#).err().unwrap().contains("v1"));
        assert!(read("{}").is_err() && read("{x").is_err());
    }
}
