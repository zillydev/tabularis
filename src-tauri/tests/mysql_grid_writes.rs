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
use std::sync::Arc;
use tabularis_lib::application::database_transfers::{
    dump_database, import_database, DumpDestination, ImportSource,
};
use tabularis_lib::clipboard_import::import_with_runtime;
use tabularis_lib::drivers::driver_trait::DatabaseDriver;
use tabularis_lib::drivers::mysql;
use tabularis_lib::drivers::registry::register_driver;
use tabularis_lib::models::{ColumnDefinition, ConnectionParams, DatabaseSelection};
use tabularis_lib::pool_manager::close_pool;
use tabularis_lib::runtime::{
    events::NoopRuntimeEvents, paths::FixedRuntimePaths, secrets::RuntimeSecrets,
    state::ApplicationState, RuntimeContext,
};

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

/// What another client sees, so only committed data.
async fn committed(params: &ConnectionParams, sql: &str) -> i64 {
    let options = MySqlConnectOptions::new()
        .host(params.host.as_deref().unwrap())
        .port(params.port.unwrap())
        .username(params.username.as_deref().unwrap())
        .password(params.password.as_deref().unwrap())
        .database(params.database.primary())
        .ssl_mode(MySqlSslMode::Required);
    let mut connection = MySqlConnection::connect_with(&options).await.unwrap();
    sqlx::query_scalar(sql)
        .fetch_one(&mut connection)
        .await
        .unwrap()
}

/// Saves more cells than the pool keeps connections for.
async fn save_many(params: &ConnectionParams) {
    for value in 1..=12 {
        let key = row(&[("id", json!(1))]);
        mysql::update_record(params, "users", &key, "n", json!(value), 1024)
            .await
            .unwrap();
    }
}

#[tokio::test]
#[ignore = "requires a disposable MySQL/MariaDB server"]
async fn a_typed_setting_does_not_reach_later_saves() {
    let schema = "CREATE TABLE users (id INT PRIMARY KEY, n INT); INSERT INTO users VALUES (1, 0)";
    with_database(schema, |params| async move {
        let other = format!("{}_staging", params.database.primary());
        for sql in [
            format!("CREATE DATABASE {other}"),
            format!("CREATE TABLE {other}.users (id INT PRIMARY KEY, n INT)"),
            format!("INSERT INTO {other}.users VALUES (1, 0)"),
        ] {
            mysql::execute_query(&params, &sql, None, 1, None)
                .await
                .unwrap();
        }
        let script = [
            format!("USE {other}"),
            "SET autocommit = 0".to_string(),
            "SELECT n FROM users".to_string(),
            "COMMIT".to_string(),
        ];
        let results = mysql::execute_batch(&params, &script, None, 1, None, None)
            .await
            .unwrap();
        assert!(results.iter().all(|result| result.error.is_none()));
        for alone in [&script[0], &script[1]] {
            let error = mysql::execute_query(&params, alone, None, 1, None)
                .await
                .unwrap_err();
            assert!(error.contains("on its own"), "{error}");
        }

        save_many(&params).await;
        assert_eq!(committed(&params, "SELECT n FROM users").await, 12);
        let staging = format!("SELECT n FROM {other}.users");
        assert_eq!(committed(&params, &staging).await, 0);
        mysql::execute_query(&params, &format!("DROP DATABASE {other}"), None, 1, None)
            .await
            .unwrap();
    })
    .await;
}

#[tokio::test]
#[ignore = "requires a disposable MySQL/MariaDB server"]
async fn renaming_a_column_keeps_its_collation() {
    let schema = "CREATE TABLE t (name VARCHAR(20) CHARACTER SET utf8mb4 COLLATE utf8mb4_bin) \
         DEFAULT CHARACTER SET latin1; INSERT INTO t VALUES ('日本')";
    with_database(schema, |params| async move {
        let column = |name: &str| -> ColumnDefinition {
            serde_json::from_value(json!({
                "name": name, "data_type": "varchar(20)", "is_nullable": true,
                "is_pk": false, "is_auto_increment": false, "default_value": null
            }))
            .unwrap()
        };
        let statements = mysql::MysqlDriver::new()
            .get_alter_column_sql_for_connection(
                &params,
                "t",
                column("name"),
                column("label"),
                None,
            )
            .await
            .unwrap();
        for sql in &statements {
            mysql::execute_query(&params, sql, None, 1, None)
                .await
                .unwrap();
        }
        assert_eq!(rows(&params, "SELECT label FROM t").await, [["日本"]]);
        let bin = "SELECT COUNT(*) FROM information_schema.columns \
             WHERE table_schema = DATABASE() AND collation_name = 'utf8mb4_bin'";
        assert_eq!(committed(&params, bin).await, 1);
    })
    .await;
}

#[tokio::test]
#[ignore = "requires a disposable MySQL/MariaDB server"]
async fn a_drop_hits_the_database_it_is_for() {
    let schema = "CREATE TABLE p (id INT PRIMARY KEY); \
         CREATE TABLE c (id INT, INDEX by_id (id), CONSTRAINT fk FOREIGN KEY (id) REFERENCES p (id))";
    with_database(schema, |params| async move {
        let other = format!("{}_archive", params.database.primary());
        for sql in [
            format!("CREATE DATABASE {other}"),
            format!("CREATE TABLE {other}.p (id INT PRIMARY KEY)"),
            format!(
                "CREATE TABLE {other}.c (id INT, INDEX by_id (id), \
                 CONSTRAINT fk FOREIGN KEY (id) REFERENCES {other}.p (id))"
            ),
        ] {
            mysql::execute_query(&params, &sql, None, 1, None)
                .await
                .unwrap();
        }
        let driver = mysql::MysqlDriver::new();
        let scope = Some(other.as_str());
        driver
            .drop_foreign_key(&params, "c", "fk", scope)
            .await
            .unwrap();
        driver
            .drop_index(&params, "c", "by_id", scope)
            .await
            .unwrap();

        for (database, left) in [(params.database.primary(), 1), (other.as_str(), 0)] {
            let indexes = format!(
                "SELECT COUNT(*) FROM information_schema.statistics \
                 WHERE table_schema = '{database}' AND index_name = 'by_id'"
            );
            assert_eq!(committed(&params, &indexes).await, left);
            let keys = format!(
                "SELECT COUNT(*) FROM information_schema.referential_constraints \
                 WHERE constraint_schema = '{database}'"
            );
            assert_eq!(committed(&params, &keys).await, left);
        }
        mysql::execute_query(&params, &format!("DROP DATABASE {other}"), None, 1, None)
            .await
            .unwrap();
    })
    .await;
}

struct NoSecrets;

impl RuntimeSecrets for NoSecrets {
    fn get(&self, _account: &str) -> Result<Option<String>, String> {
        Ok(None)
    }
    fn set(&self, _account: &str, _value: &str) -> Result<(), String> {
        Ok(())
    }
    fn delete(&self, _account: &str) -> Result<(), String> {
        Ok(())
    }
}

/// A runtime whose saved connection `mysql` is this server.
async fn saved_connection(params: &ConnectionParams) -> (RuntimeContext, tempfile::TempDir) {
    register_driver(mysql::MysqlDriver::new()).await;
    let dir = tempfile::tempdir().unwrap();
    let runtime = RuntimeContext::new(
        Arc::new(FixedRuntimePaths::new(dir.path().into(), dir.path().into())),
        Arc::new(NoopRuntimeEvents),
        Arc::new(NoSecrets),
    );
    let connections = json!({"groups": [], "connections": [
        {"id": "mysql", "name": "mysql", "params": params}
    ]});
    std::fs::write(
        runtime.paths.connections_file(),
        serde_json::to_string(&connections).unwrap(),
    )
    .unwrap();
    (runtime, dir)
}

#[tokio::test]
#[ignore = "requires a disposable MySQL/MariaDB server"]
async fn saves_after_a_failed_import_are_committed() {
    let schema = "CREATE TABLE users (id INT PRIMARY KEY, n INT); INSERT INTO users VALUES (1, 0)";
    with_database(schema, |params| async move {
        let (runtime, dir) = saved_connection(&params).await;
        let file = dir.path().join("dump.sql");
        std::fs::write(
            &file,
            "CREATE TABLE copy (id INT);\nINSERT INTO nowhere VALUES (1);\n",
        )
        .unwrap();
        let state = ApplicationState::default();
        let error = import_database(
            &runtime,
            &state.dump_cancellation,
            None,
            "mysql".to_string(),
            ImportSource::ServerPath(file),
            None,
            None,
            false,
        )
        .await
        .unwrap_err();
        assert!(error.contains("already replaced"), "{error}");

        let params = ConnectionParams {
            connection_id: Some("mysql".to_string()),
            ..params
        };
        save_many(&params).await;
        assert_eq!(committed(&params, "SELECT n FROM users").await, 12);
        close_pool(&params).await;
    })
    .await;
}

#[tokio::test]
#[ignore = "requires a disposable MySQL/MariaDB server"]
async fn a_replaced_table_is_never_missing() {
    let schema = "CREATE TABLE prices (sku INT PRIMARY KEY); INSERT INTO prices VALUES (1); \
         CREATE TABLE sales (sku INT, FOREIGN KEY (sku) REFERENCES prices (sku))";
    with_database(schema, |params| async move {
        let (runtime, _dir) = saved_connection(&params).await;
        let import = |table: &str, value: &str| {
            let request = serde_json::from_value(json!({
                "connection_id": "mysql", "table_name": table, "schema": null,
                "columns": [{"name": "n", "data_type": "INT", "is_nullable": true,
                    "is_pk": false, "is_auto_increment": false, "default_value": null}],
                "rows": [[value]], "create_table": true, "if_exists": "replace"
            }));
            import_with_runtime(&runtime, None, request.unwrap())
        };
        let error = import("prices", "2").await.unwrap_err();
        assert!(error.contains("sales"), "{error}");
        import("sales", "not a number").await.unwrap_err();
        let columns = "SELECT COUNT(*) FROM information_schema.columns \
             WHERE table_schema = DATABASE() AND column_name = 'sku'";
        assert_eq!(committed(&params, columns).await, 2);

        import("sales", "7").await.unwrap();
        import("fresh", "8").await.unwrap();
        assert_eq!(committed(&params, "SELECT n FROM sales").await, 7);
        assert_eq!(committed(&params, "SELECT n FROM fresh").await, 8);
        let tables =
            "SELECT COUNT(*) FROM information_schema.tables WHERE table_schema = DATABASE()";
        assert_eq!(committed(&params, tables).await, 3);
        let params = ConnectionParams {
            connection_id: Some("mysql".to_string()),
            ..params
        };
        close_pool(&params).await;
    })
    .await;
}

#[tokio::test]
#[ignore = "requires a disposable MySQL/MariaDB server"]
async fn pasted_backslashes_are_text() {
    with_database("CREATE TABLE paths (p TEXT)", |params| async move {
        let (runtime, _dir) = saved_connection(&params).await;
        let request = serde_json::from_value(json!({
            "connection_id": "mysql", "table_name": "paths", "schema": null,
            "columns": [{"name": "p", "data_type": "TEXT", "is_nullable": true,
                "is_pk": false, "is_auto_increment": false, "default_value": null}],
            "rows": [["C:\\temp\\new"], ["it's\\"]], "create_table": false, "if_exists": "append"
        }));
        import_with_runtime(&runtime, None, request.unwrap())
            .await
            .unwrap();
        assert_eq!(
            rows(&params, "SELECT p FROM paths").await,
            [["C:\\temp\\new"], ["it's\\"]]
        );
        let params = ConnectionParams {
            connection_id: Some("mysql".to_string()),
            ..params
        };
        close_pool(&params).await;
    })
    .await;
}

#[tokio::test]
#[ignore = "requires a disposable MySQL/MariaDB server"]
async fn a_restored_backup_holds_every_value_and_trigger() {
    let schema = "CREATE TABLE posts (id INT PRIMARY KEY, body LONGBLOB, note TEXT, \
         price DECIMAL(30,10), at DATETIME(6), flags BIT(9), \
         twice INT AS (id * 2) VIRTUAL); \
         INSERT INTO posts (id, body, note, price, at, flags) VALUES \
         (1, CONCAT(REPEAT('x', 30000), X'00FF'), 'a;\\n\\n-- no comment\\n#b;\\n\\\\n\\'', \
         12345678901234567890.0123456789, '2024-01-02 03:04:05.678901', b'101'), \
         (2, 'plain', NULL, NULL, NULL, NULL); \
         CREATE TABLE log (n INT AUTO_INCREMENT PRIMARY KEY, id INT); \
         CREATE TRIGGER logged AFTER INSERT ON posts FOR EACH ROW \
         BEGIN IF NEW.id > 0 THEN INSERT INTO log (id) VALUES (NEW.id); END IF; DO 1; END; \
         CREATE TRIGGER a_later_one AFTER INSERT ON posts FOR EACH ROW \
         IF NEW.id > 0 THEN INSERT INTO log (id) VALUES (-1); END IF; \
         SET sql_mode = 'NO_AUTO_VALUE_ON_ZERO'; \
         CREATE TABLE zeros (id INT AUTO_INCREMENT PRIMARY KEY, at DATETIME); \
         INSERT INTO zeros VALUES (0, '0000-00-00 00:00:00'), (1, NULL)";
    with_database(schema, |params| async move {
        let (runtime, dir) = saved_connection(&params).await;
        let file = dir.path().join("backup.sql");
        let state = "SELECT CONCAT_WS('|', id, SHA2(body, 256), HEX(note), price, at, flags + 0) \
             FROM posts ORDER BY id";
        let before = rows(&params, state).await;
        let modes = "SELECT trigger_name, sql_mode FROM information_schema.triggers \
             WHERE trigger_schema = DATABASE() ORDER BY trigger_name";
        let modes_before = rows(&params, modes).await;
        assert_eq!(modes_before.len(), 2);
        let application = ApplicationState::default();
        dump_database(
            &runtime,
            &application.dump_cancellation,
            None,
            "mysql".to_string(),
            DumpDestination::ServerPath(file.clone()),
            serde_json::from_value(json!({"structure": true, "data": true})).unwrap(),
            None,
            None,
        )
        .await
        .unwrap();
        mysql::execute_query(&params, "DELETE FROM posts", None, 1, None)
            .await
            .unwrap();
        import_database(
            &runtime,
            &application.dump_cancellation,
            None,
            "mysql".to_string(),
            ImportSource::ServerPath(file),
            None,
            None,
            false,
        )
        .await
        .unwrap();
        assert_eq!(rows(&params, state).await, before);
        let logged = "SELECT COUNT(*) FROM log";
        assert_eq!(committed(&params, logged).await, 0);
        mysql::execute_query(&params, "INSERT INTO posts (id) VALUES (3)", None, 1, None)
            .await
            .unwrap();
        assert_eq!(
            rows(&params, "SELECT id FROM log ORDER BY n").await,
            [[3], [-1]]
        );
        let zeros = "SELECT COUNT(*) FROM zeros WHERE id = 0 AND CAST(at AS CHAR) LIKE '0000%'";
        assert_eq!(committed(&params, zeros).await, 1);
        assert_eq!(rows(&params, modes).await, modes_before);
        let params = ConnectionParams {
            connection_id: Some("mysql".to_string()),
            ..params
        };
        close_pool(&params).await;
    })
    .await;
}

#[tokio::test]
#[ignore = "requires a disposable MySQL/MariaDB server"]
async fn a_json_document_keeps_its_large_numbers() {
    let schema = "CREATE TABLE docs (id INT PRIMARY KEY, doc JSON); \
         INSERT INTO docs VALUES (1, '{\"id\": 1234567890123456789, \"x\": 1}')";
    with_database(schema, |params| async move {
        let result = mysql::execute_query(&params, "SELECT doc FROM docs", None, 1, None)
            .await
            .unwrap();
        let sent = serde_json::to_value(&result).unwrap()["rows"][0][0].clone();
        assert_eq!(sent, json!(r#"{"x":1,"id":1234567890123456789}"#));
        let edited = sent.as_str().unwrap().replace("\"x\":1", "\"x\":2");
        let key = row(&[("id", json!(1))]);
        mysql::update_record(&params, "docs", &key, "doc", json!(edited), 1024)
            .await
            .unwrap();
        let stored = "SELECT CONCAT(JSON_TYPE(doc), doc->'$.id', '/', doc->'$.x') FROM docs";
        assert_eq!(
            rows(&params, stored).await,
            [["OBJECT1234567890123456789/2"]]
        );
    })
    .await;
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
        assert_eq!(mysql::delete_record(&params, "messages", &key).await, Ok(1));
        assert_eq!(rows(&params, all).await.len(), 2);

        for (id, left) in [
            ("18446744073709551615", "acd"),
            ("9223372036854775806", "ad"),
        ] {
            let key = row(&[("id", json!(id))]);
            assert_eq!(mysql::delete_record(&params, "counters", &key).await, Ok(1));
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
