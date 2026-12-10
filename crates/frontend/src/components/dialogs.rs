//! File dialogs: rename, move, delete (trash / permanent), versions.
//!
//! All dialogs are plain `<div role="dialog" aria-modal="true">`
//! overlays (no native `<dialog>`, so behaviour is identical in every
//! target browser). Escape closes; the invoking button keeps focus
//! because the dialog unmounts and focus returns to it naturally.

use std::collections::HashSet;

use leptos::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::spawn_local;

use crate::api::{
    ApiError, FileItem, add_favorite, delete_file, get_node_path, list_files, list_versions,
    move_node, remove_favorite, restore_file, restore_version, update_file,
};
use crate::components::activity::ActivityTimeline;
use crate::components::comments::CommentsPanel;
use crate::components::icons::Icon;
use crate::components::nav::use_storage_refresh;
use crate::components::share_dialog::ShareDialog;
use crate::constants::MAX_NAME_CHARS;
use crate::format::{format_datetime_ms, format_duration, format_size};
use crate::i18n::{tr, tr_params};

/// Generic dialog shell: overlay + labelled dialog + Escape to close.
#[component]
pub fn Dialog(
    title_key: &'static str,
    #[prop(into)] on_close: Callback<()>,
    children: Children,
) -> impl IntoView {
    let close = on_close;
    view! {
        <div
            class="dialog-overlay"
            on:click=move |_| close.run(())
        >
            <div
                class="dialog"
                role="dialog"
                aria-modal="true"
                aria-label=move || tr(title_key)
                on:click=move |ev| ev.stop_propagation()
                on:keydown=move |ev: leptos::ev::KeyboardEvent| {
                    if ev.key() == "Escape" {
                        close.run(());
                    }
                }
            >
                <div class="dialog-header-row">
                    <h2>{move || tr(title_key)}</h2>
                    <button type="button" class="btn btn-icon" aria-label=move || tr("common.close") on:click=move |_| close.run(())>
                        <Icon kind="close" />
                    </button>
                </div>
                {children()}
                <div class="dialog-footer-actions">
                    <button type="button" class="btn" on:click=move |_| close.run(())>
                        {move || tr("common.cancel")}
                    </button>
                </div>
            </div>
        </div>
    }
}

/// Rename dialog. Sends `base_version` so a concurrent rename returns
/// 409 instead of silently winning (doc 02 FR-F5).
#[component]
pub fn RenameDialog(
    file: FileItem,
    #[prop(into)] on_close: Callback<()>,
    #[prop(into)] on_renamed: Callback<()>,
) -> impl IntoView {
    let name: RwSignal<String> = RwSignal::new(file.name.clone());
    let error: RwSignal<Option<ApiError>> = RwSignal::new(None);
    let file_id = file.id.clone();
    let base_version = file.version;

    let submit = move |_| {
        let new_name = name.get();
        if new_name.trim().is_empty() || new_name.chars().count() > MAX_NAME_CHARS {
            error.set(Some(ApiError {
                status: 0,
                code: "validation_failed".to_string(),
                request_id: None,
            }));
            return;
        }
        let file_id = file_id.clone();
        let on_renamed = on_renamed;
        let on_close = on_close;
        spawn_local(async move {
            match update_file(&file_id, Some(&new_name), base_version).await {
                Ok(_) => {
                    on_renamed.run(());
                    on_close.run(());
                }
                Err(err) => error.set(Some(err)),
            }
        });
    };

    view! {
        <Dialog title_key="files.rename_title" on_close=on_close>
            <label class="form-field">
                <span>{move || tr("files.name")}</span>
                <input
                    type="text"
                    data-testid="rename-input"
                    prop:value=move || name.get()
                    on:input=move |ev| name.set(event_target_value(&ev))
                />
            </label>
            <Show when=move || error.get().is_some() fallback=|| view! { <></> }>
                <p class="error" role="alert">
                    {move || error.get().map(|err| err.message()).unwrap_or_default()}
                </p>
            </Show>
            <button type="button" class="btn btn-primary" data-testid="rename-submit" on:click=submit>
                {move || tr("common.save")}
            </button>
        </Dialog>
    }
}

/// Move dialog: destination is a folder chosen from the account's
/// root folders (the list is the root listing filtered to folders)
/// or the root itself. Moving uses the dedicated move endpoint
/// (`POST /api/v1/nodes/{id}/move`, Phase 1 item 1.6).
#[component]
pub fn MoveDialog(
    file: FileItem,
    #[prop(into)] on_close: Callback<()>,
    #[prop(into)] on_moved: Callback<()>,
) -> impl IntoView {
    let folders: RwSignal<Vec<FileItem>> = RwSignal::new(Vec::new());
    let destination: RwSignal<Option<String>> = RwSignal::new(None);
    let error: RwSignal<Option<ApiError>> = RwSignal::new(None);
    let file_id = file.id.clone();
    let base_version = file.version;

    // Load all folders once (flat list; names disambiguate in the UI).
    {
        spawn_local(async move {
            if let Ok(list) = list_files(None, None, false, None, None, None).await {
                folders.set(
                    list.items
                        .into_iter()
                        .filter(|item| item.is_folder())
                        .collect(),
                );
            }
        });
    }

    let submit = move |_| {
        let file_id = file_id.clone();
        let destination = destination.get();
        let on_moved = on_moved;
        let on_close = on_close;
        spawn_local(async move {
            match move_node(&file_id, destination.as_deref(), base_version).await {
                Ok(_) => {
                    on_moved.run(());
                    on_close.run(());
                }
                Err(err) => error.set(Some(err)),
            }
        });
    };

    view! {
        <Dialog title_key="files.move_title" on_close=on_close>
            <label class="form-field">
                <span>{move || tr("files.move_to")}</span>
                <select
                    data-testid="move-destination"
                    on:change=move |ev| {
                        let value = event_target_value(&ev);
                        destination.set(if value.is_empty() { None } else { Some(value) });
                    }
                >
                    <option value="">{move || tr("files.breadcrumb_root")}</option>
                    <For each=move || folders.get() key=|folder| folder.id.clone() let:folder>
                        <option value=folder.id.clone()>{folder.name.clone()}</option>
                    </For>
                </select>
            </label>
            <Show when=move || error.get().is_some() fallback=|| view! { <></> }>
                <p class="error" role="alert">
                    {move || error.get().map(|err| err.message()).unwrap_or_default()}
                </p>
            </Show>
            <button type="button" class="btn btn-primary" data-testid="move-submit" on:click=submit>
                {move || tr("files.move")}
            </button>
        </Dialog>
    }
}

/// Delete dialog: trash (default) or permanent delete (trash view only).
#[component]
pub fn DeleteDialog(
    file: FileItem,
    permanent: bool,
    #[prop(into)] on_close: Callback<()>,
    #[prop(into)] on_deleted: Callback<()>,
) -> impl IntoView {
    let storage_refresh = use_storage_refresh();
    let error: RwSignal<Option<ApiError>> = RwSignal::new(None);
    let file_id = file.id.clone();
    let file_name = file.name.clone();

    let submit = move |_| {
        let file_id = file_id.clone();
        let on_deleted = on_deleted;
        let on_close = on_close;
        spawn_local(async move {
            match delete_file(&file_id, permanent).await {
                Ok(()) => {
                    if let Some(refresh) = storage_refresh {
                        refresh.0.update(|n| *n += 1);
                    }
                    on_deleted.run(());
                    on_close.run(());
                }
                Err(err) => error.set(Some(err)),
            }
        });
    };

    view! {
        <Dialog title_key="files.delete_title" on_close=on_close>
            <p>{move || tr("files.delete_confirm")}</p>
            <p><strong>{file_name}</strong></p>
            <Show when=move || permanent fallback=|| view! { <></> }>
                <p class="error">{move || tr("files.delete_permanent")}</p>
            </Show>
            <Show when=move || error.get().is_some() fallback=|| view! { <></> }>
                <p class="error" role="alert">
                    {move || error.get().map(|err| err.message()).unwrap_or_default()}
                </p>
            </Show>
            <button type="button" class="btn btn-danger" data-testid="delete-confirm" on:click=submit>
                {move || tr("common.delete")}
            </button>
        </Dialog>
    }
}

/// Versions dialog: list versions, restore an old one (doc 02 FR-V1).
#[component]
pub fn VersionsDialog(
    file: FileItem,
    #[prop(into)] on_close: Callback<()>,
    #[prop(into)] on_restored: Callback<()>,
) -> impl IntoView {
    let versions: RwSignal<Vec<crate::api::FileVersion>> = RwSignal::new(Vec::new());
    let error: RwSignal<Option<ApiError>> = RwSignal::new(None);
    let file_id = file.id.clone();

    {
        let file_id = file_id.clone();
        spawn_local(async move {
            match list_versions(&file_id).await {
                Ok(list) => versions.set(list.items),
                Err(err) => error.set(Some(err)),
            }
        });
    }

    view! {
        <Dialog title_key="files.versions_title" on_close=on_close>
            <ul class="version-list">
                <For
                    each=move || versions.get()
                    key=|version| version.id.clone()
                    let:version
                >
                    <li>
                        <span>{move || tr("files.version")} " " {version.version}</span>
                        <span>{crate::format::format_size(version.size_bytes)}</span>
                        <span>{crate::format::format_timestamp_ms(version.created_at)}</span>
                        <VersionRestoreButton
                            file_id=file_id.clone()
                            version_id=version.id.clone()
                            on_restored=on_restored
                        />
                    </li>
                </For>
            </ul>
            <Show when=move || error.get().is_some() fallback=|| view! { <></> }>
                <p class="error" role="alert">
                    {move || error.get().map(|err| err.message()).unwrap_or_default()}
                </p>
            </Show>
        </Dialog>
    }
}

#[component]
fn VersionRestoreButton(
    file_id: String,
    version_id: String,
    #[prop(into)] on_restored: Callback<()>,
) -> impl IntoView {
    let restore = move |_| {
        let file_id = file_id.clone();
        let version_id = version_id.clone();
        let on_restored = on_restored;
        spawn_local(async move {
            if restore_version(&file_id, &version_id).await.is_ok() {
                on_restored.run(());
            }
        });
    };
    view! {
        <button type="button" class="btn" on:click=restore>
            {move || tr("files.restore_version")}
        </button>
    }
}

/// Trash restore button (used by the trash view).
#[component]
pub fn TrashRestoreButton(
    file: FileItem,
    #[prop(into)] on_restored: Callback<()>,
) -> impl IntoView {
    let storage_refresh = use_storage_refresh();
    let file_id = file.id.clone();
    let restore = move |_| {
        let file_id = file_id.clone();
        let on_restored = on_restored;
        spawn_local(async move {
            if restore_file(&file_id).await.is_ok() {
                if let Some(refresh) = storage_refresh {
                    refresh.0.update(|n| *n += 1);
                }
                on_restored.run(());
            }
        });
    };
    view! {
        <button type="button" class="btn" data-testid="restore-button" on:click=restore>
            {move || tr("files.restore")}
        </button>
    }
}

/// Bulk move dialog for one or more selected nodes.
#[component]
pub fn BulkMoveDialog(
    items: Vec<FileItem>,
    #[prop(into)] on_close: Callback<()>,
    #[prop(into)] on_moved: Callback<()>,
) -> impl IntoView {
    let folders: RwSignal<Vec<FileItem>> = RwSignal::new(Vec::new());
    let destination: RwSignal<Option<String>> = RwSignal::new(None);
    let error: RwSignal<Option<ApiError>> = RwSignal::new(None);
    let busy: RwSignal<bool> = RwSignal::new(false);
    let targets = StoredValue::new(items);

    spawn_local(async move {
        if let Ok(list) = list_files(None, None, false, None, None, None).await {
            let selected_ids: std::collections::HashSet<String> =
                targets.get_value().iter().map(|i| i.id.clone()).collect();
            folders.set(
                list.items
                    .into_iter()
                    .filter(|item| item.is_folder() && !selected_ids.contains(&item.id))
                    .collect(),
            );
        }
    });

    let submit = move |_| {
        let items = targets.get_value();
        let dest = destination.get();
        let on_moved = on_moved;
        let on_close = on_close;
        busy.set(true);
        spawn_local(async move {
            let mut first_err = None;
            for item in items {
                if let Err(err) = move_node(&item.id, dest.as_deref(), item.version).await
                    && first_err.is_none()
                {
                    first_err = Some(err);
                }
            }
            busy.set(false);
            if let Some(err) = first_err {
                error.set(Some(err));
            } else {
                on_moved.run(());
                on_close.run(());
            }
        });
    };

    view! {
        <Dialog title_key="files.move_title" on_close=on_close>
            <label class="form-field">
                <span>{move || tr("files.move_to")}</span>
                <select
                    data-testid="bulk-move-destination"
                    on:change=move |ev| {
                        let value = event_target_value(&ev);
                        destination.set(if value.is_empty() { None } else { Some(value) });
                    }
                >
                    <option value="">{move || tr("files.breadcrumb_root")}</option>
                    <For each=move || folders.get() key=|folder| folder.id.clone() let:folder>
                        <option value=folder.id.clone()>{folder.name.clone()}</option>
                    </For>
                </select>
            </label>
            <Show when=move || error.get().is_some() fallback=|| view! { <></> }>
                <p class="error" role="alert">
                    {move || error.get().map(|err| err.message()).unwrap_or_default()}
                </p>
            </Show>
            <button
                type="button"
                class="btn btn-primary"
                disabled=move || busy.get()
                on:click=submit
            >
                {move || tr("files.move")}
            </button>
        </Dialog>
    }
}

/// Bulk delete confirmation dialog for selected nodes.
#[component]
pub fn BulkDeleteDialog(
    items: Vec<FileItem>,
    permanent: bool,
    #[prop(into)] on_close: Callback<()>,
    #[prop(into)] on_deleted: Callback<()>,
) -> impl IntoView {
    let storage_refresh = use_storage_refresh();
    let error: RwSignal<Option<ApiError>> = RwSignal::new(None);
    let busy: RwSignal<bool> = RwSignal::new(false);
    let count = items.len();
    let targets = StoredValue::new(items);

    let submit = move |_| {
        let items = targets.get_value();
        let on_deleted = on_deleted;
        let on_close = on_close;
        busy.set(true);
        spawn_local(async move {
            let mut first_err = None;
            for item in items {
                if let Err(err) = delete_file(&item.id, permanent).await
                    && first_err.is_none()
                {
                    first_err = Some(err);
                }
            }
            busy.set(false);
            if let Some(refresh) = storage_refresh {
                refresh.0.update(|n| *n += 1);
            }
            if let Some(err) = first_err {
                error.set(Some(err));
            } else {
                on_deleted.run(());
                on_close.run(());
            }
        });
    };

    view! {
        <Dialog title_key="files.delete_title" on_close=on_close>
            <p>{move || tr("files.delete_confirm")}</p>
            <p>
                <strong>
                    {move || tr_params("files.selected_items", &[("count", &count.to_string())])}
                </strong>
            </p>
            <Show when=move || permanent fallback=|| view! { <></> }>
                <p class="error">{move || tr("files.delete_permanent")}</p>
            </Show>
            <Show when=move || error.get().is_some() fallback=|| view! { <></> }>
                <p class="error" role="alert">
                    {move || error.get().map(|err| err.message()).unwrap_or_default()}
                </p>
            </Show>
            <button
                type="button"
                class="btn btn-danger"
                disabled=move || busy.get()
                on:click=submit
            >
                {move || tr("common.delete")}
            </button>
        </Dialog>
    }
}

/// Friendly media type label for the inspector ("WEBP Image",
/// "MP4 Video") instead of the raw MIME type ("image/webp"). The
/// format token comes from the file data — the extension when the name
/// has one, else the MIME subtype — and the surrounding words from the
/// `inspector.type_*` locale keys.
pub fn friendly_type_label(file: &FileItem) -> String {
    if file.is_folder() {
        return tr("files.folder_kind");
    }
    let mime = file.mime();
    if mime.is_empty() {
        return tr("files.unknown_type");
    }
    let format = file_format_token(file, &mime);
    let key = if file.is_image() {
        "inspector.type_image"
    } else if file.is_video() {
        "inspector.type_video"
    } else if file.is_audio() {
        "inspector.type_audio"
    } else {
        "inspector.type_document"
    };
    tr_params(key, &[("format", &format)])
}

/// Uppercase format token for [`friendly_type_label`]: the file
/// extension when present, else the MIME subtype before any `+` suffix
/// (e.g. `svg+xml` → `SVG`).
fn file_format_token(file: &FileItem, mime: &str) -> String {
    if let Some((_, ext)) = file.name.rsplit_once('.')
        && !ext.is_empty()
        && !ext.contains('/')
    {
        return ext.to_ascii_uppercase();
    }
    mime.split('/')
        .nth(1)
        .unwrap_or_default()
        .split('+')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase()
}

/// Reusable Details + Activity + Comments inspector for any node (used
/// by the Details modal and the right-hand preview panels).
#[component]
pub fn NodeInspectorTabs(file: FileItem) -> impl IntoView {
    let tab: RwSignal<&'static str> = RwSignal::new("details");
    let location_path: RwSignal<Option<String>> = RwSignal::new(None);
    let file_id = file.id.clone();

    {
        let file_id = file_id.clone();
        spawn_local(async move {
            if let Ok(segments) = get_node_path(&file_id).await {
                let mut names: Vec<String> = segments.into_iter().map(|seg| seg.name).collect();
                if names.len() > 1 {
                    names.pop();
                }
                if !names.is_empty() {
                    location_path.set(Some(names.join(" / ")));
                }
            }
        });
    }

    let type_label = friendly_type_label(&file);
    let size_label = format_size(file.size_bytes);
    let modified_label = format_datetime_ms(file.updated_at);
    let created_label = format_datetime_ms(file.created_at);
    let dimensions = match (file.width, file.height) {
        (Some(w), Some(h)) => Some(format!("{w} × {h}")),
        _ => None,
    };
    let duration = file.duration_secs.map(format_duration);
    let codec = file.codec.clone();
    let camera = file.camera.clone();
    let checksum = file.checksum.clone();
    let is_folder = file.is_folder();
    let file_id_for_activity = file.id.clone();
    let file_id_for_comments = file.id.clone();

    view! {
        <div class="inspector-tabs" role="tablist">
            <button
                type="button"
                role="tab"
                class="inspector-tab"
                class:active=move || tab.get() == "details"
                aria-selected=move || (tab.get() == "details").to_string()
                on:click=move |_| tab.set("details")
            >
                <Icon kind="info" />
                <span>{move || tr("inspector.details")}</span>
            </button>
            <Show when=move || !is_folder fallback=|| view! { <></> }>
                <button
                    type="button"
                    role="tab"
                    class="inspector-tab"
                    class:active=move || tab.get() == "activity"
                    aria-selected=move || (tab.get() == "activity").to_string()
                    on:click=move |_| tab.set("activity")
                >
                    <Icon kind="clock" />
                    <span>{move || tr("nav.activity")}</span>
                </button>
                <button
                    type="button"
                    role="tab"
                    class="inspector-tab"
                    class:active=move || tab.get() == "comments"
                    aria-selected=move || (tab.get() == "comments").to_string()
                    on:click=move |_| tab.set("comments")
                >
                    <Icon kind="comments" />
                    <span>{move || tr("files.comments")}</span>
                </button>
            </Show>
        </div>

        <Show when=move || tab.get() == "details" fallback=|| view! { <></> }>
            <dl class="inspector-grid">
                <div>
                    <dt>{move || tr("inspector.type")}</dt>
                    <dd>{type_label.clone()}</dd>
                </div>
                <div>
                    <dt>{move || tr("files.modified")}</dt>
                    <dd>{modified_label.clone()}</dd>
                </div>
                {dimensions.clone().map(|dim| view! {
                    <div>
                        <dt>{move || tr("inspector.dimensions")}</dt>
                        <dd>{dim}</dd>
                    </div>
                })}
                <div>
                    <dt>{move || tr("inspector.created")}</dt>
                    <dd>{created_label.clone()}</dd>
                </div>
                <div>
                    <dt>{move || tr("files.size")}</dt>
                    <dd>{size_label.clone()}</dd>
                </div>
                {duration.clone().map(|dur| view! {
                    <div>
                        <dt>{move || tr("video.duration")}</dt>
                        <dd>{dur}</dd>
                    </div>
                })}
                {codec.clone().map(|c| view! {
                    <div>
                        <dt>{move || tr("inspector.codec")}</dt>
                        <dd>{c}</dd>
                    </div>
                })}
                {camera.clone().map(|cam| view! {
                    <div>
                        <dt>{move || tr("inspector.camera")}</dt>
                        <dd>{cam}</dd>
                    </div>
                })}
                <Show when=move || location_path.get().is_some() fallback=|| view! { <></> }>
                    <div>
                        <dt>{move || tr("inspector.location")}</dt>
                        <dd dir="auto">{move || location_path.get().unwrap_or_default()}</dd>
                    </div>
                </Show>
                {checksum.clone().map(|sum| view! {
                    <div class="inspector-wide">
                        <dt>{move || tr("inspector.checksum")}</dt>
                        <dd class="mono-text">{sum}</dd>
                    </div>
                })}
            </dl>
        </Show>

        <Show when=move || tab.get() == "activity" fallback=|| view! { <></> }>
            <div class="inspector-subpanel">
                <ActivityTimeline file_id=Some(file_id_for_activity.clone()) />
            </div>
        </Show>

        <Show when=move || tab.get() == "comments" fallback=|| view! { <></> }>
            <div class="inspector-subpanel">
                <CommentsPanel file_id=file_id_for_comments.clone() />
            </div>
        </Show>
    }
}

/// Trigger sequential browser downloads for all downloadable items in `items`.
pub fn trigger_bulk_download(items: &[FileItem]) {
    let Some(document) = web_sys::window().and_then(|w| w.document()) else {
        return;
    };
    let Some(body) = document.body() else {
        return;
    };
    for item in items.iter().filter(|i| i.capabilities.can_download) {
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

/// Shared floating bottom selection toolbar for media libraries (Images, Videos, Music).
#[component]
pub fn MediaSelectionBar(
    selected_ids: RwSignal<HashSet<String>>,
    items: RwSignal<Vec<FileItem>>,
    share_target: RwSignal<Option<FileItem>>,
    bulk_move_open: RwSignal<bool>,
    bulk_delete_open: RwSignal<bool>,
    #[prop(into)] on_reload: Callback<()>,
) -> AnyView {
    view! {
        <Show when=move || !selected_ids.get().is_empty() fallback=|| view! { <></> }>
            {move || {
                let ids = selected_ids.get();
                let sel: Vec<FileItem> = items
                    .get()
                    .into_iter()
                    .filter(|item| ids.contains(&item.id))
                    .collect();
                let count = sel.len();
                if count == 0 {
                    return ().into_any();
                }
                let total_size: u64 = sel.iter().map(|i| i.size_bytes).sum();
                let share_single = if count == 1 {
                    sel.first().filter(|i| i.capabilities.can_share).cloned()
                } else {
                    None
                };
                let all_fav = sel.iter().all(|i| i.is_favorite);
                let sel_download = sel.clone();
                let sel_fav = sel.clone();
                view! {
                    <div class="selection-toolbar-floating" role="toolbar" data-testid="selection-toolbar">
                        <button
                            type="button"
                            class="btn btn-icon"
                            aria-label=move || tr("files.clear_selection")
                            on:click=move |_| selected_ids.set(HashSet::new())
                        >
                            <Icon kind="close" />
                        </button>
                        <span class="selection-count">
                            {move || tr_params("files.selected_with_size", &[("count", &count.to_string()), ("size", &format_size(total_size))])}
                        </span>
                        <div class="selection-actions">
                            {share_single.map(|item| view! {
                                <button
                                    type="button"
                                    class="btn btn-icon"
                                    aria-label=move || tr("files.share")
                                    on:click=move |_| share_target.set(Some(item.clone()))
                                >
                                    <Icon kind="share" />
                                </button>
                            })}
                            <button
                                type="button"
                                class="btn btn-icon"
                                aria-label=move || tr("files.download")
                                on:click=move |_| trigger_bulk_download(&sel_download)
                            >
                                <Icon kind="download" />
                            </button>
                            <button
                                type="button"
                                class="btn btn-icon"
                                aria-label=move || tr("files.move")
                                on:click=move |_| bulk_move_open.set(true)
                            >
                                <Icon kind="move" />
                            </button>
                            <button
                                type="button"
                                class="btn btn-icon"
                                class:fav-active=all_fav
                                aria-label=move || tr(if all_fav { "files.favorite_remove" } else { "files.favorite_add" })
                                on:click=move |_| {
                                    let targets = sel_fav.clone();
                                    spawn_local(async move {
                                        for item in targets {
                                            if !item.capabilities.can_favorite {
                                                continue;
                                            }
                                            let _ = if all_fav {
                                                remove_favorite(&item.id).await
                                            } else {
                                                add_favorite(&item.id).await
                                            };
                                        }
                                        selected_ids.set(HashSet::new());
                                        on_reload.run(());
                                    });
                                }
                            >
                                <Icon kind=if all_fav { "star-filled" } else { "star" } />
                            </button>
                            <button
                                type="button"
                                class="btn btn-icon btn-danger"
                                aria-label=move || tr("files.delete")
                                on:click=move |_| bulk_delete_open.set(true)
                            >
                                <Icon kind="delete" />
                            </button>
                        </div>
                    </div>
                }.into_any()
            }}
        </Show>
    }
    .into_any()
}

/// Signal bundle for file/node action modals shared by Files and media views.
#[derive(Clone, Copy)]
pub struct NodeModalState {
    pub rename_target: RwSignal<Option<FileItem>>,
    pub move_target: RwSignal<Option<FileItem>>,
    pub delete_target: RwSignal<Option<FileItem>>,
    pub bulk_move_open: RwSignal<bool>,
    pub bulk_delete_open: RwSignal<bool>,
    pub versions_target: RwSignal<Option<FileItem>>,
    pub share_target: RwSignal<Option<FileItem>>,
    pub details_target: RwSignal<Option<FileItem>>,
    pub comments_target: RwSignal<Option<FileItem>>,
}

impl NodeModalState {
    pub fn new() -> Self {
        Self {
            rename_target: RwSignal::new(None),
            move_target: RwSignal::new(None),
            delete_target: RwSignal::new(None),
            bulk_move_open: RwSignal::new(false),
            bulk_delete_open: RwSignal::new(false),
            versions_target: RwSignal::new(None),
            share_target: RwSignal::new(None),
            details_target: RwSignal::new(None),
            comments_target: RwSignal::new(None),
        }
    }
}

/// Shared modal host for node operations (rename, move, delete, bulk move/delete,
/// versions, share, details, comments).
#[component]
pub fn NodeDialogs(
    modals: NodeModalState,
    trash: bool,
    selected_ids: RwSignal<HashSet<String>>,
    items: RwSignal<Vec<FileItem>>,
    #[prop(into)] on_reload: Callback<()>,
) -> AnyView {
    let selected_items = move || -> Vec<FileItem> {
        let ids = selected_ids.get();
        items
            .get()
            .into_iter()
            .filter(|item| ids.contains(&item.id))
            .collect()
    };

    view! {
        <>
            <Show when=move || modals.rename_target.get().is_some() fallback=|| view! { <></> }>
                {move || modals.rename_target.get().map(|file| view! {
                    <RenameDialog file=file on_close=move || modals.rename_target.set(None) on_renamed=move || on_reload.run(()) />
                }.into_any())}
            </Show>
            <Show when=move || modals.move_target.get().is_some() fallback=|| view! { <></> }>
                {move || modals.move_target.get().map(|file| view! {
                    <MoveDialog file=file on_close=move || modals.move_target.set(None) on_moved=move || on_reload.run(()) />
                }.into_any())}
            </Show>
            <Show when=move || modals.delete_target.get().is_some() fallback=|| view! { <></> }>
                {move || modals.delete_target.get().map(|file| view! {
                    <DeleteDialog file=file permanent=trash on_close=move || modals.delete_target.set(None) on_deleted=move || on_reload.run(()) />
                }.into_any())}
            </Show>
            <Show when=move || modals.bulk_move_open.get() fallback=|| view! { <></> }>
                {move || view! {
                    <BulkMoveDialog
                        items=selected_items().into_iter().filter(|i| i.capabilities.can_move).collect()
                        on_close=move || modals.bulk_move_open.set(false)
                        on_moved=move || {
                            selected_ids.set(HashSet::new());
                            on_reload.run(());
                        }
                    />
                }.into_any()}
            </Show>
            <Show when=move || modals.bulk_delete_open.get() fallback=|| view! { <></> }>
                {move || view! {
                    <BulkDeleteDialog
                        items=selected_items().into_iter().filter(|i| i.capabilities.can_delete).collect()
                        permanent=trash
                        on_close=move || modals.bulk_delete_open.set(false)
                        on_deleted=move || {
                            selected_ids.set(HashSet::new());
                            on_reload.run(());
                        }
                    />
                }.into_any()}
            </Show>
            <Show when=move || modals.versions_target.get().is_some() fallback=|| view! { <></> }>
                {move || modals.versions_target.get().map(|file| view! {
                    <VersionsDialog file=file on_close=move || modals.versions_target.set(None) on_restored=move || on_reload.run(()) />
                }.into_any())}
            </Show>
            <Show when=move || modals.share_target.get().is_some() fallback=|| view! { <></> }>
                {move || modals.share_target.get().map(|file| view! {
                    <ShareDialog file=file on_close=move || modals.share_target.set(None) />
                }.into_any())}
            </Show>
            <Show when=move || modals.details_target.get().is_some() fallback=|| view! { <></> }>
                {move || modals.details_target.get().map(|file| view! {
                    <DetailsDialog file=file on_close=move || modals.details_target.set(None) />
                }.into_any())}
            </Show>
            <Show when=move || modals.comments_target.get().is_some() fallback=|| view! { <></> }>
                {move || modals.comments_target.get().map(|file| view! {
                    <div class="dialog-overlay" on:click=move |_| modals.comments_target.set(None)>
                        <div class="dialog comments-dialog" role="dialog" aria-modal="true" on:click=move |ev| ev.stop_propagation()>
                            <div class="dialog-header-row">
                                <h2 dir="auto">{file.name.clone()}</h2>
                                <button type="button" class="btn btn-icon" aria-label=move || tr("common.close") on:click=move |_| modals.comments_target.set(None)>
                                    <Icon kind="close" />
                                </button>
                            </div>
                            <CommentsPanel file_id=file.id.clone() />
                        </div>
                    </div>
                }.into_any())}
            </Show>
        </>
    }
    .into_any()
}

/// Modal dialog showing full node Details / Activity / Comments.
#[component]
pub fn DetailsDialog(file: FileItem, #[prop(into)] on_close: Callback<()>) -> AnyView {
    let name = file.name.clone();
    view! {
        <Dialog title_key="inspector.details" on_close=on_close>
            <p class="details-dialog-name" dir="auto"><strong>{name}</strong></p>
            <NodeInspectorTabs file=file />
        </Dialog>
    }
    .into_any()
}
