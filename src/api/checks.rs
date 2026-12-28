//! Runs after a response arrives: automatic checks, and values copied from the
//! response into variables (a login token, an id for the next call).

use super::{
    http::Reply,
    model::{Check, CheckKind, Request},
};
use serde_json::Value;

pub struct Outcome {
    pub ok: bool,
    pub text: String,
}

/// `data.items[0].token`, with an optional `$.` in front. Empty = the whole value.
pub fn lookup<'a>(root: &'a Value, path: &str) -> Option<&'a Value> {
    let path = path.trim();
    let path = path.strip_prefix('$').unwrap_or(path);
    let mut at = root;
    for step in path.split(['.', '[']).map(|s| s.trim_end_matches(']').trim_matches(['"', '\''])).filter(|s| !s.is_empty()) {
        at = match at {
            Value::Array(items) => items.get(step.parse::<usize>().ok()?)?,
            Value::Object(map) => map.get(step)?,
            _ => return None,
        };
    }
    Some(at)
}

fn plain(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

fn short(text: &str) -> String {
    let mut out: String = text.chars().take(80).collect();
    if out.len() < text.len() {
        out.push('…');
    }
    out
}

fn status_matches(status: u16, wanted: &str) -> bool {
    let status = status.to_string();
    wanted.split([',', ' ']).filter(|w| !w.is_empty()).any(|w| {
        w.len() == 3 && w.chars().zip(status.chars()).all(|(w, s)| w == s || w.eq_ignore_ascii_case(&'x'))
    })
}

fn check(check: &Check, reply: &Reply, json: Option<&Value>) -> Outcome {
    let value = check.value.trim();
    let target = check.target.trim();
    let (ok, text) = match check.kind {
        CheckKind::Status => (status_matches(reply.status, value), format!("Status là {value} (nhận {})", reply.status)),
        CheckKind::Time => {
            let took = reply.total.as_millis();
            (value.parse::<u128>().is_ok_and(|limit| took < limit), format!("Nhanh hơn {value} ms (mất {took} ms)"))
        }
        CheckKind::Contains => (reply.text.as_deref().is_some_and(|t| t.contains(&check.value)), format!("Body chứa “{}”", short(&check.value))),
        CheckKind::Json => {
            let found = json.and_then(|json| lookup(json, target)).map(plain);
            let got = found.as_deref().map_or("không có".into(), short);
            if value.is_empty() {
                (found.is_some(), format!("JSON có {target}"))
            } else {
                (found.as_deref() == Some(value), format!("JSON {target} = {} (nhận {got})", short(value)))
            }
        }
        CheckKind::Header => {
            let found = reply.headers.iter().filter(|(key, _)| key.eq_ignore_ascii_case(target)).any(|(_, v)| v.contains(value));
            (found, if value.is_empty() { format!("Có header {target}") } else { format!("Header {target} chứa “{}”", short(value)) })
        }
    };
    Outcome { ok, text }
}

/// Results to show, and the variables to set.
pub fn run(request: &Request, reply: &Reply) -> (Vec<Outcome>, Vec<(String, String)>) {
    let captures: Vec<_> = request.captures.iter().filter(|c| !c.off && !c.key.trim().is_empty()).collect();
    let checks: Vec<_> = request.checks.iter().filter(|c| !c.off).collect();
    let needed = !captures.is_empty() || checks.iter().any(|c| c.kind == CheckKind::Json);
    let json = needed.then(|| serde_json::from_str::<Value>(reply.text.as_deref()?).ok()).flatten();
    let mut outcomes: Vec<Outcome> = checks.into_iter().map(|c| check(c, reply, json.as_ref())).collect();
    let mut found = Vec::new();
    for capture in captures {
        let (name, path) = (capture.key.trim(), capture.value.trim());
        // An error page must not overwrite a good token.
        let value = json.as_ref().filter(|_| reply.status < 400).and_then(|json| lookup(json, path)).map(plain);
        outcomes.push(Outcome {
            ok: value.is_some(),
            text: match value {
                Some(_) => format!("Đã lưu {path} vào biến {name}"),
                None => format!("Không lấy được {path} cho biến {name}"),
            },
        });
        found.extend(value.map(|value| (name.to_owned(), value)));
    }
    (outcomes, found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::model::Pair;

    #[test]
    fn checks_and_captures_read_the_response() {
        let mut reply = super::super::tests::reply(r#"{"data":{"items":[{"token":"abc","n":12}]},"ok":true}"#.into());
        let test = |kind, target: &str, value: &str| Check { kind, target: target.into(), value: value.into(), off: false };
        let request = Request {
            checks: vec![
                test(CheckKind::Status, "", "404, 2xx"),
                test(CheckKind::Time, "", "2000"),
                test(CheckKind::Contains, "", "abc"),
                test(CheckKind::Json, "$.data.items[0].n", "12"),
                test(CheckKind::Json, "ok", ""),
                test(CheckKind::Header, "Content-Type", "json"),
                test(CheckKind::Status, "", "500"),
                test(CheckKind::Status, "", ""),
                test(CheckKind::Json, "data.items[5]", ""),
            ],
            captures: vec![Pair::new("token", "data.items[0].token"), Pair::new("x", "no")],
            ..Default::default()
        };
        let (outcomes, values) = run(&request, &reply);
        let ok: Vec<bool> = outcomes.iter().map(|o| o.ok).collect();
        assert_eq!(ok, [true, true, true, true, true, true, false, false, false, true, false]);
        assert_eq!(values, [("token".to_owned(), "abc".to_owned())]);
        reply.status = 401;
        assert!(run(&request, &reply).1.is_empty());
    }
}
