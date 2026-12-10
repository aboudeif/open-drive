//! Music view (`music.png`, redesign §9):
//! - Global route-persistent `AudioPlayer` with queue, shuffle, repeat,
//!   previous/next, seek, and volume controls
//! - Track table (or grid) with artwork thumbnails, bidi title/artist/album,
//!   duration, size, selection checkboxes, context menus, and `canPlayType()`
//!   download fallback
//! - Right-side Now Playing card with artwork, waveform scrubber, queue
//!   controls, favorite button, and expandable Track Info.

use std::collections::HashSet;

use leptos::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::api::{FileItem, add_favorite, remove_favorite};
use crate::click_outside::use_click_outside;
use crate::components::dialogs::{
    MediaSelectionBar, NodeDialogs, NodeInspectorTabs, NodeModalState,
};
use crate::components::file_browser::NodeContextMenu;
use crate::components::file_name::FileName;
use crate::components::icons::Icon;
use crate::constants::{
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
}

/// Group tracks by album or artist (FL-28, pure, client-side only —
/// no Playlists/Genres data exists). Groups sort alphabetically by
/// the group name; tracks without the grouping tag go in the
/// `None` (unknown) group, which sorts LAST. The view renders the
/// unknown label from the locale (`music.unknown_album` /
/// `music.unknown_artist`).
pub fn group_tracks(tracks: &[FileItem], by: GroupBy) -> Vec<(Option<String>, Vec<FileItem>)> {
    let mut groups: Vec<(Option<String>, Vec<FileItem>)> = Vec::new();
    for track in tracks {
        let key = match by {
            GroupBy::Album => track.album.clone(),
            GroupBy::Artist => track.artist.clone(),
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

/// Global audio selection & queue state. The `<audio>` element lives once
/// in the app shell (`PersistentMusicPlayer`), so playback survives
/// route navigation while the app remains open.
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

/// Global persistent audio mini-player rendered once in the app shell.
#[component]
pub fn PersistentMusicPlayer() -> impl IntoView {
    let player = use_audio_player();

    view! {
        <Show when=move || player.current.get().is_some() fallback=|| view! { <></> }>
            <aside class="persistent-audio-player" data-testid="persistent-music-player">
                <div class="persistent-track-art">
                    {move || match player.current.get() {
                        Some(track) if track.has_artwork => {
                            let thumb = track.small_thumbnail_url();
                            view! { <img src=thumb alt="" /> }.into_any()
                        }
                        _ => view! { <Icon kind="audio" /> }.into_any(),
                    }}
                </div>
                <div class="persistent-track-meta">
                    <strong dir="auto">
                        {move || player.current.get().map(|t| t.track_title()).unwrap_or_default()}
                    </strong>
                    <span dir="auto">
                        {move || player.current.get().and_then(|t| t.artist).unwrap_or_default()}
                    </span>
                </div>
                <div class="persistent-controls">
                    <button type="button" class="btn btn-icon" aria-label=move || tr("music.previous") on:click=move |_| player.prev_track()>
                        <Icon kind="skip-back" />
                    </button>
                    <button type="button" class="btn btn-icon" aria-label=move || tr("music.next") on:click=move |_| player.next_track()>
                        <Icon kind="skip-forward" />
                    </button>
                </div>
                <audio
                    node_ref=player.audio_ref
                    controls
                    preload="metadata"
                    data-testid="persistent-audio-element"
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
                <button
                    type="button"
                    class="btn btn-icon"
                    aria-label=move || tr("common.close")
                    on:click=move |_| {
                        if let Some(el) = player.audio_ref.get_untracked() {
                            let media: &web_sys::HtmlMediaElement = el.as_ref();
                            let _ = media.pause();
                        }
                        player.is_playing.set(false);
                        player.current.set(None);
                    }
                >
                    <Icon kind="close" />
                </button>
            </aside>
        </Show>
    }
}

fn audio_format_bucket(item: &FileItem) -> &'static str {
    let mime = item.mime().to_ascii_lowercase();
    if mime.contains("mpeg") || mime.contains("mp3") {
        "mp3"
    } else if mime.contains("wav") {
        "wav"
    } else if mime.contains("flac") {
        "flac"
    } else if mime.contains("ogg") || mime.contains("opus") {
        "ogg"
    } else {
        "other"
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
    let grid_view: RwSignal<bool> = RwSignal::new(false);
    let display_tracks: RwSignal<Vec<FileItem>> = RwSignal::new(Vec::new());
    let selected_ids: RwSignal<HashSet<String>> = RwSignal::new(HashSet::new());
    let open_context_id: RwSignal<Option<String>> = RwSignal::new(None);
    let track_info_open: RwSignal<bool> = RwSignal::new(false);
    let modals = NodeModalState::new();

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

    Effect::new(move |_| {
        let f = filter.get();
        let mut list = tracks.get();
        list.retain(|t| match f.as_str() {
            "favorites" => t.is_favorite,
            "mp3" | "wav" | "flac" => audio_format_bucket(t) == f.as_str(),
            "other" => matches!(audio_format_bucket(t), "ogg" | "other"),
            _ => true,
        });
        match sort.get().as_str() {
            "name" => list.sort_by_cached_key(|t| t.track_title().to_lowercase()),
            "size" => list.sort_by_key(|t| std::cmp::Reverse(t.size_bytes)),
            _ => list.sort_by_key(|t| std::cmp::Reverse(t.updated_at)),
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
                        <span>{move || format!("{} ({})", tr("files.filter_all"), tracks.get().len())}</span>
                    </button>
                    // FL-28: Albums/Artists are CLIENT-SIDE groupings
                    // over the existing metadata. No Playlists/Genres
                    // chips — that data does not exist. There is no
                    // separate "Songs" chip: All IS the songs list.
                    <button type="button" class:chip-active=move || filter.get() == "albums" on:click=move |_| filter.set("albums".to_string())>
                        <Icon kind="folder" />
                        <span>{move || tr("music.albums")}</span>
                    </button>
                    <button type="button" class:chip-active=move || filter.get() == "artists" on:click=move |_| filter.set("artists".to_string())>
                        <Icon kind="audio" />
                        <span>{move || tr("music.artists")}</span>
                    </button>
                    <button type="button" class:chip-active=move || filter.get() == "mp3" on:click=move |_| filter.set("mp3".to_string())>{move || tr("format.mp3")}</button>
                    <button type="button" class:chip-active=move || filter.get() == "wav" on:click=move |_| filter.set("wav".to_string())>{move || tr("format.wav")}</button>
                    <button type="button" class:chip-active=move || filter.get() == "flac" on:click=move |_| filter.set("flac".to_string())>{move || tr("format.flac")}</button>
                    <button type="button" class:chip-active=move || filter.get() == "other" on:click=move |_| filter.set("other".to_string())>{move || tr("files.filter_other")}</button>
                    <button type="button" class:chip-active=move || filter.get() == "favorites" on:click=move |_| filter.set("favorites".to_string())>
                        <Icon kind="star" />
                        <span>{move || tr("files.favorites_title")}</span>
                    </button>
                </div>
                <div class="toolbar-controls">
                    <div class="view-toggle">
                        <button type="button" class:chip-active=move || grid_view.get() aria-label=move || tr("files.grid_view") title=move || tr("files.grid_view") on:click=move |_| grid_view.set(true)><Icon kind="grid" /></button>
                        <button type="button" class:chip-active=move || !grid_view.get() aria-label=move || tr("files.list_view") title=move || tr("files.list_view") on:click=move |_| grid_view.set(false)><Icon kind="list" /></button>
                    </div>
                    <label class="toolbar-sort">
                        <span class="visually-hidden">{move || tr("files.sort_modified")}</span>
                        <select prop:value=move || sort.get() on:change=move |ev| sort.set(event_target_value(&ev))>
                            <option value="modified">{move || tr("files.sort_modified")}</option>
                            <option value="name">{move || tr("files.sort_name")}</option>
                            <option value="size">{move || tr("files.sort_size")}</option>
                        </select>
                    </label>
                </div>
            </div>

            // FL-28: in Albums/Artists mode the tracks render as
            // grouped sections (one table per album/artist). The
            // grid/list toggle does not apply to grouped sections —
            // they always render as tables (the mockup's library
            // table). Group labels come from real tag data only.
            <Show
                when=move || (filter.get() == "albums" || filter.get() == "artists") && !display_tracks.get().is_empty()
                fallback=|| view! { <></> }
            >
                <div class="music-groups">
                    <For
                        each=move || match filter.get().as_str() {
                            "albums" => group_tracks(&display_tracks.get(), GroupBy::Album),
                            "artists" => group_tracks(&display_tracks.get(), GroupBy::Artist),
                            _ => Vec::new(),
                        }
                        key=|group| group.0.clone().unwrap_or_default()
                        let:group
                    >
                        {move || {
                            let tracks_in_group = group.1.clone();
                            let group_count = tracks_in_group.len();
                            let group_label = group.0.clone().unwrap_or_else(|| {
                                tr(if filter.get() == "albums" {
                                    "music.unknown_album"
                                } else {
                                    "music.unknown_artist"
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

            <Show
                when=move || !display_tracks.get().is_empty() && filter.get() != "albums" && filter.get() != "artists"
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
                                            <label class="row-select-control">
                                                <span class="visually-hidden">{move || tr("files.select_all")}</span>
                                                <input
                                                    type="checkbox"
                                                    aria-label=move || tr("files.select_all")
                                                    data-testid="track-select-all"
                                                    prop:checked=move || {
                                                        let tracks = display_tracks.get();
                                                        !tracks.is_empty()
                                                            && tracks.iter().all(|t| selected_ids.get().contains(&t.id))
                                                    }
                                                    on:change=move |_| {
                                                        let tracks = display_tracks.get();
                                                        let all_selected = !tracks.is_empty()
                                                            && tracks.iter().all(|t| selected_ids.get().contains(&t.id));
                                                        selected_ids.update(|ids| {
                                                            if all_selected {
                                                                for track in &tracks {
                                                                    ids.remove(&track.id);
                                                                }
                                                            } else {
                                                                for track in &tracks {
                                                                    ids.insert(track.id.clone());
                                                                }
                                                            }
                                                        });
                                                    }
                                                />
                                            </label>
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

            // Right-hand Now Playing card (matches music.png)
            <Show when=move || active_track().is_some() fallback=|| view! { <></> }>
                <aside class="player music-player-card" data-testid="music-player">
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
                        let playable = browser_can_play(&track.mime());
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
                                    <Icon kind=if is_fav { "star-filled" } else { "star" } />
                                </button>
                            </div>

                            <Show when=move || !playable fallback=|| view! { <></> }>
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
                                    step="0.5"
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
                                    step="0.05"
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

fn browser_can_play(mime: &str) -> bool {
    web_sys::HtmlAudioElement::new()
        .map(|probe| !probe.can_play_type(mime).is_empty())
        .unwrap_or(false)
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
) -> impl IntoView {
    let player = use_audio_player();
    let track_id = track.id.clone();
    let select_id = track_id.clone();
    let check_id = track_id.clone();
    let change_id = track_id.clone();
    let active_check_id = track_id.clone();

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
    let playable = browser_can_play(&track.mime());
    let download_href = track.content_url("original");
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
                <Show when=move || !playable fallback=|| view! { <></> }>
                    <a class="btn" href=download_href.clone() download data-testid="music-download-fallback">
                        {move || tr("music.download_instead")}
                    </a>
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
}
