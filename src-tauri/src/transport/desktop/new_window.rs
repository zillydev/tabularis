use tauri::menu::{Menu, MenuEvent, MenuItem};
use tauri::{AppHandle, Runtime, WebviewUrl, WebviewWindowBuilder};

/// Differs from the item the main window installs, whose clicks also reach [`on_menu_event`].
const MENU_ID: &str = "new_window";

/// Open an independent window on the connections page, bound to no connection.
#[tauri::command]
pub async fn open_new_window<R: Runtime>(app: AppHandle<R>) -> Result<(), String> {
    let label = format!("new-window-{}", ulid::Ulid::new());
    WebviewWindowBuilder::new(&app, &label, WebviewUrl::App("/".into()))
        .title("tabularis")
        .inner_size(1280.0, 800.0)
        .min_inner_size(800.0, 500.0)
        .center()
        .decorations(crate::transport::desktop::window_decorations::native_decorations_enabled())
        .background_color(tauri::webview::Color(2, 6, 23, 255))
        // See dragDropEnabled in tauri.conf.json.
        .disable_drag_drop_handler()
        .build()
        .map(|_| ())
        .map_err(|e| format!("Failed to create new window: {}", e))
}

/// Tauri's default menu with "File → New Window", for when no main window is left to run the items it installed.
pub fn default_menu<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<Menu<R>> {
    let menu = Menu::default(app)?;
    for item in menu.items()? {
        if let Some(submenu) = item.as_submenu() {
            if submenu.text()? == "File" {
                submenu.prepend(&MenuItem::with_id(
                    app,
                    MENU_ID,
                    "New Window",
                    true,
                    Some("CmdOrCtrl+N"),
                )?)?;
            }
        }
    }
    Ok(menu)
}

pub fn on_menu_event<R: Runtime>(app: &AppHandle<R>, event: MenuEvent) {
    if event.id().as_ref() != MENU_ID {
        return;
    }
    let app = app.clone();
    crate::async_rt::spawn(async move {
        if let Err(e) = open_new_window(app).await {
            log::error!("{}", e);
        }
    });
}
