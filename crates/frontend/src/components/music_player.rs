//! Music view: track list + native `<audio controls>` over the
//! Range-capable file endpoint (doc 02 FR-D5, FR-F4).
//!
//! If the browser cannot decode the format (`audio.canPlayType()`),
//! a download button is shown instead of failing silently (FR-D5,
//! NFR-X1). No playlist/queue, transcoding or gapless playback in the
//! MVP. The track list arrives as a signal so pagination ("load more")
//! never resets the selected track.

use leptos::prelude::*;

use crate::api::FileItem;
use crate::format::{format_duration, format_size};
use crate::i18n::{tr, use_locale};

/// Track list + player for audio files.
#[component]
pub fn MusicPlayer(tracks: RwSignal<Vec<FileItem>>) -> impl IntoView {
    let locale = use_locale();
    let selected: RwSignal<Option<String>> = RwSignal::new(None);
    /// `None` = not checked yet; `Some(true)` = the browser can play it.
    let playable: RwSignal<Option<bool>> = RwSignal::new(None);

    // Whenever the selection changes, ask the browser whether it can
    // decode the format (FR-D5). A fresh element is used so the check
    // never touches the visible player.
    Effect::new(move |_| {
        let id = selected.get();
        playable.set(None);
        if let Some(id) = id
            && let Some(track) = tracks.get().into_iter().find(|track| track.id == id)
        {
            let mime = track.mime();
            if let Ok(probe) = web_sys::HtmlAudioElement::new() {
                let answer = probe.can_play_type(&mime);
                playable.set(Some(!answer.is_empty()));
            } else {
                playable.set(Some(false));
            }
        }
    });

    view! {
        <section class="music" aria-label=move || tr("music.title")>
            <Show
                when=move || !tracks.get().is_empty()
                fallback=|| view! { <p>{move || tr("music.empty")}</p> }
            >
                <table class="track-list">
                    <thead>
                        <tr>
                            <th>{move || tr("music.title_col")}</th>
                            <th>{move || tr("music.artist")}</th>
                            <th>{move || tr("music.album")}</th>
                            <th>{move || tr("music.duration")}</th>
                            <th>{move || tr("files.size")}</th>
                            <th><span class="visually-hidden">{move || tr("files.actions")}</span></th>
                        </tr>
                    </thead>
                    <tbody>
                        <For
                            each=move || tracks.get()
                            key=|track| track.id.clone()
                            let:track
                        >
                            <TrackRow track=track selected=selected />
                        </For>
                    </tbody>
                </table>
            </Show>
            <Show when=move || selected.get().is_some() fallback=|| view! { <></> }>
                <div class="player" data-testid="music-player">
                    {move || {
                        let id = selected.get().unwrap_or_default();
                        tracks
                            .get()
                            .into_iter()
                            .find(|track| track.id == id)
                            .map(|track| {
                                let src = track.content_url("original");
                                let name = track.track_title();
                                let download_href = track.content_url("original");
                                let can_play = playable.get().unwrap_or(false);
                                let checking = playable.get().is_none();
                                view! {
                                    <p class="now-playing">{name}</p>
                                    <Show
                                        when=move || can_play
                                        fallback=move || view! {
                                            <p class="hint">{move || tr("music.cannot_play")}</p>
                                            <a class="btn" href=download_href.clone() download data-testid="music-download-fallback">
                                                {move || tr("music.download_instead")}
                                            </a>
                                        }
                                    >
                                        <audio
                                            controls
                                            preload="metadata"
                                            data-testid="audio-element"
                                            src=src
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

/// One track row; selecting it loads it into the player.
#[component]
fn TrackRow(track: FileItem, selected: RwSignal<Option<String>>) -> impl IntoView {
    let track_id = track.id.clone();
    let select_id = track_id.clone();
    let is_selected = move || selected.get().as_deref() == Some(track_id.as_str());
    let select = move |_| selected.set(Some(select_id.clone()));
    let duration = track.duration_secs.map(format_duration).unwrap_or_default();
    let artist = track.artist.clone().unwrap_or_default();
    let album = track.album.clone().unwrap_or_default();
    let size = format_size(track.size_bytes);
    let title = track.track_title();
    view! {
        <tr class:selected=is_selected data-testid="track-row">
            <td>{title}</td>
            <td>{artist}</td>
            <td>{album}</td>
            <td>{duration}</td>
            <td>{size}</td>
            <td>
                <button type="button" class="btn" data-testid="track-play" on:click=select>
                    {move || tr("music.play")}
                </button>
            </td>
        </tr>
    }
}
