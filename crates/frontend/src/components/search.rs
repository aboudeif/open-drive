//! Reusable search box: debounced BM25 search over name + content
//! (doc 02 FR-Q1–Q4), embedded on every files page (Files, Images,
//! Music, Videos — the Files page is also the home page) instead of a
//! standalone search page (Abdullah's 2026-12-09 feedback, points 5–6).
//!
//! Queries fire on debounced text change only (`SEARCH_DEBOUNCE_MS`).
//! There is no content-refresh polling loop: the search runs once per
//! keystroke pause, and a later keystroke supersedes it (the old
//! `schedule_content_refresh` 12×5 s loop in the deleted search page
//! is gone, with its constants).

use leptos::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::api::{ApiError, SearchResult, search, sleep_ms};
use crate::constants::{SEARCH_DEBOUNCE_MS, SEARCH_MIN_CHARS};
use crate::i18n::{tr, tr_params};

/// A query is searchable when it contains at least one alphanumeric
/// character. Punctuation-only input has no FTS terms and the server
/// rejects it with `search.empty_query` (doc 02 FR-Q3); the UI shows
/// an empty result instead of surfacing that as an error.
fn has_searchable_text(query: &str) -> bool {
    query.chars().any(|ch| ch.is_alphanumeric())
}

/// Search input + results, for embedding on a files page.
#[component]
pub fn SearchBox() -> impl IntoView {
    let query: RwSignal<String> = RwSignal::new(String::new());
    let results: RwSignal<Vec<SearchResult>> = RwSignal::new(Vec::new());
    let next_token: RwSignal<Option<String>> = RwSignal::new(None);
    let searching: RwSignal<bool> = RwSignal::new(false);
    let searched: RwSignal<bool> = RwSignal::new(false);
    let error: RwSignal<Option<ApiError>> = RwSignal::new(None);
    let generation: RwSignal<u64> = RwSignal::new(0);

    // `Callback` (Copy, `Send + Sync`) so the `Show` children closure
    // that owns the load-more button and the debounced input handler
    // stay `Fn`: each owns a `Copy` handle, not the runner itself.
    let run_search: Callback<(String, Option<String>, bool)> = Callback::new(
        move |(query_text, token, reset): (String, Option<String>, bool)| {
            searching.set(true);
            spawn_local(async move {
                match search(&query_text, token.as_deref()).await {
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
        // Debounce: only the latest keystroke's generation fires.
        let my_generation = generation.get() + 1;
        generation.set(my_generation);
        spawn_local(async move {
            sleep_ms(SEARCH_DEBOUNCE_MS).await;
            if generation.get_untracked() != my_generation {
                return;
            }
            if value.trim().is_empty() || value.chars().count() < SEARCH_MIN_CHARS {
                return;
            }
            if !has_searchable_text(&value) {
                // Punctuation-only: no FTS terms exist, so no request
                // is sent; the box shows an empty result, never an
                // error banner (doc 02 FR-Q3).
                results.set(Vec::new());
                next_token.set(None);
                searched.set(true);
                error.set(None);
                return;
            }
            run_search.run((value.clone(), None, true));
        });
    };

    let load_more = move |_| {
        if let Some(token) = next_token.get() {
            run_search.run((query.get(), Some(token), false));
        }
    };

    view! {
        <section class="search-box" aria-label=move || tr("search.title") data-testid="search-box">
            <label class="form-field search-field">
                <span>{move || tr("search.placeholder")}</span>
                <input
                    type="search"
                    data-testid="search-input"
                    prop:value=move || query.get()
                    on:input=on_input
                />
            </label>
            <Show when=move || searching.get() fallback=|| view! { <></> }>
                <p>{move || tr("search.searching")}</p>
            </Show>
            <Show when=move || error.get().is_some() fallback=|| view! { <></> }>
                <p class="error" role="alert">
                    {move || error.get().map(|err| tr(&err.locale_key())).unwrap_or_default()}
                </p>
            </Show>
            <Show
                when=move || searched.get() && !searching.get() && results.get().is_empty()
                fallback=|| view! { <></> }
            >
                <p>{move || tr("search.no_results")}</p>
            </Show>
            <Show when=move || !results.get().is_empty() fallback=|| view! { <></> }>
                <p>
                    {move || tr_params(
                        "search.results",
                        &[("count", &results.get().len().to_string())],
                    )}
                </p>
                <ul class="search-results">
                    <For each=move || results.get() key=|result| result.id.clone() let:result>
                        {move || {
                            let snippet_for_when = result
                                .excerpt
                                .clone()
                                .or(result.name_highlight.clone());
                            let snippet_for_html = snippet_for_when.clone();
                            let name = result.name.clone();
                            view! {
                                <li class="search-result" data-testid="search-result">
                                    <a href="/files">{name}</a>
                                    <Show when=move || snippet_for_when.is_some() fallback=|| view! { <></> }>
                                        <p
                                            class="snippet"
                                            inner_html=snippet_for_html.clone()
                                        />
                                    </Show>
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
        </section>
    }
}
