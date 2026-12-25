//! Per-editor-tab pinned connections, for built-in drivers whose runs
//! otherwise take a pooled connection each.
//!
//! A tab that leaves a transaction open keeps its connection, keyed by the
//! tab's session id, until the transaction ends, the tab closes, or the
//! session goes idle for too long. A pinned connection is never handed back
//! to the pool with its transaction still open: the driver ends it first, or
//! closes the connection.
//!
//! Each session has its own lock, held for a whole run, so two overlapping
//! runs from one tab execute one after the other on the same connection
//! instead of each taking a fresh one. The lock is fair: runs take it in the
//! order they asked for it.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Once, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch, Mutex, OwnedMutexGuard};

use crate::drivers::driver_trait::BatchProgressFn;
use crate::models::BatchStatementResult;

/// The error of the statements after a failed one. They were written for what
/// it should have done: a `DELETE` after a failed copy must not run.
pub fn not_run_after_failure(keeps_transaction: bool) -> String {
    let still_open = if keeps_transaction {
        ". The transaction is still open: end it with COMMIT or ROLLBACK"
    } else {
        ""
    };
    format!("Not run: an earlier statement failed{still_open}")
}

/// Why a run that ends with its transaction open fails when it has no tab.
pub const NO_TAB_FOR_TRANSACTION: &str = "The transaction was rolled back: it was still open at \
     the end of the run, and nothing here can keep it for the next one. Run BEGIN and COMMIT \
     together.";

/// What a query leaves behind on its connection for whoever uses it next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionEffect {
    None,
    /// It only prepares the session for later statements: a setting, a
    /// temporary table.
    Setting,
    /// It may leave something behind besides the work it does (`CALL`).
    Unknown,
}

impl SessionEffect {
    /// The effect of a query that holds several statements.
    pub fn of_all(effects: impl IntoIterator<Item = Self>) -> Self {
        effects
            .into_iter()
            .reduce(|all, one| if all == one { all } else { Self::Unknown })
            .unwrap_or(Self::None)
    }
}

/// Whether a connection that ran `query` must not go back to the pool.
pub fn changes_session(query: &str, effect: fn(&str) -> SessionEffect) -> bool {
    effect(query) != SessionEffect::None
}

/// Whether a run holds nothing but settings, and so does nothing at all.
pub fn only_prepares_session(queries: &[String], effect: fn(&str) -> SessionEffect) -> bool {
    queries
        .iter()
        .all(|query| effect(query) == SessionEffect::Setting)
}

/// Why a run of settings alone fails: the next run may get another
/// connection, so they would silently not apply to it.
pub const SETTING_HAS_NO_EFFECT: &str = "This only lasts for the run it is in, so on its own it \
     has no effect. Run it together with the statements it is for, or put it in the connection's \
     startup script.";

/// Tells a batch task that its caller was dropped: the user pressed Stop.
pub struct Stop(watch::Receiver<()>);

impl Stop {
    pub fn requested(&self) -> bool {
        self.0.has_changed().is_err()
    }

    /// Resolves once Stop is requested. Nothing is ever sent: the channel
    /// only closes.
    pub async fn wait(&mut self) {
        while self.0.changed().await.is_ok() {}
    }
}

/// Run a tab's batch in a task of its own and collect its results. Stop drops
/// this future, and the task then stops the running statement and settles the
/// connection itself. `run` returns whether the tab is still inside a
/// transaction.
pub async fn run_batch_task<F>(
    run: impl FnOnce(mpsc::UnboundedSender<BatchStatementResult>, Stop) -> F,
    on_progress: Option<&BatchProgressFn>,
) -> Result<(Vec<BatchStatementResult>, bool), String>
where
    F: Future<Output = Result<bool, String>> + Send + 'static,
{
    let (sender, mut receiver) = mpsc::unbounded_channel();
    // Dropped with this future, which is how the task learns of a Stop.
    let (_running, stop) = watch::channel(());
    let task = tokio::spawn(run(sender, Stop(stop)));
    let mut results = Vec::new();
    while let Some(result) = receiver.recv().await {
        if let Some(callback) = on_progress {
            callback(results.len(), &result);
        }
        results.push(result);
    }
    let in_transaction = task
        .await
        .map_err(|error| format!("The session task failed: {error}"))??;
    Ok((results, in_transaction))
}

/// A connection a session can keep between runs.
///
/// Dropping one must not hand it back to the pool with a transaction open:
/// close it instead, so the server rolls the transaction back.
pub trait PinnedConnection: Send + 'static {
    /// End the connection's transaction and give it back to the pool, or
    /// close it when that fails.
    fn discard(self) -> impl Future<Output = ()> + Send;

    /// Whether the server has closed the connection (its idle timeout, or a
    /// `KILL`), read without a round trip. Its transaction went with it.
    fn hung_up(&mut self) -> bool {
        false
    }
}

struct Pinned<C> {
    conn: C,
    /// A transaction is scoped to one database, so a tab that switches
    /// databases mid-transaction must not silently keep running statements
    /// on the old one.
    database: String,
    last_used: Instant,
}

/// A session's pinned connection, if any. Holding the guard serializes runs.
pub struct Slot<C> {
    pinned: Option<Pinned<C>>,
    /// Why the session's transaction is gone without the tab having been told
    /// (the idle sweep rolled it back, a stopped statement would not end): a
    /// Commit must fail with this rather than report success.
    lost: Option<String>,
}

impl<C> Default for Slot<C> {
    fn default() -> Self {
        Self {
            pinned: None,
            lost: None,
        }
    }
}

impl<C> Slot<C> {
    /// Take the pinned connection; the caller must [`Slot::pin`] it again or
    /// end its transaction.
    pub fn take(&mut self) -> Option<C> {
        self.pinned.take().map(|pinned| pinned.conn)
    }

    /// The database the pinned connection is on, if one is pinned.
    pub fn database(&self) -> Option<&str> {
        self.pinned.as_ref().map(|pinned| pinned.database.as_str())
    }

    /// Borrow the pinned connection without unpinning it.
    pub fn conn_mut(&mut self) -> Option<&mut C> {
        self.pinned.as_mut().map(|pinned| &mut pinned.conn)
    }

    /// Mark the session as just used, so the idle sweep counts from now.
    pub fn touch(&mut self) {
        if let Some(pinned) = self.pinned.as_mut() {
            pinned.last_used = Instant::now();
        }
    }

    /// Pin `conn` on `database` until the tab ends its transaction.
    pub fn pin(&mut self, conn: C, database: String) {
        self.lost = None;
        self.pinned = Some(Pinned {
            conn,
            database,
            last_used: Instant::now(),
        });
    }

    /// Record that the session's transaction ended without the tab knowing.
    pub fn mark_lost(&mut self, reason: String) {
        self.lost = Some(reason);
    }

    /// Why the transaction ended without the tab knowing, if it did, since
    /// the tab last asked. Asking clears it.
    pub fn take_lost(&mut self) -> Option<String> {
        self.lost.take()
    }

    /// Refuse the first run after the transaction ended without the tab
    /// knowing: its statements would commit one by one.
    pub fn refuse_if_lost(&mut self) -> Result<(), String> {
        match self.take_lost() {
            Some(reason) => Err(format!(
                "{reason} Nothing was run. Run it again to go on without that transaction."
            )),
            None => Ok(()),
        }
    }

    fn idle_since(&self, now: Instant) -> Option<Duration> {
        self.pinned
            .as_ref()
            .map(|pinned| now.duration_since(pinned.last_used))
    }
}

/// Reject when a pinned session's database differs from the one a run or
/// export targets. `action` is the verb in the message ("run" or "export").
pub fn check_pinned_database(
    pinned: Option<&str>,
    requested: &str,
    action: &str,
) -> Result<(), String> {
    match pinned {
        Some(pinned) if pinned != requested => Err(format!(
            "This tab has an open transaction on database \"{pinned}\" \
             and cannot {action} on database \"{requested}\". End the \
             transaction (ROLLBACK or COMMIT) or switch back to \"{pinned}\"."
        )),
        _ => Ok(()),
    }
}

/// A pinned connection holds its transaction's locks until the tab ends it.
/// A tab abandoned mid-transaction would hold them indefinitely, so a
/// session untouched for this long is rolled back and released.
///
/// The host rolls idle transactions back after
/// `MANUAL_COMMIT_IDLE_TIMEOUT` and tells the tab. This sweep is the silent
/// backstop behind it, so it waits a few minutes longer: the host always gets
/// there first.
pub(crate) const MAX_IDLE: Duration = Duration::from_secs(35 * 60);

const SWEEP_INTERVAL: Duration = Duration::from_secs(60);

type SlotMap<C> = HashMap<String, Arc<Mutex<Slot<C>>>>;

/// The pinned sessions of one driver.
pub struct PinnedSessions<C> {
    /// Names the driver in the log.
    label: &'static str,
    slots: OnceLock<Mutex<SlotMap<C>>>,
    sweeper: Once,
}

impl<C: PinnedConnection> PinnedSessions<C> {
    pub const fn new(label: &'static str) -> Self {
        Self {
            label,
            slots: OnceLock::new(),
            sweeper: Once::new(),
        }
    }

    fn slots(&self) -> &Mutex<SlotMap<C>> {
        self.slots.get_or_init(Default::default)
    }

    /// Lock `session_id`'s slot, waiting for any run already holding it.
    pub async fn lock(&'static self, session_id: &str) -> OwnedMutexGuard<Slot<C>> {
        // The sweep also forgets the empty slots every run leaves behind.
        self.sweeper.call_once(|| {
            tokio::spawn(async move {
                let mut timer = tokio::time::interval(SWEEP_INTERVAL);
                loop {
                    timer.tick().await;
                    self.sweep_idle(MAX_IDLE).await;
                }
            });
        });
        let slot = self
            .slots()
            .lock()
            .await
            .entry(session_id.to_string())
            .or_default()
            .clone();
        slot.lock_owned().await
    }

    /// Roll back and release every session idle past `max_idle`, and forget
    /// slots nothing holds. A slot a run holds is skipped.
    pub async fn sweep_idle(&self, max_idle: Duration) {
        let mut expired = Vec::new();
        {
            let now = Instant::now();
            self.slots().lock().await.retain(|_, slot| {
                let Ok(mut guard) = slot.try_lock() else {
                    return true;
                };
                if guard.idle_since(now).is_some_and(|idle| idle > max_idle) {
                    expired.extend(guard.take());
                    guard.mark_lost(format!(
                        "The transaction was rolled back after {} minutes without activity.",
                        max_idle.as_secs() / 60
                    ));
                }
                // Kept while it holds something the tab still has to learn,
                // or while a run waits on it.
                guard.pinned.is_some() || guard.lost.is_some() || Arc::strong_count(slot) > 1
            });
        }
        if expired.is_empty() {
            return;
        }
        log::info!(
            "{}: releasing {} pinned session(s) idle for over {} minutes",
            self.label,
            expired.len(),
            max_idle.as_secs() / 60
        );
        for conn in expired {
            conn.discard().await;
        }
    }

    /// Roll back and release the connection pinned to `session_id`, if any,
    /// after any run still in flight for it finishes.
    pub async fn release(&'static self, session_id: &str) {
        let mut slot = self.lock(session_id).await;
        slot.lost = None;
        if let Some(conn) = slot.take() {
            log::info!("{}: releasing pinned session {session_id}", self.label);
            conn.discard().await;
        }
    }

    /// Roll back and release every pinned connection, on shutdown. A session
    /// a run still holds is skipped rather than waited for: its connection
    /// closes with the process.
    pub async fn release_all(&self) {
        let mut conns = Vec::new();
        // A busy slot stays in the map, so the run holding it pins into a tracked slot.
        self.slots().lock().await.retain(|_, slot| {
            let Ok(mut guard) = slot.try_lock() else {
                return true;
            };
            conns.extend(guard.take());
            // A run that has the slot but not its lock yet still pins into it.
            Arc::strong_count(slot) > 1
        });
        if conns.is_empty() {
            return;
        }
        log::info!(
            "{}: releasing {} pinned session(s)",
            self.label,
            conns.len()
        );
        for conn in conns {
            conn.discard().await;
        }
    }

    /// Whether `session_id` holds a pinned connection, once any run in
    /// flight for it finished. A connection the server has closed holds no
    /// transaction any more, so it is let go.
    pub async fn is_pinned(&self, session_id: &str) -> bool {
        let Some(slot) = self.slots().lock().await.get(session_id).cloned() else {
            return false;
        };
        let mut slot = slot.lock().await;
        if slot.conn_mut().is_some_and(|conn| conn.hung_up()) {
            log::info!(
                "{}: the server closed pinned session {session_id}",
                self.label
            );
            if let Some(conn) = slot.take() {
                conn.discard().await;
            }
        }
        slot.pinned.is_some()
    }
}

#[cfg(test)]
#[path = "pinned_sessions_tests.rs"]
mod tests;
