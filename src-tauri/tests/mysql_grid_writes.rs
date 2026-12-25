//! Opt-in coverage of the data grid's writes on a real server: each one
//! changes the row it was made for, or nothing.
//!
//! Run against a disposable, TLS-enabled local MySQL/MariaDB server:
//! `cargo test --test mysql_grid_writes -- --ignored --test-threads=1`
//! Set TABULARIS_TEST_MYSQL=1 and TABULARIS_TEST_MYSQL_HOST, _PORT, _USER,
//! and _PASSWORD explicitly. The account must be able to create databases.
//! Each test creates a UUID-named database and drops only the database it created.

use futures::FutureExt;
use serde_json::{json, Value};
use sqlx::mysql::{MySqlConnectOptions, MySqlSslMode};
use sqlx::{Connection, Executor, MySqlConnection};
use std::collections::HashMap;
use std::future::Future;
use std::net::IpAddr;
use std::panic::AssertUnwindSafe;
use tabularis_lib::drivers::mysql;
use tabularis_lib::models::{ConnectionParams, DatabaseSelection};
use tabularis_lib::pool_manager::close_pool;

fn required_env(suffix: &str) -> String {
    let key = format!("TABULARIS_TEST_MYSQL{suffix}");
    std::env::var(&key).unwrap_or_else(|_| panic!("set {key} explicitly for the disposable server"))
}

/// Create a database with `schema`, run `test` over both wire protocols, each
/// time on fresh tables, and drop the database.
async fn with_database<F: Future<Output = ()>>(schema: &str, test: impl Fn(ConnectionParams) -> F) {
    assert_eq!(required_env(""), "1", "set TABULARIS_TEST_MYSQL=1");
    let host = required_env("_HOST");
    assert!(
        host == "localhost" || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback()),
        "this destructive fixture only accepts a local disposable server"
    );
    let port: u16 = required_env("_PORT").parse().expect("a port");
    let (username, password) = (required_env("_USER"), required_env("_PASSWORD"));
    let options = MySqlConnectOptions::new()
        .host(&host)
        .port(port)
        .username(&username)
        .password(&password)
        .ssl_mode(MySqlSslMode::Required);
    let mut admin = MySqlConnection::connect_with(&options)
        .await
        .expect("connect");
    for text_protocol in [false, true] {
        let database = format!("tabularis_test_{}", uuid::Uuid::new_v4().simple());
        admin
            .execute(sqlx::raw_sql(&format!(
                "CREATE DATABASE {database}; USE {database}; {schema}"
            )))
            .await
            .expect("create the fixture");
        let params = ConnectionParams {
            driver: "mysql".into(),
            host: Some(host.clone()),
            port: Some(port),
            username: Some(username.clone()),
            password: Some(password.clone()),
            ssl_mode: Some("required".into()),
            enable_cleartext_plugin: Some(text_protocol),
            database: DatabaseSelection::Single(database.clone()),
            ..Default::default()
        };
        let outcome = AssertUnwindSafe(test(params.clone())).catch_unwind().await;
        close_pool(&params).await;
        admin
            .execute(sqlx::raw_sql(&format!("DROP DATABASE {database}")))
            .await
            .expect("drop the fixture");
        if let Err(panic) = outcome {
            std::panic::resume_unwind(panic);
        }
    }
}

fn row(values: &[(&str, Value)]) -> HashMap<String, Value> {
    values
        .iter()
        .map(|(column, value)| (column.to_string(), value.clone()))
        .collect()
}

async fn rows(params: &ConnectionParams, sql: &str) -> Vec<Vec<Value>> {
    mysql::execute_query(params, sql, None, 1, None)
        .await
        .expect("read back")
        .rows
}

#[tokio::test]
#[ignore = "requires a disposable MySQL/MariaDB server"]
async fn rows_that_only_look_alike_are_refused() {
    let schema = "CREATE TABLE readings (sensor VARCHAR(20), value DOUBLE, note JSON); \
         INSERT INTO readings VALUES ('a', 1.5, '{}'), ('a', 2.5, '{}'), ('b', 1.5, '{}'), \
         ('c', 1.5, '[1]'), ('c', 1.5, '[2]'), ('d', 1.5, NULL), ('D', 1.5, NULL), \
         ('e', 1.5, '[1]'), ('e', 1.5, '[1]')";
    with_database(schema, |params| async move {
        let before = rows(&params, "SELECT * FROM readings").await;
        for sensor in ["a", "c", "d"] {
            let key = row(&[("sensor", json!(sensor))]);
            let error = mysql::delete_record(&params, "readings", &key)
                .await
                .unwrap_err();
            assert!(error.contains("no primary key"), "{error}");
            mysql::update_record(&params, "readings", &key, "value", json!(9), 1024)
                .await
                .unwrap_err();
        }
        assert_eq!(rows(&params, "SELECT * FROM readings").await, before);

        let single = row(&[("sensor", json!("b"))]);
        let updated =
            mysql::update_record(&params, "readings", &single, "value", json!(9), 1024).await;
        assert_eq!(updated, Ok(1));
        let copies = row(&[("sensor", json!("e"))]);
        assert_eq!(
            mysql::delete_record(&params, "readings", &copies).await,
            Ok(1),
            "one of two exact copies"
        );
        assert_eq!(
            rows(
                &params,
                "SELECT sensor, value FROM readings WHERE sensor IN ('b', 'e') ORDER BY sensor"
            )
            .await,
            [[json!("b"), json!(9.0)], [json!("e"), json!(1.5)]]
        );
    })
    .await;
}
