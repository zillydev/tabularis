use super::*;
use crate::drivers::sqlite::{delete_record, execute_query, update_record};
use crate::models::{ConnectionParams, DatabaseSelection};
use serde_json::{json, Value};
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{ConnectOptions, Executor};
use std::collections::HashMap;
use tempfile::NamedTempFile;

async fn database(schema: &str) -> (ConnectionParams, NamedTempFile) {
    let file = NamedTempFile::new().unwrap();
    let path = file.path().to_str().unwrap().to_string();
    SqliteConnectOptions::new()
        .filename(&path)
        .connect()
        .await
        .unwrap()
        .execute(sqlx::raw_sql(schema))
        .await
        .unwrap();
    let params = ConnectionParams {
        driver: "sqlite".to_string(),
        database: DatabaseSelection::Single(path),
        ..Default::default()
    };
    (params, file)
}

fn row(column: &str, value: Value) -> HashMap<String, Value> {
    HashMap::from([(column.to_string(), value)])
}

async fn rows(params: &ConnectionParams, sql: &str) -> Vec<Vec<Value>> {
    execute_query(params, sql, None, 1).await.unwrap().rows
}

#[tokio::test]
async fn rows_that_differ_only_in_columns_left_out_of_the_match_are_refused() {
    let (params, _file) = database(
        "CREATE TABLE readings (sensor TEXT, value REAL); \
         INSERT INTO readings VALUES ('a', 1.5), ('a', 2.5), ('a', 3.5), ('b', 1.5)",
    )
    .await;
    let before = rows(&params, "SELECT * FROM readings").await;
    let key = row("sensor", json!("a"));

    let error = delete_record(&params, "readings", &key).await.unwrap_err();
    assert_eq!(error, AMBIGUOUS_ROW);
    let error = update_record(&params, "readings", &key, "value", json!(9.5), 1024)
        .await
        .unwrap_err();
    assert_eq!(error, AMBIGUOUS_ROW);
    assert_eq!(rows(&params, "SELECT * FROM readings").await, before);

    let key = row("sensor", json!("b"));
    assert_eq!(delete_record(&params, "readings", &key).await, Ok(1));
}

#[tokio::test]
async fn one_of_several_exact_copies_is_written() {
    for schema in [
        "CREATE TABLE t (name TEXT, n INTEGER); INSERT INTO t VALUES ('x', 1), ('x', 1), ('x', 1)",
        "CREATE TABLE t (name TEXT, _rowid_ INTEGER); INSERT INTO t VALUES ('x', 1), ('x', 1), ('x', 1)",
    ] {
        let (params, _file) = database(schema).await;
        let key = row("name", json!("x"));
        assert_eq!(
            update_record(&params, "t", &key, "name", json!("y"), 1024).await,
            Ok(1)
        );
        assert_eq!(delete_record(&params, "t", &key).await, Ok(1));
        let left = rows(&params, "SELECT name FROM t ORDER BY name").await;
        assert_eq!(left, [[json!("x")], [json!("y")]]);
    }
}

#[tokio::test]
async fn rows_a_comparison_would_blur_are_refused() {
    for values in [
        "'a'), ('A'",
        "'a' || char(0) || 'x'), ('a' || char(0) || 'y'",
    ] {
        let (params, _file) = database(&format!(
            "CREATE TABLE t (k INTEGER, name TEXT COLLATE NOCASE); \
             INSERT INTO t (name) VALUES ({values}); UPDATE t SET k = 1"
        ))
        .await;
        let error = delete_record(&params, "t", &row("k", json!(1)))
            .await
            .unwrap_err();
        assert_eq!(error, AMBIGUOUS_ROW, "{values}");
    }
}

#[tokio::test]
async fn digits_in_a_text_column_keep_their_leading_zero() {
    let (params, _file) = database(
        "CREATE TABLE t (code TEXT PRIMARY KEY, n INTEGER); INSERT INTO t VALUES ('a', 1)",
    )
    .await;
    let code = "012345678901234567";
    let key = row("code", json!("a"));
    assert_eq!(
        update_record(&params, "t", &key, "code", json!(code), 9).await,
        Ok(1)
    );
    assert_eq!(rows(&params, "SELECT code FROM t").await, [[json!(code)]]);

    let id = "9007199254740993";
    let key = row("code", json!(code));
    assert_eq!(
        update_record(&params, "t", &key, "n", json!(id), 9).await,
        Ok(1)
    );
    let stored = rows(&params, "SELECT n, typeof(n) FROM t").await;
    assert_eq!(stored, [[json!(id), json!("integer")]]);
}

/// The grid sends its deletes at the same time, more than the pool has
/// connections.
#[tokio::test]
async fn many_writes_at_once_all_succeed() {
    let (params, _file) = database(
        "CREATE TABLE t (name TEXT, n INTEGER); \
         WITH RECURSIVE c(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM c WHERE i < 39) \
         INSERT INTO t SELECT 'x', i / 2 FROM c",
    )
    .await;
    let deletes = (0..20).map(|n| {
        let params = params.clone();
        async move { delete_record(&params, "t", &row("n", json!(n))).await }
    });
    for outcome in futures::future::join_all(deletes).await {
        assert_eq!(outcome, Ok(1));
    }
    assert_eq!(rows(&params, "SELECT COUNT(*) FROM t").await, [[json!(20)]]);
}
