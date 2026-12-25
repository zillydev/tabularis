use crate::application::desktop_windows;
#[cfg(feature = "desktop")]
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder, Window};
use urlencoding::encode;

/// Window label for a connection opened in its own window. A window that does
/// not have the connection open focuses the existing one.
pub fn window_label(connection_id: &str) -> String {
    // Window labels only allow alphanumerics plus `-`, `/`, `:`, `_`, `.`.
    // Connection ids are UUID-like but sanitize defensively so any id is safe.
    let sanitized: String = connection_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("connection-window-{}", sanitized)
}

pub fn connection_route(connection_id: &str) -> String {
    format!(
        "/connections?connect={}&standalone=connection",
        encode(connection_id)
    )
}

/// Open (or focus) a standalone window bound to a specific connection. The new
/// window loads the shared connections route with a `connect` query parameter,
/// which the frontend reads on startup to auto-connect and jump to the editor.
/// A connection open in the calling window moves to the new one with its tabs.
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn open_connection_window(
    app: AppHandle,
    caller: Window,
    connection_id: String,
    title: Option<String>,
) -> Result<(), String> {
    let mut label = window_label(&connection_id);

    if let Some(window) = app.get_webview_window(&label) {
        if desktop_windows::is_open_in(&connection_id, caller.label()) {
            // The caller lets go of its tabs, so they need a window of their own.
            label = format!("{}-{}", label, ulid::Ulid::new());
        } else {
            let _ = window.unminimize();
            let _ = window.set_focus();
            return Ok(());
        }
    }

    let window_title = match title {
        Some(t) => format!("tabularis - {}", t),
        None => "tabularis".to_string(),
    };

    let url = connection_route(&connection_id);

    // Before the window exists, so it cannot ask for its tabs too early.
    desktop_windows::transfer(&connection_id, caller.label(), &label);
    let built = WebviewWindowBuilder::new(&app, &label, WebviewUrl::App(url.into()))
        .title(&window_title)
        .inner_size(1280.0, 800.0)
        .min_inner_size(800.0, 500.0)
        .center()
        .decorations(crate::transport::desktop::window_decorations::native_decorations_enabled())
        .background_color(tauri::webview::Color(2, 6, 23, 255))
        // The native drag-drop handler swallows DOM drag events (sidebar
        // reorder, split panel moves), see dragDropEnabled in tauri.conf.json
        .disable_drag_drop_handler()
        .build();
    if let Err(e) = built {
        desktop_windows::transfer(&connection_id, &label, caller.label());
        return Err(format!("Failed to create connection window: {}", e));
    }
    Ok(())
}
