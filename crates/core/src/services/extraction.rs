//! Background text extraction (doc 02 FR-Q2, doc 03 §2.8, doc 04 §3.9).
//!
//! After an upload completes, Stream 3 enqueues one `extract_text` job
//! per file with payload `{file_id, version_id, blob_hash}` (see
//! `finalize_upload` in the files service). This module owns the job's
//! work; Stream 4 owns the dispatch (its `job_handlers.rs` calls
//! [`handle_extract_job`] — see the `search-job-handlers-patch.md`
//! snippet). Extraction runs in a background job, never on the request
//! path (NFR-P3), and CPU-heavy parsing runs via [`run_blocking`] so it
//! never blocks the async runtime (FR-C8).
//!
//! Failure contract (FR-Q2): an unreadable or unsupported document MUST
//! NOT fail the upload (which already succeeded) and MUST NOT fail the
//! job repeatedly. A per-document failure leaves the file's name
//! searchable and sets the "not indexed" flag (`files.search_indexed =
//! 0`, `files.search_content` stays empty); [`handle_extract_text`]
//! returns `Ok` in that case. Only infrastructure failures (database or
//! blob-store errors, a missing blob) return `Err`, so the job queue
//! retries those. A superseded version (the file has a newer
//! `current_version_id` than the job's `version_id`) or a deleted file
//! is a no-op success — the job's work is stale, not failed.
//!
//! Formats (FR-Q2): txt/md/csv/json/html/pdf/docx/xlsx/pptx. Legacy
//! binary `.doc`/`.xls`/`.ppt` and OCR are out of scope (FR-Q5). PDF
//! text comes from `pdf-extract` (one function, plain text out — chosen
//! over `lopdf`, which is a low-level object model and would need the
//! text operators walked by hand; see the crate choice in the Stream 6
//! report). `pdf-extract` can panic on documents whose fonts use an
//! encoding it does not map, so every PDF call is fenced with
//! `catch_unwind` and a panic is treated as an ordinary extraction
//! failure. OOXML (docx/xlsx/pptx) is a zip of XML parts, read with
//! `zip` + `quick-xml`; each entry's declared size is checked before
//! reading so a zip bomb cannot expand past the input cap.
//!
//! Caps (named constants in `config.rs`, FR-Q2):
//! [`TEXT_EXTRACT_INPUT_MAX_BYTES`] bounds the bytes read per file;
//! [`TEXT_EXTRACT_CHARS_MAX`] bounds the text stored per file.
//!
//! Format data lives in `data/extraction-formats.json`, loaded once by
//! [`format_rules`] (NFR-C5: data, never an inline lookup in a
//! handler). Detection prefers the stored `detected_mime` (magic bytes,
//! set once at upload) and falls back to the file-name extension.

use std::io::Read;
use std::sync::{Arc, OnceLock};

use futures::StreamExt;
use serde::Deserialize;

use crate::config::{
    SEARCH_INDEXED_FALSE, SEARCH_INDEXED_TRUE, SEARCH_OOXML_MAX_ENTRIES, TEXT_EXTRACT_CHARS_MAX,
    TEXT_EXTRACT_INPUT_MAX_BYTES,
};
use crate::db::{Db, now_epoch_ms};
use crate::error::{AppError, AppResult};
use crate::jobs::{Job, run_blocking};
use crate::storage::BlobStore;

/// Payload of an `extract_text` job, as enqueued by Stream 3
/// (`finalize_upload`): the file, the version whose bytes to read, and
/// the content-addressed blob hash.
#[derive(Debug, Clone, Deserialize)]
pub struct ExtractPayload {
    /// File id.
    pub file_id: String,
    /// Version id whose blob holds the bytes to extract.
    pub version_id: String,
    /// BLAKE3 hash of the blob to read.
    pub blob_hash: String,
}

/// What the extraction job needs: the database and the blob store.
/// Stream 4 builds this once and hands it to the dispatch arm.
#[derive(Clone)]
pub struct ExtractCtx {
    /// SQLite pool handle.
    pub db: Db,
    /// Blob store (any implementation behind the trait; the server
    /// passes its `LocalBlobStore` wrapped in an `Arc`).
    pub blobs: Arc<dyn BlobStore>,
}

/// Why extraction produced no text. Internal only: callers map every
/// variant to the "not indexed" flag, never to a client-visible error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtractError {
    /// Input (or one OOXML part) exceeds the input cap — a
    /// decompression-bomb guard, not a corrupt file.
    TooLarge,
    /// The bytes are not a readable document of the claimed format
    /// (corrupt, encrypted, or an unsupported encoding).
    Corrupt,
}

impl std::fmt::Display for ExtractError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooLarge => f.write_str("input exceeds the extraction size cap"),
            Self::Corrupt => f.write_str("unreadable document"),
        }
    }
}

impl std::error::Error for ExtractError {}

// ---------------------------------------------------------------------------
// Format table (NFR-C5: data file, not an inline table)
// ---------------------------------------------------------------------------

/// The formats data file, embedded at compile time (NFR-C5).
const FORMATS_JSON: &str = include_str!("../../data/extraction-formats.json");

/// Version of the formats data file this code understands.
const FORMATS_FILE_VERSION: u32 = 1;

/// One row of the format table, as stored in the data file.
#[derive(Debug, Deserialize)]
struct FormatEntry {
    mime: String,
    extensions: Vec<String>,
    kind: String,
}

/// The parsed formats data file.
#[derive(Debug, Deserialize)]
struct FormatsFile {
    version: u32,
    formats: Vec<FormatEntry>,
}

/// One row of the format table: the magic-detected MIME, the file-name
/// extensions that map to it, and the extractor.
struct FormatRule {
    mime: String,
    extensions: Vec<String>,
    kind: ExtractorKind,
}

/// Map a data-file kind string to its extractor. Unknown kinds are a
/// data defect, caught at startup by [`format_rules`].
fn format_kind(value: &str) -> Option<ExtractorKind> {
    match value {
        "plain_text" => Some(ExtractorKind::PlainText),
        "html" => Some(ExtractorKind::Html),
        "pdf" => Some(ExtractorKind::Pdf),
        "ooxml_docx" => Some(ExtractorKind::Ooxml(OoxmlKind::Docx)),
        "ooxml_xlsx" => Some(ExtractorKind::Ooxml(OoxmlKind::Xlsx)),
        "ooxml_pptx" => Some(ExtractorKind::Ooxml(OoxmlKind::Pptx)),
        _ => None,
    }
}

/// Format → extractor mapping (FR-Q2), loaded once from the data file.
/// MIME wins over extension: a `.docx` that is really a zip of
/// something else is classified by its detected MIME, and an OOXML file
/// misdetected as generic `application/zip` is still caught by its
/// extension.
fn format_rules() -> &'static [FormatRule] {
    static RULES: OnceLock<Vec<FormatRule>> = OnceLock::new();
    RULES.get_or_init(|| {
        let file: FormatsFile =
            serde_json::from_str(FORMATS_JSON).expect("extraction formats file must be valid JSON");
        assert_eq!(
            file.version, FORMATS_FILE_VERSION,
            "extraction formats file version mismatch"
        );
        file.formats
            .into_iter()
            .map(|entry| {
                let kind = format_kind(&entry.kind)
                    .expect("extraction formats file must use a known kind");
                FormatRule {
                    mime: entry.mime,
                    extensions: entry.extensions,
                    kind,
                }
            })
            .collect()
    })
}

/// Pick the extractor for a file: detected MIME first, then the
/// file-name extension, then any `text/*` MIME as plain text.
/// `None` means "not extractable in the MVP" (images, audio, archives…):
/// the file stays name-searchable only.
pub fn extractor_for(detected_mime: Option<&str>, file_name: &str) -> Option<ExtractorKind> {
    if let Some(mime) = detected_mime {
        let mime = mime.trim().to_ascii_lowercase();
        if let Some(rule) = format_rules().iter().find(|rule| rule.mime == mime) {
            return Some(rule.kind);
        }
        if mime.starts_with("text/") {
            return Some(ExtractorKind::PlainText);
        }
    }
    let extension = file_name
        .rsplit_once('.')
        .map(|(_, extension)| extension.to_ascii_lowercase())?;
    format_rules()
        .iter()
        .find(|rule| rule.extensions.iter().any(|ext| ext == &extension))
        .map(|rule| rule.kind)
}

/// How a format's text is extracted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtractorKind {
    /// Plain text as-is (txt/md/csv/json/logs and any `text/*` MIME).
    PlainText,
    /// HTML: tags stripped, entities unescaped.
    Html,
    /// PDF via `pdf-extract`.
    Pdf,
    /// OOXML zip of XML parts (docx/xlsx/pptx).
    Ooxml(OoxmlKind),
}

/// Which OOXML family a file belongs to (decides which zip parts to read).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OoxmlKind {
    /// Word document (`word/document.xml`).
    Docx,
    /// Spreadsheet (`xl/sharedStrings.xml` + `xl/worksheets/*.xml`).
    Xlsx,
    /// Presentation (`ppt/slides/*.xml`).
    Pptx,
}

// ---------------------------------------------------------------------------
// Pure extraction (unit-testable; no I/O)
// ---------------------------------------------------------------------------

/// Extract indexable text from in-memory bytes.
///
/// Returns `Ok(None)` for formats the MVP does not extract (the file
/// stays name-searchable only) and `Err` for unreadable documents; both
/// cases are mapped to the "not indexed" flag by the caller, never to a
/// failed upload or a failed job. The returned text is already truncated
/// to [`TEXT_EXTRACT_CHARS_MAX`].
pub fn extract_bytes(
    bytes: &[u8],
    detected_mime: Option<&str>,
    file_name: &str,
) -> Result<Option<String>, ExtractError> {
    let Some(kind) = extractor_for(detected_mime, file_name) else {
        return Ok(None);
    };
    if bytes.len() as u64 > TEXT_EXTRACT_INPUT_MAX_BYTES {
        return Err(ExtractError::TooLarge);
    }
    let text = match kind {
        ExtractorKind::PlainText => String::from_utf8_lossy(bytes).into_owned(),
        ExtractorKind::Html => strip_html(&String::from_utf8_lossy(bytes)),
        ExtractorKind::Pdf => extract_pdf(bytes)?,
        ExtractorKind::Ooxml(ooxml) => extract_ooxml(bytes, ooxml)?,
    };
    Ok(Some(truncate_to_chars(&text, TEXT_EXTRACT_CHARS_MAX)))
}

/// Truncate to at most `max_chars` characters, on a character boundary.
/// Returns the input unchanged when it already fits.
pub fn truncate_to_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        text.to_string()
    } else {
        text.chars().take(max_chars).collect()
    }
}

/// Maximum characters scanned ahead for the `;` of an HTML entity
/// reference (`&#x1F600;` is 8 characters; 10 leaves room).
const HTML_ENTITY_MAX_LEN: usize = 10;

/// Named HTML entities recognised when stripping tags. Only the five
/// entities that occur in practice plus non-breaking space; anything
/// else is left verbatim rather than guessed.
const HTML_NAMED_ENTITIES: &[(&str, char)] = &[
    ("amp", '&'),
    ("lt", '<'),
    ("gt", '>'),
    ("quot", '"'),
    ("apos", '\''),
    ("nbsp", '\u{00A0}'),
];

/// Strip HTML tags (best-effort state machine: text between `<` and `>`
/// is dropped, a space is left where a tag was so words do not run
/// together) and unescape entities.
fn strip_html(html: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for ch in html.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => {
                in_tag = false;
                out.push(' ');
            }
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    unescape_html_entities(&out)
}

/// Unescape `&amp;`/`&lt;`/`&gt;`/`&quot;`/`&apos;`/`&nbsp;` and numeric
/// references (`&#65;`, `&#x41;`). Unknown or malformed references are
/// left verbatim.
fn unescape_html_entities(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp + 1..];
        let Some(semi) = rest.find(';') else {
            out.push('&');
            break;
        };
        if semi > HTML_ENTITY_MAX_LEN {
            out.push('&');
            continue;
        }
        let entity = &rest[..semi];
        if let Some((_, replacement)) = HTML_NAMED_ENTITIES.iter().find(|(name, _)| *name == entity)
        {
            out.push(*replacement);
        } else if let Some(number) = entity
            .strip_prefix("#x")
            .or_else(|| entity.strip_prefix("#X"))
        {
            if let Ok(code) = u32::from_str_radix(number, 16) {
                out.push(char::from_u32(code).unwrap_or('\u{FFFD}'));
            } else {
                out.push('&');
                out.push_str(entity);
                out.push(';');
            }
        } else if let Some(number) = entity.strip_prefix('#') {
            if let Ok(code) = number.parse::<u32>() {
                out.push(char::from_u32(code).unwrap_or('\u{FFFD}'));
            } else {
                out.push('&');
                out.push_str(entity);
                out.push(';');
            }
        } else {
            out.push('&');
            out.push_str(entity);
            out.push(';');
        }
        rest = &rest[semi + 1..];
    }
    out.push_str(rest);
    out
}

/// Extract a PDF's text with `pdf-extract`. The call is fenced with
/// `catch_unwind`: the crate panics on documents whose fonts use an
/// encoding it does not map (e.g. `GBK-EUC-H`), and a panic in a
/// background job must degrade to "not indexed", never crash the worker.
fn extract_pdf(bytes: &[u8]) -> Result<String, ExtractError> {
    let owned = bytes.to_vec();
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        pdf_extract::extract_text_from_mem(&owned)
    }));
    match outcome {
        Ok(Ok(text)) => Ok(text),
        Ok(Err(_)) | Err(_) => Err(ExtractError::Corrupt),
    }
}

/// OOXML part names (data, not logic).
const OOXML_DOCX_DOCUMENT_PART: &str = "word/document.xml";
const OOXML_XLSX_SHARED_STRINGS_PART: &str = "xl/sharedStrings.xml";
const OOXML_XLSX_SHEET_PREFIX: &str = "xl/worksheets/";
const OOXML_PPTX_SLIDE_PREFIX: &str = "ppt/slides/";
const OOXML_XML_SUFFIX: &str = ".xml";

/// Whether a zip entry holds extractable text for this OOXML family.
fn is_wanted_part(kind: OoxmlKind, name: &str) -> bool {
    match kind {
        OoxmlKind::Docx => name == OOXML_DOCX_DOCUMENT_PART,
        OoxmlKind::Xlsx => {
            name == OOXML_XLSX_SHARED_STRINGS_PART
                || (name.starts_with(OOXML_XLSX_SHEET_PREFIX) && name.ends_with(OOXML_XML_SUFFIX))
        }
        OoxmlKind::Pptx => {
            name.starts_with(OOXML_PPTX_SLIDE_PREFIX) && name.ends_with(OOXML_XML_SUFFIX)
        }
    }
}

/// Extract text from an OOXML file: open the zip, read only the parts
/// that carry text, and collect their XML text nodes. Each entry's
/// declared uncompressed size is checked before reading, and the total
/// bytes read are capped, so a zip bomb cannot expand past
/// [`TEXT_EXTRACT_INPUT_MAX_BYTES`].
fn extract_ooxml(bytes: &[u8], kind: OoxmlKind) -> Result<String, ExtractError> {
    let cursor = std::io::Cursor::new(bytes);
    let mut archive = zip::ZipArchive::new(cursor).map_err(|_| ExtractError::Corrupt)?;
    if archive.len() > SEARCH_OOXML_MAX_ENTRIES {
        return Err(ExtractError::TooLarge);
    }
    let mut part_names: Vec<String> = Vec::new();
    for index in 0..archive.len() {
        // zip 9.4.1 `name_for_index` returns
        // `Option<Result<Cow<str>, ZipError>>`: `None` for an
        // out-of-range index, `Err` for an unreadable name. Both map
        // to `ExtractError::Corrupt` (verified from the round-3 and
        // round-4 compiler errors — the two halves of this call each
        // failed alone, so both unwraps are needed).
        let name = archive
            .name_for_index(index)
            .ok_or(ExtractError::Corrupt)?
            .map_err(|_| ExtractError::Corrupt)?;
        if is_wanted_part(kind, &name) {
            part_names.push(name.into_owned());
        }
    }
    let mut text = String::new();
    let mut read_total: u64 = 0;
    for name in part_names {
        let mut entry = archive.by_name(&name).map_err(|_| ExtractError::Corrupt)?;
        if entry.size() > TEXT_EXTRACT_INPUT_MAX_BYTES {
            return Err(ExtractError::TooLarge);
        }
        let mut xml_bytes = Vec::new();
        entry
            .read_to_end(&mut xml_bytes)
            .map_err(|_| ExtractError::Corrupt)?;
        read_total += xml_bytes.len() as u64;
        if read_total > TEXT_EXTRACT_INPUT_MAX_BYTES {
            return Err(ExtractError::TooLarge);
        }
        let xml = String::from_utf8_lossy(&xml_bytes);
        let part_text = xml_text_nodes(&xml).map_err(|_| ExtractError::Corrupt)?;
        if !part_text.is_empty() {
            if !text.is_empty() {
                text.push(' ');
            }
            text.push_str(&part_text);
        }
        if text.chars().count() > TEXT_EXTRACT_CHARS_MAX {
            break;
        }
    }
    Ok(text)
}

/// Collect the text nodes of an XML document, joined with spaces, with
/// entities unescaped. Malformed XML is an extraction failure (the
/// document is corrupt), not a partial result.
///
/// Two quick-xml 0.42 facts this relies on: `BytesText::xml10_content`
/// only normalises line endings — the stored content stays escaped, so
/// entities are resolved here with `quick_xml::escape::unescape`
/// (the old `BytesText::unescape` method is gone); and the streaming
/// reader never checks tag balance, so open elements are tracked on a
/// stack and EOF with an unclosed element (or a mismatched end tag) is
/// an error.
fn xml_text_nodes(xml: &str) -> Result<String, quick_xml::Error> {
    use quick_xml::errors::IllFormedError;
    use quick_xml::events::Event;
    use quick_xml::reader::Reader;
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);
    let mut buf = Vec::new();
    let mut out = String::new();
    let mut open: Vec<String> = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(event)) => {
                open.push(event.name().into_inner().to_owned());
            }
            Ok(Event::End(event)) => {
                let name = event.name().into_inner();
                match open.pop() {
                    Some(open_name) if open_name == name => {}
                    _ => {
                        return Err(IllFormedError::UnmatchedEndTag(name.to_owned()).into());
                    }
                }
            }
            Ok(Event::Text(event)) => {
                let content = event.xml10_content();
                let text = quick_xml::escape::unescape(&content)?;
                if !text.is_empty() {
                    if !out.is_empty() {
                        out.push(' ');
                    }
                    out.push_str(&text);
                }
            }
            Ok(Event::GeneralRef(reference)) => {
                let reference: &str = reference.as_ref();
                let encoded = format!("&{reference};");
                let text = quick_xml::escape::unescape(&encoded)?;
                if !text.is_empty() {
                    if !out.is_empty() {
                        out.push(' ');
                    }
                    out.push_str(&text);
                }
            }
            Ok(Event::Eof) => {
                if let Some(unclosed) = open.pop() {
                    return Err(IllFormedError::MissingEndTag(unclosed).into());
                }
                break;
            }
            Err(err) => return Err(err),
            _ => {}
        }
        buf.clear();
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Job handler (async; database + blob store)
// ---------------------------------------------------------------------------

/// Outcome of one blocking extraction attempt, for the handler below.
enum Attempt {
    /// Indexable text was extracted.
    Text(String),
    /// Nothing indexable (unsupported format, or the document failed to
    /// extract): the file stays name-searchable only.
    NotIndexed,
}

/// What [`read_blob_capped`] found.
enum BlobRead {
    /// The blob's bytes, within the input cap.
    Bytes(Vec<u8>),
    /// The blob would expand past the input cap.
    TooLarge,
    /// No blob exists for the hash (a data defect: the job retries).
    Missing,
}

/// Stream a blob's bytes with the input cap applied while reading, so a
/// blob larger than the cap is never buffered whole (NFR-P2).
async fn read_blob_capped(blobs: &Arc<dyn BlobStore>, hash: &str) -> AppResult<BlobRead> {
    let Some(mut stream) = blobs.get(hash).await? else {
        return Ok(BlobRead::Missing);
    };
    let mut out = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        if out.len() as u64 + chunk.len() as u64 > TEXT_EXTRACT_INPUT_MAX_BYTES {
            return Ok(BlobRead::TooLarge);
        }
        out.extend_from_slice(&chunk);
    }
    Ok(BlobRead::Bytes(out))
}

/// A row of the `files` table, as the handler needs it.
#[derive(Debug, sqlx::FromRow)]
struct FileRow {
    name: String,
    detected_mime: Option<String>,
    current_version_id: Option<String>,
}

/// Mark a file "not indexed": its name stays searchable through the
/// trigger-synced FTS row, its content is empty, and `extracted_at`
/// stays unset (pending and failed are both "not indexed yet" in the
/// foundation schema — the job's own status distinguishes them).
async fn mark_not_indexed(db: &Db, file_id: &str) -> AppResult<()> {
    sqlx::query("UPDATE files SET search_content = '', search_indexed = ? WHERE id = ?")
        .bind(SEARCH_INDEXED_FALSE)
        .bind(file_id)
        .execute(db.pool())
        .await?;
    Ok(())
}

/// Run one `extract_text` job from its queued payload (FR-Q2). This is
/// the function Stream 4's dispatch arm calls (see
/// `search-job-handlers-patch.md`): it parses the job payload and
/// delegates to [`handle_extract_text`].
pub async fn handle_extract_job(ctx: &ExtractCtx, job: &Job) -> AppResult<()> {
    let payload: ExtractPayload = serde_json::from_value(job.payload.clone())
        .map_err(|_| AppError::validation_failed("job.invalid_payload"))?;
    handle_extract_text(ctx, &payload).await
}

/// Extract one file's text and store it for the FTS index.
///
/// Steps: load the file (missing file = no-op success); skip a
/// superseded version; skip an over-cap file; stream the blob (missing
/// blob = infrastructure error, the job retries); extract on the
/// blocking pool; store the text (`search_indexed = 1`,
/// `extracted_at` = now — the `UPDATE OF search_content` trigger syncs
/// the FTS row) or mark the file not indexed. A per-document failure is
/// logged with the file id only — never with file content (NFR-S6) —
/// and returns `Ok`.
pub async fn handle_extract_text(ctx: &ExtractCtx, payload: &ExtractPayload) -> AppResult<()> {
    let file: Option<FileRow> =
        sqlx::query_as("SELECT name, detected_mime, current_version_id FROM files WHERE id = ?")
            .bind(&payload.file_id)
            .fetch_optional(ctx.db.pool())
            .await?;
    let Some(file) = file else {
        return Ok(());
    };
    if file.current_version_id.as_deref() != Some(payload.version_id.as_str()) {
        return Ok(());
    }
    let size: Option<i64> = sqlx::query_scalar("SELECT size_bytes FROM versions WHERE id = ?")
        .bind(&payload.version_id)
        .fetch_optional(ctx.db.pool())
        .await?;
    let Some(size) = size else {
        return Ok(());
    };
    if size < 0 || size as u64 > TEXT_EXTRACT_INPUT_MAX_BYTES {
        mark_not_indexed(&ctx.db, &payload.file_id).await?;
        return Ok(());
    }
    let bytes = match read_blob_capped(&ctx.blobs, &payload.blob_hash).await? {
        BlobRead::Bytes(bytes) => bytes,
        BlobRead::TooLarge => {
            mark_not_indexed(&ctx.db, &payload.file_id).await?;
            return Ok(());
        }
        BlobRead::Missing => return Err(AppError::Internal),
    };
    let name = file.name.clone();
    let mime = file.detected_mime.clone();
    let file_id = payload.file_id.clone();
    let attempt = run_blocking(move || {
        Ok::<Attempt, AppError>(match extract_bytes(&bytes, mime.as_deref(), &name) {
            Ok(Some(text)) => Attempt::Text(text),
            Ok(None) => Attempt::NotIndexed,
            Err(err) => {
                tracing::warn!(file_id = %file_id, error = ?err, "text extraction failed; file stays name-searchable");
                Attempt::NotIndexed
            }
        })
    })
    .await?;
    match attempt {
        Attempt::Text(text) => {
            // Logged at info (like the prune/gc maintenance jobs): a
            // silent success here is indistinguishable from a job that
            // never ran, which hid a content-search failure in e2e.
            tracing::info!(
                file_id = %payload.file_id,
                chars = text.chars().count(),
                "text extraction indexed file"
            );
            sqlx::query(
                "UPDATE files SET search_content = ?, search_indexed = ?, extracted_at = ? WHERE id = ?",
            )
            .bind(text)
            .bind(SEARCH_INDEXED_TRUE)
            .bind(now_epoch_ms())
            .bind(&payload.file_id)
            .execute(ctx.db.pool())
            .await?;
        }
        Attempt::NotIndexed => {
            tracing::info!(
                file_id = %payload.file_id,
                "text extraction: no extractor for file, stays name-searchable"
            );
            mark_not_indexed(&ctx.db, &payload.file_id).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::TEXT_EXTRACT_CHARS_MAX;

    /// Build a minimal OOXML file in memory: a zip with one XML part.
    fn ooxml_bytes(part_name: &str, xml: &str) -> Vec<u8> {
        use std::io::Write;
        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        writer
            .start_file(part_name, zip::write::SimpleFileOptions::default())
            .expect("start zip entry");
        writer.write_all(xml.as_bytes()).expect("write xml part");
        writer.finish().expect("finish zip").into_inner()
    }

    /// Build a minimal valid PDF holding one line of text, computing the
    /// xref offsets at runtime so the file parses. Only plain words are
    /// used (no parentheses/backslashes, which would need escaping).
    fn minimal_pdf(text: &str) -> Vec<u8> {
        let safe: String = text
            .chars()
            .map(|ch| {
                if matches!(ch, '(' | ')' | '\\') {
                    ' '
                } else {
                    ch
                }
            })
            .collect();
        let content = format!("BT /F1 24 Tf 100 700 Td ({safe}) Tj ET");
        let objects: Vec<Vec<u8>> = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>".to_vec(),
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_vec(),
            format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()).into_bytes(),
        ];
        let mut pdf = Vec::new();
        pdf.extend_from_slice(b"%PDF-1.4\n");
        let mut offsets: Vec<usize> = Vec::new();
        for (index, object) in objects.iter().enumerate() {
            offsets.push(pdf.len());
            pdf.extend_from_slice(format!("{} 0 obj\n", index + 1).as_bytes());
            pdf.extend_from_slice(object);
            pdf.extend_from_slice(b"\nendobj\n");
        }
        let xref_pos = pdf.len();
        pdf.extend_from_slice(b"xref\n0 6\n0000000000 65535 f \n");
        for offset in &offsets {
            pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        pdf.extend_from_slice(b"trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n");
        pdf.extend_from_slice(format!("{xref_pos}\n%%EOF\n").as_bytes());
        pdf
    }

    #[test]
    fn plain_text_is_returned_verbatim_and_invalid_utf8_is_lossy() {
        let text = extract_bytes(b"hello searchable world", Some("text/plain"), "notes.txt")
            .expect("extract")
            .expect("text");
        assert!(text.contains("hello searchable world"));
        let lossy = extract_bytes(b"a\xffb", Some("text/plain"), "notes.txt")
            .expect("extract")
            .expect("text");
        assert!(lossy.contains('\u{FFFD}'));
    }

    #[test]
    fn mime_wins_over_extension_and_extension_is_the_fallback() {
        // MIME says PDF, name says .txt: the PDF path is attempted and
        // the garbage bytes fail as corrupt (not as plain text).
        assert_eq!(
            extract_bytes(b"not a pdf", Some("application/pdf"), "notes.txt")
                .expect_err("garbage pdf must fail"),
            ExtractError::Corrupt
        );
        // No MIME: the extension decides.
        let text = extract_bytes(b"markdown body", None, "notes.md")
            .expect("extract")
            .expect("text");
        assert!(text.contains("markdown body"));
        // Unknown MIME + unknown extension: not extractable, not an error.
        assert_eq!(
            extract_bytes(b"GIF89a", Some("image/gif"), "photo.gif").expect("extract"),
            None
        );
    }

    #[test]
    fn html_tags_are_stripped_and_entities_unescaped() {
        let text = extract_bytes(
            b"<html><body><h1>Title &amp; more</h1><p>caf\xc3\xa9 &#65;&#x42;</p></body></html>",
            Some("text/html"),
            "page.html",
        )
        .expect("extract")
        .expect("text");
        assert!(text.contains("Title & more"));
        assert!(text.contains("café AB"));
        assert!(!text.contains('<'));
    }

    #[test]
    fn docx_text_comes_from_word_document_xml() {
        let bytes = ooxml_bytes(
            "word/document.xml",
            "<w:document xmlns:w=\"urn:x\"><w:body><w:p><w:r><w:t>Hello</w:t></w:r>\
             <w:r><w:t>searchable</w:t></w:r></w:p></w:body></w:document>",
        );
        let text = extract_bytes(
            &bytes,
            Some("application/vnd.openxmlformats-officedocument.wordprocessingml.document"),
            "report.docx",
        )
        .expect("extract")
        .expect("text");
        assert!(text.contains("Hello"));
        assert!(text.contains("searchable"));
    }

    #[test]
    fn xlsx_text_comes_from_shared_strings_and_sheets() {
        let bytes = {
            use std::io::Write;
            let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
            writer
                .start_file(
                    "xl/sharedStrings.xml",
                    zip::write::SimpleFileOptions::default(),
                )
                .expect("start entry");
            writer
                .write_all(b"<sst><si><t>Revenue</t></si><si><t>Q1 total</t></si></sst>")
                .expect("write part");
            writer
                .start_file(
                    "xl/worksheets/sheet1.xml",
                    zip::write::SimpleFileOptions::default(),
                )
                .expect("start entry");
            writer
                .write_all(
                    b"<worksheet><sheetData><row><c><v>42</v></c></row></sheetData></worksheet>",
                )
                .expect("write part");
            writer.finish().expect("finish zip").into_inner()
        };
        let text = extract_bytes(
            &bytes,
            Some("application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"),
            "budget.xlsx",
        )
        .expect("extract")
        .expect("text");
        assert!(text.contains("Revenue"));
        assert!(text.contains("Q1 total"));
        assert!(text.contains("42"));
    }

    #[test]
    fn pptx_text_comes_from_slides() {
        let bytes = ooxml_bytes(
            "ppt/slides/slide1.xml",
            "<p:sld xmlns:p=\"urn:x\" xmlns:a=\"urn:y\"><p:txBody><a:p><a:r>\
             <a:t>Quarterly review</a:t></a:r></a:p></p:txBody></p:sld>",
        );
        let text = extract_bytes(
            &bytes,
            Some("application/vnd.openxmlformats-officedocument.presentationml.presentation"),
            "deck.pptx",
        )
        .expect("extract")
        .expect("text");
        assert!(text.contains("Quarterly review"));
    }

    #[test]
    fn corrupt_zip_and_garbage_pdf_fail_without_panicking() {
        assert_eq!(
            extract_bytes(
                b"not a zip at all",
                Some("application/vnd.openxmlformats-officedocument.wordprocessingml.document"),
                "report.docx"
            )
            .expect_err("corrupt zip must fail"),
            ExtractError::Corrupt
        );
        // Garbage that is not a PDF at all: an error, never a panic and
        // never a partial success.
        assert_eq!(
            extract_bytes(b"%PDF- garbage", Some("application/pdf"), "broken.pdf")
                .expect_err("garbage pdf must fail"),
            ExtractError::Corrupt
        );
    }

    #[test]
    fn minimal_pdf_extracts_its_text() {
        let bytes = minimal_pdf("Hello search world");
        let text = extract_bytes(&bytes, Some("application/pdf"), "hello.pdf")
            .expect("extract")
            .expect("text");
        assert!(
            text.contains("Hello search world"),
            "extracted PDF text was: {text:?}"
        );
    }

    #[test]
    fn over_cap_input_is_too_large_and_text_is_truncated() {
        let big = vec![b'a'; TEXT_EXTRACT_INPUT_MAX_BYTES as usize + 1];
        assert_eq!(
            extract_bytes(&big, Some("text/plain"), "big.txt").expect_err("over-cap must fail"),
            ExtractError::TooLarge
        );
        let long = "word ".repeat(TEXT_EXTRACT_CHARS_MAX);
        let truncated = truncate_to_chars(&long, TEXT_EXTRACT_CHARS_MAX);
        assert_eq!(truncated.chars().count(), TEXT_EXTRACT_CHARS_MAX);
        assert_eq!(truncate_to_chars("short", TEXT_EXTRACT_CHARS_MAX), "short");
    }

    #[test]
    fn entities_cover_named_decimal_and_hex_forms() {
        assert_eq!(unescape_html_entities("a &amp; b"), "a & b");
        assert_eq!(unescape_html_entities("&#65;&#x42;&#X43;"), "ABC");
        assert_eq!(unescape_html_entities("&bogus; stays"), "&bogus; stays");
        assert_eq!(unescape_html_entities("trailing &"), "trailing &");
    }

    #[test]
    fn xml_text_nodes_join_with_spaces_and_unescape() {
        let out = xml_text_nodes("<root><a>one &amp; two</a><b>three</b></root>").expect("xml");
        assert_eq!(out, "one & two three");
        assert!(xml_text_nodes("<root><unclosed>").is_err());
    }

    #[test]
    fn extractor_mapping_covers_every_required_format() {
        let cases = [
            ("text/plain", "a.txt", ExtractorKind::PlainText),
            ("text/markdown", "a.md", ExtractorKind::PlainText),
            ("text/csv", "a.csv", ExtractorKind::PlainText),
            ("application/json", "a.json", ExtractorKind::PlainText),
            ("text/html", "a.html", ExtractorKind::Html),
            ("application/pdf", "a.pdf", ExtractorKind::Pdf),
            (
                "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
                "a.docx",
                ExtractorKind::Ooxml(OoxmlKind::Docx),
            ),
            (
                "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
                "a.xlsx",
                ExtractorKind::Ooxml(OoxmlKind::Xlsx),
            ),
            (
                "application/vnd.openxmlformats-officedocument.presentationml.presentation",
                "a.pptx",
                ExtractorKind::Ooxml(OoxmlKind::Pptx),
            ),
        ];
        for (mime, name, expected) in cases {
            assert_eq!(extractor_for(Some(mime), name), Some(expected));
        }
        assert_eq!(extractor_for(Some("image/png"), "a.png"), None);
        assert_eq!(
            extractor_for(Some("application/octet-stream"), "a.docx"),
            Some(ExtractorKind::Ooxml(OoxmlKind::Docx))
        );
    }

    // -- Handler test against a real migrated SQLite database -----------
    // (mirrors the migrations integration test's temp-file pattern).

    use crate::config::Config;
    use crate::db::Db;
    use crate::hash::hash_bytes;
    use crate::storage::LocalBlobStore;
    use std::collections::HashMap;

    fn test_config(database_url: String) -> Config {
        let mut vars = HashMap::new();
        vars.insert("OPEN_DRIVE_DATABASE_URL".to_string(), database_url);
        vars.insert(
            "OPEN_DRIVE_SECRET_KEY".to_string(),
            "test-only-secret-key".to_string(),
        );
        Config::from_map(&vars).expect("test config must load")
    }

    fn temp_dir(prefix: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "open-drive-extract-test-{prefix}-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system time")
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    async fn seed_file(
        db: &Db,
        blobs: &LocalBlobStore,
        file_id: &str,
        version_id: &str,
        name: &str,
        mime: &str,
        bytes: &[u8],
    ) -> String {
        let hash = hash_bytes(bytes);
        // `put` takes an owned `'static` reader, so the bytes are
        // cloned into a `Cursor` instead of borrowed from the caller.
        blobs
            .put(&hash, Box::pin(std::io::Cursor::new(bytes.to_vec())))
            .await
            .expect("put blob");
        sqlx::query("INSERT OR IGNORE INTO users (id, email, password_hash, display_name, created_at, updated_at) VALUES ('user-1', 'a@example.com', 'x', 'A', 0, 0)")
            .execute(db.pool())
            .await
            .expect("seed user");
        sqlx::query("INSERT OR IGNORE INTO folders (id, parent_id, owner_id, name, created_at, updated_at) VALUES ('folder-1', NULL, 'user-1', 'Drive', 0, 0)")
            .execute(db.pool())
            .await
            .expect("seed folder");
        sqlx::query(
            "INSERT INTO blobs (owner_id, hash, size_bytes, ref_count, created_at) VALUES ('user-1', ?, ?, 1, 0)",
        )
        .bind(&hash)
        .bind(bytes.len() as i64)
        .execute(db.pool())
        .await
        .expect("seed blob row");
        // `files.current_version_id` references `versions (id)` and
        // `versions.file_id` references `files (id)` (migration 0005),
        // so neither row can be inserted first with the link in place:
        // insert the file with a NULL current version, then the
        // version, then link the file to it — all under enforced
        // foreign keys (`Db::connect` sets `foreign_keys = ON`).
        sqlx::query("INSERT INTO files (id, folder_id, owner_id, name, detected_mime, category, current_version_id, created_at, updated_at) VALUES (?, 'folder-1', 'user-1', ?, ?, 'other', NULL, 1000, 1000)")
            .bind(file_id)
            .bind(name)
            .bind(mime)
            .execute(db.pool())
            .await
            .expect("seed file");
        sqlx::query("INSERT INTO versions (id, file_id, version, owner_id, blob_hash, size_bytes, created_by, created_at) VALUES (?, ?, 1, 'user-1', ?, ?, 'user-1', 1000)")
            .bind(version_id)
            .bind(file_id)
            .bind(&hash)
            .bind(bytes.len() as i64)
            .execute(db.pool())
            .await
            .expect("seed version");
        sqlx::query("UPDATE files SET current_version_id = ? WHERE id = ?")
            .bind(version_id)
            .bind(file_id)
            .execute(db.pool())
            .await
            .expect("seed file version");
        hash
    }

    #[tokio::test]
    async fn handler_indexes_text_and_marks_a_broken_pdf_not_indexed() {
        let dir = temp_dir("handler");
        let db_path = dir.join("test.db");
        let db = Db::connect(&test_config(format!("sqlite://{}", db_path.display())))
            .await
            .expect("migrations must apply");
        let blobs = LocalBlobStore::new(dir.join("blobs"));

        // A text file: extraction succeeds and the file becomes searchable
        // by content, not just by name.
        let text_hash = seed_file(
            &db,
            &blobs,
            "file-text",
            "version-text",
            "notes.txt",
            "text/plain",
            b"the quick brown fox jumps",
        )
        .await;
        let ctx = ExtractCtx {
            db: db.clone(),
            blobs: Arc::new(blobs.clone()),
        };
        handle_extract_text(
            &ctx,
            &ExtractPayload {
                file_id: "file-text".to_string(),
                version_id: "version-text".to_string(),
                blob_hash: text_hash,
            },
        )
        .await
        .expect("text extraction must succeed");
        let row: (String, i64) = sqlx::query_as(
            "SELECT search_content, search_indexed FROM files WHERE id = 'file-text'",
        )
        .fetch_one(db.pool())
        .await
        .expect("fetch file");
        assert_eq!(row.0, "the quick brown fox jumps");
        assert_eq!(row.1, 1);
        let hits = crate::services::search::search_files(
            &db,
            &crate::services::Actor::new("user-1", false),
            "quick brown",
            10,
            None,
        )
        .await
        .expect("search must run");
        assert_eq!(hits.0.len(), 1);
        assert_eq!(hits.0[0].id, "file-text");
        assert!(hits.0[0].indexed);

        // A broken PDF: extraction fails, the job still returns Ok, the
        // file stays name-searchable (search_indexed = 0) and a name
        // search still finds it.
        let pdf_hash = seed_file(
            &db,
            &blobs,
            "file-pdf",
            "version-pdf",
            "broken.pdf",
            "application/pdf",
            b"%PDF- garbage",
        )
        .await;
        handle_extract_text(
            &ctx,
            &ExtractPayload {
                file_id: "file-pdf".to_string(),
                version_id: "version-pdf".to_string(),
                blob_hash: pdf_hash,
            },
        )
        .await
        .expect("broken pdf must not fail the job");
        let row: (String, i64) = sqlx::query_as(
            "SELECT search_content, search_indexed FROM files WHERE id = 'file-pdf'",
        )
        .fetch_one(db.pool())
        .await
        .expect("fetch file");
        assert_eq!(row.0, "");
        assert_eq!(row.1, 0);
        let hits = crate::services::search::search_files(
            &db,
            &crate::services::Actor::new("user-1", false),
            "broken",
            10,
            None,
        )
        .await
        .expect("search must run");
        assert_eq!(hits.0.len(), 1);
        assert_eq!(hits.0[0].id, "file-pdf");
        assert!(!hits.0[0].indexed);

        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
