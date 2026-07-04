use crate::history::History;
use crate::models;
use crate::settings;
use base64::Engine;
use std::sync::atomic::{AtomicBool, Ordering};
use tauri::{Emitter, Manager};
use tauri_plugin_autostart::ManagerExt as _;
use tauri_plugin_global_shortcut::GlobalShortcutExt as _;
use uuid::Uuid;

lazy_static::lazy_static! {
    pub static ref HISTORY: History = History::new();
}

/// Set to true right before we write to the clipboard ourselves (paste_item),
/// so the clipboard watcher can skip the change we just caused instead of
/// re-adding it as a new history entry (which caused duplicated rows).
pub static IGNORE_NEXT_CLIPBOARD: AtomicBool = AtomicBool::new(false);

#[tauri::command(rename_all = "snake_case")]
pub fn get_history() -> Vec<models::ClipboardItem> {
    HISTORY.get_all()
}

#[tauri::command(rename_all = "snake_case")]
pub fn paste_item(id: Uuid) -> Result<(), String> {
    let item = HISTORY.promote_item(id).ok_or("Item not found")?;
    // We are about to write to the clipboard ourselves; tell the watcher to
    // ignore the resulting change so it doesn't re-add a duplicate entry.
    IGNORE_NEXT_CLIPBOARD.store(true, Ordering::SeqCst);
    let mut clipboard = arboard::Clipboard::new().map_err(|e| e.to_string())?;
    if item.content_type.starts_with("image") {
        if let (Some(b64), Some(w), Some(h)) =
            (&item.image_base64, item.image_width, item.image_height)
        {
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(b64)
                .map_err(|e| e.to_string())?;
            let img = arboard::ImageData {
                width: w as usize,
                height: h as usize,
                bytes: bytes.into(),
            };
            clipboard.set_image(img).map_err(|e| e.to_string())?;
        } else {
            clipboard.set_text(item.content.clone()).map_err(|e| e.to_string())?;
        }
    } else {
        clipboard.set_text(item.content.clone()).map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[tauri::command]
pub fn hide_window(window: tauri::Window) -> Option<()> {
    window.hide().ok()?;
    None
}

/// Show the given window and reliably move keyboard focus into it.
///
/// On Linux/X11 under GNOME, `show()` + `set_focus()` raises the window to the
/// top but does NOT move keyboard focus into it on hide/show cycles: Mutter's
/// focus-stealing prevention (`focus-new-windows = smart`) rejects a focus
/// request that carries no valid X11 timestamp (`set_focus()` and
/// `present()`/`present_with_time(0)` all send `CurrentTime` == 0, which Mutter
/// treats as "not user-driven" and ignores). The result: the window is on top
/// but the keystrokes still go to whatever window had focus before.
///
/// The fix is to present the underlying GTK window with a *real* X11 server
/// timestamp obtained via `gdk_x11_get_server_time()`. Mutter accepts that as a
/// legitimate, recent activation and actually gives the window keyboard focus.
pub fn show_and_focus<R: tauri::Runtime>(window: &tauri::WebviewWindow<R>) {
    let _ = window.unminimize();
    let _ = window.show();
    let _ = window.set_focus();

    #[cfg(target_os = "linux")]
    {
        use gtk::glib::object::Cast;
        use gtk::prelude::{GtkWindowExt, WidgetExt};
        if let Ok(gtk_window) = window.gtk_window() {
            // Fetch a valid X11 server timestamp from the window's own GDK
            // window; fall back to 0 (CurrentTime) on non-X11 backends.
            let time = gtk_window
                .window()
                .and_then(|gdk_window| gdk_window.downcast::<gdkx11::X11Window>().ok())
                .map(|x11_window| gdkx11::functions::x11_get_server_time(&x11_window))
                .unwrap_or(0);
            gtk_window.present_with_time(time);
        }
    }

    let _ = window.emit("focus-window", ());
}

#[tauri::command]
pub fn get_settings(app: tauri::AppHandle) -> settings::Settings {
    settings::load_settings(&app)
}

#[tauri::command]
pub fn update_settings(app: tauri::AppHandle, s: settings::Settings) -> Result<(), String> {
    let old = settings::load_settings(&app);

    settings::save_settings(&app, &s).map_err(|e| e.to_string())?;

    let mgr = app.autolaunch();
    if s.autostart { mgr.enable().map_err(|e| e.to_string())?; } else { mgr.disable().map_err(|e| e.to_string())?; }

    HISTORY.set_max_item(s.max_items);

    let gs = app.global_shortcut();

    let _ = gs.unregister(old.shortcut.as_str());
    gs.on_shortcut(s.shortcut.as_str(), move |app, _, _| {
        if let Some(win) = app.get_webview_window("main") {
            show_and_focus(&win);
        }
    }).map_err(|e| format!("register failed: {e}"))?;

    Ok(())
}
