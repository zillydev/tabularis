use super::*;
use crate::runtime::events::RuntimeEvents;
use crate::runtime::paths::FixedRuntimePaths;
use crate::runtime::secrets::KeyringRuntimeSecrets;
use serde_json::json;
use std::sync::Arc;

#[derive(Default)]
struct RecordingEvents(Mutex<Vec<(String, Value)>>);

impl RuntimeEvents for RecordingEvents {
    fn emit(&self, event: &str, payload: Value) -> Result<(), String> {
        self.0.lock().unwrap().push((event.to_string(), payload));
        Ok(())
    }
}

/// A connection id of its own, because the registry is shared by the whole process.
struct Fixture {
    runtime: RuntimeContext,
    connection: String,
    events: Arc<RecordingEvents>,
    _dir: tempfile::TempDir,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let connection = uuid::Uuid::new_v4().to_string();
    let events = Arc::new(RecordingEvents::default());
    let runtime = RuntimeContext::new(
        Arc::new(FixedRuntimePaths::new(dir.path().into(), dir.path().into())),
        events.clone(),
        Arc::new(KeyringRuntimeSecrets),
    );
    std::fs::write(
        runtime.paths.connections_file(),
        json!({"connections": [
            {"id": connection, "name": "db", "params": {"driver": "sqlite", "database": "x"}}
        ]})
        .to_string(),
    )
    .unwrap();
    Fixture {
        runtime,
        connection,
        events,
        _dir: dir,
    }
}

impl Fixture {
    /// Opens the connection in a window and returns the ids of the tabs it shows.
    fn open(&self, window: &str) -> Vec<String> {
        let tabs = self.load(window);
        register(&self.connection, window);
        tabs
    }

    fn load(&self, window: &str) -> Vec<String> {
        ids(load_tabs(&self.runtime, &self.connection, window).unwrap())
    }

    fn save(&self, window: &str, tabs: &[&str]) {
        self.save_texts(window, &tabs.iter().map(|id| (*id, "")).collect::<Vec<_>>());
    }

    fn save_texts(&self, window: &str, tabs: &[(&str, &str)]) {
        let preferences = EditorPreferences {
            tabs: tabs
                .iter()
                .map(|(id, query)| json!({"id": id, "query": query}))
                .collect(),
            active_tab_id: tabs.first().map(|(id, _)| id.to_string()),
        };
        save_tabs(&self.runtime, &self.connection, window, preferences).unwrap();
    }

    fn on_disk(&self) -> Vec<String> {
        ids(load_editor_preferences_for_desktop(&self.runtime, &self.connection).unwrap())
    }

    async fn close(&self, window: &str) {
        disconnect(&self.runtime, &self.connection, window, false)
            .await
            .unwrap();
    }

    fn closed_everywhere(&self) -> Vec<Value> {
        self.events
            .0
            .lock()
            .unwrap()
            .iter()
            .filter(|(event, _)| event == CLOSED_EVERYWHERE_EVENT)
            .map(|(_, payload)| payload.clone())
            .collect()
    }
}

fn ids(preferences: Option<EditorPreferences>) -> Vec<String> {
    preferences
        .map(|preferences| {
            preferences
                .tabs
                .iter()
                .filter_map(tab_id)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn a_second_window_does_not_get_the_tabs_of_the_first() {
    let db = fixture();
    db.save("setup", &["a", "b"]);
    assert_eq!(db.open("one"), ["a", "b"]);
    assert!(db.open("two").is_empty());
}

#[test]
fn windows_do_not_overwrite_each_others_tabs() {
    let db = fixture();
    db.open("one");
    db.open("two");
    db.save("one", &["a", "b"]);
    db.save("two", &["x"]);
    db.save("one", &["b", "c"]);
    assert_eq!(db.on_disk(), ["b", "c", "x"], "a was closed, x is kept");
    db.save("two", &[]);
    assert_eq!(db.on_disk(), ["b", "c"]);
}

#[test]
fn a_window_cannot_save_a_tab_another_one_shows() {
    let db = fixture();
    db.open("one");
    db.open("two");
    db.save_texts("one", &[("a", "typed text")]);
    db.save_texts("two", &[("a", "old text"), ("x", "")]);
    let saved = load_editor_preferences_for_desktop(&db.runtime, &db.connection)
        .unwrap()
        .unwrap();
    assert_eq!(saved.tabs.len(), 2);
    assert_eq!(saved.tabs[0]["query"], "typed text");
}

#[tokio::test]
async fn tabs_of_a_closed_window_open_in_the_next_one() {
    let db = fixture();
    db.open("one");
    // Closing a window reaches the connections of every test, so its label is used once.
    db.open("closed with tabs");
    db.save("one", &["a"]);
    db.save("closed with tabs", &["x"]);
    window_closed(&db.runtime, "closed with tabs").await;
    db.save("one", &["a", "b"]);
    assert_eq!(db.on_disk(), ["a", "b", "x"]);
    assert_eq!(db.open("three"), ["x"]);
}

#[tokio::test]
async fn a_save_after_the_window_closed_claims_nothing() {
    let db = fixture();
    db.open("one");
    db.save("one", &["a"]);
    db.close("one").await;
    db.save("one", &["a"]);
    assert_eq!(db.open("two"), ["a"]);
}

#[test]
fn moving_a_connection_takes_its_tabs_along() {
    let db = fixture();
    db.open("main");
    db.save("main", &["a"]);
    transfer(&db.connection, "main", "own");
    db.save("main", &["a"]);
    assert!(is_open_in(&db.connection, "own"));
    assert!(!is_open_in(&db.connection, "main"));
    assert_eq!(db.load("own"), ["a"]);
    assert!(is_tab_elsewhere(&db.connection, "main", "a"));
    assert!(!is_tab_elsewhere(&db.connection, "own", "a"));
    assert!(db.load("main").is_empty());
}

#[tokio::test]
async fn a_window_that_is_still_connecting_holds_its_tabs() {
    let db = fixture();
    db.save("setup", &["a"]);
    assert_eq!(db.load("slow"), ["a"]);
    assert!(db.open("two").is_empty());
    register(&db.connection, "slow");
    db.save_texts("slow", &[("a", "edited")]);
    assert_eq!(db.on_disk(), ["a"]);

    db.close("slow").await;
    assert_eq!(db.open("three"), ["a"]);
}

#[test]
fn tabs_that_cannot_be_read_are_set_aside() {
    let db = fixture();
    db.save("one", &["a"]);
    let file = walk(db.runtime.paths.config_dir(), "preferences.json");
    std::fs::write(&file, "{broken").unwrap();
    assert!(load_tabs(&db.runtime, &db.connection, "one").is_err());
    db.save("one", &["b"]);
    assert_eq!(db.on_disk(), ["b"]);
    let kept = file.with_extension("unreadable.json");
    assert_eq!(std::fs::read_to_string(kept).unwrap(), "{broken");
}

fn walk(dir: &std::path::Path, name: &str) -> std::path::PathBuf {
    std::fs::read_dir(dir.join("preferences"))
        .unwrap()
        .map(|entry| entry.unwrap().path().join(name))
        .find(|path| path.exists())
        .unwrap()
}

fn manual_run(db: &Fixture, tab: &str) -> query_sessions::SessionOperation {
    let driver = Arc::new(crate::drivers::sqlite::SqliteDriver::new());
    query_sessions::register(None, &db.connection, tab, driver, true).unwrap()
}

fn pending(db: &Fixture, window: &str) -> Vec<String> {
    let mut ids: Vec<String> = open_transactions(&db.connection, window, false)
        .into_iter()
        .map(|transaction| transaction.session_id)
        .collect();
    ids.sort();
    ids
}

#[tokio::test]
async fn disconnecting_one_window_keeps_the_transactions_of_the_other() {
    let db = fixture();
    db.open("one");
    db.open("two");
    db.save("one", &["a"]);
    db.save("two", &["x"]);
    let _a = manual_run(&db, "a");
    let _x = manual_run(&db, "x");
    assert_eq!(pending(&db, "one"), ["a"]);
    assert_eq!(pending(&db, "two"), ["x"]);
    assert_eq!(open_transactions(&db.connection, "one", true).len(), 2);

    db.close("one").await;
    assert_eq!(pending(&db, "two"), ["x"], "only a is released");
    db.close("one").await;
    db.load("connecting");
    db.close("connecting").await;
    assert_eq!(pending(&db, "two"), ["x"], "neither had anything to end");

    disconnect(&db.runtime, &db.connection, "one", true)
        .await
        .unwrap();
    assert!(pending(&db, "two").is_empty());
}

#[tokio::test]
async fn pools_close_with_the_last_window() {
    let db = fixture();
    db.open("one");
    db.open("closed last");
    crate::health_check::register_connection(db.connection.clone()).await;
    let is_active = || async {
        crate::health_check::active_connections()
            .await
            .contains(&db.connection)
    };
    db.close("one").await;
    assert!(is_active().await);
    window_closed(&db.runtime, "closed last").await;
    assert!(!is_active().await);
}

#[tokio::test]
async fn closing_everywhere_takes_the_connection_from_every_window() {
    let db = fixture();
    let other = fixture();
    db.open("one");
    db.open("two");
    other.open("two");
    disconnect(&db.runtime, &db.connection, "one", true)
        .await
        .unwrap();
    assert!(!is_open_in(&db.connection, "one"));
    assert!(!is_open_in(&db.connection, "two"));
    assert!(is_open_in(&other.connection, "two"));
    assert_eq!(
        db.closed_everywhere(),
        [json!({"connectionId": db.connection})]
    );
}

#[tokio::test]
async fn closing_one_window_does_not_detach_the_others() {
    let db = fixture();
    db.open("one");
    db.open("two");
    db.close("one").await;
    assert!(is_open_in(&db.connection, "two"));
    db.close("two").await;
    assert!(db.closed_everywhere().is_empty());
}

#[tokio::test]
async fn open_elsewhere_means_in_another_window() {
    let db = fixture();
    assert!(!is_open_elsewhere(&db.connection, "one"));
    db.open("one");
    assert!(!is_open_elsewhere(&db.connection, "one"));
    assert!(is_open_elsewhere(&db.connection, "two"));
    db.open("two");
    assert!(is_open_elsewhere(&db.connection, "one"));
    db.close("two").await;
    assert!(!is_open_elsewhere(&db.connection, "one"));
}
