//! Activity timeline (doc 02 FR-L1, FR-L6).
//!
//! Reverse-chronological, grouped by day, filter chips by event
//! category and actor, cursor pagination on `(created_at, seq)`.
//! Rows render from server-side template keys + parameters (FR-L1 /
//! NFR-I3) via [`crate::api::render_activity_event`], never from raw
//! stored payloads.

use leptos::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::api::{
    ActivityEvent, ApiError, get_activity_event, list_activity, list_file_activity,
    render_activity_event,
};
use crate::constants::ACTIVITY_CATEGORIES;
use crate::format::{format_time_hhmm_ms, format_timestamp_ms};
use crate::i18n::{Locale, tr, use_locale};

/// Activity timeline. `file_id = None` renders the comprehensive log
/// (FR-L6); `Some(id)` renders that file's per-file history (FR-L1).
#[component]
pub fn ActivityTimeline(file_id: Option<String>) -> impl IntoView {
    let locale = use_locale();
    let events: RwSignal<Vec<ActivityEvent>> = RwSignal::new(Vec::new());
    let next_token: RwSignal<Option<String>> = RwSignal::new(None);
    let loading: RwSignal<bool> = RwSignal::new(false);
    let error: RwSignal<Option<ApiError>> = RwSignal::new(None);
    let category: RwSignal<Option<String>> = RwSignal::new(None);
    let actor: RwSignal<String> = RwSignal::new(String::new());
    let from: RwSignal<String> = RwSignal::new(String::new());
    let to: RwSignal<String> = RwSignal::new(String::new());
    let selected: RwSignal<Option<ActivityEvent>> = RwSignal::new(None);
    let file_id_for_load = file_id.clone();

    // `Callback` (Copy, `Send + Sync`) so the `Show` children closures
    // that own the filter / load-more buttons stay `Fn`: each handler
    // owns a `Copy` handle, not the loader itself.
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
                            if actor_value.is_empty() {
                                None
                            } else {
                                Some(&actor_value)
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

    // `Callback` is `Copy`, so these handlers own a handle each and the
    // view's children closure stays `Fn`.
    let apply_filters = move |_| load_page.run((None, true));
    let load_more = move |_| {
        if let Some(token) = next_token.get() {
            load_page.run((Some(token), false));
        }
    };

    view! {
        <section class="activity" aria-label=move || tr("activity.title") data-testid="activity-timeline">
            <Show when=move || file_id.is_none() fallback=|| view! { <></> }>
                <div class="activity-filters">
                    <div class="filter-chips" role="group" aria-label=move || tr("activity.filter_category")>
                        <button
                            type="button"
                            class="chip"
                            class:chip-active=move || category.get().is_none()
                            aria-pressed=move || category.get().is_none().to_string()
                            on:click=move |_| category.set(None)
                        >{move || tr("activity.filter_all")}</button>
                        <For each=move || ACTIVITY_CATEGORIES key=|name| *name let:category_name>
                            <ActivityChip category_name=category_name category=category />
                        </For>
                    </div>
                    <label class="form-field">
                        <span>{move || tr("activity.filter_actor")}</span>
                        <input
                            type="text"
                            data-testid="activity-actor-filter"
                            prop:value=move || actor.get()
                            on:input=move |ev| actor.set(event_target_value(&ev))
                        />
                    </label>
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
                    <button type="button" class="btn" data-testid="activity-apply-filters" on:click=apply_filters>
                        {move || tr("activity.apply_filters")}
                    </button>
                </div>
            </Show>
            <Show
                when=move || !events.get().is_empty()
                fallback=|| view! {
                    <p>{move || tr("activity.empty")}</p>
                }
            >
                <div class="activity-layout">
                    <ActivityGroups events=events locale=locale selected=selected />
                    <Show when=move || selected.get().is_some() fallback=|| view! { <></> }>
                        {move || selected.get().map(|event| view! {
                            <aside class="activity-details" aria-label=move || tr("activity.details")>
                                <div class="activity-details-heading">
                                    <h2>{move || tr("activity.details")}</h2>
                                    <button type="button" class="btn btn-icon" aria-label=move || tr("common.close") on:click=move |_| selected.set(None)>"×"</button>
                                </div>
                                <dl>
                                    <div><dt>{move || tr("activity.detail_action")}</dt><dd>{render_activity_event(&event, locale.get())}</dd></div>
                                    <div><dt>{move || tr("activity.detail_time")}</dt><dd>{format_timestamp_ms(event.occurred_at)}</dd></div>
                                    <Show
                                        when={
                                            // Fresh clone per render: the `when` closure must
                                            // stay `Fn`, so it cannot move the event's
                                            // snapshot out of the details closure.
                                            let snapshot = event.file_name_snapshot.clone();
                                            move || snapshot.is_some()
                                        }
                                        fallback=|| view! { <></> }
                                    >
                                        <div><dt>{move || tr("activity.detail_target")}</dt><dd>{event.file_name_snapshot.clone().unwrap_or_default()}</dd></div>
                                    </Show>
                                </dl>
                            </aside>
                        })}
                    </Show>
                </div>
            </Show>
            <Show when=move || loading.get() fallback=|| view! { <></> }>
                <p>{move || tr("common.loading")}</p>
            </Show>
            <Show when=move || next_token.get().is_some() fallback=|| view! { <></> }>
                <button type="button" class="btn" data-testid="activity-load-more" on:click=load_more>
                    {move || tr("files.load_more")}
                </button>
            </Show>
            <Show when=move || error.get().is_some() fallback=|| view! { <></> }>
                <p class="error" role="alert">
                    {move || error.get().map(|err| err.message()).unwrap_or_default()}
                </p>
            </Show>
        </section>
    }
}

/// One category filter chip.
#[component]
fn ActivityChip(category_name: &'static str, category: RwSignal<Option<String>>) -> impl IntoView {
    let is_active = move || category.get().as_deref() == Some(category_name);
    let set = move |_| {
        category.set(if is_active() {
            None
        } else {
            Some(category_name.to_string())
        });
    };
    view! {
        <button
            type="button"
            class="chip"
            class:chip-active=move || category.get().as_deref() == Some(category_name)
            aria-pressed=move || (category.get().as_deref() == Some(category_name)).to_string()
            data-testid=format!("activity-filter-{category_name}")
            on:click=set
        >{move || tr(&format!("activity.category_{category_name}"))}</button>
    }
}

/// Group consecutive events by their UTC date (doc 02 FR-L1).
/// Pure function so the grouping re-runs whenever the events signal
/// changes (computed inside the `For` closure, not once at setup).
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

/// Day-grouped event rows. Grouping is by the date part of the
/// server-set UTC timestamp (doc 02 FR-L3: server time, never client).
/// Each row shows the time as `hh:mm` and the rendered activity text
/// — which already contains the username and the file name exactly
/// once (see `render_activity_event`) — so no actor or file span is
/// rendered beside it (Abdullah's 2026-12-09 feedback, point 10:
/// the file name used to appear twice, in the text and in its own
/// span; the actor appeared twice the same way). The day is the group
/// header above the rows.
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
                    <h3>{group.0.clone()}</h3>
                    <ul>
                        <For
                            each={
                                let rows = group.1.clone();
                                move || rows.clone()
                            }
                            key=|event| event.seq
                            let:event
                        >
                            <li class="timeline-row" data-testid="activity-event">
                                <button type="button" class="activity-event-button" on:click={
                                    let event = event.clone();
                                    move |_| {
                                        selected.set(Some(event.clone()));
                                        // Refresh the details panel from
                                        // the single-event endpoint
                                        // (`GET /api/v1/activity/{id}`,
                                        // Phase 1 item 1.7). The list
                                        // row stays the fallback when
                                        // the fetch fails, or when the
                                        // user has since selected
                                        // another event.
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
                                    <time datetime=format_timestamp_ms(event.occurred_at)>
                                        {format_time_hhmm_ms(event.occurred_at)}
                                    </time>
                                    <span class="timeline-text">
                                        {render_activity_event(&event, locale.get())}
                                    </span>
                                </button>
                            </li>
                        </For>
                    </ul>
                </section>
            </For>
        </div>
    }
}
