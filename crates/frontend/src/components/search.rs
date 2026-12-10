//! Reusable search box: debounced BM25 search over name + content
//! (doc 02 FR-Q1–Q4), embedded in the global application header.
//!
//! Automatically scopes queries when inside a folder or a media library
//! view (Images, Videos, Music), supports `Ctrl+K` / `Cmd+K` focus
//! shortcut, Escape to dismiss results, and navigates directly to the
//! selected file's location or media view.

use leptos::prelude::*;
use leptos_router::hooks::{use_location, use_navigate};
use wasm_bindgen_futures::spawn_local;

use crate::api::{ApiError, SearchResult, search_scoped, sleep_ms};
use crate::components::icons::Icon;
use crate::constants::{SEARCH_DEBOUNCE_MS, SEARCH_MIN_CHARS};
use crate::i18n::{tr, tr_params};

/// Active folder context published by `FileBrowser` so the global
/// header search box can scope to the current folder and show
/// `"Search in this folder..."`.
#[derive(Clone, Copy)]
pub struct CurrentFolderContext(pub RwSignal<Option<(String, String)>>);

pub fn provide_current_folder() -> CurrentFolderContext {
    let ctx = CurrentFolderContext(RwSignal::new(None));
    provide_context(ctx);
    ctx
}

pub fn use_current_folder() -> Option<CurrentFolderContext> {
    use_context::<CurrentFolderContext>()
}

/// A query is searchable when it contains at least one alphanumeric
/// character. Punctuation-only input has no FTS terms and the server
/// rejects it with `search.empty_query`.
fn has_searchable_text(query: &str) -> bool {
    query.chars().any(|ch| ch.is_alphanumeric())
}

fn result_icon(category: &str) -> &'static str {
    match category {
        "image" => "image",
        "audio" => "audio",
        "video" => "video",
        _ => "file",
    }
}

/// Search input + dropdown results in the global header.
#[component]
pub fn SearchBox() -> impl IntoView {
    let location = use_location();
    let navigate = use_navigate();
    let folder_ctx = use_current_folder();

    let query: RwSignal<String> = RwSignal::new(String::new());
    let results: RwSignal<Vec<SearchResult>> = RwSignal::new(Vec::new());
    let next_token: RwSignal<Option<String>> = RwSignal::new(None);
    let searching: RwSignal<bool> = RwSignal::new(false);
    let searched: RwSignal<bool> = RwSignal::new(false);
    let open: RwSignal<bool> = RwSignal::new(false);
    let error: RwSignal<Option<ApiError>> = RwSignal::new(None);
    let generation: RwSignal<u64> = RwSignal::new(0);
    let input_ref: NodeRef<leptos::html::Input> = NodeRef::new();

    // Register global Ctrl+K / Cmd+K shortcut to focus search.
    #[cfg(target_arch = "wasm32")]
    {
        use wasm_bindgen::JsCast;
        use wasm_bindgen::closure::Closure;

        if let Some(window) = web_sys::window() {
            let listener = Closure::<dyn FnMut(web_sys::KeyboardEvent)>::new(
                move |ev: web_sys::KeyboardEvent| {
                    if (ev.ctrl_key() || ev.meta_key()) && ev.key().eq_ignore_ascii_case("k") {
                        ev.prevent_default();
                        if let Some(input) = input_ref.get() {
                            let _ = input.focus();
                            input.select();
                            open.set(true);
                        }
                    }
                },
            );
            let _ = window.add_event_listener_with_callback(
                "keydown",
                listener.as_ref().unchecked_ref(),
            );
            listener.forget();
        }
    }

    let current_scope = move || -> (Option<&'static str>, Option<String>, Option<&'static str>) {
        let path = location.pathname.get();
        if path.starts_with("/images") {
            (None, None, Some("image"))
        } else if path.starts_with("/music") {
            (None, None, Some("audio"))
        } else if path.starts_with("/videos") {
            (None, None, Some("video"))
        } else if path.starts_with("/folders/") {
            if let Some(ctx) = folder_ctx
                && let Some((id, _)) = ctx.0.get()
            {
                return (Some("folder"), Some(id), None);
            }
            (None, None, None)
        } else if (path == "/files" || path == "/")
            && let Some(ctx) = folder_ctx
            && let Some((id, _)) = ctx.0.get()
        {
            (Some("folder"), Some(id), None)
        } else {
            (None, None, None)
        }
    };

    let placeholder_key = move || {
        let path = location.pathname.get();
        if path.starts_with("/images") {
            "search.placeholder_images"
        } else if path.starts_with("/music") {
            "search.placeholder_music"
        } else if path.starts_with("/videos") {
            "search.placeholder_videos"
        } else if path.starts_with("/activity") {
            "search.placeholder_activity"
        } else if path.starts_with("/settings") {
            "search.placeholder_settings"
        } else if folder_ctx.and_then(|ctx| ctx.0.get()).is_some()
            && (path.starts_with("/folders/") || path == "/files" || path == "/")
        {
            "search.placeholder_folder"
        } else {
            "search.placeholder"
        }
    };

    let run_search: Callback<(String, Option<String>, bool)> = Callback::new(
        move |(query_text, token, reset): (String, Option<String>, bool)| {
            let (scope, parent_id, kind) = current_scope();
            searching.set(true);
            open.set(true);
            spawn_local(async move {
                match search_scoped(
                    &query_text,
                    scope,
                    parent_id.as_deref(),
                    kind,
                    token.as_deref(),
                )
                .await
                {
                    Ok(list) => {
                        error.set(None);
                        next_token.set(list.next_page_token);
                        if reset {
                            results.set(list.items);
                        } else {
                            results.update(|current| current.extend(list.items));
                        }
                        searched.set(true);
                    }
                    Err(err) => error.set(Some(err)),
                }
                searching.set(false);
            });
        },
    );

    let on_input = move |ev: leptos::ev::Event| {
        let value = event_target_value(&ev);
        query.set(value.clone());
        let my_generation = generation.get() + 1;
        generation.set(my_generation);
        if value.trim().is_empty() {
            results.set(Vec::new());
            next_token.set(None);
            searched.set(false);
            open.set(false);
            error.set(None);
            return;
        }
        spawn_local(async move {
            sleep_ms(SEARCH_DEBOUNCE_MS).await;
            if generation.get_untracked() != my_generation {
                return;
            }
            if value.trim().is_empty() || value.chars().count() < SEARCH_MIN_CHARS {
                return;
            }
            if !has_searchable_text(&value) {
                results.set(Vec::new());
                next_token.set(None);
                searched.set(true);
                open.set(true);
                error.set(None);
                return;
            }
            run_search.run((value.clone(), None, true));
        });
    };

    let clear_search = move |_| {
        query.set(String::new());
        results.set(Vec::new());
        next_token.set(None);
        searched.set(false);
        open.set(false);
        error.set(None);
        generation.update(|g| *g += 1);
    };

    let load_more = move |_| {
        if let Some(token) = next_token.get() {
            run_search.run((query.get(), Some(token), false));
        }
    };

    let navigate_result = Callback::new(move |hit: SearchResult| {
        open.set(false);
        let dest = match hit.category.as_deref() {
            Some("image") => format!("/images?select={}", crate::api::url_encode(&hit.id)),
            Some("video") => format!("/videos?select={}", crate::api::url_encode(&hit.id)),
            Some("audio") => format!("/music?select={}", crate::api::url_encode(&hit.id)),
            _ if !hit.folder_id.is_empty() => format!("/folders/{}", hit.folder_id),
            _ => "/files".to_string(),
        };
        navigate(&dest, Default::default());
    });

    view! {
        <section
            class="search-box"
            aria-label=move || tr("search.title")
            data-testid="search-box"
            on:keydown=move |ev: leptos::ev::KeyboardEvent| {
                if ev.key() == "Escape" {
                    open.set(false);
                }
            }
        >
            <label class="form-field search-field">
                <span>{move || tr(placeholder_key())}</span>
                <span class="search-leading-icon" aria-hidden="true">
                    <Icon kind="search" />
                </span>
                <input
                    node_ref=input_ref
                    type="search"
                    data-testid="search-input"
                    placeholder=move || tr(placeholder_key())
                    prop:value=move || query.get()
                    on:focus=move |_| {
                        if searched.get() || !results.get().is_empty() {
                            open.set(true);
                        }
                    }
                    on:input=on_input
                />
                <Show when=move || !query.get().is_empty() fallback=|| view! {
                    <kbd class="search-shortcut" aria-hidden="true">"Ctrl K"</kbd>
                }>
                    <button
                        type="button"
                        class="search-clear"
                        aria-label=move || tr("common.close")
                        on:click=clear_search
                    >
                        <Icon kind="close" />
                    </button>
                </Show>
            </label>

            <Show
                when=move || open.get() && (searching.get() || error.get().is_some() || searched.get() || !results.get().is_empty())
                fallback=|| view! { <></> }
            >
                <div class="search-results" role="region" aria-label=move || tr("search.title")>
                    <Show when=move || searching.get() fallback=|| view! { <></> }>
                        <p class="search-status">{move || tr("search.searching")}</p>
                    </Show>
                    <Show when=move || error.get().is_some() fallback=|| view! { <></> }>
                        <p class="error search-status" role="alert">
                            {move || error.get().map(|err| err.message()).unwrap_or_default()}
                        </p>
                    </Show>
                    <Show
                        when=move || searched.get() && !searching.get() && results.get().is_empty()
                        fallback=|| view! { <></> }
                    >
                        <p class="search-status">{move || tr("search.no_results")}</p>
                    </Show>
                    <Show when=move || !results.get().is_empty() fallback=|| view! { <></> }>
                        <div class="search-results-header">
                            <span>
                                {move || tr_params(
                                    "search.results",
                                    &[("count", &results.get().len().to_string())],
                                )}
                            </span>
                            <button type="button" class="btn-link" on:click=move |_| open.set(false)>
                                {move || tr("common.close")}
                            </button>
                        </div>
                        <ul class="search-results-list">
                            <For each=move || results.get() key=|result| result.id.clone() let:result>
                                {move || {
                                    let snippet_for_when = result
                                        .excerpt
                                        .clone()
                                        .or(result.name_highlight.clone());
                                    let snippet_for_html = snippet_for_when.clone();
                                    let hit_for_click = result.clone();
                                    let icon_kind = result_icon(result.category.as_deref().unwrap_or("other"));
                                    let name = result.name.clone();
                                    view! {
                                        <li class="search-result" data-testid="search-result">
                                            <button
                                                type="button"
                                                class="search-result-btn"
                                                on:click=move |_| navigate_result.run(hit_for_click.clone())
                                            >
                                                <span class="search-result-icon" aria-hidden="true">
                                                    <Icon kind=icon_kind />
                                                </span>
                                                <span class="search-result-body">
                                                    <span class="search-result-top">
                                                        <strong dir="auto">{name}</strong>
                                                    </span>
                                                    <Show when=move || snippet_for_when.is_some() fallback=|| view! { <></> }>
                                                        <span
                                                            class="snippet"
                                                            inner_html=snippet_for_html.clone()
                                                        />
                                                    </Show>
                                                </span>
                                            </button>
                                        </li>
                                    }
                                }}
                            </For>
                        </ul>
                        <Show when=move || next_token.get().is_some() fallback=|| view! { <></> }>
                            <button type="button" class="btn" data-testid="load-more" on:click=load_more>
                                {move || tr("files.load_more")}
                            </button>
                        </Show>
                    </Show>
                </div>
            </Show>
        </section>
    }
}
