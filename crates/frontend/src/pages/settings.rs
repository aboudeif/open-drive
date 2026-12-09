//! Settings page: compression preset + per-format settings, language,
//! quota display, change password (doc 02 FR-C1/FR-C6, NFR-I2).
//!
//! Preset select values are the server preset names (`off`, `lossless`,
//! `balanced`, `maximum`); the sliders mirror the server ranges
//! (JPEG 60–95, PNG 0–6) and are clamped to them on save.

use leptos::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::api::{
    ApiError, SettingsPatch, change_password, get_me, get_quota, update_me, use_session,
};
use crate::constants::{
    COMPRESSION_PRESET_DEFAULT, COMPRESSION_PRESETS, JPEG_QUALITY_DEFAULT, JPEG_QUALITY_MAX,
    JPEG_QUALITY_MAXIMUM_MAX, JPEG_QUALITY_MAXIMUM_MIN, JPEG_QUALITY_MIN, KEEP_ORIGINAL_DEFAULT,
    PASSWORD_MIN_CHARS, PNG_LEVEL_DEFAULT, PNG_LEVEL_MAX, PNG_LEVEL_MAXIMUM, PNG_LEVEL_MIN,
    STRIP_METADATA_DEFAULT,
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
    let keep_original: RwSignal<bool> = RwSignal::new(KEEP_ORIGINAL_DEFAULT);
    let quota_used: RwSignal<u64> = RwSignal::new(0);
    let quota_total: RwSignal<Option<u64>> = RwSignal::new(None);
    let version_storage: RwSignal<u64> = RwSignal::new(0);
    let saved: RwSignal<bool> = RwSignal::new(false);
    let error: RwSignal<Option<ApiError>> = RwSignal::new(None);
    let current_password: RwSignal<String> = RwSignal::new(String::new());
    let new_password: RwSignal<String> = RwSignal::new(String::new());
    let password_changed: RwSignal<bool> = RwSignal::new(false);

    // Load the current profile + quota once.
    {
        spawn_local(async move {
            if let Ok(me) = get_me().await {
                session.set(Some(me.clone()));
                preset.set(
                    me.compression_preset
                        .clone()
                        .unwrap_or_else(|| COMPRESSION_PRESET_DEFAULT.to_string()),
                );
                jpeg_quality.set(
                    me.jpeg_quality
                        .or_else(|| me.setting_u8("jpeg_quality"))
                        .unwrap_or(JPEG_QUALITY_DEFAULT),
                );
                png_level.set(
                    me.png_level
                        .or_else(|| me.setting_u8("png_level"))
                        .unwrap_or(PNG_LEVEL_DEFAULT),
                );
                strip_metadata.set(
                    me.strip_metadata
                        .or_else(|| me.setting_bool("strip_metadata"))
                        .unwrap_or(STRIP_METADATA_DEFAULT),
                );
                keep_original.set(
                    me.keep_original
                        .or_else(|| me.setting_bool("keep_original"))
                        .unwrap_or(KEEP_ORIGINAL_DEFAULT),
                );
            }
            if let Ok(quota) = get_quota().await {
                quota_used.set(quota.used_bytes);
                quota_total.set(quota.quota_bytes);
                version_storage.set(quota.version_storage_bytes);
            }
        });
    }

    let save = move |_| {
        let patch = SettingsPatch {
            compression_preset: Some(preset.get()),
            jpeg_quality: Some(jpeg_quality.get().clamp(JPEG_QUALITY_MIN, JPEG_QUALITY_MAX)),
            png_level: Some(png_level.get().clamp(PNG_LEVEL_MIN, PNG_LEVEL_MAX)),
            strip_metadata: Some(strip_metadata.get()),
            keep_original: Some(keep_original.get()),
            language: Some(locale.get().code().to_string()),
            display_name: None,
        };
        spawn_local(async move {
            match update_me(&patch).await {
                Ok(_) => {
                    saved.set(true);
                    error.set(None);
                }
                Err(err) => error.set(Some(err)),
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
            <label class="form-field checkbox-field">
                <input
                    type="checkbox"
                    data-testid="keep-original"
                    prop:checked=move || keep_original.get()
                    on:change=move |ev| keep_original.set(event_target_checked(&ev))
                />
                <span>{move || tr("settings.keep_original")}</span>
            </label>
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
                        on:click=move |_| set_locale(locale, choice)
                    >{move || tr(&choice.label_key())}</button>
                </For>
            </div>

            <h2>{move || tr("settings.theme")}</h2>
            <div class="appearance-options settings-appearance" role="group" aria-label=move || tr("settings.theme")>
                <button type="button" class:locale-active=move || theme.get() == Theme::Light on:click=move |_| set_theme(theme, Theme::Light)>{move || tr("settings.theme_light")}</button>
                <button type="button" class:locale-active=move || theme.get() == Theme::Dark on:click=move |_| set_theme(theme, Theme::Dark)>{move || tr("settings.theme_dark")}</button>
                <button type="button" class:locale-active=move || theme.get() == Theme::System on:click=move |_| set_theme(theme, Theme::System)>{move || tr("settings.theme_system")}</button>
            </div>

            <h2 id="storage">{move || tr("settings.quota")}</h2>
            <p>
                {move || tr_params(
                    "settings.quota_used",
                    &[
                        ("used", &format_size(quota_used.get())),
                        (
                            "total",
                            &quota_total
                                .get()
                                .map(format_size)
                                .unwrap_or_else(|| tr("settings.quota_unlimited")),
                        ),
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
                    {move || error.get().map(|err| tr(&err.locale_key())).unwrap_or_default()}
                </p>
            </Show>
        </section>
    }
}
