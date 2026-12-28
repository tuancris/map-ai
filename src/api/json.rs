//! Lossless JSON formatting and token colors. Works on the text itself, so key
//! order, big numbers and escapes stay exactly as the server sent them.

use super::model::{placeholders, Lang};
use eframe::egui::{text::LayoutJob, Color32, FontId, TextFormat};

pub fn is_valid(text: &str) -> bool {
    serde_json::from_str::<serde::de::IgnoredAny>(text).is_ok()
}

/// End of the string starting at `i` (which holds `"`).
fn string_end(bytes: &[u8], mut i: usize) -> usize {
    i += 1;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b'"' => return i + 1,
            _ => i += 1,
        }
    }
    bytes.len()
}

/// Length of an unquoted `{{name}}` at the start of `text`, else 0.
fn placeholder(text: &str) -> usize {
    if !text.starts_with("{{") {
        return 0;
    }
    let Some(close) = text.find("}}") else { return 0 };
    placeholders(&text[..close + 2]).first().filter(|p| p.0 == 0).map_or(0, |p| p.1)
}

pub fn pretty(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len() * 3 / 2);
    let mut depth = 0usize;
    let mut i = 0;
    let line = |out: &mut String, depth: usize| {
        out.push('\n');
        out.extend(std::iter::repeat_n("  ", depth));
    };
    while i < bytes.len() {
        let start = i;
        match bytes[i] {
            b' ' | b'\t' | b'\r' | b'\n' => i += 1,
            b'"' => {
                i = string_end(bytes, i);
                out.push_str(&text[start..i]);
            }
            b'{' if placeholder(&text[i..]) > 0 => {
                i += placeholder(&text[i..]);
                out.push_str(&text[start..i]);
            }
            open @ (b'{' | b'[') => {
                out.push(open as char);
                i += 1;
                while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                if matches!(bytes.get(i), Some(b'}' | b']')) {
                    out.push(bytes[i] as char);
                    i += 1;
                } else {
                    depth += 1;
                    line(&mut out, depth);
                }
            }
            close @ (b'}' | b']') => {
                depth = depth.saturating_sub(1);
                line(&mut out, depth);
                out.push(close as char);
                i += 1;
            }
            b',' => {
                out.push(',');
                line(&mut out, depth);
                i += 1;
            }
            b':' => {
                out.push_str(": ");
                i += 1;
            }
            _ => {
                while i < bytes.len() && !matches!(bytes[i], b' ' | b'\t' | b'\r' | b'\n' | b'"' | b'{' | b'}' | b'[' | b']' | b',' | b':') {
                    i += 1;
                }
                out.push_str(&text[start..i]);
            }
        }
    }
    out
}

/// Formats a request body that may contain `{{variables}}`.
pub fn beautify(text: &str) -> Result<String, String> {
    let mut plain = String::with_capacity(text.len());
    let mut last = 0;
    for (start, end, _) in placeholders(text) {
        plain.push_str(&text[last..start]);
        plain.push('0');
        last = end;
    }
    plain.push_str(&text[last..]);
    match serde_json::from_str::<serde::de::IgnoredAny>(&plain) {
        Ok(_) => Ok(pretty(text)),
        Err(e) => Err(format!("JSON chưa đúng ở dòng {}, cột {}.", e.line(), e.column())),
    }
}

struct Colors {
    plain: Color32,
    key: Color32,
    string: Color32,
    number: Color32,
    literal: Color32,
    variable: Color32,
}

fn colors(dark: bool) -> Colors {
    if dark {
        Colors {
            plain: Color32::from_rgb(200, 201, 204),
            key: Color32::from_rgb(130, 170, 255),
            string: Color32::from_rgb(163, 214, 128),
            number: Color32::from_rgb(247, 160, 118),
            literal: Color32::from_rgb(199, 146, 234),
            variable: Color32::from_rgb(255, 158, 134),
        }
    } else {
        Colors {
            plain: Color32::from_rgb(60, 62, 68),
            key: Color32::from_rgb(35, 90, 200),
            string: Color32::from_rgb(40, 120, 50),
            number: Color32::from_rgb(180, 70, 25),
            literal: Color32::from_rgb(140, 50, 175),
            variable: Color32::from_rgb(173, 65, 45),
        }
    }
}

pub fn highlight(text: &str, lang: Lang, font: FontId, dark: bool) -> LayoutJob {
    let colors = colors(dark);
    let mut job = LayoutJob::default();
    let mut put = |part: &str, color: Color32| {
        if !part.is_empty() {
            job.append(part, 0.0, TextFormat::simple(font.clone(), color));
        }
    };
    // Variables stand out inside strings too.
    let mut with_variables = |part: &str, color: Color32| {
        let mut last = 0;
        if part.contains("{{") {
            for (start, end, _) in placeholders(part) {
                put(&part[last..start], color);
                put(&part[start..end], colors.variable);
                last = end;
            }
        }
        put(&part[last..], color);
    };
    let bytes = text.as_bytes();
    let mut i = 0;
    match lang {
        Lang::Text | Lang::Javascript => with_variables(text, colors.plain),
        Lang::Xml | Lang::Html => {
            while i < bytes.len() {
                let start = i;
                if bytes[i] == b'<' {
                    i = text[i..].find('>').map_or(bytes.len(), |n| i + n + 1);
                    with_variables(&text[start..i], colors.key);
                } else {
                    i = text[i..].find('<').map_or(bytes.len(), |n| i + n);
                    with_variables(&text[start..i], colors.plain);
                }
            }
        }
        Lang::Json => {
            while i < bytes.len() {
                let start = i;
                let color = match bytes[i] {
                    b'"' => {
                        i = string_end(bytes, i);
                        while !text.is_char_boundary(i) {
                            i += 1;
                        }
                        let next = bytes[i..].iter().find(|b| !b.is_ascii_whitespace());
                        if next == Some(&b':') { colors.key } else { colors.string }
                    }
                    b'-' | b'0'..=b'9' => {
                        while i < bytes.len() && matches!(bytes[i], b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E') {
                            i += 1;
                        }
                        colors.number
                    }
                    b'a'..=b'z' | b'A'..=b'Z' => {
                        while i < bytes.len() && bytes[i].is_ascii_alphanumeric() {
                            i += 1;
                        }
                        if matches!(&text[start..i], "true" | "false" | "null") { colors.literal } else { colors.plain }
                    }
                    b'{' if placeholder(&text[i..]) > 0 => {
                        i += placeholder(&text[i..]);
                        colors.variable
                    }
                    _ => {
                        i += 1;
                        while i < bytes.len() && !matches!(bytes[i], b'"' | b'{' | b'-' | b'0'..=b'9' | b'a'..=b'z' | b'A'..=b'Z') {
                            i += 1;
                        }
                        colors.plain
                    }
                };
                with_variables(&text[start..i], color);
            }
        }
    }
    job
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formatting_keeps_order_numbers_and_escapes() {
        let source = r#"{"z":12345678901234567890.10,"a":[],"b":{ },"c":[1,{"t":"Vật tư \"x\" {,}"}],"n":null}"#;
        let out = pretty(source);
        assert_eq!(
            out,
            "{\n  \"z\": 12345678901234567890.10,\n  \"a\": [],\n  \"b\": {},\n  \"c\": [\n    1,\n    {\n      \"t\": \"Vật tư \\\"x\\\" {,}\"\n    }\n  ],\n  \"n\": null\n}"
        );
        assert_eq!(pretty(&out), out);
        assert_eq!(beautify(r#"{"id":{{id}},"n":"{{n}}"}"#).unwrap(), "{\n  \"id\": {{id}},\n  \"n\": \"{{n}}\"\n}");
        assert!(beautify("{\"a\":}").unwrap_err().contains("dòng 1"));
    }

    #[test]
    fn highlighting_never_drops_text() {
        for text in ["{\"a\": -1.5e3, \"é\": \"chưa đóng", "{{x}} \"\\", "<a b=\"1\">Hà Nội</a", "tối 😀 {{v}}", "[true,xin,null]"] {
            for lang in [Lang::Json, Lang::Xml, Lang::Text] {
                assert_eq!(highlight(text, lang, FontId::monospace(12.0), true).text, text);
            }
        }
    }
}
