//! i18n (NFR-C2, NFR-I2).
//!
//! All user-facing strings live in the locale files under
//! `crates/frontend/locales/` (English + Arabic from day one, French,
//! Spanish, German, Portuguese, Turkish, Russian and Hindi since the
//! 2026-12-09 language round); no string literal in a component is
//! user-facing copy. Lookup is a plain key lookup with the key itself
//! as the fallback, so a missing translation is visible (the raw key)
//! instead of silent.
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
    /// French.
    Fr,
    /// Spanish.
    Es,
    /// German.
    De,
    /// Portuguese.
    Pt,
    /// Turkish.
    Tr,
    /// Russian.
    Ru,
    /// Hindi.
    Hi,
}

impl Locale {
    /// BCP 47 language code, matching the locale file names.
    pub fn code(&self) -> &'static str {
        match self {
            Self::En => "en",
            Self::Ar => "ar",
            Self::Fr => "fr",
            Self::Es => "es",
            Self::De => "de",
            Self::Pt => "pt",
            Self::Tr => "tr",
            Self::Ru => "ru",
            Self::Hi => "hi",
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
            Self::Ar => "rtl",
            _ => "ltr",
        }
    }

    /// Parse a language code; unknown codes fall back to English.
    pub fn from_code(code: &str) -> Self {
        match code {
            "ar" => Self::Ar,
            "fr" => Self::Fr,
            "es" => Self::Es,
            "de" => Self::De,
            "pt" => Self::Pt,
            "tr" => Self::Tr,
            "ru" => Self::Ru,
            "hi" => Self::Hi,
            _ => Self::En,
        }
    }
}

fn tables() -> &'static HashMap<&'static str, HashMap<String, String>> {
    static TABLES: OnceLock<HashMap<&'static str, HashMap<String, String>>> = OnceLock::new();
    TABLES.get_or_init(|| {
        let mut tables = HashMap::new();
        let additions: HashMap<String, HashMap<String, String>> =
            serde_json::from_str(include_str!("../locales/redesign.json"))
                .expect("redesign locale file must be valid JSON");
        for (code, raw) in [
            ("en", include_str!("../locales/en.json")),
            ("ar", include_str!("../locales/ar.json")),
            ("fr", include_str!("../locales/fr.json")),
            ("es", include_str!("../locales/es.json")),
            ("de", include_str!("../locales/de.json")),
            ("pt", include_str!("../locales/pt.json")),
            ("tr", include_str!("../locales/tr.json")),
            ("ru", include_str!("../locales/ru.json")),
            ("hi", include_str!("../locales/hi.json")),
        ] {
            let mut parsed: HashMap<String, String> =
                serde_json::from_str(raw).expect("locale file must be valid JSON");
            if let Some(extra) = additions.get(code) {
                parsed.extend(extra.clone());
            }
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
        // New API-backed actions fall back to concise English until a
        // locale bundle carries its translation. This is preferable to
        // rendering an implementation key in a visible control.
        .or_else(|| match key {
            "files.favorites_title" => Some("Favorites".to_string()),
            "files.favorites_empty" => Some("No favorites yet.".to_string()),
            "files.favorite_add" => Some("Add to favorites".to_string()),
            "files.favorite_remove" => Some("Remove from favorites".to_string()),
            "settings.theme_light" => Some("Light".to_string()),
            "settings.theme_dark" => Some("Dark".to_string()),
            "settings.theme_system" => Some("System".to_string()),
            "files.filter_all" => Some("All".to_string()),
            "files.filter_folders" => Some("Folders".to_string()),
            "files.filter_documents" => Some("Documents".to_string()),
            "files.sort_modified" => Some("Last modified".to_string()),
            "files.sort_name" => Some("Name".to_string()),
            "files.sort_size" => Some("Size".to_string()),
            "files.grid_view" => Some("Grid view".to_string()),
            "files.list_view" => Some("List view".to_string()),
            "activity.details" => Some("Activity details".to_string()),
            "activity.detail_time" => Some("Time".to_string()),
            "activity.detail_target" => Some("Target".to_string()),
            "activity.detail_action" => Some("Action".to_string()),
            "settings.general" => Some("General".to_string()),
            "settings.security" => Some("Security".to_string()),
            "settings.storage" => Some("Storage".to_string()),
            "activity.file.favorited" => Some("{actor} added {file} to favorites".to_string()),
            "activity.file.unfavorited" => {
                Some("{actor} removed {file} from favorites".to_string())
            }
            "activity.folder.favorited" => Some("{actor} added {file} to favorites".to_string()),
            "activity.folder.unfavorited" => {
                Some("{actor} removed {file} from favorites".to_string())
            }
            "nav.shared_with_me" => Some("Shared with me".to_string()),
            "files.shared_subtitle" => {
                Some("Files and folders others shared with you.".to_string())
            }
            "nav.documents" => Some("Documents".to_string()),
            "files.documents_subtitle" => Some("Documents across your drive.".to_string()),
            "shares.my_links" => Some("My share links".to_string()),
            "common.back" => Some("Back".to_string()),
            "files.upload_folder" => Some("Upload folder".to_string()),
            "search.shortcut_ctrl_k" => Some("Ctrl K".to_string()),
            "format.mp4" => Some("MP4".to_string()),
            "format.webm" => Some("WebM".to_string()),
            "format.jpeg" => Some("JPEG".to_string()),
            "format.png" => Some("PNG".to_string()),
            "format.webp" => Some("WebP".to_string()),
            "format.gif" => Some("GIF".to_string()),
            "format.mp3" => Some("MP3".to_string()),
            "format.wav" => Some("WAV".to_string()),
            "format.flac" => Some("FLAC".to_string()),
            "notifications.share_granted" => {
                Some("Someone shared {file} with you".to_string())
            }
            "files.restore_title" => Some("Restore from trash".to_string()),
            "files.restore_confirm" => Some(
                "The selected items will be restored to their original location.".to_string(),
            ),
            "files.bulk_delete_partial" => {
                Some("{succeeded} deleted, {failed} could not be deleted.".to_string())
            }
            "files.bulk_restore_partial" => {
                Some("{succeeded} restored, {failed} could not be restored.".to_string())
            }
            "preview.unavailable" => Some(
                "Preview not available for this file type — download it instead.".to_string(),
            ),
            "preview.truncated" => {
                Some("Preview truncated — showing the first part of the file.".to_string())
            }
            "error.storage_quota_exceeded" => Some(
                "Storage is full — this upload would exceed your storage cap.".to_string(),
            ),
            "error.invalid_quota" => {
                Some("Enter a storage cap greater than 0 GB.".to_string())
            }
            "error.quota_not_editable" => Some(
                "The storage cap is set by your administrator/deployment and cannot be changed here."
                    .to_string(),
            ),
            "error.unknown_grantee" => Some("Enter a user ID to share with.".to_string()),
            "settings.quota_cap" => Some("Storage cap (GB)".to_string()),
            "settings.quota_apply" => Some("Apply".to_string()),
            "settings.quota_reset_default" => Some("Reset to default".to_string()),
            "settings.quota_remaining" => Some("{remaining} remaining of {total}".to_string()),
            "settings.quota_not_editable" => Some(
                "The storage cap is set by your administrator/deployment and cannot be changed here."
                    .to_string(),
            ),
            "settings.quota_uses_default" => {
                Some("No override set — using the deployment default.".to_string())
            }
            "settings.notifications" => Some("Notifications".to_string()),
            "settings.notifications_hint" => {
                Some("Choose which events send you a notification.".to_string())
            }
            "notifications.kind_comment_reply" => Some("Replies to your comments".to_string()),
            "notifications.kind_comment_mention" => {
                Some("Mentions of you in comments".to_string())
            }
            "notifications.kind_comment_top_level" => Some("New top-level comments".to_string()),
            "notifications.kind_share_granted" => Some("Files shared with you".to_string()),
            "music.unknown_album" => Some("Unknown album".to_string()),
            "music.unknown_artist" => Some("Unknown artist".to_string()),
            "music.albums" => Some("Albums".to_string()),
            "music.artists" => Some("Artists".to_string()),
            "share.grants_title" => Some("Shared with specific people".to_string()),
            "share.grant_user_id" => Some("User ID".to_string()),
            "share.grant_user_id_hint" => Some(
                "Enter the user's ID (not their email — email lookup is not available yet.)"
                    .to_string(),
            ),
            "share.grant_create" => Some("Share".to_string()),
            "share.grant_created" => Some("Shared.".to_string()),
            "upload.remaining_space" => Some("{remaining} remaining of {total}".to_string()),
            "upload.swipe_hint" => {
                Some("Swipe left or right to cancel or dismiss".to_string())
            }
            "storage.used_only" => Some("{used} used".to_string()),
            "error.request_id" => Some("Request ID: {id}".to_string()),
            _ => None,
        })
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
    &[
        Locale::En,
        Locale::Ar,
        Locale::Fr,
        Locale::Es,
        Locale::De,
        Locale::Pt,
        Locale::Tr,
        Locale::Ru,
        Locale::Hi,
    ]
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

/// The locale for plain (non-component) helpers such as the date
/// formatters in `format.rs`, which cannot take a locale signal: the
/// locale from context when one is provided (reads untracked, so the
/// helper itself never subscribes), else the persisted/default locale.
/// Host unit tests have no context and always get the default.
pub fn locale_now() -> Locale {
    // Host builds (unit tests) have no Leptos context and no browser
    // storage: always the default. On wasm the context read covers
    // in-render calls and the persisted value covers everything else
    // (the app writes localStorage on every locale switch).
    #[cfg(target_arch = "wasm32")]
    {
        use_context::<RwSignal<Locale>>()
            .map(|signal| signal.get_untracked())
            .unwrap_or_else(stored_locale)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        Locale::default()
    }
}

/// Translate `key` with the locale from [`locale_now`]. For plain
/// helpers only; components use [`tr`] so the text re-renders on a
/// locale switch.
pub fn tr_now(key: &str) -> String {
    t(key, locale_now())
}

/// Translate `key` with `{name}` params and the locale from
/// [`locale_now`]. For plain helpers only; components use [`tr_params`].
pub fn tr_params_now(key: &str, params: &[(&str, &str)]) -> String {
    t_params(key, locale_now(), params)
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
    fn all_locales_round_trip_through_codes_and_are_ltr_except_arabic() {
        for locale in available_locales() {
            assert_eq!(Locale::from_code(locale.code()), *locale);
            assert_eq!(
                locale.dir(),
                if *locale == Locale::Ar { "rtl" } else { "ltr" }
            );
        }
        assert_eq!(available_locales().len(), 9);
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
