//! FTS5 search service (doc 02 FR-Q1–Q5, doc 03 §2.8, doc 04 §3.9).
//!
//! One SQLite FTS5 index over `name` + extracted `content`
//! (`files_fts`, migration 0013 — a stored-content table, so SQLite's
//! `snippet()`/`highlight()` work; see that migration for why the
//! foundation's contentless table could not stay). Ranking is BM25 with
//! the name column weighted 10x over content
//! (`bm25(files_fts, 10.0, 1.0)`), recency as tiebreak, no custom scorer.
//!
//! Access scoping (FR-Q4) is enforced in SQL: a caller sees their own
//! files, files granted to them (FL-21), an admin sees all. The UI
//! never enforces scope.
//!
//! "Final look" arms (FL-02, FL-27): besides the FTS5 `MATCH`, a
//! substring (`LIKE '%term%'`) fallback runs over `files.name` and a
//! folder arm runs the same `LIKE` over the `folders` table; the
//! three arms merge in Rust (see [`search_files_with_options`]).
//! Pagination is by offset ([`SearchCursor::offset`]) because a
//! three-arm merge cannot be keyset-paginated.
//!
//! `MATCH` input is sanitised before it reaches SQLite (FR-Q3): see
//! [`sanitize_match_query`]. The search query itself is never logged —
//! query terms are user content and could be sensitive (NFR-S6).

use base64::Engine;
use serde::Serialize;

use super::files::THUMBNAIL_STATUS_NONE;
use crate::config::{
    PAGE_OVERFETCH_ROWS, SEARCH_CONTENT_WEIGHT, SEARCH_EXCERPT_FALLBACK_CHARS,
    SEARCH_FOLDER_MAX_ROWS, SEARCH_INDEXED_TRUE, SEARCH_MAX_TERM_CHARS, SEARCH_MAX_TERMS,
    SEARCH_NAME_WEIGHT, SEARCH_QUERY_MAX_CHARS, SEARCH_SNIPPET_ELLIPSIS, SEARCH_SNIPPET_END_MARK,
    SEARCH_SNIPPET_START_MARK, SEARCH_SNIPPET_TOKENS, SEARCH_SUBSTRING_MAX_ROWS,
};
use crate::db::Db;
use crate::error::{AppError, AppResult};
use crate::services::Actor;

/// One search result. `score` is the raw BM25 value: negative, and more
/// negative means a better match (SQLite FTS5 convention), so results are
/// ordered by `score` ascending.
#[derive(Debug, Clone, Serialize)]
pub struct SearchHit {
    /// File id.
    pub id: String,
    /// Parent folder id.
    pub folder_id: String,
    /// File name as stored.
    pub name: String,
    /// File name with matched terms wrapped in the snippet markers
    /// (`highlight()` over column 0).
    pub name_highlight: String,
    /// Excerpt of the extracted content around the first match
    /// (`snippet()` over column 1), or the start of the content when the
    /// match was name-only.
    pub excerpt: String,
    /// Stored category (`image` | `audio` | `video` | `other`).
    pub category: String,
    /// Detected MIME type, when classification ran.
    pub mime: Option<String>,
    /// File `updated_at` (epoch milliseconds, UTC).
    pub updated_at_ms: i64,
    /// File `created_at` (epoch milliseconds, UTC) — the sort key of
    /// the `created_at` sort.
    pub created_at_ms: i64,
    /// Whether the file's extracted content is indexed (`false` means
    /// name-searchable only — extraction pending, failed, or the format
    /// is not extractable; FR-Q2).
    pub indexed: bool,
    /// Thumbnail status (`pending` / `ready` / `failed` / `none`,
    /// review-fix item 1 — the same column the file DTO carries;
    /// `"none"` for folder hits, which have no thumbnail).
    pub thumbnail_status: String,
    /// BM25 score (negative; more negative is a better match).
    pub score: f64,
    /// Node kind: `"file"` or `"folder"` (FL-27 "final look" — folder
    /// results carry the folder's own id in `id` and its parent id in
    /// `folder_id`).
    pub kind: String,
}

/// Search scope (`scope` query parameter, Phase 1 item 1.5): the whole
/// drive, or one folder's subtree (including the folder itself).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SearchScope {
    All,
    Folder(String),
}

/// Sort key for search results (`sort` query parameter, Phase 1 item
/// 1.5). The default is `relevance` (BM25 rank, then recency); the
/// other keys sort by the named column, in the requested `order`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchSortKey {
    Relevance,
    UpdatedAt,
    Name,
    CreatedAt,
}

impl SearchSortKey {
    /// Parse the `sort` query parameter.
    pub fn parse(value: &str) -> AppResult<Self> {
        match value {
            "relevance" => Ok(Self::Relevance),
            "updated_at" => Ok(Self::UpdatedAt),
            "name" => Ok(Self::Name),
            "created_at" => Ok(Self::CreatedAt),
            _ => Err(AppError::validation_failed("list.invalid_sort")),
        }
    }
}

/// The search options beyond the query text (Phase 1 item 1.5).
/// `Default` is the historical behaviour: whole drive, any kind,
/// relevance order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchOptions {
    pub scope: SearchScope,
    pub kind: Option<crate::services::files::Category>,
    pub sort: SearchSortKey,
    pub order: crate::types::SortOrder,
}

impl Default for SearchOptions {
    fn default() -> Self {
        Self {
            scope: SearchScope::All,
            kind: None,
            sort: SearchSortKey::Relevance,
            order: crate::types::SortOrder::Desc,
        }
    }
}

/// Opaque cursor for search pagination: the offset into the merged
/// result list (FL-02/FL-27 "final look" — the merged result of three
/// arms cannot be keyset-paginated, so pagination is by offset; see
/// [`search_files_with_options`]). `rank`, `updated_at_ms` and `id`
/// are retained for wire compatibility with tokens minted before the
/// merge (they decode, with offset 0, and are ignored). An invalid
/// token is a validation error and the client restarts pagination
/// from the first page (the `reset` semantics of FR-E2).
#[derive(Debug, Clone, PartialEq)]
pub struct SearchCursor {
    /// BM25 rank of the last item returned (legacy; ignored now).
    pub rank: f64,
    /// `updated_at` (epoch ms) of the last item returned (legacy;
    /// ignored now).
    pub updated_at_ms: i64,
    /// Id of the last item returned (legacy; ignored now).
    pub id: String,
    /// Offset into the merged result list (0 for the first page).
    pub offset: i64,
}

impl SearchCursor {
    /// Encode a cursor for the wire (URL-safe base64, no padding).
    pub fn encode(&self) -> String {
        let raw = serde_json::json!({
            "r": self.rank,
            "u": self.updated_at_ms,
            "id": self.id,
            "o": self.offset,
        });
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw.to_string())
    }

    /// Decode a client-supplied cursor. Tokens minted before the
    /// offset field existed decode with offset 0.
    pub fn decode(token: &str) -> AppResult<Self> {
        let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(token)
            .map_err(|_| AppError::validation_failed("pagination.invalid_token"))?;
        let value: serde_json::Value = serde_json::from_slice(&bytes)
            .map_err(|_| AppError::validation_failed("pagination.invalid_token"))?;
        let rank = value
            .get("r")
            .and_then(serde_json::Value::as_f64)
            .ok_or_else(|| AppError::validation_failed("pagination.invalid_token"))?;
        let updated_at_ms = value
            .get("u")
            .and_then(serde_json::Value::as_i64)
            .ok_or_else(|| AppError::validation_failed("pagination.invalid_token"))?;
        let id = value
            .get("id")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| AppError::validation_failed("pagination.invalid_token"))?
            .to_string();
        let offset = value
            .get("o")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(0);
        Ok(Self {
            rank,
            updated_at_ms,
            id,
            offset,
        })
    }
}

/// Split raw user input into sanitised search terms (FL-02 "final
/// look"): Unicode-alphanumeric runs, lowercased, capped at
/// [`SEARCH_MAX_TERMS`] terms of [`SEARCH_MAX_TERM_CHARS`] chars.
/// The same terms feed the FTS5 `MATCH` expression (via
/// [`sanitize_match_query`]) AND the substring (`LIKE`) name
/// fallback, so both arms agree on what was asked for.
///
/// Every piece of `MATCH` syntax is a separator, so no operator,
/// quote, wildcard or column filter can survive — including
/// unbalanced quotes and `NEAR(`.
///
/// Errors: `search.query_too_long` when the raw input exceeds
/// [`SEARCH_QUERY_MAX_CHARS`]; `search.empty_query` when no term remains
/// (empty input, or input made only of punctuation).
pub fn search_terms(raw: &str) -> AppResult<Vec<String>> {
    if raw.chars().count() > SEARCH_QUERY_MAX_CHARS {
        return Err(AppError::validation_failed("search.query_too_long"));
    }
    let mut terms: Vec<String> = Vec::new();
    let mut current = String::new();
    for ch in raw.chars() {
        if ch.is_alphanumeric() {
            current.push(ch);
        } else if !current.is_empty() {
            push_term(&mut terms, &mut current);
            current.clear();
        }
    }
    if !current.is_empty() {
        push_term(&mut terms, &mut current);
    }
    if terms.is_empty() {
        return Err(AppError::validation_failed("search.empty_query"));
    }
    Ok(terms)
}

/// Sanitise raw user input into a safe FTS5 `MATCH` expression (FR-Q3).
///
/// FTS5 `MATCH` is a query language, not a plain string: raw punctuation
/// (`"`, `*`, `^`, `(`, `)`, `-`, `AND`/`OR`/`NOT`, `NEAR(...)`,
/// `{column}:`) is syntax and raises errors (or changes meaning) when
/// fed verbatim. This function makes hostile input inert by construction
/// via [`search_terms`]: each term is emitted as a double-quoted phrase
/// (`"term"`) joined with explicit `AND`. Inside quotes, a term that
/// spells `AND`/`OR`/`NOT` is a literal term, never an operator. A term
/// can only contain alphanumeric characters, so a `"` can never appear
/// inside it and no further escaping is needed.
///
/// The result is a conjunction of exact terms: no prefix (`*`) matching
/// and no typo tolerance, per FR-Q5. The unicode61 tokenizer applies the
/// same tokenisation on the query side as at index time, so a term the
/// sanitiser keeps is a term the index can match.
pub fn sanitize_match_query(raw: &str) -> AppResult<String> {
    let terms = search_terms(raw)?;
    Ok(terms
        .iter()
        .map(|term| format!("\"{term}\""))
        .collect::<Vec<_>>()
        .join(" AND "))
}

/// Push one collected term, truncated to the term-length cap and subject
/// to the term-count cap. Later terms past the cap are dropped.
fn push_term(terms: &mut Vec<String>, current: &mut str) {
    if terms.len() >= SEARCH_MAX_TERMS {
        return;
    }
    // Terms are lowercased: FTS5 matching is case-insensitive
    // (unicode61 folds case), so the emitted expression is canonical
    // and deterministic regardless of input case.
    let lowered = current.to_lowercase();
    let truncated: String = lowered.chars().take(SEARCH_MAX_TERM_CHARS).collect();
    terms.push(truncated);
}

/// A row of the search query, before mapping to [`SearchHit`].
#[derive(Debug, sqlx::FromRow)]
struct SearchHitRow {
    id: String,
    folder_id: String,
    name: String,
    name_highlight: Option<String>,
    excerpt: Option<String>,
    category: String,
    mime: Option<String>,
    updated_at_ms: i64,
    created_at_ms: i64,
    indexed: i64,
    thumbnail_status: String,
    rank: f64,
}

/// The sort-key column of the ranked CTE for a non-relevance sort
/// (a static fragment; the caller picks it, never the client).
fn sort_column(sort: SearchSortKey) -> &'static str {
    match sort {
        SearchSortKey::Relevance => "rank",
        SearchSortKey::UpdatedAt => "updated_at_ms",
        SearchSortKey::Name => "name",
        SearchSortKey::CreatedAt => "created_at_ms",
    }
}

/// Highlight the first case-insensitive occurrence of `term` in
/// `name` with the snippet markers (FL-02): the LIKE arm has no FTS
/// `highlight()`, so the wrap is done in Rust. `term` is already
/// lowercased; the match is ASCII case-insensitive (mirroring
/// SQLite `LIKE`). Falls back to the plain name when the term does
/// not occur (defensive — the LIKE arm only returns rows it
/// matched) or when lowercasing changes the character count (some
/// Unicode lowercases expand, e.g. `İ`, and char indexes would no
/// longer line up with the original name).
fn highlight_substring(name: &str, term: &str) -> String {
    if term.is_empty() {
        return name.to_string();
    }
    let chars: Vec<char> = name.chars().collect();
    let lowered: Vec<char> = name.to_lowercase().chars().collect();
    if lowered.len() != chars.len() {
        return name.to_string();
    }
    let needle: Vec<char> = term.chars().collect();
    if needle.is_empty() || needle.len() > lowered.len() {
        return name.to_string();
    }
    let start =
        (0..=lowered.len() - needle.len()).find(|&at| lowered[at..at + needle.len()] == needle[..]);
    match start {
        Some(at) => {
            let mut out = String::new();
            out.extend(chars[..at].iter());
            out.push_str(SEARCH_SNIPPET_START_MARK);
            out.extend(chars[at..at + needle.len()].iter());
            out.push_str(SEARCH_SNIPPET_END_MARK);
            out.extend(chars[at + needle.len()..].iter());
            out
        }
        None => name.to_string(),
    }
}

/// Append the caller-visibility predicate for a `files` table aliased
/// `f` (FL-21): an admin sees all; anyone else sees their own files,
/// files directly granted to them, and files inside a granted folder
/// subtree. `file_ids` / `folder_ids` are the precomputed grant sets
/// (empty lists emit no `IN` clause).
fn push_file_access(
    builder: &mut sqlx::QueryBuilder<sqlx::Sqlite>,
    actor: &Actor,
    file_ids: &[String],
    folder_ids: &[String],
) {
    builder.push(" AND (");
    builder.push_bind(i64::from(actor.is_admin));
    builder.push(" = 1 OR f.owner_id = ");
    builder.push_bind(&actor.user_id);
    if !file_ids.is_empty() {
        builder.push(" OR f.id IN (");
        {
            let mut separated = builder.separated(", ");
            for id in file_ids {
                separated.push_bind(id);
            }
        }
        builder.push(")");
    }
    if !folder_ids.is_empty() {
        builder.push(" OR f.folder_id IN (");
        {
            let mut separated = builder.separated(", ");
            for id in folder_ids {
                separated.push_bind(id);
            }
        }
        builder.push(")");
    }
    builder.push(")");
}

/// Append the caller-visibility predicate for a `folders` table
/// aliased `fo` (FL-21/FL-27): an admin sees all; anyone else sees
/// their own folders and folders inside a granted subtree (the
/// granted folder itself is in `folder_ids`).
fn push_folder_access(
    builder: &mut sqlx::QueryBuilder<sqlx::Sqlite>,
    actor: &Actor,
    folder_ids: &[String],
) {
    builder.push(" AND (");
    builder.push_bind(i64::from(actor.is_admin));
    builder.push(" = 1 OR fo.owner_id = ");
    builder.push_bind(&actor.user_id);
    if !folder_ids.is_empty() {
        builder.push(" OR fo.id IN (");
        {
            let mut separated = builder.separated(", ");
            for id in folder_ids {
                separated.push_bind(id);
            }
        }
        builder.push(")");
    }
    builder.push(")");
}

/// Push the folder-scope recursive CTE prefix for a query that starts
/// with `WITH` when `scope` is a folder subtree, or nothing for
/// whole-drive scope. The CTE is named `subtree` in every arm.
fn push_scope_cte(
    builder: &mut sqlx::QueryBuilder<sqlx::Sqlite>,
    scope: &SearchScope,
    prefix: &str,
) {
    if let SearchScope::Folder(parent_id) = scope {
        builder.push(prefix);
        builder.push(
            "RECURSIVE subtree(id) AS ( \
             SELECT id FROM folders WHERE id = ",
        );
        builder.push_bind(parent_id);
        builder.push(
            " UNION ALL SELECT f.id FROM folders f \
             JOIN subtree s ON f.parent_id = s.id), ",
        );
    }
}

/// The FTS5 arm of a search: content + token matching over
/// `files_fts` (the historical search). Returns hits in the arm's
/// own order (BM25 rank for relevance, the sort column otherwise);
/// the caller merges arms. `fetch` is the per-arm row cap.
#[allow(clippy::too_many_arguments)]
async fn search_fts_arm(
    db: &Db,
    actor: &Actor,
    match_expr: &str,
    options: &SearchOptions,
    grant_file_ids: &[String],
    grant_folder_ids: &[String],
    fetch: i64,
) -> AppResult<Vec<SearchHit>> {
    let mut builder = sqlx::QueryBuilder::new("WITH ");
    push_scope_cte(&mut builder, &options.scope, "");
    // The ranked CTE computes rank, highlights and excerpts once per
    // matching row; the outer query only pages over it. Every
    // placeholder is a `push_bind` in SQL order (never a literal `?`
    // in a pushed fragment), so the bind order is the push order.
    // The `0`/`1` arguments to `highlight()`/`snippet()` are the FTS
    // column indexes (0 = `name`, 1 = `content`); the `1` in
    // `substr(..., 1, ?)` is SQLite's 1-based string position.
    builder.push(
        "ranked AS ( \
         SELECT f.id AS id, f.folder_id AS folder_id, f.name AS name, \
         highlight(files_fts, 0, ",
    );
    builder.push_bind(SEARCH_SNIPPET_START_MARK);
    builder.push(", ");
    builder.push_bind(SEARCH_SNIPPET_END_MARK);
    builder.push(
        ") AS name_highlight, \
         COALESCE(NULLIF(snippet(files_fts, 1, ",
    );
    builder.push_bind(SEARCH_SNIPPET_START_MARK);
    builder.push(", ");
    builder.push_bind(SEARCH_SNIPPET_END_MARK);
    builder.push(", ");
    builder.push_bind(SEARCH_SNIPPET_ELLIPSIS);
    builder.push(", ");
    builder.push_bind(SEARCH_SNIPPET_TOKENS);
    builder.push("), ''), substr(f.search_content, 1, ");
    builder.push_bind(SEARCH_EXCERPT_FALLBACK_CHARS);
    builder.push(
        ")) AS excerpt, \
         f.category AS category, \
         f.detected_mime AS mime, \
         f.thumbnail_status AS thumbnail_status, \
         f.updated_at AS updated_at_ms, \
         f.created_at AS created_at_ms, \
         f.search_indexed AS indexed, \
         bm25(files_fts, ",
    );
    builder.push_bind(SEARCH_NAME_WEIGHT);
    builder.push(", ");
    builder.push_bind(SEARCH_CONTENT_WEIGHT);
    builder.push(
        ") AS rank \
         FROM files_fts \
         JOIN files f ON f.rowid = files_fts.rowid \
         WHERE files_fts MATCH ",
    );
    builder.push_bind(match_expr);
    builder.push(" AND f.is_deleted = 0");
    push_file_access(&mut builder, actor, grant_file_ids, grant_folder_ids);
    if let Some(kind) = &options.kind {
        builder.push(" AND f.category = ");
        builder.push_bind(kind.as_str());
    }
    if matches!(options.scope, SearchScope::Folder(_)) {
        builder.push(" AND f.folder_id IN (SELECT id FROM subtree)");
    }
    builder.push(
        ") SELECT id, folder_id, name, name_highlight, excerpt, category, mime, \
         thumbnail_status, updated_at_ms, created_at_ms, indexed, rank FROM ranked",
    );
    match options.sort {
        SearchSortKey::Relevance => {
            builder.push(" ORDER BY rank ASC, updated_at_ms DESC, id DESC LIMIT ");
        }
        _ => {
            let column = sort_column(options.sort);
            let dir = options.order.sql();
            builder.push(" ORDER BY ");
            builder.push(column);
            builder.push(" ");
            builder.push(dir);
            builder.push(", id ");
            builder.push(dir);
            builder.push(" LIMIT ");
        }
    }
    builder.push_bind(fetch);
    let rows: Vec<SearchHitRow> = builder.build_query_as().fetch_all(db.pool()).await?;
    Ok(rows
        .into_iter()
        .map(|row| SearchHit {
            name_highlight: row.name_highlight.unwrap_or_else(|| row.name.clone()),
            excerpt: row.excerpt.unwrap_or_default(),
            indexed: row.indexed == SEARCH_INDEXED_TRUE,
            thumbnail_status: row.thumbnail_status,
            score: row.rank,
            kind: "file".to_string(),
            id: row.id,
            folder_id: row.folder_id,
            name: row.name,
            category: row.category,
            mime: row.mime,
            updated_at_ms: row.updated_at_ms,
            created_at_ms: row.created_at_ms,
        })
        .collect())
}

/// A row of the substring (`LIKE`) arm, before mapping to [`SearchHit`].
#[derive(Debug, sqlx::FromRow)]
struct LikeHitRow {
    id: String,
    folder_id: String,
    name: String,
    mime: Option<String>,
    category: String,
    updated_at_ms: i64,
    created_at_ms: i64,
    indexed: i64,
    thumbnail_status: String,
    search_content: String,
}

/// The substring arm of a search (FL-02 "final look"): `LIKE
/// '%term%'` over `files.name`, one `AND`ed predicate per term —
/// the match Abdullah asked for ("by letter/substring anywhere in
/// the filename"). Terms are alphanumeric-only (from
/// [`search_terms`]), so no `LIKE` escaping is needed; SQLite `LIKE`
/// is ASCII case-insensitive and the terms are lowercased. Returns
/// hits in `updated_at` descending order; the caller deduplicates
/// against the FTS arm (a file the FTS arm already returned is never
/// repeated) and merges. `fetch` is the per-arm row cap.
#[allow(clippy::too_many_arguments)]
async fn search_like_arm(
    db: &Db,
    actor: &Actor,
    terms: &[String],
    options: &SearchOptions,
    grant_file_ids: &[String],
    grant_folder_ids: &[String],
    fetch: i64,
) -> AppResult<Vec<SearchHit>> {
    let mut builder = sqlx::QueryBuilder::new("");
    push_scope_cte(&mut builder, &options.scope, "WITH ");
    builder.push(
        "SELECT f.id AS id, f.folder_id AS folder_id, f.name AS name, \
         f.detected_mime AS mime, f.category AS category, \
         f.thumbnail_status AS thumbnail_status, \
         f.updated_at AS updated_at_ms, f.created_at AS created_at_ms, \
         f.search_indexed AS indexed, f.search_content AS search_content \
         FROM files f WHERE f.is_deleted = 0",
    );
    push_file_access(&mut builder, actor, grant_file_ids, grant_folder_ids);
    if let Some(kind) = &options.kind {
        builder.push(" AND f.category = ");
        builder.push_bind(kind.as_str());
    }
    if matches!(options.scope, SearchScope::Folder(_)) {
        builder.push(" AND f.folder_id IN (SELECT id FROM subtree)");
    }
    for term in terms {
        builder.push(" AND f.name LIKE ");
        builder.push_bind(format!("%{term}%"));
    }
    builder.push(" ORDER BY f.updated_at DESC LIMIT ");
    builder.push_bind(fetch);
    let rows: Vec<LikeHitRow> = builder.build_query_as().fetch_all(db.pool()).await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            let name_highlight = terms
                .iter()
                .find_map(|term| {
                    let highlighted = highlight_substring(&row.name, term);
                    if highlighted != row.name {
                        Some(highlighted)
                    } else {
                        None
                    }
                })
                .unwrap_or_else(|| row.name.clone());
            let excerpt: String = row
                .search_content
                .chars()
                .take(SEARCH_EXCERPT_FALLBACK_CHARS as usize)
                .collect();
            SearchHit {
                id: row.id,
                folder_id: row.folder_id,
                name: row.name,
                name_highlight,
                excerpt,
                category: row.category,
                mime: row.mime,
                updated_at_ms: row.updated_at_ms,
                created_at_ms: row.created_at_ms,
                indexed: row.indexed == SEARCH_INDEXED_TRUE,
                thumbnail_status: row.thumbnail_status,
                // Worse than any negative BM25 score: LIKE-only hits
                // always rank below FTS hits on relevance sorts.
                score: 0.0,
                kind: "file".to_string(),
            }
        })
        .collect())
}

/// A row of the folder arm, before mapping to [`SearchHit`].
#[derive(Debug, sqlx::FromRow)]
struct FolderHitRow {
    id: String,
    parent_id: Option<String>,
    name: String,
    updated_at_ms: i64,
    created_at_ms: i64,
}

/// The folder arm of a search (FL-27 "final look"): substring name
/// matching over the `folders` table, the same `LIKE` approach as
/// the file substring arm. The root folder (`parent_id IS NULL`) is
/// never a result — it is an internal container, not a node the user
/// navigates to. Returns hits in name order; the caller merges them
/// below file-name matches. `fetch` is the per-arm row cap.
async fn search_folder_arm(
    db: &Db,
    actor: &Actor,
    terms: &[String],
    options: &SearchOptions,
    grant_folder_ids: &[String],
    fetch: i64,
) -> AppResult<Vec<SearchHit>> {
    let mut builder = sqlx::QueryBuilder::new("");
    push_scope_cte(&mut builder, &options.scope, "WITH ");
    builder.push(
        "SELECT fo.id AS id, fo.parent_id AS parent_id, fo.name AS name, \
         fo.updated_at AS updated_at_ms, fo.created_at AS created_at_ms \
         FROM folders fo WHERE fo.is_deleted = 0 AND fo.parent_id IS NOT NULL",
    );
    push_folder_access(&mut builder, actor, grant_folder_ids);
    if matches!(options.scope, SearchScope::Folder(_)) {
        builder.push(" AND fo.id IN (SELECT id FROM subtree)");
    }
    for term in terms {
        builder.push(" AND fo.name LIKE ");
        builder.push_bind(format!("%{term}%"));
    }
    builder.push(" ORDER BY fo.name ASC LIMIT ");
    builder.push_bind(fetch);
    let rows: Vec<FolderHitRow> = builder.build_query_as().fetch_all(db.pool()).await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            let name_highlight = terms
                .iter()
                .find_map(|term| {
                    let highlighted = highlight_substring(&row.name, term);
                    if highlighted != row.name {
                        Some(highlighted)
                    } else {
                        None
                    }
                })
                .unwrap_or_else(|| row.name.clone());
            SearchHit {
                id: row.id.clone(),
                folder_id: row.parent_id.unwrap_or_default(),
                name: row.name,
                name_highlight,
                excerpt: String::new(),
                category: "other".to_string(),
                mime: None,
                updated_at_ms: row.updated_at_ms,
                created_at_ms: row.created_at_ms,
                indexed: false,
                // Folders have no thumbnail.
                thumbnail_status: THUMBNAIL_STATUS_NONE.to_string(),
                score: 0.0,
                kind: "folder".to_string(),
            }
        })
        .collect())
}

/// Sort a merged hit list by a non-relevance key (FL-02/FL-27):
/// folders participate with their own name / timestamps, so a
/// merged page stays correctly ordered under every sort.
fn sort_merged(hits: &mut [SearchHit], sort: SearchSortKey, order: crate::types::SortOrder) {
    hits.sort_by(|a, b| {
        let ord = match sort {
            SearchSortKey::Relevance => a
                .score
                .partial_cmp(&b.score)
                .unwrap_or(std::cmp::Ordering::Equal),
            SearchSortKey::UpdatedAt => a.updated_at_ms.cmp(&b.updated_at_ms),
            SearchSortKey::Name => a.name.cmp(&b.name),
            SearchSortKey::CreatedAt => a.created_at_ms.cmp(&b.created_at_ms),
        };
        let ord = match order {
            crate::types::SortOrder::Asc => ord,
            crate::types::SortOrder::Desc => ord.reverse(),
        };
        ord.then_with(|| match order {
            crate::types::SortOrder::Asc => a.id.cmp(&b.id),
            crate::types::SortOrder::Desc => b.id.cmp(&a.id),
        })
    });
}

/// Search the caller's accessible files (FR-Q1–Q4) with the Phase 1
/// search options (scope / kind / sort / order, item 1.5), plus the
/// "final look" arms: substring name matching (FL-02) and folder
/// results (FL-27).
///
/// Three arms run and merge in Rust:
///
/// 1. **FTS5** — the historical `MATCH` query (content + token
///    matching, BM25 rank).
/// 2. **Substring** — `LIKE '%term%'` over `files.name` (FL-02),
///    one `AND`ed predicate per sanitised term.
/// 3. **Folders** — the same `LIKE` approach over the `folders`
///    table (FL-27), skipped when a `kind` filter is set (folders
///    have no category).
///
/// Merge, deduplicated by file id (an FTS hit is never repeated by
/// the substring arm): relevance order is (a) FTS hits whose name
/// matched, BM25 order; (b) substring-only hits, `updated_at`
/// descending; (c) folder hits, name ascending; (d) FTS
/// content-only hits, BM25 order. Non-relevance sorts merge all
/// arms into one list sorted by the requested key. Name matches
/// always come first on relevance: a file called `report.pdf`
/// outranks a file that merely mentions "report" in its content.
///
/// `page_size` is the caller's requested size, already resolved
/// through [`crate::types::PageParams::page_size`] (default 100,
/// clamped to 1000, FR-F8). Returns the page of hits and the opaque
/// cursor for the next page (`None` when the end is reached).
///
/// Pagination is by **offset** ([`SearchCursor::offset`]): the
/// merged result of three independent orderings cannot be
/// keyset-paginated. Trade-off, recorded here: a concurrent
/// mutation can shift rows between pages (a row may repeat or be
/// skipped), unlike the old single-query keyset pagination. Search
/// pages are short-lived and re-issued on every keystroke, so the
/// trade-off is acceptable. Each arm fetches at most
/// `offset + page_size + 1` rows, capped by
/// [`SEARCH_SUBSTRING_MAX_ROWS`]: pagination deeper than that cap
/// truncates (the page is short rather than unbounded).
///
/// `scope=folder` restricts the search to one folder's subtree
/// (including the folder itself); the folder must exist and be
/// accessible to the caller (the route validates it before calling
/// here). `kind` restricts files to one category and suppresses
/// folder results. Granted files and folders are visible to the
/// grantee (FL-21); trash is never searched.
pub async fn search_files_with_options(
    db: &Db,
    actor: &Actor,
    raw_query: &str,
    page_size: u32,
    options: SearchOptions,
    page_token: Option<&str>,
) -> AppResult<(Vec<SearchHit>, Option<String>)> {
    let terms = search_terms(raw_query)?;
    let match_expr = terms
        .iter()
        .map(|term| format!("\"{term}\""))
        .collect::<Vec<_>>()
        .join(" AND ");
    let offset: i64 = match page_token {
        Some(token) => SearchCursor::decode(token)?.offset,
        None => 0,
    };
    let fetch =
        (i64::from(page_size) + offset + PAGE_OVERFETCH_ROWS).min(SEARCH_SUBSTRING_MAX_ROWS);
    // The folder arm has its own named bound (same value today, so
    // the two arms stay symmetric if either cap ever changes).
    let folder_fetch =
        (i64::from(page_size) + offset + PAGE_OVERFETCH_ROWS).min(SEARCH_FOLDER_MAX_ROWS);
    // Grant visibility (FL-21), precomputed once for all three arms.
    let (grant_file_ids, grant_folder_ids) = if actor.is_admin {
        (Vec::new(), Vec::new())
    } else {
        let file_ids = crate::services::grants::granted_file_ids(db, &actor.user_id).await?;
        let subtree = crate::services::grants::granted_subtree_roles(db, &actor.user_id).await?;
        let folder_ids: Vec<String> = subtree.keys().cloned().collect();
        (file_ids, folder_ids)
    };
    let fts_hits = search_fts_arm(
        db,
        actor,
        &match_expr,
        &options,
        &grant_file_ids,
        &grant_folder_ids,
        fetch,
    )
    .await?;
    let like_hits = search_like_arm(
        db,
        actor,
        &terms,
        &options,
        &grant_file_ids,
        &grant_folder_ids,
        fetch,
    )
    .await?;
    let folder_hits = if options.kind.is_some() {
        Vec::new()
    } else {
        search_folder_arm(db, actor, &terms, &options, &grant_folder_ids, folder_fetch).await?
    };
    // Merge: FTS name matches first (BM25 order), then substring-only
    // hits, then folders, then FTS content-only hits.
    let fts_ids: std::collections::HashSet<String> =
        fts_hits.iter().map(|hit| hit.id.clone()).collect();
    let (mut fts_name_hits, mut fts_content_hits): (Vec<SearchHit>, Vec<SearchHit>) = fts_hits
        .into_iter()
        .partition(|hit| hit.name_highlight.contains(SEARCH_SNIPPET_START_MARK));
    let mut like_only_hits: Vec<SearchHit> = like_hits
        .into_iter()
        .filter(|hit| !fts_ids.contains(&hit.id))
        .collect();
    let mut merged: Vec<SearchHit> = Vec::new();
    match options.sort {
        SearchSortKey::Relevance => {
            merged.append(&mut fts_name_hits);
            merged.append(&mut like_only_hits);
            merged.extend(folder_hits);
            merged.append(&mut fts_content_hits);
        }
        _ => {
            merged.append(&mut fts_name_hits);
            merged.append(&mut fts_content_hits);
            merged.append(&mut like_only_hits);
            merged.extend(folder_hits);
            sort_merged(&mut merged, options.sort, options.order);
        }
    }
    let total = merged.len();
    let start = usize::try_from(offset).unwrap_or(0).min(total);
    let end = (start + page_size as usize).min(total);
    let page: Vec<SearchHit> = merged.drain(start..end).collect();
    let next_token = if end < total {
        Some(
            SearchCursor {
                rank: 0.0,
                updated_at_ms: 0,
                id: String::new(),
                offset: offset + i64::from(page_size),
            }
            .encode(),
        )
    } else {
        None
    };
    Ok((page, next_token))
}

/// Search the caller's accessible files (FR-Q1–Q4), with the
/// historical defaults (whole drive, any kind, relevance order).
/// Thin adapter over [`search_files_with_options`]; kept so existing
/// callers (tests, extraction) keep their signature.
pub async fn search_files(
    db: &Db,
    actor: &Actor,
    raw_query: &str,
    page_size: u32,
    cursor: Option<SearchCursor>,
) -> AppResult<(Vec<SearchHit>, Option<SearchCursor>)> {
    let token = cursor.map(|cursor| cursor.encode());
    let (hits, next_token) = search_files_with_options(
        db,
        actor,
        raw_query,
        page_size,
        SearchOptions::default(),
        token.as_deref(),
    )
    .await?;
    let next = match next_token {
        Some(token) => Some(SearchCursor::decode(&token)?),
        None => None,
    };
    Ok((hits, next))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{SEARCH_CONTENT_WEIGHT, SEARCH_NAME_WEIGHT};
    use sqlx::SqlitePool;

    async fn test_db() -> Db {
        let pool = SqlitePool::connect("sqlite::memory:")
            .await
            .expect("in-memory pool");
        sqlx::migrate!("../../migrations")
            .run(&pool)
            .await
            .expect("migrations must apply");
        Db::from_pool(pool)
    }

    async fn seed_user(db: &Db, id: &str) {
        sqlx::query(
            "INSERT INTO users (id, email, password_hash, display_name, created_at, updated_at) \
             VALUES (?, ?, 'x', 'Test', 0, 0)",
        )
        .bind(id)
        .bind(format!("{id}@example.invalid"))
        .execute(db.pool())
        .await
        .expect("seed user");
    }

    async fn seed_folder(db: &Db, id: &str, parent_id: Option<&str>, owner: &str, name: &str) {
        sqlx::query(
            "INSERT INTO folders (id, parent_id, owner_id, name, version, is_deleted, created_at, updated_at) \
             VALUES (?, ?, ?, ?, 1, 0, 0, 0)",
        )
        .bind(id)
        .bind(parent_id)
        .bind(owner)
        .bind(name)
        .execute(db.pool())
        .await
        .expect("seed folder");
    }

    async fn seed_file(db: &Db, id: &str, folder_id: &str, owner: &str, name: &str) {
        sqlx::query(
            "INSERT INTO files (id, folder_id, owner_id, name, category, is_deleted, created_at, updated_at) \
             VALUES (?, ?, ?, ?, 'other', 0, 0, 0)",
        )
        .bind(id)
        .bind(folder_id)
        .bind(owner)
        .bind(name)
        .execute(db.pool())
        .await
        .expect("seed file");
    }

    #[tokio::test]
    async fn substring_search_matches_inside_filenames() {
        let db = test_db().await;
        seed_user(&db, "owner-1").await;
        seed_user(&db, "owner-2").await;
        seed_folder(&db, "root-1", None, "owner-1", "Drive").await;
        seed_folder(&db, "root-2", None, "owner-2", "Drive").await;
        seed_file(&db, "f1", "root-1", "owner-1", "quarterly-report.pdf").await;
        seed_file(&db, "f2", "root-1", "owner-1", "report-card.txt").await;
        seed_file(&db, "f3", "root-1", "owner-1", "notes.md").await;
        // Another owner's file must never leak into the results.
        seed_file(&db, "f4", "root-2", "owner-2", "report-secret.txt").await;
        let actor = Actor::new("owner-1", false);
        let (hits, next) =
            search_files_with_options(&db, &actor, "port", 10, SearchOptions::default(), None)
                .await
                .expect("search");
        assert!(next.is_none());
        let ids: Vec<&str> = hits.iter().map(|hit| hit.id.as_str()).collect();
        assert_eq!(ids, vec!["f1", "f2"]);
        assert!(hits.iter().all(|hit| hit.kind == "file"));
        // The matched substring is highlighted in the name.
        assert!(hits[0].name_highlight.contains(SEARCH_SNIPPET_START_MARK));
        // Uppercase input matches the same rows (LIKE is
        // case-insensitive; terms are lowercased).
        let (hits, _) =
            search_files_with_options(&db, &actor, "PORT", 10, SearchOptions::default(), None)
                .await
                .expect("search");
        assert_eq!(hits.len(), 2);
    }

    #[tokio::test]
    async fn folder_results_appear_below_file_name_matches() {
        let db = test_db().await;
        seed_user(&db, "owner-1").await;
        seed_folder(&db, "root-1", None, "owner-1", "Drive").await;
        seed_folder(&db, "d1", Some("root-1"), "owner-1", "Photos 2024").await;
        seed_file(&db, "f1", "root-1", "owner-1", "photo.jpg").await;
        let actor = Actor::new("owner-1", false);
        let (hits, _) =
            search_files_with_options(&db, &actor, "photo", 10, SearchOptions::default(), None)
                .await
                .expect("search");
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].kind, "file");
        assert_eq!(hits[0].id, "f1");
        assert_eq!(hits[1].kind, "folder");
        assert_eq!(hits[1].id, "d1");
        assert_eq!(hits[1].folder_id, "root-1");
        // A kind filter suppresses folder results (the file is
        // re-categorised as an image so it survives the filter).
        sqlx::query("UPDATE files SET category = 'image' WHERE id = 'f1'")
            .execute(db.pool())
            .await
            .expect("re-categorise");
        let options = SearchOptions {
            kind: Some(crate::services::files::Category::Image),
            ..SearchOptions::default()
        };
        let (hits, _) = search_files_with_options(&db, &actor, "photo", 10, options, None)
            .await
            .expect("search");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].kind, "file");
        assert_eq!(hits[0].id, "f1");
    }

    #[test]
    fn name_weight_is_ten_times_the_content_weight() {
        assert_eq!(SEARCH_NAME_WEIGHT, 10.0);
        assert_eq!(SEARCH_CONTENT_WEIGHT, 1.0);
    }

    #[test]
    fn plain_terms_become_a_quoted_and_conjunction() {
        assert_eq!(
            sanitize_match_query("hello world").expect("sanitise"),
            "\"hello\" AND \"world\""
        );
        assert_eq!(
            sanitize_match_query("  spaced   out  ").expect("sanitise"),
            "\"spaced\" AND \"out\""
        );
    }

    #[test]
    fn punctuation_is_a_separator_never_syntax() {
        // Wildcard, caret, parens, hyphen, underscore: all separators.
        assert_eq!(
            sanitize_match_query("foo*bar").expect("sanitise"),
            "\"foo\" AND \"bar\""
        );
        assert_eq!(
            sanitize_match_query("a^b\"c-d_e").expect("sanitise"),
            "\"a\" AND \"b\" AND \"c\" AND \"d\" AND \"e\""
        );
        // Unbalanced quotes cannot leak a quote into MATCH.
        assert_eq!(
            sanitize_match_query("\"unbalanced").expect("sanitise"),
            "\"unbalanced\""
        );
        // Quotes alone carry no term, so the input is empty after
        // sanitising and is rejected rather than sent to MATCH.
        assert!(sanitize_match_query("\"\"\"").is_err());
    }

    #[test]
    fn reserved_words_become_literal_terms() {
        // OR / NOT / AND inside quotes are terms, never operators.
        assert_eq!(
            sanitize_match_query("(a OR b) NOT c").expect("sanitise"),
            "\"a\" AND \"or\" AND \"b\" AND \"not\" AND \"c\""
        );
        // NEAR(...) and column filters are destroyed the same way.
        assert_eq!(
            sanitize_match_query("NEAR(hello world) {name}: secret").expect("sanitise"),
            "\"near\" AND \"hello\" AND \"world\" AND \"name\" AND \"secret\""
        );
    }

    #[test]
    fn empty_and_punctuation_only_input_is_rejected() {
        assert!(sanitize_match_query("").is_err());
        assert!(sanitize_match_query("   ").is_err());
        assert!(sanitize_match_query("*** (((").is_err());
        assert_eq!(
            sanitize_match_query("")
                .expect_err("empty must fail")
                .code(),
            "validation_failed"
        );
    }

    #[test]
    fn overlong_input_is_rejected_not_truncated() {
        let long: String = std::iter::repeat_n('a', SEARCH_QUERY_MAX_CHARS + 1).collect();
        let err = sanitize_match_query(&long).expect_err("too long must fail");
        assert_eq!(err.message_key(), "search.query_too_long");
    }

    #[test]
    fn unicode_terms_survive_and_apostrophes_split() {
        assert_eq!(
            sanitize_match_query("café naïve").expect("sanitise"),
            "\"café\" AND \"naïve\""
        );
        assert_eq!(
            sanitize_match_query("don't").expect("sanitise"),
            "\"don\" AND \"t\""
        );
    }

    #[test]
    fn term_count_and_length_are_capped() {
        let many = (0..SEARCH_MAX_TERMS + 5)
            .map(|index| format!("t{index}"))
            .collect::<Vec<_>>()
            .join(" ");
        let out = sanitize_match_query(&many).expect("sanitise");
        assert_eq!(out.matches(" AND ").count() + 1, SEARCH_MAX_TERMS);
        let long_term: String = std::iter::repeat_n('x', SEARCH_MAX_TERM_CHARS + 20).collect();
        let out = sanitize_match_query(&long_term).expect("sanitise");
        assert_eq!(out, format!("\"{}\"", "x".repeat(SEARCH_MAX_TERM_CHARS)));
    }

    #[test]
    fn sanitised_output_never_contains_match_syntax() {
        // Property check over hostile inputs: the output is exactly
        // quoted alphanumeric terms joined by AND — nothing else.
        let hostile = [
            "foo*",
            "*foo",
            "^foo",
            "foo^",
            "(foo",
            "foo)",
            "\"foo",
            "foo\"",
            "-foo",
            "foo-bar",
            "{name}foo",
            "foo:bar",
            "NEAR(foo bar)",
            "foo OR bar",
            "foo AND bar",
            "foo NOT bar",
            "foo; DROP TABLE files; --",
            "foo\\bar",
            "foo/bar",
            "foo\x00bar",
        ];
        for input in hostile {
            let out = sanitize_match_query(input).expect("hostile input must sanitise");
            assert!(
                out.starts_with('"')
                    && !out.chars().any(|ch| matches!(
                        ch,
                        '*' | '^' | '(' | ')' | '-' | '{' | '}' | ':' | ';' | '\\' | '/'
                    )),
                "output for {input:?} leaked syntax: {out}"
            );
            for term in out.split(" AND ") {
                assert!(term.starts_with('"') && term.ends_with('"'));
                let inner = &term[1..term.len() - 1];
                assert!(
                    !inner.is_empty() && inner.chars().all(|ch| ch.is_alphanumeric()),
                    "term {term:?} from {input:?} is not purely alphanumeric"
                );
            }
        }
    }

    #[test]
    fn cursor_round_trips_including_a_negative_rank() {
        let cursor = SearchCursor {
            rank: -12.5,
            updated_at_ms: 1_700_000_000_000,
            id: "file-1".to_string(),
            offset: 40,
        };
        let token = cursor.encode();
        assert_eq!(SearchCursor::decode(&token).expect("decode"), cursor);
        assert!(SearchCursor::decode("!!!not-base64!!!").is_err());
        assert!(SearchCursor::decode("aGVsbG8=").is_err());
        // A token minted before the offset field existed decodes
        // with offset 0.
        let legacy = serde_json::json!({
            "r": -12.5,
            "u": 1_700_000_000_000_i64,
            "id": "file-1",
        });
        let legacy_token =
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(legacy.to_string());
        assert_eq!(
            SearchCursor::decode(&legacy_token)
                .expect("legacy decode")
                .offset,
            0
        );
    }

    #[test]
    fn search_sort_key_parses_known_keys_only() {
        assert_eq!(
            SearchSortKey::parse("relevance").expect("relevance"),
            SearchSortKey::Relevance
        );
        assert_eq!(
            SearchSortKey::parse("updated_at").expect("updated_at"),
            SearchSortKey::UpdatedAt
        );
        assert_eq!(
            SearchSortKey::parse("name").expect("name"),
            SearchSortKey::Name
        );
        assert_eq!(
            SearchSortKey::parse("created_at").expect("created_at"),
            SearchSortKey::CreatedAt
        );
        assert!(SearchSortKey::parse("rank").is_err());
        assert!(SearchSortKey::parse("").is_err());
    }
}
