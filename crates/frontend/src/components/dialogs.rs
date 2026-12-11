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
    ApiError, FileItem, add_favorite, bulk_delete_trash, bulk_restore_trash, delete_file,
    fetch_text, get_file, get_node_path, list_files, list_versions, move_node, remove_favorite,
    restore_file, restore_version, update_file,
};
use crate::components::activity::ActivityTimeline;
use crate::components::comments::CommentsPanel;
use crate::components::file_name::FileName;
use crate::components::icons::Icon;
use crate::components::nav::use_storage_refresh;
use crate::components::share_dialog::ShareDialog;
use crate::constants::{MAX_NAME_CHARS, PREVIEW_MAX_BYTES};
use crate::dom::focus_element_by_id;
use crate::format::{format_datetime_ms, format_duration, format_size, resolution_class};
use crate::i18n::{tr, tr_params};

/// A 409 on rename is "already applied" when the server's current
/// name already equals the requested name (FL-47): the first rename
/// succeeded, the UI never applied it, and the retry used the stale
/// `base_version`. Treat it as success + refetch, never as an error.
pub fn is_already_applied_rename(
    error: &ApiError,
    current_name: &str,
    requested_name: &str,
) -> bool {
    error.status == 409 && current_name == requested_name
}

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
/// 409 instead of silently winning (doc 02 FR-F5). FL-47: the server
/// response is applied in place (via `on_renamed_item`) AND the list
/// is refetched, so the rename shows immediately; a 409 where the
/// current name already equals the requested name means the rename
/// was already applied — treat as success, never surface a
/// stale-version conflict.
#[component]
pub fn RenameDialog(
    file: FileItem,
    #[prop(into)] on_close: Callback<()>,
    #[prop(into)] on_renamed: Callback<()>,
    #[prop(optional, into)] on_renamed_item: Option<Callback<FileItem>>,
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
        let requested_name = new_name.clone();
        let on_renamed = on_renamed;
        let on_renamed_item = on_renamed_item;
        let on_close = on_close;
        spawn_local(async move {
            match update_file(&file_id, Some(&new_name), base_version).await {
                Ok(updated) => {
                    if let Some(callback) = on_renamed_item {
                        callback.run(updated);
                    }
                    on_renamed.run(());
                    on_close.run(());
                }
                Err(err) if err.status == 409 => {
                    // The rename may already have applied (the first
                    // attempt succeeded server-side while the UI never
                    // showed it). Re-read the current row before
                    // deciding this is a real conflict.
                    match get_file(&file_id).await {
                        Ok(current)
                            if is_already_applied_rename(&err, &current.name, &requested_name) =>
                        {
                            if let Some(callback) = on_renamed_item {
                                callback.run(current);
                            }
                            on_renamed.run(());
                            on_close.run(());
                        }
                        _ => error.set(Some(err)),
                    }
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
    // Partial bulk failure: (succeeded, failed) — shown with the
    // count instead of a raw error code.
    let partial: RwSignal<Option<(usize, usize)>> = RwSignal::new(None);
    let busy: RwSignal<bool> = RwSignal::new(false);
    let count = items.len();
    let targets = StoredValue::new(items);

    let submit = move |_| {
        let items = targets.get_value();
        let on_deleted = on_deleted;
        let on_close = on_close;
        busy.set(true);
        spawn_local(async move {
            if permanent {
                // FL-23: permanent delete of trashed nodes goes
                // through the bulk endpoint (one request, per-item
                // results) instead of one request per file.
                let ids: Vec<String> = items.iter().map(|item| item.id.clone()).collect();
                match bulk_delete_trash(&ids).await {
                    Ok(outcome) => {
                        busy.set(false);
                        if let Some(refresh) = storage_refresh {
                            refresh.0.update(|n| *n += 1);
                        }
                        if outcome.failed == 0 {
                            on_deleted.run(());
                            on_close.run(());
                        } else {
                            partial.set(Some((outcome.succeeded, outcome.failed)));
                        }
                    }
                    Err(err) => {
                        busy.set(false);
                        error.set(Some(err));
                    }
                }
                return;
            }
            // Sending to trash has no bulk endpoint: one request
            // per file, first error wins.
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
            <Show when=move || partial.get().is_some() fallback=|| view! { <></> }>
                <p class="error" role="alert">
                    {move || {
                        let (succeeded, failed) = partial.get().unwrap_or((0, 0));
                        tr_params(
                            "files.bulk_delete_partial",
                            &[
                                ("succeeded", &succeeded.to_string()),
                                ("failed", &failed.to_string()),
                            ],
                        )
                    }}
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

/// Bulk restore confirmation dialog for selected trashed nodes
/// (FL-37): count + confirm, one bulk request (`POST
/// /api/v1/trash/restore`), per-item results. A partial failure
/// shows how many succeeded/failed instead of a raw error code.
#[component]
pub fn BulkRestoreDialog(
    items: Vec<FileItem>,
    #[prop(into)] on_close: Callback<()>,
    #[prop(into)] on_restored: Callback<()>,
) -> impl IntoView {
    let storage_refresh = use_storage_refresh();
    let error: RwSignal<Option<ApiError>> = RwSignal::new(None);
    let partial: RwSignal<Option<(usize, usize)>> = RwSignal::new(None);
    let busy: RwSignal<bool> = RwSignal::new(false);
    let count = items.len();
    let targets = StoredValue::new(items);

    let submit = move |_| {
        let items = targets.get_value();
        let on_restored = on_restored;
        let on_close = on_close;
        busy.set(true);
        spawn_local(async move {
            let ids: Vec<String> = items.iter().map(|item| item.id.clone()).collect();
            match bulk_restore_trash(&ids).await {
                Ok(outcome) => {
                    busy.set(false);
                    if let Some(refresh) = storage_refresh {
                        refresh.0.update(|n| *n += 1);
                    }
                    if outcome.failed == 0 {
                        on_restored.run(());
                        on_close.run(());
                    } else {
                        partial.set(Some((outcome.succeeded, outcome.failed)));
                    }
                }
                Err(err) => {
                    busy.set(false);
                    error.set(Some(err));
                }
            }
        });
    };

    view! {
        <Dialog title_key="files.restore_title" on_close=on_close>
            <p>{move || tr("files.restore_confirm")}</p>
            <p>
                <strong>
                    {move || tr_params("files.selected_items", &[("count", &count.to_string())])}
                </strong>
            </p>
            <Show when=move || error.get().is_some() fallback=|| view! { <></> }>
                <p class="error" role="alert">
                    {move || error.get().map(|err| err.message()).unwrap_or_default()}
                </p>
            </Show>
            <Show when=move || partial.get().is_some() fallback=|| view! { <></> }>
                <p class="error" role="alert">
                    {move || {
                        let (succeeded, failed) = partial.get().unwrap_or((0, 0));
                        tr_params(
                            "files.bulk_restore_partial",
                            &[
                                ("succeeded", &succeeded.to_string()),
                                ("failed", &failed.to_string()),
                            ],
                        )
                    }}
                </p>
            </Show>
            <button
                type="button"
                class="btn btn-primary"
                disabled=move || busy.get()
                on:click=submit
            >
                {move || tr("files.restore")}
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

/// What kind of inline preview a document gets (FL-04, pure).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewKind {
    /// Embedded viewer (`<iframe>`).
    Pdf,
    /// Fetched text in a scrollable `<pre>`.
    Text,
    /// Explicit "preview not available — download instead" state.
    Unavailable,
}

/// Decide the preview kind from the server-provided MIME type
/// (FL-04). `text/*` and JSON/XML cover plain text, markdown and
/// code; PDF gets the embedded viewer (the name fallback covers a
/// PDF whose MIME was not detected). Everything else — office
/// files, archives, executables — is explicitly unpreviewable,
/// never a blank panel.
pub fn preview_kind(file: &FileItem) -> PreviewKind {
    let mime = file.mime();
    if mime == "application/pdf" || file.name.to_lowercase().ends_with(".pdf") {
        return PreviewKind::Pdf;
    }
    if mime.starts_with("text/")
        || matches!(
            mime.as_str(),
            "application/json" | "application/xml" | "application/javascript"
        )
    {
        return PreviewKind::Text;
    }
    PreviewKind::Unavailable
}

/// Inline document preview (FL-04) using the existing inline content
/// endpoint (`FileItem::content_url("original")` — no backend work).
/// States: loading / PDF viewer / text / explicit unavailable /
/// failed / permission-denied (a 403 from `fetch_text` surfaces the
/// localized `forbidden` message, never a blank panel).
#[component]
pub fn DocumentPreview(file: FileItem) -> impl IntoView {
    let kind = preview_kind(&file);
    let url = file.content_url("original");
    let download_href = file.download_url("original");
    let download_href_failed = download_href.clone();
    let download_href_unavailable = download_href.clone();
    let text: RwSignal<Option<String>> = RwSignal::new(None);
    let truncated: RwSignal<bool> = RwSignal::new(false);
    let failed: RwSignal<Option<ApiError>> = RwSignal::new(None);
    let loading: RwSignal<bool> =
        RwSignal::new(matches!(kind, PreviewKind::Text | PreviewKind::Pdf));

    if kind == PreviewKind::Text {
        let url_for_fetch = url.clone();
        spawn_local(async move {
            match fetch_text(&url_for_fetch).await {
                Ok(mut body) => {
                    // Cap rendered bytes (FL-04): the start of the
                    // file up to PREVIEW_MAX_BYTES, never the whole
                    // file in the DOM.
                    if body.len() > PREVIEW_MAX_BYTES {
                        body.truncate(body.floor_char_boundary(PREVIEW_MAX_BYTES));
                        truncated.set(true);
                    }
                    text.set(Some(body));
                }
                Err(err) => failed.set(Some(err)),
            }
            loading.set(false);
        });
    }

    let name = file.name.clone();
    view! {
        <div class="doc-preview" data-testid="document-preview">
            <Show when=move || loading.get() fallback=|| view! { <></> }>
                <p class="hint">{move || tr("common.loading")}</p>
            </Show>
            <Show when=move || failed.get().is_some() fallback=|| view! { <></> }>
                <p class="error" role="alert">
                    {move || failed.get().map(|err| err.message()).unwrap_or_default()}
                </p>
                <a class="btn" href=download_href_failed.clone() download>{move || tr("files.download")}</a>
            </Show>
            <Show when=move || kind == PreviewKind::Pdf && failed.get().is_none() fallback=|| view! { <></> }>
                <iframe
                    src=url.clone()
                    class="doc-preview-frame"
                    title=name.clone()
                    on:load=move |_| loading.set(false)
                />
            </Show>
            <Show when=move || kind == PreviewKind::Text && text.get().is_some() fallback=|| view! { <></> }>
                <pre class="doc-preview-text" dir="auto">{move || text.get().unwrap_or_default()}</pre>
                <Show when=move || truncated.get() fallback=|| view! { <></> }>
                    <p class="hint">{move || tr("preview.truncated")}</p>
                </Show>
            </Show>
            <Show when=move || kind == PreviewKind::Unavailable fallback=|| view! { <></> }>
                <p class="hint">{move || tr("preview.unavailable")}</p>
                <a class="btn" href=download_href_unavailable.clone() download>{move || tr("files.download")}</a>
            </Show>
        </div>
    }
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
    // FL-38: resolution class next to the dimensions, e.g.
    // "1920 × 1080 (FHD)".
    let dimensions = match (file.width, file.height) {
        (Some(w), Some(h)) => Some(format!(
            "{w} × {h} ({})",
            resolution_class(Some(h)).unwrap_or("SD")
        )),
        _ => None,
    };
    let duration = file.duration_secs.map(format_duration);
    let codec = file.codec.clone();
    let camera = file.camera.clone();
    let checksum = file.checksum.clone();
    // Review-fix round item 4b: the checksum is hidden by default
    // and revealed only on click.
    let checksum_shown: RwSignal<bool> = RwSignal::new(false);
    let is_folder = file.is_folder();
    // FL-04: documents get an inline preview above the details
    // grid; media has its own viewers, folders have no content.
    let is_document = !is_folder && !file.is_image() && !file.is_video() && !file.is_audio();
    let preview_file = StoredValue::new(file.clone());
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
            <Show when=move || is_document fallback=|| view! { <></> }>
                <DocumentPreview file=preview_file.get_value() />
            </Show>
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
                        // Review-fix round item 4b: the checksum is
                        // hidden by default and revealed only when
                        // the user clicks to show it.
                        <dd>
                            <Show when=move || checksum_shown.get() fallback=move || view! {
                                <button
                                    type="button"
                                    class="btn btn-link"
                                    data-testid="inspector-show-checksum"
                                    on:click=move |_| checksum_shown.set(true)
                                >
                                    {move || tr("inspector.show_checksum")}
                                </button>
                            }>
                                <span class="mono-text">{sum.clone()}</span>
                                <button
                                    type="button"
                                    class="btn btn-link"
                                    data-testid="inspector-hide-checksum"
                                    on:click=move |_| checksum_shown.set(false)
                                >
                                    {move || tr("inspector.hide_checksum")}
                                </button>
                            </Show>
                        </dd>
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

/// Trigger downloads for all downloadable items in `items`: a
/// single item downloads directly; more than one downloads as a
/// single ZIP (FL-26) instead of one browser download per file.
pub fn trigger_bulk_download(items: &[FileItem]) {
    let downloadable: Vec<&FileItem> = items
        .iter()
        .filter(|item| item.capabilities.can_download)
        .collect();
    if downloadable.len() > 1 {
        let ids: Vec<String> = downloadable.iter().map(|item| item.id.clone()).collect();
        spawn_local(async move {
            let _ = crate::api::download_zip(&ids).await;
        });
        return;
    }
    let Some(document) = web_sys::window().and_then(|w| w.document()) else {
        return;
    };
    let Some(body) = document.body() else {
        return;
    };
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
                                title=move || tr("files.clear_selection")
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
                                title=move || tr("files.share")
                                    on:click=move |_| share_target.set(Some(item.clone()))
                                >
                                    <Icon kind="share" />
                                </button>
                            })}
                            <button
                                type="button"
                                class="btn btn-icon"
                                aria-label=move || tr("files.download")
                                title=move || tr("files.download")
                                on:click=move |_| trigger_bulk_download(&sel_download)
                            >
                                <Icon kind="download" />
                            </button>
                            <button
                                type="button"
                                class="btn btn-icon"
                                aria-label=move || tr("files.move")
                                title=move || tr("files.move")
                                on:click=move |_| bulk_move_open.set(true)
                            >
                                <Icon kind="move" />
                            </button>
                            <button
                                type="button"
                                class="btn btn-icon"
                                class:fav-active=all_fav
                                aria-label=move || tr(if all_fav { "files.favorite_remove" } else { "files.favorite_add" })
                                title=move || tr(if all_fav { "files.favorite_remove" } else { "files.favorite_add" })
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
                                title=move || tr("files.delete")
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
    pub bulk_restore_open: RwSignal<bool>,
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
            bulk_restore_open: RwSignal::new(false),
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
                    <RenameDialog
                        file=file
                        on_close=move || modals.rename_target.set(None)
                        on_renamed=move || on_reload.run(())
                        on_renamed_item=move |updated: FileItem| {
                            // FL-47: apply the server response in
                            // place so the rename shows immediately.
                            items.update(|list| {
                                if let Some(row) = list.iter_mut().find(|row| row.id == updated.id) {
                                    *row = updated;
                                }
                            });
                        }
                    />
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
            <Show when=move || modals.bulk_restore_open.get() fallback=|| view! { <></> }>
                {move || view! {
                    <BulkRestoreDialog
                        items=selected_items().into_iter().filter(|i| i.capabilities.can_restore).collect()
                        on_close=move || modals.bulk_restore_open.set(false)
                        on_restored=move || {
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
    // FL-08: closing returns focus to the originating list item
    // (the tile/row with this DOM id), mirroring the lightbox
    // focus-restore pattern.
    let origin_id = format!("item-{}", file.id);
    let close = move |_| {
        on_close.run(());
        focus_element_by_id(&origin_id);
    };
    view! {
        <Dialog title_key="inspector.details" on_close=close>
            <p class="details-dialog-name" dir="auto"><strong><FileName name=name /></strong></p>
            <NodeInspectorTabs file=file />
        </Dialog>
    }
    .into_any()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::FileItem;

    fn item_with(name: &str, mime: &str) -> FileItem {
        FileItem {
            name: name.to_string(),
            mime_type: Some(mime.to_string()),
            ..Default::default()
        }
    }

    #[test]
    fn preview_kinds_follow_mime_type() {
        assert_eq!(
            preview_kind(&item_with("report.pdf", "application/pdf")),
            PreviewKind::Pdf
        );
        // PDF by name even when the MIME was not detected.
        assert_eq!(
            preview_kind(&item_with("scan.PDF", "application/octet-stream")),
            PreviewKind::Pdf
        );
        assert_eq!(
            preview_kind(&item_with("notes.txt", "text/plain")),
            PreviewKind::Text
        );
        assert_eq!(
            preview_kind(&item_with("readme.md", "text/markdown")),
            PreviewKind::Text
        );
        assert_eq!(
            preview_kind(&item_with("main.rs", "text/rust")),
            PreviewKind::Text
        );
        assert_eq!(
            preview_kind(&item_with("data.json", "application/json")),
            PreviewKind::Text
        );
        // Office, archives and executables are explicitly unavailable.
        assert_eq!(
            preview_kind(&item_with(
                "deck.pptx",
                "application/vnd.openxmlformats-officedocument.presentationml.presentation"
            )),
            PreviewKind::Unavailable
        );
        assert_eq!(
            preview_kind(&item_with("archive.zip", "application/zip")),
            PreviewKind::Unavailable
        );
        assert_eq!(
            preview_kind(&item_with("setup.exe", "application/x-msdownload")),
            PreviewKind::Unavailable
        );
    }

    #[test]
    fn already_applied_rename_is_only_a_409_with_matching_name() {
        let conflict = ApiError {
            status: 409,
            code: "conflict".to_string(),
            request_id: None,
        };
        assert!(is_already_applied_rename(
            &conflict,
            "report.pdf",
            "report.pdf"
        ));
        assert!(!is_already_applied_rename(
            &conflict,
            "old.pdf",
            "report.pdf"
        ));
        let other = ApiError {
            status: 422,
            code: "validation_failed".to_string(),
            request_id: None,
        };
        assert!(!is_already_applied_rename(
            &other,
            "report.pdf",
            "report.pdf"
        ));
    }
}
