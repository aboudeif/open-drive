//! Videos page (`videos.png`): video library across folders + upload +
//! right-side player & metadata inspector.

use leptos::prelude::*;
use leptos_router::hooks::use_location;
use wasm_bindgen_futures::spawn_local;
use web_sys::HtmlInputElement;

use crate::api::{ApiError, FileItem, list_files_all};
use crate::click_outside::use_click_outside;
use crate::components::icons::Icon;
use crate::components::nav::use_storage_refresh;
use crate::components::upload_zone::{enqueue_files_to_store, use_uploads};
use crate::components::video_player::VideoPlayer;
use crate::dom::select_param;
use crate::i18n::tr;

/// Videos view.
#[component]
pub fn VideosPage() -> impl IntoView {
    let location = use_location();
    let upload_store = use_uploads();
    let storage_refresh = use_storage_refresh();

    let videos: RwSignal<Vec<FileItem>> = RwSignal::new(Vec::new());
    let next_token: RwSignal<Option<String>> = RwSignal::new(None);
    let loading: RwSignal<bool> = RwSignal::new(false);
    let error: RwSignal<Option<ApiError>> = RwSignal::new(None);
    let upload_input_ref: NodeRef<leptos::html::Input> = NodeRef::new();
    let add_menu_open: RwSignal<bool> = RwSignal::new(false);

    let initial_selected = Signal::derive(move || select_param(&location.search.get()));

    // FL-51: the Add menu also closes when clicking anywhere
    // outside it (the section `on:click` only covers clicks
    // inside the section).
    use_click_outside(
        add_menu_open.into(),
        &[".add-dropdown-wrap"],
        Callback::new(move |_| add_menu_open.set(false)),
    );

    let load_page: Callback<(Option<String>, bool)> =
        Callback::new(move |(token, reset): (Option<String>, bool)| {
            loading.set(true);
            spawn_local(async move {
                match list_files_all(
                    Some("video"),
                    token.as_deref(),
                    Some("updated_at"),
                    Some("desc"),
                )
                .await
                {
                    Ok(list) => {
                        error.set(None);
                        next_token.set(list.next_page_token);
                        if reset {
                            videos.set(list.items);
                        } else {
                            videos.update(|current| current.extend(list.items));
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

    let load_more = move |_| {
        if let Some(token) = next_token.get() {
            load_page.run((Some(token), false));
        }
    };

    view! {
        <section class="videos-page" data-testid="videos-page" on:click=move |_| add_menu_open.set(false)>
            <div class="page-header-row">
                <div class="page-header-title">
                    <span class="page-title-icon" aria-hidden="true">
                        <Icon kind="video" />
                    </span>
                    <div>
                        <h1>{move || tr("video.title")}</h1>
                        <p class="page-subtitle">{move || tr("video.subtitle")}</p>
                    </div>
                </div>
                // Review-fix round item 5: the reference has an
                // "Upload Video" button next to Add — it returns
                // (the FL-55 removal is reversed for Videos).
                <div class="page-header-actions" on:click=move |ev: leptos::ev::MouseEvent| ev.stop_propagation()>
                    <button
                        type="button"
                        class="btn btn-secondary"
                        data-testid="header-upload-video-button"
                        on:click=move |_| trigger_upload.run(())
                    >
                        <Icon kind="upload" />
                        <span>{move || tr("video.upload")}</span>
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
                                    on:click=move |_| trigger_upload.run(())
                                >
                                    <Icon kind="upload" />
                                    <span>{move || tr("video.upload")}</span>
                                </button>
                            </div>
                        </Show>
                    </div>
                    <input
                        node_ref=upload_input_ref
                        type="file"
                        accept="video/*"
                        multiple
                        class="visually-hidden"
                        data-testid="file-input"
                        on:change=on_upload_pick
                    />
                </div>
            </div>

            <Show when=move || loading.get() && videos.get().is_empty() fallback=|| view! { <></> }>
                <p class="hint">{move || tr("common.loading")}</p>
            </Show>
            <Show when=move || error.get().is_some() fallback=|| view! { <></> }>
                <p class="error" role="alert">
                    {move || error.get().map(|err| err.message()).unwrap_or_default()}
                </p>
            </Show>
            <VideoPlayer videos=videos initial_selected=initial_selected on_reload=reload />
            <Show when=move || next_token.get().is_some() fallback=|| view! { <></> }>
                <div class="load-more-wrap">
                    <button type="button" class="btn" data-testid="load-more" on:click=load_more>
                        {move || tr("files.load_more")}
                    </button>
                </div>
            </Show>
        </section>
    }
}
