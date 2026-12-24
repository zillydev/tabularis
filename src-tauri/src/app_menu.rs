use tauri::menu::{Menu, MenuItem, Submenu};
use tauri::{AppHandle, Runtime};

pub const NEW_WINDOW_ID: &str = "new_window";

/// Tauri's default menu (clipboard shortcuts rely on its Edit items) plus "File → New Window".
/// A native item works even when the app has no key window on the current Space.
pub fn build<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<Menu<R>> {
    let menu = Menu::default(app)?;
    let new_window =
        MenuItem::with_id(app, NEW_WINDOW_ID, "New Window", true, Some("CmdOrCtrl+N"))?;

    // The default menu has a File submenu on macOS and Windows, but not on Linux.
    for item in menu.items()? {
        if let Some(submenu) = item.as_submenu() {
            if submenu.text()? == "File" {
                submenu.prepend(&new_window)?;
                return Ok(menu);
            }
        }
    }
    menu.insert(&Submenu::with_items(app, "File", true, &[&new_window])?, 1)?;
    Ok(menu)
}
