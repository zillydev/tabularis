//! Editor tab sessions for SQLite.
//!
//! A tab that leaves a transaction open keeps its connection until the
//! transaction ends (see [`crate::drivers::pinned_sessions`]), so `BEGIN`,
//! changes and `ROLLBACK` typed in separate runs share one. The state
//! reported is SQLite's own (`sqlite3_get_autocommit`), not a guess from the
//! statement keywords.

use std::sync::atomic::Ordering;
use std::time::Instant;

use sqlx::{Executor as _, SqliteConnection};
use tokio::sync::{mpsc, OwnedMutexGuard};

use super::acquire_sqlite_run;
use super::cancel::{is_stopped, session_effect, InFlight, CANCEL_GRACE};
use crate::drivers::driver_trait::{BatchProgressFn, QuerySession};
use crate::drivers::pinned_sessions::{
    check_pinned_database, only_prepares_session, run_batch_task, PinnedConnection, PinnedSessions,
    Stop, NO_TAB_FOR_TRANSACTION, SETTING_HAS_NO_EFFECT,
};
use crate::models::{BatchStatementResult, ConnectionParams, QueryResult};

static SESSIONS: PinnedSessions<InFlight> = PinnedSessions::new("SQLite");

type Slot = crate::drivers::pinned_sessions::Slot<InFlight>;

const NOT_RUN_STOPPED: &str = "Not run: an earlier statement was stopped by the query timeout";
const NOT_RUN_ROLLED_BACK: &str = "Not run: SQLite rolled back the transaction";
const ROLLED_BACK: &str = "SQLite rolled back the whole transaction.";

impl PinnedConnection for InFlight {
    async fn discard(mut self) {
        match self.conn().execute(sqlx::raw_sql("ROLLBACK")).await {
            Ok(_) => self.release().await,
            Err(error) => {
                log::warn!("SQLite: ROLLBACK while releasing a connection failed: {error}");
                self.detach();
            }
        }
    }
}

/// Hand a run's connection on: kept for the tab while its transaction is
/// open, rolled back when there is no tab to keep it for. The pool never
/// gets an open transaction. Returns whether one is still open.
async fn settle(mut run: InFlight, slot: Option<&mut Slot>, database: String) -> bool {
    match (run.in_transaction().await, slot) {
        (Ok(true), Some(slot)) => {
            slot.pin(run, database);
            return true;
        }
        (Ok(true), None) => run.discard().await,
        (Ok(false), _) => run.release().await,
        (Err(error), _) => {
            log::warn!("SQLite: reading the transaction state failed: {error}");
            run.detach();
        }
    }
    false
}

/// What a batch did to its transaction, kept current while it runs.
#[derive(Default)]
struct TransactionState {
    open: bool,
    /// The last failure made SQLite roll the transaction back.
    lost: bool,
    /// A statement failed, so the caller already has an error to show.
    failed: bool,
}

/// A tab's batch, owned so it can run in a task of its own.
struct Batch {
    params: ConnectionParams,
    queries: Vec<String>,
    limit: Option<u32>,
    page: u32,
    session_id: Option<String>,
}

impl Batch {
    /// Run the batch, sending each statement's result as it ends. Returns
    /// whether the tab is still inside a transaction afterwards.
    async fn run(
        self,
        results: mpsc::UnboundedSender<BatchStatementResult>,
        mut stop: Stop,
    ) -> Result<bool, String> {
        // Held for the whole run, so an overlapping run from the same tab waits its turn.
        let mut slot = match self.session_id.as_deref() {
            Some(id) => Some(SESSIONS.lock(id).await),
            None => None,
        };
        let database = self.params.database.primary().to_string();
        if let Some(slot) = slot.as_mut() {
            // Before taking the connection, so its transaction stays intact.
            check_pinned_database(slot.database(), &database, "run")?;
            slot.refuse_if_lost()?;
        }
        let mut run = match slot.as_mut().and_then(|slot| slot.take()) {
            Some(run) => run,
            // A Stop must not wait for a busy pool with the tab's lock held.
            None => tokio::select! {
                biased;
                run = acquire_sqlite_run(&self.params) => run?,
                () = stop.wait() => return Ok(false),
            },
        };
        let mut state = TransactionState {
            open: run.in_transaction().await?,
            ..Default::default()
        };
        let ran = self
            .run_statements(&mut run, &results, &mut stop, &mut state)
            .await;
        if let Err(error) = ran {
            // Dropping the connection rolls its transaction back. A Stop
            // leaves nobody to read the error, so the next run is told.
            if let (Some(slot), true) = (slot.as_mut(), state.open) {
                slot.mark_lost(format!("The transaction was rolled back: {error}"));
            }
            return Err(error);
        }
        let has_tab = slot.is_some();
        let open = settle(run, slot.as_deref_mut(), database).await;
        if let (Some(slot), true) = (slot.as_mut(), state.lost && stop.requested()) {
            slot.mark_lost(format!("The statement was stopped. {ROLLED_BACK}"));
        }
        if state.open && !has_tab && !state.failed {
            return Err(NO_TAB_FOR_TRANSACTION.to_string());
        }
        Ok(open)
    }

    /// Run the queries in order until Stop. A failed statement is reported
    /// in its result and does not stop the batch, except when the rest would
    /// go on outside the transaction it was written for: after a timeout, or
    /// when the failure made SQLite roll back.
    async fn run_statements(
        &self,
        run: &mut InFlight,
        results: &mpsc::UnboundedSender<BatchStatementResult>,
        stop: &mut Stop,
        state: &mut TransactionState,
    ) -> Result<(), String> {
        let mut not_run: Option<&str> = None;
        for (index, query) in self.queries.iter().enumerate() {
            if stop.requested() {
                break;
            }
            let start = Instant::now();
            let outcome = match not_run {
                Some(reason) => Err(reason.to_string()),
                None => {
                    let outcome = self.run_statement(run, query, stop).await?;
                    let was_open = std::mem::replace(&mut state.open, run.in_transaction().await?);
                    match outcome {
                        Err(error) => {
                            state.failed = true;
                            state.lost = was_open && !state.open;
                            if is_stopped(&error) {
                                not_run = Some(NOT_RUN_STOPPED);
                            } else if state.lost {
                                not_run = Some(NOT_RUN_ROLLED_BACK);
                            }
                            Err(if state.lost {
                                format!("{error}. {ROLLED_BACK}")
                            } else {
                                error
                            })
                        }
                        Ok(_)
                            if index + 1 == self.queries.len()
                                && !state.open
                                && only_prepares_session(&self.queries, session_effect) =>
                        {
                            Err(SETTING_HAS_NO_EFFECT.to_string())
                        }
                        ok => ok,
                    }
                }
            };
            // After a Stop nobody is left to read it.
            let _ = results.send(BatchStatementResult::from_outcome(start, outcome));
        }
        Ok(())
    }

    /// Run one statement under the connection's query timeout. On Stop it is
    /// interrupted, and the run waits for it to end: SQLite keeps the
    /// transaction after a stopped read, so the tab keeps its own.
    ///
    /// The outer `Err` means the statement did not end: drop the connection.
    async fn run_statement(
        &self,
        run: &mut InFlight,
        query: &str,
        stop: &mut Stop,
    ) -> Result<Result<QueryResult, String>, String> {
        let interrupt = run.stop_flag();
        let statement = run.exec_within_query_timeout(&self.params, query, self.limit, self.page);
        tokio::pin!(statement);
        tokio::select! {
            biased;
            outcome = &mut statement => return outcome,
            () = stop.wait() => {}
        }
        interrupt.store(true, Ordering::Relaxed);
        let outcome = tokio::time::timeout(CANCEL_GRACE, statement)
            .await
            .unwrap_or_else(|_| {
                Err("The stopped statement did not end, so its connection was closed".to_string())
            });
        interrupt.store(false, Ordering::Relaxed);
        outcome
    }
}

/// `execute_batch` with the tab's connection carried across runs. Returns
/// whether the tab is still inside a transaction afterwards.
pub async fn execute_batch_in_session(
    params: &ConnectionParams,
    queries: &[String],
    limit: Option<u32>,
    page: u32,
    session: Option<QuerySession<'_>>,
    on_progress: Option<&BatchProgressFn>,
) -> Result<(Vec<BatchStatementResult>, bool), String> {
    let batch = Batch {
        params: params.clone(),
        queries: queries.to_vec(),
        limit,
        page,
        session_id: session.map(|session| session.id.to_owned()),
    };
    run_batch_task(|results, stop| batch.run(results, stop), on_progress).await
}

/// `execute_query` with the tab's connection carried across runs, as a
/// one-statement batch so there is a single session code path.
pub async fn execute_query_in_session(
    params: &ConnectionParams,
    query: &str,
    limit: Option<u32>,
    page: u32,
    session: Option<QuerySession<'_>>,
) -> Result<(QueryResult, bool), String> {
    let queries = [query.to_string()];
    let (mut results, in_transaction) =
        execute_batch_in_session(params, &queries, limit, page, session, None).await?;
    match results.pop() {
        Some(BatchStatementResult {
            result: Some(result),
            ..
        }) => Ok((result, in_transaction)),
        Some(BatchStatementResult {
            error: Some(error), ..
        }) => Err(error),
        _ => Err("The statement produced no result".to_string()),
    }
}

/// End the transaction `session_id` holds. A tab with none has nothing to
/// end, but a Commit fails when the transaction was rolled back without the
/// tab being told. After a failure (a busy database) the tab keeps a
/// transaction that is still open.
async fn end_transaction(session_id: &str, statement: &str, commit: bool) -> Result<(), String> {
    let mut slot = SESSIONS.lock(session_id).await;
    let database = slot.database().unwrap_or_default().to_string();
    let Some(mut run) = slot.take() else {
        return match slot.take_lost() {
            Some(reason) if commit => Err(reason),
            _ => Ok(()),
        };
    };
    let ended = run.conn().execute(sqlx::raw_sql(statement)).await;
    settle(run, Some(&mut *slot), database).await;
    ended.map(|_| ()).map_err(|error| error.to_string())
}

pub async fn commit(session_id: &str) -> Result<(), String> {
    end_transaction(session_id, "COMMIT", true).await
}

pub async fn rollback(session_id: &str) -> Result<(), String> {
    end_transaction(session_id, "ROLLBACK", false).await
}

/// Roll back and release the connection pinned to `session_id`, when its
/// tab closes.
pub async fn release(session_id: &str) {
    SESSIONS.release(session_id).await;
}

/// Roll back and release every pinned connection, on shutdown.
pub async fn release_all() {
    SESSIONS.release_all().await;
}

/// A tab pins its connection exactly while its transaction is open.
pub async fn in_transaction(session_id: &str) -> bool {
    SESSIONS.is_pinned(session_id).await
}

/// A read (an export) on the connection pinned to a tab, so it sees the
/// tab's uncommitted changes. It holds the tab's lock until it ends.
///
/// Dropping it stops the statement, if it still runs, and settles the tab in
/// a task of its own: a cancelled export must not drop the connection and
/// its transaction.
pub(super) struct PinnedRead(Option<OwnedMutexGuard<Slot>>);

/// Lock `session_id`'s slot for a read on `database`.
pub(super) async fn read(session_id: &str, database: &str) -> Result<PinnedRead, String> {
    let slot = SESSIONS.lock(session_id).await;
    check_pinned_database(slot.database(), database, "export")?;
    Ok(PinnedRead(Some(slot)))
}

impl PinnedRead {
    /// The pinned connection, or `None` when the tab holds no transaction.
    pub(super) fn connection(&mut self) -> Option<&mut SqliteConnection> {
        Some(self.0.as_mut()?.conn_mut()?.conn())
    }
}

impl Drop for PinnedRead {
    fn drop(&mut self) {
        let Some(mut slot) = self.0.take() else {
            return;
        };
        let database = slot.database().unwrap_or_default().to_string();
        let Some(mut run) = slot.take() else {
            return;
        };
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            slot.mark_lost(format!("The export was cancelled. {ROLLED_BACK}"));
            return;
        };
        runtime.spawn(async move {
            // SQLite's thread answers only once the statement has ended.
            let interrupt = run.stop_flag();
            interrupt.store(true, Ordering::Relaxed);
            let ended = tokio::time::timeout(CANCEL_GRACE, run.in_transaction()).await;
            interrupt.store(false, Ordering::Relaxed);
            if ended.is_err() {
                run.detach();
                slot.mark_lost(format!("The export did not stop. {ROLLED_BACK}"));
            } else if !settle(run, Some(&mut *slot), database).await {
                slot.mark_lost("The transaction ended with the export.".to_string());
            }
        });
    }
}

#[cfg(test)]
#[path = "tab_session_tests.rs"]
mod tests;
