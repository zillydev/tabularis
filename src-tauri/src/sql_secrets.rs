//! Takes passwords out of SQL before it is written to a log or a history file.

use std::ops::Range;

use once_cell::sync::Lazy;

use crate::application::curly_quotes::straighten_delimiters;
use crate::drivers::driver_trait::SqlDialect;
use crate::table_sql::{Scanner, SqlScanRules};

/// Not a string on purpose: running the statement again from the history must
/// fail and not set this as the password.
pub const REMOVED: &str = "<password removed>";

/// The dialects differ in whether a backslash escapes a quote. The logs do not
/// know the dialect, so what is a secret in either reading is removed.
static READINGS: Lazy<[SqlScanRules; 2]> =
    Lazy::new(|| [SqlDialect::Mysql, SqlDialect::Postgres].map(SqlScanRules::preset));

/// `sql` and the error it gave without the passwords that `sql` sets. In a
/// statement about an account every string is taken out, except the `'name'`
/// and `'host'` of a MySQL account.
pub fn without_passwords(sql: &str, error: Option<&str>) -> (String, Option<String>) {
    // The statement runs with straight quotes, so a curly-quoted password is one too.
    let sql = &straighten_delimiters(sql);
    let code = with_executable_comments(sql);
    let mut secrets: Vec<Range<usize>> = READINGS
        .iter()
        .flat_map(|rules| secret_literals(&code, rules))
        .collect();
    secrets.sort_by_key(|range| range.start);

    let mut masked = String::with_capacity(sql.len());
    let mut error = error.map(str::to_string);
    let mut at = 0;
    for secret in secrets {
        if let Some(text) = &error {
            let literal = &sql[secret.clone()];
            let content = literal.trim_matches(['\'', '"', '$']);
            // A server cuts the statement it repeats, so a part counts too.
            let shown = content
                .char_indices()
                .map(|(at, c)| &content[..at + c.len_utf8()])
                .rev()
                .take_while(|part| part.len() >= 3 || *part == content)
                .find(|part| text.contains(*part));
            if let Some(shown) = shown {
                error = Some(text.replace(shown, REMOVED));
            }
        }
        if secret.start >= at {
            masked.push_str(&sql[at..secret.start]);
            masked.push_str(REMOVED);
        }
        at = at.max(secret.end);
    }
    masked.push_str(&sql[at..]);
    (masked, error)
}

fn secret_literals(sql: &str, rules: &SqlScanRules) -> Vec<Range<usize>> {
    let mut scanner = Scanner::new(rules);
    let mut secrets = Vec::new();
    let mut words: Vec<String> = Vec::new();
    let mut literals: Vec<Range<usize>> = Vec::new();
    let mut in_word = false;
    let mut at = 0;
    while at < sql.len() {
        let was_code = scanner.in_code();
        let (length, code) = scanner.step(sql, at);
        let opens_literal =
            was_code && !scanner.in_code() && sql[at..].starts_with(['\'', '"', '$']);
        match code {
            Some(';') => {
                if sets_password(&words) {
                    secrets.append(&mut literals);
                }
                words.clear();
                literals.clear();
            }
            Some(c) if c.is_alphanumeric() || c == '_' => {
                if !in_word {
                    words.push(String::new());
                }
                if let Some(word) = words.last_mut() {
                    word.extend(c.to_uppercase());
                }
            }
            _ => {}
        }
        in_word = code.is_some_and(|c| c.is_alphanumeric() || c == '_');
        if opens_literal {
            let start = at;
            at += length;
            while at < sql.len() && !scanner.in_code() {
                at += scanner.step(sql, at).0;
            }
            let names_account =
                sql[..start].trim_end().ends_with('@') || sql[at..].trim_start().starts_with('@');
            if is_secret(&sql[start..at], &sql[..start], &words) {
                secrets.push(start..at);
            } else if !names_account {
                literals.push(start..at);
            }
        } else {
            at += length;
        }
    }
    if sets_password(&words) {
        secrets.append(&mut literals);
    }
    secrets
}

/// `sql` with the content of MySQL's `/*!50700 … */` comments, which the server
/// runs, as code. Every byte keeps its place.
fn with_executable_comments(sql: &str) -> String {
    let mut bytes = sql.as_bytes().to_vec();
    let mut from = 0;
    while let Some(start) = sql[from..].find("/*!").map(|at| from + at) {
        let digits = sql[start + 3..]
            .bytes()
            .take_while(u8::is_ascii_digit)
            .count();
        from = start + 3 + digits;
        bytes[start..from].fill(b' ');
        if let Some(end) = sql[from..].find("*/").map(|at| from + at) {
            bytes[end..end + 2].fill(b' ');
        }
    }
    String::from_utf8(bytes).unwrap_or_else(|_| sql.to_string())
}

/// Whether a string is a secret in any statement: a connection string, the
/// argument of a password function, or SQL that sets a password.
fn is_secret(literal: &str, before: &str, words: &[String]) -> bool {
    let literal = literal.to_uppercase();
    let has = |text: &str| literal.contains(text);
    let is_argument = before.trim_end().ends_with('(')
        && words.last().is_some_and(|word| word.ends_with("PASSWORD"));
    let is_sql = (has("CREATE ") || has("ALTER "))
        && ((has("IDENTIFIED") && has(" BY "))
            || (has(" ROLE ") || has(" USER ")) && has("PASSWORD"));
    // `%` makes it a pattern to search for.
    let is_connection = !has("%") && literal.replace(' ', "").contains("PASSWORD=");
    let is_url = literal
        .split_once("://")
        .and_then(|(_, rest)| rest.split_once('@'))
        .is_some_and(|(login, _)| login.contains(':') && !login.contains(['/', ' ']));
    is_argument || is_sql || is_connection || is_url
}

/// Whether a statement with these uppercased words can set a password or hold
/// one for another server. One that reads or writes rows, or defines a table
/// or a routine, is not taken for it because a column has such a name.
fn sets_password(words: &[String]) -> bool {
    let has = |wanted: &str| words.iter().any(|word| word == wanted);
    let has_password = words.iter().any(|word| word.ends_with("PASSWORD"));
    let reads_or_writes = |word: &str| {
        matches!(
            word,
            "SELECT"
                | "INSERT"
                | "UPDATE"
                | "DELETE"
                | "WITH"
                | "REPLACE"
                | "MERGE"
                | "VALUES"
                | "TABLE"
                | "LOAD"
                | "COMMENT"
        )
    };
    let mut words = words.iter().map(String::as_str).peekable();
    if matches!(words.peek(), Some(&("EXPLAIN" | "DESCRIBE" | "ANALYZE"))) {
        // Its options come before the statement.
        while words
            .next_if(|word| !reads_or_writes(word) && !matches!(*word, "CREATE" | "ALTER" | "SET"))
            .is_some()
        {}
    }
    match words.next().unwrap_or_default() {
        first if reads_or_writes(first) => false,
        "PRAGMA" => words.take(2).any(|word| matches!(word, "KEY" | "REKEY")),
        "ATTACH" => has("KEY"),
        "SET" => words.next() == Some("PASSWORD"),
        "CREATE" | "ALTER" => {
            let defines_data = words
                .take(9)
                .take_while(|word| !matches!(*word, "USER" | "ROLE" | "SERVER"))
                .any(|word| {
                    matches!(
                        word,
                        "TABLE"
                            | "VIEW"
                            | "INDEX"
                            | "FUNCTION"
                            | "PROCEDURE"
                            | "TRIGGER"
                            | "EVENT"
                            | "SCHEMA"
                            | "TYPE"
                    )
                });
            let holds_secret = ["IDENTIFIED", "CONNECTION", "OPTIONS", "SECRET"]
                .into_iter()
                .any(has);
            !defines_data && (has_password || holds_secret)
        }
        _ => has_password || has("IDENTIFIED"),
    }
}

#[cfg(test)]
mod tests {
    use super::without_passwords;

    fn mask(sql: &str) -> String {
        without_passwords(sql, None).0
    }

    #[test]
    fn a_password_is_taken_out() {
        for sql in [
            "ALTER USER app IDENTIFIED BY 'secret'",
            "alter user 'app'@'%' identified with caching_sha2_password by 'secret'",
            "CREATE USER IF NOT EXISTS 'app'@'localhost' IDENTIFIED BY \"secret\"",
            "-- it's new\nSET PASSWORD FOR 'app'@'%' = 'secret'",
            "ALTER ROLE app WITH LOGIN PASSWORD 'secret' VALID UNTIL 'infinity'",
            "ALTER ROLE app PASSWORD E'secret'",
            "ALTER ROLE app PASSWORD $$secret$$",
            "CREATE USER MAPPING FOR a SERVER b OPTIONS (user 'u', password 'secret')",
            "CREATE SUBSCRIPTION s CONNECTION 'host=h password=secret' PUBLICATION p",
            "CHANGE REPLICATION SOURCE TO SOURCE_HOST='h', SOURCE_PASSWORD='secret'",
            "GRANT ALL ON a.* TO 'b'@'c' IDENTIFIED BY 'secret'",
            "SELECT 'a\\'; ALTER USER app IDENTIFIED BY 'secret'",
            "SELECT 'it\\'s'; ALTER USER app IDENTIFIED BY 'secret'",
            "PRAGMA key = 'secret'",
            "PRAGMA main.key = 'secret'",
            "PREPARE p FROM 'ALTER USER app IDENTIFIED BY ''secret'''",
            "SET @s = \"ALTER USER app IDENTIFIED BY 'secret'\"",
            "CREATE FUNCTION f() RETURNS void AS $$ ALTER ROLE app PASSWORD 'secret' $$",
            "SELECT dblink_connect('postgresql://u:secret@h/secret')",
            "ATTACH DATABASE 'e.db' AS e KEY 'secret'",
            "DO $$ BEGIN CREATE ROLE app PASSWORD 'secret'; END $$",
            "ALTR USER app IDENTIFIED BY 'secret'",
            "/*!50700 ALTER USER app IDENTIFIED BY 'secret' */",
            "EXPLAIN ALTER USER app IDENTIFIED BY 'secret'",
            "UPDATE mysql.user SET authentication_string = PASSWORD('secret')",
            "CREATE MASTER KEY ENCRYPTION BY PASSWORD='secret'",
            "CREATE DATABASE SCOPED CREDENTIAL c WITH IDENTITY = 'i', SECRET = 'secret'",
            "CREATE DATABASE LINK l CONNECT TO u IDENTIFIED BY \"secret\"",
            "SELECT dblink_connect('host=h password=secret')",
        ] {
            let masked = mask(sql);
            assert!(!masked.contains("secret'"), "{masked}");
            assert!(!masked.contains("secret\""), "{masked}");
            assert!(!masked.contains("secret$"), "{masked}");
            assert!(masked.contains("<password removed>"), "{masked}");
        }
        assert_eq!(
            mask("ALTER USER 'app'@'%' IDENTIFIED BY 'x'; SELECT 'kept'"),
            "ALTER USER 'app'@'%' IDENTIFIED BY <password removed>; SELECT 'kept'"
        );
    }

    #[test]
    fn a_curly_quoted_password_is_taken_out() {
        for (sql, masked) in [
            (
                "ALTER USER demo IDENTIFIED BY ‘example-password’",
                "ALTER USER demo IDENTIFIED BY <password removed>",
            ),
            (
                "CREATE USER ‘demo’@‘%’ IDENTIFIED BY ‘example-password’",
                "CREATE USER 'demo'@'%' IDENTIFIED BY <password removed>",
            ),
            (
                "CREATE USER demo IDENTIFIED BY “example-password”; SELECT 'It’s kept'",
                "CREATE USER demo IDENTIFIED BY <password removed>; SELECT 'It’s kept'",
            ),
            (
                "ALTER USER demo IDENTIFIED BY ‘never closed",
                "ALTER USER demo IDENTIFIED BY <password removed>",
            ),
        ] {
            assert_eq!(mask(sql), masked);
        }
        let sql = "ALTER USER demo IDENTIFIED BY ‘example-password’ oops";
        let error = without_passwords(sql, Some("near 'example-password' oops'")).1;
        assert!(!error.unwrap().contains("example"));
    }

    #[test]
    fn other_statements_stay_as_typed() {
        for sql in [
            "SELECT * FROM users WHERE password = 'x'",
            "UPDATE users SET password = 'x' WHERE name = 'ü'",
            "CREATE TABLE user (password TEXT DEFAULT 'x')",
            "ALTER TABLE user ADD password TEXT DEFAULT 'x'",
            "EXPLAIN SELECT * FROM users WHERE password IN ('x')",
            "CREATE TABLE server (password TEXT) COMMENT 'x'",
            "EXPLAIN (ANALYZE, BUFFERS) SELECT * FROM users WHERE password = 'x'",
            "SELECT * FROM users WHERE identified = 'x' AND note LIKE '%password=%'",
            "LOAD DATA INFILE 'f' INTO TABLE users (name, password)",
            "SET GLOBAL validate_password.policy = 'LOW'",
            "CREATE ALGORITHM=MERGE SQL SECURITY INVOKER VIEW v AS SELECT password, 'x' FROM t",
            "SELECT 'https://example.com/a?b=c:d@e'",
            "SET NAMES 'utf8mb4'",
            "SELECT 'never closed",
            "INSERT INTO posts (body) VALUES ('It’s fine')",
        ] {
            assert_eq!(mask(sql), sql);
        }
    }

    #[test]
    fn the_error_does_not_repeat_it() {
        for shown in ["near ''secret' oops'", "near ''secre'"] {
            let sql = "ALTER USER app IDENTIFIED BY 'secret' oops";
            let error = without_passwords(sql, Some(shown)).1.unwrap();
            assert!(!error.contains("sec"), "{error}");
        }
    }
}
