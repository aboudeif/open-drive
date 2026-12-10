//! UI theme (light / dark / system), persisted to localStorage and applied to
//! the document element as `data-theme` (NFR-I2: the dark-mode toggle
//! lives in the settings menu; a quick-access icon stays in the
//! header). The CSS reads `html[data-theme="dark"]` (`styles.css`);
//! the default is light, matching the stylesheet's `:root` values.

use leptos::prelude::*;

#[cfg(target_arch = "wasm32")]
use wasm_bindgen::{JsCast, closure::Closure};

#[cfg(target_arch = "wasm32")]
use crate::constants::THEME_STORAGE_KEY;

/// User appearance preference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Theme {
    /// Light theme.
    #[default]
    Light,
    /// Dark theme.
    Dark,
    /// Follow the operating system's color-scheme preference.
    System,
}

impl Theme {
    /// The `data-theme` attribute value. Its only non-test uses are
    /// wasm-only (`apply_theme_to_document`, `set_theme`), so — like
    /// `from_str` — it is gated to wasm + test: on a host clippy run
    /// the method would otherwise look dead (`-D warnings`).
    #[cfg(any(target_arch = "wasm32", test))]
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Dark => "dark",
            Self::System => "system",
        }
    }

    /// Parse a stored value; anything unknown falls back to light.
    #[cfg(any(target_arch = "wasm32", test))]
    pub fn from_str(value: &str) -> Self {
        match value {
            "dark" => Self::Dark,
            "system" => Self::System,
            _ => Self::Light,
        }
    }

    /// The value sent to the typed settings endpoint (`PATCH
    /// /api/v1/settings`): the same `light` / `dark` / `system`
    /// string the server validates. Ungated: `persist_preferences`
    /// (in `api.rs`) calls it from non-wasm code too.
    pub fn server_value(&self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Dark => "dark",
            Self::System => "system",
        }
    }

    /// The opposite theme (what the toggle switches to).
    pub fn toggled(&self) -> Self {
        match self {
            Self::Light => Self::Dark,
            Self::Dark => Self::Light,
            Self::System => Self::Light,
        }
    }
}

/// Read the persisted theme from localStorage (wasm only). Native test
/// builds have no browser storage and always return the default.
fn stored_theme() -> Theme {
    #[cfg(target_arch = "wasm32")]
    {
        let stored = web_sys::window()
            .and_then(|window| window.local_storage().ok().flatten())
            .and_then(|storage| storage.get_item(THEME_STORAGE_KEY).ok().flatten());
        match stored.as_deref() {
            Some(value) => Theme::from_str(value),
            None => Theme::default(),
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        Theme::default()
    }
}

/// Apply the theme to the document element (`data-theme`). No-op on
/// non-wasm targets.
pub fn apply_theme_to_document(theme: Theme) {
    #[cfg(target_arch = "wasm32")]
    {
        if let Some(document) = web_sys::window().and_then(|window| window.document())
            && let Some(element) = document.document_element()
        {
            let resolved = match theme {
                Theme::System => {
                    let prefers_dark = web_sys::window()
                        .and_then(|window| {
                            window
                                .match_media("(prefers-color-scheme: dark)")
                                .ok()
                                .flatten()
                        })
                        .is_some_and(|media| media.matches());
                    if prefers_dark { "dark" } else { "light" }
                }
                _ => theme.as_str(),
            };
            let _ = element.set_attribute("data-theme", resolved);
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = theme;
    }
}

/// Create the theme signal, provide it in context, and apply it to the
/// document. Called once at the app root.
pub fn provide_theme() -> RwSignal<Theme> {
    let theme = RwSignal::new(stored_theme());
    provide_context(theme);
    apply_theme_to_document(theme.get_untracked());
    #[cfg(target_arch = "wasm32")]
    install_system_theme_listener(theme);
    theme
}

/// Update a System preference when the operating-system appearance changes
/// while the app remains open. The closure is intentionally retained for the
/// life of the page; it is attached to the browser-owned media query list.
#[cfg(target_arch = "wasm32")]
fn install_system_theme_listener(theme: RwSignal<Theme>) {
    let Some(media) = web_sys::window().and_then(|window| {
        window
            .match_media("(prefers-color-scheme: dark)")
            .ok()
            .flatten()
    }) else {
        return;
    };
    let listener = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
        if theme.get_untracked() == Theme::System {
            apply_theme_to_document(Theme::System);
        }
    });
    let _ = media.add_event_listener_with_callback("change", listener.as_ref().unchecked_ref());
    listener.forget();
}

/// Read the theme signal from context. Panics when called outside the
/// app root (every component is rendered under it).
pub fn use_theme() -> RwSignal<Theme> {
    expect_context::<RwSignal<Theme>>()
}

/// Switch theme, persist the choice, and apply it to the document.
pub fn set_theme(theme_signal: RwSignal<Theme>, theme: Theme) {
    theme_signal.set(theme);
    apply_theme_to_document(theme);
    #[cfg(target_arch = "wasm32")]
    {
        if let Some(window) = web_sys::window()
            && let Ok(Some(storage)) = window.local_storage()
        {
            let _ = storage.set_item(THEME_STORAGE_KEY, theme.as_str());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_round_trips_through_its_stored_value() {
        assert_eq!(Theme::from_str("dark"), Theme::Dark);
        assert_eq!(Theme::from_str("light"), Theme::Light);
        assert_eq!(Theme::from_str("unknown"), Theme::Light);
        assert_eq!(Theme::Dark.as_str(), "dark");
        assert_eq!(Theme::Light.toggled(), Theme::Dark);
        assert_eq!(Theme::Dark.toggled(), Theme::Light);
    }
}
