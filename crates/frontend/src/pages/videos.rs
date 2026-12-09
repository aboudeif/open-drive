//! Videos page: video list + player (doc 02 FR-D1, FR-D5 pattern).
//!
//! Fetches the video-filtered list with cursor pagination, then hands
//! the videos to [`crate::components::video_player::VideoPlayer`].
//! The backend `category=video` filter is added by the parallel
//! backend round (see NEED N11 in `crates/frontend/README.md`);
//! this page assumes the music-endpoint shape.

use leptos::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::api::{ApiError, FileItem, list_files};
use crate::components::video_player::VideoPlayer;
use crate::i18n::tr;

/// Videos view.
#[component]
pub fn VideosPage() -> impl IntoView {
    let videos: RwSignal<Vec<FileItem>> = RwSignal::new(Vec::new());
    let next_token: RwSignal<Option<String>> = RwSignal::new(None);
    let loading: RwSignal<bool> = RwSignal::new(false);
    let error: RwSignal<Option<ApiError>> = RwSignal::new(None);

    // `Callback` (Copy, `Send + Sync`) so the `Show` children closure
    // that owns the load-more button stays `Fn`: the handler owns a
    // `Copy` handle, not the loader itself.
    let load_page: Callback<(Option<String>, bool)> =
        Callback::new(move |(token, reset): (Option<String>, bool)| {
            loading.set(true);
            spawn_local(async move {
                match list_files(None, Some("video"), false, token.as_deref(), None, None).await {
                    Ok(list) => {
                        error.set(None);
                        next_token.set(list.next_page_token);
                        if reset {
                            videos.set(list.items);
                        } else {
                            videos.update(|current| current.extend(list.items));
                        }
                    }
                    Err(err) => error.set(Some(err)),
                }
                loading.set(false);
            });
        });
    load_page.run((None, true));

    let load_more = move |_| {
        if let Some(token) = next_token.get() {
            load_page.run((Some(token), false));
        }
    };

    view! {
        <section class="videos-page" data-testid="videos-page">
            <h1>{move || tr("video.title")}</h1>
            <p class="page-subtitle">{move || tr("video.subtitle")}</p>
            <Show when=move || loading.get() fallback=|| view! { <></> }>
                <p>{move || tr("common.loading")}</p>
            </Show>
            <Show when=move || error.get().is_some() fallback=|| view! { <></> }>
                <p class="error" role="alert">
                    {move || error.get().map(|err| err.message()).unwrap_or_default()}
                </p>
            </Show>
            <VideoPlayer videos=videos />
            <Show when=move || next_token.get().is_some() fallback=|| view! { <></> }>
                <button type="button" class="btn" data-testid="load-more" on:click=load_more>
                    {move || tr("files.load_more")}
                </button>
            </Show>
        </section>
    }
}
