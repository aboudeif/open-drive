//! File browser (doc 02 FR-F1, FR-F5–F8, FR-D1).
//!
//! Cursor pagination (FR-F8), breadcrumbs, rename/move/delete dialogs,
//! trash view with restore + permanent delete, versions, sharing and
//! comments. `category` filters the view (D1: Files = everything);
//! `gallery` renders the image grid + lightbox instead of the tile
//! grid. The Files page renders a GRID of tiles (Abdullah's 2026-12-09
//! feedback, point 1): folders show a folder icon, images their 256 px
//! thumbnail, videos a tile with a play overlay, other files a type
//! icon. File controls are icon buttons, hidden until the tile/row is
//! hovered or keyboard-focused within (point 2). Breadcrumbs are kept
//! locally: the server has no ancestor endpoint yet (NEED N2), so a
//! fresh page load starts at the root.
//!
//! Ownership note: row handlers each own a `Copy` `Callback<()>` handle
//! wrapping their own clone of the row's item, so no `move` closure
//! takes a value another handler still needs; the reload action is a
//! `Copy` `Callback<()>`.

use leptos::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::api::{ApiError, FileItem, create_folder, list_files};
use crate::components::comments::CommentsPanel;
use crate::components::dialogs::{
    DeleteDialog, MoveDialog, RenameDialog, TrashRestoreButton, VersionsDialog,
};
use crate::components::icons::Icon;
use crate::components::lightbox::Lightbox;
use crate::components::search::SearchBox;
use crate::components::share_dialog::ShareDialog;
use crate::components::upload_zone::UploadZone;
use crate::constants::THUMBNAIL_GRID_PX;
use crate::format::format_size;
use crate::i18n::{tr, tr_params};

/// File browser. `category`: `""` (all files, D1), `"image"` or
/// `"audio"`. `trash`: render the trash view. `gallery`: grid + lightbox.
#[component]
pub fn FileBrowser(category: &'static str, trash: bool, gallery: bool) -> impl IntoView {
    let parent_id: RwSignal<Option<String>> = RwSignal::new(None);
    let breadcrumbs: RwSignal<Vec<(String, String)>> = RwSignal::new(Vec::new());
    let items: RwSignal<Vec<FileItem>> = RwSignal::new(Vec::new());
    let next_token: RwSignal<Option<String>> = RwSignal::new(None);
    let loading: RwSignal<bool> = RwSignal::new(false);
    let error: RwSignal<Option<ApiError>> = RwSignal::new(None);
    let new_folder_name: RwSignal<String> = RwSignal::new(String::new());
    let show_new_folder: RwSignal<bool> = RwSignal::new(false);
    let rename_target: RwSignal<Option<FileItem>> = RwSignal::new(None);
    let move_target: RwSignal<Option<FileItem>> = RwSignal::new(None);
    let delete_target: RwSignal<Option<FileItem>> = RwSignal::new(None);
    let versions_target: RwSignal<Option<FileItem>> = RwSignal::new(None);
    let share_target: RwSignal<Option<FileItem>> = RwSignal::new(None);
    let comments_target: RwSignal<Option<FileItem>> = RwSignal::new(None);
    let lightbox_index: RwSignal<Option<usize>> = RwSignal::new(None);

    let category_filter = if category.is_empty() {
        None
    } else {
        Some(category)
    };

    // `Callback` (Copy, `Send + Sync`) so the `Show` children closures
    // that own the load-more button stay `Fn`: each handler owns a
    // `Copy` handle, not the loader itself.
    let load_page: Callback<(Option<String>, bool)> =
        Callback::new(move |(token, reset): (Option<String>, bool)| {
            let parent = parent_id.get();
            loading.set(true);
            spawn_local(async move {
                match list_files(parent.as_deref(), category_filter, trash, token.as_deref()).await
                {
                    Ok(list) => {
                        error.set(None);
                        next_token.set(list.next_page_token);
                        if reset {
                            items.set(list.items);
                        } else {
                            items.update(|current| current.extend(list.items));
                        }
                    }
                    Err(err) => error.set(Some(err)),
                }
                loading.set(false);
            });
        });
    load_page.run((None, true));
    // `Copy` reload handle for every dialog / upload callback.
    let reload: Callback<()> = Callback::new(move |_| load_page.run((None, true)));

    let open_folder = move |folder: FileItem| {
        breadcrumbs.update(|crumbs| crumbs.push((folder.id.clone(), folder.name.clone())));
        parent_id.set(Some(folder.id));
        load_page.run((None, true));
    };
    let go_crumb: Callback<usize> = Callback::new(move |position: usize| {
        let parent = {
            let mut crumbs = breadcrumbs.get();
            crumbs.truncate(position);
            let parent = crumbs.last().map(|(id, _)| id.clone());
            breadcrumbs.set(crumbs);
            parent
        };
        parent_id.set(parent);
        load_page.run((None, true));
    });
    let go_root = move |_| {
        breadcrumbs.set(Vec::new());
        parent_id.set(None);
        load_page.run((None, true));
    };

    // `Callback` (Copy, `Send + Sync`): the submit button sits inside
    // a `Show`, whose children closure must stay `Fn`, so the handler
    // owns a `Copy` handle rather than the closure itself.
    let create_folder_submit = Callback::new(move |_| {
        let name = new_folder_name.get();
        if name.trim().is_empty() {
            return;
        }
        let parent = parent_id.get();
        spawn_local(async move {
            match create_folder(&name, parent.as_deref()).await {
                Ok(_) => {
                    new_folder_name.set(String::new());
                    show_new_folder.set(false);
                    reload.run(());
                }
                Err(err) => error.set(Some(err)),
            }
        });
    });

    // The item-action callbacks are `Copy` `Callback`s (not plain
    // closures) because both the tile grid and the trash table take
    // them, and only one branch renders.
    let open_cb: Callback<FileItem> = Callback::new(open_folder);
    let rename_cb: Callback<FileItem> =
        Callback::new(move |file: FileItem| rename_target.set(Some(file)));
    let move_cb: Callback<FileItem> =
        Callback::new(move |file: FileItem| move_target.set(Some(file)));
    let delete_cb: Callback<FileItem> =
        Callback::new(move |file: FileItem| delete_target.set(Some(file)));
    let versions_cb: Callback<FileItem> =
        Callback::new(move |file: FileItem| versions_target.set(Some(file)));
    let share_cb: Callback<FileItem> =
        Callback::new(move |file: FileItem| share_target.set(Some(file)));
    let comments_cb: Callback<FileItem> =
        Callback::new(move |file: FileItem| comments_target.set(Some(file)));
    let reload_cb: Callback<()> = Callback::new(move |_| reload.run(()));

    let title_key = if trash {
        "files.trash_title"
    } else if gallery || category == "image" {
        "images.title"
    } else {
        "files.title"
    };

    view! {
        <section class="file-browser" aria-label=move || tr(title_key) data-testid="file-browser">
            <h1>{move || tr(title_key)}</h1>

            <SearchBox />

            <Show when=move || !trash fallback=|| view! { <></> }>
                <UploadZone
                    parent_id=parent_id
                    on_uploaded=move || reload.run(())
                />
            </Show>

            <nav class="breadcrumbs" aria-label=move || tr("files.breadcrumb_root")>
                <button type="button" class="btn btn-link" on:click=go_root>
                    {move || tr("files.breadcrumb_root")}
                </button>
                <For
                    each={move || breadcrumbs.get().into_iter().enumerate().map(|(position, crumb)| (position, crumb.1)).collect::<Vec<(usize, String)>>()}
                    key=|(position, _)| *position
                    let:crumb_item
                >
                    <span class="breadcrumb-sep">"/"</span>
                    <button
                        type="button"
                        class="btn btn-link"
                        on:click=move |_| go_crumb.run(crumb_item.0 + 1)
                    >{crumb_item.1.clone()}</button>
                </For>
            </nav>

            <Show when=move || !trash && !gallery fallback=|| view! { <></> }>
                <div class="browser-actions">
                    <button
                        type="button"
                        class="btn"
                        data-testid="new-folder-toggle"
                        on:click=move |_| show_new_folder.update(|show| *show = !*show)
                    >{move || tr("files.new_folder")}</button>
                    <Show when=move || show_new_folder.get() fallback=|| view! { <></> }>
                        <label class="form-field">
                            <span>{move || tr("files.folder_name")}</span>
                            <input
                                type="text"
                                data-testid="new-folder-input"
                                prop:value=move || new_folder_name.get()
                                on:input=move |ev| new_folder_name.set(event_target_value(&ev))
                            />
                        </label>
                        <button type="button" class="btn btn-primary" data-testid="new-folder-submit" on:click=move |_| create_folder_submit.run(())>
                            {move || tr("files.create")}
                        </button>
                    </Show>
                </div>
            </Show>

            <Show
                when=move || loading.get() && items.get().is_empty()
                fallback=|| view! { <></> }
            >
                <p>{move || tr("common.loading")}</p>
            </Show>
            <Show
                when=move || !loading.get() && items.get().is_empty()
                fallback=|| view! { <></> }
            >
                <p>{move || tr(if trash { "files.trash_empty" } else { "files.empty" })}</p>
            </Show>
            <Show when=move || error.get().is_some() fallback=|| view! { <></> }>
                <p class="error" role="alert">
                    {move || error.get().map(|err| tr(&err.locale_key())).unwrap_or_default()}
                </p>
            </Show>

            <Show when=move || gallery fallback=move || view! {
                <Show when=move || trash fallback=move || view! {
                    <FileGrid
                        items=items
                        trash=false
                        on_open=open_cb
                        on_rename=rename_cb
                        on_move=move_cb
                        on_delete=delete_cb
                        on_versions=versions_cb
                        on_share=share_cb
                        on_comments=comments_cb
                        on_reload=reload_cb
                    />
                }>
                    <FileTable
                        items=items
                        trash=true
                        on_open=open_cb
                        on_rename=rename_cb
                        on_move=move_cb
                        on_delete=delete_cb
                        on_versions=versions_cb
                        on_share=share_cb
                        on_comments=comments_cb
                        on_reload=reload_cb
                    />
                </Show>
            }>
                <GalleryGrid items=items on_open_lightbox=move |index: usize| lightbox_index.set(Some(index)) />
            </Show>

            <Show when=move || next_token.get().is_some() fallback=|| view! { <></> }>
                <button type="button" class="btn" data-testid="load-more" on:click=move |_| {
                    if let Some(token) = next_token.get() {
                        load_page.run((Some(token), false));
                    }
                }>
                    {move || tr("files.load_more")}
                </button>
            </Show>

            <Show when=move || rename_target.get().is_some() fallback=|| view! { <></> }>
                {move || rename_target.get().map(|file| view! {
                    <RenameDialog
                        file=file
                        on_close=move || rename_target.set(None)
                        on_renamed=move || reload.run(())
                    />
                })}
            </Show>
            <Show when=move || move_target.get().is_some() fallback=|| view! { <></> }>
                {move || move_target.get().map(|file| view! {
                    <MoveDialog
                        file=file
                        on_close=move || move_target.set(None)
                        on_moved=move || reload.run(())
                    />
                })}
            </Show>
            <Show when=move || delete_target.get().is_some() fallback=|| view! { <></> }>
                {move || delete_target.get().map(|file| view! {
                    <DeleteDialog
                        file=file
                        permanent=trash
                        on_close=move || delete_target.set(None)
                        on_deleted=move || reload.run(())
                    />
                })}
            </Show>
            <Show when=move || versions_target.get().is_some() fallback=|| view! { <></> }>
                {move || versions_target.get().map(|file| view! {
                    <VersionsDialog
                        file=file
                        on_close=move || versions_target.set(None)
                        on_restored=move || reload.run(())
                    />
                })}
            </Show>
            <Show when=move || share_target.get().is_some() fallback=|| view! { <></> }>
                {move || share_target.get().map(|file| view! {
                    <ShareDialog file=file on_close=move || share_target.set(None) />
                })}
            </Show>
            <Show when=move || comments_target.get().is_some() fallback=|| view! { <></> }>
                {move || comments_target.get().map(|file| view! {
                    <div class="comments-drawer">
                        <button type="button" class="btn" on:click=move |_| comments_target.set(None)>
                            {move || tr("common.close")}
                        </button>
                        <CommentsPanel file_id=file.id.clone() />
                    </div>
                })}
            </Show>
            <Show when=move || lightbox_index.get().is_some() fallback=|| view! { <></> }>
                {move || {
                    let index = lightbox_index.get().unwrap_or(0);
                    let images: Vec<FileItem> = items
                        .get()
                        .into_iter()
                        .filter(|item| item.is_image())
                        .collect();
                    let origin_id = images
                        .get(index)
                        .map(|image| format!("thumb-{}", image.id))
                        .unwrap_or_default();
                    view! {
                        <Lightbox
                            images=images
                            start_index=index
                            origin_id=origin_id
                            on_close=move || lightbox_index.set(None)
                        />
                    }
                }}
            </Show>
        </section>
    }
}

/// Compression report line (doc 02 FR-C9), shared by the tile grid
/// and the trash table: original → compressed (saving) · quality ·
/// mode. Renders nothing when the file has no compression report.
#[component]
fn CompressionInfoText(item: FileItem) -> impl IntoView {
    // Compression report parts (data only); the locale text is composed
    // inside a reactive closure below, so a language switch re-renders it.
    let compression_parts: Option<(String, String, String, String, String)> =
        item.compression.as_ref().map(|info| {
            let mode_key = match info.mode.as_deref() {
                Some("lossless") => "files.compression_lossless",
                Some("already_optimized") => "files.compression_already_optimized",
                _ => "files.compression_visually_lossless",
            };
            (
                format_size(info.original_size_bytes),
                format_size(
                    info.compressed_size_bytes
                        .unwrap_or(info.original_size_bytes),
                ),
                info.saving_percent
                    .map(|percent| format!("{percent:.0}%"))
                    .unwrap_or_default(),
                info.quality_label.clone().unwrap_or_default(),
                mode_key.to_string(),
            )
        });
    let compression_parts_for_when = compression_parts.clone();
    let compression_parts_for_text = compression_parts.clone();
    view! {
        <Show when={
            let parts = compression_parts_for_when.clone();
            move || parts.is_some()
        } fallback=|| view! { <></> }>
            <span class="compression-info">
                {let parts_source = compression_parts_for_text.clone(); move || {
                    let parts = parts_source.clone().unwrap_or_default();
                    tr_params(
                        "files.compression",
                        &[
                            ("original", &parts.0),
                            ("compressed", &parts.1),
                            ("saving", &parts.2),
                            ("quality", &parts.3),
                            ("mode", &tr(&parts.4)),
                        ],
                    )
                }}
            </span>
        </Show>
    }
}

/// Per-item actions, shared by the tile grid and the trash table.
/// Icon buttons only: each carries its text label as an `aria-label`,
/// and the parent tile/row reveals them on hover or `:focus-within`
/// (Abdullah's 2026-12-09 feedback, point 2). The buttons stay in the
/// tab order while visually hidden, so keyboard users reach them.
#[component]
#[allow(clippy::too_many_arguments)]
fn ItemActions(
    item: FileItem,
    trash: bool,
    #[prop(into)] on_rename: Callback<FileItem>,
    #[prop(into)] on_move: Callback<FileItem>,
    #[prop(into)] on_delete: Callback<FileItem>,
    #[prop(into)] on_versions: Callback<FileItem>,
    #[prop(into)] on_share: Callback<FileItem>,
    #[prop(into)] on_comments: Callback<FileItem>,
    #[prop(into)] on_reload: Callback<()>,
) -> impl IntoView {
    let is_folder = item.is_folder();
    let download_href = item.content_url("original");
    let compressed_href = item.content_url("compressed");
    let has_compressed = item
        .compression
        .as_ref()
        .and_then(|info| info.compressed_size_bytes)
        .is_some();
    let unread = item.unread_comment_count;
    // One `Callback<()>` per action, each owning its own clone of the
    // item, so the view's children closures stay `Fn` (and `Send +
    // Sync`). `Callback` is `Copy`, so every handler site owns a handle.
    let share_click = Callback::new({
        let item = item.clone();
        move |_| on_share.run(item.clone())
    });
    let comments_click = Callback::new({
        let item = item.clone();
        move |_| on_comments.run(item.clone())
    });
    let rename_click = Callback::new({
        let item = item.clone();
        move |_| on_rename.run(item.clone())
    });
    let move_click = Callback::new({
        let item = item.clone();
        move |_| on_move.run(item.clone())
    });
    let versions_click = Callback::new({
        let item = item.clone();
        move |_| on_versions.run(item.clone())
    });
    let delete_click = Callback::new({
        let item = item.clone();
        move |_| on_delete.run(item.clone())
    });
    // Clone for the trash view's restore button (borrowed, never moved,
    // by the `Show` children below).
    let restore_item = item.clone();

    view! {
        <Show when=move || !is_folder fallback=|| view! { <></> }>
            <a class="btn btn-icon" href=download_href.clone() data-testid="file-download" aria-label=move || tr("files.download") download>
                <Icon kind="download" />
            </a>
        </Show>
        <Show when=move || !is_folder && has_compressed fallback=|| view! { <></> }>
            <a class="btn btn-icon" href=compressed_href.clone() aria-label=move || tr("files.download_compressed") download>
                <Icon kind="download" />
            </a>
        </Show>
        <Show when=move || trash fallback=move || view! {
            <button type="button" class="btn btn-icon" data-testid="file-share" aria-label=move || tr("files.share") on:click=move |_| share_click.run(())>
                <Icon kind="share" />
            </button>
            <button type="button" class="btn btn-icon" data-testid="file-comments" aria-label=move || tr("files.comments") on:click=move |_| comments_click.run(())>
                <Icon kind="comments" />
                <Show when={move || unread > 0} fallback=|| view! { <></> }>
                    <span class="badge">{unread}</span>
                </Show>
            </button>
            <button type="button" class="btn btn-icon" data-testid="file-rename" aria-label=move || tr("files.rename") on:click=move |_| rename_click.run(())>
                <Icon kind="rename" />
            </button>
            <button type="button" class="btn btn-icon" data-testid="file-move" aria-label=move || tr("files.move") on:click=move |_| move_click.run(())>
                <Icon kind="move" />
            </button>
            <button type="button" class="btn btn-icon" data-testid="file-versions" aria-label=move || tr("files.versions") on:click=move |_| versions_click.run(())>
                <Icon kind="versions" />
            </button>
            <button type="button" class="btn btn-icon btn-danger" data-testid="file-delete" aria-label=move || tr("files.delete") on:click=move |_| delete_click.run(())>
                <Icon kind="delete" />
            </button>
        }>
            <TrashRestoreButton file=restore_item.clone() on_restored=move || on_reload.run(()) />
            <button type="button" class="btn btn-icon btn-danger" data-testid="file-delete-permanent" aria-label=move || tr("files.delete") on:click=move |_| delete_click.run(())>
                <Icon kind="delete" />
            </button>
        </Show>
    }
}

/// File tile grid (Files page). Folders open on click; files show a
/// thumbnail (images) or a type icon tile (video tiles carry a play
/// overlay). Every tile keeps the full per-file actions via
/// [`ItemActions`], keyboard-reachable (NFR-I1).
#[component]
#[allow(clippy::too_many_arguments)]
fn FileGrid(
    items: RwSignal<Vec<FileItem>>,
    trash: bool,
    #[prop(into)] on_open: Callback<FileItem>,
    #[prop(into)] on_rename: Callback<FileItem>,
    #[prop(into)] on_move: Callback<FileItem>,
    #[prop(into)] on_delete: Callback<FileItem>,
    #[prop(into)] on_versions: Callback<FileItem>,
    #[prop(into)] on_share: Callback<FileItem>,
    #[prop(into)] on_comments: Callback<FileItem>,
    #[prop(into)] on_reload: Callback<()>,
) -> impl IntoView {
    view! {
        <div class="file-grid" data-testid="file-grid">
            <For each=move || items.get() key=|item| item.id.clone() let:item>
                <FileTile
                    item=item
                    trash=trash
                    on_open=on_open
                    on_rename=on_rename
                    on_move=on_move
                    on_delete=on_delete
                    on_versions=on_versions
                    on_share=on_share
                    on_comments=on_comments
                    on_reload=on_reload
                />
            </For>
        </div>
    }
}

/// One file/folder tile. The preview area shows the folder icon, the
/// image thumbnail, or a type icon (videos get a play overlay); the
/// name, size and modified time sit below it, and the icon actions
/// reveal on hover / `:focus-within`.
#[component]
#[allow(clippy::too_many_arguments)]
fn FileTile(
    item: FileItem,
    trash: bool,
    #[prop(into)] on_open: Callback<FileItem>,
    #[prop(into)] on_rename: Callback<FileItem>,
    #[prop(into)] on_move: Callback<FileItem>,
    #[prop(into)] on_delete: Callback<FileItem>,
    #[prop(into)] on_versions: Callback<FileItem>,
    #[prop(into)] on_share: Callback<FileItem>,
    #[prop(into)] on_comments: Callback<FileItem>,
    #[prop(into)] on_reload: Callback<()>,
) -> impl IntoView {
    let is_folder = item.is_folder();
    let is_image = item.is_image();
    let is_video = item.is_video();
    let is_audio = item.is_audio();
    let mime_mismatch = item.mime_mismatch;
    let name_for_file = item.name.clone();
    let name_for_folder = item.name.clone();
    let updated_at = crate::format::format_timestamp_ms(item.updated_at);
    let size_text = format_size(item.size_bytes);
    let thumb_src = item.grid_thumbnail_url();
    let alt = item.name.clone();
    let open_click = Callback::new({
        let item = item.clone();
        move |_| on_open.run(item.clone())
    });
    // The compression line needs its own clone: the tile body below
    // moves the item into `ItemActions`.
    let compression_item = item.clone();
    // Preview, chosen once at setup (the type flags are plain bools
    // derived from the tile's item, not signals): folders open on
    // click, images show their thumbnail, videos a tile with a play
    // overlay, other files a type icon. A plain `if`/`else` keeps the
    // owned strings (thumbnail URL, name) out of nested `Show`
    // closures, which must stay `Fn`.
    let preview = if is_folder {
        let folder_name = name_for_folder.clone();
        view! {
            <button
                type="button"
                class="tile-preview tile-preview-folder"
                data-testid="folder-open"
                aria-label=folder_name
                on:click=move |_| open_click.run(())
            >
                <Icon kind="folder" />
            </button>
        }
        .into_any()
    } else if is_image {
        view! {
            <img
                class="tile-thumb"
                src=thumb_src
                alt=alt
                loading="lazy"
                width=THUMBNAIL_GRID_PX.to_string()
                height=THUMBNAIL_GRID_PX.to_string()
            />
        }
        .into_any()
    } else {
        let icon_kind = if is_video {
            "video"
        } else if is_audio {
            "audio"
        } else {
            "file"
        };
        view! {
            <div class="tile-preview" aria-hidden="true">
                <Icon kind=icon_kind />
                <Show when=move || is_video fallback=|| view! { <></> }>
                    <span class="tile-play"><Icon kind="play" /></span>
                </Show>
            </div>
        }
        .into_any()
    };
    view! {
        <article class="file-tile" data-testid="file-tile">
            {preview}
            <div class="tile-meta">
                <Show
                    when=move || is_folder
                    fallback={
                        let name_for_file = name_for_file.clone();
                        move || view! { <span class="file-name">{name_for_file.clone()}</span> }
                    }
                >
                    <button
                        type="button"
                        class="btn btn-link file-name"
                        on:click=move |_| open_click.run(())
                    >{name_for_folder.clone()}</button>
                </Show>
                <span class="tile-sub">{size_text} " · " {updated_at}</span>
                <Show when=move || mime_mismatch fallback=|| view! { <></> }>
                    <span class="warning" role="alert">{move || tr("files.mime_mismatch_warning")}</span>
                </Show>
                <CompressionInfoText item=compression_item.clone() />
            </div>
            <div class="tile-actions" aria-label=move || tr("files.actions")>
                <ItemActions
                    item=item
                    trash=trash
                    on_rename=on_rename
                    on_move=on_move
                    on_delete=on_delete
                    on_versions=on_versions
                    on_share=on_share
                    on_comments=on_comments
                    on_reload=on_reload
                />
            </div>
        </article>
    }
}

/// File table (trash view only) with per-row actions. The Files page
/// uses the tile grid ([`FileGrid`]) instead.
#[component]
#[allow(clippy::too_many_arguments)]
fn FileTable(
    items: RwSignal<Vec<FileItem>>,
    trash: bool,
    #[prop(into)] on_open: Callback<FileItem>,
    #[prop(into)] on_rename: Callback<FileItem>,
    #[prop(into)] on_move: Callback<FileItem>,
    #[prop(into)] on_delete: Callback<FileItem>,
    #[prop(into)] on_versions: Callback<FileItem>,
    #[prop(into)] on_share: Callback<FileItem>,
    #[prop(into)] on_comments: Callback<FileItem>,
    #[prop(into)] on_reload: Callback<()>,
) -> impl IntoView {
    view! {
        <table class="file-list" data-testid="file-list">
            <thead>
                <tr>
                    <th>{move || tr("files.name")}</th>
                    <th>{move || tr("files.size")}</th>
                    <th>{move || tr("files.modified")}</th>
                    <th><span class="visually-hidden">{move || tr("files.actions")}</span></th>
                </tr>
            </thead>
            <tbody>
                <For each=move || items.get() key=|item| item.id.clone() let:item>
                    <FileRow
                        item=item
                        trash=trash
                        on_open=on_open
                        on_rename=on_rename
                        on_move=on_move
                        on_delete=on_delete
                        on_versions=on_versions
                        on_share=on_share
                        on_comments=on_comments
                        on_reload=on_reload
                    />
                </For>
            </tbody>
        </table>
    }
}

/// One file/folder row (trash view). The name, size and modified cells
/// stay; the actions live in [`ItemActions`].
#[component]
#[allow(clippy::too_many_arguments)]
fn FileRow(
    item: FileItem,
    trash: bool,
    #[prop(into)] on_open: Callback<FileItem>,
    #[prop(into)] on_rename: Callback<FileItem>,
    #[prop(into)] on_move: Callback<FileItem>,
    #[prop(into)] on_delete: Callback<FileItem>,
    #[prop(into)] on_versions: Callback<FileItem>,
    #[prop(into)] on_share: Callback<FileItem>,
    #[prop(into)] on_comments: Callback<FileItem>,
    #[prop(into)] on_reload: Callback<()>,
) -> impl IntoView {
    let is_folder = item.is_folder();
    let mime_mismatch = item.mime_mismatch;
    let name_for_file = item.name.clone();
    let name_for_folder = item.name.clone();
    let updated_at = crate::format::format_timestamp_ms(item.updated_at);
    let size_text = format_size(item.size_bytes);
    let open_click = Callback::new({
        let item = item.clone();
        move |_| on_open.run(item.clone())
    });
    // The compression line needs its own clone: the row body below
    // moves the item into `ItemActions`.
    let compression_item = item.clone();

    view! {
        <tr data-testid="file-row">
            <td>
                <Show
                    when=move || is_folder
                    fallback={
                        // Fresh clone per render: the fallback closure
                        // must stay `Fn`, so it cannot move the row's
                        // name out of the view's children closure.
                        let name_for_file = name_for_file.clone();
                        move || view! { <span class="file-name">{name_for_file.clone()}</span> }
                    }
                >
                    <button
                        type="button"
                        class="btn btn-link file-name"
                        data-testid="folder-open"
                        on:click=move |_| open_click.run(())
                    >{name_for_folder.clone()}</button>
                </Show>
                <Show when=move || mime_mismatch fallback=|| view! { <></> }>
                    <span class="warning" role="alert">{move || tr("files.mime_mismatch_warning")}</span>
                </Show>
                <CompressionInfoText item=compression_item.clone() />
            </td>
            <td>{size_text}</td>
            <td>{updated_at}</td>
            <td class="row-actions">
                <ItemActions
                    item=item
                    trash=trash
                    on_rename=on_rename
                    on_move=on_move
                    on_delete=on_delete
                    on_versions=on_versions
                    on_share=on_share
                    on_comments=on_comments
                    on_reload=on_reload
                />
            </td>
        </tr>
    }
}

/// Image grid (gallery mode): lazy thumbnails, Enter/Space opens the
/// lightbox via the native button.
#[component]
fn GalleryGrid(
    items: RwSignal<Vec<FileItem>>,
    #[prop(into)] on_open_lightbox: Callback<usize>,
) -> impl IntoView {
    view! {
        <div class="gallery-grid" data-testid="gallery-grid">
            <For
                each={move || items.get().into_iter().filter(|item| item.is_image()).collect::<Vec<FileItem>>()}
                key=|image| image.id.clone()
                let:image
            >
                {move || {
                    let index = items
                        .get()
                        .into_iter()
                        .filter(|item| item.is_image())
                        .position(|candidate| candidate.id == image.id)
                        .unwrap_or(0);
                    let thumb_id = format!("thumb-{}", image.id);
                    let thumb_src = image.grid_thumbnail_url();
                    let alt = image.name.clone();
                    view! {
                        <button
                            type="button"
                            class="thumb"
                            id=thumb_id
                            data-testid="gallery-thumb"
                            aria-label=move || tr("images.open_lightbox")
                            on:click=move |_| on_open_lightbox.run(index)
                        >
                            <img src=thumb_src alt=alt loading="lazy" width=THUMBNAIL_GRID_PX.to_string() height=THUMBNAIL_GRID_PX.to_string() />
                            <span>{image.name.clone()}</span>
                        </button>
                    }
                }}
            </For>
        </div>
    }
}
