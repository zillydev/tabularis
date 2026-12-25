use super::*;
use crate::drivers::driver_trait::DatabaseDriver;
use crate::drivers::sqlite::SqliteDriver;
use crate::models::DatabaseSelection;
use crate::pool_manager::get_sqlite_pool;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{ConnectOptions, SqliteConnection};
use std::time::Duration;
use tempfile::NamedTempFile;

/// Counts to a number no test waits for.
const SLOW_COUNT: &str = "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n \
     WHERE i < 2000000000) SELECT COUNT(*) FROM n";
const SLOW_WRITE: &str = "INSERT INTO items (id) WITH RECURSIVE n(i) AS (SELECT 100 UNION ALL \
     SELECT i + 1 FROM n WHERE i < 2000000000) SELECT i FROM n";

/// A database with three rows in `items`, and a connection of its own that
/// sees only committed data.
struct Fixture {
    params: ConnectionParams,
    observer: SqliteConnection,
    _file: NamedTempFile,
}

impl Fixture {
    async fn new() -> Self {
        let file = NamedTempFile::new().unwrap();
        let path = file.path().to_str().unwrap().to_string();
        let mut observer = SqliteConnectOptions::new()
            .filename(&path)
            .busy_timeout(Duration::from_millis(200))
            .connect()
            .await
            .unwrap();
        observer
            .execute(sqlx::raw_sql(
                "CREATE TABLE items (id INTEGER PRIMARY KEY); INSERT INTO items VALUES (1), (2), (3)",
            ))
            .await
            .unwrap();
        let params = ConnectionParams {
            driver: "sqlite".to_string(),
            database: DatabaseSelection::Single(path),
            ..Default::default()
        };
        // As after connecting: several idle connections, handed out in turn.
        let pool = get_sqlite_pool(&params).await.unwrap();
        let mut warm = Vec::new();
        for _ in 0..5 {
            warm.push(pool.acquire().await.unwrap());
        }
        Self {
            params,
            observer,
            _file: file,
        }
    }

    async fn committed_rows(&mut self) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM items")
            .fetch_one(&mut self.observer)
            .await
            .unwrap()
    }

    /// Run one statement in `tab`, and return whether it is still inside a
    /// transaction.
    async fn run(&self, tab: &str, sql: &str) -> Result<bool, String> {
        SqliteDriver::new()
            .execute_query_in_session(
                &self.params,
                sql,
                None,
                1,
                None,
                Some(QuerySession::auto_commit(tab)),
            )
            .await
            .map(|(_, open)| open)
    }

    /// Run a script in `tab`, and return each statement's error.
    async fn script(&self, tab: Option<&str>, sql: &[&str]) -> (Vec<Option<String>>, bool) {
        let queries: Vec<String> = sql.iter().map(|sql| sql.to_string()).collect();
        let session = tab.map(QuerySession::auto_commit);
        let (results, open) =
            execute_batch_in_session(&self.params, &queries, None, 1, session, None)
                .await
                .unwrap();
        (results.into_iter().map(|r| r.error).collect(), open)
    }
}

fn tab() -> String {
    uuid::Uuid::new_v4().to_string()
}

#[tokio::test]
async fn a_rollback_in_a_later_run_undoes_the_delete() {
    let mut db = Fixture::new().await;
    let tab = tab();

    assert!(db.run(&tab, "BEGIN").await.unwrap());
    assert!(db.run(&tab, "DELETE FROM items").await.unwrap());
    assert_eq!(db.committed_rows().await, 3);
    assert!(!db.run(&tab, "ROLLBACK").await.unwrap());

    assert_eq!(db.committed_rows().await, 3);
    assert!(!in_transaction(&tab).await);
}

#[tokio::test]
async fn a_commit_in_a_later_run_keeps_the_delete() {
    let mut db = Fixture::new().await;
    let tab = tab();

    db.run(&tab, "BEGIN").await.unwrap();
    db.run(&tab, "DELETE FROM items WHERE id = 1")
        .await
        .unwrap();
    assert!(!db.run(&tab, "COMMIT").await.unwrap());

    assert_eq!(db.committed_rows().await, 2);
}

#[tokio::test]
async fn another_tab_stays_outside_the_transaction() {
    let mut db = Fixture::new().await;
    let (first, second) = (tab(), tab());

    db.run(&first, "BEGIN").await.unwrap();
    assert!(!db.run(&second, "DELETE FROM items").await.unwrap());
    db.run(&first, "ROLLBACK").await.unwrap();

    assert_eq!(db.committed_rows().await, 0);
}

#[tokio::test]
async fn closing_the_tab_rolls_back_and_frees_the_database() {
    let mut db = Fixture::new().await;
    let tab = tab();
    db.run(&tab, "BEGIN").await.unwrap();
    db.run(&tab, "DELETE FROM items").await.unwrap();

    release(&tab).await;

    assert_eq!(db.committed_rows().await, 3);
    db.observer
        .execute("INSERT INTO items VALUES (4)")
        .await
        .expect("no lock is left behind");
}

#[tokio::test]
async fn the_commit_and_rollback_buttons_end_the_transaction() {
    let mut db = Fixture::new().await;
    let tab = tab();

    db.run(&tab, "BEGIN").await.unwrap();
    db.run(&tab, "DELETE FROM items WHERE id = 1")
        .await
        .unwrap();
    rollback(&tab).await.unwrap();
    assert_eq!(db.committed_rows().await, 3);

    db.run(&tab, "BEGIN").await.unwrap();
    db.run(&tab, "DELETE FROM items WHERE id = 1")
        .await
        .unwrap();
    commit(&tab).await.unwrap();
    assert_eq!(db.committed_rows().await, 2);
    assert!(!in_transaction(&tab).await);
}

#[tokio::test]
async fn a_refused_commit_keeps_the_transaction() {
    let mut db = Fixture::new().await;
    let tab = tab();
    db.observer
        .execute(
            "CREATE TABLE child (item INTEGER REFERENCES items(id) DEFERRABLE INITIALLY DEFERRED)",
        )
        .await
        .unwrap();
    db.run(&tab, "BEGIN").await.unwrap();
    db.run(&tab, "INSERT INTO child VALUES (99)").await.unwrap();

    assert!(commit(&tab).await.is_err());
    assert!(in_transaction(&tab).await, "it can still be fixed");

    rollback(&tab).await.unwrap();
}

/// Without a tab nobody can end the transaction, and a later write on the
/// same connection would report success and vanish with it.
#[tokio::test]
async fn a_script_without_a_tab_leaves_no_transaction_in_the_pool() {
    let mut db = Fixture::new().await;

    let script = ["BEGIN".to_string(), "DELETE FROM items".to_string()];
    let error = execute_batch_in_session(&db.params, &script, None, 1, None, None)
        .await
        .unwrap_err();
    assert_eq!(error, NO_TAB_FOR_TRANSACTION);

    assert_eq!(db.committed_rows().await, 3);
    for id in 10..16 {
        let sql = format!("INSERT INTO items VALUES ({id})");
        crate::drivers::sqlite::execute_query(&db.params, &sql, None, 1)
            .await
            .unwrap();
    }
    assert_eq!(db.committed_rows().await, 9);
}

#[tokio::test]
async fn a_failed_statement_stops_the_script_before_its_commit() {
    let mut db = Fixture::new().await;
    let script = [
        "BEGIN",
        "INSERT INTO archive SELECT * FROM items",
        "DELETE FROM items",
        "COMMIT",
    ];
    let tab = tab();
    let (errors, open) = db.script(Some(&tab), &script).await;
    assert!(errors[1].as_deref().unwrap().contains("no such table"));
    assert_eq!(
        errors[2..],
        [
            Some(not_run_after_failure(true)),
            Some(not_run_after_failure(true))
        ]
    );
    assert!(open, "the tab decides how it ends");
    rollback(&tab).await.unwrap();

    let (errors, _) = db.script(None, &script).await;
    assert_eq!(errors[3], Some(not_run_after_failure(false)));
    let (errors, _) = db.script(Some(&tab), &script[1..3]).await;
    assert!(errors.iter().all(Option::is_some));
    assert_eq!(db.committed_rows().await, 3);
}

/// A setting left behind would change what later grid saves do.
#[tokio::test]
async fn a_pragma_lasts_for_its_run_and_is_refused_on_its_own() {
    let db = Fixture::new().await;
    let tab = tab();
    let (errors, _) = db
        .script(Some(&tab), &["PRAGMA foreign_keys = OFF", "SELECT 1"])
        .await;
    assert_eq!(errors, [None, None]);
    let error = db.run(&tab, "PRAGMA foreign_keys = OFF").await.unwrap_err();
    assert_eq!(error, SETTING_HAS_NO_EFFECT);

    for _ in 0..6 {
        let setting =
            crate::drivers::sqlite::execute_query(&db.params, "PRAGMA foreign_keys", None, 1)
                .await
                .unwrap();
        assert_eq!(setting.rows, [[serde_json::json!(1)]]);
    }
}

#[tokio::test]
async fn statements_after_a_lost_transaction_do_not_run() {
    let mut db = Fixture::new().await;
    let tab = tab();
    db.run(&tab, "BEGIN").await.unwrap();

    let (errors, open) = db
        .script(
            Some(&tab),
            &[
                "INSERT OR ROLLBACK INTO items VALUES (1)",
                "DELETE FROM items",
            ],
        )
        .await;

    assert!(!open);
    assert!(errors[0].as_deref().unwrap().ends_with(ROLLED_BACK));
    assert_eq!(errors[1].as_deref(), Some(NOT_RUN_ROLLED_BACK));
    assert_eq!(db.committed_rows().await, 3);
}

/// Press Stop once the statement runs, and wait until the tab is settled.
async fn stop_midway(db: &Fixture, tab: &str, sql: &str) {
    let run = tokio::time::timeout(Duration::from_millis(300), db.run(tab, sql));
    assert!(run.await.is_err(), "the statement was still running");
    in_transaction(tab).await;
}

#[tokio::test]
async fn stopping_a_read_keeps_the_transaction() {
    let mut db = Fixture::new().await;
    let tab = tab();
    db.run(&tab, "BEGIN").await.unwrap();
    db.run(&tab, "DELETE FROM items WHERE id = 1")
        .await
        .unwrap();

    stop_midway(&db, &tab, SLOW_COUNT).await;

    assert!(in_transaction(&tab).await);
    commit(&tab).await.unwrap();
    assert_eq!(db.committed_rows().await, 2);
}

#[tokio::test]
async fn a_commit_after_a_stopped_write_says_the_transaction_is_gone() {
    let mut db = Fixture::new().await;
    let tab = tab();
    db.run(&tab, "BEGIN").await.unwrap();
    db.run(&tab, "DELETE FROM items WHERE id = 1")
        .await
        .unwrap();

    stop_midway(&db, &tab, SLOW_WRITE).await;

    let error = commit(&tab).await.unwrap_err();
    assert!(error.contains("rolled back"), "{error}");
    assert_eq!(db.committed_rows().await, 3);
}

#[tokio::test]
async fn the_first_run_after_an_idle_rollback_is_refused() {
    let mut db = Fixture::new().await;
    let tab = tab();
    db.run(&tab, "BEGIN").await.unwrap();
    db.run(&tab, "DELETE FROM items WHERE id = 1")
        .await
        .unwrap();
    // What the idle sweep does.
    let mut slot = SESSIONS.lock(&tab).await;
    slot.take().unwrap().discard().await;
    slot.mark_lost("The transaction was rolled back.".to_string());
    drop(slot);

    let error = db.run(&tab, "DELETE FROM items").await.unwrap_err();
    assert!(error.contains("Nothing was run"), "{error}");
    assert_eq!(db.committed_rows().await, 3);
    assert!(!db
        .run(&tab, "DELETE FROM items WHERE id = 1")
        .await
        .unwrap());
}

#[tokio::test]
async fn a_cancelled_export_stops_and_keeps_the_transaction() {
    let mut db = Fixture::new().await;
    let tab = tab();
    db.run(&tab, "BEGIN").await.unwrap();
    db.run(&tab, "DELETE FROM items WHERE id = 1")
        .await
        .unwrap();

    let export =
        crate::drivers::sqlite::export::stream_query(&db.params, SLOW_COUNT, Some(&tab), |_, _| {
            Ok(())
        });
    let cancelled = tokio::time::timeout(Duration::from_millis(200), export).await;
    assert!(cancelled.is_err(), "the export was still running");

    tokio::time::timeout(Duration::from_secs(3), commit(&tab))
        .await
        .expect("the tab is free again")
        .unwrap();
    assert_eq!(db.committed_rows().await, 2);
}

#[tokio::test]
async fn a_table_others_refer_to_is_not_dropped() {
    let mut db = Fixture::new().await;
    db.observer
        .execute(sqlx::raw_sql(
            "CREATE TABLE child (item INTEGER REFERENCES Items(id) ON DELETE CASCADE); \
             CREATE TABLE tree (id INTEGER PRIMARY KEY, up INTEGER REFERENCES tree(id))",
        ))
        .await
        .unwrap();
    let driver = SqliteDriver::new();
    let error = driver
        .get_drop_table_sql(&db.params, "items", None)
        .await
        .unwrap_err();
    assert!(error.contains("child"), "{error}");
    for free in ["child", "tree"] {
        let sql = driver.get_drop_table_sql(&db.params, free, None).await;
        assert_eq!(sql, Ok(None), "{free}: the usual DROP TABLE");
    }
}

#[tokio::test]
async fn an_export_reads_the_uncommitted_rows_and_keeps_the_transaction() {
    let mut db = Fixture::new().await;
    let tab = tab();
    db.run(&tab, "BEGIN").await.unwrap();
    db.run(&tab, "DELETE FROM items WHERE id > 1")
        .await
        .unwrap();

    let mut rows = 0;
    crate::drivers::sqlite::export::stream_query(
        &db.params,
        "SELECT id FROM items",
        Some(&tab),
        |_, _| {
            rows += 1;
            Ok(())
        },
    )
    .await
    .unwrap();

    assert_eq!(rows, 1);
    assert!(in_transaction(&tab).await);
    rollback(&tab).await.unwrap();
    assert_eq!(db.committed_rows().await, 3);
}
