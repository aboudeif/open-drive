//! Share preview page (`/s/{token}`, doc 02 FR-S1/S4, FR-E6).
//!
//! Renders exactly what the link's role permits and nothing more:
//! viewer sees preview/download per `hide_download`; editor sees edit
//! affordances; uploader sees an upload-only drop zone with no listing.
//! A password-protected link shows an unlock form first. GPS data is
//! never rendered here (doc 02 D6: hidden by default).

use leptos::prelude::*;
use leptos_router::hooks::use_params_map;
use wasm_bindgen_futures::spawn_local;

use crate::api::{ApiError, ShareInfo, get_share, unlock_share, upload_to_share};
use crate::i18n::tr;

/// Public share preview. No nav shell: anonymous visitors get only the
/// shared item (FR-S4).
#[component]
pub fn SharePreviewPage() -> impl IntoView {
    let params = use_params_map();
    let token = move || params.get().get("token").unwrap_or_default().to_string();
    let info: RwSignal<Option<ShareInfo>> = RwSignal::new(None);
    let password: RwSignal<String> = RwSignal::new(String::new());
    let needs_password: RwSignal<bool> = RwSignal::new(false);
    let error: RwSignal<Option<ApiError>> = RwSignal::new(None);
    let loading: RwSignal<bool> = RwSignal::new(true);
    let uploaded: RwSignal<bool> = RwSignal::new(false);
    // The unlock session token (from a successful unlock). It is
    // attached to the share info so the content URLs and the file-drop
    // upload can carry it; anonymous visitors have no session cookie.
    let session_token: RwSignal<Option<String>> = RwSignal::new(None);

    let load = move || {
        let token = token();
        let session_value = session_token.get();
        loading.set(true);
        spawn_local(async move {
            match get_share(&token).await {
                Ok(mut share) => {
                    // A re-load after an unlock keeps the session the
                    // page already holds (public metadata never sends
                    // one); a fresh load has none.
                    share.session_token = session_value;
                    needs_password.set(share.requires_password);
                    info.set(Some(share));
                    error.set(None);
                }
                Err(err) => error.set(Some(err)),
            }
            loading.set(false);
        });
    };
    load();

    // `Callback` (Copy, `Send + Sync`): the unlock button sits inside
    // a `Show`, whose children closure must stay `Fn`, so the handler
    // owns a `Copy` handle rather than the closure itself.
    let unlock = Callback::new(move |_| {
        let token = token();
        let password_value = password.get();
        spawn_local(async move {
            // The unlock response is the share metadata with the
            // minted session attached; no re-fetch is needed.
            match unlock_share(&token, &password_value).await {
                Ok(share) => {
                    session_token.set(share.session_token.clone());
                    needs_password.set(false);
                    info.set(Some(share));
                    error.set(None);
                }
                Err(err) => error.set(Some(err)),
            }
        });
    });

    view! {
        <main class="share-preview" data-testid="share-preview">
            <h1>{move || tr("share.preview_title")}</h1>
            <Show when=move || loading.get() fallback=|| view! { <></> }>
                <p>{move || tr("common.loading")}</p>
            </Show>
            <Show when=move || error.get().is_some() fallback=|| view! { <></> }>
                <p class="error" role="alert">
                    {move || error.get().map(|err| tr(&err.locale_key())).unwrap_or_default()}
                </p>
            </Show>
            <Show when=move || needs_password.get() fallback=|| view! { <></> }>
                <div class="unlock-form">
                    <h2>{move || tr("share.unlock_title")}</h2>
                    <label class="form-field">
                        <span>{move || tr("share.unlock_password")}</span>
                        <input
                            type="password"
                            data-testid="share-unlock-password"
                            autocomplete="off"
                            prop:value=move || password.get()
                            on:input=move |ev| password.set(event_target_value(&ev))
                        />
                    </label>
                    <button type="button" class="btn btn-primary" data-testid="share-unlock" on:click=move |_| unlock.run(())>
                        {move || tr("share.unlock")}
                    </button>
                </div>
            </Show>
            <Show when=move || info.get().is_some() && !needs_password.get() fallback=|| view! { <></> }>
                {move || info.get().map(|share| view! {
                    <ShareContent share=share token=token() uploaded=uploaded />
                })}
            </Show>
        </main>
    }
}

/// The permitted content for one unlocked share.
#[component]
fn ShareContent(share: ShareInfo, token: String, uploaded: RwSignal<bool>) -> impl IntoView {
    let role = share.role.clone();
    let role_key = format!("share.role_{role}");
    let is_uploader = role == "uploader";
    let hide_download = share.hide_download;
    let label = share.label.clone().unwrap_or_default();
    let has_label = !label.is_empty();
    let file = share.file.clone();
    let session_token = share.session_token.clone();
    let token_for_view = token.clone();
    let session_for_view = session_token.clone();

    view! {
        <div class="share-content">
            <Show when=move || has_label fallback=|| view! { <></> }>
                <p class="share-label">{label.clone()}</p>
            </Show>
            <p class="share-role">{move || tr(&role_key)}</p>

            <Show when=move || is_uploader fallback={
                // Fresh clones per render: the fallback closure must be
                // `'static` (and `Fn`), so it cannot borrow the values
                // owned by this component function, nor move them out of
                // the view's children closure. (`hide_download` is
                // `bool`, so the closure copies it as-is.)
                let file = file.clone();
                let role = role.clone();
                let token_for_view = token_for_view.clone();
                let session_for_view = session_for_view.clone();
                move || view! {
                    <ShareFileView
                        file=file.clone()
                        hide_download=hide_download
                        role=role.clone()
                        token=token_for_view.clone()
                        session_token=session_for_view.clone()
                    />
                }
            }>
                <p>{move || tr("share.upload_here")}</p>
                <p class="hint">{move || tr("share.uploader_hint")}</p>
                <ShareDrop token=token.clone() uploaded=uploaded session=session_token.clone() />
            </Show>
            <Show when=move || uploaded.get() fallback=|| view! { <></> }>
                <p class="success" role="status">{move || tr("upload.complete")}</p>
            </Show>
        </div>
    }
}

/// Viewer/editor view of the shared file. Editors additionally see the
/// edit affordance (rename affordance is a link to the file in the app;
/// the share itself never grants listing). Preview and download use the
/// share-scoped content endpoint (`/s/{token}/content`), not the
/// authenticated `/v1/files/{id}/content` — anonymous visitors have no
/// session cookie, so the latter would 401.
#[component]
fn ShareFileView(
    file: Option<crate::api::FileItem>,
    hide_download: bool,
    role: String,
    token: String,
    session_token: Option<String>,
) -> impl IntoView {
    let has_file = file.is_some();
    let is_editor = role == "editor";
    view! {
        <div class="share-file">
            <Show
                when=move || has_file
                fallback=|| view! { <p>{move || tr("share.no_listing")}</p> }
            >
                {let file = file.clone();
                let token = token.clone();
                let session_token = session_token.clone();
                move || file.clone().map(|item| {
                    let mut share_content_url = format!(
                        "/s/{}/content?file_id={}",
                        crate::api::url_encode(&token),
                        crate::api::url_encode(&item.id),
                    );
                    if let Some(session) = &session_token {
                        share_content_url.push_str(&format!(
                            "&session={}",
                            crate::api::url_encode(session),
                        ));
                    }
                    let download_href = share_content_url.clone();
                    let is_image = item.is_image();
                    let is_audio = item.is_audio();
                    let preview_src = if is_image { share_content_url.clone() } else { String::new() };
                    let audio_src = if is_audio { share_content_url } else { String::new() };
                    let name = item.name.clone();
                    view! {
                        <div>
                            <p class="file-name">{name.clone()}</p>
                            <Show when=move || is_image fallback=|| view! { <></> }>
                                <img src=preview_src.clone() alt=name.clone() data-testid="share-preview-image" />
                            </Show>
                            <Show when=move || is_audio fallback=|| view! { <></> }>
                                <audio controls preload="metadata" data-testid="share-preview-audio" src=audio_src.clone() />
                            </Show>
                            <Show when=move || !hide_download fallback=|| view! { <></> }>
                                <a class="btn" href=download_href.clone() download data-testid="share-download">
                                    {move || tr("files.download")}
                                </a>
                            </Show>
                            <Show when=move || is_editor fallback=|| view! { <></> }>
                                <p class="hint">{move || tr("share.editor_hint")}</p>
                            </Show>
                        </div>
                    }
                })}
            </Show>
        </div>
    }
}

/// Upload-only drop zone for the `uploader` (file-drop) role. It posts
/// to the share upload endpoint and never fetches a listing (FR-S1).
/// `session` is the unlock session token for password-protected links.
#[component]
fn ShareDrop(token: String, uploaded: RwSignal<bool>, session: Option<String>) -> impl IntoView {
    let error: RwSignal<Option<ApiError>> = RwSignal::new(None);
    let input_ref: NodeRef<leptos::html::Input> = NodeRef::new();
    let token_for_pick = token.clone();
    let session_for_pick = session.clone();

    let on_pick = move |ev: leptos::ev::Event| {
        let input = leptos::prelude::event_target::<web_sys::HtmlInputElement>(&ev);
        if let Some(list) = input.files() {
            for index in 0..list.length() {
                if let Some(file) = list.get(index) {
                    let token = token_for_pick.clone();
                    let session = session_for_pick.clone();
                    spawn_local(async move {
                        match upload_to_share(&token, &file, session.as_deref()).await {
                            Ok(_) => uploaded.set(true),
                            Err(err) => error.set(Some(err)),
                        }
                    });
                }
            }
        }
        input.set_value("");
    };

    view! {
        <div class="share-drop">
            <label class="form-field">
                <span>{move || tr("share.upload_here")}</span>
                <input
                    node_ref=input_ref
                    type="file"
                    multiple
                    data-testid="share-file-input"
                    aria-label=move || tr("share.upload_here")
                    on:change=on_pick
                />
            </label>
            <Show when=move || error.get().is_some() fallback=|| view! { <></> }>
                <p class="error" role="alert">
                    {move || error.get().map(|err| tr(&err.locale_key())).unwrap_or_default()}
                </p>
            </Show>
        </div>
    }
}
