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

/// MySQL compares text with a number as doubles, which hold 53 bits.
#[tokio::test]
#[ignore = "requires a disposable MySQL/MariaDB server"]
async fn a_long_number_as_key_hits_its_own_row() {
    let schema = "CREATE TABLE messages (id VARCHAR(30) PRIMARY KEY, body TEXT); \
         INSERT INTO messages VALUES ('1234567890123456789', 'a'), ('1234567890123456790', 'b'), \
         ('01234567890123456790', 'c'); \
         CREATE TABLE counters (id BIGINT UNSIGNED PRIMARY KEY, body TEXT); \
         INSERT INTO counters VALUES (18446744073709551614, 'a'), (18446744073709551615, 'b'), \
         (9223372036854775806, 'c'), (9223372036854775807, 'd'); \
         CREATE TABLE tokens (id VARBINARY(36) PRIMARY KEY); \
         INSERT INTO tokens VALUES ('1234567890123456789')";
    with_database(schema, |params| async move {
        // The row it is for is gone; its neighbour must not take its place.
        let gone = row(&[("id", json!("1234567890123456790"))]);
        assert_eq!(mysql::delete_record(&params, "tokens", &gone).await, Ok(0));

        let key = row(&[("id", json!("1234567890123456790"))]);
        let updated =
            mysql::update_record(&params, "messages", &key, "body", json!("new"), 1024).await;
        assert_eq!(updated, Ok(1));
        let all = "SELECT id, body FROM messages ORDER BY body";
        assert_eq!(
            rows(&params, all).await,
            [
                ["1234567890123456789", "a"],
                ["01234567890123456790", "c"],
                ["1234567890123456790", "new"]
            ]
        );
        assert_eq!(
            mysql::delete_record(&params, "messages", &key).await,
            Ok(1)
        );
        assert_eq!(rows(&params, all).await.len(), 2);

        for (id, left) in [("18446744073709551615", "acd"), ("9223372036854775806", "ad")] {
            let key = row(&[("id", json!(id))]);
            assert_eq!(
                mysql::delete_record(&params, "counters", &key).await,
                Ok(1)
            );
            let bodies = rows(&params, "SELECT body FROM counters ORDER BY body").await;
            let bodies: String = bodies.iter().map(|row| row[0].as_str().unwrap()).collect();
            assert_eq!(bodies, left);
        }
    })
    .await;
}

#[tokio::test]
#[ignore = "requires a disposable MySQL/MariaDB server"]
async fn typed_text_is_stored_as_typed() {
    let schema = "CREATE TABLE notes (id INT PRIMARY KEY, body TEXT, place POINT, big BIGINT); \
         INSERT INTO notes (id, body) VALUES (1, 'a'), (2, 'b'), (3, 'c')";
    with_database(schema, |params| async move {
        let key = row(&[("id", json!(1))]);
        for text in [
            "ST_AsText(POINT(1,2)) -- note",
            "ST_AsText(POINT(1,2))",
            "POINT(1 2)",
            "012345678901234567",
        ] {
            let updated =
                mysql::update_record(&params, "notes", &key, "body", json!(text), 1024).await;
            assert_eq!(updated, Ok(1), "{text}");
            assert_eq!(
                rows(&params, "SELECT body FROM notes ORDER BY id").await,
                [[text], ["b"], ["c"]]
            );
            let copy = row(&[("id", json!(4)), ("body", json!(text))]);
            assert_eq!(
                mysql::insert_record(&params, "notes", copy, 1024).await,
                Ok(1)
            );
            assert_eq!(
                rows(&params, "SELECT body FROM notes WHERE id = 4").await,
                [[text]]
            );
            mysql::delete_record(&params, "notes", &row(&[("id", json!(4))]))
                .await
                .unwrap();
        }

        for point in ["POINT(1 2)", "ST_GeomFromText('POINT(1 2)')"] {
            let updated =
                mysql::update_record(&params, "notes", &key, "place", json!(point), 1024).await;
            assert_eq!(updated, Ok(1), "{point}");
            let copy = row(&[
                ("id", json!(5)),
                ("body", json!("x")),
                ("place", json!(point)),
            ]);
            mysql::insert_record(&params, "notes", copy, 1024)
                .await
                .unwrap();
            let place = "SELECT ST_AsText(place) FROM notes WHERE id IN (1, 5)";
            assert_eq!(rows(&params, place).await, [["POINT(1 2)"], ["POINT(1 2)"]]);
            mysql::delete_record(&params, "notes", &row(&[("id", json!(5))]))
                .await
                .unwrap();
        }
        let big = json!("9007199254740993");
        mysql::update_record(&params, "notes", &key, "big", big.clone(), 1024)
            .await
            .unwrap();
        assert_eq!(
            rows(&params, "SELECT big FROM notes WHERE id = 1").await,
            [[big]]
        );
    })
    .await;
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
