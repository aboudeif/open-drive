//! Activity: per-file timeline + comprehensive log, read side
//! (doc 02 FR-L1–L11; doc 03 §6 step 3.9).
//!
//! The *write* side is [`crate::audit`]: `audit::record` is the ONLY
//! writer of `activity_events` (FR-L2). This module is the read side
//! (timeline, log, export) plus the retention archiving job — and even
//! the archiver records its own `system.log_archived` event through
//! `audit::record`.
//!
//! Timeline rows are returned as structured `{key, params}` pairs
//! (FR-L1, the Nextcloud rich-subject pattern): `key` is the event type
//! (the frontend maps it to a localised template, NFR-I3) and `params`
//! carries the actor label, the name snapshot and the event's details.
//! Raw stored payloads are never returned as the row itself.
//!
//! The log NEVER contains secrets, passwords, tokens or file contents
//! (FR-L8) — only names/IDs and old/new metadata values. That is a
//! property of what writers put in `details`; this module returns what
//! is stored, so writers are audited in Phase 5.
//!
//! Retention (FR-L7): expired rows are archived to an export file FIRST
//! and only then deleted — never silently deleted. The delete is the one
//! sanctioned exception to the append-only trigger (FR-L4): the
//! archiver drops the `activity_events_no_delete` trigger, deletes the
//! archived rows, and recreates the trigger, all inside one transaction,
//! so the table is never left unprotected by a committed state.

use std::sync::{Arc, OnceLock};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Actor, RequestMeta, require_file_read_access};
use crate::audit::{ActivityEvent, ActorKind, Outcome, is_known_action, record as audit_record};
use crate::config::{
    ACTIVITY_ARCHIVE_MAX_ROWS_PER_RUN, ACTIVITY_EXPORT_MAX_ROWS, Config, MILLIS_PER_DAY,
    PAGE_OVERFETCH_ROWS,
};
use crate::db::{Db, now_epoch_ms};
use crate::error::{AppError, AppResult};
use crate::jobs::{Job, JobHandler, JobKind};
use crate::types::SortOrder;

/// Columns of the activity export (FR-L7). Data, not code (NFR-C5):
/// the CSV header and the JSON objects both use this order.
pub const EXPORT_COLUMNS: [&str; 14] = [
    "seq",
    "id",
    "occurred_at",
    "actor_kind",
    "actor_id",
    "action",
    "target_type",
    "target_id",
    "file_name",
    "outcome",
    "correlation_id",
    "details",
    "file_size_bytes",
    "file_category",
];

/// The activity read shape (FL-01 "final look"): every
/// `activity_events` column plus the resolved file size/category
/// from a LEFT JOIN on the file's current version (`files` has no
/// size column — size lives on `versions`). A deleted file yields
/// NULLs, which the view layer falls back to `details.size_bytes`
/// (upload events only). Kept as one fragment so every query
/// returns the same shape; the `ae` alias is required because
/// `file_id` also exists on `versions`.
const LOG_SELECT: &str = "ae.*, v.size_bytes AS file_size_bytes, f.category AS file_category \
    FROM activity_events ae \
    LEFT JOIN files f ON f.id = ae.file_id \
    LEFT JOIN versions v ON v.id = f.current_version_id";

/// SQL that recreates the append-only DELETE trigger (migration 0007).
/// The archiver drops and recreates exactly this trigger inside its
/// transaction; the text must stay identical to the migration.
pub const ACTIVITY_NO_DELETE_TRIGGER_SQL: &str = "CREATE TRIGGER activity_events_no_delete \
    BEFORE DELETE ON activity_events \
    BEGIN \
        SELECT RAISE(ABORT, 'activity_events is append-only'); \
    END";

/// One activity row as stored.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct LogRow {
    pub seq: i64,
    pub id: String,
    pub file_id: Option<String>,
    pub event_type: String,
    pub actor_id: Option<String>,
    pub actor_kind: String,
    pub actor_label: Option<String>,
    pub actor_ip: Option<String>,
    pub user_agent: Option<String>,
    pub occurred_at: i64,
    pub file_name_snapshot: Option<String>,
    pub file_path_snapshot: Option<String>,
    pub version_id: Option<String>,
    pub details: String,
    pub correlation_id: Option<String>,
    pub target_type: Option<String>,
    pub target_id: Option<String>,
    pub outcome: String,
    /// Current-version size of the event's file (FL-01), resolved by
    /// the read query's LEFT JOIN; `None` when the file is gone.
    /// `#[sqlx(default)]` so a query that does not select the column
    /// still maps (the archiver selects it; see [`LOG_SELECT`]).
    #[sqlx(default)]
    pub file_size_bytes: Option<i64>,
    /// Current category of the event's file (FL-01), same join.
    #[sqlx(default)]
    pub file_category: Option<String>,
}

impl LogRow {
    /// The stored `details` JSON, or `Null` when it is not valid JSON
    /// (a data defect — never a reason to fail the read).
    pub fn details_value(&self) -> Value {
        serde_json::from_str(&self.details).unwrap_or(Value::Null)
    }

    /// The file size for display (FL-01): the joined current-version
    /// size, else the size recorded in the event details (upload
    /// events carry `size_bytes` — the only events that record one),
    /// else `None`. A deleted file with no recorded size renders no
    /// subline: the value is never fabricated.
    pub fn display_file_size(&self) -> Option<i64> {
        self.file_size_bytes.or_else(|| {
            self.details_value()
                .get("size_bytes")
                .and_then(Value::as_i64)
        })
    }
}

/// One activity row as returned by the log endpoints (no secrets: the
/// stored columns contain none by construction, FR-L8).
#[derive(Debug, Clone, Serialize)]
pub struct LogRowView {
    pub seq: i64,
    pub id: String,
    pub occurred_at_ms: i64,
    pub actor_kind: String,
    pub actor_id: Option<String>,
    pub actor_label: Option<String>,
    pub action: String,
    pub target_type: Option<String>,
    pub target_id: Option<String>,
    pub file_id: Option<String>,
    pub file_name_snapshot: Option<String>,
    pub file_path_snapshot: Option<String>,
    pub outcome: String,
    pub details: Value,
    pub correlation_id: Option<String>,
    /// Current file size in bytes (FL-01), for the Activity row
    /// "size · category" subline; `None` renders no subline.
    pub file_size_bytes: Option<i64>,
    /// Current file category (FL-01), same resolution as the size.
    pub file_category: Option<String>,
}

impl From<LogRow> for LogRowView {
    fn from(row: LogRow) -> Self {
        let details = row.details_value();
        let file_size_bytes = row.display_file_size();
        Self {
            seq: row.seq,
            id: row.id,
            occurred_at_ms: row.occurred_at,
            actor_kind: row.actor_kind,
            actor_id: row.actor_id,
            actor_label: row.actor_label,
            action: row.event_type,
            target_type: row.target_type,
            target_id: row.target_id,
            file_id: row.file_id,
            file_name_snapshot: row.file_name_snapshot,
            file_path_snapshot: row.file_path_snapshot,
            outcome: row.outcome,
            details,
            correlation_id: row.correlation_id,
            file_size_bytes,
            file_category: row.file_category,
        }
    }
}

/// One per-file timeline row (FR-L1): a template `key` plus `params`,
/// never a raw stored payload.
#[derive(Debug, Clone, Serialize)]
pub struct TimelineRow {
    pub seq: i64,
    pub id: String,
    /// Template key: the event type (e.g. `file.uploaded`). The
    /// frontend maps it to a localised string (NFR-I3).
    pub key: String,
    /// Template parameters: the event's details plus `file_name` and
    /// `actor_label` from the snapshots.
    pub params: Value,
    pub actor_id: Option<String>,
    pub actor_kind: String,
    pub actor_label: Option<String>,
    pub occurred_at_ms: i64,
    /// UTC calendar day (`YYYY-MM-DD`) this row belongs to, for the
    /// day-grouped rendering (FR-L1).
    pub day: String,
    pub file_id: Option<String>,
    pub file_name_snapshot: Option<String>,
    pub target_type: Option<String>,
    pub target_id: Option<String>,
    pub outcome: String,
    /// Current file size in bytes (FL-01), for the Activity row
    /// "size · category" subline; `None` renders no subline.
    pub file_size_bytes: Option<i64>,
    /// Current file category (FL-01), same resolution as the size.
    pub file_category: Option<String>,
}

impl From<LogRow> for TimelineRow {
    fn from(row: LogRow) -> Self {
        let mut params = match row.details_value() {
            Value::Object(map) => Value::Object(map),
            _ => json!({}),
        };
        if let Some(object) = params.as_object_mut() {
            if let Some(name) = &row.file_name_snapshot {
                object.insert("file_name".to_string(), json!(name));
            }
            if let Some(label) = &row.actor_label {
                object.insert("actor_label".to_string(), json!(label));
            }
        }
        let day = day_string(row.occurred_at);
        let file_size_bytes = row.display_file_size();
        Self {
            seq: row.seq,
            id: row.id,
            key: row.event_type,
            params,
            actor_id: row.actor_id,
            actor_kind: row.actor_kind,
            actor_label: row.actor_label,
            occurred_at_ms: row.occurred_at,
            day,
            file_id: row.file_id,
            file_name_snapshot: row.file_name_snapshot,
            target_type: row.target_type,
            target_id: row.target_id,
            outcome: row.outcome,
            file_size_bytes,
            file_category: row.file_category,
        }
    }
}

/// A page of timeline rows, with the distinct days in the page (in
/// display order) for day grouping, and the cursor for the next page.
#[derive(Debug, Clone, Serialize)]
pub struct TimelinePage {
    pub rows: Vec<TimelineRow>,
    pub days: Vec<String>,
    pub next_page_token: Option<String>,
}

/// A page of log rows.
#[derive(Debug, Clone, Serialize)]
pub struct LogPage {
    pub rows: Vec<LogRowView>,
    pub next_page_token: Option<String>,
}

/// Filters for the comprehensive log (FR-L6): actor, action, resource,
/// date range, event category, target type. All optional; non-admin
/// callers are additionally scoped to their own rows in SQL (see
/// [`list_log`]).
#[derive(Debug, Clone, Default)]
pub struct LogFilters {
    pub actor_id: Option<String>,
    pub action: Option<String>,
    pub resource_id: Option<String>,
    pub from_ms: Option<i64>,
    pub to_ms: Option<i64>,
    /// Event category (a catalogue key, e.g. `files`); the filter is
    /// the category's event types, resolved through
    /// [`category_actions`]. An unknown category is a validation
    /// error; a category with no event types matches nothing.
    pub category: Option<String>,
    /// Target type (`file` / `folder` / `share` / …); matches the
    /// stored `target_type` column exactly.
    pub target_type: Option<String>,
}

/// Filters for the per-file timeline (FR-L1): event category, actor,
/// and sort direction.
#[derive(Debug, Clone, Default)]
pub struct TimelineFilters<'a> {
    pub category: Option<&'a str>,
    pub actor_id: Option<&'a str>,
    pub order: SortOrder,
}

/// Opaque pagination cursor for activity queries: `(occurred_at, seq)`
/// (FR-L1). Encoded as URL-safe base64 JSON, like [`crate::types::Cursor`]
/// but keyed on `seq` (the table's monotonic ordering key) instead of
/// the row id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivityCursor {
    pub occurred_at_ms: i64,
    pub seq: i64,
}

impl ActivityCursor {
    /// Encode a cursor for the wire.
    pub fn encode(&self) -> String {
        use base64::Engine;
        let raw = json!({ "t": self.occurred_at_ms, "seq": self.seq });
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw.to_string())
    }

    /// Decode a client-supplied cursor. A malformed token is a
    /// validation error; the caller restarts from the first page
    /// (the `reset` semantics of FR-E2).
    pub fn decode(token: &str) -> AppResult<Self> {
        use base64::Engine;
        let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(token)
            .map_err(|_| AppError::validation_failed("pagination.invalid_token"))?;
        let value: Value = serde_json::from_slice(&bytes)
            .map_err(|_| AppError::validation_failed("pagination.invalid_token"))?;
        let occurred_at_ms = value
            .get("t")
            .and_then(Value::as_i64)
            .ok_or_else(|| AppError::validation_failed("pagination.invalid_token"))?;
        let seq = value
            .get("seq")
            .and_then(Value::as_i64)
            .ok_or_else(|| AppError::validation_failed("pagination.invalid_token"))?;
        Ok(Self {
            occurred_at_ms,
            seq,
        })
    }
}

/// UTC calendar day (`YYYY-MM-DD`) for epoch milliseconds. Pure
/// function, unit tested below. The conversion is Howard Hinnant's
/// civil-from-days algorithm, shared in [`crate::calendar`].
pub fn day_string(occurred_at_ms: i64) -> String {
    let days = occurred_at_ms.div_euclid(MILLIS_PER_DAY);
    let (year, month, day) = crate::calendar::civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}")
}

/// Event categories from the catalogue data file (NFR-C5: the catalogue
/// is data, not code). The category of an event type is the catalogue
/// key it is listed under.
fn catalogue_categories() -> &'static serde_json::Map<String, Value> {
    static CATALOGUE: OnceLock<serde_json::Map<String, Value>> = OnceLock::new();
    CATALOGUE.get_or_init(|| {
        let raw = include_str!("../../data/event-catalogue.json");
        let parsed: Value = serde_json::from_str(raw).expect("event catalogue must be valid JSON");
        parsed
            .get("categories")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default()
    })
}

/// All event category names, for the timeline filter chips (FR-L1).
pub fn event_categories() -> Vec<String> {
    catalogue_categories().keys().cloned().collect()
}

/// The event categories with at least one visible event for the
/// caller (FL-36 "final look", `GET /api/v1/activity/categories`):
/// distinct event types visible under the same scoping as
/// [`list_log`] (non-admin: own `actor_id` rows only), mapped
/// through the catalogue to category names, sorted. Categories with
/// no visible event are absent, so the frontend only offers filters
/// that match something. An event type in no catalogue category
/// contributes no category.
pub async fn list_present_categories(db: &Db, actor: &Actor) -> AppResult<Vec<String>> {
    let mut query =
        sqlx::QueryBuilder::new("SELECT DISTINCT event_type FROM activity_events WHERE 1 = 1");
    if !actor.is_admin {
        query.push(" AND actor_id = ");
        query.push_bind(&actor.user_id);
    }
    let types: Vec<String> = query.build_query_scalar().fetch_all(db.pool()).await?;
    let mut present: Vec<String> = Vec::new();
    for (category, actions) in catalogue_categories() {
        let has_visible = actions.as_array().is_some_and(|array| {
            array.iter().any(|action| {
                action
                    .as_str()
                    .is_some_and(|action| types.iter().any(|seen| seen == action))
            })
        });
        if has_visible {
            present.push(category.clone());
        }
    }
    present.sort();
    Ok(present)
}

/// The event types in one catalogue category. Unknown categories are a
/// validation error.
pub fn category_actions(category: &str) -> AppResult<Vec<String>> {
    let categories = catalogue_categories();
    let Some(actions) = categories.get(category) else {
        return Err(AppError::validation_failed("activity.unknown_category"));
    };
    let actions = actions
        .as_array()
        .map(|array| {
            array
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    Ok(actions)
}

fn apply_cursor(
    query: &mut sqlx::QueryBuilder<sqlx::Sqlite>,
    cursor: &Option<ActivityCursor>,
    order: SortOrder,
) {
    if let Some(cursor) = cursor {
        let op = order.keyset_op();
        query.push(" AND (occurred_at ");
        query.push(op);
        query.push(" ");
        query.push_bind(cursor.occurred_at_ms);
        query.push(" OR (occurred_at = ");
        query.push_bind(cursor.occurred_at_ms);
        query.push(" AND seq ");
        query.push(op);
        query.push(" ");
        query.push_bind(cursor.seq);
        query.push("))");
    }
}

fn page_from_rows(rows: Vec<LogRow>, page_size: u32) -> (Vec<LogRow>, Option<ActivityCursor>) {
    let has_more = rows.len() > page_size as usize;
    let rows: Vec<LogRow> = rows.into_iter().take(page_size as usize).collect();
    let next = if has_more {
        rows.last().map(|last| ActivityCursor {
            occurred_at_ms: last.occurred_at,
            seq: last.seq,
        })
    } else {
        None
    };
    (rows, next)
}

/// Per-file timeline (FR-L1, FR-L5): a filtered view of the same table
/// (`file_id = ?`), cursor-paginated on `(occurred_at, seq)`,
/// filterable by event category and actor, in the requested `order`
/// (default: newest first).
pub async fn list_file_timeline(
    db: &Db,
    actor: &Actor,
    file_id: &str,
    filters: &TimelineFilters<'_>,
    page_size: u32,
    cursor: Option<ActivityCursor>,
) -> AppResult<TimelinePage> {
    require_file_read_access(db, actor, file_id).await?;
    let mut query = sqlx::QueryBuilder::new("SELECT ");
    query.push(LOG_SELECT);
    query.push(" WHERE ae.file_id = ");
    query.push_bind(file_id);
    if let Some(category) = filters.category {
        let actions = category_actions(category)?;
        if actions.is_empty() {
            return Ok(TimelinePage {
                rows: Vec::new(),
                days: Vec::new(),
                next_page_token: None,
            });
        }
        query.push(" AND event_type IN (");
        let mut separated = query.separated(", ");
        for action in &actions {
            separated.push_bind(action);
        }
        query.push(")");
    }
    if let Some(actor_id) = filters.actor_id {
        query.push(" AND actor_id = ");
        query.push_bind(actor_id);
    }
    apply_cursor(&mut query, &cursor, filters.order);
    query.push(" ORDER BY occurred_at ");
    query.push(filters.order.sql());
    query.push(", seq ");
    query.push(filters.order.sql());
    query.push(" LIMIT ");
    query.push_bind(i64::from(page_size) + PAGE_OVERFETCH_ROWS);
    let rows: Vec<LogRow> = query.build_query_as().fetch_all(db.pool()).await?;
    let (rows, next) = page_from_rows(rows, page_size);
    let timeline_rows: Vec<TimelineRow> = rows.into_iter().map(TimelineRow::from).collect();
    let mut days: Vec<String> = Vec::new();
    for row in &timeline_rows {
        if days.last().is_none_or(|last| last != &row.day) {
            days.push(row.day.clone());
        }
    }
    Ok(TimelinePage {
        rows: timeline_rows,
        days,
        next_page_token: next.map(|cursor| cursor.encode()),
    })
}

/// Comprehensive log (FR-L6): filters by actor / action / resource /
/// date range / category / target type, cursor-paginated, in the
/// requested `order` (default: newest first). Users see only their own
/// rows; admins see all — enforced in SQL, never in the UI (NFR-S3).
/// A non-admin caller's `actor_id` filter is ignored and replaced by
/// their own id. A category with no event types matches nothing (an
/// empty page, not an error); an unknown category is a validation
/// error.
pub async fn list_log(
    db: &Db,
    actor: &Actor,
    filters: &LogFilters,
    page_size: u32,
    order: SortOrder,
    cursor: Option<ActivityCursor>,
) -> AppResult<LogPage> {
    let mut query = sqlx::QueryBuilder::new("SELECT ");
    query.push(LOG_SELECT);
    query.push(" WHERE 1 = 1");
    if actor.is_admin {
        if let Some(actor_id) = &filters.actor_id {
            query.push(" AND (actor_id = ");
            query.push_bind(actor_id);
            query.push(" OR LOWER(COALESCE(actor_label, '')) LIKE '%' || LOWER(");
            query.push_bind(actor_id);
            query.push(") || '%')");
        }
    } else {
        query.push(" AND actor_id = ");
        query.push_bind(&actor.user_id);
        if let Some(actor_id) = &filters.actor_id {
            query.push(" AND (actor_id = ");
            query.push_bind(actor_id);
            query.push(" OR LOWER(COALESCE(actor_label, '')) LIKE '%' || LOWER(");
            query.push_bind(actor_id);
            query.push(") || '%')");
        }
    }
    if let Some(action) = &filters.action {
        if !is_known_action(action)? {
            return Err(AppError::validation_failed("audit.unknown_action"));
        }
        query.push(" AND event_type = ");
        query.push_bind(action);
    }
    if let Some(category) = &filters.category {
        let actions = category_actions(category)?;
        if actions.is_empty() {
            return Ok(LogPage {
                rows: Vec::new(),
                next_page_token: None,
            });
        }
        query.push(" AND event_type IN (");
        let mut separated = query.separated(", ");
        for action in &actions {
            separated.push_bind(action);
        }
        query.push(")");
    }
    if let Some(target_type) = &filters.target_type {
        query.push(" AND target_type = ");
        query.push_bind(target_type);
    }
    if let Some(resource_id) = &filters.resource_id {
        query.push(" AND (ae.target_id = ");
        query.push_bind(resource_id);
        query.push(" OR ae.file_id = ");
        query.push_bind(resource_id);
        query.push(")");
    }
    if let Some(from_ms) = filters.from_ms {
        query.push(" AND occurred_at >= ");
        query.push_bind(from_ms);
    }
    if let Some(to_ms) = filters.to_ms {
        query.push(" AND occurred_at <= ");
        query.push_bind(to_ms);
    }
    apply_cursor(&mut query, &cursor, order);
    query.push(" ORDER BY occurred_at ");
    query.push(order.sql());
    query.push(", seq ");
    query.push(order.sql());
    query.push(" LIMIT ");
    query.push_bind(i64::from(page_size) + PAGE_OVERFETCH_ROWS);
    let rows: Vec<LogRow> = query.build_query_as().fetch_all(db.pool()).await?;
    let (rows, next) = page_from_rows(rows, page_size);
    Ok(LogPage {
        rows: rows.into_iter().map(LogRowView::from).collect(),
        next_page_token: next.map(|cursor| cursor.encode()),
    })
}

/// One log event by id (Phase 1 item 1.7, `GET /api/v1/activity/{id}`).
/// Non-admin callers see only their own rows; any other id is
/// `NotFound` (no existence oracle).
pub async fn get_log_event(db: &Db, actor: &Actor, id: &str) -> AppResult<LogRowView> {
    let mut query = sqlx::QueryBuilder::new("SELECT ");
    query.push(LOG_SELECT);
    query.push(" WHERE ae.id = ");
    query.push_bind(id);
    if !actor.is_admin {
        query.push(" AND ae.actor_id = ");
        query.push_bind(&actor.user_id);
    }
    let row: Option<LogRow> = query.build_query_as().fetch_optional(db.pool()).await?;
    row.map(LogRowView::from).ok_or(AppError::NotFound)
}

/// Export format for the log (FR-L7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportFormat {
    Csv,
    Json,
}

impl ExportFormat {
    /// Parse the `format` query parameter.
    pub fn from_db_value(value: &str) -> AppResult<Self> {
        match value {
            "csv" => Ok(Self::Csv),
            "json" => Ok(Self::Json),
            _ => Err(AppError::validation_failed(
                "activity.unknown_export_format",
            )),
        }
    }

    /// The file extension for the download.
    pub fn extension(&self) -> &'static str {
        match self {
            Self::Csv => "csv",
            Self::Json => "json",
        }
    }

    /// The HTTP content type for the download.
    pub fn content_type(&self) -> &'static str {
        match self {
            Self::Csv => "text/csv",
            Self::Json => "application/json",
        }
    }
}

/// An exported log: bytes plus the download metadata.
#[derive(Debug, Clone)]
pub struct ExportedLog {
    pub bytes: Vec<u8>,
    pub content_type: &'static str,
    pub filename: String,
    pub row_count: usize,
}

/// Escape one CSV field (RFC 4180): quote when the value contains a
/// comma, a quote or a line break, doubling inner quotes. Pure function,
/// unit tested below.
pub fn csv_escape(value: &str) -> String {
    if value.contains(',') || value.contains('"') || value.contains('\n') || value.contains('\r') {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_string()
    }
}

/// Render rows as CSV text with the [`EXPORT_COLUMNS`] header.
pub fn rows_to_csv(rows: &[LogRowView]) -> String {
    let mut out = String::new();
    out.push_str(
        &EXPORT_COLUMNS
            .iter()
            .map(|column| csv_escape(column))
            .collect::<Vec<String>>()
            .join(","),
    );
    out.push('\n');
    for row in rows {
        let fields: [String; 14] = [
            row.seq.to_string(),
            row.id.clone(),
            row.occurred_at_ms.to_string(),
            row.actor_kind.clone(),
            row.actor_id.clone().unwrap_or_default(),
            row.action.clone(),
            row.target_type.clone().unwrap_or_default(),
            row.target_id.clone().unwrap_or_default(),
            row.file_name_snapshot.clone().unwrap_or_default(),
            row.outcome.clone(),
            row.correlation_id.clone().unwrap_or_default(),
            serde_json::to_string(&row.details).unwrap_or_default(),
            row.file_size_bytes
                .map(|size| size.to_string())
                .unwrap_or_default(),
            row.file_category.clone().unwrap_or_default(),
        ];
        out.push_str(
            &fields
                .iter()
                .map(|field| csv_escape(field))
                .collect::<Vec<String>>()
                .join(","),
        );
        out.push('\n');
    }
    out
}

async fn fetch_log_rows_for_export(db: &Db, filters: &LogFilters) -> AppResult<Vec<LogRowView>> {
    let mut query = sqlx::QueryBuilder::new("SELECT ");
    query.push(LOG_SELECT);
    query.push(" WHERE 1 = 1");
    if let Some(actor_id) = &filters.actor_id {
        query.push(" AND actor_id = ");
        query.push_bind(actor_id);
    }
    if let Some(action) = &filters.action {
        query.push(" AND event_type = ");
        query.push_bind(action);
    }
    if let Some(category) = &filters.category {
        let actions = category_actions(category)?;
        if actions.is_empty() {
            return Ok(Vec::new());
        }
        query.push(" AND event_type IN (");
        let mut separated = query.separated(", ");
        for action in &actions {
            separated.push_bind(action);
        }
        query.push(")");
    }
    if let Some(target_type) = &filters.target_type {
        query.push(" AND target_type = ");
        query.push_bind(target_type);
    }
    if let Some(resource_id) = &filters.resource_id {
        query.push(" AND (ae.target_id = ");
        query.push_bind(resource_id);
        query.push(" OR ae.file_id = ");
        query.push_bind(resource_id);
        query.push(")");
    }
    if let Some(from_ms) = filters.from_ms {
        query.push(" AND occurred_at >= ");
        query.push_bind(from_ms);
    }
    if let Some(to_ms) = filters.to_ms {
        query.push(" AND occurred_at <= ");
        query.push_bind(to_ms);
    }
    query.push(" ORDER BY occurred_at DESC, seq DESC LIMIT ");
    query.push_bind(i64::from(ACTIVITY_EXPORT_MAX_ROWS));
    let rows: Vec<LogRow> = query.build_query_as().fetch_all(db.pool()).await?;
    Ok(rows.into_iter().map(LogRowView::from).collect())
}

/// Export the log as CSV or JSON (FR-L7). Admin-only. The export itself
/// writes a `system.log_exported` audit event (in its own transaction,
/// after the export bytes are built, so the event is not included in its
/// own export). The export is capped at [`ACTIVITY_EXPORT_MAX_ROWS`]
/// rows; an admin needing more narrows the filters.
pub async fn export_log(
    db: &Db,
    actor: &Actor,
    filters: &LogFilters,
    format: ExportFormat,
    meta: &RequestMeta,
) -> AppResult<ExportedLog> {
    if !actor.is_admin {
        return Err(AppError::Forbidden);
    }
    let rows = fetch_log_rows_for_export(db, filters).await?;
    let row_count = rows.len();
    let bytes = match format {
        ExportFormat::Csv => rows_to_csv(&rows).into_bytes(),
        ExportFormat::Json => serde_json::to_vec(&rows)?,
    };
    let now_ms = now_epoch_ms();
    let filename = format!("activity-export-{now_ms}.{}", format.extension());
    let mut tx = db.pool().begin().await?;
    let event = ActivityEvent {
        actor_id: Some(actor.user_id.clone()),
        actor_kind: ActorKind::User,
        actor_label: None,
        actor_ip: meta.actor_ip.clone(),
        user_agent: meta.user_agent.clone(),
        action: "system.log_exported".to_string(),
        target_type: Some("activity_log".to_string()),
        target_id: None,
        file_id: None,
        outcome: Outcome::Success,
        file_name_snapshot: None,
        file_path_snapshot: None,
        version_id: None,
        details: json!({
            "format": format.extension(),
            "row_count": row_count,
        }),
        correlation_id: meta.correlation_id.clone(),
    };
    audit_record(&mut tx, &event).await?;
    tx.commit().await?;
    Ok(ExportedLog {
        bytes,
        content_type: format.content_type(),
        filename,
        row_count,
    })
}

/// Outcome of one retention-archiving run (FR-L7).
#[derive(Debug, Clone, Serialize)]
pub struct ArchiveReport {
    pub archived_count: usize,
    pub cutoff_ms: i64,
    pub archive_path: Option<String>,
    pub first_seq: Option<i64>,
    pub last_seq: Option<i64>,
}

/// Archive expired activity rows (FR-L7): export every row older than
/// the retention window to an archive file FIRST, then delete exactly
/// those rows — never a silent delete. The delete runs inside one
/// transaction that drops the append-only DELETE trigger, deletes the
/// archived rows, recreates the trigger, and records a
/// `system.log_archived` event, so the table is never left unprotected
/// by a committed state. `cutoff_ms` overrides the config-derived
/// cutoff (retention days from `now`) when supplied, e.g. by tests.
pub async fn archive_expired_activity(
    db: &Db,
    config: &Config,
    cutoff_ms: Option<i64>,
    meta: &RequestMeta,
) -> AppResult<ArchiveReport> {
    let now_ms = now_epoch_ms();
    let cutoff = cutoff_ms
        .unwrap_or_else(|| now_ms - (config.activity_retention_days as i64) * MILLIS_PER_DAY);
    // LOG_SELECT is a compile-time constant; no request data enters this
    // SQL string, so `AssertSqlSafe` records that audit (same pattern as db.rs).
    let sql = format!("SELECT {LOG_SELECT} WHERE ae.occurred_at < ? ORDER BY ae.seq ASC LIMIT ?");
    let rows: Vec<LogRow> = sqlx::query_as(sqlx::AssertSqlSafe(sql.as_str()))
        .bind(cutoff)
        .bind(i64::from(ACTIVITY_ARCHIVE_MAX_ROWS_PER_RUN))
        .fetch_all(db.pool())
        .await?;
    if rows.is_empty() {
        return Ok(ArchiveReport {
            archived_count: 0,
            cutoff_ms: cutoff,
            archive_path: None,
            first_seq: None,
            last_seq: None,
        });
    }
    let first_seq = rows.first().map(|row| row.seq);
    let last_seq = rows.last().map(|row| row.seq);
    // Archive file first: one JSON object per line, in seq order.
    let mut archive_text = String::new();
    for row in &rows {
        let view = LogRowView::from(row.clone());
        let line = serde_json::to_string(&view)?;
        archive_text.push_str(&line);
        archive_text.push('\n');
    }
    let archive_dir = config.activity_archive_dir.clone();
    tokio::fs::create_dir_all(&archive_dir).await?;
    let archive_path = archive_dir.join(format!("activity-archive-{cutoff}.jsonl"));
    tokio::fs::write(&archive_path, archive_text.as_bytes()).await?;
    let archived_count = rows.len();
    let last_seq_value = last_seq.unwrap_or(0);
    let mut tx = db.pool().begin().await?;
    // The one sanctioned delete: drop the trigger, delete exactly the
    // archived rows, recreate the trigger — one transaction (FR-L4/L7).
    sqlx::query("DROP TRIGGER IF EXISTS activity_events_no_delete")
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM activity_events WHERE occurred_at < ? AND seq <= ?")
        .bind(cutoff)
        .bind(last_seq_value)
        .execute(&mut *tx)
        .await?;
    sqlx::query(ACTIVITY_NO_DELETE_TRIGGER_SQL)
        .execute(&mut *tx)
        .await?;
    let event = ActivityEvent {
        actor_id: None,
        actor_kind: ActorKind::System,
        actor_label: None,
        actor_ip: meta.actor_ip.clone(),
        user_agent: meta.user_agent.clone(),
        action: "system.log_archived".to_string(),
        target_type: Some("activity_log".to_string()),
        target_id: None,
        file_id: None,
        outcome: Outcome::Success,
        file_name_snapshot: None,
        file_path_snapshot: None,
        version_id: None,
        details: json!({
            "archived_count": archived_count,
            "cutoff_ms": cutoff,
            "archive_path": archive_path.to_string_lossy(),
        }),
        correlation_id: meta.correlation_id.clone(),
    };
    audit_record(&mut tx, &event).await?;
    tx.commit().await?;
    Ok(ArchiveReport {
        archived_count,
        cutoff_ms: cutoff,
        archive_path: Some(archive_path.to_string_lossy().to_string()),
        first_seq,
        last_seq,
    })
}

/// Record a `file.previewed` event when the instance configuration says
/// so (FR-L10): on by default for shared files, off by default for a
/// user's own files, so previewing your own files does not bloat the
/// log. Callers pass `is_shared = true` when the preview came through a
/// share link. The actor is `None` for anonymous link visitors.
pub async fn record_preview_if_configured(
    db: &Db,
    config: &Config,
    actor_id: Option<&str>,
    file_id: &str,
    file_name: Option<&str>,
    is_shared: bool,
    meta: &RequestMeta,
) -> AppResult<()> {
    let should_log = if is_shared {
        config.log_preview_shared
    } else {
        config.log_preview_own
    };
    if !should_log {
        return Ok(());
    }
    let mut tx = db.pool().begin().await?;
    let event = ActivityEvent {
        actor_id: actor_id.map(str::to_string),
        actor_kind: if actor_id.is_some() {
            ActorKind::User
        } else {
            ActorKind::AnonymousLink
        },
        actor_label: None,
        actor_ip: meta.actor_ip.clone(),
        user_agent: meta.user_agent.clone(),
        action: "file.previewed".to_string(),
        target_type: Some("file".to_string()),
        target_id: Some(file_id.to_string()),
        file_id: Some(file_id.to_string()),
        outcome: Outcome::Success,
        file_name_snapshot: file_name.map(str::to_string),
        file_path_snapshot: None,
        version_id: None,
        details: json!({ "shared": is_shared }),
        correlation_id: meta.correlation_id.clone(),
    };
    audit_record(&mut tx, &event).await?;
    tx.commit().await?;
    Ok(())
}

/// Payload of an `archive_log` job: an optional explicit cutoff
/// (epoch ms). Absent means the config retention window applies.
#[derive(Debug, Clone, Deserialize)]
pub struct ArchiveLogPayload {
    pub cutoff_ms: Option<i64>,
}

/// The `archive_log` job handler (FR-L7): archives expired activity
/// rows to an export file, then deletes them. Registered with the job
/// worker by the coordinator (see the jobs snippet).
pub struct ArchiveLogHandler {
    db: Db,
    config: Arc<Config>,
}

impl ArchiveLogHandler {
    /// Build the handler from the shared database and config.
    pub fn new(db: Db, config: Arc<Config>) -> Self {
        Self { db, config }
    }
}

#[async_trait::async_trait]
impl JobHandler for ArchiveLogHandler {
    fn kind(&self) -> JobKind {
        JobKind::ArchiveLog
    }

    async fn handle(&self, job: &Job) -> AppResult<()> {
        let payload: ArchiveLogPayload = serde_json::from_value(job.payload.clone())
            .unwrap_or(ArchiveLogPayload { cutoff_ms: None });
        let meta = RequestMeta::new(None, None, Some(job.id.clone()));
        let report =
            archive_expired_activity(&self.db, &self.config, payload.cutoff_ms, &meta).await?;
        tracing::info!(
            archived = report.archived_count,
            cutoff_ms = report.cutoff_ms,
            "activity archive run complete"
        );
        Ok(())
    }
}

/// Enqueue an `archive_log` job (empty payload: the config retention
/// window applies). The job worker picks it up via [`ArchiveLogHandler`].
pub async fn enqueue_archive_log(queue: &crate::jobs::JobQueue) -> AppResult<String> {
    queue.enqueue(JobKind::ArchiveLog, json!({})).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activity_cursor_round_trips_and_rejects_garbage() {
        let cursor = ActivityCursor {
            occurred_at_ms: 1_700_000_000_000,
            seq: 42,
        };
        let token = cursor.encode();
        assert_eq!(ActivityCursor::decode(&token).expect("decode"), cursor);
        assert!(ActivityCursor::decode("!!!not-base64!!!").is_err());
        assert!(ActivityCursor::decode("aGVsbG8=").is_err());
    }

    #[test]
    fn day_string_matches_known_utc_dates() {
        // 2026-12-08 00:00:00 UTC (verified with `date -d`).
        assert_eq!(day_string(1_796_688_000_000), "2026-12-08");
        // 1970-01-01 00:00:00 UTC (the epoch itself).
        assert_eq!(day_string(0), "1970-01-01");
        // 2000-02-29 (a leap day) 12:00:00 UTC.
        assert_eq!(day_string(951_825_600_000), "2000-02-29");
        // One millisecond before 2026-12-08 UTC is still 2026-12-07.
        assert_eq!(day_string(1_796_687_999_999), "2026-12-07");
    }

    #[test]
    fn csv_escaping_quotes_only_when_needed() {
        assert_eq!(csv_escape("plain"), "plain");
        assert_eq!(csv_escape("has,comma"), "\"has,comma\"");
        assert_eq!(csv_escape("has\"quote"), "\"has\"\"quote\"");
        assert_eq!(csv_escape("has\nnewline"), "\"has\nnewline\"");
    }

    #[test]
    fn csv_rendering_uses_the_export_columns_as_header() {
        let view = LogRowView {
            seq: 1,
            id: "evt-1".to_string(),
            occurred_at_ms: 1_700_000_000_000,
            actor_kind: "user".to_string(),
            actor_id: Some("user-1".to_string()),
            actor_label: None,
            action: "file.uploaded".to_string(),
            target_type: Some("file".to_string()),
            target_id: Some("file-1".to_string()),
            file_id: Some("file-1".to_string()),
            file_name_snapshot: Some("photo, 1.jpg".to_string()),
            file_path_snapshot: None,
            outcome: "success".to_string(),
            details: json!({}),
            correlation_id: None,
            file_size_bytes: Some(2048),
            file_category: Some("image".to_string()),
        };
        let csv = rows_to_csv(std::slice::from_ref(&view));
        let mut lines = csv.lines();
        assert_eq!(
            lines.next().expect("header"),
            "seq,id,occurred_at,actor_kind,actor_id,action,target_type,target_id,file_name,outcome,correlation_id,details,file_size_bytes,file_category"
        );
        let row_line = lines.next().expect("row");
        assert!(row_line.contains("\"photo, 1.jpg\""));
        assert!(row_line.starts_with("1,evt-1,1700000000000,user,user-1,file.uploaded"));
        assert!(row_line.ends_with(",2048,image"));
    }

    fn log_row_fixture() -> LogRow {
        LogRow {
            seq: 1,
            id: "evt-1".to_string(),
            file_id: Some("file-1".to_string()),
            event_type: "file.uploaded".to_string(),
            actor_id: Some("user-1".to_string()),
            actor_kind: "user".to_string(),
            actor_label: None,
            actor_ip: None,
            user_agent: None,
            occurred_at: 1_700_000_000_000,
            file_name_snapshot: Some("photo.jpg".to_string()),
            file_path_snapshot: None,
            version_id: None,
            details: "{}".to_string(),
            correlation_id: None,
            target_type: Some("file".to_string()),
            target_id: Some("file-1".to_string()),
            outcome: "success".to_string(),
            file_size_bytes: None,
            file_category: None,
        }
    }

    #[test]
    fn log_row_view_carries_size_and_category_and_falls_back_to_details() {
        // Joined values win.
        let mut row = log_row_fixture();
        row.file_size_bytes = Some(2048);
        row.file_category = Some("image".to_string());
        let view = LogRowView::from(row);
        assert_eq!(view.file_size_bytes, Some(2048));
        assert_eq!(view.file_category.as_deref(), Some("image"));
        // No joined size, but the upload event recorded one: the
        // fallback applies.
        let mut row = log_row_fixture();
        row.details = "{\"size_bytes\": 99}".to_string();
        let view = LogRowView::from(row);
        assert_eq!(view.file_size_bytes, Some(99));
        assert_eq!(view.file_category, None);
        // No joined size and no recorded size: never fabricated.
        let row = log_row_fixture();
        let view = LogRowView::from(row.clone());
        assert_eq!(view.file_size_bytes, None);
        let timeline = TimelineRow::from(row);
        assert_eq!(timeline.file_size_bytes, None);
        assert_eq!(timeline.file_category, None);
    }

    #[tokio::test]
    async fn present_categories_lists_only_categories_with_visible_events() {
        use sqlx::SqlitePool;
        let pool = SqlitePool::connect("sqlite::memory:")
            .await
            .expect("in-memory pool");
        sqlx::migrate!("../../migrations")
            .run(&pool)
            .await
            .expect("migrations must apply");
        let db = Db::from_pool(pool);
        for (id, event_type, actor_id) in [
            ("evt-1", "file.uploaded", "user-1"),
            ("evt-2", "file.deleted", "user-1"),
            ("evt-3", "share.permission_granted", "user-2"),
        ] {
            sqlx::query(
                "INSERT INTO activity_events (id, event_type, actor_id, actor_kind, occurred_at, details) \
                 VALUES (?, ?, ?, 'user', 1_700_000_000_000, '{}')",
            )
            .bind(id)
            .bind(event_type)
            .bind(actor_id)
            .execute(db.pool())
            .await
            .expect("seed event");
        }
        // user-1 sees only their own events: the file category.
        let actor = Actor::new("user-1", false);
        let categories = list_present_categories(&db, &actor)
            .await
            .expect("categories");
        assert_eq!(categories, vec!["file".to_string()]);
        // An admin sees every event's category.
        let admin = Actor::new("admin-1", true);
        let categories = list_present_categories(&db, &admin)
            .await
            .expect("categories");
        assert!(categories.contains(&"file".to_string()));
        assert!(categories.contains(&"sharing".to_string()));
    }

    #[test]
    fn export_format_parsing_and_metadata() {
        assert_eq!(
            ExportFormat::from_db_value("csv").expect("csv"),
            ExportFormat::Csv
        );
        assert_eq!(
            ExportFormat::from_db_value("json").expect("json"),
            ExportFormat::Json
        );
        assert!(ExportFormat::from_db_value("xml").is_err());
        assert_eq!(ExportFormat::Csv.extension(), "csv");
        assert_eq!(ExportFormat::Json.content_type(), "application/json");
    }

    #[test]
    fn category_actions_come_from_the_catalogue_data() {
        let sharing = category_actions("sharing").expect("sharing category");
        assert!(sharing.contains(&"share.created".to_string()));
        assert!(sharing.contains(&"share.link_expired".to_string()));
        assert!(category_actions("no_such_category").is_err());
        let categories = event_categories();
        assert!(categories.contains(&"file".to_string()));
        assert!(categories.contains(&"system".to_string()));
    }

    #[tokio::test]
    async fn migration_0034_collapses_duplicate_upload_events() {
        // Review-fix item 4a: the data migration collapses duplicate
        // `file.uploaded` rows. The test DB runs every migration on
        // an empty table, so the migration is first seeded with
        // duplicates (its own backstop index dropped so the duplicates
        // can be inserted) and then re-run from the migration file.
        use sqlx::SqlitePool;
        let pool = SqlitePool::connect("sqlite::memory:")
            .await
            .expect("in-memory pool");
        sqlx::migrate!("../../migrations")
            .run(&pool)
            .await
            .expect("migrations must apply");
        let db = Db::from_pool(pool);
        sqlx::query("DROP INDEX IF EXISTS idx_activity_upload_version_unique")
            .execute(db.pool())
            .await
            .expect("drop index");
        // (id, event_type, file_id, version_id, occurred_at):
        // three rows for one version (a re-finalize retry carries a
        // different occurred_at, so the stated same-millisecond key
        // alone would collapse nothing); one row for a different
        // version of the same file in the same millisecond (a real
        // second upload — must survive); two NULL-version rows in
        // the same millisecond (the same-millisecond duplicate
        // shape); one download event on the same file/version (a
        // different event type — must survive).
        let rows: [(&str, &str, &str, Option<&str>, i64); 7] = [
            (
                "evt-a1",
                "file.uploaded",
                "file-1",
                Some("ver-1"),
                1_700_000_000_000,
            ),
            (
                "evt-a2",
                "file.uploaded",
                "file-1",
                Some("ver-1"),
                1_700_000_000_100,
            ),
            (
                "evt-a3",
                "file.uploaded",
                "file-1",
                Some("ver-1"),
                1_700_000_000_200,
            ),
            (
                "evt-b1",
                "file.uploaded",
                "file-1",
                Some("ver-2"),
                1_700_000_000_000,
            ),
            ("evt-c1", "file.uploaded", "file-2", None, 1_700_000_000_000),
            ("evt-c2", "file.uploaded", "file-2", None, 1_700_000_000_000),
            (
                "evt-d1",
                "file.downloaded",
                "file-1",
                Some("ver-1"),
                1_700_000_000_000,
            ),
        ];
        for (id, event_type, file_id, version_id, occurred_at) in rows {
            sqlx::query(
                "INSERT INTO activity_events \
                 (id, event_type, actor_id, actor_kind, file_id, version_id, occurred_at, details) \
                 VALUES (?, ?, 'user-1', 'user', ?, ?, ?, '{}')",
            )
            .bind(id)
            .bind(event_type)
            .bind(file_id)
            .bind(version_id)
            .bind(occurred_at)
            .execute(db.pool())
            .await
            .expect("seed event");
        }
        sqlx::raw_sql(include_str!(
            "../../../../migrations/0034_activity_upload_dedup.sql"
        ))
        .execute(db.pool())
        .await
        .expect("migration re-run must apply");
        // Exactly one row per group remains: the earliest (`MIN(seq)`)
        // of each duplicate group, plus the two real events.
        let remaining: Vec<String> =
            sqlx::query_scalar("SELECT id FROM activity_events ORDER BY seq")
                .fetch_all(db.pool())
                .await
                .expect("list events");
        assert_eq!(
            remaining,
            vec!["evt-a1", "evt-b1", "evt-c1", "evt-d1"]
                .into_iter()
                .map(ToString::to_string)
                .collect::<Vec<String>>()
        );
        // The append-only trigger is back (deletes are blocked
        // again), and the backstop index exists: a second upload
        // event for the same version can no longer be inserted.
        let delete = sqlx::query("DELETE FROM activity_events WHERE id = 'evt-b1'")
            .execute(db.pool())
            .await;
        assert!(delete.is_err(), "DELETE on activity_events must be blocked");
        let index: Option<String> = sqlx::query_scalar(
            "SELECT name FROM sqlite_master WHERE type = 'index' AND name = 'idx_activity_upload_version_unique'",
        )
        .fetch_optional(db.pool())
        .await
        .expect("index lookup");
        assert_eq!(index.as_deref(), Some("idx_activity_upload_version_unique"));
        let duplicate = sqlx::query(
            "INSERT INTO activity_events \
             (id, event_type, actor_id, actor_kind, file_id, version_id, occurred_at, details) \
             VALUES ('evt-a4', 'file.uploaded', 'user-1', 'user', 'file-1', 'ver-1', 1_700_000_000_300, '{}')",
        )
        .execute(db.pool())
        .await;
        assert!(duplicate.is_err());
    }
}
