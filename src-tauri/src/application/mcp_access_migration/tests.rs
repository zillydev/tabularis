use super::migrate;
use crate::application::persistence::load_config;
use crate::config::is_connection_readonly;
use crate::models::McpApprovalMode;
use crate::runtime::events::NoopRuntimeEvents;
use crate::runtime::paths::FixedRuntimePaths;
use crate::runtime::secrets::KeyringRuntimeSecrets;
use crate::runtime::RuntimeContext;
use serde_json::{json, Value};
use std::path::Path;
use std::sync::Arc;

fn runtime(root: &Path) -> RuntimeContext {
    RuntimeContext::new(
        Arc::new(FixedRuntimePaths::new(
            root.to_path_buf(),
            root.to_path_buf(),
        )),
        Arc::new(NoopRuntimeEvents),
        Arc::new(KeyringRuntimeSecrets),
    )
}

/// Runs the migration on connections `ids` and returns what MCP then enforces for
/// each: read-only, and the approval mode with the global one applied.
fn enforced(config: Value, ids: &[&str]) -> Vec<(bool, McpApprovalMode)> {
    let temp = tempfile::tempdir().unwrap();
    let runtime = runtime(temp.path());
    let connections: Vec<Value> = ids
        .iter()
        .map(|id| json!({"id": id, "name": id, "params": {"driver": "sqlite", "database": "x"}}))
        .collect();
    std::fs::write(temp.path().join("config.json"), config.to_string()).unwrap();
    std::fs::write(
        runtime.paths.connections_file(),
        json!({"groups": [], "connections": connections}).to_string(),
    )
    .unwrap();

    assert!(migrate(&runtime).unwrap());
    assert!(!migrate(&runtime).unwrap(), "runs once");

    let config = load_config(&runtime);
    let global = match config.mcp_approval_mode.as_deref() {
        Some("all") => McpApprovalMode::All,
        Some("off") => McpApprovalMode::Off,
        _ => McpApprovalMode::WritesOnly,
    };
    crate::persistence::load_connections(&runtime.paths.connections_file())
        .unwrap()
        .iter()
        .map(|connection| {
            let own = connection.params.mcp_approval_mode.flatten();
            (
                is_connection_readonly(&config, &connection.id),
                own.unwrap_or(global),
            )
        })
        .collect()
}

#[test]
fn keeps_every_level_set_for_a_connection() {
    let overrides = json!({"ro": "read_only", "all": "approve_all", "full": "full_access"});
    let config = json!({"mcpAccessDefault": "approve_writes", "mcpAccessOverrides": overrides});
    assert_eq!(
        enforced(config, &["ro", "all", "full", "other"]),
        [
            (true, McpApprovalMode::WritesOnly),
            (false, McpApprovalMode::All),
            (false, McpApprovalMode::Off),
            (false, McpApprovalMode::WritesOnly),
        ]
    );
}

#[test]
fn a_read_only_default_keeps_its_writable_exceptions() {
    let config = json!({
        "mcpAccessDefault": "read_only",
        "mcpAccessOverrides": {"writes": "approve_writes", "all": "approve_all"},
    });
    assert_eq!(
        enforced(config, &["writes", "all", "other"]),
        [
            (false, McpApprovalMode::WritesOnly),
            (false, McpApprovalMode::All),
            (true, McpApprovalMode::WritesOnly),
        ]
    );
}

#[test]
fn the_levels_replace_older_read_only_settings() {
    let config = json!({
        "mcpAccessDefault": "approve_all",
        "mcpReadonlyDefault": false,
        "mcpReadonlyConnections": ["a"],
        "mcpApprovalMode": "off",
    });
    assert_eq!(enforced(config, &["a"]), [(false, McpApprovalMode::All)]);
}

#[test]
fn leaves_a_config_without_levels_alone() {
    let temp = tempfile::tempdir().unwrap();
    let runtime = runtime(temp.path());
    assert!(!migrate(&runtime).unwrap());

    let path = temp.path().join("config.json");
    let content = r#"{"mcpAccessDefault":null,"mcpApprovalMode":"off"}"#;
    std::fs::write(&path, content).unwrap();
    assert!(!migrate(&runtime).unwrap());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), content);
}

#[test]
fn levels_that_cannot_be_converted_leave_every_connection_read_only() {
    for overrides in [json!({"a": "approve_all"}), json!("broken")] {
        let temp = tempfile::tempdir().unwrap();
        let runtime = runtime(temp.path());
        let content = json!({
            "mcpAccessDefault": "approve_writes",
            "mcpAccessOverrides": overrides,
            "mcpReadonlyConnections": ["a"],
            "mcpApprovalMode": "off",
        });
        std::fs::write(temp.path().join("config.json"), content.to_string()).unwrap();
        std::fs::write(runtime.paths.connections_file(), "{broken").unwrap();

        assert!(migrate(&runtime).is_err());
        let config = load_config(&runtime);
        assert!(is_connection_readonly(&config, "a"));
        assert_eq!(config.mcp_approval_mode.as_deref(), Some("all"));
        assert!(!migrate(&runtime).unwrap());
    }
}
