//! Decides whether an agent's SQL may run without asking the user.
//!
//! Only used when the user turned on "tự chạy lệnh chỉ đọc" for a chat. The
//! check is a whitelist: anything it cannot prove read-only is asked about.
//! It is the first of two layers; queries it lets through also run on a
//! read-only connection, so the database itself refuses a write it missed.

use crate::db::driver::Family;
use sqlparser::{
    ast::Statement,
    dialect::{ClickHouseDialect, Dialect, MsSqlDialect, MySqlDialect, PostgreSqlDialect, SQLiteDialect},
    parser::Parser,
    tokenizer::{Token, Tokenizer},
};

/// Unquoted words that never appear in a plain read. Seeing one anywhere
/// (data-modifying CTE, `SELECT … INTO`, `FOR UPDATE`, `EXPLAIN ANALYZE`…)
/// means the statement is asked about.
const WRITE_WORDS: &[&str] = &[
    "INSERT", "UPDATE", "DELETE", "MERGE", "UPSERT", "TRUNCATE", "DROP", "ALTER", "CREATE", "GRANT",
    "REVOKE", "COPY", "CALL", "EXEC", "EXECUTE", "VACUUM", "REINDEX", "REFRESH", "LOCK", "UNLOCK",
    "INTO", "OUTFILE", "DUMPFILE", "COMMIT", "ROLLBACK", "SAVEPOINT", "SET", "RESET", "LISTEN",
    "NOTIFY", "PREPARE", "DEALLOCATE", "ANALYZE", "ANALYSE", "OPTIMIZE", "KILL", "ATTACH", "DETACH",
    "PRAGMA", "FLUSH", "PURGE", "SHUTDOWN",
];

/// Functions that act even inside a read-only transaction (end sessions,
/// sleep, take locks, read server files, reach other servers) or that write.
const RISKY_FUNCTIONS: &[&str] = &[
    "set_config", "setval", "nextval", "txid_current", "query_to_xml", "query_to_xml_and_xmlschema",
    "sleep", "benchmark", "get_lock", "release_lock", "release_all_locks", "is_free_lock",
    "load_file", "master_pos_wait", "source_pos_wait", "openrowset", "openquery", "opendatasource",
    "load_extension", "readfile", "writefile", "edit", "fts3_tokenizer",
    // ClickHouse table functions that read files or reach other servers.
    "url", "s3", "s3cluster", "file", "remote", "remotesecure", "mysql", "postgresql", "jdbc", "odbc",
    "hdfs", "executable", "azureblobstorage", "gcs", "sqlite", "mongodb", "redis", "input",
];

const RISKY_PREFIXES: &[&str] = &[
    "pg_sleep", "pg_terminate", "pg_cancel", "pg_signal", "pg_reload", "pg_rotate", "pg_switch",
    "pg_promote", "pg_create", "pg_drop", "pg_copy", "pg_replication", "pg_logical", "pg_advisory",
    "pg_try_advisory", "pg_notify", "pg_stat_reset", "pg_stat_statements_reset", "pg_read",
    "pg_ls_", "pg_stat_file", "pg_file_", "pg_import", "pg_wal_replay", "pg_backup", "pg_start_backup",
    "pg_stop_backup", "pg_log_backend", "pg_current_xact_id", "lo_", "dblink", "xp_", "sp_",
];

fn dialect(family: Family) -> Box<dyn Dialect> {
    match family {
        Family::Postgres => Box::new(PostgreSqlDialect {}),
        Family::MySql => Box::new(MySqlDialect {}),
        Family::Sqlite => Box::new(SQLiteDialect {}),
        Family::SqlServer => Box::new(MsSqlDialect {}),
        Family::ClickHouse => Box::new(ClickHouseDialect {}),
    }
}

fn risky_function(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    RISKY_FUNCTIONS.contains(&name.as_str()) || RISKY_PREFIXES.iter().any(|prefix| name.starts_with(prefix))
}

/// `true` only for one statement that is certainly a read.
pub fn read_only(sql: &str, family: Family) -> bool {
    let dialect = dialect(family);
    let Ok(tokens) = Tokenizer::new(dialect.as_ref(), sql).tokenize() else {
        return false;
    };
    let tokens: Vec<&Token> = tokens
        .iter()
        .filter(|token| !matches!(token, Token::Whitespace(_) | Token::EOF))
        .collect();
    for (index, token) in tokens.iter().enumerate() {
        match token {
            Token::Word(word) => {
                if word.quote_style.is_none()
                    && WRITE_WORDS.iter().any(|w| w.eq_ignore_ascii_case(&word.value))
                {
                    return false;
                }
                // Row locks: FOR SHARE / FOR KEY SHARE / FOR NO KEY UPDATE.
                if word.quote_style.is_none()
                    && word.value.eq_ignore_ascii_case("FOR")
                    && matches!(tokens.get(index + 1), Some(Token::Word(next))
                        if ["SHARE", "KEY", "NO", "UPDATE"].iter().any(|w| w.eq_ignore_ascii_case(&next.value)))
                {
                    return false;
                }
                // Quoted names still call the function in PostgreSQL ("pg_sleep"(5)).
                if matches!(tokens.get(index + 1), Some(Token::LParen)) && risky_function(&word.value) {
                    return false;
                }
            }
            // A `;` is only allowed as the very last token: one statement.
            Token::SemiColon if index + 1 != tokens.len() => return false,
            // Placeholders cannot be bound by the agent tool anyway.
            Token::Placeholder(_) => return false,
            _ => {}
        }
    }
    let Ok(statements) = Parser::parse_sql(dialect.as_ref(), sql) else {
        return false;
    };
    match statements.as_slice() {
        [statement] => reading(statement),
        _ => false,
    }
}

fn reading(statement: &Statement) -> bool {
    match statement {
        Statement::Query(_) | Statement::ExplainTable { .. } => true,
        Statement::Explain { analyze, statement, .. } => !analyze && matches!(**statement, Statement::Query(_)),
        // SHOW TABLES / COLUMNS / CREATE TABLE / VARIABLES …: every Show* variant only reads.
        other => format!("{other:?}").starts_with("Show"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PG: Family = Family::Postgres;

    #[test]
    fn plain_reads_pass() {
        for sql in [
            "SELECT * FROM hr_employee WHERE active LIMIT 10",
            "select count(*) from res_partner;",
            "  SELECT 1 ;  ",
            "WITH t AS (SELECT id FROM a) SELECT * FROM t JOIN b USING (id)",
            "SELECT pg_size_pretty(pg_total_relation_size('hr_employee'))",
            "SELECT * FROM pg_stat_activity",
            "SELECT column_name FROM information_schema.columns WHERE table_name = 'x'",
            "EXPLAIN SELECT * FROM a",
            "SELECT 'delete from x; drop table y' AS text_only",
            "SELECT \"update\" FROM t -- delete everything\n",
            "SELECT a FROM t UNION ALL SELECT b FROM u ORDER BY 1",
            "SELECT replace(name, 'a', 'b') FROM t",
            "SELECT comment, system, owner FROM res_partner",
        ] {
            assert!(read_only(sql, PG), "should pass: {sql}");
        }
        assert!(read_only("SHOW TABLES", Family::MySql));
        assert!(read_only("DESCRIBE users", Family::MySql));
        assert!(read_only("SELECT TOP 5 * FROM dbo.Users", Family::SqlServer));
        assert!(read_only("SELECT name FROM sqlite_master", Family::Sqlite));
    }

    #[test]
    fn writes_and_tricks_are_asked() {
        for sql in [
            "UPDATE hr_employee SET active = false",
            "DELETE FROM res_partner",
            "INSERT INTO t VALUES (1)",
            "DROP TABLE t",
            "SELECT 1; DELETE FROM t",
            "SELECT 1; SELECT 2",
            "WITH d AS (DELETE FROM t RETURNING *) SELECT * FROM d",
            "SELECT * INTO backup_t FROM t",
            "SELECT * FROM t FOR UPDATE",
            "SELECT * FROM t FOR SHARE",
            "EXPLAIN ANALYZE DELETE FROM t",
            "EXPLAIN (ANALYZE) SELECT * FROM t",
            "EXPLAIN DELETE FROM t",
            "SELECT pg_terminate_backend(123)",
            "SELECT pg_catalog.pg_terminate_backend(pid) FROM pg_stat_activity",
            "SELECT \"pg_sleep\"(100)",
            "SELECT setval('s', 1)",
            "SELECT set_config('default_transaction_read_only', 'off', false)",
            "SELECT * FROM dblink('host=x', 'delete from t') AS r(a int)",
            "SELECT lo_import('/etc/passwd')",
            "SET default_transaction_read_only = off",
            "BEGIN",
            "VACUUM t",
            "CALL do_it()",
            "SELECT * FROM t WHERE id = $1",
            "SELEC broken",
            "",
        ] {
            assert!(!read_only(sql, PG), "should ask: {sql}");
        }
        assert!(!read_only("SELECT * FROM t INTO OUTFILE '/tmp/x'", Family::MySql));
        assert!(!read_only("SELECT SLEEP(100)", Family::MySql));
        assert!(!read_only("SELECT GET_LOCK('a', 10)", Family::MySql));
        assert!(!read_only("REPLACE INTO t VALUES (1)", Family::MySql));
        assert!(!read_only("SELECT * FROM OPENROWSET('SQLNCLI', 'x', 'y')", Family::SqlServer));
        assert!(!read_only("SELECT * FROM url('http://x', CSV)", Family::ClickHouse));
        assert!(!read_only("ATTACH DATABASE 'x' AS y", Family::Sqlite));
        assert!(!read_only("PRAGMA writable_schema = 1", Family::Sqlite));
    }
}
