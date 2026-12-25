//! Converts the fork's per-connection MCP access levels into the read-only list and
//! approval modes, because [`AppConfig`] drops the level fields on its first save.

use super::persistence::{update_config, CONFIG_FILE};
use crate::models::McpApprovalMode;
use crate::runtime::RuntimeContext;
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashMap;
use std::fs;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AccessLevels {
    mcp_access_default: String,
    mcp_access_overrides: Option<HashMap<String, String>>,
}

fn is_read_only(level: &str) -> bool {
    level == "read_only"
}

fn approval_mode(level: &str) -> McpApprovalMode {
    match level {
        "full_access" => McpApprovalMode::Off,
        "approve_all" => McpApprovalMode::All,
        _ => McpApprovalMode::WritesOnly,
    }
}

/// Returns whether there were levels to convert. When they cannot be, every
/// connection becomes read-only for MCP, because the levels are lost on the next save.
pub fn migrate(runtime: &RuntimeContext) -> Result<bool, String> {
    let path = runtime.paths.config_dir().join(CONFIG_FILE);
    if !path.exists() {
        return Ok(false);
    }
    let content = fs::read_to_string(&path).map_err(|error| error.to_string())?;
    let config: Value = serde_json::from_str(&content).map_err(|error| error.to_string())?;
    if config.get("mcpAccessDefault").is_none_or(Value::is_null) {
        return Ok(false);
    }
    let converted = serde_json::from_value(config)
        .map_err(|error| error.to_string())
        .and_then(|levels| convert(runtime, levels));
    if let Err(error) = converted {
        update_config(runtime, |config| {
            config.mcp_readonly_default = Some(true);
            config.mcp_readonly_connections = Some(Vec::new());
            config.mcp_approval_mode = Some("all".to_string());
        })?;
        return Err(error);
    }
    Ok(true)
}

fn convert(runtime: &RuntimeContext, levels: AccessLevels) -> Result<(), String> {
    let default_level = levels.mcp_access_default;
    let overrides = levels.mcp_access_overrides.unwrap_or_default();
    let default_mode = approval_mode(&default_level);

    // Connections first: the config write removes the levels.
    let connections_path = runtime.paths.connections_file();
    let needs_own_mode = |id: &str| {
        overrides
            .get(id)
            .map(|level| approval_mode(level))
            .filter(|mode| *mode != default_mode)
    };
    if connections_path.exists() && overrides.keys().any(|id| needs_own_mode(id).is_some()) {
        crate::persistence::update_connections_file(&connections_path, |file| {
            for connection in &mut file.connections {
                if let Some(mode) = needs_own_mode(&connection.id) {
                    connection.params.mcp_approval_mode = Some(Some(mode));
                }
            }
            Ok(())
        })?;
    }

    let read_only_by_default = is_read_only(&default_level);
    // The list holds the exceptions to the default.
    let mut exceptions: Vec<String> = overrides
        .iter()
        .filter(|(_, level)| is_read_only(level) != read_only_by_default)
        .map(|(id, _)| id.clone())
        .collect();
    exceptions.sort();
    update_config(runtime, |config| {
        config.mcp_readonly_default = Some(read_only_by_default);
        config.mcp_readonly_connections = Some(exceptions);
        config.mcp_approval_mode = Some(
            match default_mode {
                McpApprovalMode::All => "all",
                McpApprovalMode::WritesOnly => "writes_only",
                McpApprovalMode::Off => "off",
            }
            .to_string(),
        );
    })
    .map(|_| ())
}

#[cfg(test)]
mod tests;
