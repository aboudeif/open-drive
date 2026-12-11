//! Music view (`music.png`, redesign §9):
//! - `AudioPlayer` with queue, shuffle, repeat, previous/next,
//!   seek, and volume controls; the `<audio>` element lives in the
//!   Now Playing panel (review-fix round item 7 — the duplicate
//!   bottom mini-player is gone, only the panel player remains)
//! - Track table (or grid) with artwork thumbnails, bidi title/artist/album,
//!   duration, size, selection checkboxes, and context menus
//! - Right-side Now Playing card with artwork, waveform scrubber, queue
//!   controls, favorite button (a heart, per the reference), and
//!   expandable Track Info.
//! - Content chips: Songs, Albums, Artists, Playlists, Genres
//!   (Playlists from the API; Genres/Albums/Artists from metadata).

use std::collections::HashSet;

use leptos::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::api::{
    FileItem, Playlist, add_favorite, add_playlist_file, create_playlist, delete_playlist,
    get_playlist, list_playlists, remove_favorite, remove_playlist_file,
};
use crate::click_outside::use_click_outside;
use crate::components::dialogs::{
    MediaSelectionBar, NodeDialogs, NodeInspectorTabs, NodeModalState,
};
use crate::components::file_browser::NodeContextMenu;
use crate::components::file_name::FileName;
use crate::components::icons::Icon;
use crate::components::select_all::SelectAllCheckbox;
use crate::components::sort_pill::SortPill;
use crate::constants::{
    MEDIA_VOLUME_STEP, MUSIC_SEEK_STEP_SECS, PLAYLIST_NAME_MAX_CHARS,
    PREV_TRACK_RESTART_THRESHOLD_SECS, THUMBNAIL_REFERENCE_PX, VOLUME_MUTE_EPSILON,
    VOLUME_UNMUTE_RESTORE, WAVEFORM_BAR_COUNT, WAVEFORM_BAR_HEIGHT_OFFSET,
    WAVEFORM_BAR_HEIGHT_RANGE_PCT, WAVEFORM_BAR_HEIGHT_STEP, WAVEFORM_BAR_MIN_HEIGHT_PCT,
};
use crate::dom::{flash_element_by_id, focus_element_by_id};
use crate::format::{format_duration, format_size};
use crate::i18n::tr;

/// Client-side grouping axis for the music library (FL-28).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupBy {
    Album,
    Artist,
    Genre,
}

/// Group tracks by album, artist, or genre (FL-28 + review-fix
/// round item 7, pure, client-side only — the genre comes from the
/// file's `genre` metadata). Groups sort alphabetically by the
/// group name; tracks without the grouping tag go in the `None`
/// (unknown) group, which sorts LAST. The view renders the unknown
/// label from the locale (`music.unknown_album` /
/// `music.unknown_artist` / `music.unknown_genre`).
pub fn group_tracks(tracks: &[FileItem], by: GroupBy) -> Vec<(Option<String>, Vec<FileItem>)> {
    let mut groups: Vec<(Option<String>, Vec<FileItem>)> = Vec::new();
    for track in tracks {
        let key = match by {
            GroupBy::Album => track.album.clone(),
            GroupBy::Artist => track.artist.clone(),
            GroupBy::Genre => track.genre.clone(),
        }
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
        match groups.iter_mut().find(|(name, _)| *name == key) {
            Some((_, items)) => items.push(track.clone()),
            None => groups.push((key, vec![track.clone()])),
        }
    }
    groups.sort_by(|(a, _), (b, _)| match (a, b) {
        (None, None) => std::cmp::Ordering::Equal,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (Some(_), None) => std::cmp::Ordering::Less,
        (Some(a), Some(b)) => a.to_lowercase().cmp(&b.to_lowercase()),
    });
    groups
}

/// The displayed track title (FL-09): the stored tag title when the
/// track has one (a tag title is NOT a file name — splitting it on
/// dots would corrupt titles like "Dr. Dre"), else the file name
/// rendered as stem + muted extension.
pub fn track_display_title(track: &FileItem) -> AnyView {
    match track
        .title
        .as_ref()
        .filter(|title| !title.trim().is_empty())
    {
        Some(tag) => view! { <span>{tag.clone()}</span> }.into_any(),
        None => view! { <FileName name=track.name.clone() /> }.into_any(),
    }
}

/// Audio selection & queue state. The `<audio>` element lives in
/// the Now Playing panel (review-fix round item 7: the duplicate
/// bottom mini-player was removed — only the panel player
/// remains), so playback is bound to the Music view; the queue
/// state itself is still provided at the app root.
#[derive(Debug, Clone, Copy)]
pub struct AudioPlayer {
    pub current: RwSignal<Option<FileItem>>,
    pub queue: RwSignal<Vec<FileItem>>,
    pub current_index: RwSignal<Option<usize>>,
    pub is_playing: RwSignal<bool>,
    pub current_time: RwSignal<f64>,
    pub duration: RwSignal<f64>,
    pub volume: RwSignal<f64>,
    pub muted: RwSignal<bool>,
    pub shuffle: RwSignal<bool>,
    pub repeat: RwSignal<bool>,
    pub pending_seek: RwSignal<Option<f64>>,
    /// True only when the current track's `<audio>` element fired
    /// a real error (review-fix round item 7): the "cannot play"
    /// notice shows only then — never on a `canPlayType` guess.
    pub playback_failed: RwSignal<bool>,
    pub audio_ref: NodeRef<leptos::html::Audio>,
}

pub fn provide_audio_player() -> AudioPlayer {
    let player = AudioPlayer {
        current: RwSignal::new(None),
        queue: RwSignal::new(Vec::new()),
        current_index: RwSignal::new(None),
        is_playing: RwSignal::new(false),
        current_time: RwSignal::new(0.0),
        duration: RwSignal::new(0.0),
        volume: RwSignal::new(1.0),
        muted: RwSignal::new(false),
        shuffle: RwSignal::new(false),
        repeat: RwSignal::new(false),
        pending_seek: RwSignal::new(None),
        playback_failed: RwSignal::new(false),
        audio_ref: NodeRef::new(),
    };
    provide_context(player);
    player
}

pub fn use_audio_player() -> AudioPlayer {
    expect_context::<AudioPlayer>()
}

impl AudioPlayer {
    pub fn play_in_queue(&self, tracks: Vec<FileItem>, index: usize) {
        if let Some(track) = tracks.get(index).cloned() {
            let same_track = self.current.get_untracked().as_ref().map(|c| c.id.as_str())
                == Some(track.id.as_str());
            let dur = track.duration_secs.unwrap_or(0.0);
            self.queue.set(tracks);
            self.current_index.set(Some(index));
            if same_track {
                if let Some(el) = self.audio_ref.get_untracked() {
                    let media: &web_sys::HtmlMediaElement = el.as_ref();
                    let _ = media.play();
                    self.is_playing.set(true);
                }
            } else {
                self.current.set(Some(track));
                self.current_time.set(0.0);
                self.duration.set(dur);
                self.is_playing.set(true);
            }
        }
    }

    pub fn play_track_or_toggle(&self, track: FileItem, tracks: Vec<FileItem>) {
        if self.current.get_untracked().as_ref().map(|c| c.id.as_str()) == Some(track.id.as_str()) {
            self.toggle_play();
        } else if let Some(idx) = tracks.iter().position(|t| t.id == track.id) {
            self.play_in_queue(tracks, idx);
        } else {
            self.play_in_queue(vec![track], 0);
        }
    }

    pub fn play_track_in_queue_seek(&self, track: &FileItem, tracks: Vec<FileItem>, seconds: f64) {
        self.pending_seek.set(Some(seconds));
        if let Some(idx) = tracks.iter().position(|t| t.id == track.id) {
            self.play_in_queue(tracks, idx);
        } else {
            self.play_in_queue(vec![track.clone()], 0);
        }
        self.current_time.set(seconds);
    }

    pub fn toggle_play(&self) {
        if let Some(el) = self.audio_ref.get_untracked() {
            let media: &web_sys::HtmlMediaElement = el.as_ref();
            if media.paused() {
                let _ = media.play();
                self.is_playing.set(true);
            } else {
                let _ = media.pause();
                self.is_playing.set(false);
            }
        }
    }

    pub fn set_volume(&self, vol: f64) {
        let clamped = vol.clamp(0.0, 1.0);
        self.volume.set(clamped);
        let is_muted = clamped <= VOLUME_MUTE_EPSILON;
        self.muted.set(is_muted);
        if let Some(el) = self.audio_ref.get_untracked() {
            let media: &web_sys::HtmlMediaElement = el.as_ref();
            media.set_volume(clamped);
            media.set_muted(is_muted);
        }
    }

    pub fn toggle_mute(&self) {
        let next_muted = !self.muted.get_untracked();
        self.muted.set(next_muted);
        if let Some(el) = self.audio_ref.get_untracked() {
            let media: &web_sys::HtmlMediaElement = el.as_ref();
            media.set_muted(next_muted);
            if !next_muted && self.volume.get_untracked() <= VOLUME_MUTE_EPSILON {
                self.volume.set(VOLUME_UNMUTE_RESTORE);
                media.set_volume(VOLUME_UNMUTE_RESTORE);
            }
        }
    }

    pub fn next_track(&self) {
        let q = self.queue.get_untracked();
        if q.is_empty() {
            return;
        }
        let cur = self.current_index.get_untracked().unwrap_or(0);
        let next = if self.shuffle.get_untracked() && q.len() > 1 {
            let seed = (js_sys::Date::now() as usize) % (q.len() - 1);
            if seed >= cur { seed + 1 } else { seed }
        } else if cur + 1 < q.len() {
            cur + 1
        } else if self.repeat.get_untracked() {
            0
        } else {
            return;
        };
        self.current_index.set(Some(next));
        if let Some(track) = q.get(next).cloned() {
            self.duration.set(track.duration_secs.unwrap_or(0.0));
            self.current.set(Some(track));
        }
        self.current_time.set(0.0);
        self.is_playing.set(true);
    }

    pub fn prev_track(&self) {
        if let Some(el) = self.audio_ref.get_untracked() {
            let media: &web_sys::HtmlMediaElement = el.as_ref();
            if media.current_time() > PREV_TRACK_RESTART_THRESHOLD_SECS {
                media.set_current_time(0.0);
                self.current_time.set(0.0);
                return;
            }
        }
        let q = self.queue.get_untracked();
        if q.is_empty() {
            return;
        }
        let cur = self.current_index.get_untracked().unwrap_or(0);
        let prev = if cur > 0 { cur - 1 } else { q.len() - 1 };
        self.current_index.set(Some(prev));
        if let Some(track) = q.get(prev).cloned() {
            self.duration.set(track.duration_secs.unwrap_or(0.0));
            self.current.set(Some(track));
        }
        self.current_time.set(0.0);
        self.is_playing.set(true);
    }

    pub fn seek_to(&self, seconds: f64) {
        self.current_time.set(seconds);
        if let Some(el) = self.audio_ref.get_untracked() {
            let media: &web_sys::HtmlMediaElement = el.as_ref();
            media.set_current_time(seconds);
        }
    }
}

/// Track list + right-side Now Playing panel for audio files.
#[component]
pub fn MusicPlayer(
    tracks: RwSignal<Vec<FileItem>>,
    #[prop(optional)] initial_selected: Signal<Option<String>>,
    #[prop(optional, into)] on_reload: Option<Callback<()>>,
) -> AnyView {
    let player = use_audio_player();
    let selected: RwSignal<Option<String>> = RwSignal::new(initial_selected.get_untracked());
    let filter: RwSignal<String> = RwSignal::new("all".to_string());
    let sort: RwSignal<String> = RwSignal::new("modified".to_string());
    let sort_asc: RwSignal<bool> = RwSignal::new(false);
    let grid_view: RwSignal<bool> = RwSignal::new(false);
    let display_tracks: RwSignal<Vec<FileItem>> = RwSignal::new(Vec::new());
    let selected_ids: RwSignal<HashSet<String>> = RwSignal::new(HashSet::new());
    let open_context_id: RwSignal<Option<String>> = RwSignal::new(None);
    let track_info_open: RwSignal<bool> = RwSignal::new(false);
    let modals = NodeModalState::new();
    // Review-fix round item 7: playlists come from the API.
    let playlists: RwSignal<Vec<Playlist>> = RwSignal::new(Vec::new());
    let playlist_error: RwSignal<Option<String>> = RwSignal::new(None);
    let selected_playlist: RwSignal<Option<Playlist>> = RwSignal::new(None);
    let playlist_tracks: RwSignal<Vec<FileItem>> = RwSignal::new(Vec::new());
    let new_playlist_name: RwSignal<String> = RwSignal::new(String::new());
    let show_new_playlist: RwSignal<bool> = RwSignal::new(false);
    let show_add_tracks: RwSignal<bool> = RwSignal::new(false);
    let add_track_ids: RwSignal<HashSet<String>> = RwSignal::new(HashSet::new());

    let load_playlists = Callback::new(move |_| {
        spawn_local(async move {
            match list_playlists().await {
                Ok(list) => playlists.set(list),
                Err(err) => playlist_error.set(Some(err.locale_key())),
            }
        });
    });
    load_playlists.run(());

    let open_playlist = Callback::new(move |playlist: Playlist| {
        let id = playlist.id.clone();
        selected_playlist.set(Some(playlist));
        spawn_local(async move {
            match get_playlist(&id).await {
                Ok(detail) => playlist_tracks.set(detail.files),
                Err(err) => playlist_error.set(Some(err.locale_key())),
            }
        });
    });

    let reload_cb: Callback<()> = on_reload.unwrap_or_else(|| Callback::new(|_| {}));

    // FL-51: the context menu also closes when clicking anywhere
    // outside it (the section `on:click` only covers clicks inside
    // the section).
    let context_menu_open: Signal<bool> = Signal::derive(move || open_context_id.get().is_some());
    use_click_outside(
        context_menu_open,
        &[".context-menu-wrap"],
        Callback::new(move |_| open_context_id.set(None)),
    );

    // FL-03: flash the `?select=` card/row once it is rendered
    // (the panel opens AND the card/row flashes).
    Effect::new(move |_| {
        let Some(id) = initial_selected.get() else {
            return;
        };
        selected.set(Some(id.clone()));
        if display_tracks.get().iter().any(|track| track.id == id) {
            flash_element_by_id(&format!("music-card-{id}"));
            flash_element_by_id(&format!("track-row-{id}"));
        }
    });

    Effect::new(move |_| {
        if let Some(curr) = player.current.get() {
            selected.set(Some(curr.id));
        }
    });

    // A new track clears a stale playback failure (the notice is
    // per-track: it shows only while THIS track genuinely failed).
    Effect::new(move |_| {
        let _ = player.current.get();
        player.playback_failed.set(false);
    });

    Effect::new(move |_| {
        let s = sort.get();
        let asc = sort_asc.get();
        let mut list = tracks.get();
        // No content filtering here: Songs shows the full list and
        // Albums/Artists/Genres group it in the view; Playlists
        // render the playlist browser instead (review-fix round
        // item 7 — the old extension buckets are gone).
        match s.as_str() {
            "name" => list.sort_by_cached_key(|t| t.track_title().to_lowercase()),
            "size" => list.sort_by_key(|t| t.size_bytes),
            "created" => list.sort_by_key(|t| t.created_at),
            _ => list.sort_by_key(|t| t.updated_at),
        }
        if !asc {
            list.reverse();
        }
        if selected
            .get_untracked()
            .as_deref()
            .is_none_or(|id| !list.iter().any(|t| t.id == id))
        {
            let fallback = player
                .current
                .get_untracked()
                .filter(|c| list.iter().any(|t| t.id == c.id))
                .map(|c| c.id)
                .or_else(|| list.first().map(|t| t.id.clone()));
            selected.set(fallback);
        }
        display_tracks.set(list);
    });

    let select_and_play = Callback::new(move |track_id: String| {
        let list = display_tracks.get_untracked();
        if let Some(idx) = list.iter().position(|t| t.id == track_id) {
            selected.set(Some(track_id));
            player.play_in_queue(list, idx);
        }
    });

    // Playback from an open playlist uses the playlist's own
    // track list as the queue (not the library list).
    let play_playlist_track = Callback::new(move |track_id: String| {
        let list = playlist_tracks.get_untracked();
        if let Some(idx) = list.iter().position(|t| t.id == track_id) {
            selected.set(Some(track_id));
            player.play_in_queue(list, idx);
        }
    });

    let remove_playlist_track = Callback::new(move |track_id: String| {
        if let Some(playlist) = selected_playlist.get_untracked() {
            let playlist_id = playlist.id.clone();
            spawn_local(async move {
                if remove_playlist_file(&playlist_id, &track_id).await.is_ok() {
                    open_playlist.run(playlist);
                }
            });
        }
    });

    let open_cb: Callback<FileItem> = Callback::new(move |file: FileItem| {
        select_and_play.run(file.id);
    });
    let rename_cb: Callback<FileItem> =
        Callback::new(move |file: FileItem| modals.rename_target.set(Some(file)));
    let move_cb: Callback<FileItem> =
        Callback::new(move |file: FileItem| modals.move_target.set(Some(file)));
    let delete_cb: Callback<FileItem> =
        Callback::new(move |file: FileItem| modals.delete_target.set(Some(file)));
    let versions_cb: Callback<FileItem> =
        Callback::new(move |file: FileItem| modals.versions_target.set(Some(file)));
    let share_cb: Callback<FileItem> =
        Callback::new(move |file: FileItem| modals.share_target.set(Some(file)));
    let comments_cb: Callback<FileItem> =
        Callback::new(move |file: FileItem| modals.comments_target.set(Some(file)));
    let details_cb: Callback<FileItem> =
        Callback::new(move |file: FileItem| modals.details_target.set(Some(file)));

    let active_track = move || {
        selected
            .get()
            .and_then(|id| {
                display_tracks
                    .get()
                    .into_iter()
                    .chain(tracks.get())
                    .find(|t| t.id == id)
            })
            .or_else(|| player.current.get())
    };

    view! {
        <section
            class="music"
            class:has-panel=move || active_track().is_some()
            aria-label=move || tr("music.title")
            on:click=move |_| open_context_id.set(None)
        >
            <div class="file-toolbar media-toolbar" role="toolbar" aria-label=move || tr("files.actions")>
                <div class="filter-chips">
                    <button type="button" class:chip-active=move || filter.get() == "all" on:click=move |_| filter.set("all".to_string())>
                        <Icon kind="audio" />
                        <span>{move || format!("{} ({})", tr("music.songs"), tracks.get().len())}</span>
                    </button>
                    <button type="button" class:chip-active=move || filter.get() == "albums" on:click=move |_| filter.set("albums".to_string())>
                        <Icon kind="folder" />
                        <span>{move || tr("music.albums")}</span>
                    </button>
                    <button type="button" class:chip-active=move || filter.get() == "artists" on:click=move |_| filter.set("artists".to_string())>
                        <Icon kind="audio" />
                        <span>{move || tr("music.artists")}</span>
                    </button>
                    <button type="button" class:chip-active=move || filter.get() == "playlists" on:click=move |_| filter.set("playlists".to_string())>
                        <Icon kind="list" />
                        <span>{move || tr("music.playlists")}</span>
                    </button>
                    <button type="button" class:chip-active=move || filter.get() == "genres" on:click=move |_| filter.set("genres".to_string())>
                        <Icon kind="tag" />
                        <span>{move || tr("music.genres")}</span>
                    </button>
                </div>
                <div class="toolbar-controls">
                    <SelectAllCheckbox items=display_tracks selected_ids=selected_ids />
                    <SortPill
                        sort=sort
                        ascending=sort_asc
                        on_change=Callback::new(|_| {})
                    />
                    <div class="view-toggle">
                        <button type="button" class:chip-active=move || grid_view.get() aria-label=move || tr("files.grid_view") title=move || tr("files.grid_view") on:click=move |_| grid_view.set(true)><Icon kind="grid" /></button>
                        <button type="button" class:chip-active=move || !grid_view.get() aria-label=move || tr("files.list_view") title=move || tr("files.list_view") on:click=move |_| grid_view.set(false)><Icon kind="list" /></button>
                    </div>
                </div>
            </div>

            // FL-28 + review-fix round item 7: in Albums/Artists/
            // Genres mode the tracks render as grouped sections
            // (one table per album/artist/genre). The grid/list
            // toggle does not apply to grouped sections — they
            // always render as tables (the mockup's library table).
            // Group labels come from real tag data only.
            <Show
                when=move || (filter.get() == "albums" || filter.get() == "artists" || filter.get() == "genres") && !display_tracks.get().is_empty()
                fallback=|| view! { <></> }
            >
                <div class="music-groups">
                    <For
                        each=move || match filter.get().as_str() {
                            "albums" => group_tracks(&display_tracks.get(), GroupBy::Album),
                            "artists" => group_tracks(&display_tracks.get(), GroupBy::Artist),
                            "genres" => group_tracks(&display_tracks.get(), GroupBy::Genre),
                            _ => Vec::new(),
                        }
                        key=|group| group.0.clone().unwrap_or_default()
                        let:group
                    >
                        {move || {
                            let tracks_in_group = group.1.clone();
                            let group_count = tracks_in_group.len();
                            let group_label = group.0.clone().unwrap_or_else(|| {
                                tr(match filter.get().as_str() {
                                    "albums" => "music.unknown_album",
                                    "artists" => "music.unknown_artist",
                                    _ => "music.unknown_genre",
                                })
                            });
                            view! {
                                <section class="music-group">
                                    <h3 class="music-group-heading">
                                        <span dir="auto">{group_label}</span>
                                        <span class="count-muted">{" ("}{group_count}{")"}</span>
                                    </h3>
                                    <div class="table-scroll">
                                        <table class="track-list">
                                            <thead>
                                                <tr>
                                                    <th>
                                                        <SelectAllCheckbox items=display_tracks selected_ids=selected_ids />
                                                        {move || tr("music.title_col")}
                                                    </th>
                                                    <th>{move || tr("music.artist")}</th>
                                                    <th>{move || tr("music.album")}</th>
                                                    <th>{move || tr("music.duration")}</th>
                                                    <th>{move || tr("files.size")}</th>
                                                    <th><span class="visually-hidden">{move || tr("files.actions")}</span></th>
                                                </tr>
                                            </thead>
                                            <tbody>
                                                <For
                                                    each=move || tracks_in_group.clone()
                                                    key=|track| track.id.clone()
                                                    let:track
                                                >
                                                    <TrackRow
                                                        track=track
                                                        selected=selected
                                                        selected_ids=selected_ids
                                                        open_context_id=open_context_id
                                                        on_play=select_and_play
                                                        on_open=open_cb
                                                        on_rename=rename_cb
                                                        on_move=move_cb
                                                        on_delete=delete_cb
                                                        on_versions=versions_cb
                                                        on_share=share_cb
                                                        on_comments=comments_cb
                                                        on_details=details_cb
                                                        on_reload=reload_cb
                                                    />
                                                </For>
                                            </tbody>
                                        </table>
                                    </div>
                                </section>
                            }
                        }}
                    </For>
                </div>
            </Show>

            // Review-fix round item 7: the Playlists browser — the
            // playlist list, an open playlist's tracks (with
            // add/remove), and the create form. All data is the API.
            <Show when=move || filter.get() == "playlists" fallback=|| view! { <></> }>
                <div class="music-playlists" data-testid="music-playlists">
                    <Show when=move || playlist_error.get().is_some() fallback=|| view! { <></> }>
                        <p class="error" role="alert">{move || playlist_error.get().map(|e| tr(&e)).unwrap_or_default()}</p>
                    </Show>
                    <Show when=move || selected_playlist.get().is_none() fallback=move || view! {
                        <div class="playlist-detail">
                            <button
                                type="button"
                                class="btn btn-icon"
                                data-testid="playlist-back"
                                aria-label=move || tr("common.back")
                                title=move || tr("common.back")
                                on:click=move |_| {
                                    selected_playlist.set(None);
                                    playlist_tracks.set(Vec::new());
                                }
                            >
                                <Icon kind="chevron-left" />
                            </button>
                            <h3 dir="auto">{move || selected_playlist.get().map(|p| p.name).unwrap_or_default()}</h3>
                            <div class="playlist-detail-actions">
                                <button
                                    type="button"
                                    class="btn btn-secondary"
                                    data-testid="playlist-add-tracks-toggle"
                                    on:click=move |_| show_add_tracks.update(|o| *o = !*o)
                                >
                                    <Icon kind="plus" />
                                    <span>{move || tr("music.add_tracks")}</span>
                                </button>
                                <button
                                    type="button"
                                    class="btn btn-link"
                                    data-testid="playlist-delete"
                                    on:click=move |_| {
                                        if let Some(playlist) = selected_playlist.get() {
                                            let id = playlist.id.clone();
                                            selected_playlist.set(None);
                                            playlist_tracks.set(Vec::new());
                                            spawn_local(async move {
                                                if delete_playlist(&id).await.is_ok() {
                                                    load_playlists.run(());
                                                }
                                            });
                                        }
                                    }
                                >
                                    {move || tr("music.playlist_delete")}
                                </button>
                            </div>
                            <Show when=move || show_add_tracks.get() fallback=|| view! { <></> }>
                                <div class="playlist-add-tracks">
                                    <For each=move || display_tracks.get() key=|track| track.id.clone() let:track>
                                        {move || {
                                            let id = track.id.clone();
                                            let id_check = id.clone();
                                            let id_change = id.clone();
                                            let already_in = playlist_tracks.get().iter().any(|t| t.id == id);
                                            view! {
                                                <label class="playlist-add-track-row">
                                                    <input
                                                        type="checkbox"
                                                        disabled=already_in
                                                        prop:checked=move || add_track_ids.get().contains(&id_check)
                                                        on:change=move |_| add_track_ids.update(|ids| {
                                                            if !ids.insert(id_change.clone()) {
                                                                ids.remove(&id_change);
                                                            }
                                                        })
                                                    />
                                                    <span dir="auto">{track_display_title(&track)}</span>
                                                </label>
                                            }
                                        }}
                                    </For>
                                    <button
                                        type="button"
                                        class="btn btn-primary"
                                        data-testid="playlist-add-tracks-submit"
                                        on:click=move |_| {
                                            if let Some(playlist) = selected_playlist.get() {
                                                let playlist_id = playlist.id.clone();
                                                let ids: Vec<String> = add_track_ids.get().into_iter().collect();
                                                add_track_ids.set(HashSet::new());
                                                show_add_tracks.set(false);
                                                spawn_local(async move {
                                                    for id in ids {
                                                        let _ = add_playlist_file(&playlist_id, &id).await;
                                                    }
                                                    open_playlist.run(playlist);
                                                });
                                            }
                                        }
                                    >
                                        {move || tr("music.add_to_playlist")}
                                    </button>
                                </div>
                            </Show>
                            <Show when=move || !playlist_tracks.get().is_empty() fallback=|| view! { <p class="empty">{move || tr("music.playlist_empty")}</p> }>
                                <div class="table-scroll">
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
                                            <For each=move || playlist_tracks.get() key=|track| track.id.clone() let:track>
                                                <TrackRow
                                                    track=track
                                                    selected=selected
                                                    selected_ids=selected_ids
                                                    open_context_id=open_context_id
                                                    on_play=play_playlist_track
                                                    on_open=open_cb
                                                    on_rename=rename_cb
                                                    on_move=move_cb
                                                    on_delete=delete_cb
                                                    on_versions=versions_cb
                                                    on_share=share_cb
                                                    on_comments=comments_cb
                                                    on_details=details_cb
                                                    on_reload=reload_cb
                                                    on_remove_from_playlist=remove_playlist_track
                                                />
                                            </For>
                                        </tbody>
                                    </table>
                                </div>
                            </Show>
                        </div>
                    }>
                        <div class="playlist-list">
                            <Show when=move || !playlists.get().is_empty() fallback=|| view! { <p class="empty">{move || tr("music.no_playlists")}</p> }>
                                <ul>
                                    <For each=move || playlists.get() key=|playlist| playlist.id.clone() let:playlist>
                                        <li>
                                            <button
                                                type="button"
                                                class="playlist-row"
                                                data-testid="playlist-row"
                                                on:click=move |_| open_playlist.run(playlist.clone())
                                            >
                                                <Icon kind="list" />
                                                <span dir="auto">{playlist.name.clone()}</span>
                                                <span class="count-muted">{" ("}{playlist.file_count}{")"}</span>
                                            </button>
                                        </li>
                                    </For>
                                </ul>
                            </Show>
                            <Show when=move || show_new_playlist.get() fallback=move || view! {
                                <button
                                    type="button"
                                    class="btn btn-secondary"
                                    data-testid="playlist-new-toggle"
                                    on:click=move |_| show_new_playlist.set(true)
                                >
                                    <Icon kind="plus" />
                                    <span>{move || tr("music.new_playlist")}</span>
                                </button>
                            }>
                                <div class="playlist-create-form">
                                    <input
                                        type="text"
                                        data-testid="playlist-name-input"
                                        maxlength=PLAYLIST_NAME_MAX_CHARS.to_string()
                                        placeholder=move || tr("music.playlist_create")
                                        prop:value=move || new_playlist_name.get()
                                        on:input=move |ev| new_playlist_name.set(event_target_value(&ev))
                                    />
                                    <button
                                        type="button"
                                        class="btn btn-primary"
                                        data-testid="playlist-create-submit"
                                        disabled=move || new_playlist_name.get().trim().is_empty()
                                        on:click=move |_| {
                                            let name = new_playlist_name.get().trim().to_string();
                                            if name.is_empty() {
                                                return;
                                            }
                                            new_playlist_name.set(String::new());
                                            show_new_playlist.set(false);
                                            spawn_local(async move {
                                                match create_playlist(&name).await {
                                                    Ok(_) => load_playlists.run(()),
                                                    Err(err) => playlist_error.set(Some(err.locale_key())),
                                                }
                                            });
                                        }
                                    >
                                        {move || tr("music.playlist_create")}
                                    </button>
                                </div>
                            </Show>
                        </div>
                    </Show>
                </div>
            </Show>

            <Show
                when=move || !display_tracks.get().is_empty() && filter.get() != "albums" && filter.get() != "artists" && filter.get() != "genres" && filter.get() != "playlists"
                fallback=|| view! {
                    <div class="empty-state-card">
                        <Icon kind="audio" />
                        <p>{move || tr("music.empty")}</p>
                    </div>
                }
            >
                <Show
                    when=move || !grid_view.get()
                    fallback=move || view! {
                        <div class="music-grid">
                            <For each=move || display_tracks.get() key=|track| track.id.clone() let:track>
                                {move || {
                                    let id = track.id.clone();
                                    let id_sel = id.clone();
                                    let id_chk = id.clone();
                                    let id_chg = id.clone();
                                    let id_card = id.clone();
                                    let id_play = id.clone();
                                    let artist = track.artist.clone().unwrap_or_default();
                                    let dur = track.duration_secs.map(format_duration).unwrap_or_default();
                                    let has_art = track.has_artwork;
                                    let thumb = track.small_thumbnail_url();
                                    let ctx_item = track.clone();
                                    view! {
                                        <article
                                            id=format!("music-card-{id}")
                                            class="music-card"
                                            class:selected=move || {
                                                player.current.get().as_ref().map(|c| c.id.as_str()) == Some(id_sel.as_str())
                                                    || selected.get().as_deref() == Some(id_sel.as_str())
                                            }
                                            class:checked=move || selected_ids.get().contains(&id_card)
                                        >
                                            <label class="tile-select-control">
                                                <span class="visually-hidden">{move || tr("files.select_item")}</span>
                                                <input
                                                    type="checkbox"
                                                    aria-label=move || tr("files.select_item")
                                                    prop:checked=move || selected_ids.get().contains(&id_chk)
                                                    on:change=move |_| selected_ids.update(|ids| {
                                                        if !ids.insert(id_chg.clone()) {
                                                            ids.remove(&id_chg);
                                                        }
                                                    })
                                                />
                                            </label>
                                            <button
                                                type="button"
                                                class="music-card-cover"
                                                on:click=move |_| select_and_play.run(id_play.clone())
                                            >
                                                {if has_art {
                                                    view! { <img src=thumb alt="" loading="lazy" /> }.into_any()
                                                } else {
                                                    view! { <Icon kind="audio" /> }.into_any()
                                                }}
                                                <span class="tile-play"><Icon kind="play" /></span>
                                            </button>
                                            <div class="music-card-meta">
                                                <div class="tile-name-row">
                                                    <strong dir="auto">{track_display_title(&track)}</strong>
                                                    <NodeContextMenu
                                                        item=ctx_item
                                                        trash=false
                                                        open_context_id=open_context_id
                                                        on_open=open_cb
                                                        on_rename=rename_cb
                                                        on_move=move_cb
                                                        on_delete=delete_cb
                                                        on_versions=versions_cb
                                                        on_share=share_cb
                                                        on_comments=comments_cb
                                                        on_details=details_cb
                                                        on_reload=reload_cb
                                                    />
                                                </div>
                                                <span dir="auto">{artist} {if dur.is_empty() { String::new() } else { format!(" · {dur}") }}</span>
                                            </div>
                                        </article>
                                    }
                                }}
                            </For>
                        </div>
                    }
                >
                    <div class="table-scroll">
                        <table class="track-list">
                            <thead>
                                <tr>
                                    <th>
                                        <div class="row-name-cell">
                                            <SelectAllCheckbox items=display_tracks selected_ids=selected_ids testid="track-select-all" />
                                            <span>{move || tr("music.title_col")}</span>
                                        </div>
                                    </th>
                                    <th>{move || tr("music.artist")}</th>
                                    <th>{move || tr("music.album")}</th>
                                    <th>{move || tr("music.duration")}</th>
                                    <th>{move || tr("files.size")}</th>
                                    <th><span class="visually-hidden">{move || tr("files.actions")}</span></th>
                                </tr>
                            </thead>
                            <tbody>
                                <For
                                    each=move || display_tracks.get()
                                    key=|track| track.id.clone()
                                    let:track
                                >
                                    <TrackRow
                                        track=track
                                        selected=selected
                                        selected_ids=selected_ids
                                        open_context_id=open_context_id
                                        on_play=select_and_play
                                        on_open=open_cb
                                        on_rename=rename_cb
                                        on_move=move_cb
                                        on_delete=delete_cb
                                        on_versions=versions_cb
                                        on_share=share_cb
                                        on_comments=comments_cb
                                        on_details=details_cb
                                        on_reload=reload_cb
                                    />
                                </For>
                            </tbody>
                        </table>
                    </div>
                </Show>
            </Show>

            // Right-hand Now Playing card (matches music.png).
            // Review-fix round item 7: the `<audio>` element lives
            // HERE — directly in the aside, outside the per-track
            // closure, so it survives selecting another track; the
            // duplicate bottom mini-player is gone.
            <Show when=move || active_track().is_some() fallback=|| view! { <></> }>
                <aside class="player music-player-card" data-testid="music-player">
                    <audio
                        node_ref=player.audio_ref
                        preload="metadata"
                        data-testid="music-panel-audio"
                        src=move || player.current.get().map(|t| t.content_url("original")).unwrap_or_default()
                        on:loadedmetadata=move |_| {
                            if let Some(el) = player.audio_ref.get_untracked() {
                                let media: &web_sys::HtmlMediaElement = el.as_ref();
                                let dur = media.duration();
                                if dur.is_finite() && dur > 0.0 {
                                    player.duration.set(dur);
                                }
                                if let Some(seek_sec) = player.pending_seek.get_untracked() {
                                    player.pending_seek.set(None);
                                    media.set_current_time(seek_sec);
                                    player.current_time.set(seek_sec);
                                }
                                media.set_volume(player.volume.get_untracked());
                                media.set_muted(player.muted.get_untracked());
                                if player.is_playing.get_untracked() {
                                    let _ = media.play();
                                }
                            }
                        }
                        on:timeupdate=move |_| {
                            if let Some(el) = player.audio_ref.get_untracked() {
                                let media: &web_sys::HtmlMediaElement = el.as_ref();
                                player.current_time.set(media.current_time());
                            }
                        }
                        on:play=move |_| player.is_playing.set(true)
                        on:pause=move |_| player.is_playing.set(false)
                        on:error=move |_| player.playback_failed.set(true)
                        on:ended=move |_| {
                            if player.repeat.get_untracked() && player.queue.get_untracked().len() <= 1 {
                                player.seek_to(0.0);
                                if let Some(el) = player.audio_ref.get_untracked() {
                                    let media: &web_sys::HtmlMediaElement = el.as_ref();
                                    let _ = media.play();
                                }
                            } else {
                                player.next_track();
                            }
                        }
                    />
                    {move || active_track().map(|track| {
                        let track_id = track.id.clone();
                        let back_track_id = track.id.clone();
                        let track_id_playing = track_id.clone();
                        let track_id_seek = track_id.clone();
                        let track_id_cur = track_id.clone();
                        let track_id_dur = track_id.clone();
                        let track_id_wave = track_id.clone();
                        let track_play = track.clone();
                        let track_prev = track.clone();
                        let track_next = track.clone();
                        let artist = StoredValue::new(track.artist.clone().unwrap_or_default());
                        let has_art = track.has_artwork;
                        let cover = track.lightbox_url();
                        let is_fav = track.is_favorite;
                        let fav_id = track.id.clone();
                        let ctx_item = track.clone();
                        let info_item = StoredValue::new(track.clone());
                        let fallback_dur = track.duration_secs.unwrap_or(0.0);
                        let download_href = StoredValue::new(track.download_url("original"));

                        let is_current_track = move || {
                            player
                                .current
                                .get()
                                .as_ref()
                                .map(|c| c.id.as_str())
                                == Some(track_id_playing.as_str())
                        };
                        let is_this_playing = Signal::derive(move || player.is_playing.get() && is_current_track());

                        view! {
                            // FL-08: back clears the selection and
                            // returns focus to the originating card/row.
                            // The panel stays open while a track is
                            // playing — it is Now Playing, not a
                            // details modal.
                            <button
                                type="button"
                                class="btn btn-icon panel-back"
                                data-testid="music-player-back"
                                aria-label=move || tr("common.back")
                                title=move || tr("common.back")
                                on:click=move |_| {
                                    let back_id = back_track_id.clone();
                                    selected.set(None);
                                    focus_element_by_id(&format!("music-card-{back_id}"));
                                    focus_element_by_id(&format!("track-row-{back_id}"));
                                }
                            >
                                <Icon kind="chevron-left" />
                            </button>
                            <div class="music-cover-stage">
                                {if has_art {
                                    view! { <img class="music-cover-img" src=cover alt="" /> }.into_any()
                                } else {
                                    view! {
                                        <div class="music-cover-placeholder">
                                            <Icon kind="audio" />
                                        </div>
                                    }.into_any()
                                }}
                                <div class="music-cover-menu">
                                    <NodeContextMenu
                                        item=ctx_item
                                        trash=false
                                        open_context_id=open_context_id
                                        scope="panel"
                                        on_open=open_cb
                                        on_rename=rename_cb
                                        on_move=move_cb
                                        on_delete=delete_cb
                                        on_versions=versions_cb
                                        on_share=share_cb
                                        on_comments=comments_cb
                                        on_details=details_cb
                                        on_reload=reload_cb
                                    />
                                </div>
                            </div>

                            <div class="music-now-header">
                                <div class="music-now-titles">
                                    <p class="now-playing" dir="auto">{track_display_title(&track)}</p>
                                    <Show when=move || !artist.get_value().is_empty() fallback=|| view! { <></> }>
                                        <span class="hint" dir="auto">{move || artist.get_value()}</span>
                                    </Show>
                                </div>
                                <button
                                    type="button"
                                    class="btn btn-icon"
                                    class:fav-active=is_fav
                                    aria-label=move || tr(if is_fav { "files.favorite_remove" } else { "files.favorite_add" })
                                    title=move || tr(if is_fav { "files.favorite_remove" } else { "files.favorite_add" })
                                    on:click=move |_| {
                                        let id = fav_id.clone();
                                        spawn_local(async move {
                                            let res = if is_fav {
                                                remove_favorite(&id).await
                                            } else {
                                                add_favorite(&id).await
                                            };
                                            if res.is_ok() {
                                                reload_cb.run(());
                                            }
                                        });
                                    }
                                >
                                    <Icon kind=if is_fav { "heart-filled" } else { "heart" } />
                                </button>
                            </div>

                            // Review-fix round item 7: the "cannot
                            // play" notice shows ONLY when playback
                            // genuinely failed (a real `<audio>`
                            // error on the current track) — never
                            // while the file is playing.
                            <Show when=move || player.playback_failed.get() fallback=|| view! { <></> }>
                                <div class="music-fallback-notice">
                                    <p class="hint">{move || tr("music.cannot_play")}</p>
                                    <a class="btn" href=move || download_href.get_value() download>
                                        {move || tr("music.download_instead")}
                                    </a>
                                </div>
                            </Show>

                            <div class="music-seek-wrap">
                                <div class="music-progress-bars" aria-hidden="true">
                                    {(0..WAVEFORM_BAR_COUNT).map(|idx| {
                                        let track_id_bar = track_id_wave.clone();
                                        let height_pct = WAVEFORM_BAR_MIN_HEIGHT_PCT
                                            + ((idx * WAVEFORM_BAR_HEIGHT_STEP
                                                + WAVEFORM_BAR_HEIGHT_OFFSET)
                                                % WAVEFORM_BAR_HEIGHT_RANGE_PCT);
                                        let active_bar = move || {
                                            if player.current.get().as_ref().map(|c| c.id.as_str()) != Some(track_id_bar.as_str()) {
                                                return false;
                                            }
                                            let d = player.duration.get();
                                            let total = if d > 0.0 { d } else { fallback_dur };
                                            if total <= 0.0 {
                                                return false;
                                            }
                                            let ratio = (player.current_time.get() / total).clamp(0.0, 1.0);
                                            ((idx as f64) / WAVEFORM_BAR_COUNT as f64) <= ratio
                                        };
                                        view! {
                                            <span
                                                class="music-progress-bar"
                                                class:active=active_bar
                                                style=format!("height:{height_pct}%")
                                            />
                                        }
                                    }).collect_view()}
                                </div>
                                <input
                                    type="range"
                                    class="music-seek-slider"
                                    min="0"
                                    max=move || {
                                        let is_cur = player.current.get().as_ref().map(|c| c.id.as_str()) == Some(track_id_seek.as_str());
                                        let d = if is_cur { player.duration.get() } else { fallback_dur };
                                        if d > 0.0 { d } else { fallback_dur.max(1.0) }.to_string()
                                    }
                                    step=MUSIC_SEEK_STEP_SECS
                                    prop:value=move || {
                                        if player.current.get().as_ref().map(|c| c.id.as_str()) == Some(track_id_cur.as_str()) {
                                            player.current_time.get().to_string()
                                        } else {
                                            "0".to_string()
                                        }
                                    }
                                    aria-label=move || tr("music.seek")
                                    on:input={
                                        let play_target = track.clone();
                                        move |ev| {
                                            if let Ok(sec) = event_target_value(&ev).parse::<f64>() {
                                                if player.current.get_untracked().as_ref().map(|c| c.id.as_str()) != Some(play_target.id.as_str()) {
                                                    player.play_track_in_queue_seek(&play_target, display_tracks.get_untracked(), sec);
                                                } else {
                                                    player.seek_to(sec);
                                                }
                                            }
                                        }
                                    }
                                />
                                <div class="music-time-row">
                                    <span>{move || {
                                        if player.current.get().as_ref().map(|c| c.id.as_str()) == Some(track_id.as_str()) {
                                            format_duration(player.current_time.get())
                                        } else {
                                            format_duration(0.0)
                                        }
                                    }}</span>
                                    <span>
                                        {move || {
                                            let is_cur = player.current.get().as_ref().map(|c| c.id.as_str()) == Some(track_id_dur.as_str());
                                            let d = if is_cur { player.duration.get() } else { 0.0 };
                                            let total = if d > 0.0 { d } else { fallback_dur };
                                            format_duration(total)
                                        }}
                                    </span>
                                </div>
                            </div>

                            <div class="music-transport-controls">
                                <button
                                    type="button"
                                    class="btn btn-icon"
                                    class:active-toggle=move || player.shuffle.get()
                                    aria-label=move || tr("music.shuffle")
                                    aria-pressed=move || player.shuffle.get().to_string()
                                    on:click=move |_| player.shuffle.update(|s| *s = !*s)
                                >
                                    <Icon kind="shuffle" />
                                </button>
                                <button
                                    type="button"
                                    class="btn btn-icon"
                                    aria-label=move || tr("music.previous")
                                    on:click=move |_| {
                                        if player.queue.get_untracked().is_empty() {
                                            let list = display_tracks.get_untracked();
                                            let idx = list.iter().position(|t| t.id == track_prev.id).unwrap_or(0);
                                            player.queue.set(list);
                                            player.current_index.set(Some(idx));
                                        }
                                        player.prev_track();
                                    }
                                >
                                    <Icon kind="skip-back" />
                                </button>
                                <button
                                    type="button"
                                    class="btn music-play-circle"
                                    aria-label=move || tr(if is_this_playing.get() { "upload.pause" } else { "music.play" })
                                    on:click=move |_| player.play_track_or_toggle(track_play.clone(), display_tracks.get_untracked())
                                >
                                    {move || if is_this_playing.get() {
                                        view! { <Icon kind="pause" /> }.into_any()
                                    } else {
                                        view! { <Icon kind="play" /> }.into_any()
                                    }}
                                </button>
                                <button
                                    type="button"
                                    class="btn btn-icon"
                                    aria-label=move || tr("music.next")
                                    on:click=move |_| {
                                        if player.queue.get_untracked().is_empty() {
                                            let list = display_tracks.get_untracked();
                                            let idx = list.iter().position(|t| t.id == track_next.id).unwrap_or(0);
                                            player.queue.set(list);
                                            player.current_index.set(Some(idx));
                                        }
                                        player.next_track();
                                    }
                                >
                                    <Icon kind="skip-forward" />
                                </button>
                                <button
                                    type="button"
                                    class="btn btn-icon"
                                    class:active-toggle=move || player.repeat.get()
                                    aria-label=move || tr("music.repeat")
                                    aria-pressed=move || player.repeat.get().to_string()
                                    on:click=move |_| player.repeat.update(|r| *r = !*r)
                                >
                                    <Icon kind="repeat" />
                                </button>
                            </div>

                            <div class="music-volume-row">
                                <button
                                    type="button"
                                    class="btn btn-icon"
                                    aria-label=move || tr(if player.muted.get() { "music.unmute" } else { "music.mute" })
                                    on:click=move |_| player.toggle_mute()
                                >
                                    {move || if player.muted.get() || player.volume.get() <= VOLUME_MUTE_EPSILON {
                                        view! { <Icon kind="volume-mute" /> }.into_any()
                                    } else {
                                        view! { <Icon kind="volume" /> }.into_any()
                                    }}
                                </button>
                                <input
                                    type="range"
                                    class="music-volume-slider"
                                    min="0"
                                    max="1"
                                    step=MEDIA_VOLUME_STEP
                                    aria-label=move || tr("music.volume")
                                    prop:value=move || if player.muted.get() { "0".to_string() } else { player.volume.get().to_string() }
                                    on:input=move |ev| {
                                        if let Ok(v) = event_target_value(&ev).parse::<f64>() {
                                            player.set_volume(v);
                                        }
                                    }
                                />
                            </div>

                            <div class="track-info-accordion">
                                <button
                                    type="button"
                                    class="track-info-toggle"
                                    aria-expanded=move || track_info_open.get().to_string()
                                    on:click=move |_| track_info_open.update(|o| *o = !*o)
                                >
                                    <span class="track-info-label">
                                        <Icon kind="info" />
                                        <span>{move || tr("music.track_info")}</span>
                                    </span>
                                    <Icon kind=if track_info_open.get() { "chevron-up" } else { "chevron-down" } />
                                </button>
                                <Show when=move || track_info_open.get() fallback=|| view! { <></> }>
                                    <NodeInspectorTabs file=info_item.get_value() />
                                </Show>
                            </div>
                        }.into_any()
                    })}
                </aside>
            </Show>

            <MediaSelectionBar
                selected_ids=selected_ids
                items=display_tracks
                share_target=modals.share_target
                bulk_move_open=modals.bulk_move_open
                bulk_delete_open=modals.bulk_delete_open
                on_reload=reload_cb
            />

            <NodeDialogs
                modals=modals
                trash=false
                selected_ids=selected_ids
                items=display_tracks
                on_reload=reload_cb
            />
        </section>
    }
    .into_any()
}

#[component]
#[allow(clippy::too_many_arguments)]
fn TrackRow(
    track: FileItem,
    selected: RwSignal<Option<String>>,
    selected_ids: RwSignal<HashSet<String>>,
    open_context_id: RwSignal<Option<String>>,
    #[prop(into)] on_play: Callback<String>,
    #[prop(into)] on_open: Callback<FileItem>,
    #[prop(into)] on_rename: Callback<FileItem>,
    #[prop(into)] on_move: Callback<FileItem>,
    #[prop(into)] on_delete: Callback<FileItem>,
    #[prop(into)] on_versions: Callback<FileItem>,
    #[prop(into)] on_share: Callback<FileItem>,
    #[prop(into)] on_comments: Callback<FileItem>,
    #[prop(into)] on_details: Callback<FileItem>,
    #[prop(into)] on_reload: Callback<()>,
    /// Playlist views only: removes the track from the open
    /// playlist (review-fix round item 7). Absent in the library.
    #[prop(optional, into)]
    on_remove_from_playlist: Option<Callback<String>>,
) -> impl IntoView {
    let player = use_audio_player();
    let track_id = track.id.clone();
    let select_id = track_id.clone();
    let check_id = track_id.clone();
    let change_id = track_id.clone();
    let active_check_id = track_id.clone();
    let remove_id = track_id.clone();

    let is_selected = move || {
        player.current.get().as_ref().map(|c| c.id.as_str()) == Some(active_check_id.as_str())
            || selected.get().as_deref() == Some(track_id.as_str())
    };
    let duration = track
        .duration_secs
        .map(format_duration)
        .unwrap_or_else(|| "—".to_string());
    let artist = track.artist.clone().unwrap_or_default();
    let album = track.album.clone().unwrap_or_default();
    let size = format_size(track.size_bytes);
    let has_artwork = track.has_artwork;
    let thumb = track.small_thumbnail_url();
    let ctx_item = track.clone();
    let row_id = format!("track-row-{}", track.id);

    view! {
        <tr class:selected=is_selected id=row_id data-testid="track-row">
            <td>
                <div class="row-name-cell">
                    <label class="row-select-control">
                        <input
                            type="checkbox"
                            aria-label=move || tr("files.select_item")
                            prop:checked=move || selected_ids.get().contains(&check_id)
                            on:change=move |_| selected_ids.update(|ids| {
                                if !ids.insert(change_id.clone()) {
                                    ids.remove(&change_id);
                                }
                            })
                        />
                    </label>
                    <button
                        type="button"
                        class="track-thumb-btn"
                        data-testid="track-play"
                        aria-label=move || tr("music.play")
                        title=move || tr("music.play")
                        on:click=move |_| on_play.run(select_id.clone())
                    >
                        {if has_artwork {
                            view! { <img src=thumb alt="" width=THUMBNAIL_REFERENCE_PX.to_string() height=THUMBNAIL_REFERENCE_PX.to_string() /> }.into_any()
                        } else {
                            view! { <Icon kind="audio" /> }.into_any()
                        }}
                    </button>
                    <button
                        type="button"
                        class="btn btn-link track-title-text"
                        dir="auto"
                        title=track.name.clone()
                        on:click={
                            let sel_id = track.id.clone();
                            move |_| selected.set(Some(sel_id.clone()))
                        }
                    >{track_display_title(&track)}</button>
                </div>
            </td>
            <td dir="auto">{artist}</td>
            <td dir="auto">{album}</td>
            <td>{duration}</td>
            <td>{size}</td>
            // FL-45: the flex `.row-actions` class lives on a div
            // inside the cell, never on the `<td>` itself, so the
            // row divider spans the full table width.
            <td>
                <div class="row-actions">
                <Show when=move || on_remove_from_playlist.is_some() fallback=|| view! { <></> }>
                    <button
                        type="button"
                        class="btn btn-icon"
                        data-testid="playlist-remove-track"
                        aria-label=move || tr("music.playlist_remove_track")
                        title=move || tr("music.playlist_remove_track")
                        on:click={
                            let remove_id = remove_id.clone();
                            move |_| {
                                if let Some(cb) = on_remove_from_playlist {
                                    cb.run(remove_id.clone());
                                }
                            }
                        }
                    >
                        <Icon kind="close" />
                    </button>
                </Show>
                <NodeContextMenu
                    item=ctx_item
                    trash=false
                    open_context_id=open_context_id
                    on_open=on_open
                    on_rename=on_rename
                    on_move=on_move
                    on_delete=on_delete
                    on_versions=on_versions
                    on_share=on_share
                    on_comments=on_comments
                    on_details=on_details
                    on_reload=on_reload
                />
                </div>
            </td>
        </tr>
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::FileItem;

    fn track(id: &str, album: Option<&str>, artist: Option<&str>) -> FileItem {
        FileItem {
            id: id.to_string(),
            name: format!("{id}.mp3"),
            kind: "file".to_string(),
            album: album.map(str::to_string),
            artist: artist.map(str::to_string),
            ..Default::default()
        }
    }

    fn track_with_genre(id: &str, genre: Option<&str>) -> FileItem {
        FileItem {
            id: id.to_string(),
            name: format!("{id}.mp3"),
            kind: "file".to_string(),
            genre: genre.map(str::to_string),
            ..Default::default()
        }
    }

    #[test]
    fn groups_sort_alphabetically_with_unknown_last() {
        let tracks = vec![
            track("c", Some("Zebra"), Some("Zoe")),
            track("a", Some("Apple"), Some("Amy")),
            track("u", None, None),
            track("b", Some("apple"), Some("amy")),
        ];
        let albums = group_tracks(&tracks, GroupBy::Album);
        let names: Vec<_> = albums.iter().map(|(name, _)| name.as_deref()).collect();
        assert_eq!(
            names,
            vec![Some("Apple"), Some("apple"), Some("Zebra"), None]
        );
        let apple = &albums[0].1;
        assert_eq!(apple.len(), 1);
        assert_eq!(apple[0].id, "a");
        // The unknown group holds the untagged track and sorts last.
        assert_eq!(albums[3].1.len(), 1);
        assert_eq!(albums[3].1[0].id, "u");

        let artists = group_tracks(&tracks, GroupBy::Artist);
        let names: Vec<_> = artists.iter().map(|(name, _)| name.as_deref()).collect();
        assert_eq!(names, vec![Some("Amy"), Some("amy"), Some("Zoe"), None]);
    }

    #[test]
    fn blank_album_or_artist_counts_as_unknown() {
        let tracks = vec![
            track("a", Some("  "), Some("")),
            track("b", Some("Real"), Some("Real")),
        ];
        let albums = group_tracks(&tracks, GroupBy::Album);
        assert_eq!(albums.len(), 2);
        assert_eq!(albums[0].0.as_deref(), Some("Real"));
        assert_eq!(albums[1].0, None);
    }

    #[test]
    fn genre_groups_use_file_genre_with_unknown_last() {
        let tracks = vec![
            track_with_genre("a", Some("Rock")),
            track_with_genre("b", None),
            track_with_genre("c", Some("Jazz")),
        ];
        let genres = group_tracks(&tracks, GroupBy::Genre);
        let names: Vec<_> = genres.iter().map(|(name, _)| name.as_deref()).collect();
        assert_eq!(names, vec![Some("Jazz"), Some("Rock"), None]);
        assert_eq!(genres[2].1[0].id, "b");
    }
}
