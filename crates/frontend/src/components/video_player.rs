//! Videos view: video list + native `<video controls>` over the
//! Range-capable file endpoint (doc 02 FR-D5 pattern, FR-F4; video
//! added for v0.2.0 by Abdullah's 2026-12-09 feedback, point 4).
//!
//! If the browser cannot decode the format (`video.canPlayType()`),
//! a download button is shown instead of failing silently (the FR-D5
//! audio pattern). No playlist/queue, transcoding or gapless playback.
//! The video list arrives as a signal so pagination ("load more")
//! never resets the selected video. The backend `category=video`
//! filter is added by the parallel backend round (see NEED N11 in
//! `crates/frontend/README.md`); this component assumes the
//! music-endpoint shape (`GET /v1/files?category=video` returning
//! `FileItem` rows).

use leptos::prelude::*;

use crate::api::FileItem;
use crate::format::{format_duration, format_size};
use crate::i18n::tr;

/// Video list + player.
#[component]
pub fn VideoPlayer(videos: RwSignal<Vec<FileItem>>) -> impl IntoView {
    let selected: RwSignal<Option<String>> = RwSignal::new(None);
    // `None` = not checked yet; `Some(true)` = the browser can play it.
    let playable: RwSignal<Option<bool>> = RwSignal::new(None);

    // Whenever the selection changes, ask the browser whether it can
    // decode the format. A fresh element is used so the check never
    // touches the visible player.
    Effect::new(move |_| {
        let id = selected.get();
        playable.set(None);
        if let Some(id) = id
            && let Some(video) = videos.get().into_iter().find(|video| video.id == id)
        {
            let mime = video.mime();
            if let Some(probe) = probe_video_element() {
                let answer = probe.can_play_type(&mime);
                playable.set(Some(!answer.is_empty()));
            } else {
                playable.set(Some(false));
            }
        }
    });

    view! {
        <section class="videos" aria-label=move || tr("video.title")>
            <Show
                when=move || !videos.get().is_empty()
                fallback=|| view! { <p>{move || tr("video.empty")}</p> }
            >
                <table class="video-list">
                    <thead>
                        <tr>
                            <th>{move || tr("video.title_col")}</th>
                            <th>{move || tr("video.duration")}</th>
                            <th>{move || tr("files.size")}</th>
                            <th><span class="visually-hidden">{move || tr("files.actions")}</span></th>
                        </tr>
                    </thead>
                    <tbody>
                        <For
                            each=move || videos.get()
                            key=|video| video.id.clone()
                            let:video
                        >
                            <VideoRow video=video selected=selected />
                        </For>
                    </tbody>
                </table>
            </Show>
            <Show when=move || selected.get().is_some() fallback=|| view! { <></> }>
                <div class="player" data-testid="video-player">
                    {move || {
                        let id = selected.get().unwrap_or_default();
                        videos
                            .get()
                            .into_iter()
                            .find(|video| video.id == id)
                            .map(|video| {
                                let src = video.content_url("original");
                                let name = video.name.clone();
                                let download_href = video.content_url("original");
                                let can_play = playable.get().unwrap_or(false);
                                let checking = playable.get().is_none();
                                view! {
                                    <p class="now-playing">{name}</p>
                                    <Show
                                        when=move || can_play
                                        fallback=move || view! {
                                            <p class="hint">{move || tr("video.cannot_play")}</p>
                                            // No test id here: the video row already
                                            // carries `video-download-fallback`, and
                                            // the id must stay unique on the page.
                                            <a class="btn" href=download_href.clone() download>
                                                {move || tr("video.download_instead")}
                                            </a>
                                        }
                                    >
                                        <video
                                            controls
                                            preload="metadata"
                                            data-testid="video-element"
                                            src=src.clone()
                                        />
                                    </Show>
                                    <Show when=move || checking fallback=|| view! { <></> }>
                                        <p class="hint">{move || tr("common.loading")}</p>
                                    </Show>
                                }
                            })
                    }}
                </div>
            </Show>
        </section>
    }
}

/// A fresh `<video>` element for a `canPlayType` probe. `HtmlVideoElement`
/// has no `new()` constructor (unlike `HtmlAudioElement`); elements are
/// created through the document instead.
fn probe_video_element() -> Option<web_sys::HtmlVideoElement> {
    use wasm_bindgen::JsCast;
    let document = web_sys::window()?.document()?;
    document
        .create_element("video")
        .ok()?
        .dyn_into::<web_sys::HtmlVideoElement>()
        .ok()
}

/// Whether the browser can decode `mime`, probed with
/// `canPlayType()` on a fresh element (an empty answer means "cannot
/// play", the FR-D5 pattern). Used per row so an unplayable format
/// shows its download fallback without being selected first.
fn browser_can_play(mime: &str) -> bool {
    probe_video_element()
        .map(|probe| !probe.can_play_type(mime).is_empty())
        .unwrap_or(false)
}

/// One video row; selecting it loads it into the player.
#[component]
fn VideoRow(video: FileItem, selected: RwSignal<Option<String>>) -> impl IntoView {
    let video_id = video.id.clone();
    let select_id = video_id.clone();
    let is_selected = move || selected.get().as_deref() == Some(video_id.as_str());
    let select = move |_| selected.set(Some(select_id.clone()));
    let duration = video.duration_secs.map(format_duration).unwrap_or_default();
    let size = format_size(video.size_bytes);
    let title = video.name.clone();
    // The row's own download fallback for formats the browser cannot
    // decode (FR-D5 pattern): it lives in the row so it is visible
    // without selecting the video first.
    let playable = browser_can_play(&video.mime());
    let download_href = video.content_url("original");
    view! {
        <tr class:selected=is_selected data-testid="video-row">
            <td>{title}</td>
            <td>{duration}</td>
            <td>{size}</td>
            <td>
                <button type="button" class="btn" data-testid="video-play" on:click=select>
                    {move || tr("video.play")}
                </button>
                <Show when=move || !playable fallback=|| view! { <></> }>
                    // Cloned per render: the `Show` children must stay
                    // `Fn`, so the URL is borrowed (not moved) here.
                    <a class="btn" href=download_href.clone() download data-testid="video-download-fallback">
                        {move || tr("video.download_instead")}
                    </a>
                </Show>
            </td>
        </tr>
    }
}
