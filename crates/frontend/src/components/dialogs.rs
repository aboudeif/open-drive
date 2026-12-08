//! File dialogs: rename, move, delete (trash / permanent), versions.
//!
//! All dialogs are plain `<div role="dialog" aria-modal="true">`
//! overlays (no native `<dialog>`, so behaviour is identical in every
//! target browser). Escape closes; the invoking button keeps focus
//! because the dialog unmounts and focus returns to it naturally.

use leptos::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::api::{
    ApiError, FileItem, delete_file, list_files, list_versions, restore_file, restore_version,
    update_file,
};
use crate::constants::MAX_NAME_CHARS;
use crate::i18n::{tr, use_locale};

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
                <h2>{move || tr(title_key)}</h2>
                {children()}
                <button type="button" class="btn" on:click=move |_| close.run(())>
                    {move || tr("common.cancel")}
                </button>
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
    let locale = use_locale();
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
            }));
            return;
        }
        let file_id = file_id.clone();
        let on_renamed = on_renamed;
        let on_close = on_close;
        spawn_local(async move {
            match update_file(&file_id, Some(&new_name), None, base_version).await {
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
                    {move || error.get().map(|err| tr(&err.locale_key(), locale.get())).unwrap_or_default()}
                </p>
            </Show>
            <button type="button" class="btn btn-primary" data-testid="rename-submit" on:click=submit>
                {move || tr("common.save")}
            </button>
        </Dialog>
    }
}

/// Move dialog: destination is a folder chosen from the account's
/// folders (ASSUMED `kind=folder` list filter; NEED N2) or the root.
#[component]
pub fn MoveDialog(
    file: FileItem,
    #[prop(into)] on_close: Callback<()>,
    #[prop(into)] on_moved: Callback<()>,
) -> impl IntoView {
    let locale = use_locale();
    let folders: RwSignal<Vec<FileItem>> = RwSignal::new(Vec::new());
    let destination: RwSignal<Option<String>> = RwSignal::new(None);
    let error: RwSignal<Option<ApiError>> = RwSignal::new(None);
    let file_id = file.id.clone();
    let base_version = file.version;

    // Load all folders once (flat list; names disambiguate in the UI).
    {
        let folders = folders;
        spawn_local(async move {
            if let Ok(list) = list_files(None, None, false, None).await {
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
            match update_file(&file_id, None, destination.as_deref(), base_version).await {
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
                    {move || error.get().map(|err| tr(&err.locale_key(), locale.get())).unwrap_or_default()}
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
    let locale = use_locale();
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
                    {move || error.get().map(|err| tr(&err.locale_key(), locale.get())).unwrap_or_default()}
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
    let locale = use_locale();
    let versions: RwSignal<Vec<crate::api::FileVersion>> = RwSignal::new(Vec::new());
    let error: RwSignal<Option<ApiError>> = RwSignal::new(None);
    let file_id = file.id.clone();

    {
        let versions = versions;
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
                    {move || error.get().map(|err| tr(&err.locale_key(), locale.get())).unwrap_or_default()}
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
pub fn TrashRestoreButton(file: FileItem, #[prop(into)] on_restored: Callback<()>) -> impl IntoView {
    let file_id = file.id.clone();
    let restore = move |_| {
        let file_id = file_id.clone();
        let on_restored = on_restored;
        spawn_local(async move {
            if restore_file(&file_id).await.is_ok() {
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
