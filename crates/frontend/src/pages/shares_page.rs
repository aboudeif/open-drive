//! Shared links management page (`/shares`), backed by `GET /api/v1/shares`.

use leptos::prelude::*;
use wasm_bindgen_futures::{JsFuture, spawn_local};

use crate::api::{ApiError, OwnShareLink, list_own_shares, revoke_share};
use crate::components::icons::Icon;
use crate::format::format_short_date_ms;
use crate::i18n::{tr, tr_params};

#[component]
pub fn SharesPage() -> impl IntoView {
    let links: RwSignal<Vec<OwnShareLink>> = RwSignal::new(Vec::new());
    let next_token: RwSignal<Option<String>> = RwSignal::new(None);
    let loading: RwSignal<bool> = RwSignal::new(false);
    let error: RwSignal<Option<ApiError>> = RwSignal::new(None);
    let copied_id: RwSignal<Option<String>> = RwSignal::new(None);

    let load_page: Callback<(Option<String>, bool)> =
        Callback::new(move |(token, reset): (Option<String>, bool)| {
            loading.set(true);
            spawn_local(async move {
                match list_own_shares(token.as_deref()).await {
                    Ok(list) => {
                        error.set(None);
                        next_token.set(list.next_page_token);
                        if reset {
                            links.set(list.items);
                        } else {
                            links.update(|cur| cur.extend(list.items));
                        }
                    }
                    Err(err) => error.set(Some(err)),
                }
                loading.set(false);
            });
        });

    load_page.run((None, true));

    let revoke_click = Callback::new(move |id: String| {
        spawn_local(async move {
            if revoke_share(&id).await.is_ok() {
                load_page.run((None, true));
            }
        });
    });

    let copy_click = Callback::new(move |link: OwnShareLink| {
        let id = link.id.clone();
        let url = link.public_url();
        spawn_local(async move {
            if let Some(window) = web_sys::window() {
                let origin = window.location().origin().unwrap_or_default();
                let full = format!("{origin}{url}");
                let clipboard = window.navigator().clipboard();
                let _ = JsFuture::from(clipboard.write_text(&full)).await;
                copied_id.set(Some(id));
            }
        });
    });

    view! {
        <section class="shares-page" data-testid="shares-page">
            <div class="page-header-row">
                <div class="page-header-title">
                    <span class="page-title-icon" aria-hidden="true">
                        <Icon kind="share" />
                    </span>
                    <div>
                        // FL-20/21 decided label: this page is "My
                        // share links" (own links); the sidebar entry
                        // is Shared with me (`/shared-with-me`).
                        <h1>{move || tr("shares.my_links")}</h1>
                        <p class="page-subtitle">{move || tr("share.manage_subtitle")}</p>
                    </div>
                </div>
            </div>

            <Show when=move || loading.get() && links.get().is_empty() fallback=|| view! { <></> }>
                <p class="hint">{move || tr("common.loading")}</p>
            </Show>
            <Show when=move || error.get().is_some() fallback=|| view! { <></> }>
                <p class="error" role="alert">
                    {move || error.get().map(|err| err.message()).unwrap_or_default()}
                </p>
            </Show>
            <Show when=move || !loading.get() && links.get().is_empty() fallback=|| view! { <></> }>
                <div class="empty-state-card">
                    <Icon kind="share" />
                    <p>{move || tr("share.empty")}</p>
                </div>
            </Show>

            <Show when=move || !links.get().is_empty() fallback=|| view! { <></> }>
                <div class="table-scroll">
                    <table class="file-list">
                        <thead>
                            <tr>
                                <th>{move || tr("files.name")}</th>
                                <th>{move || tr("share.role")}</th>
                                <th>{move || tr("share.downloads_col")}</th>
                                <th>{move || tr("share.expires_at")}</th>
                                <th><span class="visually-hidden">{move || tr("files.actions")}</span></th>
                            </tr>
                        </thead>
                        <tbody>
                            <For each=move || links.get() key=|link| link.id.clone() let:link>
                                {move || {
                                    let link_id = link.id.clone();
                                    let revoke_id = link.id.clone();
                                    let link_copy = link.clone();
                                    let url = link.public_url();
                                    let name = link
                                        .item_name
                                        .clone()
                                        .or_else(|| link.label.clone())
                                        .unwrap_or_else(|| link.token.clone());
                                    let role_key = format!("share.role_{}", link.role);
                                    let downloads = match link.download_limit {
                                        Some(lim) => tr_params(
                                            "share.downloads_used",
                                            &[
                                                ("used", &link.download_count.to_string()),
                                                ("limit", &lim.to_string()),
                                            ],
                                        ),
                                        None => link.download_count.to_string(),
                                    };
                                    let expiry = link
                                        .expires_at
                                        .map(format_short_date_ms)
                                        .unwrap_or_else(|| "—".to_string());
                                    view! {
                                        <tr>
                                            <td>
                                                <div class="row-name-cell">
                                                    <Icon kind=if link.item_kind == "folder" { "folder" } else { "file" } />
                                                    <a href=url target="_blank" rel="noopener noreferrer" dir="auto">{name}</a>
                                                </div>
                                            </td>
                                            <td>{move || tr(&role_key)}</td>
                                            <td>{downloads}</td>
                                            <td>{expiry}</td>
                                            // FL-45: the flex `.row-actions` class
                                            // lives on a div inside the cell, never
                                            // on the `<td>` itself, so the row
                                            // divider spans the full table width.
                                            <td>
                                                <div class="row-actions">
                                                <button
                                                    type="button"
                                                    class="btn"
                                                    on:click=move |_| copy_click.run(link_copy.clone())
                                                >
                                                    {move || tr(if copied_id.get().as_deref() == Some(link_id.as_str()) {
                                                        "share.copied"
                                                    } else {
                                                        "share.copy_link"
                                                    })}
                                                </button>
                                                <button
                                                    type="button"
                                                    class="btn btn-danger"
                                                    on:click=move |_| revoke_click.run(revoke_id.clone())
                                                >
                                                    {move || tr("share.revoke")}
                                                </button>
                                                </div>
                                            </td>
                                        </tr>
                                    }
                                }}
                            </For>
                        </tbody>
                    </table>
                </div>
            </Show>

            <Show when=move || next_token.get().is_some() fallback=|| view! { <></> }>
                <div class="load-more-wrap">
                    <button type="button" class="btn" on:click=move |_| {
                        if let Some(token) = next_token.get() {
                            load_page.run((Some(token), false));
                        }
                    }>
                        {move || tr("files.load_more")}
                    </button>
                </div>
            </Show>
        </section>
    }
}
