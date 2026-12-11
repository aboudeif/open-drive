//! Specialized Images view (`images.png`, redesign §7):
//! - Header with Upload Images & + Add actions
//! - Format/favorite filter chips + sort + grid/list toggle
//! - Split layout: image gallery grid on the left, live preview &
//!   Details / Activity / Comments inspector panel on the right
//! - Full keyboard-accessible Lightbox + bulk selection toolbar.

use std::collections::HashSet;

use leptos::prelude::*;
use leptos_router::hooks::use_location;
use wasm_bindgen_futures::spawn_local;
use web_sys::HtmlInputElement;

use crate::api::{
    ApiError, ClassificationLists, FileItem, add_favorite, get_classifications, list_files_all,
    remove_favorite, sleep_ms,
};
use crate::click_outside::use_click_outside;
use crate::components::dialogs::{
    MediaSelectionBar, NodeDialogs, NodeInspectorTabs, NodeModalState,
};
use crate::components::file_browser::{NodeContextMenu, classification_default};
use crate::components::file_name::FileName;
use crate::components::icons::Icon;
use crate::components::lightbox::Lightbox;
use crate::components::nav::use_storage_refresh;
use crate::components::select_all::SelectAllCheckbox;
use crate::components::sort_pill::SortPill;
use crate::components::upload_zone::{enqueue_files_to_store, use_uploads};
use crate::constants::{
    THUMBNAIL_GRID_PX, THUMBNAIL_LIGHTBOX_PX, THUMBNAIL_POLL_INTERVAL_MS,
    THUMBNAIL_POLL_MAX_ATTEMPTS,
};
use crate::dom::{flash_element_by_id, focus_element_by_id, select_param};
use crate::format::{format_short_date_ms, format_size};
use crate::i18n::tr;

#[component]
pub fn ImagesPage() -> AnyView {
    let location = use_location();
    let upload_store = use_uploads();
    let storage_refresh = use_storage_refresh();

    let images: RwSignal<Vec<FileItem>> = RwSignal::new(Vec::new());
    let display_images: RwSignal<Vec<FileItem>> = RwSignal::new(Vec::new());
    let next_token: RwSignal<Option<String>> = RwSignal::new(None);
    let loading: RwSignal<bool> = RwSignal::new(false);
    let error: RwSignal<Option<ApiError>> = RwSignal::new(None);

    let filter: RwSignal<String> = RwSignal::new("all".to_string());
    let sort: RwSignal<String> = RwSignal::new("modified".to_string());
    let sort_asc: RwSignal<bool> = RwSignal::new(false);
    let view_list: RwSignal<bool> = RwSignal::new(false);
    let selected_ids: RwSignal<HashSet<String>> = RwSignal::new(HashSet::new());
    let active_id: RwSignal<Option<String>> = RwSignal::new(None);
    let open_context_id: RwSignal<Option<String>> = RwSignal::new(None);
    let add_menu_open: RwSignal<bool> = RwSignal::new(false);
    // Review-fix round item 2: classification chips come from the
    // API (Photos, Screenshots, Wallpapers, Designs, Others) — never
    // hardcoded extension buckets.
    let classifications: RwSignal<Option<ClassificationLists>> = RwSignal::new(None);
    spawn_local(async move {
        if let Ok(lists) = get_classifications().await {
            classifications.set(Some(lists));
        }
    });

    let lightbox_index: RwSignal<Option<usize>> = RwSignal::new(None);
    let modals = NodeModalState::new();
    let preview_failed: RwSignal<bool> = RwSignal::new(false);
    let preview_zoom: RwSignal<bool> = RwSignal::new(false);
    let preview_retry: RwSignal<u32> = RwSignal::new(0);

    let upload_input_ref: NodeRef<leptos::html::Input> = NodeRef::new();

    Effect::new(move |_| {
        let f = filter.get();
        let s = sort.get();
        let asc = sort_asc.get();
        let mut list = images.get();
        // Classification filter: a null classification means the
        // server default ("Others" for images).
        list.retain(|item| {
            f == "all"
                || item
                    .classification
                    .as_deref()
                    .unwrap_or_else(|| classification_default("images"))
                    == f.as_str()
        });
        // Review-fix round item 1: pending thumbnails stay out of
        // the gallery until ready; failed ones still render.
        list.retain(|item| !item.thumbnail_pending());
        match s.as_str() {
            "name" => list.sort_by_cached_key(|i| i.name.to_lowercase()),
            "size" => list.sort_by_key(|i| i.size_bytes),
            "created" => list.sort_by_key(|i| i.created_at),
            _ => list.sort_by_key(|i| i.updated_at),
        }
        if !asc {
            list.reverse();
        }
        if active_id
            .get_untracked()
            .as_deref()
            .is_none_or(|id| !list.iter().any(|i| i.id == id))
        {
            active_id.set(list.first().map(|i| i.id.clone()));
            preview_failed.set(false);
            preview_retry.set(0);
        }
        display_images.set(list);
    });

    let load_page: Callback<(Option<String>, bool)> =
        Callback::new(move |(token, reset): (Option<String>, bool)| {
            let sort_key = match sort.get().as_str() {
                "name" => Some("name"),
                "size" => Some("size"),
                "created" => Some("created_at"),
                _ => Some("updated_at"),
            };
            let sort_order = Some(if sort_asc.get() { "asc" } else { "desc" });
            loading.set(true);
            spawn_local(async move {
                match list_files_all(Some("image"), token.as_deref(), sort_key, sort_order).await {
                    Ok(list) => {
                        error.set(None);
                        next_token.set(list.next_page_token);
                        if reset {
                            images.set(list.items);
                            selected_ids.set(HashSet::new());
                        } else {
                            images.update(|current| current.extend(list.items));
                        }
                    }
                    Err(err) => error.set(Some(err)),
                }
                loading.set(false);
            });
        });

    load_page.run((None, true));
    let reload: Callback<()> = Callback::new(move |_| {
        load_page.run((None, true));
        if let Some(refresh) = storage_refresh {
            refresh.0.update(|n| *n += 1);
        }
    });

    // Review-fix round item 1: bounded re-listing while any loaded
    // image waits for its thumbnail (same cadence as FileBrowser).
    let thumbnail_poll_attempts: RwSignal<u32> = RwSignal::new(0);
    let thumbnail_poll_scheduled: RwSignal<bool> = RwSignal::new(false);
    Effect::new(move |_| {
        let list = images.get();
        let has_pending = list.iter().any(|item| item.thumbnail_pending());
        if !has_pending {
            thumbnail_poll_attempts.set(0);
            return;
        }
        if thumbnail_poll_attempts.get() >= THUMBNAIL_POLL_MAX_ATTEMPTS
            || thumbnail_poll_scheduled.get()
        {
            return;
        }
        thumbnail_poll_scheduled.set(true);
        let load_page = load_page;
        spawn_local(async move {
            sleep_ms(THUMBNAIL_POLL_INTERVAL_MS).await;
            thumbnail_poll_scheduled.set(false);
            thumbnail_poll_attempts.update(|n| *n += 1);
            load_page.run((None, true));
        });
    });

    // Respect `?select=<id>` from Search or Activity.
    Effect::new(move |_| {
        let search_str = location.search.get();
        if let Some(id) = select_param(&search_str) {
            active_id.set(Some(id));
            preview_failed.set(false);
            preview_retry.set(0);
        }
    });

    // FL-03: the preview panel opens AND the originating card/row
    // flashes once it is rendered.
    Effect::new(move |_| {
        let Some(id) = select_param(&location.search.get()) else {
            return;
        };
        if display_images.get().iter().any(|img| img.id == id) {
            flash_element_by_id(&format!("thumb-{id}"));
            flash_element_by_id(&format!("item-{id}"));
        }
    });

    // FL-51: the Add menu and the context menu also close when
    // clicking anywhere outside them (the section `on:click` only
    // covers clicks inside the section).
    use_click_outside(
        add_menu_open.into(),
        &[".add-dropdown-wrap"],
        Callback::new(move |_| add_menu_open.set(false)),
    );
    let context_menu_open: Signal<bool> = Signal::derive(move || open_context_id.get().is_some());
    use_click_outside(
        context_menu_open,
        &[".context-menu-wrap"],
        Callback::new(move |_| open_context_id.set(None)),
    );

    let on_upload_pick = move |ev: leptos::ev::Event| {
        let input = leptos::prelude::event_target::<HtmlInputElement>(&ev);
        if let Some(list) = input.files() {
            let mut files = Vec::new();
            for i in 0..list.length() {
                if let Some(file) = list.get(i) {
                    files.push(file);
                }
            }
            if !files.is_empty() {
                enqueue_files_to_store(upload_store, files, None, reload);
            }
        }
        input.set_value("");
    };

    let trigger_upload = Callback::new(move |_| {
        add_menu_open.set(false);
        if let Some(input) = upload_input_ref.get() {
            input.click();
        }
    });

    let open_cb: Callback<FileItem> = Callback::new(move |item: FileItem| {
        let idx = display_images
            .get()
            .iter()
            .position(|c| c.id == item.id)
            .unwrap_or(0);
        lightbox_index.set(Some(idx));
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

    view! {
        <section
            class="images-page"
            data-testid="file-browser"
            on:click=move |_| {
                add_menu_open.set(false);
                open_context_id.set(None);
            }
        >
            <div class="page-header-row">
                <div class="page-header-title">
                    <span class="page-title-icon" aria-hidden="true">
                        <Icon kind="image" />
                    </span>
                    <div>
                        <h1>{move || tr("images.title")}</h1>
                        <p class="page-subtitle">{move || tr("images.subtitle")}</p>
                    </div>
                </div>
                // FL-55: no standalone Upload button next to the Add
                // menu — Upload lives inside Add only.
                <div class="page-header-actions" on:click=move |ev: leptos::ev::MouseEvent| ev.stop_propagation()>
                    <div class="add-dropdown-wrap">
                        <button
                            type="button"
                            class="btn btn-primary"
                            data-testid="add-menu-toggle"
                            aria-haspopup="true"
                            aria-expanded=move || add_menu_open.get().to_string()
                            on:click=move |_| add_menu_open.update(|o| *o = !*o)
                        >
                            <Icon kind="plus" />
                            <span>{move || tr("files.add")}</span>
                            <Icon kind="chevron-down" />
                        </button>
                        <Show when=move || add_menu_open.get() fallback=|| view! { <></> }>
                            <div class="dropdown-menu" role="menu">
                                <button
                                    type="button"
                                    role="menuitem"
                                    on:click=move |_| trigger_upload.run(())
                                >
                                    <Icon kind="upload" />
                                    <span>{move || tr("images.upload")}</span>
                                </button>
                            </div>
                        </Show>
                    </div>
                    <input
                        node_ref=upload_input_ref
                        type="file"
                        accept="image/*"
                        multiple
                        class="visually-hidden"
                        data-testid="file-input"
                        on:change=on_upload_pick
                    />
                </div>
            </div>

            <div class="file-toolbar" role="toolbar" aria-label=move || tr("files.actions")>
                <div class="filter-chips">
                    <button type="button" class:chip-active=move || filter.get() == "all" on:click=move |_| filter.set("all".to_string())>
                        <Icon kind="image" />
                        <span>{move || format!("{} ({})", tr("files.filter_all"), images.get().len())}</span>
                    </button>
                    <For each=move || classifications.get().map(|lists| lists.images).unwrap_or_default() key=|label| label.clone() let:label>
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
                    <SelectAllCheckbox items=display_images selected_ids=selected_ids />
                    <SortPill
                        sort=sort
                        ascending=sort_asc
                        on_change=Callback::new(move |_| load_page.run((None, true)))
                    />
                    <div class="view-toggle">
                        <button type="button" class:chip-active=move || !view_list.get() aria-label=move || tr("files.grid_view") title=move || tr("files.grid_view") on:click=move |_| view_list.set(false)><Icon kind="grid" /></button>
                        <button type="button" class:chip-active=move || view_list.get() aria-label=move || tr("files.list_view") title=move || tr("files.list_view") on:click=move |_| view_list.set(true)><Icon kind="list" /></button>
                    </div>
                </div>
            </div>

            <Show when=move || loading.get() && images.get().is_empty() fallback=|| view! { <></> }>
                <p class="hint">{move || tr("common.loading")}</p>
            </Show>
            <Show when=move || error.get().is_some() fallback=|| view! { <></> }>
                <p class="error" role="alert">
                    {move || error.get().map(|err| err.message()).unwrap_or_default()}
                </p>
            </Show>
            <Show when=move || !loading.get() && display_images.get().is_empty() fallback=|| view! { <></> }>
                <div class="empty-state-card">
                    <Icon kind="image" />
                    <p>{move || tr("images.empty")}</p>
                    <button type="button" class="btn btn-primary" on:click=move |_| trigger_upload.run(())>
                        <Icon kind="upload" />
                        <span>{move || tr("images.upload")}</span>
                    </button>
                </div>
            </Show>

            <Show when=move || !display_images.get().is_empty() fallback=|| view! { <></> }>
                <div class="media-split">
                    <div class="media-split-main">
                        <Show
                            when=move || !view_list.get()
                            fallback=move || view! {
                                <div class="table-scroll">
                                    <table class="file-list" data-testid="file-list">
                                        <thead>
                                            <tr>
                                                <th>
                                                    <SelectAllCheckbox items=display_images selected_ids=selected_ids />
                                                    {move || tr("files.name")}
                                                </th>
                                                <th>{move || tr("inspector.dimensions")}</th>
                                                <th>{move || tr("files.size")}</th>
                                                <th>{move || tr("files.modified")}</th>
                                                <th><span class="visually-hidden">{move || tr("files.actions")}</span></th>
                                            </tr>
                                        </thead>
                                        <tbody>
                                            <For each=move || display_images.get() key=|img| img.id.clone() let:img>
                                                {move || {
                                                    let id_sel = img.id.clone();
                                                    let id_chk = img.id.clone();
                                                    let id_chg = img.id.clone();
                                                    let img_click = img.clone();
                                                    let dims = match (img.width, img.height) {
                                                        (Some(w), Some(h)) => format!("{w} × {h}"),
                                                        _ => "—".to_string(),
                                                    };
                                                    let size_txt = format_size(img.size_bytes);
                                                    let date_txt = format_short_date_ms(img.updated_at);
                                                    let ctx_item = img.clone();
                                                    let row_id = format!("item-{}", img.id);
                                                    let row_name = img.name.clone();
                                                    view! {
                                                        <tr id=row_id class:selected=move || active_id.get().as_deref() == Some(id_sel.as_str())>
                                                            <td>
                                                                <div class="row-name-cell">
                                                                    <label class="row-select-control">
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
                                                                        class="btn btn-link file-name"
                                                                        dir="auto"
                                                                        title=row_name.clone()
                                                                        on:click=move |_| {
                                                                            active_id.set(Some(img_click.id.clone()));
                                                                            preview_failed.set(false);
            preview_retry.set(0);
                                                                        }
                                                                    ><FileName name=row_name.clone() /></button>
                                                                </div>
                                                            </td>
                                                            <td>{dims}</td>
                                                            <td>{size_txt}</td>
                                                            <td>{date_txt}</td>
                                                            // FL-45: the flex `.row-actions` class
                                                            // lives on a div inside the cell, never
                                                            // on the `<td>` itself, so the row
                                                            // divider spans the full table width.
                                                            <td>
                                                                <div class="row-actions">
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
                                                                    on_reload=reload
                                                                />
                                                                </div>
                                                            </td>
                                                        </tr>
                                                    }
                                                }}
                                            </For>
                                        </tbody>
                                    </table>
                                </div>
                            }
                        >
                            <div class="gallery-grid" data-testid="gallery-grid">
                                <For each=move || display_images.get() key=|image| image.id.clone() let:image>
                                    {move || {
                                        let index = display_images
                                            .get()
                                            .iter()
                                            .position(|candidate| candidate.id == image.id)
                                            .unwrap_or(0);
                                        let thumb_id = format!("thumb-{}", image.id);
                                        let thumb_src = image.grid_thumbnail_url();
                                        let alt = image.name.clone();
                                        let card_id = image.id.clone();
                                        let active_check = image.id.clone();
                                        let selected_id_for_check = image.id.clone();
                                        let selected_id_for_change = image.id.clone();
                                        let selected_card_check = image.id.clone();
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
                                        let ctx_item = image.clone();
                                        let card_dom_id = format!("item-{}", image.id);
                                        let thumbnail_failed = image.thumbnail_failed();
                                        view! {
                                            <article
                                                id=card_dom_id
                                                class="gallery-card"
                                                class:active=move || active_id.get().as_deref() == Some(active_check.as_str())
                                                class:selected=move || selected_ids.get().contains(&selected_card_check)
                                            >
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
                                                // The ⋮ trigger sits at the right end of the
                                                // bottom name/metadata row (mockup): the
                                                // filename must stay inside the thumb button
                                                // (e2e asserts it there), so the trigger is
                                                // positioned there by CSS, not moved in the DOM.
                                                <div class="tile-top-right tile-context-bottom">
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
                                                        on_reload=reload
                                                    />
                                                </div>
                                                <button
                                                    type="button"
                                                    class="thumb"
                                                    id=thumb_id
                                                    data-testid="gallery-thumb"
                                                    aria-label=move || tr("images.open_lightbox")
                                                    on:click=move |ev: leptos::ev::MouseEvent| {
                                                        // Keyboard Enter/Space (`detail == 0`) or clicking an
                                                        // already-active thumbnail opens the Lightbox immediately;
                                                        // first mouse click previews it in the right panel.
                                                        if ev.detail() == 0 || active_id.get_untracked().as_deref() == Some(card_id.as_str()) {
                                                            lightbox_index.set(Some(index));
                                                        } else {
                                                            active_id.set(Some(card_id.clone()));
                                                            preview_failed.set(false);
            preview_retry.set(0);
                                                        }
                                                    }
                                                >
                                                    <img src=thumb_src alt=alt loading="lazy" width=THUMBNAIL_GRID_PX.to_string() height=THUMBNAIL_GRID_PX.to_string() />
                                                    <span class="gallery-card-name" dir="auto" title=image.name.clone()>
                                                        <Icon kind="image" />
                                                        <FileName name=image.name.clone() />
                                                    </span>
                                                    <small>{metadata}</small>
                                                </button>
                                                {move || {
                                                    // Review-fix round item 1: a failed
                                                    // thumbnail is never silently hidden.
                                                    if thumbnail_failed {
                                                        view! {
                                                            <button
                                                                type="button"
                                                                class="btn btn-link tile-thumbnail-retry"
                                                                data-testid="thumbnail-retry"
                                                                on:click=move |_| reload.run(())
                                                            >
                                                                <Icon kind="refresh" />
                                                                <span>{move || tr("upload.retry_thumbnail")}</span>
                                                            </button>
                                                        }
                                                        .into_any()
                                                    } else {
                                                        ().into_any()
                                                    }
                                                }}
                                            </article>
                                        }
                                    }}
                                </For>
                            </div>
                        </Show>

                        <Show when=move || next_token.get().is_some() fallback=|| view! { <></> }>
                            <div class="load-more-wrap">
                                <button type="button" class="btn" data-testid="load-more" on:click=move |_| {
                                    if let Some(token) = next_token.get() {
                                        load_page.run((Some(token), false));
                                    }
                                }>
                                    {move || tr("files.load_more")}
                                </button>
                            </div>
                        </Show>
                    </div>

                    // Right-side Preview & Inspector Panel (matches images.png)
                    <Show when=move || active_id.get().is_some() fallback=|| view! { <></> }>
                        {move || {
                            let id = active_id.get()?;
                            let item = display_images.get().into_iter().find(|i| i.id == id)?;
                            let preview_url = StoredValue::new(item.lightbox_url());
                            let idx = display_images.get().iter().position(|c| c.id == item.id).unwrap_or(0);
                            let dims = match (item.width, item.height) {
                                (Some(w), Some(h)) => format!(" · {w} × {h}"),
                                _ => String::new(),
                            };
                            let sub = format!("{}{}", format_size(item.size_bytes), dims);
                            let is_fav = item.is_favorite;
                            let fav_id = item.id.clone();
                            let ctx_item = item.clone();
                            let inspector_item = item.clone();
                            let name = item.name.clone();
                            let alt = StoredValue::new(item.name.clone());

                            Some(view! {
                                <aside class="preview-panel" data-testid="image-preview-panel">
                                    // FL-08: back clears the preview and
                                    // returns focus to the originating
                                    // card/row.
                                    <button
                                        type="button"
                                        class="btn btn-icon panel-back"
                                        data-testid="image-preview-back"
                                        aria-label=move || tr("common.back")
                                        title=move || tr("common.back")
                                        on:click={
                                            let back_id = item.id.clone();
                                            move |_| {
                                                active_id.set(None);
                                                focus_element_by_id(&format!("thumb-{back_id}"));
                                                focus_element_by_id(&format!("item-{back_id}"));
                                            }
                                        }
                                    >
                                        <Icon kind="chevron-left" />
                                    </button>
                                    <div class="preview-stage" class:zoomed=move || preview_zoom.get()>
                                        <Show
                                            when=move || !preview_failed.get()
                                            fallback=move || view! {
                                                <div class="preview-error-box">
                                                    <Icon kind="image" />
                                                    <p class="hint">{move || tr("images.preview_unavailable")}</p>
                                                    <button
                                                        type="button"
                                                        class="btn"
                                                        on:click=move |_| {
                                                            preview_failed.set(false);
                                                            preview_retry.update(|n| *n += 1);
                                                        }
                                                    >
                                                        <Icon kind="refresh" />
                                                        <span>{move || tr("upload.retry")}</span>
                                                    </button>
                                                </div>
                                            }
                                        >
                                            <img
                                                src=move || {
                                                    let retry = preview_retry.get();
                                                    let base = preview_url.get_value();
                                                    if retry == 0 {
                                                        base
                                                    } else {
                                                        format!("{base}&retry={retry}")
                                                    }
                                                }
                                                alt=move || alt.get_value()
                                                width=THUMBNAIL_LIGHTBOX_PX.to_string()
                                                on:error=move |_| preview_failed.set(true)
                                            />
                                        </Show>
                                        <div class="preview-stage-actions">
                                            <button
                                                type="button"
                                                class="btn btn-icon preview-expand-btn"
                                                class:active-toggle=move || preview_zoom.get()
                                                aria-label=move || tr("images.zoom")
                                                title=move || tr("images.zoom")
                                                aria-pressed=move || preview_zoom.get().to_string()
                                                on:click=move |_| preview_zoom.update(|z| *z = !*z)
                                            >
                                                <Icon kind="zoom-in" />
                                            </button>
                                            <button
                                                type="button"
                                                class="btn btn-icon preview-expand-btn"
                                                aria-label=move || tr("images.open_lightbox")
                                                title=move || tr("images.open_lightbox")
                                                on:click=move |_| lightbox_index.set(Some(idx))
                                            >
                                                <Icon kind="maximize" />
                                            </button>
                                        </div>
                                    </div>
                                    <div class="preview-header-bar">
                                        <div class="preview-title-block">
                                            <span class="type-badge type-image" aria-hidden="true">
                                                <Icon kind="image" />
                                            </span>
                                            <div>
                                                <strong dir="auto"><FileName name=name /></strong>
                                                <span class="hint">{sub}</span>
                                            </div>
                                        </div>
                                        <div class="preview-header-actions">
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
                                                            reload.run(());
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
                                                scope="panel"
                                                on_open=open_cb
                                                on_rename=rename_cb
                                                on_move=move_cb
                                                on_delete=delete_cb
                                                on_versions=versions_cb
                                                on_share=share_cb
                                                on_comments=comments_cb
                                                on_details=details_cb
                                                on_reload=reload
                                            />
                                        </div>
                                    </div>
                                    <NodeInspectorTabs file=inspector_item />
                                </aside>
                            }.into_any())
                        }}
                    </Show>
                </div>
            </Show>

            <MediaSelectionBar
                selected_ids=selected_ids
                items=display_images
                share_target=modals.share_target
                bulk_move_open=modals.bulk_move_open
                bulk_delete_open=modals.bulk_delete_open
                on_reload=reload
            />

            <Show when=move || lightbox_index.get().is_some() fallback=|| view! { <></> }>
                {move || {
                    let index = lightbox_index.get().unwrap_or(0);
                    let list = display_images.get();
                    let origin_id = list.get(index).map(|img| format!("thumb-{}", img.id)).unwrap_or_default();
                    view! {
                        <Lightbox
                            images=list
                            start_index=index
                            origin_id=origin_id
                            on_close=move || lightbox_index.set(None)
                        />
                    }.into_any()
                }}
            </Show>

            <NodeDialogs
                modals=modals
                trash=false
                selected_ids=selected_ids
                items=display_images
                on_reload=reload
            />
        </section>
    }
    .into_any()
}
