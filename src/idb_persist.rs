//! IndexedDB-backed persistence (Phase 5.7 / BACKLOG §4 / H2).
//!
//! localStorage is 5–10 MB per origin; IndexedDB gives GBs of
//! room for large workbooks. This module exposes a small
//! debounced IDB writer the host can opt into alongside (or
//! instead of) the existing localStorage path.
//!
//! The Rust side doesn't implement the actual IDB write —
//! `web-sys` 0.3 doesn't expose IndexedDB types and a
//! purpose-built crate (`idb`, `indexed_db_futures`) would
//! be a new dep. Instead the Rust side:
//!
//! - Tracks the per-mount debounce config (db / store / delay
//!   / last-saved value) in a thread-local map.
//! - On every `note_change`, compares the new JSON against
//!   the last-saved value; if they differ, schedules a real
//!   `setTimeout` using `debounce_ms`.
//! - When the timer fires, calls the host `save_fn` via a Rust
//!   `Closure` (not a broken free-var JS string), then marks
//!   completion with `idb_persist_done` from the Promise `.then`.
//!
//! ```js
//! import { enable_idb_persist } from "zedsheet";
//! enable_idb_persist(
//!   "#my-grid", "zedsheet", "workbooks", 500,
//!   async (selector, db, store, key, value) => { /* IDB put */ },
//!   async (selector, db, store, key) => { /* IDB get */ },
//! );
//! // The engine calls idb_persist_done when the save Promise resolves;
//! // hosts may still call it manually if they prefer.
//! ```

use std::cell::RefCell;
use std::collections::HashMap;

use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};

/// Per-mount IDB config the host registers.
struct MountIdbConfig {
    db_name: String,
    store_name: String,
    debounce_ms: u32,
    /// Last value confirmed saved via `idb_persist_done`.
    last_json: Option<String>,
    /// Latest JSON waiting to flush (coalesced inside the debounce window).
    pending_json: Option<String>,
    /// Active `setTimeout` handle.
    timer_id: Option<i32>,
    /// Closure backing the active timer.
    timer_cb: Option<Closure<dyn FnMut()>>,
    save_fn: Option<js_sys::Function>,
    load_fn: Option<js_sys::Function>,
}

impl Default for MountIdbConfig {
    fn default() -> Self {
        Self {
            db_name: String::new(),
            store_name: String::new(),
            debounce_ms: 0,
            last_json: None,
            pending_json: None,
            timer_id: None,
            timer_cb: None,
            save_fn: None,
            load_fn: None,
        }
    }
}

thread_local! {
    static IDB: RefCell<HashMap<String, MountIdbConfig>> = RefCell::new(HashMap::new());
}

/// Register the per-mount debounced IDB writer.
pub(crate) fn enable_idb_persist(
    selector: &str,
    db_name: &str,
    store_name: &str,
    debounce_ms: u32,
    save_fn: js_sys::Function,
    load_fn: js_sys::Function,
) {
    clear_timer(selector);
    IDB.with(|m| {
        m.borrow_mut().insert(
            selector.to_string(),
            MountIdbConfig {
                db_name: db_name.to_string(),
                store_name: store_name.to_string(),
                debounce_ms,
                save_fn: Some(save_fn),
                load_fn: Some(load_fn),
                ..Default::default()
            },
        );
    });
}

/// Mark a save complete so the next real change re-fires.
pub(crate) fn idb_persist_done(selector: &str, json: &str) {
    IDB.with(|m| {
        if let Some(cfg) = m.borrow_mut().get_mut(selector) {
            cfg.last_json = Some(json.to_string());
        }
    });
}

/// Disable IDB persistence for a mount (teardown / unmount).
pub(crate) fn disable_idb_persist(selector: &str) {
    clear_timer(selector);
    IDB.with(|m| {
        m.borrow_mut().remove(selector);
    });
}

fn clear_timer(selector: &str) {
    IDB.with(|m| {
        if let Some(cfg) = m.borrow_mut().get_mut(selector) {
            if let Some(id) = cfg.timer_id.take() {
                if let Some(w) = web_sys::window() {
                    let _ = w.clear_timeout_with_handle(id);
                }
            }
            cfg.timer_cb = None;
        }
    });
}

/// True when `json` differs from the last successfully saved value.
fn config_needs_save(cfg: &MountIdbConfig, json: &str) -> bool {
    cfg.last_json.as_deref() != Some(json)
}

/// Schedule a debounced save. Returns `true` when a timer was (re)armed.
pub(crate) fn maybe_save_to_idb(selector: &str, json: &str) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = (selector, json);
        return false;
    }
    #[cfg(target_arch = "wasm32")]
    {
        maybe_save_to_idb_wasm(selector, json)
    }
}

#[cfg(target_arch = "wasm32")]
fn maybe_save_to_idb_wasm(selector: &str, json: &str) -> bool {
    let debounce_ms = IDB.with(|m| {
        let mut map = m.borrow_mut();
        let cfg = map.get_mut(selector)?;
        if !config_needs_save(cfg, json) {
            return None;
        }
        cfg.pending_json = Some(json.to_string());
        if let Some(id) = cfg.timer_id.take() {
            if let Some(w) = web_sys::window() {
                let _ = w.clear_timeout_with_handle(id);
            }
        }
        cfg.timer_cb = None;
        Some(cfg.debounce_ms)
    });
    let Some(debounce_ms) = debounce_ms else {
        return false;
    };

    let sel = selector.to_string();
    let cb = Closure::once(Box::new(move || {
        flush_idb_save(&sel);
    }) as Box<dyn FnMut()>);

    let handle = match web_sys::window() {
        Some(w) => w
            .set_timeout_with_callback_and_timeout_and_arguments_0(
                cb.as_ref().unchecked_ref(),
                debounce_ms as i32,
            )
            .ok(),
        None => None,
    };

    IDB.with(|m| {
        if let Some(cfg) = m.borrow_mut().get_mut(selector) {
            cfg.timer_id = handle;
            cfg.timer_cb = Some(cb);
        }
    });
    true
}

/// Invoke the host `save_fn` and call `idb_persist_done` when it resolves.
#[cfg(target_arch = "wasm32")]
fn flush_idb_save(selector: &str) {
    let prepared = IDB.with(|m| {
        let mut map = m.borrow_mut();
        let cfg = map.get_mut(selector)?;
        cfg.timer_id = None;
        cfg.timer_cb = None;
        let json = cfg.pending_json.clone()?;
        if cfg.last_json.as_deref() == Some(json.as_str()) {
            return None;
        }
        Some((
            cfg.save_fn.clone()?,
            cfg.db_name.clone(),
            cfg.store_name.clone(),
            json,
        ))
    });
    let Some((save_fn, db, store, json)) = prepared else {
        return;
    };

    let sel_js = JsValue::from_str(selector);
    let db_js = JsValue::from_str(&db);
    let store_js = JsValue::from_str(&store);
    let key_js = JsValue::from_str(selector);
    let json_js = JsValue::from_str(&json);

    let result = save_fn.call5(
        &JsValue::NULL,
        &sel_js,
        &db_js,
        &store_js,
        &key_js,
        &json_js,
    );

    let Ok(result) = result else {
        web_sys::console::warn_1(&JsValue::from_str(
            "zedsheet: IDB save_fn threw before returning a Promise",
        ));
        return;
    };

    // If the host returned a thenable, attach success/failure handlers.
    // On resolve we call idb_persist_done ourselves so hosts don't have
    // to remember the handshake (and the old `__zedsheet_idb_done` path
    // is no longer required).
    let promise = match result.dyn_into::<js_sys::Promise>() {
        Ok(p) => p,
        Err(_) => {
            // Non-Promise return: treat as already complete.
            idb_persist_done(selector, &json);
            return;
        }
    };

    let sel_done = selector.to_string();
    let json_done = json.clone();
    let on_ok = Closure::once(Box::new(move |_v: JsValue| {
        idb_persist_done(&sel_done, &json_done);
    }) as Box<dyn FnMut(JsValue)>);
    let on_err = Closure::once(Box::new(move |e: JsValue| {
        web_sys::console::warn_2(&JsValue::from_str("zedsheet: IDB save failed"), &e);
    }) as Box<dyn FnMut(JsValue)>);

    let _ = promise.then2(&on_ok, &on_err);
    // Keep the then-closures alive until the Promise settles. We can't
    // tie them to a mount bag easily from an async flush, so forget —
    // they run once and free their captures after.
    on_ok.forget();
    on_err.forget();
}

/// Load the saved JSON for this mount via the host's `load_fn`.
pub async fn load_via_idb(selector: &str) -> Option<String> {
    let (load_fn, db, store) = IDB.with(|m| {
        let map = m.borrow();
        let cfg = map.get(selector)?;
        Some((
            cfg.load_fn.clone()?,
            cfg.db_name.clone(),
            cfg.store_name.clone(),
        ))
    })?;
    let key_js = JsValue::from_str(selector);
    let db_js = JsValue::from_str(&db);
    let store_js = JsValue::from_str(&store);
    let promise = load_fn
        .call4(
            &JsValue::NULL,
            &JsValue::from_str(selector),
            &db_js,
            &store_js,
            &key_js,
        )
        .ok()?;
    let promise: js_sys::Promise = promise.dyn_into().ok()?;
    let value = wasm_bindgen_futures::JsFuture::from(promise).await.ok()?;
    value.as_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_config(last: Option<&str>) -> MountIdbConfig {
        MountIdbConfig {
            db_name: "test-db".into(),
            store_name: "test-store".into(),
            debounce_ms: 250,
            last_json: last.map(str::to_string),
            ..Default::default()
        }
    }

    #[test]
    fn needs_save_when_baseline_empty() {
        let cfg = make_config(None);
        assert!(config_needs_save(&cfg, "first"));
    }

    #[test]
    fn needs_save_skips_same_value() {
        let cfg = make_config(Some("abc"));
        assert!(!config_needs_save(&cfg, "abc"));
        assert!(config_needs_save(&cfg, "abd"));
    }

    #[test]
    fn done_then_same_value_is_noop() {
        let mut cfg = make_config(None);
        assert!(config_needs_save(&cfg, "a"));
        cfg.last_json = Some("a".into()); // simulates idb_persist_done
        assert!(!config_needs_save(&cfg, "a"));
        assert!(config_needs_save(&cfg, "b"));
    }

    #[test]
    fn debounce_ms_is_stored_on_enable_shape() {
        // Pin the config field the wasm path reads for setTimeout delay.
        let cfg = make_config(None);
        assert_eq!(cfg.debounce_ms, 250);
        assert!(cfg.pending_json.is_none());
        assert!(cfg.timer_id.is_none());
    }
}
