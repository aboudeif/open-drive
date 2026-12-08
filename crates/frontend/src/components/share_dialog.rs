//! Share dialog: create a link, list a file's links, copy, revoke.
//!
//! Roles (doc 02 FR-S1): viewer / editor / uploader. Optional password,
//! expiry, download limit, label and `hide_download` (deterrent-only,
//! doc 02 FR-S1). Copy uses the Clipboard API with the plain link shown
//! as a fallback (a failed clipboard write never hides the link).

use leptos::prelude::*;
use wasm_bindgen_futures::{JsFuture, spawn_local};

use crate::api::{
    ApiError, FileItem, ShareCreateRequest, ShareLink, create_share, list_shares, revoke_share,
};
use crate::constants::{SHARE_ROLE_DEFAULT, SHARE_ROLES};
use crate::i18n::{tr, tr_params};

/// Share dialog for one file (or folder).
#[component]
pub fn ShareDialog(file: FileItem, #[prop(into)] on_close: Callback<()>) -> impl IntoView {
    let links: RwSignal<Vec<ShareLink>> = RwSignal::new(Vec::new());
    let role: RwSignal<String> = RwSignal::new(SHARE_ROLE_DEFAULT.to_string());
    let password: RwSignal<String> = RwSignal::new(String::new());
    let expires_at: RwSignal<String> = RwSignal::new(String::new());
    let download_limit: RwSignal<String> = RwSignal::new(String::new());
    let label: RwSignal<String> = RwSignal::new(String::new());
    let hide_download: RwSignal<bool> = RwSignal::new(false);
    let created_link: RwSignal<Option<ShareLink>> = RwSignal::new(None);
    let copied: RwSignal<bool> = RwSignal::new(false);
    let error: RwSignal<Option<ApiError>> = RwSignal::new(None);
    let file_id = file.id.clone();
    let file_is_folder = file.is_folder();

    // One clone per closure: `load_links` and `create` are both `move`
    // closures, and neither may take the `file_id` the other (or the
    // view below) still needs.
    let file_id_for_load = file_id.clone();
    let load_links = move || {
        let links = links;
        let file_id = file_id_for_load.clone();
        spawn_local(async move {
            if let Ok(list) = list_shares(&file_id).await {
                links.set(list.items);
            }
        });
    };
    load_links();

    let file_id_for_create = file_id.clone();
    let create = move |_| {
        let reload_id = file_id_for_create.clone();
        let request = ShareCreateRequest {
            file_id: if file_is_folder {
                None
            } else {
                Some(file_id_for_create.clone())
            },
            folder_id: if file_is_folder {
                Some(file_id_for_create.clone())
            } else {
                None
            },
            role: role.get(),
            password: {
                let value = password.get();
                if value.is_empty() { None } else { Some(value) }
            },
            expires_at: {
                let value = expires_at.get();
                if value.is_empty() {
                    None
                } else {
                    // The date picker yields `YYYY-MM-DD`; the server
                    // expects epoch milliseconds at 00:00 UTC.
                    crate::format::date_to_epoch_ms(&value)
                }
            },
            download_limit: download_limit.get().parse::<u32>().ok(),
            label: {
                let value = label.get();
                if value.is_empty() { None } else { Some(value) }
            },
            hide_download: hide_download.get(),
        };
        spawn_local(async move {
            match create_share(&request).await {
                Ok(link) => {
                    created_link.set(Some(link));
                    error.set(None);
                    if let Ok(list) = list_shares(&reload_id).await {
                        links.set(list.items);
                    }
                }
                Err(err) => error.set(Some(err)),
            }
        });
    };

    let copy_link = move |link: ShareLink| {
        let url = link.public_url();
        let copied = copied;
        spawn_local(async move {
            let mut done = false;
            if let Some(window) = web_sys::window() {
                let clipboard = window.navigator().clipboard();
                done = JsFuture::from(clipboard.write_text(&url)).await.is_ok();
            }
            copied.set(done);
        });
    };

    view! {
        <crate::components::dialogs::Dialog title_key="share.title" on_close=on_close>
            <div class="share-form">
                <label class="form-field">
                    <span>{move || tr("share.role")}</span>
                    <select
                        data-testid="share-role"
                        on:change=move |ev| role.set(event_target_value(&ev))
                    >
                        <For each=move || SHARE_ROLES key=|role| *role let:role_name>
                            <option value=role_name>{move || tr(&format!("share.role_{role_name}"))}</option>
                        </For>
                    </select>
                </label>
                <p class="hint">
                    {move || tr(&format!("share.{}_hint", role.get()))}
                </p>
                <label class="form-field">
                    <span>{move || tr("share.password")}</span>
                    <input
                        type="password"
                        data-testid="share-password"
                        autocomplete="off"
                        prop:value=move || password.get()
                        on:input=move |ev| password.set(event_target_value(&ev))
                    />
                </label>
                <label class="form-field">
                    <span>{move || tr("share.expires_at")}</span>
                    <input
                        type="date"
                        data-testid="share-expiry"
                        prop:value=move || expires_at.get()
                        on:input=move |ev| expires_at.set(event_target_value(&ev))
                    />
                </label>
                <label class="form-field">
                    <span>{move || tr("share.download_limit")}</span>
                    <input
                        type="number"
                        min="1"
                        data-testid="share-limit"
                        prop:value=move || download_limit.get()
                        on:input=move |ev| download_limit.set(event_target_value(&ev))
                    />
                </label>
                <label class="form-field">
                    <span>{move || tr("share.label")}</span>
                    <input
                        type="text"
                        data-testid="share-label"
                        prop:value=move || label.get()
                        on:input=move |ev| label.set(event_target_value(&ev))
                    />
                </label>
                <label class="form-field checkbox-field">
                    <input
                        type="checkbox"
                        data-testid="share-hide-download"
                        prop:checked=move || hide_download.get()
                        on:change=move |ev| hide_download.set(event_target_checked(&ev))
                    />
                    <span>{move || tr("share.hide_download")}</span>
                </label>
                <p class="hint">{move || tr("share.hide_download_hint")}</p>
                <button type="button" class="btn btn-primary" data-testid="share-create" on:click=create>
                    {move || tr("share.create")}
                </button>
                <Show when=move || error.get().is_some() fallback=|| view! { <></> }>
                    <p class="error" role="alert">
                        {move || error.get().map(|err| tr(&err.locale_key())).unwrap_or_default()}
                    </p>
                </Show>
                <Show when=move || created_link.get().is_some() fallback=|| view! { <></> }>
                    <div class="created-link">
                        <label class="form-field">
                            <span>{move || tr("share.copy_link")}</span>
                            <input
                                type="text"
                                readonly
                                data-testid="share-link"
                                prop:value=move || created_link.get().map(|link| link.public_url()).unwrap_or_default()
                            />
                        </label>
                        <button
                            type="button"
                            class="btn"
                            data-testid="share-copy"
                            on:click=move |_| {
                                if let Some(link) = created_link.get() {
                                    copy_link(link);
                                }
                            }
                        >{move || tr("share.copy_link")}</button>
                        <Show when=move || copied.get() fallback=|| view! { <></> }>
                            <span class="success">{move || tr("share.copied")}</span>
                        </Show>
                    </div>
                </Show>
            </div>
            <h3>{move || tr("share.links_title")}</h3>
            <ul class="share-list">
                <For each=move || links.get() key=|link| link.id.clone() let:link>
                    <ShareRow link=link links=links file_id=file_id.clone() />
                </For>
            </ul>
        </crate::components::dialogs::Dialog>
    }
}

/// One existing link with copy + revoke. Revoking reloads the list
/// through the shared `links` signal and filters the revoked id out
/// of it (no closure props, so per-row closures never move shared
/// state).
#[component]
fn ShareRow(link: ShareLink, links: RwSignal<Vec<ShareLink>>, file_id: String) -> impl IntoView {
    let link_for_copy = link.clone();
    let link_id = link.id.clone();
    let copy = move |_| {
        let url = link_for_copy.public_url();
        spawn_local(async move {
            if let Some(window) = web_sys::window() {
                let clipboard = window.navigator().clipboard();
                let _ = JsFuture::from(clipboard.write_text(&url)).await;
            }
        });
    };
    let revoke = move |_| {
        let link_id = link_id.clone();
        let file_id = file_id.clone();
        spawn_local(async move {
            if revoke_share(&link_id).await.is_ok() {
                // The revoked link must disappear from this list. The
                // list endpoint still returns revoked links (no revoked
                // filter), so re-listing alone would bring the row
                // straight back: drop the revoked id from whatever the
                // list returns, and drop it locally if the re-list
                // itself fails.
                match list_shares(&file_id).await {
                    Ok(list) => {
                        let revoked_id = link_id.clone();
                        links.set(
                            list.items
                                .into_iter()
                                .filter(|item| item.id != revoked_id)
                                .collect(),
                        );
                    }
                    Err(_) => {
                        links.update(|items| items.retain(|item| item.id != link_id));
                    }
                }
            }
        });
    };
    // Precomputed display values: each reactive closure below captures
    // its own clone, so no closure moves the `link` the row renders.
    let role_key = format!("share.role_{}", link.role);
    let label = link.label.clone().unwrap_or_else(|| link.token.clone());
    let used = link.download_count.to_string();
    let limit = link
        .download_limit
        .map(|limit| limit.to_string())
        .unwrap_or_default();
    let expires = link
        .expires_at
        .map(crate::format::format_timestamp_ms)
        .unwrap_or_default();
    view! {
        <li class="share-row" data-testid="share-row">
            <span>{label}</span>
            <span>{move || tr(&role_key)}</span>
            <span>
                {move || tr_params(
                    "share.downloads_used",
                    &[("used", &used), ("limit", &limit)],
                )}
            </span>
            <span>{expires}</span>
            <button type="button" class="btn" on:click=copy>
                {move || tr("share.copy_link")}
            </button>
            <button type="button" class="btn btn-danger" data-testid="share-revoke" on:click=revoke>
                {move || tr("share.revoke")}
            </button>
        </li>
    }
}
