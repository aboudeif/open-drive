//! Videos view (`videos.png`, redesign §8):
//! - Classification filter chips + grid/list toggle + sort pill
//! - 2-column video card grid (with poster thumbnail when available
//!   — server thumbnail or a lazily captured frame, never only
//!   during playback — centered play overlay, duration badge,
//!   checkbox, context menu)
//! - Right-side custom Video Player & Details/Activity/Comments
//!   panel over the Range-capable streaming endpoint
//!   (`GET /api/v1/files/{id}/content`). Playback failure shows a
//!   fallback only on a real `<video>` error — never on a
//!   `canPlayType()` guess.

use std::collections::{HashMap, HashSet};

use leptos::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;
use wasm_bindgen_futures::spawn_local;

use crate::api::{
    ClassificationLists, FileItem, add_favorite, get_classifications, remove_favorite, sleep_ms,
};
use crate::click_outside::use_click_outside;
use crate::components::dialogs::{
    MediaSelectionBar, NodeDialogs, NodeInspectorTabs, NodeModalState,
};
use crate::components::file_browser::{NodeContextMenu, classification_default};
use crate::components::file_name::FileName;
use crate::components::icons::Icon;
use crate::components::select_all::SelectAllCheckbox;
use crate::components::sort_pill::SortPill;
use crate::constants::{
    MEDIA_VOLUME_STEP, PERCENT_SCALE, VIDEO_PLAYBACK_SPEEDS, VIDEO_POSTER_CAPTURE_FRACTION,
    VIDEO_POSTER_CAPTURE_TIME_SECS, VIDEO_POSTER_JPEG_QUALITY, VIDEO_SEEK_STEP_SECS,
};
use crate::dom::{flash_element_by_id, focus_element_by_id};
use crate::format::{format_duration, format_short_date_ms, format_size};
use crate::i18n::tr;

/// Poster attribute for the player `<video>` (FL-06, pure): the
/// server thumbnail when present, else a client-side session poster
/// captured from playback, else `None` — and `None` means the
/// attribute is OMITTED, never emitted as an empty `poster=""`.
pub fn poster_attr(server_thumbnail: Option<&str>, session_poster: Option<&str>) -> Option<String> {
    server_thumbnail
        .map(str::to_string)
        .or_else(|| session_poster.map(str::to_string))
}

/// Capture time for a client-side session poster (FL-06, pure):
/// 1 second in, or 10% of the duration when that is earlier.
/// Never t = 0: the first frame is often black.
pub fn poster_capture_time(duration_secs: f64) -> f64 {
    if !duration_secs.is_finite() || duration_secs <= 0.0 {
        return VIDEO_POSTER_CAPTURE_TIME_SECS;
    }
    VIDEO_POSTER_CAPTURE_TIME_SECS.min(duration_secs * VIDEO_POSTER_CAPTURE_FRACTION)
}

/// Capture the video's current frame to a JPEG data URL (FL-06).
/// `None` when the video has no decoded frame yet (zero size) or
/// the canvas is unavailable. The data URL lives only in the
/// session posters map — it is never uploaded or claimed to be a
/// server thumbnail.
fn capture_frame_as_poster(video: &web_sys::HtmlVideoElement) -> Option<String> {
    let width = video.video_width();
    let height = video.video_height();
    if width == 0 || height == 0 {
        return None;
    }
    let document = web_sys::window()?.document()?;
    let canvas = document
        .create_element("canvas")
        .ok()?
        .dyn_into::<web_sys::HtmlCanvasElement>()
        .ok()?;
    canvas.set_width(width);
    canvas.set_height(height);
    let context = canvas
        .get_context("2d")
        .ok()??
        .dyn_into::<web_sys::CanvasRenderingContext2d>()
        .ok()?;
    context
        .draw_image_with_html_video_element(video, 0.0, 0.0)
        .ok()?;
    canvas
        .to_data_url_with_type_and_encoder_options(
            "image/jpeg",
            &wasm_bindgen::JsValue::from_f64(VIDEO_POSTER_JPEG_QUALITY),
        )
        .ok()
}

/// Seek position as a percentage of the duration (pure): the
/// custom player's range input value.
pub fn seek_percent(current_secs: f64, duration_secs: f64) -> f64 {
    if !duration_secs.is_finite() || duration_secs <= 0.0 {
        0.0
    } else {
        (current_secs / duration_secs * PERCENT_SCALE).clamp(0.0, PERCENT_SCALE)
    }
}

/// Lazy tile poster capture (review-fix round item 3a): an
/// offscreen muted video that loads only when its tile scrolls
/// into view (IntersectionObserver), seeks to the poster capture
/// time on metadata load, and stores the captured JPEG frame in
/// `session_posters` — in-memory only, never uploaded. Tiles
/// without a server thumbnail get a poster without playing.
#[component]
fn TilePosterCapture(
    video: FileItem,
    session_posters: RwSignal<HashMap<String, String>>,
) -> impl IntoView {
    let video_id = video.id.clone();
    let src = video.content_url("original");
    let visible: RwSignal<bool> = RwSignal::new(false);
    let captured: RwSignal<bool> = RwSignal::new(false);
    let sentinel: NodeRef<leptos::html::Div> = NodeRef::new();
    let capture_ref: NodeRef<leptos::html::Video> = NodeRef::new();

    Effect::new(move |_| {
        let Some(element) = sentinel.get() else {
            return;
        };
        let closure = Closure::wrap(Box::new(
            move |entries: js_sys::Array, observer: web_sys::IntersectionObserver| {
                let mut intersecting = false;
                for entry in entries.iter() {
                    if let Ok(entry) = entry.dyn_into::<web_sys::IntersectionObserverEntry>()
                        && entry.is_intersecting()
                    {
                        intersecting = true;
                    }
                }
                if intersecting {
                    visible.set(true);
                    observer.disconnect();
                }
            },
        )
            as Box<dyn Fn(js_sys::Array, web_sys::IntersectionObserver)>);
        if let Ok(observer) = web_sys::IntersectionObserver::new(closure.as_ref().unchecked_ref()) {
            observer.observe(&element);
        }
        closure.forget();
    });

    view! {
        <div node_ref=sentinel class="tile-poster-sentinel" aria-hidden="true">
            <Show when=move || visible.get() fallback=|| view! { <></> }>
                <video
                    node_ref=capture_ref
                    class="tile-poster-capture"
                    preload="auto"
                    muted
                    playsinline
                    src=src.clone()
                    on:loadedmetadata=move |_| {
                        if let Some(video_el) = capture_ref.get() {
                            video_el.set_current_time(poster_capture_time(video_el.duration()));
                        }
                    }
                    on:seeked={
                        let video_id = video_id.clone();
                        move |_| {
                        if captured.get() {
                            return;
                        }
                        if let Some(video_el) = capture_ref.get()
                            && let Some(data_url) = capture_frame_as_poster(&video_el)
                        {
                            captured.set(true);
                            let id = video_id.clone();
                            session_posters.update(|posters| {
                                posters.entry(id).or_insert(data_url);
                            });
                        }
                        }
                    }
                />
            </Show>
        </div>
    }
}

/// The reference's custom video player (review-fix round item 5):
/// no native browser controls — play/pause, yellow seek bar with
/// current/total time, volume, a CC button that is honestly
/// disabled (this app has no captions), a settings menu with
/// playback speed only (a single source has no quality ladder),
/// and fullscreen. Playback failure is reported through
/// `on_error`; the panel shows the fallback only then — never on
/// a `canPlayType` guess.
#[component]
fn CustomVideoPlayer(
    src: Signal<String>,
    poster: Signal<Option<String>>,
    video_ref: NodeRef<leptos::html::Video>,
    #[prop(into)] on_error: Callback<()>,
    #[prop(into)] on_first_frame: Callback<()>,
) -> impl IntoView {
    let playing: RwSignal<bool> = RwSignal::new(false);
    let current_time: RwSignal<f64> = RwSignal::new(0.0);
    let duration: RwSignal<f64> = RwSignal::new(0.0);
    let volume: RwSignal<f64> = RwSignal::new(1.0);
    let muted: RwSignal<bool> = RwSignal::new(false);
    let speed: RwSignal<f64> = RwSignal::new(1.0);
    let settings_open: RwSignal<bool> = RwSignal::new(false);
    let wrapper_ref: NodeRef<leptos::html::Div> = NodeRef::new();
    use_click_outside(
        settings_open.into(),
        &[".custom-player-settings"],
        Callback::new(move |_| settings_open.set(false)),
    );

    let toggle_play = move |_| {
        if let Some(video) = video_ref.get() {
            if video.paused() {
                let _ = video.play();
            } else {
                let _ = video.pause();
            }
        }
    };

    view! {
        <div node_ref=wrapper_ref class="custom-video-player" data-testid="custom-video-player">
            <video
                node_ref=video_ref
                class="custom-video-element"
                preload="metadata"
                playsinline
                data-testid="video-element"
                poster=move || poster.get()
                src=move || src.get()
                on:click=toggle_play
                on:loadedmetadata=move |_| {
                    if let Some(video) = video_ref.get() {
                        duration.set(video.duration());
                    }
                }
                on:loadeddata=move |_| on_first_frame.run(())
                on:timeupdate=move |_| {
                    if let Some(video) = video_ref.get() {
                        current_time.set(video.current_time());
                    }
                }
                on:play=move |_| playing.set(true)
                on:pause=move |_| playing.set(false)
                on:ended=move |_| playing.set(false)
                on:error=move |_| on_error.run(())
                on:volumechange=move |_| {
                    if let Some(video) = video_ref.get() {
                        volume.set(video.volume());
                        muted.set(video.muted());
                    }
                }
            />
            <div class="custom-player-bar">
                <button
                    type="button"
                    class="btn btn-icon custom-player-play"
                    data-testid="custom-player-play"
                    aria-label=move || tr(if playing.get() { "video.pause" } else { "video.play" })
                    title=move || tr(if playing.get() { "video.pause" } else { "video.play" })
                    on:click=toggle_play
                >
                    <Icon kind=if playing.get() { "pause" } else { "play" } />
                </button>
                <span class="custom-player-time" aria-hidden="true">
                    {move || format!("{} / {}", format_duration(current_time.get()), format_duration(duration.get()))}
                </span>
                <input
                    type="range"
                    class="custom-player-seek"
                    data-testid="custom-player-seek"
                    min="0"
                    max=move || duration.get().max(0.0).to_string()
                    step=VIDEO_SEEK_STEP_SECS
                    aria-label=move || tr("video.seek")
                    prop:value=move || current_time.get().to_string()
                    style:background=move || format!(
                        "linear-gradient(to right, var(--color-accent) {}%, var(--color-border) {}%)",
                        seek_percent(current_time.get(), duration.get()),
                        seek_percent(current_time.get(), duration.get())
                    )
                    on:input=move |ev| {
                        if let Ok(value) = event_target_value(&ev).parse::<f64>() {
                            if let Some(video) = video_ref.get() {
                                video.set_current_time(value);
                            }
                            current_time.set(value);
                        }
                    }
                />
                <button
                    type="button"
                    class="btn btn-icon"
                    aria-label=move || tr(if muted.get() { "video.unmute" } else { "video.mute" })
                    title=move || tr(if muted.get() { "video.unmute" } else { "video.mute" })
                    on:click=move |_| {
                        if let Some(video) = video_ref.get() {
                            video.set_muted(!video.muted());
                        }
                    }
                >
                    <Icon kind=if muted.get() || volume.get() == 0.0 { "volume-mute" } else { "volume" } />
                </button>
                <input
                    type="range"
                    class="custom-player-volume"
                    min="0"
                    max="1"
                    step=MEDIA_VOLUME_STEP
                    aria-label=move || tr("video.volume")
                    prop:value=move || volume.get().to_string()
                    on:input=move |ev| {
                        if let Ok(value) = event_target_value(&ev).parse::<f64>() {
                            if let Some(video) = video_ref.get() {
                                video.set_volume(value);
                                video.set_muted(false);
                            }
                            volume.set(value);
                        }
                    }
                />
                <button
                    type="button"
                    class="btn btn-icon custom-player-cc"
                    disabled
                    title=move || tr("video.no_captions")
                    aria-label=move || tr("video.captions")
                >
                    <span aria-hidden="true">"CC"</span>
                </button>
                <div class="custom-player-settings">
                    <button
                        type="button"
                        class="btn btn-icon"
                        data-testid="custom-player-settings"
                        aria-label=move || tr("video.playback_speed")
                        title=move || tr("video.playback_speed")
                        aria-haspopup="true"
                        aria-expanded=move || settings_open.get().to_string()
                        on:click=move |_| settings_open.update(|o| *o = !*o)
                    >
                        <Icon kind="settings" />
                    </button>
                    <Show when=move || settings_open.get() fallback=|| view! { <></> }>
                        <div class="dropdown-menu custom-player-speed-menu" role="menu">
                            <For each=move || VIDEO_PLAYBACK_SPEEDS key=|speed| speed.to_string() let:option_speed>
                                {move || {
                                    let is_active = move || speed.get() == option_speed;
                                    view! {
                                        <button
                                            type="button"
                                            role="menuitemradio"
                                            aria-checked=is_active
                                            class:chip-active=is_active
                                            on:click=move |_| {
                                                speed.set(option_speed);
                                                if let Some(video) = video_ref.get() {
                                                    video.set_playback_rate(option_speed);
                                                }
                                                settings_open.set(false);
                                            }
                                        >
                                            <span>{format!("{option_speed}×")}</span>
                                            <Show when=is_active fallback=|| view! { <></> }>
                                                <Icon kind="check" />
                                            </Show>
                                        </button>
                                    }
                                }}
                            </For>
                        </div>
                    </Show>
                </div>
                <button
                    type="button"
                    class="btn btn-icon"
                    data-testid="custom-player-fullscreen"
                    aria-label=move || tr("video.fullscreen")
                    title=move || tr("video.fullscreen")
                    on:click=move |_| {
                        if let Some(wrapper) = wrapper_ref.get() {
                            let _ = wrapper.request_fullscreen();
                        }
                    }
                >
                    <Icon kind="maximize" />
                </button>
            </div>
        </div>
    }
}

/// Video gallery/list + right-hand player & inspector.
#[component]
pub fn VideoPlayer(
    videos: RwSignal<Vec<FileItem>>,
    #[prop(optional)] initial_selected: Signal<Option<String>>,
    #[prop(optional, into)] on_reload: Option<Callback<()>>,
) -> AnyView {
    let selected: RwSignal<Option<String>> = RwSignal::new(initial_selected.get_untracked());
    let grid_view: RwSignal<bool> = RwSignal::new(true);
    let filter: RwSignal<String> = RwSignal::new("all".to_string());
    let sort: RwSignal<String> = RwSignal::new("modified".to_string());
    let sort_asc: RwSignal<bool> = RwSignal::new(false);
    let display_videos: RwSignal<Vec<FileItem>> = RwSignal::new(Vec::new());
    let selected_ids: RwSignal<HashSet<String>> = RwSignal::new(HashSet::new());
    let open_context_id: RwSignal<Option<String>> = RwSignal::new(None);
    let playback_error: RwSignal<bool> = RwSignal::new(false);
    let retry_nonce: RwSignal<u32> = RwSignal::new(0);
    let modals = NodeModalState::new();
    // Review-fix round item 5: classification chips come from the
    // API (Movies, Clips, Recordings, Other) — never hardcoded
    // extension buckets; no Favorites chip (it duplicates the
    // sidebar Favorites view).
    let classifications: RwSignal<Option<ClassificationLists>> = RwSignal::new(None);
    spawn_local(async move {
        if let Ok(lists) = get_classifications().await {
            classifications.set(Some(lists));
        }
    });
    // FL-06: client-side session posters (video id → JPEG data URL)
    // captured from playback. Never uploaded, never presented as a
    // server thumbnail.
    let session_posters: RwSignal<HashMap<String, String>> = RwSignal::new(HashMap::new());
    let video_ref: NodeRef<leptos::html::Video> = NodeRef::new();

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

    // FL-06: capture a frame as the session poster once playback
    // reaches the capture time. Only for videos without a server
    // thumbnail (embedded cover art keeps its own poster path).
    let capture_session_poster: Callback<String> = Callback::new(move |video_id: String| {
        spawn_local(async move {
            let mut attempts = 0;
            loop {
                attempts += 1;
                if attempts > 100 {
                    return;
                }
                let Some(video) = video_ref.get() else {
                    return;
                };
                if video.paused() || video.ended() {
                    return;
                }
                let duration = video.duration();
                if duration.is_finite() && video.current_time() >= poster_capture_time(duration) {
                    break;
                }
                sleep_ms(100).await;
            }
            let Some(video) = video_ref.get() else {
                return;
            };
            if let Some(data_url) = capture_frame_as_poster(&video) {
                session_posters.update(|posters| {
                    posters.entry(video_id).or_insert(data_url);
                });
            }
        });
    });

    Effect::new(move |_| {
        if let Some(id) = initial_selected.get() {
            selected.set(Some(id));
        }
    });

    // FL-03: flash the `?select=` card/row once it is rendered
    // (the panel opens AND the card/row flashes).
    Effect::new(move |_| {
        let Some(id) = initial_selected.get() else {
            return;
        };
        if display_videos.get().iter().any(|video| video.id == id) {
            flash_element_by_id(&format!("video-card-{id}"));
            flash_element_by_id(&format!("video-row-{id}"));
        }
    });

    Effect::new(move |_| {
        let _ = selected.get();
        playback_error.set(false);
        retry_nonce.set(0);
    });

    Effect::new(move |_| {
        let f = filter.get();
        let s = sort.get();
        let asc = sort_asc.get();
        let mut entries = videos.get();
        // Classification filter: a null classification means the
        // server default ("Other" for videos).
        entries.retain(|v| {
            f == "all"
                || v.classification
                    .as_deref()
                    .unwrap_or_else(|| classification_default("videos"))
                    == f.as_str()
        });
        match s.as_str() {
            "name" => entries.sort_by_cached_key(|video| video.name.to_lowercase()),
            "size" => entries.sort_by_key(|a| a.size_bytes),
            "created" => entries.sort_by_key(|a| a.created_at),
            _ => entries.sort_by_key(|a| a.updated_at),
        }
        if !asc {
            entries.reverse();
        }
        if selected
            .get_untracked()
            .as_deref()
            .is_none_or(|id| !entries.iter().any(|v| v.id == id))
        {
            selected.set(entries.first().map(|v| v.id.clone()));
        }
        display_videos.set(entries);
    });

    let open_cb: Callback<FileItem> =
        Callback::new(move |file: FileItem| selected.set(Some(file.id)));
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

    view! {
        <section
            class="videos"
            class:has-panel=move || selected.get().is_some()
            aria-label=move || tr("video.title")
            on:click=move |_| open_context_id.set(None)
        >
            <div class="file-toolbar media-toolbar" role="toolbar" aria-label=move || tr("files.actions")>
                <div class="filter-chips">
                    <button type="button" class:chip-active=move || filter.get() == "all" on:click=move |_| filter.set("all".to_string())>
                        <Icon kind="video" />
                        <span>{move || format!("{} ({})", tr("files.filter_all"), videos.get().len())}</span>
                    </button>
                    <For each=move || classifications.get().map(|lists| lists.videos).unwrap_or_default() key=|label| label.clone() let:label>
                        {move || {
                            let label_for_click = label.clone();
                            let label_for_check = label.clone();
                            view! {
                                <button
                                    type="button"
                                    class:chip-active=move || filter.get() == label_for_check
                                    on:click=move |_| filter.set(label_for_click.clone())
                                >
                                    {label.clone()}
                                </button>
                            }
                        }}
                    </For>
                </div>
                <div class="toolbar-controls">
                    <SelectAllCheckbox items=display_videos selected_ids=selected_ids />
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

            <Show
                when=move || !display_videos.get().is_empty()
                fallback=|| view! {
                    <div class="empty-state-card">
                        <Icon kind="video" />
                        <p>{move || tr("video.empty")}</p>
                    </div>
                }
            >
                <Show when=move || grid_view.get() fallback=move || view! {
                    <div class="table-scroll">
                        <table class="video-list">
                            <thead>
                                <tr>
                                    <th>
                                        <SelectAllCheckbox items=display_videos selected_ids=selected_ids />
                                        {move || tr("video.title_col")}
                                    </th>
                                    <th>{move || tr("video.duration")}</th>
                                    <th>{move || tr("files.size")}</th>
                                    <th><span class="visually-hidden">{move || tr("files.actions")}</span></th>
                                </tr>
                            </thead>
                            <tbody>
                                <For each=move || display_videos.get() key=|video| video.id.clone() let:video>
                                    <VideoRow
                                        video=video
                                        selected=selected
                                        selected_ids=selected_ids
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
                                </For>
                            </tbody>
                        </table>
                    </div>
                }>
                    <VideoGrid
                        videos=display_videos
                        selected=selected
                        selected_ids=selected_ids
                        session_posters=session_posters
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
                </Show>
            </Show>

            <Show when=move || selected.get().is_some() fallback=|| view! { <></> }>
                <div class="player video-player-panel" data-testid="video-player">
                    {move || {
                        let id = selected.get().unwrap_or_default();
                        videos
                            .get()
                            .into_iter()
                            .find(|video| video.id == id)
                            .map(|video| {
                                let src = StoredValue::new(video.content_url("original"));
                                // FL-06: the poster is the server
                                // thumbnail (embedded cover art) when
                                // present, else the client-side session
                                // poster — and `None` omits the
                                // attribute entirely (never `poster=""`).
                                let server_poster = StoredValue::new(
                                    video
                                        .thumbnail_url
                                        .as_ref()
                                        .map(|_| video.lightbox_url()),
                                );
                                let poster_video_id = StoredValue::new(video.id.clone());
                                let has_server_thumb = video.thumbnail_url.is_some();
                                let capture_id = StoredValue::new(video.id.clone());
                                let panel_video_id = video.id.clone();
                                let name = video.name.clone();
                                let download_href = video.download_url("original");
                                let sub = format!("{} · {}", format_size(video.size_bytes), format_short_date_ms(video.updated_at));
                                let is_fav = video.is_favorite;
                                let fav_id = video.id.clone();
                                let share_item = video.clone();
                                let ctx_item = video.clone();
                                let inspector_item = video.clone();

                                view! {
                                    <div class="preview-header-bar">
                                        // FL-08: back clears the panel
                                        // and returns focus to the
                                        // originating card/row.
                                        <button
                                            type="button"
                                            class="btn btn-icon"
                                            data-testid="video-panel-back"
                                            aria-label=move || tr("common.back")
                                            title=move || tr("common.back")
                                            on:click={
                                                let panel_video_id = panel_video_id.clone();
                                                move |_| {
                                                let id = panel_video_id.clone();
                                                selected.set(None);
                                                focus_element_by_id(&format!("video-card-{id}"));
                                                focus_element_by_id(&format!("video-row-{id}"));
                                                }
                                            }
                                        >
                                            <Icon kind="chevron-left" />
                                        </button>
                                        <div class="preview-title-block">
                                            <span class="type-badge type-video" aria-hidden="true">
                                                <Icon kind="video" />
                                            </span>
                                            <div>
                                                <p class="now-playing" dir="auto"><FileName name=name.clone() /></p>
                                                <span class="hint">{sub.clone()}</span>
                                            </div>
                                        </div>
                                        <div class="preview-header-actions">
                                            <button
                                                type="button"
                                                class="btn btn-icon"
                                                aria-label=move || tr("files.share")
                                                title=move || tr("files.share")
                                                on:click={
                                                    let share_item = share_item.clone();
                                                    move |_| modals.share_target.set(Some(share_item.clone()))
                                                }
                                            >
                                                <Icon kind="share" />
                                            </button>
                                            <a class="btn btn-icon" href=download_href.clone() download aria-label=move || tr("files.download") title=move || tr("files.download")>
                                                <Icon kind="download" />
                                            </a>
                                            <button
                                                type="button"
                                                class="btn btn-icon"
                                                class:fav-active=is_fav
                                                aria-label=move || tr(if is_fav { "files.favorite_remove" } else { "files.favorite_add" })
                                                title=video.name.clone()
                                                on:click={
                                                    let fav_id = fav_id.clone();
                                                    move |_| {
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
                                                }
                                            >
                                                <Icon kind=if is_fav { "star-filled" } else { "star" } />
                                            </button>
                                            <NodeContextMenu
                                                item=ctx_item.clone()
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
                                    // Review-fix round item 5: the
                                    // custom player replaces native
                                    // controls. There is no
                                    // `canPlayType` probe any more —
                                    // the fallback shows only on a
                                    // real playback error.
                                    <Show
                                        when=move || !playback_error.get()
                                        fallback={
                                            let download_href = download_href.clone();
                                            move || {
                                                view! {
                                                    <div class="video-fallback-box">
                                                        <p class="hint">
                                                            {move || tr("video.playback_error")}
                                                        </p>
                                                        <div class="fallback-actions">
                                                            <button
                                                                type="button"
                                                                class="btn"
                                                                on:click=move |_| {
                                                                    playback_error.set(false);
                                                                    retry_nonce.update(|n| *n += 1);
                                                                }
                                                            >
                                                                <Icon kind="refresh" />
                                                                <span>{move || tr("upload.retry")}</span>
                                                            </button>
                                                            <a class="btn" href=download_href.clone() download>
                                                                {move || tr("video.download_instead")}
                                                            </a>
                                                        </div>
                                                    </div>
                                                }
                                            }
                                        }
                                    >
                                        <CustomVideoPlayer
                                            src=Signal::derive(move || {
                                                let retry = retry_nonce.get();
                                                let base = src.get_value();
                                                if retry == 0 {
                                                    base
                                                } else {
                                                    format!("{base}&retry={retry}")
                                                }
                                            })
                                            poster=Signal::derive(move || {
                                                poster_attr(
                                                    server_poster.get_value().as_deref(),
                                                    session_posters
                                                        .get()
                                                        .get(&poster_video_id.get_value())
                                                        .map(String::as_str),
                                                )
                                            })
                                            video_ref=video_ref
                                            on_error=Callback::new(move |_| playback_error.set(true))
                                            on_first_frame=Callback::new(move |_| {
                                                if !has_server_thumb {
                                                    capture_session_poster.run(capture_id.get_value());
                                                }
                                            })
                                        />
                                    </Show>
                                    <NodeInspectorTabs file=inspector_item.clone() />
                                }.into_any()
                            })
                    }}
                </div>
            </Show>

            <MediaSelectionBar
                selected_ids=selected_ids
                items=display_videos
                share_target=modals.share_target
                bulk_move_open=modals.bulk_move_open
                bulk_delete_open=modals.bulk_delete_open
                on_reload=reload_cb
            />

            <NodeDialogs
                modals=modals
                trash=false
                selected_ids=selected_ids
                items=display_videos
                on_reload=reload_cb
            />
        </section>
    }
    .into_any()
}

#[component]
#[allow(clippy::too_many_arguments)]
fn VideoGrid(
    videos: RwSignal<Vec<FileItem>>,
    selected: RwSignal<Option<String>>,
    selected_ids: RwSignal<HashSet<String>>,
    session_posters: RwSignal<HashMap<String, String>>,
    open_context_id: RwSignal<Option<String>>,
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
    view! {
        <div class="video-grid">
            <For each=move || videos.get() key=|video| video.id.clone() let:video>
                <VideoCard
                    video=video
                    selected=selected
                    selected_ids=selected_ids
                    session_posters=session_posters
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
            </For>
        </div>
    }
}

#[component]
#[allow(clippy::too_many_arguments)]
fn VideoCard(
    video: FileItem,
    selected: RwSignal<Option<String>>,
    selected_ids: RwSignal<HashSet<String>>,
    session_posters: RwSignal<HashMap<String, String>>,
    open_context_id: RwSignal<Option<String>>,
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
    let id = video.id.clone();
    let title = video.name.clone();
    let duration = video.duration_secs.map(format_duration);
    let size = format_size(video.size_bytes);
    let date = format_short_date_ms(video.updated_at);
    let select_id = id.clone();
    let check_id = id.clone();
    let change_id = id.clone();
    let has_artwork = video.has_artwork;
    let thumb_url = video.grid_thumbnail_url();
    let alt = video.name.clone();
    let ctx_item = video.clone();
    let card_dom_id = format!("video-card-{}", video.id);
    let session_posters_for_thumb = session_posters;
    let thumb_id = id.clone();
    let thumb_alt = alt.clone();
    let thumb_src = thumb_url.clone();
    // Review-fix round item 3a: tiles without a server thumbnail
    // capture a poster lazily, without playing.
    let capture_video = if has_artwork {
        None
    } else {
        Some(video.clone())
    };
    let has_capture = capture_video.is_some();

    view! {
        <article id=card_dom_id class:selected=move || selected.get().as_deref() == Some(id.as_str()) class="video-card">
            <Show when=move || has_capture fallback=|| view! { <></> }>
                {capture_video.clone().map(|capture_item| {
                    view! {
                        <TilePosterCapture
                            video=capture_item
                            session_posters=session_posters_for_thumb
                        />
                    }
                })}
            </Show>
            <label class="tile-select-control">
                <span class="visually-hidden">{move || tr("files.select_item")}</span>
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
                class="video-card-preview"
                on:click=move |_| selected.set(Some(select_id.clone()))
                aria-label=move || tr("video.play")
                title=alt.clone()
            >
                {move || {
                    // FL-06: a captured session poster shows on the
                    // card when the video has no server thumbnail.
                    if has_artwork {
                        view! { <img class="video-poster" src=thumb_src.clone() alt=thumb_alt.clone() loading="lazy" /> }.into_any()
                    } else if let Some(session_src) = session_posters_for_thumb.get().get(&thumb_id).cloned() {
                        view! { <img class="video-poster" src=session_src alt=thumb_alt.clone() loading="lazy" /> }.into_any()
                    } else {
                        view! { <Icon kind="video" /> }.into_any()
                    }
                }}
                <span class="video-card-play"><Icon kind="play" /></span>
                {duration.map(|dur| view! {
                    <span class="tile-duration-badge">{dur}</span>
                })}
            </button>
            <div class="video-card-meta">
                <div class="tile-name-row">
                    <span class="type-badge type-video" aria-hidden="true"><Icon kind="video" /></span>
                    <strong dir="auto"><FileName name=title /></strong>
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
                <span>{size} " · " {date}</span>
            </div>
        </article>
    }
}

#[component]
#[allow(clippy::too_many_arguments)]
fn VideoRow(
    video: FileItem,
    selected: RwSignal<Option<String>>,
    selected_ids: RwSignal<HashSet<String>>,
    open_context_id: RwSignal<Option<String>>,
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
    let video_id = video.id.clone();
    let select_id = video_id.clone();
    let check_id = video_id.clone();
    let change_id = video_id.clone();
    let is_selected = move || selected.get().as_deref() == Some(video_id.as_str());
    let select = move |_| selected.set(Some(select_id.clone()));
    let duration = video
        .duration_secs
        .map(format_duration)
        .unwrap_or_else(|| "—".to_string());
    let size = format_size(video.size_bytes);
    let title = video.name.clone();
    let ctx_item = video.clone();
    let row_dom_id = format!("video-row-{}", video.id);

    view! {
        <tr id=row_dom_id class:selected=is_selected data-testid="video-row">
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
                    <span dir="auto"><FileName name=title /></span>
                </div>
            </td>
            <td>{duration}</td>
            <td>{size}</td>
            <td>
                // FL-45: the flex `.row-actions` class sat directly
                // on the `<td>` (and an inline `opacity:1` pinned
                // the actions visible) — the `<div>` inside keeps
                // the cell full-width; FL-46 visibility is CSS-only.
                <div class="row-actions">
                <button type="button" class="btn" data-testid="video-play" on:click=select>
                    {move || tr("video.play")}
                </button>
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

    #[test]
    fn poster_omitted_when_no_thumbnail_and_no_session_poster() {
        assert_eq!(poster_attr(None, None), None);
        assert_eq!(
            poster_attr(Some("/api/v1/files/x/thumbnail?size=1280"), None),
            Some("/api/v1/files/x/thumbnail?size=1280".to_string())
        );
        // The server thumbnail wins over a session poster.
        assert_eq!(
            poster_attr(Some("server.jpg"), Some("data:image/jpeg;base64,AAA")),
            Some("server.jpg".to_string())
        );
        assert_eq!(
            poster_attr(None, Some("data:image/jpeg;base64,AAA")),
            Some("data:image/jpeg;base64,AAA".to_string())
        );
    }

    #[test]
    fn seek_percent_clamps_to_zero_and_hundred() {
        assert_eq!(seek_percent(5.0, 10.0), 50.0);
        assert_eq!(seek_percent(0.0, 10.0), 0.0);
        assert_eq!(seek_percent(20.0, 10.0), 100.0);
        assert_eq!(seek_percent(1.0, 0.0), 0.0);
        assert_eq!(seek_percent(1.0, f64::NAN), 0.0);
    }

    #[test]
    fn poster_capture_time_is_one_second_or_ten_percent() {
        assert_eq!(poster_capture_time(20.0), 1.0);
        assert_eq!(poster_capture_time(5.0), 0.5);
        assert_eq!(poster_capture_time(10.0), 1.0);
        assert_eq!(poster_capture_time(0.0), 1.0);
        assert_eq!(poster_capture_time(f64::NAN), 1.0);
    }
}
