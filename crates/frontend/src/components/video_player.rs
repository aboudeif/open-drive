//! Videos view (`videos.png`, redesign §8):
//! - Format/favorite filter chips + grid/list toggle + sort
//! - 2-column video card grid (with poster thumbnail when available,
//!   centered play overlay, duration badge, checkbox, context menu)
//! - Right-side Video Player & Details/Activity/Comments panel over the
//!   Range-capable streaming endpoint (`GET /api/v1/files/{id}/content`)
//!   with `canPlayType()` probe & download fallback.

use std::collections::HashSet;

use leptos::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::spawn_local;

use crate::api::{FileItem, add_favorite, remove_favorite};
use crate::components::dialogs::{
    MediaSelectionBar, NodeDialogs, NodeInspectorTabs, NodeModalState,
};
use crate::components::file_browser::NodeContextMenu;
use crate::components::icons::Icon;
use crate::format::{format_duration, format_short_date_ms, format_size};
use crate::i18n::tr;

fn probe_video_element() -> Option<web_sys::HtmlVideoElement> {
    let document = web_sys::window()?.document()?;
    document
        .create_element("video")
        .ok()?
        .dyn_into::<web_sys::HtmlVideoElement>()
        .ok()
}

fn browser_can_play(mime: &str) -> bool {
    probe_video_element()
        .map(|probe| !probe.can_play_type(mime).is_empty())
        .unwrap_or(false)
}

fn video_format_bucket(item: &FileItem) -> &'static str {
    let mime = item.mime().to_ascii_lowercase();
    if mime.contains("mp4") {
        "mp4"
    } else if mime.contains("webm") {
        "webm"
    } else {
        "other"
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
    let display_videos: RwSignal<Vec<FileItem>> = RwSignal::new(Vec::new());
    let playable: RwSignal<Option<bool>> = RwSignal::new(None);
    let selected_ids: RwSignal<HashSet<String>> = RwSignal::new(HashSet::new());
    let open_context_id: RwSignal<Option<String>> = RwSignal::new(None);
    let playback_error: RwSignal<bool> = RwSignal::new(false);
    let retry_nonce: RwSignal<u32> = RwSignal::new(0);
    let modals = NodeModalState::new();

    let reload_cb: Callback<()> = on_reload.unwrap_or_else(|| Callback::new(|_| {}));

    Effect::new(move |_| {
        if let Some(id) = initial_selected.get() {
            selected.set(Some(id));
        }
    });

    Effect::new(move |_| {
        let id = selected.get();
        playable.set(None);
        playback_error.set(false);
        retry_nonce.set(0);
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

    Effect::new(move |_| {
        let f = filter.get();
        let mut entries = videos.get();
        entries.retain(|v| match f.as_str() {
            "favorites" => v.is_favorite,
            "mp4" | "webm" | "other" => video_format_bucket(v) == f.as_str(),
            _ => true,
        });
        match sort.get().as_str() {
            "name" => entries.sort_by_cached_key(|video| video.name.to_lowercase()),
            "size" => entries.sort_by_key(|a| std::cmp::Reverse(a.size_bytes)),
            _ => entries.sort_by_key(|a| std::cmp::Reverse(a.updated_at)),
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
                    <button type="button" class:chip-active=move || filter.get() == "mp4" on:click=move |_| filter.set("mp4".to_string())>"MP4"</button>
                    <button type="button" class:chip-active=move || filter.get() == "webm" on:click=move |_| filter.set("webm".to_string())>"WebM"</button>
                    <button type="button" class:chip-active=move || filter.get() == "other" on:click=move |_| filter.set("other".to_string())>{move || tr("files.filter_other")}</button>
                    <button type="button" class:chip-active=move || filter.get() == "favorites" on:click=move |_| filter.set("favorites".to_string())>
                        <Icon kind="star" />
                        <span>{move || tr("files.favorites_title")}</span>
                    </button>
                </div>
                <div class="toolbar-controls">
                    <div class="view-toggle">
                        <button type="button" class:chip-active=move || grid_view.get() aria-label=move || tr("files.grid_view") on:click=move |_| grid_view.set(true)><Icon kind="grid" /></button>
                        <button type="button" class:chip-active=move || !grid_view.get() aria-label=move || tr("files.list_view") on:click=move |_| grid_view.set(false)><Icon kind="list" /></button>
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
                                    <th>{move || tr("video.title_col")}</th>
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
                                let poster_url = StoredValue::new(
                                    video
                                        .thumbnail_url
                                        .as_ref()
                                        .map(|_| video.lightbox_url())
                                        .unwrap_or_default(),
                                );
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
                                        <div class="preview-title-block">
                                            <span class="type-badge type-video" aria-hidden="true">
                                                <Icon kind="video" />
                                            </span>
                                            <div>
                                                <p class="now-playing" dir="auto">{name}</p>
                                                <span class="hint">{sub}</span>
                                            </div>
                                        </div>
                                        <div class="preview-header-actions">
                                            <button
                                                type="button"
                                                class="btn btn-icon"
                                                aria-label=move || tr("files.share")
                                                on:click=move |_| modals.share_target.set(Some(share_item.clone()))
                                            >
                                                <Icon kind="share" />
                                            </button>
                                            <a class="btn btn-icon" href=download_href.clone() download aria-label=move || tr("files.download")>
                                                <Icon kind="download" />
                                            </a>
                                            <button
                                                type="button"
                                                class="btn btn-icon"
                                                class:fav-active=is_fav
                                                aria-label=move || tr(if is_fav { "files.favorite_remove" } else { "files.favorite_add" })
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
                                    <Show
                                        when=move || playable.get().is_some()
                                        fallback=|| view! { <p class="hint">{move || tr("common.loading")}</p> }
                                    >
                                        <Show
                                            when=move || playable.get() == Some(true) && !playback_error.get()
                                            fallback={
                                                let download_href = download_href.clone();
                                                move || {
                                                    let is_stream_err = playback_error.get();
                                                    view! {
                                                        <div class="video-fallback-box">
                                                            <p class="hint">
                                                                {move || tr(if is_stream_err { "video.playback_error" } else { "video.cannot_play" })}
                                                            </p>
                                                            <div class="fallback-actions">
                                                                <Show when=move || is_stream_err fallback=|| view! { <></> }>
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
                                                                </Show>
                                                                <a class="btn" href=download_href.clone() download>
                                                                    {move || tr("video.download_instead")}
                                                                </a>
                                                            </div>
                                                        </div>
                                                    }
                                                }
                                            }
                                        >
                                            <video
                                                controls
                                                preload="metadata"
                                                data-testid="video-element"
                                                poster=move || poster_url.get_value()
                                                src=move || {
                                                    let retry = retry_nonce.get();
                                                    let base = src.get_value();
                                                    if retry == 0 {
                                                        base
                                                    } else {
                                                        format!("{base}&retry={retry}")
                                                    }
                                                }
                                                on:error=move |_| playback_error.set(true)
                                            />
                                        </Show>
                                    </Show>
                                    <NodeInspectorTabs file=inspector_item />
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

    view! {
        <article class:selected=move || selected.get().as_deref() == Some(id.as_str()) class="video-card">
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
            <div class="tile-top-right">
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
            <button
                type="button"
                class="video-card-preview"
                on:click=move |_| selected.set(Some(select_id.clone()))
                aria-label=move || tr("video.play")
            >
                {if has_artwork {
                    view! { <img class="video-poster" src=thumb_url alt=alt loading="lazy" /> }.into_any()
                } else {
                    view! { <Icon kind="video" /> }.into_any()
                }}
                <span class="video-card-play"><Icon kind="play" /></span>
                {duration.map(|dur| view! {
                    <span class="tile-duration-badge">{dur}</span>
                })}
            </button>
            <div class="video-card-meta">
                <div class="tile-name-row">
                    <span class="type-badge type-video" aria-hidden="true"><Icon kind="video" /></span>
                    <strong dir="auto">{title}</strong>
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
    let playable = browser_can_play(&video.mime());
    let download_href = video.content_url("original");
    let ctx_item = video.clone();

    view! {
        <tr class:selected=is_selected data-testid="video-row">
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
                    <span dir="auto">{title}</span>
                </div>
            </td>
            <td>{duration}</td>
            <td>{size}</td>
            <td class="row-actions" style="opacity:1">
                <button type="button" class="btn" data-testid="video-play" on:click=select>
                    {move || tr("video.play")}
                </button>
                <Show when=move || !playable fallback=|| view! { <></> }>
                    <a class="btn" href=download_href.clone() download data-testid="video-download-fallback">
                        {move || tr("video.download_instead")}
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
            </td>
        </tr>
    }
}
