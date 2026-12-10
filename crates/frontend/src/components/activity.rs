//! Activity timeline (`activity.png`, doc 02 FR-L1, FR-L6, redesign §10):
//! - Category filter pills with icons
//! - From/To date + Actor filters + Apply / Clear
//! - Date-grouped timeline with vertical connector, time, icon, localized
//!   text, optional file preview thumbnail
//! - Right-side Activity Details panel with live file metadata & Related
//!   Actions (View file, Open location, View file history).

use leptos::prelude::*;
use leptos_router::hooks::use_navigate;
use wasm_bindgen_futures::spawn_local;

use crate::api::{
    ActivityEvent, ApiError, FileItem, get_activity_event, get_file, list_activity,
    list_activity_categories, list_file_activity, render_activity_event,
};
use crate::components::dialogs::friendly_type_label;
use crate::components::file_name::FileName;
use crate::components::icons::Icon;
use crate::constants::{ACTIVITY_CATEGORIES, THUMBNAIL_REFERENCE_PX};
use crate::dom::focus_element_by_id;
use crate::format::{format_datetime_ms, format_short_date_ms, format_size, format_time_hhmm_ms};
use crate::i18n::{Locale, tr, use_locale};

/// Label for a file category in the activity subline (FL-01):
/// the library names — "Images", "Videos", "Music" — and
/// "Documents" for the `other` bucket (the same definition as the
/// Documents filter: non-folder, non-media).
fn file_category_label(category: &str) -> String {
    match category {
        "image" => tr("nav.images"),
        "video" => tr("nav.videos"),
        "audio" => tr("nav.music"),
        _ => tr("files.filter_documents"),
    }
}

/// Label for an activity category chip: the `activity.category_*`
/// locale key when it exists, else the raw category name (FL-36:
/// the server decides the set; the UI never renders a raw key).
fn activity_category_label(category: &str) -> String {
    let key = format!("activity.category_{category}");
    let label = tr(&key);
    if label == key {
        category.to_string()
    } else {
        label
    }
}

fn category_icon(cat: &str) -> &'static str {
    match cat {
        "admin" => "shield",
        "authentication" => "key",
        "comment" => "comments",
        "file" => "file",
        "organisation" => "folder",
        "sharing" => "share",
        "system" => "gear",
        _ => "activity",
    }
}

fn event_icon(event: &ActivityEvent) -> &'static str {
    let key = event.key.as_deref().unwrap_or(&event.event_type);
    if key.starts_with("auth.") {
        "key"
    } else if key.starts_with("comment.") {
        "comments"
    } else if key.starts_with("folder.") {
        "folder"
    } else if key.starts_with("share.") {
        "share"
    } else if key.starts_with("admin.") {
        "shield"
    } else if key.starts_with("system.") {
        "gear"
    } else {
        "file"
    }
}

fn format_day_header(day: &str) -> String {
    if let Some(ms) = crate::format::date_to_epoch_ms(day) {
        format_short_date_ms(ms)
    } else {
        day.to_string()
    }
}

#[component]
pub fn ActivityTimeline(file_id: Option<String>) -> AnyView {
    let locale = use_locale();
    let navigate = use_navigate();
    let events: RwSignal<Vec<ActivityEvent>> = RwSignal::new(Vec::new());
    let next_token: RwSignal<Option<String>> = RwSignal::new(None);
    let loading: RwSignal<bool> = RwSignal::new(false);
    let error: RwSignal<Option<ApiError>> = RwSignal::new(None);
    let category: RwSignal<Option<String>> = RwSignal::new(None);
    let actor: RwSignal<String> = RwSignal::new(String::new());
    let from: RwSignal<String> = RwSignal::new(String::new());
    let to: RwSignal<String> = RwSignal::new(String::new());
    let selected: RwSignal<Option<ActivityEvent>> = RwSignal::new(None);
    let selected_file: RwSignal<Option<FileItem>> = RwSignal::new(None);
    let history_modal_file: RwSignal<Option<String>> = RwSignal::new(None);
    let file_id_for_load = file_id.clone();
    // FL-36: category chips come from the server; the static list is
    // only the fallback when the endpoint is unreachable (and the row
    // is never empty — a failed or empty response keeps the static
    // list).
    let categories: RwSignal<Vec<String>> = RwSignal::new(
        ACTIVITY_CATEGORIES
            .iter()
            .map(|name| name.to_string())
            .collect(),
    );
    spawn_local(async move {
        if let Ok(server_categories) = list_activity_categories().await
            && !server_categories.is_empty()
        {
            categories.set(server_categories);
        }
    });

    let load_page: Callback<(Option<String>, bool)> =
        Callback::new(move |(token, reset): (Option<String>, bool)| {
            let file_id = file_id_for_load.clone();
            let category_value = category.get();
            let actor_value = actor.get();
            let from_value = from.get();
            let to_value = to.get();
            loading.set(true);
            spawn_local(async move {
                let result = match &file_id {
                    Some(id) => list_file_activity(id, token.as_deref()).await,
                    None => {
                        list_activity(
                            category_value.as_deref(),
                            if actor_value.trim().is_empty() {
                                None
                            } else {
                                Some(actor_value.trim())
                            },
                            if from_value.is_empty() {
                                None
                            } else {
                                Some(&from_value)
                            },
                            if to_value.is_empty() {
                                None
                            } else {
                                Some(&to_value)
                            },
                            token.as_deref(),
                        )
                        .await
                    }
                };
                loading.set(false);
                match result {
                    Ok(list) => {
                        error.set(None);
                        next_token.set(list.next_page_token);
                        if reset {
                            events.set(list.items);
                        } else {
                            events.update(|current| current.extend(list.items));
                        }
                    }
                    Err(err) => error.set(Some(err)),
                }
            });
        });
    load_page.run((None, true));

    let apply_filters = move |_| load_page.run((None, true));
    let clear_filters = move |_| {
        category.set(None);
        actor.set(String::new());
        from.set(String::new());
        to.set(String::new());
        load_page.run((None, true));
    };
    let load_more = move |_| {
        if let Some(token) = next_token.get() {
            load_page.run((Some(token), false));
        }
    };

    // Fetch live file metadata whenever an event with `file_id` is selected.
    Effect::new(move |_| {
        selected_file.set(None);
        if let Some(ev) = selected.get()
            && let Some(fid) = ev.file_id.clone()
        {
            spawn_local(async move {
                if let Ok(file) = get_file(&fid).await
                    && selected.get().and_then(|e| e.file_id).as_deref() == Some(fid.as_str())
                {
                    selected_file.set(Some(file));
                }
            });
        }
    });

    let view_file_action = {
        let navigate = navigate.clone();
        Callback::new(move |file_id: String| {
            let navigate = navigate.clone();
            let loaded = selected_file.get_untracked();
            if let Some(file) = loaded.filter(|f| f.id == file_id) {
                let dest = if file.is_image() {
                    format!("/images?select={}", crate::api::url_encode(&file.id))
                } else if file.is_video() {
                    format!("/videos?select={}", crate::api::url_encode(&file.id))
                } else if file.is_audio() {
                    format!("/music?select={}", crate::api::url_encode(&file.id))
                } else {
                    format!("/files?select={}", crate::api::url_encode(&file.id))
                };
                navigate(&dest, Default::default());
            } else {
                navigate(
                    &format!("/files?select={}", crate::api::url_encode(&file_id)),
                    Default::default(),
                );
            }
        })
    };

    let open_location_action = {
        let navigate = navigate.clone();
        Callback::new(move |file_id: String| {
            let navigate = navigate.clone();
            if let Some(file) = selected_file.get_untracked().filter(|f| f.id == file_id)
                && let Some(folder) = file.folder_id.or(file.parent_id)
            {
                navigate(&format!("/folders/{folder}"), Default::default());
                return;
            }
            navigate("/files", Default::default());
        })
    };

    view! {
        <section class="activity" aria-label=move || tr("activity.title") data-testid="activity-timeline">
            <Show when=move || file_id.is_none() fallback=|| view! { <></> }>
                {move || view! {
                <div class="activity-controls-card">
                    <div class="filter-chips" role="group" aria-label=move || tr("activity.filter_category")>
                        <button
                            type="button"
                            class="chip"
                            class:chip-active=move || category.get().is_none()
                            aria-pressed=move || category.get().is_none().to_string()
                            on:click=move |_| {
                                category.set(None);
                                load_page.run((None, true));
                            }
                        >{move || tr("activity.filter_all")}</button>
                        <For each=move || categories.get() key=|name| name.clone() let:category_name>
                            <ActivityChip
                                category_name=category_name
                                category=category
                                on_change=Callback::new(move |_| load_page.run((None, true)))
                            />
                        </For>
                    </div>
                    <div class="activity-filters">
                        <label class="form-field">
                            <span>{move || tr("activity.filter_from")}</span>
                            <input
                                type="date"
                                data-testid="activity-from-filter"
                                prop:value=move || from.get()
                                on:input=move |ev| from.set(event_target_value(&ev))
                            />
                        </label>
                        <label class="form-field">
                            <span>{move || tr("activity.filter_to")}</span>
                            <input
                                type="date"
                                data-testid="activity-to-filter"
                                prop:value=move || to.get()
                                on:input=move |ev| to.set(event_target_value(&ev))
                            />
                        </label>
                        <label class="form-field">
                            <span>{move || tr("activity.filter_actor")}</span>
                            <input
                                type="text"
                                data-testid="activity-actor-filter"
                                placeholder=move || tr("activity.all_actors")
                                prop:value=move || actor.get()
                                on:input=move |ev| actor.set(event_target_value(&ev))
                            />
                        </label>
                        <div class="activity-filter-buttons">
                            <button type="button" class="btn btn-primary" data-testid="activity-apply-filters" on:click=apply_filters>
                                <Icon kind="filter" />
                                <span>{move || tr("activity.apply_filters")}</span>
                            </button>
                            <Show
                                when=move || category.get().is_some() || !actor.get().is_empty() || !from.get().is_empty() || !to.get().is_empty()
                                fallback=|| view! { <></> }
                            >
                                <button type="button" class="btn" on:click=clear_filters>
                                    {move || tr("activity.clear_filters")}
                                </button>
                            </Show>
                        </div>
                    </div>
                </div>
                }.into_any()}
            </Show>

            <Show
                when=move || !events.get().is_empty()
                fallback=|| view! {
                    <div class="empty-state-card">
                        <Icon kind="activity" />
                        <p>{move || tr("activity.empty")}</p>
                    </div>
                }
            >
                <div class="activity-layout" class:has-details=move || selected.get().is_some()>
                    <ActivityGroups events=events locale=locale selected=selected />
                    <Show when=move || selected.get().is_some() fallback=|| view! { <></> }>
                        {move || selected.get().map(|event| {
                            let fid_view = event.file_id.clone();
                            let fid_loc = event.file_id.clone();
                            let fid_hist = event.file_id.clone();
                            let has_file = event.file_id.is_some();
                            let file_snapshot = event.file_name_snapshot.clone();
                            let path_snapshot = event.file_path_snapshot.clone();
                            let path_for_when = path_snapshot.clone();
                            let actor_name = event.actor_label.clone();
                            let event_for_thumb = event.clone();
                            let details_event_id = event.id.clone();
                            let title_fallback = render_activity_event(&event, locale.get());

                            view! {
                                <aside class="activity-details" aria-label=move || tr("activity.details")>
                                    <div class="activity-details-heading">
                                        // FL-08: back returns focus to the
                                        // originating timeline row.
                                        <button
                                            type="button"
                                            class="btn btn-icon"
                                            data-testid="activity-details-back"
                                            aria-label=move || tr("common.back")
                                            title=move || tr("common.back")
                                            on:click={
                                                let id = details_event_id.clone();
                                                move |_| {
                                                    selected.set(None);
                                                    focus_element_by_id(&format!("activity-event-{id}"));
                                                }
                                            }
                                        >
                                            <Icon kind="chevron-left" />
                                        </button>
                                        <h2>{move || tr("activity.details")}</h2>
                                        <button type="button" class="btn btn-icon" aria-label=move || tr("common.close") on:click={
                                            let id = details_event_id.clone();
                                            move |_| {
                                                selected.set(None);
                                                focus_element_by_id(&format!("activity-event-{id}"));
                                            }
                                        }>
                                            <Icon kind="close" />
                                        </button>
                                    </div>
                                    <div class="activity-details-summary">
                                        <div class="activity-details-thumb">
                                            {move || {
                                                if let Some(file) = selected_file.get()
                                                    && (file.is_image() || file.has_artwork)
                                                {
                                                    view! { <img src=file.grid_thumbnail_url() alt="" /> }.into_any()
                                                } else {
                                                    view! { <Icon kind=event_icon(&event_for_thumb) /> }.into_any()
                                                }
                                            }}
                                        </div>
                                        <div>
                                            <strong dir="auto">
                                                {move || match file_snapshot.clone() {
                                                    // FL-09: stem + muted
                                                    // extension in the title.
                                                    Some(name) => view! { <FileName name=name /> }.into_any(),
                                                    None => view! { <span>{title_fallback.clone()}</span> }.into_any(),
                                                }}
                                            </strong>
                                            <span class="hint">
                                                {actor_name.clone().unwrap_or_default()}
                                                {if actor_name.is_some() { " · " } else { "" }}
                                                {format_datetime_ms(event.occurred_at)}
                                            </span>
                                        </div>
                                    </div>
                                    <dl>
                                        <div>
                                            <dt>{move || tr("activity.detail_action")}</dt>
                                            <dd>{render_activity_event(&event, locale.get())}</dd>
                                        </div>
                                        <Show when=move || selected_file.get().is_some() fallback=|| view! { <></> }>
                                            {move || selected_file.get().map(|file| {
                                                let size = format_size(file.size_bytes);
                                                let type_label = friendly_type_label(&file);
                                                view! {
                                                    <div>
                                                        <dt>{move || tr("inspector.type")}</dt>
                                                        <dd>{type_label}</dd>
                                                    </div>
                                                    <div>
                                                        <dt>{move || tr("files.size")}</dt>
                                                        <dd>{size}</dd>
                                                    </div>
                                                }
                                            })}
                                        </Show>
                                        <Show when=move || path_for_when.is_some() fallback=|| view! { <></> }>
                                            <div>
                                                <dt>{move || tr("inspector.location")}</dt>
                                                <dd dir="auto">{path_snapshot.clone().unwrap_or_default()}</dd>
                                            </div>
                                        </Show>
                                    </dl>
                                    <Show when=move || has_file fallback=|| view! { <></> }>
                                        <div class="related-actions">
                                            <h3>{move || tr("activity.related_actions")}</h3>
                                            <button
                                                type="button"
                                                class="related-action-btn"
                                                on:click={
                                                    let fid = fid_view.clone();
                                                    move |_| if let Some(id) = &fid { view_file_action.run(id.clone()); }
                                                }
                                            >
                                                <Icon kind="maximize" />
                                                <span>{move || tr("activity.view_file")}</span>
                                                <Icon kind="external-link" />
                                            </button>
                                            <button
                                                type="button"
                                                class="related-action-btn"
                                                on:click={
                                                    let fid = fid_loc.clone();
                                                    move |_| if let Some(id) = &fid { open_location_action.run(id.clone()); }
                                                }
                                            >
                                                <Icon kind="folder" />
                                                <span>{move || tr("activity.open_location")}</span>
                                                <Icon kind="external-link" />
                                            </button>
                                            <button
                                                type="button"
                                                class="related-action-btn"
                                                on:click={
                                                    let fid = fid_hist.clone();
                                                    move |_| if let Some(id) = &fid { history_modal_file.set(Some(id.clone())); }
                                                }
                                            >
                                                <Icon kind="clock" />
                                                <span>{move || tr("activity.view_history")}</span>
                                                <Icon kind="external-link" />
                                            </button>
                                        </div>
                                    </Show>
                                </aside>
                            }.into_any()
                        })}
                    </Show>
                </div>
            </Show>
            <Show when=move || loading.get() fallback=|| view! { <></> }>
                <p class="hint">{move || tr("common.loading")}</p>
            </Show>
            <Show when=move || next_token.get().is_some() fallback=|| view! { <></> }>
                <div class="load-more-wrap">
                    <button type="button" class="btn" data-testid="activity-load-more" on:click=load_more>
                        {move || tr("files.load_more")}
                    </button>
                </div>
            </Show>
            <Show when=move || error.get().is_some() fallback=|| view! { <></> }>
                <p class="error" role="alert">
                    {move || error.get().map(|err| err.message()).unwrap_or_default()}
                </p>
            </Show>

            <Show when=move || history_modal_file.get().is_some() fallback=|| view! { <></> }>
                {move || history_modal_file.get().map(|fid| view! {
                    <div class="dialog-overlay" on:click=move |_| history_modal_file.set(None)>
                        <div class="dialog comments-dialog" role="dialog" aria-modal="true" on:click=move |ev| ev.stop_propagation()>
                            <div class="dialog-header-row">
                                <h2>{move || tr("activity.view_history")}</h2>
                                <button type="button" class="btn btn-icon" aria-label=move || tr("common.close") on:click=move |_| history_modal_file.set(None)>
                                    <Icon kind="close" />
                                </button>
                            </div>
                            <ActivityTimeline file_id=Some(fid) />
                        </div>
                    </div>
                }.into_any())}
            </Show>
        </section>
    }
    .into_any()
}

#[component]
fn ActivityChip(
    category_name: String,
    category: RwSignal<Option<String>>,
    #[prop(into)] on_change: Callback<()>,
) -> impl IntoView {
    let name_for_active = category_name.clone();
    let is_active =
        Signal::derive(move || category.get().as_deref() == Some(name_for_active.as_str()));
    let name_for_set = category_name.clone();
    let set = move |_| {
        category.set(if is_active.get() {
            None
        } else {
            Some(name_for_set.clone())
        });
        on_change.run(());
    };
    let label = activity_category_label(&category_name);
    view! {
        <button
            type="button"
            class="chip"
            class:chip-active=move || is_active.get()
            aria-pressed=move || is_active.get().to_string()
            data-testid=format!("activity-filter-{category_name}")
            on:click=set
        >
            <Icon kind=category_icon(&category_name) />
            <span>{label}</span>
        </button>
    }
}

fn group_events(events: &[ActivityEvent]) -> Vec<(String, Vec<ActivityEvent>)> {
    let mut groups: Vec<(String, Vec<ActivityEvent>)> = Vec::new();
    for event in events {
        let day = event.day.clone();
        match groups.last_mut() {
            Some((last_day, items)) if *last_day == day => items.push(event.clone()),
            _ => groups.push((day, vec![event.clone()])),
        }
    }
    groups
}

#[component]
fn ActivityGroups(
    events: RwSignal<Vec<ActivityEvent>>,
    locale: RwSignal<Locale>,
    selected: RwSignal<Option<ActivityEvent>>,
) -> impl IntoView {
    view! {
        <div class="timeline" data-testid="activity-list">
            <For each=move || group_events(&events.get()) key=|group| group.0.clone() let:group>
                <section class="timeline-day">
                    <h3>{format_day_header(&group.0)}</h3>
                    <ul class="timeline-track">
                        <For
                            each={
                                let rows = group.1.clone();
                                move || rows.clone()
                            }
                            key=|event| event.seq
                            let:event
                        >
                            {
                                let ev_id = event.id.clone();
                                let ev_icon = event_icon(&event);
                                let ev_click = event.clone();
                                // FL-01: subline "{size} · {Category}"
                                // only when both fields are present.
                                let subline = match (event.file_size_bytes, event.file_category.clone()) {
                                    (Some(size), Some(category)) => {
                                        Some(format!("{} · {}", format_size(size), file_category_label(&category)))
                                    }
                                    _ => None,
                                };
                                // QB-1: image events show a thumbnail
                                // at the right of the row (built from
                                // the event's file_id — no fetch).
                                // Video/audio thumbs are omitted: the
                                // event carries no artwork signal, and
                                // a missing thumbnail would 404.
                                let row_thumb = if event.file_category.as_deref() == Some("image")
                                    && let Some(file_id) = event.file_id.clone()
                                {
                                    Some(FileItem::thumbnail_url_for(&file_id, THUMBNAIL_REFERENCE_PX))
                                } else {
                                    None
                                };
                                let row_dom_id = format!("activity-event-{}", event.id);
                                view! {
                                    <li
                                        id=row_dom_id
                                        class="timeline-row"
                                        class:selected=move || selected.get().as_ref().map(|s| s.id.as_str()) == Some(ev_id.as_str())
                                        data-testid="activity-event"
                                    >
                                        <button type="button" class="activity-event-button" on:click={
                                            let event = ev_click.clone();
                                            move |_| {
                                                selected.set(Some(event.clone()));
                                                let event_id = event.id.clone();
                                                spawn_local(async move {
                                                    if let Ok(fresh) = get_activity_event(&event_id).await
                                                        && selected
                                                            .get()
                                                            .is_some_and(|current| current.id == event_id)
                                                    {
                                                        selected.set(Some(fresh));
                                                    }
                                                });
                                            }
                                        }>
                                            <span class="timeline-dot" aria-hidden="true"></span>
                                            <time datetime=format_datetime_ms(event.occurred_at)>
                                                {format_time_hhmm_ms(event.occurred_at)}
                                            </time>
                                            <span class="timeline-type-icon" aria-hidden="true">
                                                <Icon kind=ev_icon />
                                            </span>
                                            <span class="timeline-text" dir="auto">
                                                {render_activity_event(&event, locale.get())}
                                                {subline.map(|line| view! {
                                                    <span class="timeline-sub">{line}</span>
                                                })}
                                            </span>
                                            {row_thumb.map(|thumb| view! {
                                                <span class="timeline-thumb" aria-hidden="true">
                                                    <img src=thumb alt="" loading="lazy" />
                                                </span>
                                            })}
                                        </button>
                                    </li>
                                }
                            }
                        </For>
                    </ul>
                </section>
            </For>
        </div>
    }
}
