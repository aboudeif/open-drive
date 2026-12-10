//! File browser (doc 02 FR-F1, FR-F5–F8, FR-D1; redesign §6).
//!
//! Shared engine for Files (`/` / `/files`), Folder (`/folders/:id`),
//! Recent (`/recent`), Favorites (`/favorites`), and Trash (`/trash`).
//! Supports cursor pagination, server-healing breadcrumbs, folder
//! summary metadata, inline folder creation, drag/drop + header uploads,
//! hover-reveal quick actions, a per-card three-dot context menu gated
//! by `Capabilities`, multi-selection bulk actions, and Details /
//! Comments / Share / Rename / Move / Versions / Delete dialogs.

use std::collections::HashSet;

use leptos::prelude::*;
use leptos_router::hooks::{use_location, use_navigate};
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::spawn_local;
use web_sys::HtmlInputElement;

use crate::api::{
    ApiError, FileItem, add_favorite, create_folder, get_file, get_node_path, list_favorites,
    list_files, list_files_all, remove_favorite,
};
use crate::components::dialogs::{NodeDialogs, NodeModalState, TrashRestoreButton};
use crate::components::icons::Icon;
use crate::components::lightbox::Lightbox;
use crate::components::nav::use_storage_refresh;
use crate::components::search::use_current_folder;
use crate::components::upload_zone::{UploadZone, enqueue_files_to_store, use_uploads};
use crate::constants::THUMBNAIL_GRID_PX;
use crate::format::{
    format_datetime_ms, format_duration, format_item_count, format_short_date_ms, format_size,
};
use crate::i18n::{tr, tr_params};

#[derive(Clone, Copy)]
struct FavoriteMode(bool);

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

fn item_type_icon(item: &FileItem) -> &'static str {
    if item.is_folder() {
        "folder"
    } else if item.is_image() {
        "image"
    } else if item.is_video() {
        "video"
    } else if item.is_audio() {
        "audio"
    } else {
        "file"
    }
}

fn item_type_badge_class(item: &FileItem) -> &'static str {
    if item.is_folder() {
        "type-badge type-folder"
    } else if item.is_image() {
        "type-badge type-image"
    } else if item.is_video() {
        "type-badge type-video"
    } else if item.is_audio() {
        "type-badge type-audio"
    } else {
        "type-badge type-doc"
    }
}

/// Shared FileBrowser for Files, Folder, Recent, Favorites, and Trash.
#[component]
pub fn FileBrowser(
    category: &'static str,
    trash: bool,
    gallery: bool,
    #[prop(optional)] favorites: bool,
    #[prop(optional)] recent: bool,
    #[prop(optional, into)] initial_folder_id: Signal<Option<String>>,
) -> AnyView {
    if favorites {
        provide_context(FavoriteMode(true));
    }
    let navigate = use_navigate();
    let location = use_location();
    let upload_store = use_uploads();
    let folder_ctx = use_current_folder();
    let storage_refresh = use_storage_refresh();

    let parent_id: RwSignal<Option<String>> = RwSignal::new(initial_folder_id.get_untracked());
    let current_folder: RwSignal<Option<FileItem>> = RwSignal::new(None);
    let folder_missing: RwSignal<bool> = RwSignal::new(false);
    let breadcrumbs: RwSignal<Vec<(String, String)>> = RwSignal::new(Vec::new());
    let items: RwSignal<Vec<FileItem>> = RwSignal::new(Vec::new());
    let next_token: RwSignal<Option<String>> = RwSignal::new(None);
    let loading: RwSignal<bool> = RwSignal::new(false);
    let error: RwSignal<Option<ApiError>> = RwSignal::new(None);

    let new_folder_name: RwSignal<String> = RwSignal::new(String::new());
    let show_new_folder: RwSignal<bool> = RwSignal::new(false);
    let add_menu_open: RwSignal<bool> = RwSignal::new(false);
    let open_context_id: RwSignal<Option<String>> = RwSignal::new(None);
    let modals = NodeModalState::new();

    let lightbox_index: RwSignal<Option<usize>> = RwSignal::new(None);
    let view_list: RwSignal<bool> = RwSignal::new(stored_list_view());
    let filter: RwSignal<String> = RwSignal::new("all".to_string());
    let sort: RwSignal<String> = RwSignal::new("modified".to_string());
    let sort_asc: RwSignal<bool> = RwSignal::new(false);
    let display_items: RwSignal<Vec<FileItem>> = RwSignal::new(Vec::new());
    let selected_ids: RwSignal<HashSet<String>> = RwSignal::new(HashSet::new());

    let header_upload_ref: NodeRef<leptos::html::Input> = NodeRef::new();

    // Sync client-side filtered + sorted display list.
    Effect::new(move |_| {
        let filter_value = filter.get();
        let sort_value = sort.get();
        let asc = sort_asc.get();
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
            "name" => {
                visible.sort_by_cached_key(|item| item.name.to_lowercase());
                if !asc {
                    visible.reverse();
                }
            }
            "size" => {
                visible.sort_by_key(|item| item.size_bytes);
                if !asc {
                    visible.reverse();
                }
            }
            "created" => {
                visible.sort_by_key(|item| item.created_at);
                if !asc {
                    visible.reverse();
                }
            }
            _ => {
                visible.sort_by_key(|item| item.updated_at);
                if !asc {
                    visible.reverse();
                }
            }
        }
        display_items.set(visible);
    });

    let category_filter = if category.is_empty() {
        None
    } else {
        Some(category)
    };

    let load_page: Callback<(Option<String>, bool)> =
        Callback::new(move |(token, reset): (Option<String>, bool)| {
            let parent = parent_id.get();
            let asc = sort_asc.get();
            let sort_key = match sort.get().as_str() {
                "name" => Some("name"),
                "size" => Some("size"),
                "created" => Some("created_at"),
                _ => Some("updated_at"),
            };
            let sort_order = Some(if asc { "asc" } else { "desc" });
            loading.set(true);
            folder_missing.set(false);
            spawn_local(async move {
                let result = if favorites {
                    list_favorites(token.as_deref()).await
                } else if recent {
                    list_files_all(None, token.as_deref(), sort_key, sort_order).await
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
                            selected_ids.set(HashSet::new());
                        } else {
                            items.update(|current| current.extend(list.items));
                        }
                    }
                    Err(err) => {
                        if err.code == "not_found" && parent.is_some() {
                            folder_missing.set(true);
                        }
                        error.set(Some(err));
                    }
                }
                loading.set(false);
            });
        });

    let reload: Callback<()> = Callback::new(move |_| {
        load_page.run((None, true));
        if let Some(id) = parent_id.get() {
            spawn_local(async move {
                if let Ok(folder) = get_file(&id).await {
                    current_folder.set(Some(folder));
                }
            });
        }
        if let Some(refresh) = storage_refresh {
            refresh.0.update(|n| *n += 1);
        }
    });

    // React to route folder changes (`/folders/:id` or `/files`).
    Effect::new(move |_| {
        let route_folder = initial_folder_id.get();
        parent_id.set(route_folder.clone());
        match route_folder {
            Some(id) => {
                let id_for_meta = id.clone();
                let id_for_path = id.clone();
                spawn_local(async move {
                    match get_file(&id_for_meta).await {
                        Ok(folder) => {
                            if let Some(ctx) = folder_ctx {
                                ctx.0.set(Some((folder.id.clone(), folder.name.clone())));
                            }
                            current_folder.set(Some(folder));
                            folder_missing.set(false);
                        }
                        Err(err) if err.code == "not_found" => {
                            folder_missing.set(true);
                            current_folder.set(None);
                        }
                        Err(_) => {}
                    }
                });
                spawn_local(async move {
                    if let Ok(segments) = get_node_path(&id_for_path).await {
                        let crumbs: Vec<(String, String)> = segments
                            .into_iter()
                            .skip(1)
                            .map(|segment| (segment.id, segment.name))
                            .collect();
                        breadcrumbs.set(crumbs);
                    }
                });
            }
            None => {
                breadcrumbs.set(Vec::new());
                current_folder.set(None);
                if let Some(ctx) = folder_ctx {
                    ctx.0.set(None);
                }
            }
        }
        load_page.run((None, true));
    });

    // Handle `?select=<file_id>` deep link (from Search or Notifications).
    Effect::new(move |_| {
        let search_str = location.search.get();
        let select_id = search_str
            .trim_start_matches('?')
            .split('&')
            .find_map(|pair| pair.strip_prefix("select="))
            .filter(|v| !v.is_empty())
            .map(str::to_string);
        if let Some(id) = select_id {
            spawn_local(async move {
                if let Ok(file) = get_file(&id).await {
                    modals.details_target.set(Some(file));
                }
            });
        }
    });

    let open_folder = {
        let navigate = navigate.clone();
        move |folder: FileItem| {
            open_context_id.set(None);
            let folder_id = folder.id.clone();
            if trash || favorites || recent {
                breadcrumbs.update(|crumbs| crumbs.push((folder.id.clone(), folder.name.clone())));
                parent_id.set(Some(folder_id.clone()));
                load_page.run((None, true));
            } else {
                navigate(&format!("/folders/{folder_id}"), Default::default());
            }
        }
    };

    let open_item = {
        let navigate = navigate.clone();
        Callback::new(move |item: FileItem| {
            open_context_id.set(None);
            if item.is_folder() {
                open_folder(item);
            } else if item.is_image() {
                let images: Vec<FileItem> = display_items
                    .get()
                    .into_iter()
                    .filter(|cand| cand.is_image())
                    .collect();
                if let Some(pos) = images.iter().position(|cand| cand.id == item.id) {
                    lightbox_index.set(Some(pos));
                } else {
                    modals.details_target.set(Some(item));
                }
            } else if item.is_video() {
                navigate(
                    &format!("/videos?select={}", crate::api::url_encode(&item.id)),
                    Default::default(),
                );
            } else if item.is_audio() {
                navigate(
                    &format!("/music?select={}", crate::api::url_encode(&item.id)),
                    Default::default(),
                );
            } else {
                modals.details_target.set(Some(item));
            }
        })
    };

    let go_crumb: Callback<usize> = {
        let navigate = navigate.clone();
        Callback::new(move |position: usize| {
            let mut crumbs = breadcrumbs.get();
            crumbs.truncate(position);
            let target = crumbs.last().map(|(id, _)| id.clone());
            breadcrumbs.set(crumbs);
            if let Some(id) = target {
                if trash || favorites || recent {
                    parent_id.set(Some(id));
                    load_page.run((None, true));
                } else {
                    navigate(&format!("/folders/{id}"), Default::default());
                }
            } else if trash {
                parent_id.set(None);
                load_page.run((None, true));
            } else {
                navigate("/files", Default::default());
            }
        })
    };

    let go_root = {
        let navigate = navigate.clone();
        Callback::new(move |_| {
            breadcrumbs.set(Vec::new());
            parent_id.set(None);
            if trash || favorites || recent {
                load_page.run((None, true));
            } else {
                navigate("/files", Default::default());
            }
        })
    };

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

    let on_header_pick = move |ev: leptos::ev::Event| {
        let input = leptos::prelude::event_target::<HtmlInputElement>(&ev);
        if let Some(list) = input.files() {
            let mut files = Vec::new();
            for index in 0..list.length() {
                if let Some(file) = list.get(index) {
                    files.push(file);
                }
            }
            if !files.is_empty() {
                enqueue_files_to_store(upload_store, files, parent_id.get(), reload);
            }
        }
        input.set_value("");
    };

    let open_header_picker = Callback::new(move |_| {
        add_menu_open.set(false);
        if let Some(input) = header_upload_ref.get() {
            input.click();
        }
    });

    // Row/tile callbacks (`Copy` `Callback`s).
    let open_cb: Callback<FileItem> = open_item;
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
    let reload_cb: Callback<()> = reload;

    let selected_items_vec = move || -> Vec<FileItem> {
        let ids = selected_ids.get();
        display_items
            .get()
            .into_iter()
            .filter(|item| ids.contains(&item.id))
            .collect()
    };

    let apply_favorite_to_selection: Callback<bool> = Callback::new(move |remove: bool| {
        let targets: Vec<FileItem> = selected_items_vec()
            .into_iter()
            .filter(|item| item.capabilities.can_favorite)
            .collect();
        if targets.is_empty() {
            return;
        }
        spawn_local(async move {
            for item in targets {
                let _ = if remove {
                    remove_favorite(&item.id).await
                } else {
                    add_favorite(&item.id).await
                };
            }
            selected_ids.set(HashSet::new());
            reload.run(());
        });
    });

    let download_selection = move |_| {
        let downloadable: Vec<FileItem> = selected_items_vec()
            .into_iter()
            .filter(|item| item.capabilities.can_download)
            .collect();
        if let Some(document) = web_sys::window().and_then(|w| w.document())
            && let Some(body) = document.body()
        {
            for item in downloadable {
                if let Ok(el) = document.create_element("a")
                    && let Ok(anchor) = el.dyn_into::<web_sys::HtmlElement>()
                {
                    let _ = anchor.set_attribute("href", &item.download_url("original"));
                    let _ = anchor.set_attribute("download", &item.name);
                    let _ = anchor.set_attribute("style", "display:none");
                    let _ = body.append_child(&anchor);
                    anchor.click();
                    let _ = body.remove_child(&anchor);
                }
            }
        }
    };

    let title_key = if trash {
        "files.trash_title"
    } else if favorites {
        "files.favorites_title"
    } else if recent {
        "nav.recent"
    } else if gallery || category == "image" {
        "images.title"
    } else {
        "files.title"
    };
    let subtitle_key = if trash {
        "files.trash_subtitle"
    } else if favorites {
        "files.favorites_subtitle"
    } else if recent {
        "files.recent_subtitle"
    } else if gallery || category == "image" {
        "images.subtitle"
    } else {
        "files.subtitle"
    };
    let title_icon = if trash {
        "trash"
    } else if favorites {
        "star"
    } else if recent {
        "clock"
    } else {
        "folder"
    };

    let show_create_controls = !trash && !favorites && !recent && !gallery;

    view! {
        <section
            class="file-browser"
            aria-label=move || tr(title_key)
            data-testid="file-browser"
            on:click=move |_| {
                add_menu_open.set(false);
                open_context_id.set(None);
            }
        >
            // Breadcrumbs (shown when inside a folder or sub-navigation)
            <Show
                when=move || parent_id.get().is_some() || !breadcrumbs.get().is_empty()
                fallback=|| view! { <></> }
            >
                <nav class="breadcrumbs" aria-label=move || tr("files.breadcrumb_root")>
                    <button type="button" class="btn-link breadcrumb-home" on:click=move |_| go_root.run(())>
                        <Icon kind="home" />
                        <span>{move || tr("files.breadcrumb_root")}</span>
                    </button>
                    <For
                        each={move || {
                            breadcrumbs
                                .get()
                                .into_iter()
                                .enumerate()
                                .map(|(position, crumb)| (position, crumb.1))
                                .collect::<Vec<(usize, String)>>()
                        }}
                        key=|(position, _)| *position
                        let:crumb_item
                    >
                        <span class="breadcrumb-sep" aria-hidden="true">
                            <Icon kind="chevron-right" />
                        </span>
                        <button
                            type="button"
                            class="btn-link"
                            dir="auto"
                            on:click=move |_| go_crumb.run(crumb_item.0 + 1)
                        >{crumb_item.1.clone()}</button>
                    </For>
                </nav>
            </Show>

            // Page header row: Title/Subtitle + Action buttons
            <div class="page-header-row">
                <div class="page-header-title">
                    <span class="page-title-icon" aria-hidden="true">
                        <Icon kind=title_icon />
                    </span>
                    <div>
                        <h1 dir="auto">
                            {move || {
                                current_folder
                                    .get()
                                    .map(|f| f.name)
                                    .unwrap_or_else(|| tr(title_key))
                            }}
                        </h1>
                        <p class="page-subtitle">
                            {move || {
                                if let Some(folder) = current_folder.get() {
                                    tr_params(
                                        "folder.summary",
                                        &[
                                            ("items", &format_item_count(folder.child_count)),
                                            ("size", &format_size(folder.size_bytes)),
                                            ("modified", &format_datetime_ms(folder.updated_at)),
                                        ],
                                    )
                                } else {
                                    tr(subtitle_key)
                                }
                            }}
                        </p>
                    </div>
                </div>

                <Show when=move || show_create_controls fallback=|| view! { <></> }>
                    <div class="page-header-actions" on:click=move |ev: leptos::ev::MouseEvent| ev.stop_propagation()>
                        <button
                            type="button"
                            class="btn"
                            data-testid="new-folder-toggle"
                            on:click=move |_| {
                                add_menu_open.set(false);
                                show_new_folder.update(|show| *show = !*show);
                            }
                        >
                            <Icon kind="folder-plus" />
                            <span>{move || tr("files.new_folder")}</span>
                        </button>
                        <button
                            type="button"
                            class="btn"
                            data-testid="header-upload-button"
                            on:click=move |_| open_header_picker.run(())
                        >
                            <Icon kind="upload" />
                            <span>{move || tr("files.upload")}</span>
                        </button>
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
                                        on:click=move |_| {
                                            add_menu_open.set(false);
                                            show_new_folder.set(true);
                                        }
                                    >
                                        <Icon kind="folder-plus" />
                                        <span>{move || tr("files.new_folder")}</span>
                                    </button>
                                    <button
                                        type="button"
                                        role="menuitem"
                                        on:click=move |_| open_header_picker.run(())
                                    >
                                        <Icon kind="upload" />
                                        <span>{move || tr("files.upload")}</span>
                                    </button>
                                </div>
                            </Show>
                        </div>
                        <input
                            node_ref=header_upload_ref
                            type="file"
                            multiple
                            class="visually-hidden"
                            aria-label=move || tr("files.upload")
                            on:change=on_header_pick
                        />
                    </div>
                </Show>
            </div>

            // Missing / deleted folder recovery state
            <Show when=move || folder_missing.get() fallback=|| view! { <></> }>
                <div class="empty-state-card" data-testid="folder-missing">
                    <Icon kind="folder" />
                    <h2>{move || tr("folder.missing_title")}</h2>
                    <p class="hint">{move || tr("folder.missing_body")}</p>
                    <button type="button" class="btn btn-primary" on:click=move |_| go_root.run(())>
                        {move || tr("not_found.home")}
                    </button>
                </div>
            </Show>

            // Toolbar + Dropzone + Content
            <Show when=move || !folder_missing.get() fallback=|| view! { <></> }>
                {move || view! {
                <>
                // Toolbar: filter pills + grid/list toggle + sort
                // (toggle first, then sort — matches the mockups and the
                // Images/Music/Videos pages).
                <Show when=move || !trash && !gallery fallback=|| view! { <></> }>
                    <div class="file-toolbar" role="toolbar" aria-label=move || tr("files.actions")>
                        // Filter chips live at Files root only: inside a
                        // folder the mockup shows no chip row.
                        <Show when=move || parent_id.get().is_none() fallback=|| view! { <></> }>
                        <div class="filter-chips">
                            <button type="button" class:chip-active=move || filter.get() == "all" on:click=move |_| filter.set("all".to_string())>
                                {move || tr("files.filter_all")}
                            </button>
                            <Show when=move || !recent && !favorites fallback=|| view! { <></> }>
                                <button type="button" class:chip-active=move || filter.get() == "folders" on:click=move |_| filter.set("folders".to_string())>
                                    <Icon kind="folder" />
                                    <span>{move || tr("files.filter_folders")}</span>
                                </button>
                            </Show>
                            <button type="button" class:chip-active=move || filter.get() == "image" on:click=move |_| filter.set("image".to_string())>
                                <Icon kind="image" />
                                <span>{move || tr("nav.images")}</span>
                            </button>
                            <button type="button" class:chip-active=move || filter.get() == "video" on:click=move |_| filter.set("video".to_string())>
                                <Icon kind="video" />
                                <span>{move || tr("nav.videos")}</span>
                            </button>
                            <button type="button" class:chip-active=move || filter.get() == "audio" on:click=move |_| filter.set("audio".to_string())>
                                <Icon kind="audio" />
                                <span>{move || tr("nav.music")}</span>
                            </button>
                            <button type="button" class:chip-active=move || filter.get() == "documents" on:click=move |_| filter.set("documents".to_string())>
                                <Icon kind="file" />
                                <span>{move || tr("files.filter_documents")}</span>
                            </button>
                        </div>
                        </Show>
                        <div class="toolbar-controls">
                            <div class="view-toggle">
                                <button type="button" class:chip-active=move || !view_list.get() aria-label=move || tr("files.grid_view") on:click=move |_| { view_list.set(false); persist_list_view(false); }><Icon kind="grid" /></button>
                                <button type="button" class:chip-active=move || view_list.get() aria-label=move || tr("files.list_view") on:click=move |_| { view_list.set(true); persist_list_view(true); }><Icon kind="list" /></button>
                            </div>
                            <label class="toolbar-sort">
                                <span class="visually-hidden">{move || tr("files.sort_modified")}</span>
                                <select
                                    prop:value=move || sort.get()
                                    on:change=move |ev| {
                                        sort.set(event_target_value(&ev));
                                        load_page.run((None, true));
                                    }
                                >
                                    <option value="modified">{move || tr("files.sort_modified")}</option>
                                    <option value="name">{move || tr("files.sort_name")}</option>
                                    <option value="size">{move || tr("files.sort_size")}</option>
                                    <option value="created">{move || tr("files.sort_created")}</option>
                                </select>
                            </label>
                            <button
                                type="button"
                                class="btn btn-icon sort-order-btn"
                                aria-label=move || tr("files.sort_order")
                                on:click=move |_| {
                                    sort_asc.update(|a| *a = !*a);
                                    load_page.run((None, true));
                                }
                            >
                                {move || if sort_asc.get() { "↑" } else { "↓" }}
                            </button>
                        </div>
                    </div>
                </Show>

                // Dropzone (Files and Folder views)
                <Show when=move || show_create_controls fallback=|| view! { <></> }>
                    <UploadZone
                        parent_id=parent_id
                        on_uploaded=move || reload.run(())
                    />
                </Show>

                // Inline New Folder creation bar (matches folder.png)
                <Show when=move || show_create_controls && show_new_folder.get() fallback=|| view! { <></> }>
                    <div class="inline-folder-bar" data-testid="new-folder-bar">
                        <span class="inline-folder-label">
                            <Icon kind="folder" />
                            <span>{move || tr("files.new_folder")}</span>
                        </span>
                        <input
                            type="text"
                            data-testid="new-folder-input"
                            placeholder=move || tr("files.folder_name")
                            prop:value=move || new_folder_name.get()
                            on:input=move |ev| new_folder_name.set(event_target_value(&ev))
                            on:keydown=move |ev: leptos::ev::KeyboardEvent| {
                                if ev.key() == "Enter" {
                                    ev.prevent_default();
                                    create_folder_submit.run(());
                                } else if ev.key() == "Escape" {
                                    show_new_folder.set(false);
                                }
                            }
                        />
                        <button
                            type="button"
                            class="btn btn-primary"
                            data-testid="new-folder-submit"
                            on:click=move |_| create_folder_submit.run(())
                        >
                            {move || tr("files.create")}
                        </button>
                    </div>
                </Show>

                // Section count header (Files root only: inside a folder
                // the mockup shows no "Files (n)" heading).
                <Show when=move || !display_items.get().is_empty() && parent_id.get().is_none() fallback=|| view! { <></> }>
                    <div class="section-count-bar">
                        <h2>
                            {move || tr(title_key)}
                            <span class="count-muted">
                                {move || format!(" ({})", display_items.get().len())}
                            </span>
                        </h2>
                    </div>
                </Show>

                <Show
                    when=move || loading.get() && items.get().is_empty()
                    fallback=|| view! { <></> }
                >
                    <p class="hint">{move || tr("common.loading")}</p>
                </Show>
                <Show
                    when=move || !loading.get() && display_items.get().is_empty()
                    fallback=|| view! { <></> }
                >
                    <div class="empty-state-card">
                        <Icon kind=title_icon />
                        <p>{move || tr(if trash { "files.trash_empty" } else if favorites { "files.favorites_empty" } else if recent { "files.recent_empty" } else { "files.empty" })}</p>
                    </div>
                </Show>
                <Show when=move || error.get().is_some() fallback=|| view! { <></> }>
                    <p class="error" role="alert">
                        {move || error.get().map(|err| err.message()).unwrap_or_default()}
                    </p>
                </Show>

                {move || {
                    if !gallery && !trash && !view_list.get() {
                        view! {
                            <FileGrid
                                items=display_items
                                trash=false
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
                        }.into_any()
                    } else if gallery && !view_list.get() {
                        view! {
                            <GalleryGrid
                                items=display_items
                                selected_ids=selected_ids
                                on_open_lightbox=move |index: usize| lightbox_index.set(Some(index))
                            />
                        }.into_any()
                    } else {
                        view! {
                            <FileTable
                                items=display_items
                                trash=trash && !gallery
                                selectable=true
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
                        }.into_any()
                    }
                }}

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
                </>
                }.into_any()}
            </Show>

            // Floating bottom selection toolbar (matches files.png)
            <Show when=move || !selected_ids.get().is_empty() fallback=|| view! { <></> }>
                {move || {
                    let sel = selected_items_vec();
                    let count = sel.len();
                    let total_size: u64 = sel.iter().map(|i| i.size_bytes).sum();
                    let single = if count == 1 { sel.first().cloned() } else { None };
                    let can_share_single = single.as_ref().is_some_and(|i| i.capabilities.can_share);
                    let can_rename_single = single.as_ref().is_some_and(|i| i.capabilities.can_rename);
                    let any_download = sel.iter().any(|i| i.capabilities.can_download);
                    let any_move = sel.iter().any(|i| i.capabilities.can_move);
                    let any_fav = sel.iter().any(|i| i.capabilities.can_favorite);
                    let any_delete = sel.iter().any(|i| i.capabilities.can_delete);
                    let share_single = single.clone();
                    let rename_single = single.clone();

                    view! {
                        <div class="selection-toolbar-floating" role="toolbar" aria-label=move || tr("files.actions") data-testid="selection-toolbar">
                            <button
                                type="button"
                                class="btn btn-icon"
                                aria-label=move || tr("files.clear_selection")
                                on:click=move |_| selected_ids.set(HashSet::new())
                            >
                                <Icon kind="close" />
                            </button>
                            <span class="selection-count">
                                {move || tr_params(
                                    "files.selected_with_size",
                                    &[
                                        ("count", &count.to_string()),
                                        ("size", &format_size(total_size)),
                                    ],
                                )}
                            </span>
                            <div class="selection-actions">
                                <Show when=move || can_share_single fallback=|| view! { <></> }>
                                    <button
                                        type="button"
                                        class="btn btn-icon"
                                        aria-label=move || tr("files.share")
                                        on:click={
                                            let item = share_single.clone();
                                            move |_| {
                                                if let Some(item) = &item {
                                                    modals.share_target.set(Some(item.clone()));
                                                }
                                            }
                                        }
                                    >
                                        <Icon kind="share" />
                                    </button>
                                </Show>
                                <Show when=move || any_download fallback=|| view! { <></> }>
                                    <button
                                        type="button"
                                        class="btn btn-icon"
                                        aria-label=move || tr("files.download")
                                        on:click=download_selection
                                    >
                                        <Icon kind="download" />
                                    </button>
                                </Show>
                                <Show when=move || any_move && !trash fallback=|| view! { <></> }>
                                    <button
                                        type="button"
                                        class="btn btn-icon"
                                        aria-label=move || tr("files.move")
                                        on:click=move |_| modals.bulk_move_open.set(true)
                                    >
                                        <Icon kind="move" />
                                    </button>
                                </Show>
                                <Show when=move || any_fav && !trash fallback=|| view! { <></> }>
                                    <button
                                        type="button"
                                        class="btn btn-icon"
                                        aria-label=move || tr(if favorites { "files.favorite_remove" } else { "files.favorite_add" })
                                        on:click=move |_| apply_favorite_to_selection.run(favorites)
                                    >
                                        <Icon kind=if favorites { "star-filled" } else { "star" } />
                                    </button>
                                </Show>
                                <Show when=move || can_rename_single && !trash fallback=|| view! { <></> }>
                                    <button
                                        type="button"
                                        class="btn btn-icon"
                                        aria-label=move || tr("files.rename")
                                        on:click={
                                            let item = rename_single.clone();
                                            move |_| {
                                                if let Some(item) = &item {
                                                    modals.rename_target.set(Some(item.clone()));
                                                }
                                            }
                                        }
                                    >
                                        <Icon kind="rename" />
                                    </button>
                                </Show>
                                <Show when=move || any_delete fallback=|| view! { <></> }>
                                    <button
                                        type="button"
                                        class="btn btn-icon btn-danger"
                                        aria-label=move || tr("files.delete")
                                        on:click=move |_| modals.bulk_delete_open.set(true)
                                    >
                                        <Icon kind="delete" />
                                    </button>
                                </Show>
                            </div>
                        </div>
                    }.into_any()
                }}
            </Show>

            <NodeDialogs
                modals=modals
                trash=trash
                selected_ids=selected_ids
                items=display_items
                on_reload=reload_cb
            />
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
                    }.into_any()
                }}
            </Show>
        </section>
    }
    .into_any()
}

#[component]
fn CompressionInfoText(item: FileItem) -> impl IntoView {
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

/// Hover/focus quick action icon buttons (preserves `file-download` &
/// keyboard accessibility).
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
    let is_fav = item.is_favorite || use_context::<FavoriteMode>().is_some_and(|mode| mode.0);
    let download_href = item.download_url("original");
    let compressed_href = item.download_url("compressed");
    let has_compressed = item
        .compression
        .as_ref()
        .and_then(|info| info.compressed_size_bytes)
        .is_some();
    let unread = item.unread_comment_count;
    let caps = item.capabilities.clone();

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
                let result = if is_fav {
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
    let download_href = StoredValue::new(download_href);
    let compressed_href = StoredValue::new(compressed_href);
    let restore_item = StoredValue::new(item.clone());

    view! {
        <Show when=move || caps.can_download && !trash fallback=|| view! { <></> }>
            <a class="btn btn-icon" href=move || download_href.get_value() data-testid="file-download" aria-label=move || tr("files.download") download>
                <Icon kind="download" />
            </a>
        </Show>
        <Show when=move || !is_folder && has_compressed && !trash fallback=|| view! { <></> }>
            <a class="btn btn-icon" href=move || compressed_href.get_value() aria-label=move || tr("files.download_compressed") download>
                <Icon kind="download" />
            </a>
        </Show>
        <Show when=move || trash fallback=move || view! {
            <Show when=move || caps.can_favorite fallback=|| view! { <></> }>
                <button
                    type="button"
                    class="btn btn-icon"
                    data-testid="file-favorite"
                    aria-label=move || tr(if is_fav { "files.favorite_remove" } else { "files.favorite_add" })
                    on:click=move |_| favorite_click.run(())
                >
                    <Icon kind=if is_fav { "star-filled" } else { "star" } />
                </button>
            </Show>
            <Show when=move || caps.can_share fallback=|| view! { <></> }>
                <button type="button" class="btn btn-icon" data-testid="file-share" aria-label=move || tr("files.share") on:click=move |_| share_click.run(())>
                    <Icon kind="share" />
                </button>
            </Show>
            <Show when=move || caps.can_comment fallback=|| view! { <></> }>
                <button type="button" class="btn btn-icon" data-testid="file-comments" aria-label=move || tr("files.comments") on:click=move |_| comments_click.run(())>
                    <Icon kind="comments" />
                    <Show when={move || unread > 0} fallback=|| view! { <></> }>
                        <span class="badge">{unread}</span>
                    </Show>
                </button>
            </Show>
            <Show when=move || caps.can_rename fallback=|| view! { <></> }>
                <button type="button" class="btn btn-icon" data-testid="file-rename" aria-label=move || tr("files.rename") on:click=move |_| rename_click.run(())>
                    <Icon kind="rename" />
                </button>
            </Show>
            <Show when=move || caps.can_move fallback=|| view! { <></> }>
                <button type="button" class="btn btn-icon" data-testid="file-move" aria-label=move || tr("files.move") on:click=move |_| move_click.run(())>
                    <Icon kind="move" />
                </button>
            </Show>
            <Show when=move || !is_folder fallback=|| view! { <></> }>
                <button type="button" class="btn btn-icon" data-testid="file-versions" aria-label=move || tr("files.versions") on:click=move |_| versions_click.run(())>
                    <Icon kind="versions" />
                </button>
            </Show>
            <Show when=move || caps.can_delete fallback=|| view! { <></> }>
                <button type="button" class="btn btn-icon btn-danger" data-testid="file-delete" aria-label=move || tr("files.delete") on:click=move |_| delete_click.run(())>
                    <Icon kind="delete" />
                </button>
            </Show>
        }>
            <Show when=move || caps.can_restore fallback=|| view! { <></> }>
                <TrashRestoreButton file=restore_item.get_value() on_restored=move || on_reload.run(()) />
            </Show>
            <Show when=move || caps.can_delete fallback=|| view! { <></> }>
                <button type="button" class="btn btn-icon btn-danger" data-testid="file-delete-permanent" aria-label=move || tr("files.delete") on:click=move |_| delete_click.run(())>
                    <Icon kind="delete" />
                </button>
            </Show>
        </Show>
    }
}

/// Three-dot (`⋮`) context menu dropdown, gated by `Capabilities`.
#[component]
#[allow(clippy::too_many_arguments)]
pub fn NodeContextMenu(
    item: FileItem,
    trash: bool,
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
    let item_id = item.id.clone();
    let toggle_id = item.id.clone();
    let is_open =
        Signal::derive(move || open_context_id.get().as_deref() == Some(item_id.as_str()));
    let is_folder = item.is_folder();
    let is_fav = item.is_favorite || use_context::<FavoriteMode>().is_some_and(|mode| mode.0);
    let caps = item.capabilities.clone();
    let download_href = item.download_url("original");

    let run_open = Callback::new({
        let item = item.clone();
        move |_| {
            open_context_id.set(None);
            on_open.run(item.clone());
        }
    });
    let run_share = Callback::new({
        let item = item.clone();
        move |_| {
            open_context_id.set(None);
            on_share.run(item.clone());
        }
    });
    let run_comments = Callback::new({
        let item = item.clone();
        move |_| {
            open_context_id.set(None);
            on_comments.run(item.clone());
        }
    });
    let run_rename = Callback::new({
        let item = item.clone();
        move |_| {
            open_context_id.set(None);
            on_rename.run(item.clone());
        }
    });
    let run_move = Callback::new({
        let item = item.clone();
        move |_| {
            open_context_id.set(None);
            on_move.run(item.clone());
        }
    });
    let run_versions = Callback::new({
        let item = item.clone();
        move |_| {
            open_context_id.set(None);
            on_versions.run(item.clone());
        }
    });
    let run_details = Callback::new({
        let item = item.clone();
        move |_| {
            open_context_id.set(None);
            on_details.run(item.clone());
        }
    });
    let run_delete = Callback::new({
        let item = item.clone();
        move |_| {
            open_context_id.set(None);
            on_delete.run(item.clone());
        }
    });
    let run_fav = Callback::new({
        let id = item.id.clone();
        move |_| {
            open_context_id.set(None);
            let id = id.clone();
            spawn_local(async move {
                let res = if is_fav {
                    remove_favorite(&id).await
                } else {
                    add_favorite(&id).await
                };
                if res.is_ok() {
                    on_reload.run(());
                }
            });
        }
    });

    let download_href = StoredValue::new(download_href);

    view! {
        <div class="context-menu-wrap" on:click=move |ev: leptos::ev::MouseEvent| ev.stop_propagation()>
            <button
                type="button"
                class="btn btn-icon context-menu-trigger"
                data-testid="node-context-trigger"
                aria-label=move || tr("files.actions")
                aria-haspopup="menu"
                aria-expanded=move || is_open.get().to_string()
                on:click=move |_| {
                    let target = toggle_id.clone();
                    open_context_id.update(|cur| {
                        if cur.as_deref() == Some(target.as_str()) {
                            *cur = None;
                        } else {
                            *cur = Some(target);
                        }
                    });
                }
            >
                <Icon kind="more-vertical" />
            </button>
            <Show when=move || is_open.get() fallback=|| view! { <></> }>
                <div class="dropdown-menu node-context-menu" role="menu">
                    <Show when=move || !trash fallback=|| view! { <></> }>
                        <button type="button" role="menuitem" on:click=move |_| run_open.run(())>
                            <Icon kind=if is_folder { "folder" } else { "maximize" } />
                            <span>{move || tr(if is_folder { "files.open" } else { "files.preview" })}</span>
                        </button>
                    </Show>
                    <Show when=move || caps.can_download && !trash fallback=|| view! { <></> }>
                        <a role="menuitem" href=move || download_href.get_value() download on:click=move |_| open_context_id.set(None)>
                            <Icon kind="download" />
                            <span>{move || tr("files.download")}</span>
                        </a>
                    </Show>
                    <Show when=move || caps.can_share && !trash fallback=|| view! { <></> }>
                        <button type="button" role="menuitem" on:click=move |_| run_share.run(())>
                            <Icon kind="share" />
                            <span>{move || tr("files.share")}</span>
                        </button>
                    </Show>
                    <Show when=move || caps.can_favorite && !trash fallback=|| view! { <></> }>
                        <button type="button" role="menuitem" on:click=move |_| run_fav.run(())>
                            <Icon kind=if is_fav { "star-filled" } else { "star" } />
                            <span>{move || tr(if is_fav { "files.favorite_remove" } else { "files.favorite_add" })}</span>
                        </button>
                    </Show>
                    <Show when=move || caps.can_comment && !trash fallback=|| view! { <></> }>
                        <button type="button" role="menuitem" on:click=move |_| run_comments.run(())>
                            <Icon kind="comments" />
                            <span>{move || tr("files.comments")}</span>
                        </button>
                    </Show>
                    <Show when=move || caps.can_rename && !trash fallback=|| view! { <></> }>
                        <button type="button" role="menuitem" on:click=move |_| run_rename.run(())>
                            <Icon kind="rename" />
                            <span>{move || tr("files.rename")}</span>
                        </button>
                    </Show>
                    <Show when=move || caps.can_move && !trash fallback=|| view! { <></> }>
                        <button type="button" role="menuitem" on:click=move |_| run_move.run(())>
                            <Icon kind="move" />
                            <span>{move || tr("files.move")}</span>
                        </button>
                    </Show>
                    <Show when=move || !is_folder && !trash fallback=|| view! { <></> }>
                        <button type="button" role="menuitem" on:click=move |_| run_versions.run(())>
                            <Icon kind="versions" />
                            <span>{move || tr("files.versions")}</span>
                        </button>
                    </Show>
                    <button type="button" role="menuitem" on:click=move |_| run_details.run(())>
                        <Icon kind="info" />
                        <span>{move || tr("inspector.details")}</span>
                    </button>
                    <Show when=move || caps.can_delete fallback=|| view! { <></> }>
                        <button type="button" role="menuitem" class="danger-item" on:click=move |_| run_delete.run(())>
                            <Icon kind="delete" />
                            <span>{move || tr("files.delete")}</span>
                        </button>
                    </Show>
                </div>
            </Show>
        </div>
    }
}

#[component]
#[allow(clippy::too_many_arguments)]
fn FileGrid(
    items: RwSignal<Vec<FileItem>>,
    trash: bool,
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
        <div class="file-grid" data-testid="file-grid">
            <For each=move || items.get() key=|item| item.id.clone() let:item>
                <FileTile
                    item=item
                    trash=trash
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
fn FileTile(
    item: FileItem,
    trash: bool,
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
    let is_folder = item.is_folder();
    let is_image = item.is_image();
    let is_video = item.is_video();
    let is_audio = item.is_audio();
    let has_artwork = item.has_artwork;
    let mime_mismatch = item.mime_mismatch;
    let name_for_file = item.name.clone();
    let name_for_folder = item.name.clone();
    let updated_at = format_short_date_ms(item.updated_at);
    let size_text = format_size(item.size_bytes);
    let duration_badge = item.duration_secs.map(format_duration);
    let thumb_src = item.grid_thumbnail_url();
    let alt = item.name.clone();
    let type_icon = item_type_icon(&item);
    let badge_class = item_type_badge_class(&item);

    let id_for_selected = item.id.clone();
    let selected_id_for_check = item.id.clone();
    let selected_id_for_change = item.id.clone();
    let open_click = Callback::new({
        let item = item.clone();
        move |_| on_open.run(item.clone())
    });
    let compression_item = item.clone();
    let context_item = item.clone();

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
    } else if is_image || ((is_video || is_audio) && has_artwork) {
        view! {
            <button
                type="button"
                class="tile-preview tile-preview-media"
                aria-label=alt.clone()
                on:click=move |_| open_click.run(())
            >
                <img
                    class="tile-thumb"
                    src=thumb_src
                    alt=alt.clone()
                    loading="lazy"
                    width=THUMBNAIL_GRID_PX.to_string()
                    height=THUMBNAIL_GRID_PX.to_string()
                />
                {if is_video {
                    view! {
                        <span class="tile-play"><Icon kind="play" /></span>
                    }.into_any()
                } else {
                    ().into_any()
                }}
                {duration_badge.map(|dur| view! {
                    <span class="tile-duration-badge">{dur}</span>
                })}
            </button>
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
        let extra_class = if is_video {
            "tile-preview tile-preview-video"
        } else if is_audio {
            "tile-preview tile-preview-audio"
        } else {
            "tile-preview"
        };
        view! {
            <button
                type="button"
                class=extra_class
                aria-label=alt
                on:click=move |_| open_click.run(())
            >
                <Icon kind=icon_kind />
                {if is_video {
                    view! {
                        <span class="tile-play"><Icon kind="play" /></span>
                    }.into_any()
                } else {
                    ().into_any()
                }}
                {duration_badge.map(|dur| view! {
                    <span class="tile-duration-badge">{dur}</span>
                })}
            </button>
        }
        .into_any()
    };

    view! {
        <article
            class="file-tile"
            class:selected=move || selected_ids.get().contains(&id_for_selected)
            data-testid="file-tile"
        >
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
                <div class="tile-name-row">
                    <span class=badge_class aria-hidden="true">
                        <Icon kind=type_icon />
                    </span>
                    <Show
                        when=move || is_folder
                        fallback={
                            let name_for_file = name_for_file.clone();
                            move || view! {
                                <span class="file-name" dir="auto" title=name_for_file.clone()>
                                    {name_for_file.clone()}
                                </span>
                            }
                        }
                    >
                        <button
                            type="button"
                            class="btn btn-link file-name"
                            dir="auto"
                            title=name_for_folder.clone()
                            on:click=move |_| open_click.run(())
                        >{name_for_folder.clone()}</button>
                    </Show>
                    <NodeContextMenu
                        item=context_item
                        trash=trash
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

#[component]
#[allow(clippy::too_many_arguments)]
fn FileTable(
    items: RwSignal<Vec<FileItem>>,
    trash: bool,
    selectable: bool,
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
        <div class="table-scroll">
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
                </tbody>
            </table>
        </div>
    }
}

#[component]
#[allow(clippy::too_many_arguments)]
fn FileRow(
    item: FileItem,
    trash: bool,
    selectable: bool,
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
    let is_folder = item.is_folder();
    let mime_mismatch = item.mime_mismatch;
    let name_for_file = item.name.clone();
    let name_for_folder = item.name.clone();
    let updated_at = format_short_date_ms(item.updated_at);
    let size_text = format_size(item.size_bytes);
    let selected_id_for_check = item.id.clone();
    let selected_id_for_change = item.id.clone();
    let type_icon = item_type_icon(&item);
    let badge_class = item_type_badge_class(&item);
    let open_click = Callback::new({
        let item = item.clone();
        move |_| on_open.run(item.clone())
    });
    let compression_item = item.clone();
    let context_item = item.clone();

    view! {
        <tr data-testid="file-row">
            <td>
                <div class="row-name-cell">
                    <Show when=move || selectable fallback=|| view! { <></> }>
                        <label class="row-select-control">
                            <span class="visually-hidden">{move || tr("files.select_item")}</span>
                            <input
                                type="checkbox"
                                aria-label=move || tr("files.select_item")
                                prop:checked={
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
                    <span class=badge_class aria-hidden="true">
                        <Icon kind=type_icon />
                    </span>
                    <Show
                        when=move || is_folder
                        fallback={
                            let name_for_file = name_for_file.clone();
                            move || view! {
                                <button
                                    type="button"
                                    class="btn btn-link file-name"
                                    dir="auto"
                                    on:click=move |_| open_click.run(())
                                >{name_for_file.clone()}</button>
                            }
                        }
                    >
                        <button
                            type="button"
                            class="btn btn-link file-name"
                            dir="auto"
                            data-testid="folder-open"
                            on:click=move |_| open_click.run(())
                        >{name_for_folder.clone()}</button>
                    </Show>
                </div>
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
                <NodeContextMenu
                    item=context_item
                    trash=trash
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
                                <span dir="auto">{image.name.clone()}</span>
                                <small>{metadata}</small>
                            </button>
                        </article>
                    }
                }}
            </For>
        </div>
    }
}
