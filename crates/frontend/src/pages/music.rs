//! Music page: track list + player (doc 02 FR-D5).
//!
//! Fetches the audio-filtered list with cursor pagination, then hands
//! the tracks to [`crate::components::music_player::MusicPlayer`].

use leptos::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::api::{ApiError, FileItem, list_files};
use crate::components::music_player::MusicPlayer;
use crate::i18n::tr;

/// Music view.
#[component]
pub fn MusicPage() -> impl IntoView {
    let tracks: RwSignal<Vec<FileItem>> = RwSignal::new(Vec::new());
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
                match list_files(None, Some("audio"), false, token.as_deref(), None, None).await {
                    Ok(list) => {
                        error.set(None);
                        next_token.set(list.next_page_token);
                        if reset {
                            tracks.set(list.items);
                        } else {
                            tracks.update(|current| current.extend(list.items));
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
        <section class="music-page" data-testid="music-page">
            <h1>{move || tr("music.title")}</h1>
            <p class="page-subtitle">{move || tr("music.subtitle")}</p>
            <Show when=move || loading.get() fallback=|| view! { <></> }>
                <p>{move || tr("common.loading")}</p>
            </Show>
            <Show when=move || error.get().is_some() fallback=|| view! { <></> }>
                <p class="error" role="alert">
                    {move || error.get().map(|err| err.message()).unwrap_or_default()}
                </p>
            </Show>
            <MusicPlayer tracks=tracks />
            <Show when=move || next_token.get().is_some() fallback=|| view! { <></> }>
                <button type="button" class="btn" data-testid="load-more" on:click=load_more>
                    {move || tr("files.load_more")}
                </button>
            </Show>
        </section>
    }
}
