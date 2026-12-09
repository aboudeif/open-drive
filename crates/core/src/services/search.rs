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
//! files, an admin sees all (doc 04 §3.9; internal user/group sharing is
//! deferred to v0.2 by FR-S6, so owner-or-admin is the complete
//! accessible set for authenticated users in the MVP). The UI never
//! enforces scope.
//!
//! `MATCH` input is sanitised before it reaches SQLite (FR-Q3): see
//! [`sanitize_match_query`]. The search query itself is never logged —
//! query terms are user content and could be sensitive (NFR-S6).

use base64::Engine;
use serde::Serialize;

use crate::config::{
    PAGE_OVERFETCH_ROWS, SEARCH_CONTENT_WEIGHT, SEARCH_EXCERPT_FALLBACK_CHARS, SEARCH_INDEXED_TRUE,
    SEARCH_MAX_TERM_CHARS, SEARCH_MAX_TERMS, SEARCH_NAME_WEIGHT, SEARCH_QUERY_MAX_CHARS,
    SEARCH_SNIPPET_ELLIPSIS, SEARCH_SNIPPET_END_MARK, SEARCH_SNIPPET_START_MARK,
    SEARCH_SNIPPET_TOKENS,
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
    /// Whether the file's extracted content is indexed (`false` means
    /// name-searchable only — extraction pending, failed, or the format
    /// is not extractable; FR-Q2).
    pub indexed: bool,
    /// BM25 score (negative; more negative is a better match).
    pub score: f64,
}

/// Opaque cursor for search pagination: the sort key of the last item
/// returned — `(rank, updated_at_ms, id)` — matching the query's
/// `ORDER BY rank ASC, updated_at_ms DESC, id DESC`. The sort key is
/// rank-first (unlike the foundation [`crate::types::Cursor`], which is
/// `created_at`-first for plain listings), so search needs its own
/// cursor type. An invalid token is a validation error and the client
/// restarts pagination from the first page (the `reset` semantics of
/// FR-E2).
#[derive(Debug, Clone, PartialEq)]
pub struct SearchCursor {
    /// BM25 rank of the last item returned.
    pub rank: f64,
    /// `updated_at` (epoch ms) of the last item returned.
    pub updated_at_ms: i64,
    /// Id of the last item returned.
    pub id: String,
}

impl SearchCursor {
    /// Encode a cursor for the wire (URL-safe base64, no padding).
    pub fn encode(&self) -> String {
        let raw = serde_json::json!({
            "r": self.rank,
            "u": self.updated_at_ms,
            "id": self.id,
        });
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw.to_string())
    }

    /// Decode a client-supplied cursor.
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
        Ok(Self {
            rank,
            updated_at_ms,
            id,
        })
    }
}

/// Sanitise raw user input into a safe FTS5 `MATCH` expression (FR-Q3).
///
/// FTS5 `MATCH` is a query language, not a plain string: raw punctuation
/// (`"`, `*`, `^`, `(`, `)`, `-`, `AND`/`OR`/`NOT`, `NEAR(...)`,
/// `{column}:`) is syntax and raises errors (or changes meaning) when
/// fed verbatim. This function makes hostile input inert by construction:
///
/// 1. Split the input into terms on anything that is not a Unicode
///    alphanumeric character. Every piece of `MATCH` syntax is a
///    separator, so no operator, quote, wildcard or column filter can
///    survive — including unbalanced quotes and `NEAR(`.
/// 2. Drop empty terms; cap the term count at [`SEARCH_MAX_TERMS`] and
///    each term's length at [`SEARCH_MAX_TERM_CHARS`].
/// 3. Emit each term as a double-quoted phrase (`"term"`) joined with
///    explicit `AND`. Inside quotes, a term that spells `AND`/`OR`/`NOT`
///    is a literal term, never an operator. A term can only contain
///    alphanumeric characters, so a `"` can never appear inside it and
///    no further escaping is needed.
///
/// The result is a conjunction of exact terms: no prefix (`*`) matching
/// and no typo tolerance, per FR-Q5. The unicode61 tokenizer applies the
/// same tokenisation on the query side as at index time, so a term the
/// sanitiser keeps is a term the index can match.
///
/// Errors: `search.query_too_long` when the raw input exceeds
/// [`SEARCH_QUERY_MAX_CHARS`]; `search.empty_query` when no term remains
/// (empty input, or input made only of punctuation).
pub fn sanitize_match_query(raw: &str) -> AppResult<String> {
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

/// First page of the search. The CTE computes rank, highlights and
/// excerpts once per matching row; the outer query only pages over it.
/// Bind order below must match the `?` order in this SQL exactly:
/// snippet marks, snippet tokens, excerpt fallback length, BM25 weights,
/// `MATCH` expression, admin flag, owner id, limit.
///
/// The `0`/`1` arguments to `highlight()`/`snippet()` are the FTS column
/// indexes (0 = `name`, 1 = `content`); the `1` in `substr(..., 1, ?)` is
/// SQLite's 1-based string position. All three are structural positions
/// in the schema, not business values.
const SEARCH_SQL: &str = "WITH ranked AS ( \
    SELECT f.id AS id, \
        f.name AS name, \
        highlight(files_fts, 0, ?, ?) AS name_highlight, \
        COALESCE(NULLIF(snippet(files_fts, 1, ?, ?, ?, ?), ''), substr(f.search_content, 1, ?)) AS excerpt, \
        f.category AS category, \
        f.detected_mime AS mime, \
        f.updated_at AS updated_at_ms, \
        f.search_indexed AS indexed, \
        bm25(files_fts, ?, ?) AS rank \
    FROM files_fts \
    JOIN files f ON f.rowid = files_fts.rowid \
    WHERE files_fts MATCH ? \
      AND f.is_deleted = 0 \
      AND (? = 1 OR f.owner_id = ?) \
) \
SELECT id, name, name_highlight, excerpt, category, mime, updated_at_ms, indexed, rank \
FROM ranked \
ORDER BY rank ASC, updated_at_ms DESC, id DESC \
LIMIT ?";

/// Later pages: the same CTE, plus a keyset predicate on the previous
/// page's last sort key. `rank` sorts ascending (more negative is
/// better, so "after" means a larger rank); `updated_at_ms` and `id`
/// sort descending (so "after" means smaller). Bind order: the CTE binds
/// first (same as [`SEARCH_SQL`]), then cursor rank (twice), cursor
/// `updated_at_ms` (twice), cursor id, limit.
const SEARCH_SQL_AFTER_CURSOR: &str = "WITH ranked AS ( \
    SELECT f.id AS id, \
        f.name AS name, \
        highlight(files_fts, 0, ?, ?) AS name_highlight, \
        COALESCE(NULLIF(snippet(files_fts, 1, ?, ?, ?, ?), ''), substr(f.search_content, 1, ?)) AS excerpt, \
        f.category AS category, \
        f.detected_mime AS mime, \
        f.updated_at AS updated_at_ms, \
        f.search_indexed AS indexed, \
        bm25(files_fts, ?, ?) AS rank \
    FROM files_fts \
    JOIN files f ON f.rowid = files_fts.rowid \
    WHERE files_fts MATCH ? \
      AND f.is_deleted = 0 \
      AND (? = 1 OR f.owner_id = ?) \
) \
SELECT id, name, name_highlight, excerpt, category, mime, updated_at_ms, indexed, rank \
FROM ranked \
WHERE rank > ? \
   OR (rank = ? AND (updated_at_ms < ? OR (updated_at_ms = ? AND id < ?))) \
ORDER BY rank ASC, updated_at_ms DESC, id DESC \
LIMIT ?";

/// A row of the search query, before mapping to [`SearchHit`].
#[derive(Debug, sqlx::FromRow)]
struct SearchHitRow {
    id: String,
    name: String,
    name_highlight: Option<String>,
    excerpt: Option<String>,
    category: String,
    mime: Option<String>,
    updated_at_ms: i64,
    indexed: i64,
    rank: f64,
}

/// The partially-bound form of the ranked query: the CTE binds are
/// shared by both page shapes, so they live in one helper.
type RankedQuery<'q> =
    sqlx::query::QueryAs<'q, sqlx::Sqlite, SearchHitRow, sqlx::sqlite::SqliteArguments>;

/// Bind the CTE parameters (snippet marks/tokens, excerpt fallback,
/// BM25 weights, `MATCH` expression, access scope) in SQL order.
/// `sql` is `&'static str` because sqlx 0.9's `query_as` takes
/// `impl SqlSafeStr`, which is only implemented for `&'static str`
/// (and `AssertSqlSafe`); a borrowed `&str` would require `'static`.
/// Both callers pass the `SEARCH_SQL*` constants, so this costs nothing.
fn ranked_query<'q>(sql: &'static str, actor: &'q Actor, match_expr: &'q str) -> RankedQuery<'q> {
    sqlx::query_as(sql)
        .bind(SEARCH_SNIPPET_START_MARK)
        .bind(SEARCH_SNIPPET_END_MARK)
        .bind(SEARCH_SNIPPET_START_MARK)
        .bind(SEARCH_SNIPPET_END_MARK)
        .bind(SEARCH_SNIPPET_ELLIPSIS)
        .bind(SEARCH_SNIPPET_TOKENS)
        .bind(SEARCH_EXCERPT_FALLBACK_CHARS)
        .bind(SEARCH_NAME_WEIGHT)
        .bind(SEARCH_CONTENT_WEIGHT)
        .bind(match_expr)
        .bind(i64::from(actor.is_admin))
        .bind(&actor.user_id)
}

/// Search the caller's accessible files (FR-Q1–Q4).
///
/// `page_size` is the caller's requested size, already resolved through
/// [`crate::types::PageParams::page_size`] (default 100, clamped to
/// 1000, FR-F8). Returns the page of hits and the cursor for the next
/// page (`None` when the end is reached). One extra row is fetched
/// internally to detect a next page; it is never returned.
pub async fn search_files(
    db: &Db,
    actor: &Actor,
    raw_query: &str,
    page_size: u32,
    cursor: Option<SearchCursor>,
) -> AppResult<(Vec<SearchHit>, Option<SearchCursor>)> {
    let match_expr = sanitize_match_query(raw_query)?;
    let limit = i64::from(page_size) + PAGE_OVERFETCH_ROWS;
    let rows: Vec<SearchHitRow> = match &cursor {
        None => {
            ranked_query(SEARCH_SQL, actor, &match_expr)
                .bind(limit)
                .fetch_all(db.pool())
                .await?
        }
        Some(cursor) => {
            ranked_query(SEARCH_SQL_AFTER_CURSOR, actor, &match_expr)
                .bind(cursor.rank)
                .bind(cursor.rank)
                .bind(cursor.updated_at_ms)
                .bind(cursor.updated_at_ms)
                .bind(&cursor.id)
                .bind(limit)
                .fetch_all(db.pool())
                .await?
        }
    };
    let mut hits: Vec<SearchHit> = rows
        .into_iter()
        .map(|row| SearchHit {
            name_highlight: row.name_highlight.unwrap_or_else(|| row.name.clone()),
            excerpt: row.excerpt.unwrap_or_default(),
            indexed: row.indexed == SEARCH_INDEXED_TRUE,
            score: row.rank,
            id: row.id,
            name: row.name,
            category: row.category,
            mime: row.mime,
            updated_at_ms: row.updated_at_ms,
        })
        .collect();
    let next_cursor = if hits.len() > page_size as usize {
        // Drop the overfetch probe row, then cursor from the last row
        // of the page actually returned: the keyset predicate resumes
        // strictly AFTER the cursor, so cursoring from the probe row
        // would skip one result on every page after the first (every
        // other paginated service cursors from `last()` of the
        // returned page; search was the only one using the probe row).
        hits.pop();
        hits.last().map(|last| SearchCursor {
            rank: last.score,
            updated_at_ms: last.updated_at_ms,
            id: last.id.clone(),
        })
    } else {
        None
    };
    Ok((hits, next_cursor))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{SEARCH_CONTENT_WEIGHT, SEARCH_NAME_WEIGHT};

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
        };
        let token = cursor.encode();
        assert_eq!(SearchCursor::decode(&token).expect("decode"), cursor);
        assert!(SearchCursor::decode("!!!not-base64!!!").is_err());
        assert!(SearchCursor::decode("aGVsbG8=").is_err());
    }
}
