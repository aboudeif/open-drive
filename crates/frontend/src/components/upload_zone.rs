//! Upload zone: drag-drop + file picker, multipart and tus dispatch,
//! plus the floating uploads panel.
//!
//! Routing rule (doc 02 FR-F2): files at or below the small-upload cap
//! go by single-request multipart; larger files go by resumable tus.
//! A 413 from multipart falls back to tus. A tus failure is never
//! silently downgraded to a non-resumable upload for a large file.
//!
//! Upload state lives in a context-provided [`UploadStore`] (one per
//! app), so the drop zone on the Files page and the floating
//! [`UploadsPanel`] (rendered in the app shell, visible on every page)
//! share it. Progress comes from the real tus `progress` signal in
//! `tus.rs` — a poll loop copies that signal into the entry; nothing
//! is simulated or faked. Multipart uploads have no progress events,
//! so they render an indeterminate bar until they finish.
//!
//! Every entry reports progress and a locale-mapped error; nothing is
//! logged to the console and no file content ever leaves the upload
//! requests. Failed rows retain their browser file handle and destination
//! for a user-initiated retry during the current app session; finished rows
//! can be dismissed.

use leptos::prelude::*;
use wasm_bindgen_futures::spawn_local;
use web_sys::HtmlInputElement;

use crate::api::{ApiError, sleep_ms, upload_small};
use crate::constants::{PERCENT_SCALE, SMALL_UPLOAD_MAX_BYTES, UPLOAD_PROGRESS_POLL_INTERVAL_MS};
use crate::i18n::{tr, tr_params};
use crate::tus::{TusStatus, tus_upload};

/// One in-flight or finished upload, rendered as a progress row.
#[derive(Clone)]
pub struct UploadEntry {
    /// Stable id (entries are looked up by id, never by index, so a
    /// dismiss cannot shift another entry's updates).
    pub id: u64,
    /// File name (data from the user's own file picker, not UI copy).
    pub name: String,
    /// 0.0–1.0 while a tus upload reports real progress; `None` while
    /// a multipart upload is in flight (no progress events exist for
    /// it — the bar renders indeterminate, never faked).
    pub progress: Option<f64>,
    /// Locale key of the status line, or `None` while uploading.
    pub status_key: Option<String>,
    /// Rendered failure message, when failed (already localized;
    /// the server request id is appended when present).
    pub error_message: Option<String>,
    /// Whether the upload finished successfully.
    pub done: bool,
    /// The browser-owned file handle is retained for a user-initiated retry
    /// during this app session. It is deliberately never persisted: browsers
    /// cannot safely restore a file handle after a full reload.
    pub file: web_sys::File,
    /// Destination captured when the upload was started, so retry does not
    /// accidentally send a file to whichever folder is currently open.
    pub parent_id: Option<String>,
    /// Refreshes the originating listing after a successful retry.
    pub on_uploaded: Callback<()>,
}

/// Shared upload state, provided once at the app root.
#[derive(Clone, Copy)]
pub struct UploadStore {
    /// All entries, newest last.
    pub entries: RwSignal<Vec<UploadEntry>>,
    /// Next entry id.
    pub next_id: RwSignal<u64>,
    /// Whether the floating panel is collapsed to its header.
    pub collapsed: RwSignal<bool>,
}

/// Provide the upload store in context. Called once at the app root.
pub fn provide_uploads() -> UploadStore {
    let store = UploadStore {
        entries: RwSignal::new(Vec::new()),
        next_id: RwSignal::new(0),
        collapsed: RwSignal::new(false),
    };
    provide_context(store);
    store
}

/// Read the upload store from context.
pub fn use_uploads() -> UploadStore {
    expect_context::<UploadStore>()
}

/// Start one upload and add its durable-in-session queue entry. Keeping this
/// logic outside the picker component lets the floating manager retry an
/// upload using the same file and destination.
fn enqueue_upload(
    store: UploadStore,
    file: web_sys::File,
    parent_id: Option<String>,
    on_uploaded: Callback<()>,
) {
    let name = file.name();
    let size = file.size() as u64;
    let entries = store.entries;
    let id = store.next_id.get_untracked();
    store.next_id.set(id + 1);
    entries.update(|list| {
        list.push(UploadEntry {
            id,
            name: name.clone(),
            progress: None,
            status_key: Some("upload.uploading".to_string()),
            error_message: None,
            done: false,
            file: file.clone(),
            parent_id: parent_id.clone(),
            on_uploaded,
        });
    });

    // The tus progress/status signals are mirrored from real transport
    // events; multipart remains indeterminate until it has a result.
    let progress: RwSignal<f64> = RwSignal::new(0.0);
    let status: RwSignal<TusStatus> = RwSignal::new(TusStatus::Creating);
    let finished: RwSignal<bool> = RwSignal::new(false);
    let entries_for_mirror = entries;
    spawn_local(async move {
        loop {
            sleep_ms(UPLOAD_PROGRESS_POLL_INTERVAL_MS).await;
            if finished.get_untracked() {
                break;
            }
            let value = progress.get_untracked();
            entries_for_mirror.update(|list| {
                if let Some(entry) = list.iter_mut().find(|entry| entry.id == id) {
                    entry.progress = Some(value);
                    if status.get_untracked() == TusStatus::Failed {
                        entry.status_key = Some("upload.failed".to_string());
                    }
                }
            });
        }
    });
    let entries_for_upload = entries;
    spawn_local(async move {
        let result = upload_one(&file, size, parent_id.as_deref(), progress, status).await;
        finished.set(true);
        match result {
            Ok(_) => {
                entries_for_upload.update(|list| {
                    if let Some(entry) = list.iter_mut().find(|entry| entry.id == id) {
                        entry.progress = Some(1.0);
                        entry.status_key = Some("upload.complete".to_string());
                        entry.error_message = None;
                        entry.done = true;
                    }
                });
                on_uploaded.run(());
            }
            Err(err) => {
                entries_for_upload.update(|list| {
                    if let Some(entry) = list.iter_mut().find(|entry| entry.id == id) {
                        entry.progress = None;
                        entry.status_key = Some("upload.failed".to_string());
                        entry.error_message = Some(err.message());
                        entry.done = false;
                    }
                });
            }
        }
    });
}

/// Props: destination folder signal (`None` = root; read at upload
/// time so navigating folders updates the destination) and a callback
/// fired whenever an upload completes, so the browser refreshes.
#[component]
pub fn UploadZone(
    parent_id: RwSignal<Option<String>>,
    #[prop(into)] on_uploaded: Callback<()>,
) -> impl IntoView {
    let store = use_uploads();
    let drag_over: RwSignal<bool> = RwSignal::new(false);
    let input_ref: NodeRef<leptos::html::Input> = NodeRef::new();

    // Shared by the drop and picker handlers; `Rc` so both `move`
    // closures can own a handle to it.
    let start_upload = std::rc::Rc::new(move |files: Vec<web_sys::File>| {
        for file in files {
            // Read the destination at upload time, not at render time.
            let parent_id = parent_id.get();
            enqueue_upload(store, file, parent_id, on_uploaded);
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
        </section>
    }
}

/// Floating, minimizable uploads panel (bottom corner, rendered in the
/// app shell). Hidden while no upload has ever started; the header
/// shows the overall state (uploading vs finished) and a
/// collapse/expand toggle, and each row shows one upload's real
/// progress. Finished rows can be dismissed.
#[component]
pub fn UploadsPanel() -> impl IntoView {
    let store = use_uploads();
    // `Callback` (Copy): the `For` children closure must stay `Fn`,
    // so the dismiss handler is a `Copy` handle, not a plain closure.
    let dismiss: Callback<u64> = Callback::new(move |id: u64| {
        store
            .entries
            .update(|list| list.retain(|entry| entry.id != id));
    });
    let retry: Callback<u64> = Callback::new(move |id: u64| {
        let failed = store
            .entries
            .get_untracked()
            .into_iter()
            .find(|entry| entry.id == id && entry.error_message.is_some());
        if let Some(entry) = failed {
            // Replace the failed row with a fresh transport attempt. The file
            // handle, original folder and refresh callback remain unchanged.
            store
                .entries
                .update(|list| list.retain(|candidate| candidate.id != id));
            enqueue_upload(store, entry.file, entry.parent_id, entry.on_uploaded);
        }
    });
    let toggle = move |_| store.collapsed.update(|collapsed| *collapsed = !*collapsed);

    view! {
        <Show when=move || !store.entries.get().is_empty() fallback=|| view! { <></> }>
            <aside class="uploads-panel" aria-label=move || tr("upload.panel_title") data-testid="uploads-panel">
                <div class="uploads-panel-header">
                    <span class="uploads-panel-title">
                        {move || tr("upload.panel_title")}
                        " — "
                        {move || {
                            let any_active = store
                                .entries
                                .get()
                                .iter()
                                .any(|entry| !entry.done && entry.error_message.is_none());
                            let has_failure = store
                                .entries
                                .get()
                                .iter()
                                .any(|entry| entry.error_message.is_some());
                            if any_active {
                                tr("upload.uploading")
                            } else if has_failure {
                                tr("upload.failed")
                            } else {
                                tr("upload.complete")
                            }
                        }}
                    </span>
                    <button
                        type="button"
                        class="btn btn-icon"
                        data-testid="uploads-panel-toggle"
                        aria-label=move || {
                            if store.collapsed.get() {
                                tr("upload.panel_expand")
                            } else {
                                tr("upload.panel_collapse")
                            }
                        }
                        aria-expanded=move || (!store.collapsed.get()).to_string()
                        on:click=toggle
                    >
                        {move || {
                            if store.collapsed.get() {
                                view! { <crate::components::icons::Icon kind="chevron-up" /> }.into_any()
                            } else {
                                view! { <crate::components::icons::Icon kind="chevron-down" /> }.into_any()
                            }
                        }}
                    </button>
                </div>
                <Show when=move || !store.collapsed.get() fallback=|| view! { <></> }>
                    <ul class="upload-list" aria-live="polite">
                        <For
                            each=move || store.entries.get()
                            key=|entry| entry.id
                            let:entry
                        >
                            <UploadRow entry=entry on_dismiss=dismiss on_retry=retry />
                        </For>
                    </ul>
                </Show>
            </aside>
        </Show>
    }
}

/// One upload's progress row.
#[component]
fn UploadRow(
    entry: UploadEntry,
    #[prop(into)] on_dismiss: Callback<u64>,
    #[prop(into)] on_retry: Callback<u64>,
) -> impl IntoView {
    let percent = entry
        .progress
        .map(|progress| (progress * PERCENT_SCALE) as u64);
    let name = entry.name.clone();
    // A separate clone for the aria-label closure, so the closure's
    // `move` does not take the name the row itself renders.
    let aria_name = entry.name.clone();
    let status_text = entry
        .status_key
        .clone()
        .map(|key| tr(&key))
        .unwrap_or_default();
    let error_text = entry.error_message.clone();
    let has_error = error_text.is_some();
    let error_text = error_text.unwrap_or_default();
    let is_finished = entry.done || has_error;
    let dismiss_id = entry.id;
    let dismiss = move |_| on_dismiss.run(dismiss_id);
    let retry_id = entry.id;
    let retry = move |_| on_retry.run(retry_id);
    view! {
        <li class="upload-row" data-testid="upload-row">
            <span class="upload-name">{name}</span>
            <progress
                value=move || percent.map(|value| value.to_string())
                max="100"
                aria-label=move || {
                    tr_params("upload.progress", &[("name", &aria_name)])
                }
            >
                {move || percent.map(|value| format!("{value}%")).unwrap_or_default()}
            </progress>
            <span class="upload-status">
                {status_text} " " {move || percent.map(|value| format!("{value}%")).unwrap_or_default()}
            </span>
            <Show when=move || has_error fallback=|| view! { <></> }>
                <span class="error" role="alert">{error_text.clone()}</span>
                <button type="button" class="btn" on:click=retry>
                    {move || tr("upload.retry")}
                </button>
            </Show>
            <Show when=move || is_finished fallback=|| view! { <></> }>
                <button
                    type="button"
                    class="btn btn-icon"
                    aria-label=move || tr("common.close")
                    on:click=dismiss
                >
                    <crate::components::icons::Icon kind="close" />
                </button>
            </Show>
        </li>
    }
}

/// Dispatch one file: multipart under the cap, tus above it, tus retry
/// on a 413 from multipart. The tus progress/status signals are the
/// real tus events from [`tus_upload`]; multipart uploads never touch
/// them (their bar stays indeterminate).
async fn upload_one(
    file: &web_sys::File,
    size: u64,
    parent_id: Option<&str>,
    progress: RwSignal<f64>,
    status: RwSignal<TusStatus>,
) -> Result<crate::api::FileItem, ApiError> {
    if size <= SMALL_UPLOAD_MAX_BYTES {
        match upload_small(parent_id, file).await {
            Ok(item) => Ok(item),
            Err(err) if err.code == "payload_too_large" => {
                upload_with_tus(file, parent_id, progress, status).await
            }
            Err(err) => Err(err),
        }
    } else {
        upload_with_tus(file, parent_id, progress, status).await
    }
}

/// Run a tus upload with the given progress/status signals (reported
/// by [`tus_upload`] from real chunk offsets).
async fn upload_with_tus(
    file: &web_sys::File,
    parent_id: Option<&str>,
    progress: RwSignal<f64>,
    status: RwSignal<TusStatus>,
) -> Result<crate::api::FileItem, ApiError> {
    tus_upload(file, parent_id, progress, status).await
}
