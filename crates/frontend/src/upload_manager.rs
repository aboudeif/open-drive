//! Upload Manager state machine and refresh-recovery records
//! (Phase 2, item 2.1; doc 09 §12).
//!
//! This module is deliberately free of `web-sys` and Leptos: the state
//! transitions, the persisted-session record format, the server-state
//! reconciliation decision and the re-selected-file identity check are
//! pure functions, unit-tested on the host (`cargo test`). The Leptos
//! glue in [`crate::components::upload_zone`] owns the signals and the
//! transport; it asks this module what a state means and what to do
//! with a reconciled session, and never re-implements those rules.
//!
//! Refresh recovery, honestly stated: a browser cannot restore a
//! `<input type=file>` handle after a full reload, so an interrupted
//! upload cannot resume its bytes without the user. What IS persisted
//! is the tus session (upload id/URL, file identity, target folder,
//! bytes already on the server). After a refresh the panel lists the
//! interrupted upload and offers Resume; resuming asks the user to
//! re-select the same file (matched by name + size + last-modified),
//! reconciles with the server FIRST (`HEAD`/`GET` status), and only
//! then sends bytes from the server's offset — never from byte zero
//! while a valid session exists. When the server session is gone the
//! entry says so (`Expired`) instead of silently restarting.

use serde::{Deserialize, Serialize};

/// One upload's display state (doc 09 §12.1). The locale key for each
/// state lives here, so the panel and the state machine can never
/// disagree about what a state is called.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum UploadState {
    /// Waiting to start (created locally, transport not started).
    Queued,
    /// Creating the tus session on the server.
    Preparing,
    /// Sending chunks.
    Uploading,
    /// Halted by the user; the server session and offset are kept, so
    /// resume continues from the same offset.
    Paused,
    /// All bytes sent; waiting for the server to promote the file.
    Finalizing,
    /// The server confirmed the promoted file.
    Completed,
    /// Failed with an error (see the entry's error text). The server
    /// session may still exist, so resume can retry from its offset.
    Failed,
    /// Aborted by the user; the server session and staging file were
    /// deleted (tus termination).
    Canceled,
    /// The server session is gone (expired, cleaned up, or deleted):
    /// the upload cannot resume and must be restarted from zero,
    /// with the user told so explicitly.
    Expired,
    /// Interrupted by a page refresh/restart: the session was
    /// persisted, but this app session holds no file handle yet.
    /// Resume re-selects the same file and reconciles first.
    Interrupted,
}

impl UploadState {
    /// Locale key for the status line of this state.
    pub fn locale_key(self) -> &'static str {
        match self {
            UploadState::Queued => "upload.queued",
            UploadState::Preparing => "upload.preparing",
            UploadState::Uploading => "upload.uploading",
            UploadState::Paused => "upload.paused",
            UploadState::Finalizing => "upload.finalizing",
            UploadState::Completed => "upload.complete",
            UploadState::Failed => "upload.failed",
            UploadState::Canceled => "upload.canceled",
            UploadState::Expired => "upload.session_expired",
            UploadState::Interrupted => "upload.interrupted",
        }
    }

    /// Whether bytes are still expected to move (drives the panel's
    /// overall "uploading" summary).
    pub fn is_active(self) -> bool {
        matches!(
            self,
            UploadState::Queued
                | UploadState::Preparing
                | UploadState::Uploading
                | UploadState::Finalizing
        )
    }

    /// Whether the entry is in a terminal state (no further transport
    /// will run for it without a user action that starts a new one).
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            UploadState::Completed | UploadState::Canceled | UploadState::Expired
        )
    }

    /// Whether the user may pause this upload (tus only; multipart
    /// uploads never expose a pause control).
    pub fn can_pause(self) -> bool {
        matches!(self, UploadState::Uploading | UploadState::Preparing)
    }

    /// Whether the user may resume this upload from the server offset
    /// (in-session pause, or an interrupted/failed upload whose file
    /// handle — or re-selected file — is available).
    pub fn can_resume(self) -> bool {
        matches!(
            self,
            UploadState::Paused | UploadState::Interrupted | UploadState::Failed
        )
    }

    /// Whether the user may cancel this upload (aborts the transport
    /// and terminates the server session).
    pub fn can_cancel(self) -> bool {
        matches!(
            self,
            UploadState::Queued
                | UploadState::Preparing
                | UploadState::Uploading
                | UploadState::Paused
                | UploadState::Finalizing
                | UploadState::Interrupted
                | UploadState::Failed
        )
    }

    /// Whether the row may be dismissed from the panel (dismissing
    /// never deletes the uploaded file — it only removes the row).
    pub fn can_dismiss(self) -> bool {
        self.is_terminal() || self == UploadState::Failed
    }
}

/// A persisted in-progress upload (one JSON object per upload, stored
/// as an array under the `open-drive-uploads` localStorage key in
/// `constants.rs`). Only session identity and progress are stored —
/// never file bytes and never a file handle (browsers cannot restore
/// one after reload).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedUpload {
    /// Format version, so a future shape change can migrate or drop
    /// stale records instead of misreading them.
    pub version: u32,
    /// The tus upload id (last segment of the upload URL).
    pub upload_id: String,
    /// The full tus upload URL (same-origin path).
    pub upload_url: String,
    /// File name, as chosen by the user.
    pub name: String,
    /// Declared total size in bytes.
    pub size_bytes: u64,
    /// Bytes the server confirmed when the record was last written.
    pub uploaded_bytes: u64,
    /// Destination folder id (`None` = root).
    pub parent_id: Option<String>,
    /// `webkitRelativePath` of a folder upload (FL-35), so a fresh
    /// upload after an expired session still recreates the folder
    /// tree. `#[serde(default)]` keeps v1 records (which predate the
    /// field) parseable — they resume with no relative path.
    #[serde(default)]
    pub relative_path: Option<String>,
    /// `File.last_modified` at enqueue time, when known. The
    /// re-select identity check requires it to match when both sides
    /// carry a value, so a same-named different file cannot silently
    /// resume another upload's session.
    pub last_modified_ms: Option<i64>,
    /// Epoch milliseconds when the record was last written.
    pub updated_at_ms: i64,
}

/// Current format version for [`PersistedUpload`] records.
pub const PERSISTED_UPLOAD_VERSION: u32 = 1;

/// Serialise a whole record list for one localStorage write.
pub fn serialize_records(records: &[PersistedUpload]) -> String {
    serde_json::to_string(records).unwrap_or_else(|_| "[]".to_string())
}

/// Parse a whole stored record list. A corrupt store yields no records
/// (the panel starts empty) rather than failing the page load; a
/// single bad entry is skipped, the rest are kept.
pub fn parse_records(raw: &str) -> Vec<PersistedUpload> {
    let parsed: Vec<serde_json::Value> = match serde_json::from_str(raw) {
        Ok(parsed) => parsed,
        Err(_) => return Vec::new(),
    };
    parsed
        .iter()
        .filter_map(|value| {
            serde_json::from_value::<PersistedUpload>(value.clone())
                .ok()
                .filter(|record| {
                    record.version == PERSISTED_UPLOAD_VERSION && !record.upload_id.is_empty()
                })
        })
        .collect()
}

/// What server reconciliation found for one persisted upload, decided
/// BEFORE any byte is sent (doc 09 §12.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReconcileOutcome {
    /// The session is alive: resume from `server_offset` (which may
    /// already equal the file size — then finalization is awaited,
    /// not re-uploaded).
    Resumable {
        /// Bytes the server already holds.
        server_offset: u64,
    },
    /// The upload already completed (e.g. the final PATCH landed and
    /// the page died before the client saw it): no bytes are sent;
    /// the entry becomes `Completed` with this file id.
    AlreadyCompleted {
        /// The promoted file's id.
        file_id: String,
    },
    /// The session is gone (404/410, or a `failed`/`expired` status):
    /// the upload cannot resume; the entry becomes `Expired` and the
    /// user is told to restart from zero.
    Expired,
    /// The server could not be reached or answered unexpectedly: keep
    /// the entry `Interrupted` and let the resume attempt reconcile
    /// again — never assume the session is gone, and never restart
    /// from zero on a guess.
    Unknown,
}

/// Decide a persisted upload's fate from the server's answer.
///
/// `status` is the `GET /api/v1/uploads/{id}` outcome: `Ok` carries
/// `(session_status, server_offset, file_id)`; `Err` carries the
/// error code (`"not_found"`, `"tus.upload_expired"`,
/// `"unauthorized"`, `"network_error"`, …).
pub fn decide_reconcile(
    outcome: Result<(String, u64, Option<String>), String>,
) -> ReconcileOutcome {
    match outcome {
        Ok((status, server_offset, file_id)) => {
            if status == "completed" {
                match file_id {
                    Some(file_id) => ReconcileOutcome::AlreadyCompleted { file_id },
                    // A completed session without a file id is not
                    // usable: treat it as expired rather than
                    // inventing a file.
                    None => ReconcileOutcome::Expired,
                }
            } else if status == "created" || status == "uploading" || status == "processing" {
                ReconcileOutcome::Resumable { server_offset }
            } else {
                // `failed`, `expired`, or any unknown status: the
                // session cannot be resumed.
                ReconcileOutcome::Expired
            }
        }
        Err(code) => {
            if code == "not_found" || code == "tus.upload_expired" {
                ReconcileOutcome::Expired
            } else {
                ReconcileOutcome::Unknown
            }
        }
    }
}

/// Whether a re-selected file is the same file a persisted upload was
/// started with. Name and size must match; when both sides carry a
/// last-modified timestamp it must match too. A mismatch is never
/// silently accepted: the caller shows `upload.file_mismatch`.
pub fn file_matches_record(
    file_name: &str,
    file_size: u64,
    file_last_modified_ms: Option<i64>,
    record: &PersistedUpload,
) -> bool {
    if file_name != record.name || file_size != record.size_bytes {
        return false;
    }
    match (file_last_modified_ms, record.last_modified_ms) {
        (Some(actual), Some(expected)) => actual == expected,
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_locale_keys_cover_every_state() {
        for state in [
            UploadState::Queued,
            UploadState::Preparing,
            UploadState::Uploading,
            UploadState::Paused,
            UploadState::Finalizing,
            UploadState::Completed,
            UploadState::Failed,
            UploadState::Canceled,
            UploadState::Expired,
            UploadState::Interrupted,
        ] {
            assert!(
                state.locale_key().starts_with("upload."),
                "{state:?} must map to an upload.* locale key"
            );
        }
        assert_eq!(UploadState::Paused.locale_key(), "upload.paused");
        assert_eq!(UploadState::Expired.locale_key(), "upload.session_expired");
        assert_eq!(UploadState::Interrupted.locale_key(), "upload.interrupted");
    }

    #[test]
    fn state_capabilities_match_the_spec_actions() {
        // Pause only while bytes can still move; resume only from a
        // halted state; cancel everywhere except terminal states;
        // dismiss only for finished/failed rows.
        assert!(UploadState::Uploading.can_pause());
        assert!(UploadState::Preparing.can_pause());
        assert!(!UploadState::Paused.can_pause());
        assert!(!UploadState::Completed.can_pause());
        assert!(UploadState::Paused.can_resume());
        assert!(UploadState::Interrupted.can_resume());
        assert!(UploadState::Failed.can_resume());
        assert!(!UploadState::Uploading.can_resume());
        assert!(!UploadState::Completed.can_resume());
        assert!(UploadState::Uploading.can_cancel());
        assert!(UploadState::Paused.can_cancel());
        assert!(UploadState::Interrupted.can_cancel());
        assert!(!UploadState::Completed.can_cancel());
        assert!(!UploadState::Canceled.can_cancel());
        assert!(!UploadState::Expired.can_cancel());
        assert!(UploadState::Completed.can_dismiss());
        assert!(UploadState::Failed.can_dismiss());
        assert!(!UploadState::Uploading.can_dismiss());
        assert!(UploadState::Uploading.is_active());
        assert!(UploadState::Finalizing.is_active());
        assert!(!UploadState::Paused.is_active());
        assert!(UploadState::Completed.is_terminal());
        assert!(UploadState::Expired.is_terminal());
        assert!(!UploadState::Failed.is_terminal());
    }

    fn sample_record() -> PersistedUpload {
        PersistedUpload {
            version: PERSISTED_UPLOAD_VERSION,
            upload_id: "01J".to_string(),
            upload_url: "/api/v1/uploads/01J".to_string(),
            name: "big.bin".to_string(),
            size_bytes: 105 * 1024 * 1024,
            uploaded_bytes: 8 * 1024 * 1024,
            parent_id: None,
            relative_path: Some("Picked/sub/big.bin".to_string()),
            last_modified_ms: Some(1_765_200_000_000),
            updated_at_ms: 1_765_200_000_000,
        }
    }

    #[test]
    fn persisted_records_round_trip_and_reject_stale_or_bad_data() {
        let record = sample_record();
        let kept = parse_records(&serialize_records(std::slice::from_ref(&record)));
        assert_eq!(kept, vec![record.clone()]);
        // Wrong version is dropped.
        let mut stale = record.clone();
        stale.version = 99;
        assert!(parse_records(&serialize_records(std::slice::from_ref(&stale))).is_empty());
        // Empty upload id is dropped.
        let mut empty = record.clone();
        empty.upload_id.clear();
        assert!(parse_records(&serialize_records(std::slice::from_ref(&empty))).is_empty());
        // A corrupt store yields no records; one bad entry does not
        // poison the rest.
        assert!(parse_records("not json").is_empty());
        let mixed = format!(
            "[{}, {{\"version\": 99, \"upload_id\": \"x\"}}]",
            serde_json::to_string(&record).expect("record json")
        );
        assert_eq!(parse_records(&mixed), vec![record]);
    }

    #[test]
    fn reconcile_decides_from_server_state_before_sending_bytes() {
        // A live session resumes from the server's offset.
        assert_eq!(
            decide_reconcile(Ok(("uploading".to_string(), 4096, None))),
            ReconcileOutcome::Resumable {
                server_offset: 4096
            }
        );
        assert_eq!(
            decide_reconcile(Ok(("created".to_string(), 0, None))),
            ReconcileOutcome::Resumable { server_offset: 0 }
        );
        // A session that already completed never re-sends bytes.
        assert_eq!(
            decide_reconcile(Ok((
                "completed".to_string(),
                100,
                Some("file-1".to_string())
            ))),
            ReconcileOutcome::AlreadyCompleted {
                file_id: "file-1".to_string()
            }
        );
        // Completed without a file id is unusable, not inventable.
        assert_eq!(
            decide_reconcile(Ok(("completed".to_string(), 100, None))),
            ReconcileOutcome::Expired
        );
        // Gone sessions (404/410, failed/expired status) are expired.
        assert_eq!(
            decide_reconcile(Err("not_found".to_string())),
            ReconcileOutcome::Expired
        );
        assert_eq!(
            decide_reconcile(Err("tus.upload_expired".to_string())),
            ReconcileOutcome::Expired
        );
        assert_eq!(
            decide_reconcile(Ok(("failed".to_string(), 0, None))),
            ReconcileOutcome::Expired
        );
        assert_eq!(
            decide_reconcile(Ok(("expired".to_string(), 0, None))),
            ReconcileOutcome::Expired
        );
        // Unreachable server: unknown — never restart from zero on a
        // guess, and never declare the session gone.
        assert_eq!(
            decide_reconcile(Err("network_error".to_string())),
            ReconcileOutcome::Unknown
        );
        assert_eq!(
            decide_reconcile(Err("unauthorized".to_string())),
            ReconcileOutcome::Unknown
        );
    }

    #[test]
    fn re_selected_file_identity_requires_name_size_and_mtime() {
        let record = sample_record();
        assert!(file_matches_record(
            "big.bin",
            105 * 1024 * 1024,
            Some(1_765_200_000_000),
            &record
        ));
        // A different name or size never matches.
        assert!(!file_matches_record(
            "other.bin",
            105 * 1024 * 1024,
            Some(1_765_200_000_000),
            &record
        ));
        assert!(!file_matches_record(
            "big.bin",
            1024,
            Some(1_765_200_000_000),
            &record
        ));
        // A different last-modified never matches when both sides
        // carry one…
        assert!(!file_matches_record(
            "big.bin",
            105 * 1024 * 1024,
            Some(1_765_200_000_001),
            &record
        ));
        // …but a missing timestamp on either side falls back to
        // name + size (some browsers omit it).
        assert!(file_matches_record(
            "big.bin",
            105 * 1024 * 1024,
            None,
            &record
        ));
    }
}
