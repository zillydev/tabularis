//! Which desktop window has which connection open, and which of its tabs.
//!
//! A tab belongs to one window at a time: its id names its database session, so a
//! tab shown twice would share a transaction and overwrite its saved text.

use super::persistence::{
    load_editor_preferences_for_desktop, save_editor_preferences_for_desktop,
    set_aside_editor_preferences,
};
use super::{connections, query_sessions};
use crate::preferences::EditorPreferences;
use crate::runtime::RuntimeContext;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, MutexGuard, OnceLock};

/// Tells every window to let go of a connection that [`disconnect`] closed everywhere.
pub const CLOSED_EVERYWHERE_EVENT: &str = "connection-closed-everywhere";

type TabIds = HashSet<String>;

/// The tabs of each connection id and window label. A window that is still
/// connecting has its entry already, because it shows the tabs from then on.
#[derive(Default)]
struct Windows(HashMap<String, HashMap<String, TabIds>>);

impl Windows {
    fn others<'a>(
        &'a self,
        connection_id: &str,
        window: &'a str,
    ) -> impl Iterator<Item = &'a TabIds> {
        self.0
            .get(connection_id)
            .into_iter()
            .flatten()
            .filter(move |(label, _)| *label != window)
            .map(|(_, tabs)| tabs)
    }

    fn tabs_elsewhere(&self, connection_id: &str, window: &str) -> TabIds {
        self.others(connection_id, window)
            .flatten()
            .cloned()
            .collect()
    }

    fn tabs_of(&mut self, connection_id: &str, window: &str) -> Option<&mut TabIds> {
        self.0.get_mut(connection_id)?.get_mut(window)
    }

    fn entry(&mut self, connection_id: &str, window: &str) -> &mut TabIds {
        self.0
            .entry(connection_id.to_string())
            .or_default()
            .entry(window.to_string())
            .or_default()
    }

    fn remove(&mut self, connection_id: &str, window: &str) -> Option<TabIds> {
        let windows = self.0.get_mut(connection_id)?;
        let removed = windows.remove(window);
        if windows.is_empty() {
            self.0.remove(connection_id);
        }
        removed
    }
}

/// Held across each read and write of the tab file, so two windows cannot take the same tab.
fn windows() -> MutexGuard<'static, Windows> {
    static WINDOWS: OnceLock<Mutex<Windows>> = OnceLock::new();
    WINDOWS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|error| error.into_inner())
}

fn tab_id(tab: &Value) -> Option<&str> {
    tab.get("id").and_then(Value::as_str)
}

fn tab_ids(tabs: &[Value]) -> TabIds {
    tabs.iter().filter_map(tab_id).map(str::to_string).collect()
}

pub fn register(connection_id: &str, window: &str) {
    windows().entry(connection_id, window);
}

/// The saved tabs no other window shows, which become this window's.
pub fn load_tabs(
    runtime: &RuntimeContext,
    connection_id: &str,
    window: &str,
) -> Result<Option<EditorPreferences>, String> {
    let mut windows = windows();
    let mut preferences = load_editor_preferences_for_desktop(runtime, connection_id)?;
    let elsewhere = windows.tabs_elsewhere(connection_id, window);
    if let Some(preferences) = &mut preferences {
        preferences
            .tabs
            .retain(|tab| tab_id(tab).is_none_or(|id| !elsewhere.contains(id)));
        if preferences
            .active_tab_id
            .as_ref()
            .is_some_and(|id| elsewhere.contains(id))
        {
            preferences.active_tab_id = None;
        }
    }
    *windows.entry(connection_id, window) = preferences
        .as_ref()
        .map(|preferences| tab_ids(&preferences.tabs))
        .unwrap_or_default();
    Ok(preferences)
}

/// Saves this window's tabs and keeps the saved ones that are not its own.
pub fn save_tabs(
    runtime: &RuntimeContext,
    connection_id: &str,
    window: &str,
    mut preferences: EditorPreferences,
) -> Result<(), String> {
    let mut windows = windows();
    let elsewhere = windows.tabs_elsewhere(connection_id, window);
    preferences
        .tabs
        .retain(|tab| tab_id(tab).is_none_or(|id| !elsewhere.contains(id)));
    let mine = tab_ids(&preferences.tabs);
    let claimed = windows.tabs_of(connection_id, window);
    let previously_mine = claimed.as_deref().cloned().unwrap_or_default();

    // Tabs of a window that is gone stay saved until a window loads them.
    let saved = match load_editor_preferences_for_desktop(runtime, connection_id) {
        Ok(saved) => saved.map(|saved| saved.tabs).unwrap_or_default(),
        Err(error) => {
            log::error!("The saved tabs of '{connection_id}' cannot be read: {error}");
            set_aside_editor_preferences(runtime, connection_id)?;
            Vec::new()
        }
    };
    let is_mine =
        |id: &str| mine.contains(id) || (previously_mine.contains(id) && !elsewhere.contains(id));
    let position = saved
        .iter()
        .position(|tab| tab_id(tab).is_some_and(is_mine))
        .unwrap_or(saved.len());
    let (before, after) = saved.split_at(position);
    let kept = |tabs: &[Value]| -> Vec<Value> {
        tabs.iter()
            .filter(|tab| tab_id(tab).is_some_and(|id| !is_mine(id)))
            .cloned()
            .collect()
    };
    let (before, after) = (kept(before), kept(after));
    let own = std::mem::take(&mut preferences.tabs);
    preferences.tabs = before.into_iter().chain(own).chain(after).collect();
    save_editor_preferences_for_desktop(runtime, connection_id, &preferences)?;
    // A save that arrives after the window closed the connection claims nothing.
    if let Some(claimed) = claimed {
        *claimed = mine;
    }
    Ok(())
}

/// Hands a connection and its tabs from one window to another.
pub fn transfer(connection_id: &str, from: &str, to: &str) {
    let mut windows = windows();
    if let Some(tabs) = windows.remove(connection_id, from) {
        *windows.entry(connection_id, to) = tabs;
    }
}

pub fn is_open_in(connection_id: &str, window: &str) -> bool {
    windows().tabs_of(connection_id, window).is_some()
}

pub fn is_open_elsewhere(connection_id: &str, window: &str) -> bool {
    windows().others(connection_id, window).next().is_some()
}

pub fn is_tab_elsewhere(connection_id: &str, window: &str, tab_id: &str) -> bool {
    windows()
        .others(connection_id, window)
        .any(|tabs| tabs.contains(tab_id))
}

/// Every window dropped the connection.
pub fn forget_connection(connection_id: &str) {
    windows().0.remove(connection_id);
}

/// Closes the connection in `window`. Its pools and the transactions of other
/// windows stay while another one has it, unless `everywhere`.
pub async fn disconnect(
    runtime: &RuntimeContext,
    connection_id: &str,
    window: &str,
    everywhere: bool,
) -> Result<(), String> {
    if everywhere {
        forget_connection(connection_id);
        // Before the pools close, so no window saves its edits in the meantime.
        let payload = serde_json::json!({"connectionId": connection_id});
        if let Err(error) = runtime.events.emit(CLOSED_EVERYWHERE_EVENT, payload) {
            log::error!("Failed to tell the windows that '{connection_id}' closed: {error}");
        }
        return connections::disconnect_connection(runtime, None, None, connection_id).await;
    }
    let kept = {
        let mut windows = windows();
        windows.remove(connection_id, window);
        let is_elsewhere = windows.others(connection_id, window).next().is_some();
        is_elsewhere.then(|| windows.tabs_elsewhere(connection_id, window))
    };
    match kept {
        Some(tabs) => {
            query_sessions::release_connection_except(runtime, connection_id, &tabs);
            Ok(())
        }
        None => connections::disconnect_connection(runtime, None, None, connection_id).await,
    }
}

pub async fn window_closed(runtime: &RuntimeContext, window: &str) {
    let ids: Vec<String> = windows()
        .0
        .iter()
        .filter(|(_, windows)| windows.contains_key(window))
        .map(|(id, _)| id.clone())
        .collect();
    for id in ids {
        if let Err(error) = disconnect(runtime, &id, window, false).await {
            log::warn!("Failed to disconnect '{id}' of closed window {window}: {error}");
        }
    }
}

/// The open transactions that [`disconnect`] would end.
pub fn open_transactions(
    connection_id: &str,
    window: &str,
    everywhere: bool,
) -> Vec<query_sessions::OpenTransaction> {
    let kept = if everywhere {
        TabIds::new()
    } else {
        windows().tabs_elsewhere(connection_id, window)
    };
    query_sessions::open_transactions(None, connection_id)
        .into_iter()
        .filter(|transaction| !kept.contains(&transaction.session_id))
        .collect()
}

#[cfg(test)]
mod tests;
