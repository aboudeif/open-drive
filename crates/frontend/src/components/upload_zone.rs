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
//! share it. Progress comes from the real tus signals in `tus.rs` — a
//! poll loop copies those signals into the entry; nothing is simulated
//! or faked. Multipart uploads have no progress events, so they render
//! an indeterminate bar until they finish.
//!
//! Phase 2, item 2.1 (Upload Manager, doc 09 §12): tus uploads can be
//! paused, resumed and cancelled from the panel. Pause halts the chunk
//! loop (the server session and offset are kept); resume continues
//! from the same offset; cancel terminates the server session (DELETE)
//! so no orphaned staged upload remains. In-progress tus sessions are
//! persisted to localStorage ([`crate::upload_manager`]) and, after a
//! page refresh, the panel lists the interrupted uploads: resuming
//! asks the user to re-select the same file (browsers cannot restore
//! a file handle across a reload), reconciles with the server FIRST,
//! and only then sends bytes from the server's offset. A session the
//! server no longer has is shown as expired — never silently restarted
//! from zero.
//!
//! Every entry reports progress and a locale-mapped error; nothing is
//! logged to the console and no file content ever leaves the upload
//! requests. Failed rows retain their browser file handle and
//! destination for a user-initiated retry during the current app
//! session; finished rows can be dismissed (dismissing never deletes
//! the uploaded file).

use leptos::prelude::*;
use wasm_bindgen_futures::spawn_local;
use web_sys::HtmlInputElement;

use crate::api::{ApiError, StorageUsage, get_file, get_storage_usage, sleep_ms, upload_small};
use crate::components::icons::Icon;
use crate::components::nav::use_storage_refresh;
use crate::constants::{
    PERCENT_SCALE, SMALL_UPLOAD_MAX_BYTES, THUMBNAIL_POLL_INTERVAL_MS, THUMBNAIL_POLL_MAX_ATTEMPTS,
    UPLOAD_COMPLETED_AUTO_CLEAR_MS, UPLOAD_PROGRESS_POLL_INTERVAL_MS,
    UPLOAD_SWIPE_CANCEL_THRESHOLD_PX,
};
use crate::format::format_size;
use crate::i18n::{tr, tr_params};
use crate::tus::{
    TUS_CANCELLED_CODE, TusDriver, TusStatus, fetch_upload_session, is_session_gone,
    terminate_upload_session, tus_resume_upload, tus_upload,
};
use crate::upload_manager::{
    PersistedUpload, ReconcileOutcome, UploadState, decide_reconcile, file_matches_record,
    parse_records, serialize_records,
};

/// One in-flight or finished upload, rendered as a progress row.
#[derive(Clone)]
pub struct UploadEntry {
    /// Stable id (entries are looked up by id, never by index, so a
    /// dismiss cannot shift another entry's updates).
    pub id: u64,
    /// File name (data from the user's own file picker, not UI copy).
    pub name: String,
    /// Declared total size in bytes.
    pub size_bytes: u64,
    /// Bytes the server confirmed (real tus offsets; 0 for multipart
    /// until it finishes).
    pub uploaded_bytes: u64,
    /// 0.0–1.0 while a tus upload reports real progress; `None` while
    /// a multipart upload is in flight (no progress events exist for
    /// it — the bar renders indeterminate, never faked).
    pub progress: Option<f64>,
    /// Display state (doc 09 §12.1); the status line is the state's
    /// locale key, so the row can never show a state it has no copy for.
    pub state: UploadState,
    /// Rendered failure message, when failed (already localized;
    /// the server request id is appended when present).
    pub error_message: Option<String>,
    /// The browser-owned file handle is retained for a user-initiated retry
    /// during this app session. It is deliberately never persisted: browsers
    /// cannot safely restore a file handle after a full reload, so a
    /// recovered entry carries `None` until the user re-selects the file.
    pub file: Option<web_sys::File>,
    /// Destination captured when the upload was started, so retry does not
    /// accidentally send a file to whichever folder is currently open.
    pub parent_id: Option<String>,
    /// `webkitRelativePath` of a folder upload (FL-35), e.g.
    /// `Picked/sub/file.txt`. `None` uploads into `parent_id`
    /// directly. The server recreates the folder tree during
    /// finalisation.
    pub relative_path: Option<String>,
    /// Refreshes the originating listing after a successful retry.
    pub on_uploaded: Callback<()>,
    /// The tus upload id, once the session exists (persisted for
    /// refresh recovery).
    pub upload_id: Option<String>,
    /// The promoted file's id, once the server confirmed the upload
    /// (review-fix round item 1): the row polls `get_file` on it
    /// while an image thumbnail is pending, so the "preparing
    /// image" line shows until the thumbnail is ready.
    pub file_id: Option<String>,
    /// The tus upload URL, once the session exists (persisted for
    /// refresh recovery).
    pub upload_url: Option<String>,
    /// Live tus driver for pause/cancel/resume while the transport
    /// runs; `None` for multipart uploads (single request — nothing
    /// to pause) and for recovered entries (no transport yet).
    pub driver: Option<TusDriver>,
    /// `File.last_modified` at enqueue time, for the re-select
    /// identity check (persisted with the record).
    pub last_modified_ms: Option<i64>,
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
    /// Entry id awaiting a re-selected file (the panel's resume file
    /// input serves exactly one entry at a time).
    pub resume_target: RwSignal<Option<u64>>,
    /// The listing-refresh callback published by `UploadZone` (the
    /// only place that owns one). Recovered entries are created with
    /// a no-op callback and pick this one up in `resume_with_file`,
    /// so a resumed upload refreshes the browser on completion.
    pub on_uploaded: RwSignal<Callback<()>>,
}

/// Provide the upload store in context. Called once at the app root.
pub fn provide_uploads() -> UploadStore {
    let store = UploadStore {
        entries: RwSignal::new(Vec::new()),
        next_id: RwSignal::new(0),
        collapsed: RwSignal::new(false),
        resume_target: RwSignal::new(None),
        on_uploaded: RwSignal::new(Callback::new(|_| {})),
    };
    provide_context(store);
    recover_persisted_uploads(store);
    store
}

/// Enqueue a batch of browser-picked files into the global upload store.
pub fn enqueue_files_to_store(
    store: UploadStore,
    files: Vec<web_sys::File>,
    parent_id: Option<String>,
    on_uploaded: Callback<()>,
) {
    enqueue_files_with_paths_to_store(
        store,
        files.into_iter().map(|file| (file, None)).collect(),
        parent_id,
        on_uploaded,
    );
}

/// Enqueue files with their folder-upload relative paths (FL-35).
/// Each pair is `(file, webkitRelativePath)`; `None` uploads into
/// `parent_id` directly.
pub fn enqueue_files_with_paths_to_store(
    store: UploadStore,
    files: Vec<(web_sys::File, Option<String>)>,
    parent_id: Option<String>,
    on_uploaded: Callback<()>,
) {
    store.on_uploaded.set(on_uploaded);
    for (file, relative_path) in files {
        enqueue_upload(store, file, parent_id.clone(), relative_path, on_uploaded);
    }
}

/// Read the upload store from context.
pub fn use_uploads() -> UploadStore {
    expect_context::<UploadStore>()
}

/// Read the persisted tus sessions from localStorage. A missing or
/// corrupt store yields no records (the panel starts empty) rather
/// than failing the page load.
fn read_persisted() -> Vec<PersistedUpload> {
    let Some(storage) = web_sys::window().and_then(|window| window.local_storage().ok().flatten())
    else {
        return Vec::new();
    };
    let raw = storage
        .get_item(crate::constants::UPLOAD_SESSIONS_STORAGE_KEY)
        .ok()
        .flatten()
        .unwrap_or_default();
    parse_records(&raw)
}

/// Write the persisted tus sessions to localStorage (best effort: a
/// storage failure must never fail an upload).
fn write_persisted(records: &[PersistedUpload]) {
    if let Some(storage) =
        web_sys::window().and_then(|window| window.local_storage().ok().flatten())
    {
        let _ = storage.set_item(
            crate::constants::UPLOAD_SESSIONS_STORAGE_KEY,
            &serialize_records(records),
        );
    }
}

/// Persist one entry's session (insert or replace by upload id), when
/// it has a live tus session. Entries without a session (multipart,
/// or not started yet) leave the store untouched.
fn persist_entry(entry: &UploadEntry) {
    let Some(upload_id) = entry.upload_id.clone() else {
        return;
    };
    let Some(upload_url) = entry.upload_url.clone() else {
        return;
    };
    let record = PersistedUpload {
        version: crate::upload_manager::PERSISTED_UPLOAD_VERSION,
        upload_id,
        upload_url,
        name: entry.name.clone(),
        size_bytes: entry.size_bytes,
        uploaded_bytes: entry.uploaded_bytes,
        parent_id: entry.parent_id.clone(),
        relative_path: entry.relative_path.clone(),
        last_modified_ms: entry.last_modified_ms,
        updated_at_ms: js_sys::Date::now() as i64,
    };
    let mut records = read_persisted();
    if let Some(existing) = records
        .iter_mut()
        .find(|existing| existing.upload_id == record.upload_id)
    {
        *existing = record;
    } else {
        records.push(record);
    }
    write_persisted(&records);
}

/// Drop one upload id from the persisted store (completed, cancelled,
/// or dismissed — nothing left to recover).
fn forget_persisted(upload_id: &str) {
    let mut records = read_persisted();
    let before = records.len();
    records.retain(|record| record.upload_id != upload_id);
    if records.len() != before {
        write_persisted(&records);
    }
}

/// Restore interrupted uploads after a refresh (doc 09 §12.3): every
/// persisted record becomes an `Interrupted` entry, then each is
/// reconciled with the server before any byte is sent. A live session
/// stays resumable at the server's offset; an already-completed one
/// becomes `Completed` (its record is dropped — the file is in the
/// listing); a gone one becomes `Expired` (its record is kept, so the
/// row survives until dismissed); an unreachable server leaves the
/// entry `Interrupted` and the resume attempt reconciles again.
fn recover_persisted_uploads(store: UploadStore) {
    let records = read_persisted();
    if records.is_empty() {
        return;
    }
    for record in records {
        let id = store.next_id.get_untracked();
        store.next_id.set(id + 1);
        let progress = if record.size_bytes > 0 {
            Some(record.uploaded_bytes as f64 / record.size_bytes as f64)
        } else {
            None
        };
        store.entries.update(|list| {
            list.push(UploadEntry {
                id,
                name: record.name.clone(),
                size_bytes: record.size_bytes,
                uploaded_bytes: record.uploaded_bytes,
                progress,
                state: UploadState::Interrupted,
                error_message: None,
                file: None,
                parent_id: record.parent_id.clone(),
                relative_path: record.relative_path.clone(),
                // No-op until the user resumes: `resume_with_file`
                // replaces it with the live callback published by
                // `UploadZone` (see `UploadStore::on_uploaded`).
                on_uploaded: Callback::new(|_| {}),
                upload_id: Some(record.upload_id.clone()),
                file_id: None,
                upload_url: Some(record.upload_url.clone()),
                driver: None,
                last_modified_ms: record.last_modified_ms,
            });
        });
        let entries = store.entries;
        let upload_url = record.upload_url.clone();
        let upload_id = record.upload_id.clone();
        spawn_local(async move {
            let outcome = match fetch_upload_session(&upload_url).await {
                Ok(session) => {
                    decide_reconcile(Ok((session.status, session.upload_offset, session.file_id)))
                }
                Err(err) => decide_reconcile(Err(err.code)),
            };
            match outcome {
                ReconcileOutcome::Resumable { server_offset } => {
                    entries.update(|list| {
                        if let Some(entry) = list
                            .iter_mut()
                            .find(|entry| entry.upload_id.as_deref() == Some(upload_id.as_str()))
                        {
                            entry.uploaded_bytes = server_offset;
                            if entry.size_bytes > 0 {
                                entry.progress =
                                    Some(server_offset as f64 / entry.size_bytes as f64);
                            }
                        }
                    });
                }
                ReconcileOutcome::AlreadyCompleted { file_id } => {
                    entries.update(|list| {
                        if let Some(entry) = list
                            .iter_mut()
                            .find(|entry| entry.upload_id.as_deref() == Some(upload_id.as_str()))
                        {
                            entry.state = UploadState::Completed;
                            entry.progress = Some(1.0);
                            entry.uploaded_bytes = entry.size_bytes;
                            entry.file_id = Some(file_id);
                        }
                    });
                    forget_persisted(&upload_id);
                }
                ReconcileOutcome::Expired => {
                    entries.update(|list| {
                        if let Some(entry) = list
                            .iter_mut()
                            .find(|entry| entry.upload_id.as_deref() == Some(upload_id.as_str()))
                        {
                            entry.state = UploadState::Expired;
                        }
                    });
                }
                ReconcileOutcome::Unknown => {
                    // Leave the entry Interrupted; the resume attempt
                    // reconciles again.
                }
            }
        });
    }
}

/// Map a live tus status onto the panel state. `Resuming` (a chunk
/// retry) still shows as uploading: bytes are expected to move.
fn state_for_tus_status(status: TusStatus) -> UploadState {
    match status {
        TusStatus::Creating => UploadState::Preparing,
        TusStatus::Uploading | TusStatus::Resuming => UploadState::Uploading,
        TusStatus::Paused => UploadState::Paused,
        TusStatus::Processing => UploadState::Finalizing,
        TusStatus::Done => UploadState::Completed,
        TusStatus::Failed => UploadState::Failed,
        TusStatus::Cancelled => UploadState::Canceled,
    }
}

/// Start one upload and add its durable-in-session queue entry. Keeping this
/// logic outside the picker component lets the floating manager retry an
/// upload using the same file and destination.
fn enqueue_upload(
    store: UploadStore,
    file: web_sys::File,
    parent_id: Option<String>,
    relative_path: Option<String>,
    on_uploaded: Callback<()>,
) {
    let name = file.name();
    let size = file.size() as u64;
    let last_modified_ms = Some(file.last_modified() as i64);
    let entries = store.entries;
    let id = store.next_id.get_untracked();
    store.next_id.set(id + 1);
    entries.update(|list| {
        list.push(UploadEntry {
            id,
            name: name.clone(),
            size_bytes: size,
            uploaded_bytes: 0,
            progress: None,
            state: UploadState::Queued,
            error_message: None,
            file: Some(file.clone()),
            parent_id: parent_id.clone(),
            relative_path: relative_path.clone(),
            on_uploaded,
            upload_id: None,
            file_id: None,
            upload_url: None,
            driver: None,
            last_modified_ms,
        });
    });
    start_transport(store, id, file, parent_id, relative_path, None, false);
}

/// Run (or re-run) the transport for entry `id` with `file`:
/// a fresh tus session, or a resume of `resume`'s existing session
/// (reconciled first — see [`tus_resume_upload`]). Creates a fresh
/// driver, spawns the mirror loop that copies its live signals into
/// the entry (and persists the session), and spawns the upload task.
/// Multipart (small) files bypass tus and the driver entirely, unless
/// `force_tus` is set (the 413 fallback: the server already refused
/// the multipart path once, so retrying it would loop forever).
fn start_transport(
    store: UploadStore,
    id: u64,
    file: web_sys::File,
    parent_id: Option<String>,
    relative_path: Option<String>,
    resume: Option<(String, String)>,
    force_tus: bool,
) {
    let size = file.size() as u64;
    let entries = store.entries;
    let storage_refresh = use_storage_refresh();
    // A tus upload gets a live driver; a multipart upload does not.
    let driver = if size > SMALL_UPLOAD_MAX_BYTES || resume.is_some() || force_tus {
        Some(TusDriver::new())
    } else {
        None
    };
    entries.update(|list| {
        if let Some(entry) = list.iter_mut().find(|entry| entry.id == id) {
            entry.driver = driver;
            entry.state = UploadState::Preparing;
            entry.error_message = None;
            entry.file = Some(file.clone());
            if let Some((upload_id, upload_url)) = &resume {
                entry.upload_id = Some(upload_id.clone());
                entry.upload_url = Some(upload_url.clone());
            }
        }
    });
    let Some(driver) = driver else {
        // Multipart path: one request, indeterminate progress.
        let entries_for_upload = entries;
        entries_for_upload.update(|list| {
            if let Some(entry) = list.iter_mut().find(|entry| entry.id == id) {
                entry.state = UploadState::Uploading;
            }
        });
        spawn_local(async move {
            let result = upload_small(parent_id.as_deref(), &file, relative_path.as_deref()).await;
            match result {
                Ok(created) => {
                    let created_id = created.id.clone();
                    entries_for_upload.update(|list| {
                        if let Some(entry) = list.iter_mut().find(|entry| entry.id == id) {
                            entry.progress = Some(1.0);
                            entry.uploaded_bytes = entry.size_bytes;
                            entry.state = UploadState::Completed;
                            entry.error_message = None;
                            entry.file_id = Some(created_id);
                        }
                    });
                    if let Some(entry) = entries_for_upload
                        .get_untracked()
                        .into_iter()
                        .find(|entry| entry.id == id)
                    {
                        entry.on_uploaded.run(());
                    }
                    if let Some(refresh) = storage_refresh {
                        refresh.0.update(|n| *n += 1);
                    }
                }
                Err(err) if err.code == "payload_too_large" => {
                    // The server disagrees about the cap: fall back
                    // to tus with a driver (same entry, same id).
                    // `force_tus` stops this from looping back here.
                    start_transport(store, id, file, parent_id, relative_path, None, true);
                }
                Err(err) => {
                    entries_for_upload.update(|list| {
                        if let Some(entry) = list.iter_mut().find(|entry| entry.id == id) {
                            entry.progress = None;
                            entry.state = UploadState::Failed;
                            entry.error_message = Some(err.message());
                        }
                    });
                }
            }
        });
        return;
    };

    // The tus progress/status/offset signals are mirrored from real
    // transport events; the session is persisted as soon as it exists
    // and after every chunk, so a refresh can recover the upload.
    // Writes are throttled to actual changes (a new session id, or a
    // moved offset) instead of every 100 ms poll.
    let finished: RwSignal<bool> = RwSignal::new(false);
    let entries_for_mirror = entries;
    spawn_local(async move {
        let mut last_persisted_offset: Option<u64> = None;
        loop {
            sleep_ms(UPLOAD_PROGRESS_POLL_INTERVAL_MS).await;
            if finished.get_untracked() {
                break;
            }
            let value = driver.progress.get_untracked();
            let offset = driver.offset.get_untracked();
            let status = driver.status.get_untracked();
            entries_for_mirror.update(|list| {
                if let Some(entry) = list.iter_mut().find(|entry| entry.id == id) {
                    entry.progress = Some(value);
                    entry.uploaded_bytes = offset;
                    entry.state = state_for_tus_status(status);
                    entry.upload_id = driver.upload_id.get_untracked();
                    entry.upload_url = driver.upload_url.get_untracked();
                    if entry.upload_id.is_some() && last_persisted_offset != Some(offset) {
                        last_persisted_offset = Some(offset);
                        persist_entry(entry);
                    }
                }
            });
        }
    });
    let entries_for_upload = entries;
    spawn_local(async move {
        let result = upload_with_tus(
            &file,
            parent_id.as_deref(),
            relative_path.as_deref(),
            resume.as_ref(),
            &driver,
        )
        .await;
        finished.set(true);
        match result {
            Ok(item) => {
                let mut completed_id: Option<String> = None;
                let promoted_id = item.id.clone();
                entries_for_upload.update(|list| {
                    if let Some(entry) = list.iter_mut().find(|entry| entry.id == id) {
                        entry.progress = Some(1.0);
                        entry.uploaded_bytes = entry.size_bytes;
                        entry.state = UploadState::Completed;
                        entry.error_message = None;
                        entry.file_id = Some(promoted_id);
                        completed_id = entry.upload_id.clone();
                    }
                });
                if let Some(upload_id) = completed_id {
                    forget_persisted(&upload_id);
                }
                if let Some(entry) = entries_for_upload
                    .get_untracked()
                    .into_iter()
                    .find(|entry| entry.id == id)
                {
                    entry.on_uploaded.run(());
                }
                if let Some(refresh) = storage_refresh {
                    refresh.0.update(|n| *n += 1);
                }
            }
            Err(err) => {
                // A cancel is not a failure: the session was
                // terminated on purpose and the record is dropped.
                if err.code == TUS_CANCELLED_CODE {
                    let mut cancelled_id: Option<String> = None;
                    entries_for_upload.update(|list| {
                        if let Some(entry) = list.iter_mut().find(|entry| entry.id == id) {
                            entry.state = UploadState::Canceled;
                            entry.error_message = None;
                            cancelled_id = entry.upload_id.clone();
                        }
                    });
                    if let Some(upload_id) = cancelled_id {
                        forget_persisted(&upload_id);
                    }
                    return;
                }
                // An expired session is its own state: the user is
                // told to restart, not shown a generic failure.
                if is_session_gone(&err) {
                    entries_for_upload.update(|list| {
                        if let Some(entry) = list.iter_mut().find(|entry| entry.id == id) {
                            entry.state = UploadState::Expired;
                            entry.error_message = Some(err.message());
                        }
                    });
                    return;
                }
                entries_for_upload.update(|list| {
                    if let Some(entry) = list.iter_mut().find(|entry| entry.id == id) {
                        entry.progress = None;
                        entry.state = UploadState::Failed;
                        entry.error_message = Some(err.message());
                    }
                });
            }
        }
    });
}

/// Dispatch one file to tus: a fresh upload, or a resume of an
/// existing session. A resume whose session is gone falls back to a
/// fresh upload — the session is gone, so there is nothing to resume
/// from, and retry means "try again" (the entry only becomes
/// `Expired` when a live attempt itself finds no session, which
/// cannot happen for a session just created).
async fn upload_with_tus(
    file: &web_sys::File,
    parent_id: Option<&str>,
    relative_path: Option<&str>,
    resume: Option<&(String, String)>,
    driver: &TusDriver,
) -> Result<crate::api::FileItem, ApiError> {
    if let Some((upload_id, upload_url)) = resume {
        match tus_resume_upload(file, upload_id, upload_url, parent_id, driver).await {
            Ok(item) => Ok(item),
            Err(err) if is_session_gone(&err) => {
                // The old session is gone: start a fresh one rather
                // than failing a retry the user asked for.
                tus_upload(file, parent_id, relative_path, driver).await
            }
            Err(err) => Err(err),
        }
    } else {
        tus_upload(file, parent_id, relative_path, driver).await
    }
}

/// Resume entry `id` after a refresh: the panel's hidden file input
/// serves the re-selected file here. The file must match the
/// persisted record (name + size + last-modified); a mismatch is
/// reported on the entry and nothing is sent. A matching file resumes
/// the stored session — or, for an expired entry, starts a fresh
/// upload from zero (the user was already told the session expired).
fn resume_with_file(store: UploadStore, id: u64, file: web_sys::File) {
    let Some(entry) = store
        .entries
        .get_untracked()
        .into_iter()
        .find(|entry| entry.id == id)
    else {
        return;
    };
    let record = PersistedUpload {
        version: crate::upload_manager::PERSISTED_UPLOAD_VERSION,
        upload_id: entry.upload_id.clone().unwrap_or_default(),
        upload_url: entry.upload_url.clone().unwrap_or_default(),
        name: entry.name.clone(),
        size_bytes: entry.size_bytes,
        uploaded_bytes: entry.uploaded_bytes,
        parent_id: entry.parent_id.clone(),
        relative_path: entry.relative_path.clone(),
        last_modified_ms: entry.last_modified_ms,
        updated_at_ms: js_sys::Date::now() as i64,
    };
    if !file_matches_record(
        &file.name(),
        file.size() as u64,
        Some(file.last_modified() as i64),
        &record,
    ) {
        store.entries.update(|list| {
            if let Some(entry) = list.iter_mut().find(|entry| entry.id == id) {
                entry.error_message = Some(tr("upload.file_mismatch"));
            }
        });
        return;
    }
    let parent_id = entry.parent_id.clone();
    let relative_path = entry.relative_path.clone();
    // A recovered entry carries a no-op callback (nothing could
    // refresh the listing at recovery time); attach the live one
    // published by `UploadZone` so the browser refreshes when this
    // resumed upload completes.
    let on_uploaded = store.on_uploaded.get_untracked();
    store.entries.update(|list| {
        if let Some(entry) = list.iter_mut().find(|entry| entry.id == id) {
            entry.on_uploaded = on_uploaded;
        }
    });
    if entry.state == UploadState::Expired {
        start_transport(store, id, file, parent_id, relative_path, None, false);
    } else if let (Some(upload_id), Some(upload_url)) = (entry.upload_id, entry.upload_url) {
        start_transport(
            store,
            id,
            file,
            parent_id,
            relative_path,
            Some((upload_id, upload_url)),
            false,
        );
    } else {
        start_transport(store, id, file, parent_id, relative_path, None, false);
    }
}

/// Cancel entry `id` when no transport is running (interrupted or
/// failed with no live driver): terminate the server session directly
/// and mark the row cancelled. A session the server already dropped
/// counts as terminated (see [`terminate_upload_session`]).
fn cancel_idle_entry(store: UploadStore, id: u64) {
    let Some(entry) = store
        .entries
        .get_untracked()
        .into_iter()
        .find(|entry| entry.id == id)
    else {
        return;
    };
    let upload_url = entry.upload_url.clone();
    let upload_id = entry.upload_id.clone();
    store.entries.update(|list| {
        if let Some(entry) = list.iter_mut().find(|entry| entry.id == id) {
            entry.state = UploadState::Canceled;
            entry.error_message = None;
        }
    });
    if let Some(upload_id) = upload_id {
        forget_persisted(&upload_id);
    }
    if let Some(upload_url) = upload_url {
        spawn_local(async move {
            let _ = terminate_upload_session(&upload_url).await;
        });
    }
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
    // Publish the listing-refresh callback on the store, so a
    // recovered entry resumed from the panel (which owns no callback
    // of its own) refreshes the browser when it completes.
    Effect::new(move |_| {
        store.on_uploaded.set(on_uploaded);
    });
    let drag_over: RwSignal<bool> = RwSignal::new(false);
    let input_ref: NodeRef<leptos::html::Input> = NodeRef::new();

    // Shared by the drop and picker handlers; `Rc` so both `move`
    // closures can own a handle to it. FL-35: dropped/picked files
    // carry their `webkitRelativePath` (set by Chrome when a folder
    // is dropped or picked with `webkitdirectory`); an empty path
    // means a plain file upload into `parent_id`.
    let start_upload = std::rc::Rc::new(move |files: Vec<web_sys::File>| {
        for file in files {
            // Read the destination at upload time, not at render time.
            let parent_id = parent_id.get();
            let relative_path = crate::dom::webkit_relative_path(&file);
            let relative_path = if relative_path.is_empty() {
                None
            } else {
                Some(relative_path)
            };
            enqueue_upload(store, file, parent_id, relative_path, on_uploaded);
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
                <div class="dropzone-content">
                    <span class="dropzone-icon" aria-hidden="true">
                        <Icon kind="upload" />
                    </span>
                    <p class="dropzone-title">{move || tr("files.drop_hint")}</p>
                    <p class="hint dropzone-subtitle">{move || tr("files.upload_hint")}</p>
                    <span class="btn btn-primary dropzone-cta">
                        <Icon kind="upload" />
                        <span>{move || tr("files.choose_files")}</span>
                    </span>
                </div>
                <svg class="dropzone-art" viewBox="0 0 180 120" aria-hidden="true">
                    <path d="M142 54h-6a28 28 0 0 0-53-10A22 22 0 0 0 60 66v16h82a14 14 0 0 0 0-28z" fill="#fff8e1" stroke="#f5c954" stroke-width="2" />
                    <rect x="28" y="38" width="38" height="48" rx="6" transform="rotate(-10 28 38)" fill="#ffffff" stroke="#e5e8ee" stroke-width="2" />
                    <rect x="44" y="64" width="44" height="36" rx="6" fill="#ffffff" stroke="#e5e8ee" stroke-width="2" />
                    <path d="M50 90l10-10 8 8 6-6 9 8H50z" fill="#ffb900" />
                    <rect x="82" y="54" width="52" height="40" rx="8" fill="#ffffff" stroke="#e5e8ee" stroke-width="2" />
                    <path d="M104 67v14l12-7-12-7z" fill="#202631" />
                </svg>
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
/// shows the overall state (uploading vs finished, with the active
/// count and percent) and a collapse/expand toggle, and each row
/// shows one upload's real progress. Finished rows can be dismissed
/// (dismissing never deletes the uploaded file) and auto-clear a few
/// seconds after finishing — so the panel hides itself once nothing
/// is pending — unless the row is still preparing an image thumbnail
/// (review-fix round item 1).
#[component]
pub fn UploadsPanel() -> impl IntoView {
    let store = use_uploads();
    // The resume file input: one hidden input serves every row's
    // resume-after-refresh. Defined before the callbacks so the
    // Resume handler can click it (opening the picker is part of the
    // user gesture). Playwright drives it directly with
    // `setInputFiles` / the file-chooser event.
    let resume_input_ref: NodeRef<leptos::html::Input> = NodeRef::new();
    // `Callback` (Copy): the `For` children closure must stay `Fn`,
    // so the handlers below are `Copy` handles, not plain closures.
    let dismiss: Callback<u64> = Callback::new(move |id: u64| {
        if let Some(entry) = store
            .entries
            .get_untracked()
            .into_iter()
            .find(|entry| entry.id == id)
            && let Some(upload_id) = entry.upload_id
        {
            forget_persisted(&upload_id);
        }
        store
            .entries
            .update(|list| list.retain(|entry| entry.id != id));
    });
    // Pause a live tus upload (the driver halts after the current
    // chunk; the session and offset are kept for resume).
    let pause: Callback<u64> = Callback::new(move |id: u64| {
        if let Some(entry) = store
            .entries
            .get_untracked()
            .into_iter()
            .find(|entry| entry.id == id)
            && let Some(driver) = entry.driver
        {
            driver.control.paused.set(true);
        }
    });
    // Resume a paused upload (clears the flag; the waiting driver
    // continues from the same server offset) or an interrupted/failed
    // one (re-select the file first when this session holds no file
    // handle, e.g. after a refresh).
    let resume: Callback<u64> = Callback::new(move |id: u64| {
        let Some(entry) = store
            .entries
            .get_untracked()
            .into_iter()
            .find(|entry| entry.id == id)
        else {
            return;
        };
        if entry.state == UploadState::Paused
            && let Some(driver) = entry.driver
        {
            driver.control.paused.set(false);
            return;
        }
        if let Some(file) = entry.file.clone() {
            let parent_id = entry.parent_id.clone();
            let relative_path = entry.relative_path.clone();
            if entry.state == UploadState::Expired {
                start_transport(store, id, file, parent_id, relative_path, None, false);
            } else if let (Some(upload_id), Some(upload_url)) = (entry.upload_id, entry.upload_url)
            {
                start_transport(
                    store,
                    id,
                    file,
                    parent_id,
                    relative_path,
                    Some((upload_id, upload_url)),
                    false,
                );
            } else {
                start_transport(store, id, file, parent_id, relative_path, None, false);
            }
            return;
        }
        // No file handle (recovered after a refresh): ask the user to
        // re-select the same file; the hidden input serves it to
        // `resume_with_file`. Clicking the input opens the picker as
        // part of this gesture.
        store.resume_target.set(Some(id));
        if let Some(input) = resume_input_ref.get() {
            input.click();
        }
    });
    // Cancel a live tus upload (the driver terminates the server
    // session) or an idle one (terminate the session directly).
    // Terminal rows offer no cancel button; guard anyway so a stale
    // event can never cancel a finished upload.
    let cancel: Callback<u64> = Callback::new(move |id: u64| {
        let Some(entry) = store
            .entries
            .get_untracked()
            .into_iter()
            .find(|entry| entry.id == id)
        else {
            return;
        };
        if !entry.state.can_cancel() {
            return;
        }
        if let Some(driver) = entry.driver
            && (entry.state == UploadState::Uploading
                || entry.state == UploadState::Preparing
                || entry.state == UploadState::Paused
                || entry.state == UploadState::Finalizing
                || entry.state == UploadState::Queued)
        {
            driver.control.cancelled.set(true);
            // A paused driver is parked in its poll loop, which
            // checks the flag; an uploading driver checks it after
            // the current chunk. Either way the task reports the
            // cancel and drops the persisted record.
            return;
        }
        cancel_idle_entry(store, id);
    });
    let toggle = move |_| store.collapsed.update(|collapsed| *collapsed = !*collapsed);

    // FL-57: remaining space, from the usage endpoint (real used vs
    // the real effective cap). Fetched when the panel mounts and
    // whenever the storage refresh ticks (an upload completed), so
    // the user sees the cap before hitting it.
    let usage: RwSignal<Option<StorageUsage>> = RwSignal::new(None);
    let storage_refresh = use_storage_refresh();
    Effect::new(move |_| {
        if let Some(refresh) = storage_refresh {
            refresh.0.get();
        }
        spawn_local(async move {
            if let Ok(usage_value) = get_storage_usage().await {
                usage.set(Some(usage_value));
            }
        });
    });

    // The resume file input's change handler (the input itself is
    // rendered below, next to the list).
    let on_resume_pick = move |ev: leptos::ev::Event| {
        let input = leptos::prelude::event_target::<HtmlInputElement>(&ev);
        let target = store.resume_target.get_untracked();
        store.resume_target.set(None);
        if let (Some(id), Some(list)) = (target, input.files())
            && let Some(file) = list.get(0)
        {
            resume_with_file(store, id, file);
        }
        input.set_value("");
    };

    view! {
        <Show when=move || !store.entries.get().is_empty() fallback=|| view! { <></> }>
            <aside class="uploads-panel" aria-label=move || tr("upload.panel_title") data-testid="uploads-panel">
                <div class="uploads-panel-header">
                    <span class="uploads-panel-icon" aria-hidden="true">
                        <Icon kind="upload" />
                    </span>
                    <span class="uploads-panel-title">
                        {move || tr("upload.panel_title")}
                        " — "
                        {move || {
                            let entries = store.entries.get();
                            let active_entries: Vec<&UploadEntry> = entries
                                .iter()
                                .filter(|entry| entry.state.is_active())
                                .collect();
                            let has_failure = entries.iter().any(|entry| {
                                entry.error_message.is_some()
                                    || entry.state == UploadState::Failed
                                    || entry.state == UploadState::Expired
                            });
                            if !active_entries.is_empty() {
                                let total_bytes: u64 =
                                    active_entries.iter().map(|e| e.size_bytes).sum();
                                let uploaded_bytes: u64 =
                                    active_entries.iter().map(|e| e.uploaded_bytes).sum();
                                if total_bytes > 0 {
                                    let pct = ((uploaded_bytes as f64 / total_bytes as f64)
                                        * PERCENT_SCALE)
                                        .min(100.0) as u64;
                                    tr_params(
                                        "upload.uploading_count",
                                        &[
                                            ("count", &active_entries.len().to_string()),
                                            ("pct", &pct.to_string()),
                                        ],
                                    )
                                } else {
                                    tr("upload.uploading")
                                }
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
                <Show when=move || usage.get().map(|u| u.total_bytes > 0).unwrap_or(false) fallback=|| view! { <></> }>
                    <p class="uploads-remaining hint">
                        {move || {
                            let Some(u) = usage.get() else {
                                return String::new();
                            };
                            let remaining = u.total_bytes.saturating_sub(u.used_bytes);
                            tr_params(
                                "upload.remaining_space",
                                &[("remaining", &format_size(remaining)), ("total", &format_size(u.total_bytes))],
                            )
                        }}
                    </p>
                </Show>
                <Show when=move || !store.collapsed.get() fallback=|| view! { <></> }>
                    <ul class="upload-list" aria-live="polite">
                        <For
                            each=move || store.entries.get()
                            key=|entry| entry.id
                            let:entry
                        >
                            <UploadRow
                                id=entry.id
                                on_dismiss=dismiss
                                on_pause=pause
                                on_resume=resume
                                on_cancel=cancel
                            />
                        </For>
                    </ul>
                    <input
                        node_ref=resume_input_ref
                        type="file"
                        class="visually-hidden"
                        data-testid="resume-file-input"
                        aria-label=move || tr("upload.resume")
                        on:change=on_resume_pick
                    />
                </Show>
            </aside>
        </Show>
    }
}

/// One upload's progress row.
///
/// The row reads its entry from the store signal on every render
/// pass instead of snapshotting the `<For>` item: a keyed `<For>`
/// only re-runs its children closure for newly added keys (tachys
/// `keyed::apply_diff` keeps the built view for unchanged keys), so
/// a snapshot would freeze the row at "Preparing… 0 B" forever and
/// pause / cancel / progress would never appear, even though the
/// driver and the mirror loop keep the store current. Reading the
/// store here is what makes the row live.
#[component]
fn UploadRow(
    id: u64,
    #[prop(into)] on_dismiss: Callback<u64>,
    #[prop(into)] on_pause: Callback<u64>,
    #[prop(into)] on_resume: Callback<u64>,
    #[prop(into)] on_cancel: Callback<u64>,
) -> impl IntoView {
    let store = use_uploads();
    let entry = move || store.entries.get().into_iter().find(|entry| entry.id == id);
    let percent = move || {
        entry()
            .and_then(|entry| entry.progress)
            .map(|progress| (progress * PERCENT_SCALE) as u64)
    };
    let name = move || entry().map(|entry| entry.name).unwrap_or_default();
    let status_text = move || {
        entry()
            .map(|entry| tr(entry.state.locale_key()))
            .unwrap_or_default()
    };
    let transferred = move || {
        entry()
            .map(|entry| {
                if entry.size_bytes > 0 {
                    tr_params(
                        "upload.transferred",
                        &[
                            ("transferred", &format_size(entry.uploaded_bytes)),
                            ("total", &format_size(entry.size_bytes)),
                        ],
                    )
                } else {
                    String::new()
                }
            })
            .unwrap_or_default()
    };
    let has_transferred = move || entry().map(|entry| entry.size_bytes > 0).unwrap_or(false);
    let error_text = move || {
        entry()
            .and_then(|entry| entry.error_message)
            .unwrap_or_default()
    };
    let has_error = move || {
        entry()
            .map(|entry| entry.error_message.is_some())
            .unwrap_or(false)
    };
    let can_pause = move || {
        entry()
            .map(|entry| entry.driver.is_some() && entry.state.can_pause())
            .unwrap_or(false)
    };
    let can_resume = move || {
        entry()
            .map(|entry| entry.state.can_resume())
            .unwrap_or(false)
    };
    let can_cancel = move || {
        entry()
            .map(|entry| entry.state.can_cancel())
            .unwrap_or(false)
    };
    let show_hint = move || {
        entry()
            .map(|entry| entry.state == UploadState::Interrupted)
            .unwrap_or(false)
    };
    // Review-fix round item 1: while a completed image upload's
    // thumbnail is still pending, the row shows an animated
    // dashed-green "preparing image" line instead of vanishing, and
    // the row must not auto-clear until the thumbnail is ready.
    let preparing_image: RwSignal<bool> = RwSignal::new(false);
    // One poll per promoted file id (the Effect re-runs when the
    // store changes; without this guard it would spawn a poll loop
    // on every render pass).
    let preparing_poll_started: RwSignal<Option<String>> = RwSignal::new(None);
    // One delayed dismiss per terminal row (guard against stacking
    // when the Effect re-runs).
    let dismiss_scheduled: RwSignal<bool> = RwSignal::new(false);
    Effect::new(move |_| {
        let Some(current) = entry() else {
            return;
        };
        let is_terminal_row = matches!(
            current.state,
            UploadState::Completed | UploadState::Canceled
        );
        if !is_terminal_row {
            // Leaving a terminal state (e.g. a retry) resets the
            // guard so a later completion schedules a dismiss again.
            dismiss_scheduled.set(false);
            return;
        }
        // Auto-clear: schedule one delayed dismiss once the row is
        // terminal and no thumbnail is being prepared. The fire-time
        // re-check keeps a row that was retried or is still
        // preparing its thumbnail.
        if !preparing_image.get() && !dismiss_scheduled.get() {
            dismiss_scheduled.set(true);
            spawn_local(async move {
                sleep_ms(UPLOAD_COMPLETED_AUTO_CLEAR_MS).await;
                let still_terminal = store
                    .entries
                    .get_untracked()
                    .into_iter()
                    .find(|entry| entry.id == id)
                    .map(|entry| {
                        matches!(entry.state, UploadState::Completed | UploadState::Canceled)
                    })
                    .unwrap_or(false);
                if still_terminal && !preparing_image.get_untracked() {
                    on_dismiss.run(id);
                } else {
                    dismiss_scheduled.set(false);
                }
            });
        }
        // Thumbnail poll: only for a completed upload with a known
        // promoted file id. One `get_file` fetch decides the first
        // frame: non-images and already-ready thumbnails stop the
        // loop at once; a pending image thumbnail keeps the line
        // visible until it is ready/failed, or the attempt cap.
        if current.state != UploadState::Completed {
            return;
        }
        let Some(file_id) = current.file_id.clone() else {
            return;
        };
        if preparing_poll_started.get() == Some(file_id.clone()) {
            return;
        }
        preparing_poll_started.set(Some(file_id.clone()));
        spawn_local(async move {
            for _ in 0..THUMBNAIL_POLL_MAX_ATTEMPTS {
                match get_file(&file_id).await {
                    Ok(item) if item.is_image() && item.thumbnail_pending() => {
                        preparing_image.set(true);
                        sleep_ms(THUMBNAIL_POLL_INTERVAL_MS).await;
                    }
                    _ => break,
                }
            }
            preparing_image.set(false);
        });
    });
    let pause = move |_| on_pause.run(id);
    let resume = move |_| on_resume.run(id);
    let cancel = move |_| on_cancel.run(id);
    // FL-53: swipe-to-cancel (like mobile). A horizontal swipe on a
    // row beyond `UPLOAD_SWIPE_CANCEL_THRESHOLD_PX` cancels it when
    // cancellable, or dismisses it when finished/dismissable. Any
    // horizontal direction counts. There is no per-row × button any
    // more: that also removes the mouse/keyboard dismiss affordance
    // for finished rows (the panel collapse remains); the Cancel /
    // Retry buttons are still keyboard-reachable while the row is
    // active, and finished rows are cleared by swiping.
    let touch_start_x: RwSignal<Option<f64>> = RwSignal::new(None);
    let on_touch_start = move |ev: leptos::ev::TouchEvent| {
        if let Some(touch) = ev.touches().get(0) {
            touch_start_x.set(Some(touch.client_x() as f64));
        }
    };
    let on_touch_end = move |ev: leptos::ev::TouchEvent| {
        let Some(start_x) = touch_start_x.get() else {
            return;
        };
        touch_start_x.set(None);
        let Some(touch) = ev.changed_touches().get(0) else {
            return;
        };
        if (touch.client_x() as f64 - start_x).abs() < UPLOAD_SWIPE_CANCEL_THRESHOLD_PX as f64 {
            return;
        }
        let Some(entry) = store
            .entries
            .get_untracked()
            .into_iter()
            .find(|entry| entry.id == id)
        else {
            return;
        };
        if entry.state.can_cancel() {
            on_cancel.run(id);
        } else if entry.state.can_dismiss() {
            on_dismiss.run(id);
        }
    };
    view! {
        <li
            class="upload-row"
            data-testid="upload-row"
            title=move || tr("upload.swipe_hint")
            on:touchstart=on_touch_start
            on:touchend=on_touch_end
            data-state=move || {
                entry()
                    .map(|entry| format!("{:?}", entry.state))
                    .unwrap_or_default()
            }
        >
            <span class="upload-name">{name}</span>
            <progress
                value=move || percent().map(|value| value.to_string())
                max="100"
                aria-label=move || {
                    let name = entry().map(|entry| entry.name).unwrap_or_default();
                    tr_params("upload.progress", &[("name", &name)])
                }
            >
                {move || percent().map(|value| format!("{value}%")).unwrap_or_default()}
            </progress>
            <span class="upload-status">
                {status_text} " " {move || percent().map(|value| format!("{value}%")).unwrap_or_default()}
            </span>
            <Show when=move || preparing_image.get() fallback=|| view! { <></> }>
                <span class="upload-preparing" data-testid="upload-preparing-image">
                    {move || tr("upload.preparing_image")}
                </span>
            </Show>
            <Show when=has_transferred fallback=|| view! { <></> }>
                <span class="upload-transferred">{transferred}</span>
            </Show>
            <Show when=show_hint fallback=|| view! { <></> }>
                <span class="upload-hint">{move || tr("upload.resume_hint")}</span>
            </Show>
            <Show when=has_error fallback=|| view! { <></> }>
                <span class="error" role="alert">{error_text}</span>
            </Show>
            <span class="upload-actions">
                <Show when=can_pause fallback=|| view! { <></> }>
                    <button type="button" class="btn" data-testid="upload-pause" on:click=pause>
                        {move || tr("upload.pause")}
                    </button>
                </Show>
                <Show when=can_resume fallback=|| view! { <></> }>
                    <button type="button" class="btn" data-testid="upload-resume" on:click=resume>
                        {move || {
                            // Failed rows retry (from the server offset
                            // when the session is still alive); expired
                            // rows restart from zero; anything else
                            // resumes.
                            let key = match entry().map(|entry| entry.state) {
                                Some(UploadState::Expired) => "upload.restart",
                                Some(UploadState::Failed) => "upload.retry",
                                _ => "upload.resume",
                            };
                            tr(key)
                        }}
                    </button>
                </Show>
                <Show when=can_cancel fallback=|| view! { <></> }>
                    <button type="button" class="btn" data-testid="upload-cancel" on:click=cancel>
                        {move || tr("upload.cancel")}
                    </button>
                </Show>
            </span>
        </li>
    }
}
