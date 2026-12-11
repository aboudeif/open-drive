//! Settings page (`settings.png`, redesign §11):
//! - Tabs: General, Compression, Storage, Sync, Security,
//!   Notifications, Advanced (review-fix round item 11 — no "All"
//!   tab; Sync and Advanced are real tabs with real content)
//! - 2-column desktop layout: the main column switches per tab
//!   (General = Language + Appearance; Compression = preset +
//!   sliders + strip metadata + Keep-original; Storage = the
//!   storage card; Sync = backup status; Security = password
//!   change only; Notifications = per-kind toggles; Advanced =
//!   API Keys + classification editor); the side column shows the
//!   Storage Usage card always (real used vs the real cap — FL-57
//!   default 100 GB, adjustable when the deployment allows it;
//!   NO Upgrade Plan). Only the main column is tab-gated — the
//!   side column never disappears (the old tab bug).

use leptos::prelude::*;
use leptos_router::hooks::use_location;
use wasm_bindgen_futures::{JsFuture, spawn_local};

use crate::api::{
    ApiError, ApiKeyCreatedItem, ApiKeyItem, BackupStatus, CompressionPatch,
    NotificationPreference, SettingsPatch, StorageUsage, apply_server_preferences, change_password,
    create_api_key, get_backup_status, get_classifications, get_compression_settings, get_me,
    get_notification_preferences, get_settings, get_storage_usage, list_api_keys,
    persist_preferences, revoke_api_key, set_notification_preferences, update_classifications,
    update_compression_settings, update_settings, use_session,
};
use crate::components::icons::Icon;
use crate::constants::{
    BYTES_PER_GIB, CLASSIFICATION_LABEL_MAX_CHARS, CLASSIFICATION_LIST_MAX_ENTRIES,
    COMPRESSION_PRESET_DEFAULT, COMPRESSION_PRESETS, JPEG_QUALITY_DEFAULT, JPEG_QUALITY_MAX,
    JPEG_QUALITY_MAXIMUM_MAX, JPEG_QUALITY_MAXIMUM_MIN, JPEG_QUALITY_MIN, PASSWORD_MIN_CHARS,
    PERCENT_SCALE, PNG_LEVEL_DEFAULT, PNG_LEVEL_MAX, PNG_LEVEL_MAXIMUM, PNG_LEVEL_MIN,
    STRIP_METADATA_DEFAULT,
};
use crate::format::{format_short_date_ms, format_size};
use crate::i18n::{Locale, available_locales, set_locale, tr, tr_params, use_locale};
use crate::theme::{Theme, set_theme, use_theme};

/// Locale key for a notification kind (FL-34). Unknown kinds fall
/// back to the raw kind string so a new server kind never renders
/// as a blank label.
fn notif_kind_label(kind: &str) -> String {
    match kind {
        "comment.reply" => tr("notifications.kind_comment_reply"),
        "comment.mention" => tr("notifications.kind_comment_mention"),
        "comment.top_level" => tr("notifications.kind_comment_top_level"),
        "share.granted" => tr("notifications.kind_share_granted"),
        _ => kind.to_string(),
    }
}

/// One classification list editor (review-fix round items 2/11):
/// the deployment-wide label list for Images or Videos. Additions
/// are validated client-side (non-empty, ≤ 40 chars, unique, ≤ 20
/// entries); the Save button re-validates the whole list before
/// the PUT (mirroring the server's rules).
#[component]
fn ClassificationEditor(
    title: String,
    labels: RwSignal<Vec<String>>,
    new_label: RwSignal<String>,
) -> impl IntoView {
    let add_label = move || {
        let value = new_label.get().trim().to_string();
        if value.is_empty()
            || value.chars().count() > CLASSIFICATION_LABEL_MAX_CHARS
            || labels.get().len() >= CLASSIFICATION_LIST_MAX_ENTRIES
            || labels.get().iter().any(|label| label == &value)
        {
            return;
        }
        labels.update(|list| list.push(value));
        new_label.set(String::new());
    };
    view! {
        <div class="classification-editor">
            <h3>{title}</h3>
            <ul class="classification-list">
                <For each=move || labels.get() key=|label| label.clone() let:label>
                    {move || {
                        let label_for_remove = label.clone();
                        view! {
                            <li class="classification-row">
                                <span dir="auto">{label.clone()}</span>
                                <button
                                    type="button"
                                    class="btn btn-icon"
                                    aria-label=move || tr("settings.classification_remove")
                                    title=move || tr("settings.classification_remove")
                                    on:click=move |_| {
                                        labels.update(|list| list.retain(|item| item != &label_for_remove));
                                    }
                                >
                                    <Icon kind="close" />
                                </button>
                            </li>
                        }
                    }}
                </For>
            </ul>
            <div class="classification-add-row">
                <input
                    type="text"
                    maxlength=CLASSIFICATION_LABEL_MAX_CHARS.to_string()
                    placeholder=move || tr("settings.classification_add")
                    prop:value=move || new_label.get()
                    on:input=move |ev| new_label.set(event_target_value(&ev))
                    on:keydown=move |ev: leptos::ev::KeyboardEvent| {
                        if ev.key() == "Enter" {
                            ev.prevent_default();
                            add_label();
                        }
                    }
                />
                <button type="button" class="btn" on:click=move |_| add_label()>
                    {move || tr("settings.classification_add")}
                </button>
            </div>
        </div>
    }
}

/// The `?tab=` deep-link value (review-fix round item 10): the
/// account menu's Storage row and the sidebar storage card link
/// to `/settings?tab=storage`, so the Storage tab opens directly
/// instead of the default Compression tab.
fn tab_from_search(search: &str) -> Option<&'static str> {
    for pair in search.trim_start_matches('?').split('&') {
        let mut parts = pair.splitn(2, '=');
        if parts.next() == Some("tab") {
            return match parts.next() {
                Some("general") => Some("general"),
                Some("compression") => Some("compression"),
                Some("storage") => Some("storage"),
                Some("sync") => Some("sync"),
                Some("security") => Some("security"),
                Some("notifications") => Some("notifications"),
                Some("advanced") => Some("advanced"),
                _ => None,
            };
        }
    }
    None
}

/// Settings page.
#[component]
pub fn SettingsPage() -> AnyView {
    let locale = use_locale();
    let theme = use_theme();
    let session = use_session();
    let location = use_location();

    let active_tab: RwSignal<&'static str> = RwSignal::new("compression");
    // Deep-link: `?tab=storage` (from the account menu / sidebar)
    // selects the tab on arrival.
    Effect::new(move |_| {
        if let Some(tab) = tab_from_search(&location.search.get()) {
            active_tab.set(tab);
        }
    });
    let preset: RwSignal<String> = RwSignal::new(COMPRESSION_PRESET_DEFAULT.to_string());
    let jpeg_quality: RwSignal<u8> = RwSignal::new(JPEG_QUALITY_DEFAULT);
    let png_level: RwSignal<u8> = RwSignal::new(PNG_LEVEL_DEFAULT);
    let strip_metadata: RwSignal<bool> = RwSignal::new(STRIP_METADATA_DEFAULT);
    // Review-fix round item 11: "Keep the original file" returns
    // (the Phase 1 removal is reversed by Abdullah's decision).
    let keep_original: RwSignal<bool> = RwSignal::new(true);
    let storage_usage: RwSignal<StorageUsage> = RwSignal::new(StorageUsage::default());
    let saved: RwSignal<bool> = RwSignal::new(false);
    let error: RwSignal<Option<ApiError>> = RwSignal::new(None);

    let current_password: RwSignal<String> = RwSignal::new(String::new());
    let new_password: RwSignal<String> = RwSignal::new(String::new());
    let password_changed: RwSignal<bool> = RwSignal::new(false);

    let api_keys: RwSignal<Vec<ApiKeyItem>> = RwSignal::new(Vec::new());
    let new_key_name: RwSignal<String> = RwSignal::new(String::new());
    let created_key: RwSignal<Option<ApiKeyCreatedItem>> = RwSignal::new(None);
    let key_copied: RwSignal<bool> = RwSignal::new(false);

    // FL-34: per-kind notification preferences, rendered from the
    // GET response itself (no hardcoded kind list).
    let notif_prefs: RwSignal<Vec<NotificationPreference>> = RwSignal::new(Vec::new());
    let notif_saved: RwSignal<bool> = RwSignal::new(false);

    // Review-fix round item 11: Sync tab = the backup-status
    // endpoint (real backups only; an empty deployment shows an
    // honest empty state, never invented Litestream state).
    let backup_status: RwSignal<Option<BackupStatus>> = RwSignal::new(None);

    // Review-fix round items 2/11: the classification-list editor
    // lives in the Advanced tab — the deployment-wide Images /
    // Videos label lists, editable (1–20 labels, 1–40 chars each).
    let class_images: RwSignal<Vec<String>> = RwSignal::new(Vec::new());
    let class_videos: RwSignal<Vec<String>> = RwSignal::new(Vec::new());
    let class_new_image: RwSignal<String> = RwSignal::new(String::new());
    let class_new_video: RwSignal<String> = RwSignal::new(String::new());
    let class_saved: RwSignal<bool> = RwSignal::new(false);
    let class_error: RwSignal<Option<String>> = RwSignal::new(None);

    // FL-57: storage-cap editor. `quota_input_gb` holds the stored
    // per-user override in GB (empty = no override, i.e. the
    // deployment default); `quota_editable` is the deployment flag —
    // when false the control is disabled with an honest explanation
    // and the server rejects any quota PATCH anyway.
    let quota_input_gb: RwSignal<String> = RwSignal::new(String::new());
    let quota_editable: RwSignal<bool> = RwSignal::new(true);
    let quota_saved: RwSignal<bool> = RwSignal::new(false);

    {
        spawn_local(async move {
            if let Ok(me) = get_me().await {
                session.set(Some(me.clone()));
                apply_server_preferences(locale, theme, &me);
            }
            if let Ok(settings) = get_settings().await {
                preset.set(settings.compression_preset);
                quota_editable.set(settings.quota_user_editable);
                quota_input_gb.set(
                    settings
                        .quota_bytes
                        .map(|bytes| format!("{}", bytes as f64 / BYTES_PER_GIB as f64))
                        .unwrap_or_default(),
                );
            }
            if let Ok(compression) = get_compression_settings().await {
                jpeg_quality.set(compression.jpeg_quality);
                png_level.set(compression.png_level);
                strip_metadata.set(compression.strip_metadata);
                keep_original.set(compression.keep_original);
            }
            if let Ok(usage) = get_storage_usage().await {
                storage_usage.set(usage);
            }
            if let Ok(keys) = list_api_keys().await {
                api_keys.set(keys.items);
            }
            if let Ok(prefs) = get_notification_preferences().await {
                notif_prefs.set(prefs);
            }
            if let Ok(status) = get_backup_status().await {
                backup_status.set(Some(status));
            }
            if let Ok(lists) = get_classifications().await {
                class_images.set(lists.images);
                class_videos.set(lists.videos);
            }
        });
    }

    let save = move |_| {
        let preset_value = preset.get();
        let settings_patch = SettingsPatch {
            locale: Some(locale.get().code().to_string()),
            theme: Some(theme.get().server_value().to_string()),
            compression_preset: Some(preset_value.clone()),
            quota_bytes: None,
        };
        let compression_patch = CompressionPatch {
            preset: Some(preset_value),
            jpeg_quality: Some(jpeg_quality.get().clamp(JPEG_QUALITY_MIN, JPEG_QUALITY_MAX)),
            png_level: Some(png_level.get().clamp(PNG_LEVEL_MIN, PNG_LEVEL_MAX)),
            strip_metadata: Some(strip_metadata.get()),
            keep_original: Some(keep_original.get()),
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

    let reset_defaults = move |_| {
        preset.set(COMPRESSION_PRESET_DEFAULT.to_string());
        jpeg_quality.set(JPEG_QUALITY_DEFAULT);
        png_level.set(PNG_LEVEL_DEFAULT);
        strip_metadata.set(STRIP_METADATA_DEFAULT);
        keep_original.set(true);
        saved.set(false);
    };

    // Review-fix round item 11: validate + save the classification
    // lists (mirrors the server's 1–20 / 1–40 / unique rules so a
    // rejected save is explained before the round trip).
    let save_classifications = move |_| {
        let images = class_images.get();
        let videos = class_videos.get();
        let valid = |labels: &[String]| {
            !labels.is_empty()
                && labels.len() <= CLASSIFICATION_LIST_MAX_ENTRIES
                && labels.iter().all(|label| {
                    let trimmed = label.trim();
                    !trimmed.is_empty() && trimmed.chars().count() <= CLASSIFICATION_LABEL_MAX_CHARS
                })
                && {
                    let mut seen = std::collections::HashSet::new();
                    labels
                        .iter()
                        .all(|label| seen.insert(label.trim().to_string()))
                }
        };
        if !valid(&images) || !valid(&videos) {
            class_error.set(Some(tr("settings.classification_invalid")));
            class_saved.set(false);
            return;
        }
        class_error.set(None);
        spawn_local(async move {
            match update_classifications(&images, &videos).await {
                Ok(saved_lists) => {
                    class_images.set(saved_lists.images);
                    class_videos.set(saved_lists.videos);
                    class_saved.set(true);
                }
                Err(err) => class_error.set(Some(err.locale_key())),
            }
        });
    };

    // FL-57: apply the quota override from the GB input (positive
    // number only; anything else is a validation error, never a
    // silent no-op). Refreshes the usage card so the meter follows
    // the new cap immediately.
    let quota_apply = move |_| {
        let parsed = quota_input_gb.get().trim().parse::<f64>();
        let bytes = match parsed {
            Ok(gb) if gb > 0.0 => Some((gb * BYTES_PER_GIB as f64).round() as u64),
            _ => None,
        };
        let Some(bytes) = bytes.filter(|b| *b > 0) else {
            error.set(Some(ApiError {
                status: 0,
                code: "settings.invalid_quota".to_string(),
                request_id: None,
            }));
            return;
        };
        spawn_local(async move {
            let patch = SettingsPatch {
                quota_bytes: Some(Some(bytes)),
                ..Default::default()
            };
            match update_settings(&patch).await {
                Ok(settings) => {
                    quota_input_gb.set(format!("{}", bytes as f64 / BYTES_PER_GIB as f64));
                    quota_editable.set(settings.quota_user_editable);
                    quota_saved.set(true);
                    error.set(None);
                    if let Ok(usage) = get_storage_usage().await {
                        storage_usage.set(usage);
                    }
                }
                Err(err) => error.set(Some(err)),
            }
        });
    };

    // FL-57: reset the override to NULL — the effective cap returns
    // to the deployment default (100 GB).
    let quota_reset = move |_| {
        spawn_local(async move {
            let patch = SettingsPatch {
                quota_bytes: Some(None),
                ..Default::default()
            };
            match update_settings(&patch).await {
                Ok(_) => {
                    quota_input_gb.set(String::new());
                    quota_saved.set(true);
                    error.set(None);
                    if let Ok(usage) = get_storage_usage().await {
                        storage_usage.set(usage);
                    }
                }
                Err(err) => error.set(Some(err)),
            }
        });
    };

    // FL-34: toggling a kind saves immediately; on failure the
    // toggle reverts to the last saved state and the error shows.
    let notif_toggle: Callback<(String, bool)> =
        Callback::new(move |(kind, enabled): (String, bool)| {
            let previous = notif_prefs.get();
            let mut next = previous.clone();
            if let Some(pref) = next.iter_mut().find(|p| p.kind == kind) {
                pref.enabled = enabled;
            }
            notif_prefs.set(next.clone());
            spawn_local(async move {
                match set_notification_preferences(&next).await {
                    Ok(saved_prefs) => {
                        notif_prefs.set(saved_prefs);
                        notif_saved.set(true);
                        error.set(None);
                    }
                    Err(err) => {
                        notif_prefs.set(previous);
                        error.set(Some(err));
                    }
                }
            });
        });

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

    let create_key_submit = move |_| {
        let name_val = new_key_name.get();
        let opt_name = if name_val.trim().is_empty() {
            None
        } else {
            Some(name_val.trim().to_string())
        };
        spawn_local(async move {
            match create_api_key(opt_name.as_deref()).await {
                Ok(created) => {
                    created_key.set(Some(created));
                    key_copied.set(false);
                    new_key_name.set(String::new());
                    if let Ok(keys) = list_api_keys().await {
                        api_keys.set(keys.items);
                    }
                }
                Err(err) => error.set(Some(err)),
            }
        });
    };

    let revoke_key_click = Callback::new(move |id: String| {
        spawn_local(async move {
            if revoke_api_key(&id).await.is_ok()
                && let Ok(keys) = list_api_keys().await
            {
                api_keys.set(keys.items);
            }
        });
    });

    let copy_created_key = move |raw: String| {
        spawn_local(async move {
            if let Some(window) = web_sys::window() {
                let clipboard = window.navigator().clipboard();
                let _ = JsFuture::from(clipboard.write_text(&raw)).await;
                key_copied.set(true);
            }
        });
    };

    // Review-fix round item 11: no "All" tab (it masked the
    // tab-gating bug); Sync and Advanced are real tabs with real
    // content. The predicates are exact matches — each tab shows
    // its own main column, never a blend.
    let show_general = move || active_tab.get() == "general";
    let show_compression = move || active_tab.get() == "compression";
    let show_storage = move || active_tab.get() == "storage";
    let show_sync = move || active_tab.get() == "sync";
    let show_security = move || active_tab.get() == "security";
    let show_notifications = move || active_tab.get() == "notifications";
    let show_advanced = move || active_tab.get() == "advanced";

    // The storage card renders in the side column always, and again
    // in the main column on the Storage tab (two instances bound to
    // the same signals, distinct ids — review-fix round item 11).

    // API Keys card (review-fix round item 11): lives in the
    // Advanced tab now, not under Security.
    let api_keys_card = move || {
        view! {
        <article class="settings-card" id="api-keys">
                            <div class="settings-card-header">
                                <span class="settings-card-icon"><Icon kind="key" /></span>
                                <div>
                                    <h2>{move || tr("settings.api_keys")}</h2>
                                    <p class="hint">{move || tr("settings.api_keys_hint")}</p>
                                </div>
                            </div>
                            <div class="api-key-create-row">
                                <input
                                    type="text"
                                    placeholder=move || tr("settings.api_key_name")
                                    prop:value=move || new_key_name.get()
                                    on:input=move |ev| new_key_name.set(event_target_value(&ev))
                                />
                                <button type="button" class="btn btn-primary" on:click=create_key_submit>
                                    {move || tr("settings.api_key_create")}
                                </button>
                            </div>
                            <Show when=move || created_key.get().is_some() fallback=|| view! { <></> }>
                                {move || created_key.get().map(|key| {
                                    let raw = key.key.clone();
                                    let raw_copy = raw.clone();
                                    view! {
                                        <div class="settings-callout">
                                            <Icon kind="key" />
                                            <div class="created-key-box">
                                                <code dir="ltr">{raw}</code>
                                                <button type="button" class="btn" on:click=move |_| copy_created_key(raw_copy.clone())>
                                                    {move || tr(if key_copied.get() { "share.copied" } else { "share.copy_link" })}
                                                </button>
                                            </div>
                                        </div>
                                    }
                                })}
                            </Show>
                            <ul class="api-keys-list">
                                <For each=move || api_keys.get() key=|k| k.id.clone() let:k>
                                    {move || {
                                        let id_revoke = StoredValue::new(k.id.clone());
                                        let revoked = k.revoked_at.is_some();
                                        view! {
                                            <li class="api-key-row">
                                                <div>
                                                    <strong dir="auto">{k.name.clone().unwrap_or_else(|| k.prefix.clone())}</strong>
                                                    <span class="hint">{format!("{} · {}", k.prefix, format_short_date_ms(k.created_at))}</span>
                                                </div>
                                                <Show when=move || !revoked fallback=|| view! {
                                                    <span class="hint">{move || tr("settings.api_key_revoked")}</span>
                                                }>
                                                    <button
                                                        type="button"
                                                        class="btn btn-danger"
                                                        on:click=move |_| revoke_key_click.run(id_revoke.get_value())
                                                    >
                                                        {move || tr("share.revoke")}
                                                    </button>
                                                </Show>
                                            </li>
                                        }
                                    }}
                                </For>
                            </ul>
                        </article>
        }
    };

    // Language + Appearance cards (review-fix round item 11): the
    // General tab's main column.
    let general_cards = move || {
        view! {
        <div class="settings-general-group">
                        <article class="settings-card" id="general">
                            <div class="settings-card-header">
                                <span class="settings-card-icon"><Icon kind="language" /></span>
                                <div>
                                    <h2>{move || tr("settings.language")}</h2>
                                    <p class="hint">{move || tr("settings.language_hint")}</p>
                                </div>
                            </div>
                            <label class="form-field">
                                <span class="visually-hidden">{move || tr("settings.language")}</span>
                                <select
                                    prop:value=move || locale.get().code()
                                    on:change=move |ev| {
                                        let code = event_target_value(&ev);
                                        let choice = Locale::from_code(&code);
                                        set_locale(locale, choice);
                                        persist_preferences(Some(choice), None);
                                    }
                                >
                                    <For each=move || available_locales().to_vec() key=|item| item.code() let:choice>
                                        <option value=choice.code()>{move || tr(&choice.label_key())}</option>
                                    </For>
                                </select>
                            </label>
                        </article>

                        <article class="settings-card">
                            <div class="settings-card-header">
                                <span class="settings-card-icon"><Icon kind="sun" /></span>
                                <div>
                                    <h2>{move || tr("settings.theme")}</h2>
                                    <p class="hint">{move || tr("settings.theme_hint")}</p>
                                </div>
                            </div>
                            <div class="appearance-cards" role="group" aria-label=move || tr("settings.theme")>
                                <button
                                    type="button"
                                    class="appearance-card"
                                    class:active=move || theme.get() == Theme::Light
                                    aria-pressed=move || (theme.get() == Theme::Light).to_string()
                                    on:click=move |_| {
                                        set_theme(theme, Theme::Light);
                                        persist_preferences(None, Some(Theme::Light));
                                    }
                                >
                                    <Show when=move || theme.get() == Theme::Light fallback=|| view! { <></> }>
                                        <span class="appearance-check" aria-hidden="true"><Icon kind="check" /></span>
                                    </Show>
                                    <Icon kind="sun" />
                                    <span>{move || tr("settings.theme_light")}</span>
                                </button>
                                <button
                                    type="button"
                                    class="appearance-card"
                                    class:active=move || theme.get() == Theme::Dark
                                    aria-pressed=move || (theme.get() == Theme::Dark).to_string()
                                    on:click=move |_| {
                                        set_theme(theme, Theme::Dark);
                                        persist_preferences(None, Some(Theme::Dark));
                                    }
                                >
                                    <Show when=move || theme.get() == Theme::Dark fallback=|| view! { <></> }>
                                        <span class="appearance-check" aria-hidden="true"><Icon kind="check" /></span>
                                    </Show>
                                    <Icon kind="moon" />
                                    <span>{move || tr("settings.theme_dark")}</span>
                                </button>
                                <button
                                    type="button"
                                    class="appearance-card"
                                    class:active=move || theme.get() == Theme::System
                                    aria-pressed=move || (theme.get() == Theme::System).to_string()
                                    on:click=move |_| {
                                        set_theme(theme, Theme::System);
                                        persist_preferences(None, Some(Theme::System));
                                    }
                                >
                                    <Show when=move || theme.get() == Theme::System fallback=|| view! { <></> }>
                                        <span class="appearance-check" aria-hidden="true"><Icon kind="check" /></span>
                                    </Show>
                                    <Icon kind="monitor" />
                                    <span>{move || tr("settings.theme_system")}</span>
                                </button>
                            </div>
                        </article>
                        </div>
        }
    };

    let storage_card = move |card_id: &'static str| {
        view! {
        <article class="settings-card" id=card_id>
                            <div class="settings-card-header">
                                <span class="settings-card-icon"><Icon kind="storage" /></span>
                                <h2>{move || tr("settings.storage")}</h2>
                            </div>
                            <p class="storage-total-line">
                                <strong>
                                    {move || {
                                        let usage = storage_usage.get();
                                        tr_params(
                                            "settings.quota_used",
                                            &[("used", &format_size(usage.used_bytes)), ("total", &format_size(usage.total_bytes))],
                                        )
                                    }}
                                </strong>
                            </p>
                            <div
                                class="storage-meter"
                                role="progressbar"
                                aria-valuemin="0"
                                aria-valuemax=PERCENT_SCALE.to_string()
                                aria-valuenow=move || {
                                    let usage = storage_usage.get();
                                    if usage.total_bytes == 0 {
                                        0
                                    } else {
                                        ((usage.used_bytes as f64 / usage.total_bytes as f64) * PERCENT_SCALE).round() as u32
                                    }
                                }
                            >
                                <div
                                    class="storage-meter-fill"
                                    style=move || {
                                        let usage = storage_usage.get();
                                        let pct = if usage.total_bytes == 0 {
                                            0.0
                                        } else {
                                            (usage.used_bytes as f64 / usage.total_bytes as f64) * PERCENT_SCALE
                                        };
                                        format!("width:{}%", pct.clamp(0.0, PERCENT_SCALE))
                                    }
                                />
                            </div>
                            <p class="hint">
                                {move || {
                                    let usage = storage_usage.get();
                                    let remaining = usage.total_bytes.saturating_sub(usage.used_bytes);
                                    tr_params("settings.quota_remaining", &[("remaining", &format_size(remaining))])
                                }}
                            </p>
                            <div class="quota-editor">
                                <label class="form-field">
                                    <span>{move || tr("settings.quota_cap")}</span>
                                    <input
                                        type="number"
                                        min="0"
                                        step="1"
                                        data-testid="quota-cap-gb"
                                        prop:disabled=move || !quota_editable.get()
                                        prop:value=move || quota_input_gb.get()
                                        on:input=move |ev| quota_input_gb.set(event_target_value(&ev))
                                    />
                                </label>
                                <div class="settings-card-actions">
                                    <button
                                        type="button"
                                        class="btn btn-primary"
                                        data-testid="quota-apply"
                                        prop:disabled=move || !quota_editable.get()
                                        on:click=quota_apply
                                    >
                                        {move || tr("settings.quota_apply")}
                                    </button>
                                    <button
                                        type="button"
                                        class="btn"
                                        data-testid="quota-reset"
                                        prop:disabled=move || !quota_editable.get()
                                        on:click=quota_reset
                                    >
                                        {move || tr("settings.quota_reset_default")}
                                    </button>
                                </div>
                                <Show when=move || !quota_editable.get() fallback=|| view! { <></> }>
                                    <p class="hint">{move || tr("settings.quota_not_editable")}</p>
                                </Show>
                                <Show when=move || quota_input_gb.get().is_empty() && quota_editable.get() fallback=|| view! { <></> }>
                                    <p class="hint">{move || tr("settings.quota_uses_default")}</p>
                                </Show>
                                <Show when=move || quota_saved.get() fallback=|| view! { <></> }>
                                    <p class="success" role="status">{move || tr("settings.saved")}</p>
                                </Show>
                            </div>
                            <dl class="storage-breakdown">
                                <div>
                                    <dt><Icon kind="image" /><span>{move || tr("nav.images")}</span></dt>
                                    <dd>{move || format_size(storage_usage.get().by_category.image)}</dd>
                                </div>
                                <div>
                                    <dt><Icon kind="video" /><span>{move || tr("nav.videos")}</span></dt>
                                    <dd>{move || format_size(storage_usage.get().by_category.video)}</dd>
                                </div>
                                <div>
                                    <dt><Icon kind="audio" /><span>{move || tr("nav.music")}</span></dt>
                                    <dd>{move || format_size(storage_usage.get().by_category.audio)}</dd>
                                </div>
                                <div>
                                    <dt><Icon kind="file" /><span>{move || tr("files.filter_documents")}</span></dt>
                                    <dd>{move || format_size(storage_usage.get().by_category.other)}</dd>
                                </div>
                                <div>
                                    <dt><Icon kind="versions" /><span>{move || tr("files.versions")}</span></dt>
                                    <dd>{move || format_size(storage_usage.get().versions_bytes)}</dd>
                                </div>
                            </dl>
                        </article>
        }
    };

    view! {
        <section class="settings" data-testid="settings-page">
            <div class="page-header-row">
                <div class="page-header-title">
                    <span class="page-title-icon" aria-hidden="true">
                        <Icon kind="gear" />
                    </span>
                    <div>
                        <h1>{move || tr("settings.title")}</h1>
                        <p class="page-subtitle">{move || tr("settings.subtitle")}</p>
                    </div>
                </div>
            </div>

            <nav class="settings-section-nav" aria-label=move || tr("settings.title")>
                <button type="button" class="chip" class:chip-active=move || active_tab.get() == "general" on:click=move |_| active_tab.set("general")>
                    <Icon kind="sliders" />
                    <span>{move || tr("settings.general")}</span>
                </button>
                <button type="button" class="chip" class:chip-active=move || active_tab.get() == "compression" on:click=move |_| active_tab.set("compression")>
                    <Icon kind="image" />
                    <span>{move || tr("settings.compression")}</span>
                </button>
                <button type="button" class="chip" class:chip-active=move || active_tab.get() == "storage" on:click=move |_| active_tab.set("storage")>
                    <Icon kind="storage" />
                    <span>{move || tr("settings.storage")}</span>
                </button>
                <button type="button" class="chip" class:chip-active=move || active_tab.get() == "sync" on:click=move |_| active_tab.set("sync")>
                    <Icon kind="refresh" />
                    <span>{move || tr("settings.sync")}</span>
                </button>
                <button type="button" class="chip" class:chip-active=move || active_tab.get() == "security" on:click=move |_| active_tab.set("security")>
                    <Icon kind="shield" />
                    <span>{move || tr("settings.security")}</span>
                </button>
                <button type="button" class="chip" class:chip-active=move || active_tab.get() == "notifications" on:click=move |_| active_tab.set("notifications")>
                    <Icon kind="bell" />
                    <span>{move || tr("settings.notifications")}</span>
                </button>
                <button type="button" class="chip" class:chip-active=move || active_tab.get() == "advanced" on:click=move |_| active_tab.set("advanced")>
                    <Icon kind="sliders" />
                    <span>{move || tr("settings.advanced")}</span>
                </button>
            </nav>

            <Show when=move || error.get().is_some() fallback=|| view! { <></> }>
                <p class="error" role="alert">
                    {move || error.get().map(|err| err.message()).unwrap_or_default()}
                </p>
            </Show>

            <div class="settings-layout">
                <div class="settings-main-col">
                    // File Compression Card
                    <Show when=show_compression fallback=|| view! { <></> }>
                        {move || view! {
                        <article class="settings-card" id="compression">
                            <div class="settings-card-header">
                                <span class="settings-card-icon"><Icon kind="image" /></span>
                                <div>
                                    <h2>{move || tr("settings.compression")}</h2>
                                    <p class="hint">{move || tr("settings.compression_future_only")}</p>
                                </div>
                            </div>

                            <div class="compression-preset-row">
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
                                <div class="settings-callout">
                                    <Icon kind="info" />
                                    <div>
                                        <strong>{move || tr(&format!("settings.preset_{}", preset.get()))}</strong>
                                        <p>{move || tr(&format!("settings.preset_{}_hint", preset.get()))}</p>
                                    </div>
                                </div>
                            </div>

                            <div class="slider-field">
                                <div class="slider-header">
                                    <label for="jpeg-quality-range">{move || tr("settings.jpeg_quality")}</label>
                                    <span class="slider-value-badge">{move || jpeg_quality.get().to_string()}</span>
                                </div>
                                <input
                                    id="jpeg-quality-range"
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
                                <p class="hint">
                                    {move || tr_params(
                                        "settings.jpeg_quality_maximum",
                                        &[
                                            ("min", &JPEG_QUALITY_MAXIMUM_MIN.to_string()),
                                            ("max", &JPEG_QUALITY_MAXIMUM_MAX.to_string()),
                                        ],
                                    )}
                                </p>
                            </div>

                            <div class="slider-field">
                                <div class="slider-header">
                                    <label for="png-level-range">{move || tr("settings.png_level")}</label>
                                    <span class="slider-value-badge">{move || png_level.get().to_string()}</span>
                                </div>
                                <input
                                    id="png-level-range"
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
                                <p class="hint">
                                    {move || tr_params(
                                        "settings.png_level_maximum",
                                        &[("level", &PNG_LEVEL_MAXIMUM.to_string())],
                                    )}
                                </p>
                            </div>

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
                            <p class="hint">{move || tr("settings.keep_original_hint")}</p>

                            <div class="settings-card-actions">
                                <button type="button" class="btn btn-primary" data-testid="settings-save" on:click=save>
                                    {move || tr("settings.save")}
                                </button>
                                <button type="button" class="btn" on:click=reset_defaults>
                                    {move || tr("settings.reset_default")}
                                </button>
                            </div>
                            <Show when=move || saved.get() fallback=|| view! { <></> }>
                                <p class="success" role="status">{move || tr("settings.saved")}</p>
                            </Show>
                    // Review-fix round item 11: the main column
                    // switches per tab; the side column (Storage
                    // card) stays always visible.
                    <Show when=show_general fallback=|| view! { <></> }>
                        {general_cards()}
                    </Show>

                    <Show when=show_storage fallback=|| view! { <></> }>
                        {storage_card("storage-main")}
                    </Show>

                    <Show when=show_sync fallback=|| view! { <></> }>
                        <article class="settings-card" id="sync">
                            <div class="settings-card-header">
                                <span class="settings-card-icon"><Icon kind="refresh" /></span>
                                <div>
                                    <h2>{move || tr("settings.sync")}</h2>
                                    <p class="hint">{move || tr("settings.backups_hint")}</p>
                                </div>
                            </div>
                            <Show when=move || backup_status.get().is_some() fallback=|| view! { <p class="hint">{move || tr("common.loading")}</p> }>
                                {move || {
                                    let Some(status) = backup_status.get() else {
                                        return ().into_any();
                                    };
                                    let last = status.last_backup_at_ms.map(format_short_date_ms).unwrap_or_else(|| tr("settings.backups_empty"));
                                    let backups_empty = status.backups.is_empty();
                                    view! {
                                        <div>
                                            <p>
                                                {move || tr("settings.backup_last")}
                                                {": "}
                                                {last}
                                            </p>
                                            <Show when=move || !backups_empty fallback=|| view! { <p class="empty">{move || tr("settings.backups_empty")}</p> }>
                                                <ul class="backups-list">
                                                    <For each={ let backups = status.backups.clone(); move || backups.clone() } key=|b| b.name.clone() let:backup>
                                                        <li class="backup-row">
                                                            <span dir="auto">{backup.name.clone()}</span>
                                                            <span class="hint">{format!("{} · {}", format_size(backup.size_bytes), format_short_date_ms(backup.created_at_ms))}</span>
                                                        </li>
                                                    </For>
                                                </ul>
                                            </Show>
                                        </div>
                                    }
                                    .into_any()
                                }}
                            </Show>
                        </article>
                    </Show>

                    <Show when=show_advanced fallback=|| view! { <></> }>
                        <div class="settings-advanced-group">
                            {api_keys_card()}
                            <article class="settings-card" id="classifications">
                                <div class="settings-card-header">
                                    <span class="settings-card-icon"><Icon kind="tag" /></span>
                                    <div>
                                        <h2>{move || tr("settings.classifications")}</h2>
                                        <p class="hint">{move || tr("settings.classifications_hint")}</p>
                                    </div>
                                </div>
                                <ClassificationEditor
                                    title=tr("settings.classification_images")
                                    labels=class_images
                                    new_label=class_new_image
                                />
                                <ClassificationEditor
                                    title=tr("settings.classification_videos")
                                    labels=class_videos
                                    new_label=class_new_video
                                />
                                <div class="settings-card-actions">
                                    <button type="button" class="btn btn-primary" data-testid="classifications-save" on:click=save_classifications>
                                        {move || tr("settings.classification_save")}
                                    </button>
                                </div>
                                <Show when=move || class_saved.get() fallback=|| view! { <></> }>
                                    <p class="success" role="status">{move || tr("settings.classification_saved")}</p>
                                </Show>
                                <Show when=move || class_error.get().is_some() fallback=|| view! { <></> }>
                                    <p class="error" role="alert">{move || class_error.get().map(|e| tr(&e)).unwrap_or_default()}</p>
                                </Show>
                            </article>
                        </div>
                    </Show>

                        </article>
                        }.into_any()}
                    </Show>

                    // Security + API Keys Cards
                    <Show when=show_security fallback=|| view! { <></> }>
                        {move || view! {
                        <div class="settings-security-group">
                        <article class="settings-card" id="security">
                            <div class="settings-card-header">
                                <span class="settings-card-icon"><Icon kind="shield" /></span>
                                <div>
                                    <h2>{move || tr("auth.change_password.title")}</h2>
                                    <p class="hint">{move || tr("auth.password_hint")}</p>
                                </div>
                            </div>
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
                            <div class="settings-card-actions">
                                <button type="button" class="btn btn-primary" data-testid="change-password-submit" on:click=change_password_submit>
                                    {move || tr("auth.change_password.submit")}
                                </button>
                            </div>
                            <Show when=move || password_changed.get() fallback=|| view! { <></> }>
                                <p class="success" role="status">{move || tr("auth.change_password.success")}</p>
                            </Show>
                        </article>

                        </div>
                        }.into_any()}
                    </Show>

                    // Notifications Card (FL-34): per-kind toggles
                    // rendered from the GET response itself — no
                    // hardcoded kind list, so a new server kind
                    // appears here automatically.
                    <Show when=show_notifications fallback=|| view! { <></> }>
                        {move || view! {
                        <article class="settings-card" id="notifications">
                            <div class="settings-card-header">
                                <span class="settings-card-icon"><Icon kind="bell" /></span>
                                <div>
                                    <h2>{move || tr("settings.notifications")}</h2>
                                    <p class="hint">{move || tr("settings.notifications_hint")}</p>
                                </div>
                            </div>
                            <Show
                                when=move || !notif_prefs.get().is_empty()
                                fallback=|| view! {
                                    <p class="hint">{move || tr("common.loading")}</p>
                                }
                            >
                                <ul class="notif-prefs-list">
                                    <For each=move || notif_prefs.get() key=|pref| pref.kind.clone() let:pref>
                                        {move || {
                                            let kind = pref.kind.clone();
                                            let kind_label = notif_kind_label(&kind);
                                            let kind_toggle = kind.clone();
                                            let enabled = pref.enabled;
                                            view! {
                                                <li class="notif-pref-row">
                                                    <span>{kind_label}</span>
                                                    <label class="form-field checkbox-field">
                                                        <input
                                                            type="checkbox"
                                                            prop:checked=move || {
                                                                notif_prefs
                                                                    .get()
                                                                    .iter()
                                                                    .find(|p| p.kind == kind_toggle)
                                                                    .map(|p| p.enabled)
                                                                    .unwrap_or(enabled)
                                                            }
                                                            on:change=move |ev| {
                                                                notif_toggle.run((kind.clone(), event_target_checked(&ev)));
                                                            }
                                                        />
                                                        <span class="visually-hidden">{move || tr("settings.notifications")}</span>
                                                    </label>
                                                </li>
                                            }
                                        }}
                                    </For>
                                </ul>
                            </Show>
                            <Show when=move || notif_saved.get() fallback=|| view! { <></> }>
                                <p class="success" role="status">{move || tr("settings.saved")}</p>
                            </Show>
                        </article>
                        }.into_any()}
                    </Show>
                </div>

                <div class="settings-side-col">
                    // Storage Usage Card (FL-57): real used vs the
                    // real effective cap (`total_bytes` from the usage
                    // endpoint — default 100 GB, or the stored
                    // per-user override). NO Upgrade Plan.
                    {storage_card("storage")}
                </div>
            </div>
        </section>
    }
    .into_any()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tab_param_selects_known_tabs_only() {
        assert_eq!(tab_from_search("?tab=storage"), Some("storage"));
        assert_eq!(tab_from_search("?tab=sync&x=1"), Some("sync"));
        assert_eq!(tab_from_search("?tab=bogus"), None);
        assert_eq!(tab_from_search(""), None);
        assert_eq!(tab_from_search("?tab=advanced"), Some("advanced"));
    }
}
