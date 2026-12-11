//! Share dialog: create a link, list a file's links, copy, revoke.
//!
//! Roles (doc 02 FR-S1): viewer / editor / uploader. Optional password,
//! expiry, download limit, label and `hide_download` (deterrent-only,
//! doc 02 FR-S1). Copy uses the Clipboard API with the plain link shown
//! as a fallback (a failed clipboard write never hides the link).

use leptos::prelude::*;
use wasm_bindgen_futures::{JsFuture, spawn_local};

use std::collections::HashMap;

use crate::api::{
    ApiError, FileItem, GrantItem, LookupUser, ShareCreateRequest, ShareLink, create_grant,
    create_share, list_grants, list_shares, lookup_user_by_email, revoke_grant, revoke_share,
    sleep_ms,
};
use crate::components::date_picker::DatePicker;
use crate::constants::{SEARCH_DEBOUNCE_MS, SHARE_ROLE_DEFAULT, SHARE_ROLES};
use crate::i18n::{tr, tr_params};

/// Share dialog for one file (or folder) — review-fix round
/// item 13: simplified display, essentials first. The Share tab
/// holds sharing by email (debounced lookup — the cryptic User ID
/// input is gone), the created link, and the existing links and
/// grants. The Advanced tab holds the link options (role, password,
/// expiry, download limit, label, hide-download), each explained
/// plainly. The expiry uses the custom date picker (item 12), never
/// a native date input.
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
    let active_tab: RwSignal<&'static str> = RwSignal::new("share");

    // Direct grants by EMAIL (review-fix round item 13): the
    // lookup endpoint replaces the User ID input entirely.
    // Grants allow viewer/editor only (no uploader grant role).
    let grants: RwSignal<Vec<GrantItem>> = RwSignal::new(Vec::new());
    let grantee_email: RwSignal<String> = RwSignal::new(String::new());
    let grant_role: RwSignal<String> = RwSignal::new("viewer".to_string());
    let grant_created: RwSignal<bool> = RwSignal::new(false);
    let lookup_result: RwSignal<Option<LookupUser>> = RwSignal::new(None);
    let lookup_not_found: RwSignal<bool> = RwSignal::new(false);
    let lookup_generation: RwSignal<u64> = RwSignal::new(0);
    // Session-local id → "Name <email>" map for grant rows: a
    // grant's row shows the resolved person when this session
    // knows them, else the locale "shared user" text — never a
    // raw user id.
    let grant_labels: RwSignal<HashMap<String, String>> = RwSignal::new(HashMap::new());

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
    let file_id_for_grants = file_id.clone();
    let load_grants = move || {
        let grants = grants;
        let file_id = file_id_for_grants.clone();
        spawn_local(async move {
            if let Ok(list) = list_grants(&file_id).await {
                grants.set(list.items);
            }
        });
    };
    load_grants();

    // Debounced email lookup: one lookup per pause in typing; a
    // 404 is the not-found state, not an error banner.
    let on_grantee_input = move |ev: leptos::ev::Event| {
        let value = event_target_value(&ev);
        grantee_email.set(value.clone());
        lookup_result.set(None);
        lookup_not_found.set(false);
        grant_created.set(false);
        let my_generation = lookup_generation.get() + 1;
        lookup_generation.set(my_generation);
        if !value.contains('@') {
            return;
        }
        spawn_local(async move {
            sleep_ms(SEARCH_DEBOUNCE_MS).await;
            if lookup_generation.get_untracked() != my_generation {
                return;
            }
            match lookup_user_by_email(value.trim()).await {
                Ok(user) => {
                    lookup_result.set(Some(user));
                    lookup_not_found.set(false);
                }
                Err(err) if err.code == "user.not_found" => {
                    lookup_result.set(None);
                    lookup_not_found.set(true);
                }
                Err(err) => error.set(Some(err)),
            }
        });
    };

    let file_id_for_grant = file_id.clone();
    let create_grant_click = Callback::new(move |_| {
        let Some(user) = lookup_result.get() else {
            return;
        };
        let node_id = file_id_for_grant.clone();
        let role_value = grant_role.get();
        let user_id = user.id.clone();
        let user_label = match &user.name {
            Some(name) if !name.trim().is_empty() => format!("{name} <{}>", user.email),
            _ => user.email.clone(),
        };
        spawn_local(async move {
            match create_grant(&node_id, &user_id, &role_value).await {
                Ok(_) => {
                    grant_created.set(true);
                    grantee_email.set(String::new());
                    lookup_result.set(None);
                    lookup_not_found.set(false);
                    error.set(None);
                    grant_labels.update(|labels| {
                        labels.insert(user_id, user_label);
                    });
                    if let Ok(list) = list_grants(&node_id).await {
                        grants.set(list.items);
                    }
                }
                Err(err) => error.set(Some(err)),
            }
        });
    });

    let file_id_for_create = file_id.clone();
    let create = Callback::new(move |_| {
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
    });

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
            <div class="share-dialog-compact">
                <div class="share-tabs" role="tablist">
                    <button
                        type="button"
                        role="tab"
                        aria-selected=move || (active_tab.get() == "share").to_string()
                        class:chip-active=move || active_tab.get() == "share"
                        on:click=move |_| active_tab.set("share")
                    >
                        {move || tr("share.tab_share")}
                    </button>
                    <button
                        type="button"
                        role="tab"
                        aria-selected=move || (active_tab.get() == "advanced").to_string()
                        class:chip-active=move || active_tab.get() == "advanced"
                        on:click=move |_| active_tab.set("advanced")
                    >
                        {move || tr("share.advanced")}
                    </button>
                </div>

                <Show when=move || error.get().is_some() fallback=|| view! { <></> }>
                    <p class="error" role="alert">
                        {move || error.get().map(|err| err.message()).unwrap_or_default()}
                    </p>
                </Show>

                <Show when=move || active_tab.get() == "share" fallback=|| view! { <></> }>
                    <div class="share-form">
                        <h3>{move || tr("share.share_by_email")}</h3>
                        <label class="form-field">
                            <span>{move || tr("share.email_placeholder")}</span>
                            <input
                                type="email"
                                data-testid="share-grantee-email"
                                placeholder=move || tr("share.email_placeholder")
                                prop:value=move || grantee_email.get()
                                on:input=on_grantee_input
                            />
                        </label>
                        <Show when=move || lookup_result.get().is_some() fallback=|| view! { <></> }>
                            <p class="success" role="status">
                                {move || {
                                    let Some(user) = lookup_result.get() else {
                                        return String::new();
                                    };
                                    match &user.name {
                                        Some(name) if !name.trim().is_empty() => format!("{name} ({})", user.email),
                                        _ => user.email.clone(),
                                    }
                                }}
                            </p>
                        </Show>
                        <Show when=move || lookup_not_found.get() fallback=|| view! { <></> }>
                            <p class="hint" role="status">{move || tr("share.user_not_found")}</p>
                        </Show>
                        <label class="form-field">
                            <span>{move || tr("share.role")}</span>
                            <select
                                data-testid="share-grant-role"
                                on:change=move |ev| grant_role.set(event_target_value(&ev))
                            >
                                <option value="viewer">{move || tr("share.role_viewer")}</option>
                                <option value="editor">{move || tr("share.role_editor")}</option>
                            </select>
                        </label>
                        <button
                            type="button"
                            class="btn btn-primary"
                            data-testid="share-grant-create"
                            prop:disabled=move || lookup_result.get().is_none()
                            on:click=move |_| create_grant_click.run(())
                        >
                            {move || tr("share.grant_create")}
                        </button>
                        <Show when=move || grant_created.get() fallback=|| view! { <></> }>
                            <span class="success">{move || tr("share.grant_created")}</span>
                        </Show>
                    </div>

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

                    <h3>{move || tr("share.links_title")}</h3>
                    <ul class="share-list">
                        <For each=move || links.get() key=|link| link.id.clone() let:link>
                            <ShareRow file_id=link.file_id.clone().or(link.folder_id.clone()).unwrap_or_default() links=links link=link />
                        </For>
                    </ul>
                    <h3>{move || tr("share.grants_title")}</h3>
                    <ul class="share-list">
                        <For each=move || grants.get() key=|grant| grant.id.clone() let:grant>
                            {move || {
                                let label = grant_labels
                                    .get()
                                    .get(&grant.grantee_user_id)
                                    .cloned()
                                    .unwrap_or_else(|| tr("share.grant_user_unknown"));
                                view! {
                                    <GrantRow grant=grant.clone() grants=grants label=label />
                                }
                            }}
                        </For>
                    </ul>
                </Show>

                <Show when=move || active_tab.get() == "advanced" fallback=|| view! { <></> }>
                    <div class="share-form">
                        <p class="hint">{move || tr("share.advanced_hint")}</p>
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
                        <p class="hint">{move || tr("share.password_hint")}</p>
                        <label class="form-field">
                            <span>{move || tr("share.expires_at")}</span>
                            <DatePicker value=expires_at testid="share-expiry" />
                        </label>
                        <p class="hint">{move || tr("share.expires_hint")}</p>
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
                        <p class="hint">{move || tr("share.download_limit_hint")}</p>
                        <label class="form-field">
                            <span>{move || tr("share.label")}</span>
                            <input
                                type="text"
                                data-testid="share-label"
                                prop:value=move || label.get()
                                on:input=move |ev| label.set(event_target_value(&ev))
                            />
                        </label>
                        <p class="hint">{move || tr("share.label_hint")}</p>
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
                        <button type="button" class="btn btn-primary" data-testid="share-create" on:click=move |_| create.run(())>
                            {move || tr("share.create")}
                        </button>
                    </div>
                </Show>
            </div>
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
        .map(crate::format::format_datetime_ms)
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

/// One direct grant (FL-20): resolved grantee label + role +
/// revoke. Role changes are revoke + re-create (no inline role
/// editor). The label is the looked-up "Name <email>" when this
/// session knows the person, else the locale "shared user" text —
/// never a raw user id (review-fix round item 13).
#[component]
fn GrantRow(grant: GrantItem, grants: RwSignal<Vec<GrantItem>>, label: String) -> impl IntoView {
    let grant_id = grant.id.clone();
    let revoke = move |_| {
        let grant_id = grant_id.clone();
        spawn_local(async move {
            if revoke_grant(&grant_id).await.is_ok() {
                grants.update(|items| items.retain(|item| item.id != grant_id));
            }
        });
    };
    let role_key = format!("share.role_{}", grant.role);
    let created = crate::format::format_datetime_ms(grant.created_at);
    view! {
        <li class="share-row" data-testid="share-grant-row">
            <span dir="auto">{label}</span>
            <span>{move || tr(&role_key)}</span>
            <span>{created}</span>
            <button type="button" class="btn btn-danger" data-testid="share-grant-revoke" on:click=revoke>
                {move || tr("share.revoke")}
            </button>
        </li>
    }
}
