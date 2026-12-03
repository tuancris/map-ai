//! Splits a SQL script into statements without parsing it: quotes, comments,
//! PostgreSQL dollar quoting and SQL Server `GO` lines are respected, so a
//! function body full of semicolons stays one statement.

use super::Family;

/// A statement and its byte range in the script.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Statement {
    pub start: usize,
    pub end: usize,
    pub text: String,
}

pub fn split(script: &str, family: Family) -> Vec<Statement> {
    let bytes = script.as_bytes();
    let mut statements = Vec::new();
    let mut start = 0;
    let mut i = 0;
    let push = |statements: &mut Vec<Statement>, from: usize, to: usize| {
        let text = script[from..to].trim();
        if !text.is_empty() && !only_comments(text) {
            let offset = script[from..to].find(text).unwrap_or(0);
            statements.push(Statement {
                start: from + offset,
                end: from + offset + text.len(),
                text: text.to_owned(),
            });
        }
    };
    while i < bytes.len() {
        let c = bytes[i];
        match c {
            b'\'' | b'"' | b'`' => {
                let quote = c;
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'\\' && family == Family::MySql && quote != b'`' {
                        i += 2;
                        continue;
                    }
                    if bytes[i] == quote {
                        if i + 1 < bytes.len() && bytes[i + 1] == quote {
                            i += 2;
                            continue;
                        }
                        break;
                    }
                    i += 1;
                }
                i += 1;
            }
            b'[' if family == Family::SqlServer => {
                while i < bytes.len() && bytes[i] != b']' {
                    i += 1;
                }
                i += 1;
            }
            b'-' if bytes.get(i + 1) == Some(&b'-') => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'#' if family == Family::MySql => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i += 2;
                let mut depth = 1;
                while i < bytes.len() && depth > 0 {
                    if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') && family == Family::Postgres {
                        depth += 1;
                        i += 2;
                    } else if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
                        depth -= 1;
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
            }
            b'$' if family == Family::Postgres => {
                // $tag$ … $tag$ (tag may be empty). `$1` parameters are not tags.
                let tag_end = script[i + 1..]
                    .find(|ch: char| !(ch.is_alphanumeric() || ch == '_'))
                    .map(|n| i + 1 + n);
                match tag_end {
                    Some(end)
                        if bytes.get(end) == Some(&b'$')
                            && !bytes.get(i + 1).is_some_and(|b| b.is_ascii_digit()) =>
                    {
                        let tag = &script[i..=end];
                        match script[end + 1..].find(tag) {
                            Some(close) => i = end + 1 + close + tag.len(),
                            None => i = bytes.len(),
                        }
                    }
                    _ => i += 1,
                }
            }
            b';' => {
                push(&mut statements, start, i);
                i += 1;
                start = i;
            }
            b'\n' if family == Family::SqlServer => {
                // A line holding only GO ends a batch.
                let line_end = script[i + 1..].find('\n').map(|n| i + 1 + n).unwrap_or(bytes.len());
                if script[i + 1..line_end].trim().eq_ignore_ascii_case("go") {
                    push(&mut statements, start, i);
                    i = line_end;
                    start = i;
                } else {
                    i += 1;
                }
            }
            _ => i += 1,
        }
    }
    push(&mut statements, start, bytes.len().min(script.len()));
    statements
}

fn only_comments(text: &str) -> bool {
    text.lines().all(|line| {
        let line = line.trim();
        line.is_empty() || line.starts_with("--")
    }) && !text.contains("/*")
}

/// The statement under the cursor (or the one just before it).
pub fn at_cursor(script: &str, cursor: usize, family: Family) -> Option<Statement> {
    let statements = split(script, family);
    statements
        .iter()
        .find(|s| cursor >= s.start && cursor <= s.end + 1)
        .or_else(|| statements.iter().rev().find(|s| s.end <= cursor))
        .or(statements.first())
        .cloned()
}

/// First keyword of a statement, upper-cased, after comments.
pub fn keyword(statement: &str) -> String {
    keywords(statement).next().unwrap_or_default().to_uppercase()
}

pub fn keywords(statement: &str) -> impl Iterator<Item = &str> {
    let mut rest = statement.trim_start();
    loop {
        if let Some(after) = rest.strip_prefix("--") {
            rest = after.split_once('\n').map(|(_, r)| r).unwrap_or("").trim_start();
        } else if let Some(after) = rest.strip_prefix("/*") {
            rest = after.split_once("*/").map(|(_, r)| r).unwrap_or("").trim_start();
        } else if let Some(after) = rest.strip_prefix('(') {
            rest = after.trim_start();
        } else {
            break;
        }
    }
    rest.split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|word| !word.is_empty())
}

/// Statements that return rows and can be paged through a cursor.
pub fn returns_rows(statement: &str) -> bool {
    matches!(
        keyword(statement).as_str(),
        "SELECT" | "WITH" | "VALUES" | "TABLE" | "SHOW" | "EXPLAIN" | "DESCRIBE" | "DESC" | "PRAGMA"
    )
}

/// Statements that change data or schema (blocked on read-only connections).
pub fn writes(statement: &str) -> bool {
    !matches!(
        keyword(statement).as_str(),
        "SELECT" | "WITH" | "VALUES" | "TABLE" | "SHOW" | "EXPLAIN" | "DESCRIBE" | "DESC" | "SET"
            | "BEGIN" | "START" | "COMMIT" | "ROLLBACK" | "END" | "FETCH" | "CLOSE" | "DECLARE"
            | "USE" | "ANALYZE" | "PRAGMA"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_function_bodies_together() {
        let script = "SELECT 1; CREATE FUNCTION f() RETURNS int AS $$ BEGIN RETURN 1; END $$ LANGUAGE plpgsql;\n-- note\nSELECT ';' ; ";
        let parts: Vec<String> = split(script, Family::Postgres).into_iter().map(|s| s.text).collect();
        assert_eq!(parts.len(), 3);
        assert!(parts[1].contains("RETURN 1; END $$"));
        assert_eq!(parts[2], "-- note\nSELECT ';'");
    }

    #[test]
    fn handles_tagged_dollar_quotes_and_params() {
        let script = "SELECT $1; DO $body$ BEGIN PERFORM 1; END $body$;";
        assert_eq!(split(script, Family::Postgres).len(), 2);
    }

    #[test]
    fn splits_sql_server_batches_on_go() {
        let script = "CREATE TABLE t(a int)\nGO\nINSERT INTO t VALUES (1)\ngo\n";
        assert_eq!(split(script, Family::SqlServer).len(), 2);
    }

    #[test]
    fn finds_the_statement_under_the_cursor() {
        let script = "SELECT 1;\nSELECT 2;\n\nSELECT 3";
        assert_eq!(at_cursor(script, 12, Family::Postgres).unwrap().text, "SELECT 2");
        assert_eq!(at_cursor(script, 25, Family::Postgres).unwrap().text, "SELECT 3");
    }

    #[test]
    fn classifies_statements() {
        assert!(returns_rows("  -- c\n with x as (select 1) select * from x"));
        assert!(!returns_rows("update t set a = 1"));
        assert!(writes("DELETE FROM t"));
        assert!(!writes("(SELECT 1)"));
    }
}
