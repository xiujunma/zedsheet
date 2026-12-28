//! Per-mount teardown registry (C1).
//!
//! During `ZedSheet::new`, listeners and body-appended chrome register
//! themselves against the active mount selector. `unmount(selector)` then
//! removes document/window listeners, drops retained `Closure`s (releasing
//! the `Rc` graphs they capture), and detaches body nodes — so remount /
//! React Strict Mode don't stack dead handlers.

use std::cell::RefCell;
use std::collections::HashMap;

use wasm_bindgen::closure::Closure;
use wasm_bindgen::JsCast;
use web_sys::EventTarget;

/// A Closure kept alive for the life of a mount, dropped on unmount.
enum Retained {
    Event(Closure<dyn FnMut(web_sys::Event)>),
    Unit(Closure<dyn FnMut()>),
}

/// A listener on a long-lived target (`window` / `document` / body child)
/// that must be explicitly `remove_event_listener`'d on unmount.
struct ExternalListener {
    target: EventTarget,
    event: String,
    closure: Closure<dyn FnMut(web_sys::Event)>,
}

#[derive(Default)]
struct TeardownBag {
    body_nodes: Vec<web_sys::Element>,
    external: Vec<ExternalListener>,
    retained: Vec<Retained>,
}

thread_local! {
    /// Selector of the mount currently being constructed (if any).
    static CURRENT: RefCell<Option<String>> = const { RefCell::new(None) };
    static BAGS: RefCell<HashMap<String, TeardownBag>> = RefCell::new(HashMap::new());
}

fn current_selector() -> Option<String> {
    CURRENT.with(|c| c.borrow().clone())
}

/// Begin collecting teardown resources for `selector`. Destroys any
/// previous bag for the same selector first (remount safety).
pub fn begin_mount(selector: &str) {
    destroy(selector);
    BAGS.with(|b| {
        b.borrow_mut()
            .insert(selector.to_string(), TeardownBag::default());
    });
    CURRENT.with(|c| *c.borrow_mut() = Some(selector.to_string()));
}

/// Stop collecting against `CURRENT` (call when `ZedSheet::new` returns).
pub fn end_mount() {
    CURRENT.with(|c| *c.borrow_mut() = None);
}

/// Retain an event `Closure` until unmount, or `forget` if no mount is active.
pub fn retain_event_or_forget(cb: Closure<dyn FnMut(web_sys::Event)>) {
    if let Some(sel) = current_selector() {
        BAGS.with(|b| {
            if let Some(bag) = b.borrow_mut().get_mut(&sel) {
                bag.retained.push(Retained::Event(cb));
            } else {
                cb.forget();
            }
        });
    } else {
        cb.forget();
    }
}

/// Retain a `FnMut()` Closure (timeouts), or `forget` if no mount is active.
pub fn retain_unit_or_forget(cb: Closure<dyn FnMut()>) {
    if let Some(sel) = current_selector() {
        BAGS.with(|b| {
            if let Some(bag) = b.borrow_mut().get_mut(&sel) {
                bag.retained.push(Retained::Unit(cb));
            } else {
                cb.forget();
            }
        });
    } else {
        cb.forget();
    }
}

/// Add an event listener and register it for `remove_event_listener` on
/// unmount when a mount is active. Used for window/document handlers and
/// any other target that outlives the mount root.
pub fn listen(target: &EventTarget, event: &str, cb: Closure<dyn FnMut(web_sys::Event)>) {
    let _ = target.add_event_listener_with_callback(event, cb.as_ref().unchecked_ref());
    if let Some(sel) = current_selector() {
        BAGS.with(|b| {
            if let Some(bag) = b.borrow_mut().get_mut(&sel) {
                bag.external.push(ExternalListener {
                    target: target.clone(),
                    event: event.to_string(),
                    closure: cb,
                });
            } else {
                cb.forget();
            }
        });
    } else {
        cb.forget();
    }
}

/// Convenience: listen on `window`.
pub fn listen_window(event: &str, cb: Closure<dyn FnMut(web_sys::Event)>) {
    if let Some(w) = web_sys::window() {
        listen(w.as_ref(), event, cb);
    } else {
        cb.forget();
    }
}

/// Convenience: listen on `document`.
pub fn listen_document(event: &str, cb: Closure<dyn FnMut(web_sys::Event)>) {
    if let Some(w) = web_sys::window() {
        if let Some(d) = w.document() {
            listen(d.as_ref(), event, cb);
            return;
        }
    }
    cb.forget();
}

/// Track a node appended to `document.body` so unmount can detach it.
pub fn track_body_node(el: web_sys::Element) {
    if let Some(sel) = current_selector() {
        BAGS.with(|b| {
            if let Some(bag) = b.borrow_mut().get_mut(&sel) {
                bag.body_nodes.push(el);
            }
        });
    }
}

/// Tear down all resources registered for `selector`. Idempotent.
pub fn destroy(selector: &str) {
    let bag = BAGS.with(|b| b.borrow_mut().remove(selector));
    let Some(bag) = bag else {
        return;
    };
    for node in bag.body_nodes {
        if let Some(parent) = node.parent_node() {
            let _ = parent.remove_child(&node);
        }
    }
    for ext in bag.external {
        let _ = ext
            .target
            .remove_event_listener_with_callback(&ext.event, ext.closure.as_ref().unchecked_ref());
    }
    // Retained Closures drop here, releasing captured `Rc` graphs.
    drop(bag.retained);
}

/// Whether a teardown bag exists for `selector` (tests / diagnostics).
#[cfg(test)]
pub fn has_bag(selector: &str) -> bool {
    BAGS.with(|b| b.borrow().contains_key(selector))
}
