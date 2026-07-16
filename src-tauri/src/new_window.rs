use tauri::{AppHandle, WebviewUrl, WebviewWindowBuilder};
use ulid::Ulid;

/// Open a new independent top-level window running a fresh instance of the app
/// at the connections page. Unlike `connection_window`, this window is not bound
/// to a connection — it loads `/` with no `?connect=` param, so
/// `useAutoConnectFromUrl` no-ops and the user picks a connection themselves.
///
/// Each window is its own webview / React root (isolated UI state) while sharing
/// the process-global connection pools, and can be dragged into its own macOS
/// Space.
///
/// Invoked from the native "File → New Window" menu item (⌘N). Being a native
/// menu accelerator, it is dispatched at the application level — so it works even
/// when the app is frontmost without a key window on the current Space (e.g.
/// right after clicking the dock icon while the app's windows live elsewhere).
pub fn spawn_new_window(app: &AppHandle) -> Result<String, String> {
    let label = format!("new-window-{}", Ulid::new());

    WebviewWindowBuilder::new(app, &label, WebviewUrl::App("/".into()))
        .title("tabularis")
        .inner_size(1280.0, 800.0)
        .min_inner_size(800.0, 500.0)
        .center()
        .background_color(tauri::webview::Color(2, 6, 23, 255))
        .build()
        .map_err(|e| format!("Failed to create new window: {}", e))?;

    Ok(label)
}
