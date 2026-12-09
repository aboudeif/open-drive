//! Settings page: compression preset + per-format settings, language,
//! storage usage, change password (doc 02 FR-C1/FR-C6, NFR-I2).
//!
//! Preset select values are the server preset names (`off`, `lossless`,
//! `balanced`, `maximum`); the sliders mirror the server ranges
//! (JPEG 60–95, PNG 0–6) and are clamped to them on save. Settings
//! live on the typed endpoints (`GET/PATCH /api/v1/settings`,
//! `GET/PUT /api/v1/settings/compression`, Phase 1 item 1.2); the
//! storage section shows used-only usage (`GET /api/v1/storage/usage`,
//! item 1.3) — there is no quota, no total, no plan.

use leptos::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::api::{
    ApiError, CompressionPatch, SettingsPatch, apply_server_preferences, change_password,
    get_compression_settings, get_me, get_settings, get_storage_usage, persist_preferences,
    update_compression_settings, update_settings, use_session,
};
use crate::constants::{
    COMPRESSION_PRESET_DEFAULT, COMPRESSION_PRESETS, JPEG_QUALITY_DEFAULT, JPEG_QUALITY_MAX,
    JPEG_QUALITY_MAXIMUM_MAX, JPEG_QUALITY_MAXIMUM_MIN, JPEG_QUALITY_MIN, PASSWORD_MIN_CHARS,
    PNG_LEVEL_DEFAULT, PNG_LEVEL_MAX, PNG_LEVEL_MAXIMUM, PNG_LEVEL_MIN, STRIP_METADATA_DEFAULT,
};
use crate::format::format_size;
use crate::i18n::{available_locales, set_locale, tr, tr_params, use_locale};
use crate::theme::{Theme, set_theme, use_theme};

/// Settings page.
#[component]
pub fn SettingsPage() -> impl IntoView {
    let locale = use_locale();
    let theme = use_theme();
    let session = use_session();
    let preset: RwSignal<String> = RwSignal::new(COMPRESSION_PRESET_DEFAULT.to_string());
    let jpeg_quality: RwSignal<u8> = RwSignal::new(JPEG_QUALITY_DEFAULT);
    let png_level: RwSignal<u8> = RwSignal::new(PNG_LEVEL_DEFAULT);
    let strip_metadata: RwSignal<bool> = RwSignal::new(STRIP_METADATA_DEFAULT);
    let storage_used: RwSignal<u64> = RwSignal::new(0);
    let version_storage: RwSignal<u64> = RwSignal::new(0);
    let saved: RwSignal<bool> = RwSignal::new(false);
    let error: RwSignal<Option<ApiError>> = RwSignal::new(None);
    let current_password: RwSignal<String> = RwSignal::new(String::new());
    let new_password: RwSignal<String> = RwSignal::new(String::new());
    let password_changed: RwSignal<bool> = RwSignal::new(false);

    // Load the current profile (session + server locale/theme) and the
    // typed settings + storage usage once.
    {
        spawn_local(async move {
            if let Ok(me) = get_me().await {
                session.set(Some(me.clone()));
                apply_server_preferences(locale, theme, &me);
            }
            if let Ok(settings) = get_settings().await {
                preset.set(settings.compression_preset);
            }
            if let Ok(compression) = get_compression_settings().await {
                jpeg_quality.set(compression.jpeg_quality);
                png_level.set(compression.png_level);
                strip_metadata.set(compression.strip_metadata);
            }
            if let Ok(usage) = get_storage_usage().await {
                storage_used.set(usage.used_bytes);
                version_storage.set(usage.versions_bytes);
            }
        });
    }

    // Save: the preset goes to both typed endpoints (the account
    // settings carry it, and the compression endpoint resolves the
    // effective per-format values); locale/theme are re-sent too so a
    // failed quick-toggle persist is healed here.
    let save = move |_| {
        let preset_value = preset.get();
        let settings_patch = SettingsPatch {
            locale: Some(locale.get().code().to_string()),
            theme: Some(theme.get().server_value().to_string()),
            compression_preset: Some(preset_value.clone()),
        };
        let compression_patch = CompressionPatch {
            preset: Some(preset_value),
            jpeg_quality: Some(jpeg_quality.get().clamp(JPEG_QUALITY_MIN, JPEG_QUALITY_MAX)),
            png_level: Some(png_level.get().clamp(PNG_LEVEL_MIN, PNG_LEVEL_MAX)),
            strip_metadata: Some(strip_metadata.get()),
        };
        spawn_local(async move {
            let settings_result = update_settings(&settings_patch).await;
            let compression_result = update_compression_settings(&compression_patch).await;
            match (settings_result, compression_result) {
                (Ok(_), Ok(_)) => {
                    saved.set(true);
                    error.set(None);
                }
                (Err(err), _) | (_, Err(err)) => error.set(Some(err)),
            }
        });
    };

    let change_password_submit = move |_| {
        let current = current_password.get();
        let new = new_password.get();
        if new.chars().count() < PASSWORD_MIN_CHARS {
            error.set(Some(ApiError {
                status: 0,
                code: "validation_failed".to_string(),
                request_id: None,
            }));
            return;
        }
        spawn_local(async move {
            match change_password(&current, &new).await {
                Ok(()) => {
                    password_changed.set(true);
                    error.set(None);
                    current_password.set(String::new());
                    new_password.set(String::new());
                }
                Err(err) => error.set(Some(err)),
            }
        });
    };

    // Language switching reads its locales from
    // `available_locales()` (the one place that lists them), so a new
    // locale file only needs one entry there — no second hardcoded
    // list (doc 02 NFR-C4). `locale` is `Copy`, so each button's
    // handler owns its own read.

    view! {
        <section class="settings" data-testid="settings-page">
            <h1>{move || tr("settings.title")}</h1>
            <nav class="settings-section-nav" aria-label=move || tr("settings.title")>
                <a href="#general">{move || tr("settings.general")}</a>
                <a href="#compression">{move || tr("settings.compression")}</a>
                <a href="#storage">{move || tr("settings.storage")}</a>
                <a href="#security">{move || tr("settings.security")}</a>
            </nav>

            <h2 id="compression">{move || tr("settings.compression")}</h2>
            <label class="form-field">
                <span>{move || tr("settings.compression_preset")}</span>
                <select
                    data-testid="compression-preset"
                    prop:value=move || preset.get()
                    on:change=move |ev| preset.set(event_target_value(&ev))
                >
                    <For each=move || COMPRESSION_PRESETS key=|name| *name let:preset_name>
                        <option value=preset_name>{move || tr(&format!("settings.preset_{preset_name}"))}</option>
                    </For>
                </select>
            </label>
            <p class="hint">
                {move || tr(&format!("settings.preset_{}_hint", preset.get()))}
            </p>
            <p class="hint">{move || tr("settings.compression_future_only")}</p>
            <label class="form-field">
                <span>
                    {move || tr("settings.jpeg_quality")} " " {move || jpeg_quality.get().to_string()}
                </span>
                <input
                    type="range"
                    data-testid="jpeg-quality"
                    min=JPEG_QUALITY_MIN.to_string()
                    max=JPEG_QUALITY_MAX.to_string()
                    prop:value=move || jpeg_quality.get().to_string()
                    on:input=move |ev| {
                        if let Ok(value) = event_target_value(&ev).parse::<u8>() {
                            jpeg_quality.set(value);
                        }
                    }
                />
            </label>
            <p class="hint">
                {move || tr_params(
                    "settings.jpeg_quality_maximum",
                    &[
                        ("min", &JPEG_QUALITY_MAXIMUM_MIN.to_string()),
                        ("max", &JPEG_QUALITY_MAXIMUM_MAX.to_string()),
                    ],
                )}
            </p>
            <label class="form-field">
                <span>
                    {move || tr("settings.png_level")} " " {move || png_level.get().to_string()}
                </span>
                <input
                    type="range"
                    data-testid="png-level"
                    min=PNG_LEVEL_MIN.to_string()
                    max=PNG_LEVEL_MAX.to_string()
                    prop:value=move || png_level.get().to_string()
                    on:input=move |ev| {
                        if let Ok(value) = event_target_value(&ev).parse::<u8>() {
                            png_level.set(value);
                        }
                    }
                />
            </label>
            <p class="hint">
                {move || tr_params(
                    "settings.png_level_maximum",
                    &[("level", &PNG_LEVEL_MAXIMUM.to_string())],
                )}
            </p>
            <label class="form-field checkbox-field">
                <input
                    type="checkbox"
                    data-testid="strip-metadata"
                    prop:checked=move || strip_metadata.get()
                    on:change=move |ev| strip_metadata.set(event_target_checked(&ev))
                />
                <span>{move || tr("settings.strip_metadata")}</span>
            </label>
            <p class="hint">{move || tr("settings.original_always_kept")}</p>
            <button type="button" class="btn btn-primary" data-testid="settings-save" on:click=save>
                {move || tr("settings.save")}
            </button>
            <Show when=move || saved.get() fallback=|| view! { <></> }>
                <p class="success" role="status">{move || tr("settings.saved")}</p>
            </Show>

            <h2 id="general">{move || tr("settings.language")}</h2>
            <div class="locale-switcher" role="group" aria-label=move || tr("settings.language")>
                <For
                    each=move || available_locales().to_vec()
                    key=|item| item.code()
                    let:choice
                >
                    <button
                        type="button"
                        class:locale-active=move || locale.get() == choice
                        aria-pressed=move || (locale.get() == choice).to_string()
                        on:click=move |_| {
                            // Apply locally and persist to the server
                            // (decision D-05): a reload must not revert
                            // the choice to the stored value. Failures
                            // surface in the page error slot via the
                            // save flow; the local choice still applies.
                            set_locale(locale, choice);
                            persist_preferences(Some(choice), None);
                        }
                    >{move || tr(&choice.label_key())}</button>
                </For>
            </div>

            <h2>{move || tr("settings.theme")}</h2>
            <div class="appearance-options settings-appearance" role="group" aria-label=move || tr("settings.theme")>
                <button type="button" class:locale-active=move || theme.get() == Theme::Light on:click=move |_| { set_theme(theme, Theme::Light); persist_preferences(None, Some(Theme::Light)); }>{move || tr("settings.theme_light")}</button>
                <button type="button" class:locale-active=move || theme.get() == Theme::Dark on:click=move |_| { set_theme(theme, Theme::Dark); persist_preferences(None, Some(Theme::Dark)); }>{move || tr("settings.theme_dark")}</button>
                <button type="button" class:locale-active=move || theme.get() == Theme::System on:click=move |_| { set_theme(theme, Theme::System); persist_preferences(None, Some(Theme::System)); }>{move || tr("settings.theme_system")}</button>
            </div>

            <h2 id="storage">{move || tr("settings.quota")}</h2>
            <p>
                {move || tr_params(
                    "settings.quota_used",
                    &[
                        ("used", &format_size(storage_used.get())),
                        ("total", &tr("settings.quota_unlimited")),
                    ],
                )}
            </p>
            <p>
                {move || tr_params(
                    "settings.quota_versions",
                    &[("size", &format_size(version_storage.get()))],
                )}
            </p>

            <h2 id="security">{move || tr("auth.change_password.title")}</h2>
            <label class="form-field">
                <span>{move || tr("auth.change_password.current")}</span>
                <input
                    type="password"
                    data-testid="current-password"
                    autocomplete="current-password"
                    prop:value=move || current_password.get()
                    on:input=move |ev| current_password.set(event_target_value(&ev))
                />
            </label>
            <label class="form-field">
                <span>{move || tr("auth.change_password.new")}</span>
                <input
                    type="password"
                    data-testid="new-password"
                    autocomplete="new-password"
                    prop:value=move || new_password.get()
                    on:input=move |ev| new_password.set(event_target_value(&ev))
                />
            </label>
            <button type="button" class="btn btn-primary" data-testid="change-password-submit" on:click=change_password_submit>
                {move || tr("auth.change_password.submit")}
            </button>
            <Show when=move || password_changed.get() fallback=|| view! { <></> }>
                <p class="success" role="status">{move || tr("auth.change_password.success")}</p>
            </Show>
            <Show when=move || error.get().is_some() fallback=|| view! { <></> }>
                <p class="error" role="alert">
                    {move || error.get().map(|err| err.message()).unwrap_or_default()}
                </p>
            </Show>
        </section>
    }
}
