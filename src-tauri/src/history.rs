use crate::models::ClipboardItem;
use serde::{Deserialize, Serialize};
use std::sync::{Mutex, MutexGuard};
use std::{fs, path::PathBuf};
use tauri::{AppHandle, Emitter, Manager};

/// Lock a mutex, recovering the guard even if a previous holder panicked while
/// holding it (mutex poisoning). Our data stays consistent across a panic — the
/// worst case is a partially updated Vec — so crashing every later caller with
/// `.unwrap()` is far worse than reading slightly stale state. This keeps the
/// app alive instead of turning one panic into a cascade of poisoned unwraps.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[derive(Serialize, Deserialize)]
struct PersistedHistory {
    items: Vec<ClipboardItem>,
}

pub struct History {
    pub items: Mutex<Vec<ClipboardItem>>,
    app: Mutex<Option<AppHandle>>,
    max_item: Mutex<usize>,
}

impl History {
    pub fn new() -> Self {
        History {
            items: Mutex::new(vec![]),
            app: Mutex::new(None),
            max_item: Mutex::new(200),
        }
    }

    fn history_path(app: &AppHandle) -> PathBuf {
        let dir = app.path().app_data_dir().expect("app_data_dir");
        let _ = std::fs::create_dir_all(&dir);
        dir.join("history.json")
    }

    fn load_from_disk(&self, app: &AppHandle) {
        let path = Self::history_path(app);
        if let Ok(bytes) = fs::read(&path) {
            if let Ok(persisted) = serde_json::from_slice::<PersistedHistory>(&bytes) {
                // Read max_item first and release its lock, then lock items.
                // Never hold `items` and `max_item` at the same time: `add()`
                // takes them in the opposite order, so nesting them here would
                // deadlock.
                let max_history_item = *lock(&self.max_item);
                let mut items = lock(&self.items);
                *items = persisted.items;
                if items.len() > max_history_item {
                    items.truncate(max_history_item);
                }
            }
        }
    }

    fn save_to_disk(&self) {
        // Clone the AppHandle and release the `app` lock immediately, so we
        // never hold `app` and `items` at the same time. `save_to_disk` is
        // called while other code paths hold `items` and then reach for `app`;
        // taking the two locks in the opposite order here would deadlock.
        let app = match lock(&self.app).as_ref() {
            Some(app) => app.clone(),
            None => return,
        };
        let path = Self::history_path(&app);
        let data = {
            let items = lock(&self.items);
            PersistedHistory {
                items: items.clone(),
            }
        };
        if let Ok(bytes) = serde_json::to_vec_pretty(&data) {
            let _ = fs::write(path, bytes);
        }
    }

    pub fn set_app(&self, app: AppHandle) {
        self.load_from_disk(&app);
        *lock(&self.app) = Some(app);
    }

    pub fn set_max_item(&self, max: usize) {
        {
            let mut m = lock(&self.max_item);
            *m = max;
        }
        {
            let mut items = lock(&self.items);
            if items.len() > max {
                items.truncate(max);
            }
        }
        self.save_to_disk();
    }

    pub fn add(
        &self,
        content: String,
        content_type: String,
        image_base64: Option<String>,
        image_width: Option<u32>,
        image_height: Option<u32>,
    ) {
        let max_history_item = *lock(&self.max_item);
        let mut items = lock(&self.items);

        if let Some(last) = items.first() {
            if last.content == content {
                return;
            }
        }

        let item = ClipboardItem {
            id: uuid::Uuid::new_v4(),
            content,
            content_type,
            timestamp: chrono::Utc::now().timestamp_millis(),
            image_base64,
            image_width,
            image_height,
        };

        items.insert(0, item.clone());

        if items.len() > max_history_item {
            items.truncate(max_history_item);
        }
        drop(items);

        if let Some(app) = lock(&self.app).as_ref() {
            let _ = app.emit("new-clipboard-item", item);
        }
        self.save_to_disk();
    }

    pub fn get_all(&self) -> Vec<ClipboardItem> {
        let items = lock(&self.items);
        items.clone()
    }

    pub fn promote_item(&self, id: uuid::Uuid) -> Option<ClipboardItem> {
        let mut items = lock(&self.items);
        if let Some(item) = items.iter().position(|item| item.id == id) {
            let item = items.remove(item);
            items.insert(0, item.clone());
            drop(items);
            self.save_to_disk();
            return Some(item);
        }
        None
    }

    pub fn remove_by_content(&self, content: &str) {
        let mut items = lock(&self.items);
        if let Some(pos) = items.iter().position(|item| item.content == content) {
            items.remove(pos);
            drop(items);
            self.save_to_disk();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::thread;

    fn add_text(h: &History, content: &str) {
        h.add(content.to_string(), "text/plain".to_string(), None, None, None);
    }

    // Hammer every locking method from many threads at once. With `app` left as
    // None, save_to_disk/emit are no-ops, so this exercises purely the lock
    // ordering. If any lock-ordering regression is reintroduced (holding two of
    // items/max_item/app at once in conflicting orders), this test deadlocks and
    // the suite hangs — which is exactly what we want to catch.
    #[test]
    fn concurrent_access_does_not_deadlock() {
        let history = Arc::new(History::new());
        let mut handles = Vec::new();

        for t in 0..8 {
            let h = Arc::clone(&history);
            handles.push(thread::spawn(move || {
                for i in 0..500 {
                    add_text(&h, &format!("item-{t}-{i}"));
                    let _ = h.get_all();
                    h.set_max_item(100 + (i % 50));
                    if i % 7 == 0 {
                        h.remove_by_content(&format!("item-{t}-{i}"));
                    }
                }
            }));
        }

        for handle in handles {
            handle.join().expect("worker thread panicked");
        }

        // max_item was last set within [100, 149]; history must respect it.
        assert!(history.get_all().len() <= 149);
    }

    #[test]
    fn add_dedupes_consecutive_identical_content() {
        let history = History::new();
        add_text(&history, "same");
        add_text(&history, "same");
        assert_eq!(history.get_all().len(), 1);

        add_text(&history, "different");
        assert_eq!(history.get_all().len(), 2);
        // Most recent is at the front.
        assert_eq!(history.get_all()[0].content, "different");
    }

    #[test]
    fn set_max_item_truncates_existing_history() {
        let history = History::new();
        for i in 0..10 {
            add_text(&history, &format!("item-{i}"));
        }
        assert_eq!(history.get_all().len(), 10);

        history.set_max_item(3);
        assert_eq!(history.get_all().len(), 3);
    }

    #[test]
    fn promote_item_moves_it_to_front() {
        let history = History::new();
        for i in 0..3 {
            add_text(&history, &format!("item-{i}"));
        }
        // Oldest entry is the last one; promote it to the front.
        let oldest = history.get_all().last().unwrap().clone();
        let promoted = history.promote_item(oldest.id).expect("item should exist");
        assert_eq!(promoted.id, oldest.id);
        assert_eq!(history.get_all()[0].id, oldest.id);
        assert_eq!(history.get_all().len(), 3);
    }
}
