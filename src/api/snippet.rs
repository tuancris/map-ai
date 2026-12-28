//! The open request as code: cURL, Python or JavaScript.

use super::{
    curl::{self, Shell},
    model::{Payload, Prepared},
};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Kind {
    Bash,
    Cmd,
    Python,
    Fetch,
}

impl Kind {
    pub const ALL: [Self; 4] = [Self::Bash, Self::Cmd, Self::Python, Self::Fetch];

    pub fn label(self) -> &'static str {
        match self {
            Self::Bash => "cURL (Bash)",
            Self::Cmd => "cURL (CMD)",
            Self::Python => "Python · requests",
            Self::Fetch => "JavaScript · fetch",
        }
    }
}

/// A string literal valid in both Python and JavaScript.
fn quote(text: &str) -> String {
    serde_json::Value::from(text).to_string()
}

pub fn write(request: &Prepared, kind: Kind) -> String {
    match kind {
        Kind::Bash => curl::write(request, Shell::Bash),
        Kind::Cmd => curl::write(request, Shell::Cmd),
        Kind::Python => python(request),
        Kind::Fetch => fetch(request),
    }
}

fn headers(request: &Prepared, pad: &str) -> String {
    let lines: Vec<String> = request.headers.iter().map(|(k, v)| format!("{pad}    {}: {},\n", quote(k), quote(v))).collect();
    format!("{{\n{}{pad}}}", lines.concat())
}

fn python(request: &Prepared) -> String {
    let mut out = String::from("import requests\n\n");
    let mut args = String::new();
    if !request.headers.is_empty() {
        out.push_str(&format!("headers = {}\n", headers(request, "")));
        args.push_str("    headers=headers,\n");
    }
    match &request.payload {
        Payload::Empty => {}
        Payload::Text(text) => {
            out.push_str(&format!("payload = {}\n", quote(text)));
            args.push_str("    data=payload.encode(\"utf-8\"),\n");
        }
        Payload::File(path) => args.push_str(&format!("    data=open({}, \"rb\"),\n", quote(&path.display().to_string()))),
        Payload::Multipart(fields) => {
            out.push_str("files = [\n");
            for field in fields {
                let value = if field.file {
                    let name = std::path::Path::new(&field.value).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    format!("{}, open({}, \"rb\")", quote(&name), quote(&field.value))
                } else {
                    format!("None, {}", quote(&field.value))
                };
                let mime = if field.mime.is_empty() { String::new() } else { format!(", {}", quote(&field.mime)) };
                out.push_str(&format!("    ({}, ({value}{mime})),\n", quote(&field.key)));
            }
            out.push_str("]\n");
            args.push_str("    files=files,\n");
        }
    }
    if request.insecure {
        args.push_str("    verify=False,\n");
    }
    if !request.follow {
        args.push_str("    allow_redirects=False,\n");
    }
    format!(
        "{out}\nresponse = requests.request(\n    {},\n    {},\n{args}    timeout={},\n)\nprint(response.status_code)\nprint(response.text)\n",
        quote(&request.method),
        quote(&request.url),
        request.timeout
    )
}

fn fetch(request: &Prepared) -> String {
    let mut before = String::new();
    let mut options = format!("  method: {},\n", quote(&request.method));
    if !request.headers.is_empty() {
        options.push_str(&format!("  headers: {},\n", headers(request, "  ")));
    }
    match &request.payload {
        Payload::Empty => {}
        Payload::Text(text) => options.push_str(&format!("  body: {},\n", quote(text))),
        Payload::File(path) => {
            before.push_str(&format!("// file: tệp {} người dùng chọn từ <input type=\"file\">\n", path.display()));
            options.push_str("  body: file,\n");
        }
        Payload::Multipart(fields) => {
            before.push_str("const form = new FormData();\n");
            for field in fields {
                before.push_str(&if field.file {
                    format!("form.append({}, file); // {}\n", quote(&field.key), field.value)
                } else {
                    format!("form.append({}, {});\n", quote(&field.key), quote(&field.value))
                });
            }
            options.push_str("  body: form,\n");
        }
    }
    if !request.follow {
        options.push_str("  redirect: \"manual\",\n");
    }
    format!("{before}const response = await fetch({}, {{\n{options}}});\nconsole.log(response.status, await response.text());\n", quote(&request.url))
}

#[cfg(test)]
mod tests {
    use super::super::model::{prepare, Body, BodyKind, Field, Request};
    use super::*;

    #[test]
    fn code_carries_the_whole_request() {
        let mut request = Request { method: "PUT".into(), url: "https://a.vn/x".into(), insecure: true, no_redirect: true, ..Default::default() };
        request.body = Body { kind: BodyKind::Raw, text: "{\"t\":\"Sơn \\\"Hà\\\"\"}\n".into(), ..Default::default() };
        let python = write(&prepare(&request, &[]).unwrap(), Kind::Python);
        for part in ["\"PUT\"", "verify=False", "allow_redirects=False", "\"Content-Type\": \"application/json\"", r#"payload = "{\"t\":\"Sơn \\\"Hà\\\"\"}\n""#] {
            assert!(python.contains(part), "{part}\n{python}");
        }
        request.body.kind = BodyKind::Multipart;
        request.body.fields = vec![Field { key: "f".into(), value: "a/b.png".into(), file: true, ..Default::default() }, Field { key: "k".into(), value: "v".into(), ..Default::default() }];
        let ready = prepare(&request, &[]).unwrap();
        assert!(write(&ready, Kind::Python).contains(r#"("f", ("b.png", open("a/b.png", "rb")))"#));
        assert!(write(&ready, Kind::Fetch).contains(r#"form.append("k", "v");"#));
    }
}
