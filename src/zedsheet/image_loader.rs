//! Image cache + loader (Phase 4.2, review M5).
//!
//! URLs are allowlisted (`https:` or a same-origin path). The decoded
//! `<img>` elements sit in a thread-local LRU capped at
//! [`IMAGE_CACHE_CAP`]. Load closures are retained on the slot and dropped
//! in [`clear`], which `unmount` calls so a torn-down mount does not keep
//! decoded images or their load closures. Images are requested
//! with `crossorigin=anonymous` and `referrerpolicy=no-referrer` so the
//! fetch does not send credentials.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};

use gloo::utils::document;
use wasm_bindgen::closure::Closure;
use wasm_bindgen::JsCast;
use web_sys::{HtmlElement, HtmlImageElement};

/// Maximum decoded images kept at once. Oldest URLs are dropped first.
pub(crate) const IMAGE_CACHE_CAP: usize = 32;

#[derive(Clone, Copy, PartialEq, Eq)]
enum LoadState {
    Pending,
    Ready,
    Failed,
}

struct Slot {
    gen: u64,
    state: LoadState,
    element: HtmlImageElement,
    onload: Option<Closure<dyn FnMut()>>,
    onerror: Option<Closure<dyn FnMut()>>,
}

struct ImageCache {
    map: HashMap<String, Slot>,
    lru: Lru,
    next_gen: u64,
}

impl ImageCache {
    fn new() -> Self {
        Self {
            map: HashMap::new(),
            lru: Lru::new(IMAGE_CACHE_CAP),
            next_gen: 1,
        }
    }
}

/// Insertion-order tracker. `record` moves `key` to most-recent and returns
/// keys that fell off the cap.
struct Lru {
    cap: usize,
    order: VecDeque<String>,
}

impl Lru {
    fn new(cap: usize) -> Self {
        Self {
            cap,
            order: VecDeque::new(),
        }
    }

    fn record(&mut self, key: &str) -> Vec<String> {
        if let Some(i) = self.order.iter().position(|k| k == key) {
            self.order.remove(i);
        }
        self.order.push_back(key.to_string());
        let mut evicted = Vec::new();
        while self.order.len() > self.cap {
            match self.order.pop_front() {
                Some(old) if old != key => evicted.push(old),
                Some(old) => {
                    self.order.push_back(old);
                    break;
                }
                None => break,
            }
        }
        evicted
    }
}

thread_local! {
    static CACHE: RefCell<ImageCache> = RefCell::new(ImageCache::new());
}

/// `true` for `https://…` (no userinfo) and same-origin paths (`/asset/x.png`).
/// `http:`, `javascript:`, `data:`, protocol-relative `//host`, and `..`
/// segments are rejected.
pub(crate) fn is_allowed_image_url(url: &str) -> bool {
    let url = url.trim();
    if url.is_empty() || url.len() > 2048 {
        return false;
    }
    if url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    let lower = url.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("https://") {
        let host = rest.split(['/', '?', '#']).next().unwrap_or("");
        return !host.is_empty() && !host.contains('@');
    }
    url.starts_with('/') && !url.starts_with("//") && !url.contains('\\') && !url.contains("..")
}

/// Return the cached image for `url`, if it has finished loading.
pub(crate) fn get(url: &str) -> Option<HtmlImageElement> {
    CACHE.with(|c| {
        let mut cache = c.borrow_mut();
        let ready = match cache.map.get(url) {
            Some(slot) if slot.state == LoadState::Ready => Some(slot.element.clone()),
            _ => None,
        };
        if ready.is_some() {
            let _ = cache.lru.record(url);
        }
        ready
    })
}

/// Kick off a load for `url` if one isn't already pending, cached, or rejected.
pub(crate) fn ensure_loaded(url: &str) {
    let url = url.trim();
    if url.is_empty() {
        return;
    }
    if !is_allowed_image_url(url) {
        remember_failure(url);
        return;
    }
    let start = CACHE.with(|c| {
        let cache = c.borrow();
        !cache.map.contains_key(url)
    });
    if !start {
        CACHE.with(|c| {
            let _ = c.borrow_mut().lru.record(url);
        });
        return;
    }

    let img = match document().create_element("img") {
        Ok(el) => el,
        Err(_) => {
            remember_failure(url);
            return;
        }
    };
    let html_img: HtmlImageElement = match img.dyn_into() {
        Ok(i) => i,
        Err(_) => {
            remember_failure(url);
            return;
        }
    };
    html_img.set_cross_origin(Some("anonymous"));
    let _ = html_img.set_attribute("referrerpolicy", "no-referrer");

    let gen = CACHE.with(|c| {
        let mut cache = c.borrow_mut();
        let gen = cache.next_gen;
        cache.next_gen = cache.next_gen.wrapping_add(1);
        gen
    });

    let url_owned = url.to_string();
    let img_for_load = html_img.clone();
    let onload = Closure::wrap(Box::new(move || {
        finish_load(&url_owned, gen, LoadState::Ready, &img_for_load);
    }) as Box<dyn FnMut()>);
    let url_for_err = url.to_string();
    let onerror = Closure::wrap(Box::new(move || {
        CACHE.with(|c| {
            let mut cache = c.borrow_mut();
            if let Some(slot) = cache.map.get_mut(&url_for_err) {
                if slot.gen == gen {
                    slot.state = LoadState::Failed;
                }
            }
        });
    }) as Box<dyn FnMut()>);

    HtmlElement::set_onload(&html_img, Some(onload.as_ref().unchecked_ref()));
    HtmlElement::set_onerror(&html_img, Some(onerror.as_ref().unchecked_ref()));

    CACHE.with(|c| {
        let mut cache = c.borrow_mut();
        let evicted = cache.lru.record(url);
        cache.map.insert(
            url.to_string(),
            Slot {
                gen,
                state: LoadState::Pending,
                element: html_img.clone(),
                onload: Some(onload),
                onerror: Some(onerror),
            },
        );
        drop_slots(&mut cache, &evicted);
    });
    html_img.set_src(url);
}

fn finish_load(url: &str, gen: u64, state: LoadState, img: &HtmlImageElement) {
    CACHE.with(|c| {
        let mut cache = c.borrow_mut();
        if let Some(slot) = cache.map.get_mut(url) {
            if slot.gen == gen {
                slot.state = state;
                if state == LoadState::Ready {
                    slot.element = img.clone();
                }
            }
        }
    });
}

fn remember_failure(url: &str) {
    let element = match document().create_element("img") {
        Ok(el) => match el.dyn_into::<HtmlImageElement>() {
            Ok(img) => img,
            Err(_) => return,
        },
        Err(_) => return,
    };
    CACHE.with(|c| {
        let mut cache = c.borrow_mut();
        if cache.map.contains_key(url) {
            return;
        }
        let evicted = cache.lru.record(url);
        let gen = cache.next_gen;
        cache.next_gen = cache.next_gen.wrapping_add(1);
        cache.map.insert(
            url.to_string(),
            Slot {
                gen,
                state: LoadState::Failed,
                element,
                onload: None,
                onerror: None,
            },
        );
        drop_slots(&mut cache, &evicted);
    });
}

fn drop_slots(cache: &mut ImageCache, keys: &[String]) {
    for key in keys {
        if let Some(slot) = cache.map.remove(key) {
            detach(&slot.element);
            // Closures drop with `slot` after handlers are cleared.
            let _ = slot.onload;
            let _ = slot.onerror;
        }
    }
}

fn detach(img: &HtmlImageElement) {
    HtmlElement::set_onload(img, None);
    HtmlElement::set_onerror(img, None);
    img.set_src("");
}

/// Drop every cached image and its load closures (C1 / M5). Called from
/// `unmount`. Safe to call when the cache is empty. The next paint
/// re-requests URLs that are still on screen.
pub(crate) fn clear() {
    CACHE.with(|c| {
        let mut cache = c.borrow_mut();
        let slots: Vec<Slot> = cache.map.drain().map(|(_, slot)| slot).collect();
        cache.lru.order.clear();
        drop(cache);
        for slot in slots {
            detach(&slot.element);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowlist_accepts_https_and_same_origin_paths() {
        assert!(is_allowed_image_url("https://cdn.example.com/a.png"));
        assert!(is_allowed_image_url("HTTPS://cdn.example.com/a.png"));
        assert!(is_allowed_image_url("/asset/sprite.svg"));
        assert!(is_allowed_image_url("  /images/cat.png  "));
    }

    #[test]
    fn allowlist_rejects_dangerous_and_credentialed_urls() {
        assert!(!is_allowed_image_url("javascript:alert(1)"));
        assert!(!is_allowed_image_url("data:image/png;base64,aaaa"));
        assert!(!is_allowed_image_url("http://cdn.example.com/a.png"));
        assert!(!is_allowed_image_url("//cdn.example.com/a.png"));
        assert!(!is_allowed_image_url(
            "https://user:pass@cdn.example.com/a.png"
        ));
        assert!(!is_allowed_image_url("/../secret.png"));
        assert!(!is_allowed_image_url(""));
        assert!(!is_allowed_image_url("https://"));
    }

    #[test]
    fn lru_evicts_the_oldest_and_refreshes_on_touch() {
        let mut lru = Lru::new(2);
        assert!(lru.record("a").is_empty());
        assert!(lru.record("b").is_empty());
        assert_eq!(lru.record("c"), vec!["a".to_string()]);
        assert!(lru.record("b").is_empty());
        assert_eq!(lru.record("d"), vec!["c".to_string()]);
        assert_eq!(lru.order.into_iter().collect::<Vec<_>>(), vec!["b", "d"]);
    }
}
