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
//! locally for instant navigation and healed from the server path
//! (`GET /api/v1/nodes/{id}/path`, Phase 1 item 1.6) after each
//! navigation, so a stale local trail (e.g. after a page refresh
//! mid-tree) is corrected; a fresh page load starts at the root.
//!
//! Ownership note: row handlers each own a `Copy` `Callback<()>` handle
//! wrapping their own clone of the row's item, so no `move` closure
//! takes a value another handler still needs; the reload action is a
//! `Copy` `Callback<()>`.

use std::collections::HashSet;

use leptos::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::api::{
    ApiError, FileItem, add_favorite, create_folder, get_node_path, list_favorites, list_files,
    remove_favorite,
};
use crate::components::comments::CommentsPanel;
use crate::components::dialogs::{
    DeleteDialog, MoveDialog, RenameDialog, TrashRestoreButton, VersionsDialog,
};
use crate::components::icons::Icon;
use crate::components::lightbox::Lightbox;
use crate::components::share_dialog::ShareDialog;
use crate::components::upload_zone::UploadZone;
use crate::constants::THUMBNAIL_GRID_PX;
use crate::format::format_size;
use crate::i18n::{tr, tr_params};

/// Context supplied only by the Favorites route. It makes the shared
/// file actions remove a favorite in that view and add one elsewhere.
#[derive(Clone, Copy)]
struct FavoriteMode(bool);

/// Persist the file-view density independently of route state. The
/// preference is intentionally local: it is a presentation choice, not
/// account data that needs a server round trip.
fn stored_list_view() -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        web_sys::window()
            .and_then(|window| window.local_storage().ok().flatten())
            .and_then(|storage| storage.get_item("open-drive-file-view").ok().flatten())
            .as_deref()
            == Some("list")
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        false
    }
}

fn persist_list_view(list: bool) {
    #[cfg(target_arch = "wasm32")]
    if let Some(storage) =
        web_sys::window().and_then(|window| window.local_storage().ok().flatten())
    {
        let _ = storage.set_item("open-drive-file-view", if list { "list" } else { "grid" });
    }
    #[cfg(not(target_arch = "wasm32"))]
    let _ = list;
}

/// File browser. `category`: `""` (all files, D1), `"image"` or
/// `"audio"`. `trash`: render the trash view. `gallery`: grid + lightbox.
#[component]
pub fn FileBrowser(
    category: &'static str,
    trash: bool,
    gallery: bool,
    #[prop(optional)] favorites: bool,
) -> impl IntoView {
    if favorites {
        provide_context(FavoriteMode(true));
    }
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
    let view_list: RwSignal<bool> = RwSignal::new(stored_list_view());
    let filter: RwSignal<String> = RwSignal::new("all".to_string());
    let sort: RwSignal<String> = RwSignal::new("modified".to_string());
    let display_items: RwSignal<Vec<FileItem>> = RwSignal::new(Vec::new());
    // Selection belongs to the current listing, rather than an item card,
    // so it survives switching between grid and list views.
    let selected_ids: RwSignal<HashSet<String>> = RwSignal::new(HashSet::new());

    // View controls only transform records already returned by the real
    // listing endpoint; they never fabricate a category or sort result.
    Effect::new(move |_| {
        let filter_value = filter.get();
        let sort_value = sort.get();
        let mut visible = items.get();
        visible.retain(|item| match filter_value.as_str() {
            "folders" => item.is_folder(),
            "image" => item.is_image(),
            "video" => item.is_video(),
            "audio" => item.is_audio(),
            "documents" => {
                !item.is_folder() && !item.is_image() && !item.is_video() && !item.is_audio()
            }
            _ => true,
        });
        match sort_value.as_str() {
            "name" => visible.sort_by_cached_key(|item| item.name.to_lowercase()),
            "size" => visible.sort_by_key(|a| std::cmp::Reverse(a.size_bytes)),
            _ => visible.sort_by_key(|a| std::cmp::Reverse(a.updated_at)),
        }
        display_items.set(visible);
    });

    let category_filter = if category.is_empty() {
        None
    } else {
        Some(category)
    };

    // `Callback` (Copy, `Send + Sync`) so the `Show` children closures
    // that own the load-more button stay `Fn`: each handler owns a
    // `Copy` handle, not the loader itself. The sort control maps onto
    // the server `sort`/`order` params (Phase 1 item 1.5); the
    // client-side `Effect` above stays as a stable tiebreak for items
    // already loaded.
    let load_page: Callback<(Option<String>, bool)> =
        Callback::new(move |(token, reset): (Option<String>, bool)| {
            let parent = parent_id.get();
            let (sort_key, sort_order) = match sort.get().as_str() {
                "name" => (Some("name"), Some("asc")),
                "size" => (Some("size"), Some("desc")),
                _ => (Some("updated_at"), Some("desc")),
            };
            loading.set(true);
            spawn_local(async move {
                let result = if favorites {
                    list_favorites(token.as_deref()).await
                } else {
                    list_files(
                        parent.as_deref(),
                        category_filter,
                        trash,
                        token.as_deref(),
                        sort_key,
                        sort_order,
                    )
                    .await
                };
                match result {
                    Ok(list) => {
                        error.set(None);
                        next_token.set(list.next_page_token);
                        if reset {
                            items.set(list.items);
                            // A new folder, route or explicit refresh has a
                            // different listing context; selected ids from the
                            // prior result must not remain actionable.
                            selected_ids.set(HashSet::new());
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
        let folder_id = folder.id.clone();
        breadcrumbs.update(|crumbs| crumbs.push((folder.id.clone(), folder.name.clone())));
        parent_id.set(Some(folder.id));
        load_page.run((None, true));
        // Heal the locally built crumbs from the server path
        // (`GET /api/v1/nodes/{id}/path`): the first segment is the
        // root folder itself (named `Drive`), which the root button
        // already covers, so it is dropped. A failed fetch leaves the
        // local crumbs in place.
        spawn_local(async move {
            if let Ok(segments) = get_node_path(&folder_id).await {
                let crumbs: Vec<(String, String)> = segments
                    .into_iter()
                    .skip(1)
                    .map(|segment| (segment.id, segment.name))
                    .collect();
                breadcrumbs.set(crumbs);
            }
        });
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
    let apply_favorite_to_selection: Callback<bool> = Callback::new(move |remove: bool| {
        let ids: Vec<String> = selected_ids.get().into_iter().collect();
        if ids.is_empty() {
            return;
        }
        spawn_local(async move {
            // The server endpoints are idempotent. Running the requests one at
            // a time makes a partial failure harmless to retry, while the next
            // listing refresh remains the source of truth for the UI.
            for id in ids {
                let _ = if remove {
                    remove_favorite(&id).await
                } else {
                    add_favorite(&id).await
                };
            }
            selected_ids.set(HashSet::new());
            reload.run(());
        });
    });

    let title_key = if trash {
        "files.trash_title"
    } else if favorites {
        "files.favorites_title"
    } else if gallery || category == "image" {
        "images.title"
    } else {
        "files.title"
    };
    let subtitle_key = if trash {
        "files.trash_subtitle"
    } else if favorites {
        "files.favorites_subtitle"
    } else if gallery || category == "image" {
        "images.subtitle"
    } else {
        "files.subtitle"
    };

    view! {
        <section class="file-browser" aria-label=move || tr(title_key) data-testid="file-browser">
            <h1>{move || tr(title_key)}</h1>
            <p class="page-subtitle">{move || tr(subtitle_key)}</p>

            <Show when=move || !trash && !favorites fallback=|| view! { <></> }>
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

            <Show when=move || !trash && !gallery && !favorites fallback=|| view! { <></> }>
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
                <div class="file-toolbar" role="toolbar" aria-label=move || tr("files.actions")>
                    <div class="filter-chips">
                        <button type="button" class:chip-active=move || filter.get() == "all" on:click=move |_| filter.set("all".to_string())>{move || tr("files.filter_all")}</button>
                        <button type="button" class:chip-active=move || filter.get() == "folders" on:click=move |_| filter.set("folders".to_string())>{move || tr("files.filter_folders")}</button>
                        <button type="button" class:chip-active=move || filter.get() == "image" on:click=move |_| filter.set("image".to_string())>{move || tr("nav.images")}</button>
                        <button type="button" class:chip-active=move || filter.get() == "video" on:click=move |_| filter.set("video".to_string())>{move || tr("nav.videos")}</button>
                        <button type="button" class:chip-active=move || filter.get() == "audio" on:click=move |_| filter.set("audio".to_string())>{move || tr("nav.music")}</button>
                        <button type="button" class:chip-active=move || filter.get() == "documents" on:click=move |_| filter.set("documents".to_string())>{move || tr("files.filter_documents")}</button>
                    </div>
                    <label class="toolbar-sort">
                        <span class="visually-hidden">{move || tr("files.sort_modified")}</span>
                        <select prop:value=move || sort.get() on:change=move |ev| sort.set(event_target_value(&ev))>
                            <option value="modified">{move || tr("files.sort_modified")}</option>
                            <option value="name">{move || tr("files.sort_name")}</option>
                            <option value="size">{move || tr("files.sort_size")}</option>
                        </select>
                    </label>
                    <div class="view-toggle">
                        <button type="button" class:chip-active=move || !view_list.get() aria-label=move || tr("files.grid_view") on:click=move |_| { view_list.set(false); persist_list_view(false); }><Icon kind="grid" /></button>
                        <button type="button" class:chip-active=move || view_list.get() aria-label=move || tr("files.list_view") on:click=move |_| { view_list.set(true); persist_list_view(true); }><Icon kind="list" /></button>
                    </div>
                </div>
            </Show>

            <Show when=move || gallery fallback=|| view! { <></> }>
                <div class="media-toolbar" role="toolbar" aria-label=move || tr("files.actions")>
                    <label class="toolbar-sort">
                        <span class="visually-hidden">{move || tr("files.sort_modified")}</span>
                        <select prop:value=move || sort.get() on:change=move |ev| sort.set(event_target_value(&ev))>
                            <option value="modified">{move || tr("files.sort_modified")}</option>
                            <option value="name">{move || tr("files.sort_name")}</option>
                            <option value="size">{move || tr("files.sort_size")}</option>
                        </select>
                    </label>
                    <div class="view-toggle">
                        <button type="button" class:chip-active=move || !view_list.get() aria-label=move || tr("files.grid_view") on:click=move |_| { view_list.set(false); persist_list_view(false); }><Icon kind="grid" /></button>
                        <button type="button" class:chip-active=move || view_list.get() aria-label=move || tr("files.list_view") on:click=move |_| { view_list.set(true); persist_list_view(true); }><Icon kind="list" /></button>
                    </div>
                </div>
            </Show>

            <Show when=move || !trash && !selected_ids.get().is_empty() fallback=|| view! { <></> }>
                <div class="selection-toolbar" role="toolbar" aria-label=move || tr("files.actions")>
                    <span class="selection-count">
                        {move || tr_params(
                            "files.selected_items",
                            &[("count", &selected_ids.get().len().to_string())],
                        )}
                    </span>
                    <button
                        type="button"
                        class="btn"
                        on:click=move |_| apply_favorite_to_selection.run(favorites)
                    >
                        {move || tr(if favorites { "files.favorite_remove" } else { "files.favorite_add" })}
                    </button>
                    <button
                        type="button"
                        class="btn btn-link"
                        on:click=move |_| selected_ids.set(HashSet::new())
                    >{move || tr("files.clear_selection")}</button>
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
                <p>{move || tr(if trash { "files.trash_empty" } else if favorites { "files.favorites_empty" } else { "files.empty" })}</p>
            </Show>
            <Show when=move || error.get().is_some() fallback=|| view! { <></> }>
                <p class="error" role="alert">
                    {move || error.get().map(|err| err.message()).unwrap_or_default()}
                </p>
            </Show>

            <Show when=move || gallery fallback=move || view! {
                <Show when=move || trash || view_list.get() fallback=move || view! {
                    <FileGrid
                        items=display_items
                        trash=false
                        selected_ids=selected_ids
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
                        items=display_items
                        trash=trash
                        selectable=!trash
                        selected_ids=selected_ids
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
                <Show when=move || view_list.get() fallback=move || view! {
                    <GalleryGrid
                        items=display_items
                        selected_ids=selected_ids
                        on_open_lightbox=move |index: usize| lightbox_index.set(Some(index))
                    />
                }>
                    <FileTable
                        items=display_items
                        trash=false
                        selectable=true
                        selected_ids=selected_ids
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
                    let source_items = if gallery { display_items.get() } else { items.get() };
                    let images: Vec<FileItem> = source_items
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
    let favorite_mode = use_context::<FavoriteMode>().is_some_and(|mode| mode.0);
    // Save-as links use the download endpoint (always an attachment);
    // inline preview/playback elsewhere keeps `content_url`.
    let download_href = item.download_url("original");
    let compressed_href = item.download_url("compressed");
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
    let favorite_click = Callback::new({
        let item = item.clone();
        move |_| {
            let id = item.id.clone();
            spawn_local(async move {
                let result = if favorite_mode {
                    remove_favorite(&id).await
                } else {
                    add_favorite(&id).await
                };
                if result.is_ok() {
                    on_reload.run(());
                }
            });
        }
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
            <Show when=move || !is_folder fallback=|| view! { <></> }>
                <button
                    type="button"
                    class="btn btn-icon"
                    data-testid="file-favorite"
                    aria-label=move || tr(if favorite_mode { "files.favorite_remove" } else { "files.favorite_add" })
                    on:click=move |_| favorite_click.run(())
                >
                    <Icon kind="star" />
                </button>
            </Show>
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
    selected_ids: RwSignal<HashSet<String>>,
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
                    selected_ids=selected_ids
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
    selected_ids: RwSignal<HashSet<String>>,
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
    let selected_id_for_check = item.id.clone();
    let selected_id_for_change = item.id.clone();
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
            <label class="tile-select-control">
                <span class="visually-hidden">{move || tr("files.select_item")}</span>
                <input
                    type="checkbox"
                    aria-label=move || tr("files.select_item")
                    prop:checked=move || selected_ids.get().contains(&selected_id_for_check)
                    on:change=move |_| selected_ids.update(|ids| {
                        if !ids.insert(selected_id_for_change.clone()) {
                            ids.remove(&selected_id_for_change);
                        }
                    })
                />
            </label>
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
    selectable: bool,
    selected_ids: RwSignal<HashSet<String>>,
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
                        selectable=selectable
                        selected_ids=selected_ids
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
    selectable: bool,
    selected_ids: RwSignal<HashSet<String>>,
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
    let selected_id_for_check = item.id.clone();
    let selected_id_for_change = item.id.clone();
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
                <Show when=move || selectable fallback=|| view! { <></> }>
                    <label class="row-select-control">
                        <span class="visually-hidden">{move || tr("files.select_item")}</span>
                        <input
                            type="checkbox"
                            aria-label=move || tr("files.select_item")
                            prop:checked={
                                // Fresh clone per render: the row is built
                                // inside a `Show` closure that must stay
                                // `Fn`, so it cannot move the row id out.
                                let selected_id_for_check = selected_id_for_check.clone();
                                move || selected_ids.get().contains(&selected_id_for_check)
                            }
                            on:change={
                                let selected_id_for_change = selected_id_for_change.clone();
                                move |_| selected_ids.update(|ids| {
                                    if !ids.insert(selected_id_for_change.clone()) {
                                        ids.remove(&selected_id_for_change);
                                    }
                                })
                            }
                        />
                    </label>
                </Show>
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
    selected_ids: RwSignal<HashSet<String>>,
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
                    let selected_id_for_check = image.id.clone();
                    let selected_id_for_change = image.id.clone();
                    let dimensions = match (image.width, image.height) {
                        (Some(width), Some(height)) => format!("{width} × {height}"),
                        _ => String::new(),
                    };
                    let size = format_size(image.size_bytes);
                    let metadata = if dimensions.is_empty() {
                        size
                    } else {
                        format!("{dimensions} · {size}")
                    };
                    view! {
                        <article class="gallery-card">
                            <label class="gallery-select-control">
                                <span class="visually-hidden">{move || tr("files.select_item")}</span>
                                <input
                                    type="checkbox"
                                    aria-label=move || tr("files.select_item")
                                    prop:checked=move || selected_ids.get().contains(&selected_id_for_check)
                                    on:change=move |_| selected_ids.update(|ids| {
                                        if !ids.insert(selected_id_for_change.clone()) {
                                            ids.remove(&selected_id_for_change);
                                        }
                                    })
                                />
                            </label>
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
                                <small>{metadata}</small>
                            </button>
                        </article>
                    }
                }}
            </For>
        </div>
    }
}
