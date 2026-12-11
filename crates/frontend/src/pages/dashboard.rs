//! Dashboard page (review-fix round item 10).
//!
//! Reached from the account menu's Dashboard row (`/dashboard`).
//! Statistics and charts come from `GET /api/v1/dashboard/stats`
//! only — real data, no invented numbers: storage by category,
//! 7-day activity, counts, recent uploads. The profile section
//! edits the name (`PATCH /api/v1/me`), uploads/removes the
//! profile picture (`PUT/DELETE /api/v1/account/avatar`) and
//! changes the password (`POST /api/v1/auth/change-password`).

use leptos::prelude::*;
use leptos_router::hooks::use_navigate;
use wasm_bindgen_futures::spawn_local;

use crate::api::{
    DashboardStats, change_password, delete_avatar, get_dashboard_stats, get_me, update_profile,
    upload_avatar, use_session,
};
use crate::components::icons::Icon;
use crate::components::nav::UserAvatar;
use crate::components::search::item_destination;
use crate::constants::{AVATAR_MAX_BYTES, PASSWORD_MIN_CHARS, PERCENT_SCALE};
use crate::format::{format_datetime_ms, format_size};
use crate::i18n::tr;

/// Byte-count accessor for one storage-by-category segment.
type StorageSegmentFn = fn(&crate::api::DashboardByCategory) -> i64;

/// A storage-by-category segment (pure): label key + byte count.
const STORAGE_SEGMENTS: [(&str, StorageSegmentFn); 5] = [
    ("dashboard.storage_images", |c| c.images),
    ("dashboard.storage_videos", |c| c.videos),
    ("dashboard.storage_music", |c| c.music),
    ("dashboard.storage_documents", |c| c.documents),
    ("dashboard.storage_other", |c| c.other),
];

/// Bar height in percent for a 7-day activity value (pure).
pub fn activity_bar_percent(value: i64, max_value: i64) -> f64 {
    if max_value <= 0 {
        0.0
    } else {
        (value as f64 / max_value as f64 * PERCENT_SCALE).clamp(0.0, PERCENT_SCALE)
    }
}

/// Dashboard page: statistics + profile.
#[component]
pub fn DashboardPage() -> impl IntoView {
    let session = use_session();
    let navigate = use_navigate();
    let navigate_to = Callback::new(move |dest: String| {
        navigate(&dest, Default::default());
    });
    let stats: RwSignal<Option<DashboardStats>> = RwSignal::new(None);
    let stats_error: RwSignal<Option<String>> = RwSignal::new(None);

    let display_name: RwSignal<String> = RwSignal::new(String::new());
    let name_saved: RwSignal<bool> = RwSignal::new(false);
    let name_error: RwSignal<Option<String>> = RwSignal::new(None);
    let avatar_error: RwSignal<Option<String>> = RwSignal::new(None);
    let avatar_input: NodeRef<leptos::html::Input> = NodeRef::new();
    let current_password: RwSignal<String> = RwSignal::new(String::new());
    let new_password: RwSignal<String> = RwSignal::new(String::new());
    let confirm_password: RwSignal<String> = RwSignal::new(String::new());
    let password_error: RwSignal<Option<String>> = RwSignal::new(None);
    let password_done: RwSignal<bool> = RwSignal::new(false);

    Effect::new(move |_| {
        if let Some(profile) = session.get() {
            display_name.set(profile.display_name.clone().unwrap_or_default());
        }
    });

    Effect::new(move |_| {
        spawn_local(async move {
            match get_dashboard_stats().await {
                Ok(loaded) => stats.set(Some(loaded)),
                Err(err) => stats_error.set(Some(err.locale_key())),
            }
        });
    });

    let save_name = move |_| {
        let name = display_name.get();
        let trimmed = name.trim().to_string();
        name_error.set(None);
        name_saved.set(false);
        spawn_local(async move {
            match update_profile(Some(trimmed.as_str())).await {
                Ok(profile) => {
                    session.set(Some(profile));
                    name_saved.set(true);
                }
                Err(err) => name_error.set(Some(err.locale_key())),
            }
        });
    };

    let on_avatar_change = move |_| {
        let Some(input) = avatar_input.get() else {
            return;
        };
        let Some(files) = input.files() else {
            return;
        };
        let Some(file) = files.get(0) else {
            return;
        };
        avatar_error.set(None);
        if file.size() as u64 > AVATAR_MAX_BYTES {
            avatar_error.set(Some(tr("dashboard.avatar_too_large")));
            return;
        }
        spawn_local(async move {
            match upload_avatar(&file).await {
                Ok(_) => match get_me().await {
                    Ok(profile) => session.set(Some(profile)),
                    Err(err) => avatar_error.set(Some(err.locale_key())),
                },
                Err(err) => avatar_error.set(Some(err.locale_key())),
            }
        });
    };

    let remove_avatar = move |_| {
        avatar_error.set(None);
        spawn_local(async move {
            match delete_avatar().await {
                Ok(_) => match get_me().await {
                    Ok(profile) => session.set(Some(profile)),
                    Err(err) => avatar_error.set(Some(err.locale_key())),
                },
                Err(err) => avatar_error.set(Some(err.locale_key())),
            }
        });
    };

    let change_password_submit = move |_| {
        password_error.set(None);
        password_done.set(false);
        let current = current_password.get();
        let new = new_password.get();
        if new.len() < PASSWORD_MIN_CHARS {
            password_error.set(Some(tr("settings.password_too_short")));
            return;
        }
        if new != confirm_password.get() {
            password_error.set(Some(tr("settings.password_mismatch")));
            return;
        }
        spawn_local(async move {
            match change_password(&current, &new).await {
                Ok(()) => {
                    current_password.set(String::new());
                    new_password.set(String::new());
                    confirm_password.set(String::new());
                    password_done.set(true);
                }
                Err(err) => password_error.set(Some(err.locale_key())),
            }
        });
    };

    view! {
        <div class="page dashboard-page">
            <header class="page-header">
                <h1>{move || tr("dashboard.title")}</h1>
                <p class="page-subtitle">{move || tr("dashboard.subtitle")}</p>
            </header>
            <Show when=move || stats_error.get().is_some() fallback=|| view! { <></> }>
                <p class="error" role="alert">{move || stats_error.get().map(|e| tr(&e)).unwrap_or_default()}</p>
            </Show>
            <Show when=move || stats.get().is_some() fallback=|| view! { <p class="empty">{move || tr("common.loading")}</p> }>
                {move || {
                    let Some(data) = stats.get() else {
                        return ().into_any();
                    };
                    let total = data.storage.total_bytes.max(1);
                    let used_pct = data.storage.used_bytes as f64 / total as f64 * PERCENT_SCALE;
                    let used_label = format!(
                        "{} / {} ({:.0}%)",
                        format_size(data.storage.used_bytes as u64),
                        format_size(data.storage.total_bytes as u64),
                        used_pct
                    );
                    let storage_label = format!(
                        "{} / {}",
                        format_size(data.storage.used_bytes as u64),
                        format_size(data.storage.total_bytes as u64)
                    );
                    let max_activity = data
                        .activity_7d
                        .iter()
                        .map(|day| day.uploads + day.downloads)
                        .max()
                        .unwrap_or(0);
                    let counts = data.counts.clone();
                    let segments: Vec<(&str, i64)> = STORAGE_SEGMENTS
                        .iter()
                        .map(|(key, getter)| (*key, getter(&data.storage.by_category)))
                        .collect();
                    // One clone per closure that consumes the list:
                    // `move` closures capture by value.
                    let bar_segments = segments.clone();
                    let legend_segments = segments;
                    let activity = data.activity_7d.clone();
                    let activity_for_show = activity.clone();
                    let recent = data.recent_uploads.clone();
                    let recent_for_show = recent.clone();
                    view! {
                        <section class="dashboard-stats" aria-label=move || tr("dashboard.title")>
                            <div class="dashboard-counts">
                                <div class="dashboard-count">
                                    <strong>{counts.files}</strong>
                                    <span>{move || tr("dashboard.count_files")}</span>
                                </div>
                                <div class="dashboard-count">
                                    <strong>{counts.folders}</strong>
                                    <span>{move || tr("dashboard.count_folders")}</span>
                                </div>
                                <div class="dashboard-count">
                                    <strong>{counts.images}</strong>
                                    <span>{move || tr("dashboard.count_images")}</span>
                                </div>
                                <div class="dashboard-count">
                                    <strong>{counts.videos}</strong>
                                    <span>{move || tr("dashboard.count_videos")}</span>
                                </div>
                                <div class="dashboard-count">
                                    <strong>{counts.music}</strong>
                                    <span>{move || tr("dashboard.count_music")}</span>
                                </div>
                                <div class="dashboard-count">
                                    <strong>{counts.documents}</strong>
                                    <span>{move || tr("dashboard.count_documents")}</span>
                                </div>
                            </div>
                            <div class="dashboard-card">
                                <h2>{move || tr("dashboard.storage_by_category")}</h2>
                                <div class="dashboard-storage-bar" role="img" aria-label=storage_label>
                                    <For each={ let bar_segments = bar_segments.clone(); move || bar_segments.clone() } key=|(key, _)| *key let:item>
                                        {move || {
                                            let (key, bytes) = item;
                                            let pct = bytes as f64 / total as f64 * PERCENT_SCALE;
                                            view! {
                                                <span
                                                    class=format!("dashboard-storage-segment dashboard-storage-{key}")
                                                    style:width=format!("{pct}%")
                                                    title=format!("{}: {}", tr(key), format_size(bytes.max(0) as u64))
                                                ></span>
                                            }
                                        }}
                                    </For>
                                </div>
                                <p class="dashboard-storage-total">{used_label}</p>
                                <ul class="dashboard-storage-legend">
                                    <For each={ let legend_segments = legend_segments.clone(); move || legend_segments.clone() } key=|(key, _)| *key let:item>
                                        {move || {
                                            let (key, bytes) = item;
                                            view! {
                                                <li>
                                                    <span class=format!("dashboard-legend-swatch dashboard-storage-{key}") aria-hidden="true"></span>
                                                    <span>{move || tr(key)}</span>
                                                    <span>{move || format_size(bytes.max(0) as u64)}</span>
                                                </li>
                                            }
                                        }}
                                    </For>
                                </ul>
                            </div>
                            <div class="dashboard-card">
                                <h2>{move || tr("dashboard.activity_7d")}</h2>
                                <Show when=move || !activity_for_show.is_empty() fallback=|| view! { <p class="empty">{move || tr("dashboard.no_activity")}</p> }>
                                    <div class="dashboard-activity-chart">
                                        <For each={ let activity = activity.clone(); move || activity.clone() } key=|day| day.day.clone() let:day>
                                            <div class="dashboard-activity-day">
                                                <div class="dashboard-activity-bars">
                                                    <span
                                                        class="dashboard-activity-bar dashboard-activity-uploads"
                                                        style:height=format!("{}%", activity_bar_percent(day.uploads, max_activity))
                                                        title=format!("{}: {}", tr("dashboard.activity_uploads"), day.uploads)
                                                    ></span>
                                                    <span
                                                        class="dashboard-activity-bar dashboard-activity-downloads"
                                                        style:height=format!("{}%", activity_bar_percent(day.downloads, max_activity))
                                                        title=format!("{}: {}", tr("dashboard.activity_downloads"), day.downloads)
                                                    ></span>
                                                </div>
                                                <span class="dashboard-activity-label">{day.day.clone()}</span>
                                            </div>
                                        </For>
                                    </div>
                                </Show>
                            </div>
                            <div class="dashboard-card">
                                <h2>{move || tr("dashboard.recent_uploads")}</h2>
                                <Show when=move || !recent_for_show.is_empty() fallback=|| view! { <p class="empty">{move || tr("dashboard.no_recent_uploads")}</p> }>
                                    <ul class="dashboard-recent-list">
                                        <For each={ let recent = recent.clone(); move || recent.clone() } key=|file| file.id.clone() let:file>
                                            {move || {
                                                let item = file.clone();
                                                let destination = item_destination(
                                                    item.kind.as_str(),
                                                    item.category.as_deref(),
                                                    item.id.as_str(),
                                                    item.folder_id.as_deref().unwrap_or(""),
                                                );
                                                view! {
                                                    <li>
                                                        <button
                                                            type="button"
                                                            class="dashboard-recent-item"
                                                            on:click=move |_| {
                                                                navigate_to.run(destination.clone());
                                                            }
                                                        >
                                                            <span class="dashboard-recent-name">{item.name.clone()}</span>
                                                            <span class="dashboard-recent-meta">
                                                                {format_size(item.size_bytes)}
                                                                " · "
                                                                {format_datetime_ms(item.updated_at)}
                                                            </span>
                                                        </button>
                                                    </li>
                                                }
                                            }}
                                        </For>
                                    </ul>
                                </Show>
                            </div>
                        </section>
                    }
                    .into_any()
                }}
            </Show>
            <section class="dashboard-card dashboard-profile" aria-label=move || tr("dashboard.profile")>
                <h2>{move || tr("dashboard.profile")}</h2>
                <div class="dashboard-avatar-row">
                    {move || {
                        let profile = session.get();
                        view! {
                            <UserAvatar
                                avatar_url=profile.as_ref().and_then(|p| p.avatar_url.clone())
                                display_name=profile.as_ref().and_then(|p| p.display_name.clone())
                                email=profile.as_ref().map(|p| p.email.clone()).unwrap_or_default()
                                size="large"
                            />
                        }
                    }}
                    <div class="dashboard-avatar-actions">
                        <input
                            type="file"
                            accept="image/*"
                            class="visually-hidden"
                            node_ref=avatar_input
                            aria-label=move || tr("dashboard.avatar_upload")
                            on:change=on_avatar_change
                        />
                        <button
                            type="button"
                            class="btn btn-secondary"
                            on:click=move |_| {
                                if let Some(input) = avatar_input.get() {
                                    input.click();
                                }
                            }
                        >
                            <Icon kind="upload" />
                            {move || tr("dashboard.avatar_upload")}
                        </button>
                        <Show when=move || session.get().and_then(|p| p.avatar_url).is_some() fallback=|| view! { <></> }>
                            <button type="button" class="btn btn-link" on:click=remove_avatar>
                                {move || tr("dashboard.avatar_remove")}
                            </button>
                        </Show>
                    </div>
                </div>
                <Show when=move || avatar_error.get().is_some() fallback=|| view! { <></> }>
                    <p class="error" role="alert">{move || avatar_error.get().map(|e| tr(&e)).unwrap_or_default()}</p>
                </Show>
                <label class="field">
                    <span>{move || tr("dashboard.display_name")}</span>
                    <input
                        type="text"
                        data-testid="dashboard-display-name"
                        prop:value=move || display_name.get()
                        on:input=move |ev| display_name.set(event_target_value(&ev))
                    />
                </label>
                <div class="dashboard-profile-actions">
                    <button type="button" class="btn btn-primary" data-testid="dashboard-save-name" on:click=save_name>
                        {move || tr("dashboard.save_name")}
                    </button>
                    <Show when=move || name_saved.get() fallback=|| view! { <></> }>
                        <span class="hint" role="status">{move || tr("dashboard.name_saved")}</span>
                    </Show>
                    <Show when=move || name_error.get().is_some() fallback=|| view! { <></> }>
                        <span class="error" role="alert">{move || name_error.get().map(|e| tr(&e)).unwrap_or_default()}</span>
                    </Show>
                </div>
                <h3>{move || tr("settings.password_title")}</h3>
                <label class="field">
                    <span>{move || tr("settings.current_password")}</span>
                    <input
                        type="password"
                        data-testid="dashboard-current-password"
                        prop:value=move || current_password.get()
                        on:input=move |ev| current_password.set(event_target_value(&ev))
                    />
                </label>
                <label class="field">
                    <span>{move || tr("settings.new_password")}</span>
                    <input
                        type="password"
                        data-testid="dashboard-new-password"
                        prop:value=move || new_password.get()
                        on:input=move |ev| new_password.set(event_target_value(&ev))
                    />
                </label>
                <label class="field">
                    <span>{move || tr("settings.confirm_password")}</span>
                    <input
                        type="password"
                        data-testid="dashboard-confirm-password"
                        prop:value=move || confirm_password.get()
                        on:input=move |ev| confirm_password.set(event_target_value(&ev))
                    />
                </label>
                <div class="dashboard-profile-actions">
                    <button type="button" class="btn btn-secondary" data-testid="dashboard-change-password" on:click=change_password_submit>
                        {move || tr("settings.change_password")}
                    </button>
                    <Show when=move || password_done.get() fallback=|| view! { <></> }>
                        <span class="hint" role="status">{move || tr("settings.password_changed")}</span>
                    </Show>
                    <Show when=move || password_error.get().is_some() fallback=|| view! { <></> }>
                        <span class="error" role="alert">{move || password_error.get().map(|e| tr(&e)).unwrap_or_default()}</span>
                    </Show>
                </div>
            </section>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activity_bar_percent_scales_and_clamps() {
        assert_eq!(activity_bar_percent(0, 0), 0.0);
        assert_eq!(activity_bar_percent(5, 10), 50.0);
        assert_eq!(activity_bar_percent(10, 10), 100.0);
        assert_eq!(activity_bar_percent(20, 10), 100.0);
    }

    #[test]
    fn storage_segments_cover_all_categories() {
        assert_eq!(STORAGE_SEGMENTS.len(), 5);
        assert_eq!(STORAGE_SEGMENTS[0].0, "dashboard.storage_images");
        assert_eq!(STORAGE_SEGMENTS[4].0, "dashboard.storage_other");
    }
}
