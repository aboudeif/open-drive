//! Click-outside-to-close helper (FL-51).
//!
//! One mechanism for every dropdown/popover/menu: while `open` is
//! true, a window-level click listener closes the menu when the
//! click lands outside EVERY selector in `selectors` (each a CSS
//! selector for the menu/popover wrapper, e.g.
//! `".settings-menu-wrap"`). Clicks inside a `stopPropagation`
//! wrapper never reach the window listener, so they never falsely
//! close.
//!
//! Design: a single shared window listener (installed once, kept
//! for the life of the page — the same pattern `theme.rs` and the
//! search Ctrl+K shortcut use) dispatches to a registry of open
//! menus. A per-menu `Closure` cannot work here: `on_cleanup`
//! requires `Send + Sync`, which a `wasm_bindgen::Closure` is not,
//! and dropping a `Closure` while its listener is still attached
//! invalidates the JS callback. The registry entries hold only
//! `Copy` handles (`Signal`, `Callback`), so a stale entry is
//! harmless: the dispatcher prunes entries whose signal is disposed
//! (`try_get` returns `None`) on every click, and each `Effect`
//! unregisters its entry when its menu closes.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use leptos::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;

/// One registered open menu.
struct ClickOutsideEntry {
    selectors: Vec<String>,
    open: Signal<bool>,
    on_outside: Callback<()>,
}

fn registry() -> &'static Mutex<HashMap<u64, ClickOutsideEntry>> {
    static REGISTRY: OnceLock<Mutex<HashMap<u64, ClickOutsideEntry>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

fn next_id() -> u64 {
    static NEXT_ID: AtomicU64 = AtomicU64::new(1);
    NEXT_ID.fetch_add(1, Ordering::Relaxed)
}

/// The shared dispatcher: one window click listener for all menus.
fn dispatch_click(event: web_sys::Event) {
    let Some(target) = event.target() else {
        return;
    };
    let Ok(element) = target.dyn_into::<web_sys::Element>() else {
        return;
    };
    let Ok(mut entries) = registry().lock() else {
        return;
    };
    // Prune entries whose owner is gone (signal disposed) so a
    // menu that unmounted while open never fires again.
    entries.retain(|_, entry| entry.open.try_get().is_some());
    for entry in entries.values() {
        if !entry.open.try_get().unwrap_or(false) {
            continue;
        }
        let inside = entry.selectors.iter().any(|selector| {
            element
                .closest(selector)
                .map(|found| found.is_some())
                .unwrap_or(false)
        });
        if !inside {
            entry.on_outside.run(());
        }
    }
}

/// Install the single shared window listener, once per page load.
fn install_dispatcher() {
    static INSTALLED: AtomicBool = AtomicBool::new(false);
    if INSTALLED.swap(true, Ordering::Relaxed) {
        return;
    }
    let Some(window) = web_sys::window() else {
        return;
    };
    let listener = Closure::wrap(Box::new(dispatch_click) as Box<dyn FnMut(web_sys::Event)>);
    let _ = window.add_event_listener_with_callback("click", listener.as_ref().unchecked_ref());
    // Page-lifetime on purpose (same as the theme listener): the
    // dispatcher itself never needs removal; entries come and go.
    listener.forget();
}

/// Register a click-outside listener while `open` is true; call
/// `on_outside` when a click lands outside all of `selectors`.
pub fn use_click_outside(open: Signal<bool>, selectors: &[&str], on_outside: Callback<()>) {
    install_dispatcher();
    let id = next_id();
    let selectors: Vec<String> = selectors
        .iter()
        .map(|selector| (*selector).to_string())
        .collect();
    Effect::new(move |_| {
        if open.get() {
            if let Ok(mut entries) = registry().lock() {
                entries.insert(
                    id,
                    ClickOutsideEntry {
                        selectors: selectors.clone(),
                        open,
                        on_outside,
                    },
                );
            }
        } else if let Ok(mut entries) = registry().lock() {
            entries.remove(&id);
        }
    });
}
