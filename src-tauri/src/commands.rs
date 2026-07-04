use crate::history::History;
use crate::models;
use crate::settings;
use base64::Engine;
use std::sync::Mutex;
use tauri::{Emitter, Manager};
use tauri_plugin_autostart::ManagerExt as _;
use tauri_plugin_global_shortcut::GlobalShortcutExt as _;
use uuid::Uuid;

lazy_static::lazy_static! {
    pub static ref HISTORY: History = History::new();
}

lazy_static::lazy_static! {
    /// Holds the exact text we last wrote to the clipboard ourselves (in
    /// paste_item). The clipboard watcher compares each incoming change against
    /// it and skips the one it matches, so re-pasting an item doesn't re-add it
    /// as a duplicate history entry.
    ///
    /// We match on content rather than a plain "ignore next" boolean flag: a
    /// real external clipboard change racing in between our store and our write
    /// would consume a boolean flag (dropping a legitimate entry and letting the
    /// duplicate back in). Comparing content is immune to that race.
    pub static ref LAST_SELF_WRITE: Mutex<Option<String>> = Mutex::new(None);
}

/// Record `content` as our own upcoming clipboard write, so the watcher can
/// recognise and skip the resulting change instead of re-adding it.
pub fn mark_self_write(content: String) {
    *LAST_SELF_WRITE.lock().unwrap_or_else(|e| e.into_inner()) = Some(content);
}

/// If `content` matches what we last wrote ourselves, consume the record and
/// return true (the caller should skip this change). Otherwise return false.
pub fn is_self_write(content: &str) -> bool {
    let mut guard = LAST_SELF_WRITE.lock().unwrap_or_else(|e| e.into_inner());
    if guard.as_deref() == Some(content) {
        *guard = None;
        true
    } else {
        false
    }
}

#[tauri::command(rename_all = "snake_case")]
pub fn get_history() -> Vec<models::ClipboardItem> {
    HISTORY.get_all()
}

#[tauri::command(rename_all = "snake_case")]
pub fn paste_item(id: Uuid) -> Result<(), String> {
    let item = HISTORY.promote_item(id).ok_or("Item not found")?;
    // We are about to write to the clipboard ourselves; record the content the
    // watcher will detect (item.content is the "[image WxH]" tag for images and
    // the raw text otherwise) so it skips the resulting change instead of
    // re-adding a duplicate entry.
    mark_self_write(item.content.clone());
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
///
/// Wayland: the GDK window is not an `X11Window`, so the downcast below fails
/// and we fall back to `present_with_time(0)` — same as plain `set_focus()`.
/// Focus is therefore not guaranteed on Wayland; doing it properly there needs
/// the `xdg-activation` protocol (an activation token passed from the event
/// that triggered the show). Left for a dedicated change.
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
            // window; fall back to 0 (CurrentTime) on non-X11 backends (Wayland).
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

#[cfg(test)]
mod tests {
    use super::{is_self_write, mark_self_write, LAST_SELF_WRITE};

    // Uses the global LAST_SELF_WRITE, so keep the assertions in one test to
    // avoid cross-test interference from parallel execution.
    #[test]
    fn self_write_dedup_matches_content_and_is_consumed_once() {
        // Reset shared state.
        *LAST_SELF_WRITE.lock().unwrap() = None;

        // Nothing marked yet: an incoming change is not ours.
        assert!(!is_self_write("hello"));

        // After marking our write, the matching change is recognised as ours...
        mark_self_write("hello".to_string());
        assert!(is_self_write("hello"));
        // ...and only once — the record is consumed, so a later identical
        // external copy is kept.
        assert!(!is_self_write("hello"));

        // A different content never matches our pending write.
        mark_self_write("ours".to_string());
        assert!(!is_self_write("someone else"));
        // Our real write still matches afterwards.
        assert!(is_self_write("ours"));
    }
}
