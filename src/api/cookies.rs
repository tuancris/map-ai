//! Cookies received from servers: parsing, matching and expiry (RFC 6265).

use serde::{Deserialize, Serialize};
use std::time::Duration;
use url::Url;

/// Oldest cookies make room beyond this.
const MOST: usize = 500;

#[derive(Clone, Default, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Cookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub path: String,
    /// Only this exact host; without it, subdomains match too.
    pub host_only: bool,
    pub secure: bool,
    pub http_only: bool,
    /// Unix seconds. None = no expiry given.
    pub expires: Option<u64>,
}

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Year, month, day of a day count since 1970-01-01.
fn civil(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(month <= 2), month, doy - (153 * mp + 2) / 5 + 1)
}

fn days(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

/// 2026-12-28T07:00:39.123Z
pub fn iso_time(time: Duration) -> String {
    let seconds = time.as_secs() as i64;
    let (y, m, d) = civil(seconds.div_euclid(86_400));
    let s = seconds.rem_euclid(86_400);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{:03}Z", s / 3600, s / 60 % 60, s % 60, time.subsec_millis())
}

/// `Wed, 21 Oct 2026 07:28:00 GMT` and its older spellings. Always GMT.
fn date(text: &str) -> Option<u64> {
    const MONTHS: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
    let (mut day, mut month, mut year, mut time) = (None, None, None, None);
    for part in text.split([' ', ',', '-']).filter(|p| !p.is_empty()) {
        if part.contains(':') {
            let mut clock = part.split(':').map(|n| n.parse::<i64>().ok());
            time = Some(clock.next()?? * 3600 + clock.next()?? * 60 + clock.next().flatten().unwrap_or(0));
        } else if let Ok(number) = part.parse::<i64>() {
            if day.is_none() && part.len() <= 2 {
                day = Some(number);
            } else {
                year.get_or_insert(match number {
                    0..=69 => number + 2000,
                    70..=99 => number + 1900,
                    n => n,
                });
            }
        } else if let Some(at) = part.get(..3).and_then(|p| MONTHS.iter().position(|m| p.eq_ignore_ascii_case(m))) {
            month = Some(at as i64 + 1);
        }
    }
    let year = year.filter(|y| (1601..=9999).contains(y))?;
    Some((days(year, month?, day?) * 86_400 + time?).max(0) as u64)
}

/// One `Set-Cookie` value received from `url`. None when it must be ignored.
pub fn parse(text: &str, url: &Url) -> Option<Cookie> {
    let host = url.host_str()?.to_ascii_lowercase();
    let mut parts = text.split(';');
    let (name, value) = parts.next()?.split_once('=')?;
    let directory = match url.path().rfind('/') {
        Some(at) if at > 0 => &url.path()[..at],
        _ => "/",
    };
    let mut cookie = Cookie {
        name: name.trim().into(),
        value: value.trim().into(),
        domain: host.clone(),
        path: directory.into(),
        host_only: true,
        ..Default::default()
    };
    let mut max_age = None;
    for part in parts {
        let (key, value) = part.split_once('=').unwrap_or((part, ""));
        let value = value.trim();
        match key.trim().to_ascii_lowercase().as_str() {
            "domain" => {
                let domain = value.trim_start_matches('.').to_ascii_lowercase();
                if domain.is_empty() || domain == host {
                    cookie.host_only &= domain.is_empty() || matches!(url.host(), Some(url::Host::Ipv4(_) | url::Host::Ipv6(_)));
                } else if matches!(url.host(), Some(url::Host::Domain(_))) && domain.contains('.') && host.ends_with(&format!(".{domain}")) {
                    cookie.domain = domain;
                    cookie.host_only = false;
                } else {
                    return None;
                }
            }
            "path" if value.starts_with('/') => cookie.path = value.into(),
            "secure" => cookie.secure = true,
            "httponly" => cookie.http_only = true,
            "max-age" => max_age = value.parse::<i64>().ok(),
            "expires" => cookie.expires = date(value),
            _ => {}
        }
    }
    if let Some(age) = max_age {
        cookie.expires = Some(if age <= 0 { 0 } else { now().saturating_add(age as u64) });
    }
    (!cookie.name.is_empty()).then_some(cookie)
}

fn alive(cookie: &Cookie) -> bool {
    cookie.expires.is_none_or(|at| at > now())
}

/// Adds or replaces; an expired cookie deletes the stored one.
pub fn store(jar: &mut Vec<Cookie>, cookie: Cookie) {
    let same = |c: &Cookie| (&c.name, &c.domain, &c.path) == (&cookie.name, &cookie.domain, &cookie.path);
    match jar.iter().position(same) {
        Some(at) if alive(&cookie) => jar[at] = cookie,
        Some(at) => {
            jar.remove(at);
        }
        None if alive(&cookie) => jar.push(cookie),
        None => {}
    }
    jar.retain(alive);
    let extra = jar.len().saturating_sub(MOST);
    jar.drain(..extra);
}

pub fn matches(cookie: &Cookie, url: &Url) -> bool {
    let Some(host) = url.host_str() else { return false };
    let host = host.to_ascii_lowercase();
    let domain = host == cookie.domain || !cookie.host_only && host.ends_with(&format!(".{}", cookie.domain));
    let path = url.path() == cookie.path
        || url.path().starts_with(&cookie.path) && (cookie.path.ends_with('/') || url.path()[cookie.path.len()..].starts_with('/'));
    let local = matches!(host.as_str(), "localhost" | "127.0.0.1" | "[::1]");
    domain && path && alive(cookie) && (!cookie.secure || url.scheme() == "https" || local)
}

/// The `Cookie` header: what the user typed plus stored cookies for `url`.
pub fn header(typed: Vec<u8>, jar: &[Cookie], url: &Url) -> Vec<u8> {
    let names: Vec<String> = String::from_utf8_lossy(&typed)
        .split(';')
        .filter_map(|part| part.split('=').next().map(|name| name.trim().to_owned()))
        .collect();
    let mut stored: Vec<&Cookie> = jar.iter().filter(|c| matches(c, url) && !names.contains(&c.name)).collect();
    stored.sort_by_key(|c| std::cmp::Reverse(c.path.len()));
    let mut out = typed;
    for cookie in stored {
        if !out.is_empty() {
            out.extend_from_slice(b"; ");
        }
        out.extend_from_slice(format!("{}={}", cookie.name, cookie.value).as_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_and_scopes_follow_the_standard() {
        assert_eq!(date("Wed, 21 Oct 2015 07:28:00 GMT"), Some(1_445_412_480));
        assert_eq!(date("Wed, 21-Oct-15 07:28:00 GMT"), Some(1_445_412_480));
        assert_eq!(date("hỏng"), None);
        assert_eq!(iso_time(Duration::from_millis(1_445_412_480_005)), "2015-10-21T07:28:00.005Z");

        let at = |text: &str| Url::parse(text).unwrap();
        let login = at("https://api.a.vn/v1/login");
        let mut jar = Vec::new();
        for text in ["sid=1=2; Domain=.a.vn; Path=/; Secure; HttpOnly", "own=x", "bad=1; Domain=b.vn", "wide=1; Domain=vn", "gone=1; Max-Age=0"] {
            if let Some(cookie) = parse(text, &login) {
                store(&mut jar, cookie);
            }
        }
        assert_eq!(jar.len(), 2);
        let sent = |url: &str, jar: &[Cookie]| String::from_utf8(header(Vec::new(), jar, &at(url))).unwrap();
        assert_eq!(sent("https://api.a.vn/v1/x", &jar), "own=x; sid=1=2");
        assert_eq!(sent("https://other.a.vn/v1/x", &jar), "sid=1=2");
        assert_eq!(sent("http://api.a.vn/v10", &jar), "");
        assert_eq!(sent("https://eviла.vn/", &jar), "");
        assert_eq!(header(b"sid=typed".to_vec(), &jar, &login), b"sid=typed; own=x");
        store(&mut jar, parse("sid=; Domain=a.vn; Path=/; Expires=Thu, 01 Jan 1970 00:00:00 GMT", &login).unwrap());
        assert_eq!(sent("https://api.a.vn/v1/x", &jar), "own=x");
    }
}
