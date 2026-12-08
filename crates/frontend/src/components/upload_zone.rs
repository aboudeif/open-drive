//! Upload zone: drag-drop + file picker, multipart and tus dispatch.
//!
//! Routing rule (doc 02 FR-F2): files at or below the small-upload cap
//! go by single-request multipart; larger files go by resumable tus.
//! A 413 from multipart falls back to tus. A tus failure is never
//! silently downgraded to a non-resumable upload for a large file.
//!
//! Every entry reports progress and a locale-mapped error; nothing is
//! logged to the console and no file content ever leaves the upload
//! requests.

use leptos::prelude::*;
use wasm_bindgen_futures::spawn_local;
use web_sys::HtmlInputElement;

use crate::api::{ApiError, upload_small};
use crate::constants::SMALL_UPLOAD_MAX_BYTES;
use crate::i18n::{Locale, tr, tr_params, use_locale};
use crate::tus::{TusStatus, tus_upload};

/// One in-flight or finished upload, rendered as a progress row.
#[derive(Debug, Clone)]
pub struct UploadEntry {
    /// File name (data from the user's own file picker, not UI copy).
    pub name: String,
    /// 0.0–1.0.
    pub progress: f64,
    /// Locale key of the status line, or `None` while uploading.
    pub status_key: Option<String>,
    /// Locale key of the failure, when failed.
    pub error_key: Option<String>,
    /// Whether the upload finished successfully.
    pub done: bool,
}

/// Props: destination folder signal (`None` = root; read at upload
/// time so navigating folders updates the destination) and a callback
/// fired whenever an upload completes, so the browser refreshes.
#[component]
pub fn UploadZone(
    parent_id: RwSignal<Option<String>>,
    #[prop(into)] on_uploaded: Callback<()>,
) -> impl IntoView {
    let locale = use_locale();
    let entries: RwSignal<Vec<UploadEntry>> = RwSignal::new(Vec::new());
    let drag_over: RwSignal<bool> = RwSignal::new(false);
    let input_ref: NodeRef<leptos::html::Input> = NodeRef::new();

    // Shared by the drop and picker handlers; `Rc` so both `move`
    // closures can own a handle to it.
    let start_upload = std::rc::Rc::new(move |files: Vec<web_sys::File>| {
        for file in files {
            let name = file.name();
            let size = file.size() as u64;
            // Read the destination at upload time, not at render time.
            let parent_id = parent_id.get();
            let on_uploaded = on_uploaded;
            entries.update(|list| {
                list.push(UploadEntry {
                    name: name.clone(),
                    progress: 0.0,
                    status_key: Some("upload.uploading".to_string()),
                    error_key: None,
                    done: false,
                });
            });
            let entry_index = entries.get_untracked().len() - 1;
            let entries = entries;
            spawn_local(async move {
                let set_entry = move |progress: f64, status_key: Option<String>, error_key: Option<String>, done: bool| {
                    entries.update(|list| {
                        if let Some(entry) = list.get_mut(entry_index) {
                            entry.progress = progress;
                            entry.status_key = status_key;
                            entry.error_key = error_key;
                            entry.done = done;
                        }
                    });
                };
                let result = upload_one(&file, size, parent_id.as_deref()).await;
                match result {
                    Ok(_) => {
                        set_entry(1.0, Some("upload.complete".to_string()), None, true);
                        on_uploaded.run(());
                    }
                    Err(err) => {
                        set_entry(
                            0.0,
                            Some("upload.failed".to_string()),
                            Some(err.locale_key()),
                            false,
                        );
                    }
                }
            });
        }
    });

    let drop_upload = start_upload.clone();
    let on_drop = move |ev: leptos::ev::DragEvent| {
        ev.prevent_default();
        drag_over.set(false);
        if let Some(data) = ev.data_transfer()
            && let Some(list) = data.files()
        {
            let mut files = Vec::new();
            let count = list.length();
            for index in 0..count {
                if let Some(file) = list.get(index) {
                    files.push(file);
                }
            }
            drop_upload(files);
        }
    };

    let pick_upload = start_upload.clone();
    let on_pick = move |ev: leptos::ev::Event| {
        let input = leptos::prelude::event_target::<HtmlInputElement>(&ev);
        if let Some(list) = input.files() {
            let mut files = Vec::new();
            for index in 0..list.length() {
                if let Some(file) = list.get(index) {
                    files.push(file);
                }
            }
            pick_upload(files);
        }
        input.set_value("");
    };

    view! {
        <section class="upload-zone" aria-label=move || tr("files.upload")>
            <div
                class="dropzone"
                class:drag-over=move || drag_over.get()
                role="button"
                tabindex="0"
                aria-label=move || tr("files.drop_hint")
                on:dragover=move |ev: leptos::ev::DragEvent| {
                    ev.prevent_default();
                    drag_over.set(true);
                }
                on:dragleave=move |_| drag_over.set(false)
                on:drop=on_drop
                on:keydown=move |ev: leptos::ev::KeyboardEvent| {
                    if ev.key() == "Enter" || ev.key() == " " {
                        ev.prevent_default();
                        if let Some(input) = input_ref.get() {
                            input.click();
                        }
                    }
                }
                on:click=move |_| {
                    if let Some(input) = input_ref.get() {
                        input.click();
                    }
                }
            >
                <p>{move || tr("files.drop_hint")}</p>
                <p class="hint">{move || tr("files.upload_hint")}</p>
                <input
                    node_ref=input_ref
                    type="file"
                    multiple
                    class="visually-hidden"
                    data-testid="file-input"
                    aria-label=move || tr("files.upload")
                    on:change=on_pick
                />
            </div>
            <ul class="upload-list" aria-live="polite">
                <For
                    each=move || entries.get()
                    key=|entry| entry.name.clone()
                    let:entry
                >
                    <UploadRow entry=entry locale=locale />
                </For>
            </ul>
        </section>
    }
}

/// One upload's progress row.
#[component]
fn UploadRow(entry: UploadEntry, locale: RwSignal<Locale>) -> impl IntoView {
    let percent = (entry.progress * 100.0) as u64;
    let name = entry.name.clone();
    // A separate clone for the aria-label closure, so the closure's
    // `move` does not take the name the row itself renders.
    let aria_name = entry.name.clone();
    let status_text = entry
        .status_key
        .clone()
        .map(|key| tr(&key, locale.get()))
        .unwrap_or_default();
    let error_text = entry
        .error_key
        .clone()
        .map(|key| tr(&key, locale.get()));
    let has_error = error_text.is_some();
    let error_text = error_text.unwrap_or_default();
    view! {
        <li class="upload-row" data-testid="upload-row">
            <span class="upload-name">{name}</span>
            <progress value=entry.progress.to_string() max="1" aria-label=move || {
                tr_params("upload.progress", locale.get(), &[("name", &aria_name)])
            }>{percent}"%"</progress>
            <span class="upload-status">
                {status_text} " " {move || format!("{percent}%")}
            </span>
            <Show when=move || has_error fallback=|| view! { <></> }>
                <span class="error" role="alert">{error_text.clone()}</span>
            </Show>
        </li>
    }
}

/// Dispatch one file: multipart under the cap, tus above it, tus retry
/// on a 413 from multipart.
async fn upload_one(
    file: &web_sys::File,
    size: u64,
    parent_id: Option<&str>,
) -> Result<crate::api::FileItem, ApiError> {
    if size <= SMALL_UPLOAD_MAX_BYTES {
        match upload_small(parent_id, file).await {
            Ok(item) => Ok(item),
            Err(err) if err.code == "payload_too_large" => {
                upload_with_tus(file, parent_id).await
            }
            Err(err) => Err(err),
        }
    } else {
        upload_with_tus(file, parent_id).await
    }
}

/// Run a tus upload with progress/status signals (not rendered here; the
/// entry row shows completion/failure).
async fn upload_with_tus(
    file: &web_sys::File,
    parent_id: Option<&str>,
) -> Result<crate::api::FileItem, ApiError> {
    let progress: RwSignal<f64> = RwSignal::new(0.0);
    let status: RwSignal<TusStatus> = RwSignal::new(TusStatus::Creating);
    tus_upload(file, parent_id, progress, status).await
}
