use crate::application::desktop_windows;
use crate::preferences::*;
use tauri::{AppHandle, Manager, Window};

#[tauri::command]
pub async fn save_editor_preferences(
    app: AppHandle,
    window: Window,
    connection_id: String,
    preferences: EditorPreferences,
) -> Result<(), String> {
    desktop_windows::save_tabs(
        &app.state::<crate::runtime::RuntimeContext>(),
        &connection_id,
        window.label(),
        preferences,
    )
}

#[tauri::command]
pub async fn load_editor_preferences(
    app: AppHandle,
    window: Window,
    connection_id: String,
) -> Result<Option<EditorPreferences>, String> {
    desktop_windows::load_tabs(
        &app.state::<crate::runtime::RuntimeContext>(),
        &connection_id,
        window.label(),
    )
}

#[tauri::command]
pub async fn delete_editor_preferences(
    app: AppHandle,
    connection_id: String,
) -> Result<(), String> {
    crate::application::persistence::delete_editor_preferences_for_desktop(
        &app.state::<crate::runtime::RuntimeContext>(),
        &connection_id,
    )
}
