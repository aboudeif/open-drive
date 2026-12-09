//! i18n (NFR-C2, NFR-I2).
//!
//! All user-facing strings live in the locale files under
//! `crates/frontend/locales/` (English + Arabic from day one); no string
//! literal in a component is user-facing copy. Lookup is a plain key
//! lookup with the key itself as the fallback, so a missing translation
//! is visible (the raw key) instead of silent.
//!
//! Pattern (foundation, kept and extended by Stream 7): the locale files
//! are compiled in with `include_str!`; the active locale is a
//! `RwSignal<Locale>` in Leptos context, persisted to localStorage and
//! applied to `<html lang>` / `<html dir>` so Arabic renders RTL.
//! Interpolations use `{name}` placeholders replaced by [`t_params`];
//! activity rows are rendered from server-side template keys + params
//! (doc 02 FR-L1) through the same function.
//!
//! No `leptos_i18n` crate is used: it would need build.rs codegen and its
//! Leptos 0.8 pairing is unverified; this pattern already satisfies
//! NFR-I2/NFR-C2 (see `crates/frontend/Cargo.toml`).

use std::collections::HashMap;
use std::sync::OnceLock;

use leptos::prelude::*;

#[cfg(target_arch = "wasm32")]
use crate::constants::LOCALE_STORAGE_KEY;

/// Supported UI locales.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Locale {
    /// English (default).
    #[default]
    En,
    /// Arabic (RTL).
    Ar,
}

impl Locale {
    /// BCP 47 language code, matching the locale file names.
    pub fn code(&self) -> &'static str {
        match self {
            Self::En => "en",
            Self::Ar => "ar",
        }
    }

    /// Locale key of the language's own display name in the picker
    /// (e.g. `settings.language_en` = "English"). Derived from the
    /// code, so a new locale file only needs its `settings.language_*`
    /// key added — no second list to update.
    pub fn label_key(&self) -> String {
        format!("settings.language_{}", self.code())
    }

    /// Text direction for the `<html dir>` attribute. Only used on
    /// wasm32 (`apply_locale_to_document`); kept for the host unit
    /// tests as well.
    #[cfg(any(target_arch = "wasm32", test))]
    pub fn dir(&self) -> &'static str {
        match self {
            Self::En => "ltr",
            Self::Ar => "rtl",
        }
    }

    /// Parse a language code; unknown codes fall back to English.
    /// Only used on wasm32 (`stored_locale`); kept for the host unit
    /// tests as well.
    #[cfg(any(target_arch = "wasm32", test))]
    pub fn from_code(code: &str) -> Self {
        match code {
            "ar" => Self::Ar,
            _ => Self::En,
        }
    }
}

fn tables() -> &'static HashMap<&'static str, HashMap<String, String>> {
    static TABLES: OnceLock<HashMap<&'static str, HashMap<String, String>>> = OnceLock::new();
    TABLES.get_or_init(|| {
        let mut tables = HashMap::new();
        for (code, raw) in [
            ("en", include_str!("../locales/en.json")),
            ("ar", include_str!("../locales/ar.json")),
        ] {
            let parsed: HashMap<String, String> =
                serde_json::from_str(raw).expect("locale file must be valid JSON");
            tables.insert(code, parsed);
        }
        tables
    })
}

/// Translate `key` for `locale`. Returns the key itself when the
/// translation is missing, so gaps are visible in review.
pub fn t(key: &str, locale: Locale) -> String {
    tables()
        .get(locale.code())
        .and_then(|table| table.get(key))
        .cloned()
        .unwrap_or_else(|| key.to_string())
}

/// Translate `key` for `locale`, replacing `{name}` placeholders with the
/// given values. Unknown placeholders are left untouched; a missing key
/// falls back to the key itself (see [`t`]).
pub fn t_params(key: &str, locale: Locale, params: &[(&str, &str)]) -> String {
    let mut text = t(key, locale);
    for (name, value) in params {
        let placeholder = format!("{{{name}}}");
        text = text.replace(&placeholder, value);
    }
    text
}

/// The locales the UI offers, in picker order. This is the ONE place
/// that lists them: the header quick switcher, the settings menu and
/// the settings page all read from here, so adding a locale file later
/// (and one entry here) is enough — no second hardcoded list exists
/// (doc 02 NFR-C4).
pub fn available_locales() -> &'static [Locale] {
    &[Locale::En, Locale::Ar]
}

/// Read the persisted locale from localStorage (wasm only). Native test
/// builds have no browser storage and always return the default.
fn stored_locale() -> Locale {
    #[cfg(target_arch = "wasm32")]
    {
        let stored = web_sys::window()
            .and_then(|window| window.local_storage().ok().flatten())
            .and_then(|storage| storage.get_item(LOCALE_STORAGE_KEY).ok().flatten());
        match stored.as_deref() {
            Some(code) => Locale::from_code(code),
            None => Locale::default(),
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        Locale::default()
    }
}

/// Apply the locale to the document element (`lang` + `dir`). No-op on
/// non-wasm targets.
pub fn apply_locale_to_document(locale: Locale) {
    #[cfg(target_arch = "wasm32")]
    {
        if let Some(document) = web_sys::window().and_then(|window| window.document())
            && let Some(element) = document.document_element()
        {
            let _ = element.set_attribute("lang", locale.code());
            let _ = element.set_attribute("dir", locale.dir());
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = locale;
    }
}

/// Create the locale signal, provide it in context, and apply it to the
/// document. Called once at the app root.
pub fn provide_locale() -> RwSignal<Locale> {
    let locale = RwSignal::new(stored_locale());
    provide_context(locale);
    apply_locale_to_document(locale.get_untracked());
    locale
}

/// Read the locale signal from context. Panics when called outside the
/// app root (every component is rendered under it).
pub fn use_locale() -> RwSignal<Locale> {
    expect_context::<RwSignal<Locale>>()
}

/// Switch locale, persist the choice, and apply it to the document.
pub fn set_locale(locale_signal: RwSignal<Locale>, locale: Locale) {
    locale_signal.set(locale);
    apply_locale_to_document(locale);
    #[cfg(target_arch = "wasm32")]
    {
        if let Some(window) = web_sys::window()
            && let Ok(Some(storage)) = window.local_storage()
        {
            let _ = storage.set_item(LOCALE_STORAGE_KEY, locale.code());
        }
    }
}

/// Translate `key` with the current locale from context. Call inside a
/// `view!` closure (`move || tr("…")`) so the text re-renders when the
/// locale changes; a bare call outside a reactive closure reads once.
pub fn tr(key: &str) -> String {
    let locale = use_locale();
    t(key, locale.get())
}

/// Translate `key` with `{name}` params, with the current locale from
/// context. Same reactivity rule as [`tr`].
pub fn tr_params(key: &str, params: &[(&str, &str)]) -> String {
    let locale = use_locale();
    t_params(key, locale.get(), params)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locales_contain_the_skeleton_keys() {
        assert_eq!(t("app.title", Locale::En), "Open Drive");
        assert_eq!(t("app.tagline", Locale::Ar), "ملفاتك، تحت سيطرتك");
    }

    #[test]
    fn missing_keys_fall_back_to_the_key_itself() {
        assert_eq!(t("does.not.exist", Locale::En), "does.not.exist");
    }

    #[test]
    fn arabic_is_rtl_and_english_is_ltr() {
        assert_eq!(Locale::Ar.dir(), "rtl");
        assert_eq!(Locale::En.dir(), "ltr");
        assert_eq!(Locale::from_code("ar"), Locale::Ar);
        assert_eq!(Locale::from_code("xx"), Locale::En);
    }

    #[test]
    fn params_replace_placeholders() {
        assert_eq!(
            t_params(
                "images.lightbox_counter",
                Locale::En,
                &[("current", "2"), ("total", "5")]
            ),
            "Image 2 of 5"
        );
        assert_eq!(
            t_params(
                "images.lightbox_counter",
                Locale::Ar,
                &[("current", "2"), ("total", "5")]
            ),
            "الصورة 2 من 5"
        );
    }

    #[test]
    fn params_leave_unknown_placeholders_untouched() {
        assert_eq!(
            t_params("images.lightbox_counter", Locale::En, &[("current", "2")]),
            "Image 2 of {total}"
        );
    }
}
