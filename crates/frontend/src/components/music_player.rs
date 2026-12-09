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
use crate::i18n::tr;

/// Global audio selection. The component that owns the actual `<audio>`
/// element lives in the app shell, so selecting a track survives route
/// navigation while the application remains open.
#[derive(Debug, Clone, Copy)]
pub struct AudioPlayer {
    pub current: RwSignal<Option<FileItem>>,
}

pub fn provide_audio_player() -> AudioPlayer {
    let player = AudioPlayer {
        current: RwSignal::new(None),
    };
    provide_context(player);
    player
}

pub fn use_audio_player() -> AudioPlayer {
    expect_context::<AudioPlayer>()
}

/// The persistent, real browser audio control rendered once in the shell.
#[component]
pub fn PersistentMusicPlayer() -> impl IntoView {
    let player = use_audio_player();
    view! {
        <Show when=move || player.current.get().is_some() fallback=|| view! { <></> }>
            {move || player.current.get().map(|track| {
                let source = track.content_url("original");
                let title = track.track_title();
                let artist = track.artist.clone().unwrap_or_default();
                view! {
                    <aside class="persistent-audio-player" data-testid="persistent-music-player">
                        <div class="persistent-track-meta">
                            <strong>{title}</strong>
                            <span>{artist}</span>
                        </div>
                        <audio controls preload="metadata" data-testid="persistent-audio-element" src=source />
                        <button type="button" class="btn btn-icon" aria-label=move || tr("common.close") on:click=move |_| player.current.set(None)>
                            "×"
                        </button>
                    </aside>
                }
            })}
        </Show>
    }
}

/// Track list + player for audio files.
#[component]
pub fn MusicPlayer(tracks: RwSignal<Vec<FileItem>>) -> impl IntoView {
    let selected: RwSignal<Option<String>> = RwSignal::new(None);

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
                <div class="player music-selection" data-testid="music-player">
                    {move || selected.get().and_then(|id| tracks.get().into_iter().find(|track| track.id == id)).map(|track| view! {
                        <p class="now-playing">{track.track_title()}</p>
                    })}
                </div>
            </Show>
        </section>
    }
}

/// Whether the browser can decode `mime`, probed with
/// `canPlayType()` on a fresh element (an empty answer means "cannot
/// play", doc 02 FR-D5). Used per row so an unplayable format shows
/// its download fallback without being selected first.
fn browser_can_play(mime: &str) -> bool {
    web_sys::HtmlAudioElement::new()
        .map(|probe| !probe.can_play_type(mime).is_empty())
        .unwrap_or(false)
}

/// One track row; selecting it loads it into the player.
#[component]
fn TrackRow(track: FileItem, selected: RwSignal<Option<String>>) -> impl IntoView {
    let track_id = track.id.clone();
    let select_id = track_id.clone();
    let is_selected = move || selected.get().as_deref() == Some(track_id.as_str());
    let player = use_audio_player();
    let selected_track = track.clone();
    let select = move |_| {
        selected.set(Some(select_id.clone()));
        player.current.set(Some(selected_track.clone()));
    };
    let duration = track.duration_secs.map(format_duration).unwrap_or_default();
    let artist = track.artist.clone().unwrap_or_default();
    let album = track.album.clone().unwrap_or_default();
    let size = format_size(track.size_bytes);
    let title = track.track_title();
    // The row's own download fallback for formats the browser cannot
    // decode (FR-D5): it lives in the row so it is visible without
    // selecting the track first.
    let playable = browser_can_play(&track.mime());
    let download_href = track.content_url("original");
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
                <Show when=move || !playable fallback=|| view! { <></> }>
                    // Cloned per render: the `Show` children must stay
                    // `Fn`, so the URL is borrowed (not moved) here.
                    <a class="btn" href=download_href.clone() download data-testid="music-download-fallback">
                        {move || tr("music.download_instead")}
                    </a>
                </Show>
            </td>
        </tr>
    }
}
