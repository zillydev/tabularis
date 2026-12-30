//! Stops a running SQLite statement, for the connection's query timeout and
//! for Stop. SQLite runs in-process, so there is no server to ask: a progress
//! handler, called every [`PROGRESS_OPS`] virtual machine steps, interrupts
//! the statement once its run's stop flag is set. The statement then fails
//! with `SQLITE_INTERRUPT` and any open write in it is rolled back.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use once_cell::sync::Lazy;
use sqlx::pool::PoolConnection;
use sqlx::{Sqlite, SqliteConnection};

use crate::commands::TransactionalCancelSignal;
use crate::drivers::cancellable::Cancellable;
use crate::drivers::driver_trait::SqlDialect;
use crate::drivers::pinned_sessions::{changes_session, SessionEffect};
use crate::models::{ConnectionParams, QueryResult};
use crate::table_sql::{statements_without_comments, SqlScanRules};

use super::exec_on_sqlite_conn;

/// How many virtual machine steps run between two checks of the stop flag.
/// A check is one atomic load; at this rate a stop lands within microseconds.
const PROGRESS_OPS: i32 = 1_000;

/// How long a stopped statement gets to end. The handler does not run while
/// SQLite waits on another connection's lock (the busy timeout), so a stop
/// can land late there.
pub(super) const CANCEL_GRACE: Duration = Duration::from_secs(5);

/// Starts the error of a statement the timeout stopped.
const STOPPED_PREFIX: &str = "Query stopped after ";

/// Whether `error` is the timeout stopping a statement.
pub(super) fn is_stopped(error: &str) -> bool {
    error.starts_with(STOPPED_PREFIX)
}

/// Pragmas that take a value and still leave the connection as it was: they
/// read something, or change the database file.
const OTHER_PRAGMAS: &[&str] = &[
    "application_id",
    "foreign_key_check",
    "foreign_key_list",
    "incremental_vacuum",
    "index_info",
    "index_list",
    "index_xinfo",
    "integrity_check",
    "optimize",
    "quick_check",
    "table_info",
    "table_list",
    "table_xinfo",
    "user_version",
    "wal_checkpoint",
];

static SCAN_RULES: Lazy<SqlScanRules> = Lazy::new(|| SqlScanRules::preset(SqlDialect::Sqlite));

/// What a query leaves behind on its connection, see [`SessionEffect`].
/// Only statements known to leave nothing count as such.
pub(super) fn session_effect(query: &str) -> SessionEffect {
    SessionEffect::of_all(
        statements_without_comments(query, &SCAN_RULES)
            .iter()
            .map(|statement| statement_effect(&statement.trim().to_ascii_lowercase())),
    )
}

fn statement_effect(statement: &str) -> SessionEffect {
    let keyword_end = statement
        .find(|c: char| !c.is_ascii_alphabetic())
        .unwrap_or(statement.len());
    let (keyword, rest) = statement.split_at(keyword_end);
    match keyword {
        "create" if creates_temporary(rest) => SessionEffect::Setting,
        "attach" | "detach" => SessionEffect::Setting,
        "pragma" => pragma_effect(rest),
        "select" | "with" | "values" | "insert" | "replace" | "update" | "delete" | "create"
        | "alter" | "drop" | "begin" | "commit" | "end" | "rollback" | "savepoint" | "release"
        | "explain" | "reindex" | "analyze" | "vacuum" => SessionEffect::None,
        _ => SessionEffect::Unknown,
    }
}

/// Whether the object after `create` is a temporary one, which hides a real
/// one of the same name: `temp table users`, `table "temp" . users`.
fn creates_temporary(rest: &str) -> bool {
    // The name comes before the columns and the query.
    let header: Vec<&str> = rest
        .split('(')
        .next()
        .unwrap_or_default()
        .split_ascii_whitespace()
        .take_while(|word| !matches!(*word, "as" | "on" | "begin"))
        .collect();
    let rest = header.join(" ");
    let name_end = rest.find('.').unwrap_or(rest.len());
    let is_temporary = |word: &str| {
        let word = word.trim_matches(['"', '`', '[', ']', '\'']);
        matches!(word, "temp" | "temporary")
    };
    rest.split_ascii_whitespace()
        .next()
        .is_some_and(is_temporary)
        || (name_end < rest.len()
            && rest[..name_end]
                .split_ascii_whitespace()
                .next_back()
                .is_some_and(is_temporary))
}

/// A pragma without a value only reads the setting.
fn pragma_effect(rest: &str) -> SessionEffect {
    let Some((name, _)) = rest.split_once(['=', '(']) else {
        return SessionEffect::None;
    };
    let name = name.rsplit('.').next().unwrap_or(name).trim();
    let name = name.trim_matches(['"', '`', '[', ']', '\'']);
    match name {
        _ if OTHER_PRAGMAS.contains(&name) => SessionEffect::None,
        // They can take effect at once, or stay in the file (WAL).
        "locking_mode" | "journal_mode" | "auto_vacuum" | "page_size" | "encoding" => {
            SessionEffect::Unknown
        }
        _ => SessionEffect::Setting,
    }
}

/// A pooled connection a run is using, with a progress handler that stops the
/// running statement once asked.
///
/// Call [`Self::release`] once the run is done: it removes the handler and
/// returns the connection to the pool. If the run is dropped first (Stop, or
/// an error path), the running statement is interrupted and the connection is
/// closed rather than returned, so the next borrower never waits on it.
pub(super) struct InFlight {
    conn: Option<PoolConnection<Sqlite>>,
    stop: Arc<AtomicBool>,
    /// Closed instead of pooled: the next borrower must not get its settings.
    changed_session: bool,
}

impl InFlight {
    pub(super) async fn new(mut conn: PoolConnection<Sqlite>) -> Result<Self, String> {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        conn.lock_handle()
            .await
            .map_err(|e| e.to_string())?
            .set_progress_handler(PROGRESS_OPS, move || !flag.load(Ordering::Relaxed));
        Ok(Self {
            conn: Some(conn),
            stop,
            changed_session: false,
        })
    }

    pub(super) fn conn(&mut self) -> &mut SqliteConnection {
        self.conn
            .as_mut()
            .expect("connection taken only by release or drop")
    }

    /// Whether the connection is inside a transaction, as SQLite reports it.
    pub(super) async fn in_transaction(&mut self) -> Result<bool, String> {
        let mut handle = self.conn().lock_handle().await.map_err(|e| e.to_string())?;
        Ok(handle.in_transaction())
    }

    pub(super) fn stop_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.stop)
    }

    /// Closes this connection immediately without returning it to the pool.
    pub(super) fn detach(mut self) {
        if let Some(conn) = self.conn.take() {
            self.stop.store(true, Ordering::Relaxed);
            drop(conn.detach());
        }
    }

    /// Removes the progress handler and returns the connection to the pool.
    /// If the handler can't be removed, or the run changed the session, the
    /// connection is closed instead.
    pub(super) async fn release(mut self) {
        if self.changed_session {
            self.detach();
            return;
        }
        let Some(mut conn) = self.conn.take() else {
            return;
        };
        let removed = match conn.lock_handle().await {
            Ok(mut handle) => {
                handle.remove_progress_handler();
                Ok(())
            }
            Err(e) => Err(e),
        };
        if let Err(e) = removed {
            log::warn!("SQLite: removing the progress handler failed: {e}");
            drop(conn.detach());
        }
    }

    /// Runs one statement under the connection's query timeout. When it runs
    /// over, it is interrupted and fails with a "stopped after N s" error.
    ///
    /// The outer `Err` means the statement was still running after
    /// [`CANCEL_GRACE`]: drop this run without releasing it, so the
    /// connection is closed.
    pub(super) async fn exec_within_query_timeout(
        &mut self,
        params: &ConnectionParams,
        query: &str,
        limit: Option<u32>,
        page: u32,
    ) -> Result<Result<QueryResult, String>, String> {
        self.changed_session |= changes_session(query, session_effect);
        let stop = Arc::clone(&self.stop);
        let Some(timeout) = crate::pool_manager::query_timeout(params) else {
            return Ok(exec_on_sqlite_conn(self.conn(), query, limit, page).await);
        };
        let run = exec_on_sqlite_conn(self.conn(), query, limit, page);
        tokio::pin!(run);
        if let Ok(outcome) = tokio::time::timeout(timeout, &mut run).await {
            return Ok(outcome);
        }
        stop.store(true, Ordering::Relaxed);
        let stopped = format!(
            "{STOPPED_PREFIX}{} s by the connection's query timeout",
            timeout.as_secs()
        );
        match tokio::time::timeout(CANCEL_GRACE, run).await {
            Ok(outcome) => {
                // The statement has ended; the next one on this connection
                // must run.
                stop.store(false, Ordering::Relaxed);
                Ok(match outcome {
                    Err(e) if is_interrupted(&e) => Err(stopped),
                    // Finished, or failed for its own reason, before the
                    // interrupt landed.
                    other => other,
                })
            }
            Err(_) => Err(format!(
                "{stopped}. SQLite did not end it, so the connection was closed."
            )),
        }
    }

    /// [`Self::exec_within_query_timeout`] that also ends when `cancel` is
    /// signalled: the statement is interrupted and gets [`CANCEL_GRACE`] to end.
    ///
    /// The flag says whether the statement has ended. If not, drop this run
    /// without releasing it, so the connection is closed.
    pub(super) async fn exec_until_cancelled(
        &mut self,
        params: &ConnectionParams,
        query: &str,
        limit: Option<u32>,
        cancel: &TransactionalCancelSignal,
    ) -> (Result<Cancellable<QueryResult>, String>, bool) {
        let stop = Arc::clone(&self.stop);
        let ended = {
            let run = self.exec_within_query_timeout(params, query, limit, 1);
            tokio::pin!(run);
            tokio::select! {
                biased;
                ended = &mut run => ended,
                _ = cancel.notified() => {
                    stop.store(true, Ordering::Relaxed);
                    match tokio::time::timeout(CANCEL_GRACE, run).await {
                        Ok(Ok(Err(e))) if is_interrupted(&e) => {
                            // The next statement on this connection must run.
                            stop.store(false, Ordering::Relaxed);
                            return (Ok(Cancellable::Stopped), true);
                        }
                        Ok(Err(e)) => return (Ok(Cancellable::Unconfirmed(e)), false),
                        // Finished, or failed for its own reason, before the
                        // interrupt landed.
                        Ok(ended) => ended,
                        Err(_) => {
                            let reason = format!(
                                "SQLite did not end the statement within {} s, so the connection was closed",
                                CANCEL_GRACE.as_secs()
                            );
                            return (Ok(Cancellable::Unconfirmed(reason)), false);
                        }
                    }
                }
            }
        };
        match ended {
            Ok(outcome) => (outcome.map(Cancellable::Finished), self.settle().await),
            Err(e) => (Err(e), false),
        }
    }

    /// Ends what is left of a statement whose result is complete, and says
    /// whether it has ended.
    ///
    /// Reading stops at the row limit, but SQLite's worker thread may already
    /// be computing the next row. Nobody needs that row, and the connection
    /// can't be used, not even to clean up, until the worker is done with it.
    async fn settle(&mut self) -> bool {
        self.stop.store(true, Ordering::Relaxed);
        // The worker hands out its lock between two commands.
        let idle = tokio::time::timeout(CANCEL_GRACE, self.conn().lock_handle()).await;
        let ended = matches!(idle, Ok(Ok(_)));
        drop(idle);
        if ended {
            // The next statement on this connection must run.
            self.stop.store(false, Ordering::Relaxed);
        }
        ended
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        let Some(conn) = self.conn.take() else {
            return;
        };
        // Dropping the query future does not stop the statement: SQLite's
        // worker thread keeps stepping it until the handler says stop.
        self.stop.store(true, Ordering::Relaxed);
        drop(conn.detach());
    }
}

/// Whether a statement error is SQLite's `SQLITE_INTERRUPT` (code 9), which
/// the progress handler produces. sqlx renders it as
/// `error returned from database: (code: 9) interrupted`.
fn is_interrupted(error: &str) -> bool {
    error.contains("(code: 9)")
}

#[cfg(test)]
mod tests {
    use super::{changes_session, is_interrupted, session_effect, SessionEffect};
    use crate::drivers::pinned_sessions::only_prepares_session;

    #[test]
    fn only_setting_a_session_pragma_changes_the_session() {
        let changes_session = |query| changes_session(query, session_effect);
        for query in [
            "PRAGMA foreign_keys = OFF",
            "-- off\npragma foreign_keys=0;",
            "PRAGMA main.\"writable_schema\"(1)",
            "DELETE FROM t; PRAGMA foreign_keys = OFF",
            "CREATE TEMP TABLE users (id)",
            "CREATE TABLE \"temp\" . users AS SELECT 1",
            "-- step 1; relax\nPRAGMA foreign_keys=OFF",
            "PRAGMA/* x */foreign_keys /* y */ = OFF",
            "PRAGMA busy_timeout = 1",
            "ATTACH 'other.db' AS other",
            "PRAGMA locking_mode = EXCLUSIVE",
        ] {
            assert!(changes_session(query), "{query}");
        }
        for query in ["PRAGMA locking_mode = NORMAL", "PRAGMA journal_mode = OFF"] {
            assert_eq!(session_effect(query), SessionEffect::Unknown, "{query}");
        }
        for query in [
            "PRAGMA foreign_keys",
            "PRAGMA table_info(foreign_keys)",
            "CREATE VIEW hot AS SELECT temp.id FROM readings temp",
            "PRAGMA journal_mode",
            "PRAGMA user_version = 3",
            "CREATE TABLE main.temp (id, x DEFAULT 1.5)",
            "-- PRAGMA foreign_keys = OFF; note",
            "SELECT 'PRAGMA foreign_keys = OFF'",
        ] {
            assert!(!changes_session(query), "{query}");
        }
    }

    #[test]
    fn a_run_with_any_other_statement_does_more_than_prepare() {
        let only_prepares = |queries: &[&str]| {
            let queries: Vec<String> = queries.iter().map(|q| q.to_string()).collect();
            only_prepares_session(&queries, session_effect)
        };
        let (off, on) = ("PRAGMA foreign_keys = OFF", "PRAGMA foreign_keys = ON;");
        assert!(only_prepares(&[off]));
        assert!(only_prepares(&[off, on]));
        assert!(!only_prepares(&[off, "DELETE FROM t", on]));
        assert!(!only_prepares(&[
            "PRAGMA foreign_keys = OFF; DELETE FROM t"
        ]));
    }

    #[test]
    fn recognises_only_the_interrupt_code() {
        assert!(is_interrupted(
            "error returned from database: (code: 9) interrupted"
        ));
        assert!(!is_interrupted(
            "error returned from database: (code: 1) no such table: t"
        ));
        assert!(!is_interrupted(
            "error returned from database: (code: 19) UNIQUE constraint failed"
        ));
    }
}
