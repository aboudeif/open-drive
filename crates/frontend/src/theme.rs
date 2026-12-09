//! UI theme (light / dark), persisted to localStorage and applied to
//! the document element as `data-theme` (NFR-I2: the dark-mode toggle
//! lives in the settings menu; a quick-access icon stays in the
//! header). The CSS reads `html[data-theme="dark"]` (`styles.css`);
//! the default is light, matching the stylesheet's `:root` values.

use leptos::prelude::*;

#[cfg(target_arch = "wasm32")]
use crate::constants::THEME_STORAGE_KEY;

/// Light (default) or dark UI theme.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Theme {
    /// Light theme.
    #[default]
    Light,
    /// Dark theme.
    Dark,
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
        }
    }

    /// Parse a stored value; anything unknown falls back to light.
    #[cfg(any(target_arch = "wasm32", test))]
    pub fn from_str(value: &str) -> Self {
        match value {
            "dark" => Self::Dark,
            _ => Self::Light,
        }
    }

    /// The opposite theme (what the toggle switches to).
    pub fn toggled(&self) -> Self {
        match self {
            Self::Light => Self::Dark,
            Self::Dark => Self::Light,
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
            let _ = element.set_attribute("data-theme", theme.as_str());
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
    theme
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
