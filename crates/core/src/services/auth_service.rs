//! Auth service (doc 02 FR-A1–A5, FR-E3–E4, FR-L2; doc 03 §2.10, §5).
//!
//! Registration / login (argon2 via [`crate::auth`]), change password,
//! logout with server-side session revocation, user settings + quota,
//! scoped API keys, and short-lived upload-JWT minting.
//!
//! # Two token kinds, strictly separated (FR-A2, FR-E4, AC25)
//!
//! * **Web sessions** live in the `sessions` table (migration 0013):
//!   the cookie holds a random token, only its SHA-256 hash is stored,
//!   and logout / password change revoke the row server-side.
//! * **API JWTs** (`kind = "api"`) are Bearer tokens issued at login,
//!   short-lived (see `API_JWT_LIFETIME_SECS_DEFAULT` in `config.rs`),
//!   and represent the user with every scope in the catalogue.
//! * **Upload JWTs** (`kind = "upload"`) are minted from an API key
//!   only (`POST /api/v1/tokens/upload`), live 5–15 minutes, and are scoped
//!   to one folder + one operation set for browser use.
//!
//! The two JWT kinds are different claims structs with different verify
//! functions: [`AuthService::verify_api_jwt`] rejects an upload token
//! and [`AuthService::verify_upload_token`] rejects an API token. A full
//! API key never leaves the server except in the single creation
//! response (FR-E3, NFR-S6) and is never accepted as a Bearer token.
//!
//! Every auth event is recorded through [`crate::audit::record`] in the
//! same transaction as the change it records (FR-L2, NFR-R1). Failed
//! logins are recorded with outcome `failure`, rate-limited rejections
//! with outcome `denied`. No password, token or key ever appears in an
//! event, a log line or an error (FR-L8, NFR-S6).

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{Sqlite, Transaction};

use crate::audit::{ActivityEvent, ActorKind, Outcome};
use crate::auth::{generate_token_hex, hash_password, verify_password};
use crate::config::{
    API_KEY_BYTES, AUTH_RATE_LIMIT_MAX_ATTEMPTS, AUTH_RATE_LIMIT_WINDOW_SECS,
    COMPRESSION_PRESET_DEFAULT, Config, DISPLAY_NAME_FALLBACK, DISPLAY_NAME_MAX_CHARS,
    EMAIL_MAX_CHARS, FOLDER_MAX_DEPTH, JPEG_QUALITY_MAX, JPEG_QUALITY_MIN, MILLIS_PER_SECOND,
    PAGE_OVERFETCH_ROWS, PASSWORD_MAX_CHARS, PASSWORD_MIN_CHARS, PNG_OPTIMIZATION_MAX,
    PNG_OPTIMIZATION_MIN, SESSION_TOKEN_BYTES, SUPPORTED_LOCALES, SUPPORTED_THEMES,
    UPLOAD_JWT_LIFETIME_SECS_MAX, UPLOAD_JWT_LIFETIME_SECS_MIN,
};
use crate::db::{Db, SQLITE_UNIQUE_CONSTRAINT_CODE, now_epoch_ms};
use crate::error::{AppError, AppResult};
use crate::hash::{hash_bytes, sha256_hex};
use crate::storage::BlobStore;
use crate::types::{Cursor, Id, Page, PageParams, SortOrder};

use super::compression::resolve_preset;
use super::versions::effective_quota_bytes;

/// The `kind` claim of an API (login) JWT.
pub const TOKEN_KIND_API: &str = "api";

/// The avatar endpoint (review-fix item 10): the same URL is the
/// `avatar_url` in profile responses and the `GET`/`PUT`/`DELETE`
/// target. One constant, used by the service and the route, so the
/// two can never drift apart.
pub const AVATAR_URL: &str = "/api/v1/account/avatar";

/// The `kind` claim of a minted upload JWT.
pub const TOKEN_KIND_UPLOAD: &str = "upload";

/// Prefix of every API key on the wire. The prefix lets clients, logs
/// and support tell a key apart from a JWT or a session token without
/// ever seeing the secret part.
pub const API_KEY_PREFIX: &str = "odk_";

/// Compression preset names, read from Stream 4's canonical data file
/// (`data/compression-presets.json`, NFR-C5) — never an inline list.
#[derive(Debug, Deserialize)]
struct CompressionPresetsFile {
    presets: Vec<CompressionPresetEntry>,
}

#[derive(Debug, Deserialize)]
struct CompressionPresetEntry {
    name: String,
}

fn valid_compression_presets() -> AppResult<Vec<String>> {
    static PRESETS: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    let presets = PRESETS.get_or_init(|| {
        let raw = include_str!("../../data/compression-presets.json");
        let parsed: CompressionPresetsFile =
            serde_json::from_str(raw).expect("compression presets file must be valid JSON");
        parsed
            .presets
            .into_iter()
            .map(|preset| preset.name)
            .collect()
    });
    Ok(presets.clone())
}

// ---------------------------------------------------------------------------
// Scopes data (NFR-C5: data file, not an inline table)
// ---------------------------------------------------------------------------

/// The parsed `data/api-scopes.json` file.
#[derive(Debug, Deserialize)]
struct ApiScopesFile {
    scopes: Vec<String>,
    upload_operations: Vec<String>,
}

fn scopes_file() -> AppResult<&'static ApiScopesFile> {
    static SCOPES: std::sync::OnceLock<ApiScopesFile> = std::sync::OnceLock::new();
    let file = SCOPES.get_or_init(|| {
        let raw = include_str!("../../data/api-scopes.json");
        serde_json::from_str(raw).expect("api scopes file must be valid JSON")
    });
    Ok(file)
}

/// All scopes an API key may carry (FR-E3).
pub fn valid_scopes() -> AppResult<&'static Vec<String>> {
    Ok(&scopes_file()?.scopes)
}

/// Whether `scope` is a known API-key scope.
pub fn is_valid_scope(scope: &str) -> AppResult<bool> {
    Ok(valid_scopes()?.iter().any(|known| known == scope))
}

/// All operations a minted upload JWT may carry (FR-E4).
pub fn valid_upload_operations() -> AppResult<&'static Vec<String>> {
    Ok(&scopes_file()?.upload_operations)
}

// ---------------------------------------------------------------------------
// Rate limiter (FR-A4, NFR-S5)
// ---------------------------------------------------------------------------

/// In-memory, per-key rate limiter. One shared instance lives in
/// `AppState`; the limits are passed per call site so login and
/// registration can use different maxima/windows from `config.rs`
/// while sharing one attempt map. Only failures consume budget on the
/// login path (a successful login never counts against the caller).
#[derive(Debug, Clone, Default)]
pub struct RateLimiter {
    attempts: Arc<Mutex<HashMap<String, VecDeque<Instant>>>>,
}

impl RateLimiter {
    /// An empty limiter (limits are supplied per call).
    pub fn new() -> Self {
        Self::default()
    }

    /// Drop attempts older than `window_secs` for `key`.
    fn prune(locked: &mut HashMap<String, VecDeque<Instant>>, key: &str, window: Duration) {
        if let Some(queue) = locked.get_mut(key) {
            let horizon = Instant::now()
                .checked_sub(window)
                .unwrap_or_else(Instant::now);
            while queue.front().is_some_and(|seen| *seen < horizon) {
                queue.pop_front();
            }
        }
    }

    /// Whether `key` has already used its whole budget in the window.
    pub fn is_limited(&self, key: &str, max_attempts: u32, window_secs: u64) -> bool {
        let window = Duration::from_secs(window_secs);
        let mut locked = self
            .attempts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Self::prune(&mut locked, key, window);
        locked
            .get(key)
            .is_some_and(|queue| u32::try_from(queue.len()).unwrap_or(u32::MAX) >= max_attempts)
    }

    /// Record one attempt for `key` (a failed login, a registration
    /// attempt). Old attempts outside the window are dropped first.
    pub fn record(&self, key: &str, window_secs: u64) {
        let window = Duration::from_secs(window_secs);
        let mut locked = self
            .attempts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Self::prune(&mut locked, key, window);
        locked
            .entry(key.to_string())
            .or_default()
            .push_back(Instant::now());
    }

    /// Atomically check the budget and record one attempt for `key`
    /// (Phase 1, item 1.10: upload creation, search). Returns `true`
    /// when the attempt is within budget — and is recorded — and
    /// `false` when the key already used its whole budget (nothing is
    /// recorded). One lock acquisition covers check + record, so two
    /// concurrent requests cannot both slip through the last slot.
    pub fn try_acquire(&self, key: &str, max_attempts: u32, window_secs: u64) -> bool {
        let window = Duration::from_secs(window_secs);
        let mut locked = self
            .attempts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Self::prune(&mut locked, key, window);
        let queue = locked.entry(key.to_string()).or_default();
        if u32::try_from(queue.len()).unwrap_or(u32::MAX) >= max_attempts {
            return false;
        }
        queue.push_back(Instant::now());
        true
    }

    /// Seconds until the oldest attempt for `key` leaves the window —
    /// the `Retry-After` value for a limited caller (Phase 1, item
    /// 1.10). `0` when the key has no attempts in the window; at
    /// least `1` otherwise (a limited caller always waits a bit).
    pub fn retry_after_secs(&self, key: &str, window_secs: u64) -> u64 {
        let window = Duration::from_secs(window_secs);
        let locked = self
            .attempts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(oldest) = locked.get(key).and_then(|queue| queue.front().copied()) else {
            return 0;
        };
        let Some(remaining) = oldest
            .checked_add(window)
            .and_then(|expiry| expiry.checked_duration_since(Instant::now()))
        else {
            return 0;
        };
        (remaining.as_secs() + u64::from(remaining.subsec_nanos() > 0)).max(1)
    }
}

/// Rate-limit key for upload creations by one user (Phase 1, item
/// 1.10: `UPLOAD_CREATE_RATE_LIMIT_MAX` per
/// `UPLOAD_CREATE_RATE_LIMIT_WINDOW_SECS`).
pub fn upload_create_rate_limit_key(user_id: &str) -> String {
    format!("upload_create:{user_id}")
}

/// Rate-limit key for searches by one user (Phase 1, item 1.10:
/// `SEARCH_RATE_LIMIT_MAX_ATTEMPTS` per
/// `SEARCH_RATE_LIMIT_WINDOW_SECS`).
pub fn search_rate_limit_key(user_id: &str) -> String {
    format!("search:{user_id}")
}

/// Rate-limit key for classification-list writes by one user
/// (review-fix item 1): the caller's own budget, so one user's edits
/// never starve another user's search.
pub fn classifications_rate_limit_key(user_id: &str) -> String {
    format!("classifications:{user_id}")
}

/// Rate-limit key for login attempts from one client address.
pub fn login_rate_limit_key(client_ip: &str) -> String {
    format!("login:{client_ip}")
}

/// Rate-limit key for registration attempts from one client address.
pub fn register_rate_limit_key(client_ip: &str) -> String {
    format!("register:{client_ip}")
}

// ---------------------------------------------------------------------------
// Public DTOs
// ---------------------------------------------------------------------------

/// How the caller proved who they are.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthMethod {
    /// DB-backed web session (cookie).
    Session,
    /// Login Bearer JWT (`kind = "api"`).
    ApiJwt,
    /// Scoped API key (`X-API-Key` header).
    ApiKey,
}

impl AuthMethod {
    /// The stored/logged string form.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Session => "session",
            Self::ApiJwt => "api_jwt",
            Self::ApiKey => "api_key",
        }
    }
}

/// The authenticated caller, as resolved by [`AuthService::authenticate`].
/// Other streams use this (never raw headers) to authorise a request.
#[derive(Debug, Clone)]
pub struct AuthContext {
    /// The authenticated user's id.
    pub user_id: String,
    /// How they authenticated.
    pub method: AuthMethod,
    /// Whether the user is an admin (from `users.role`).
    pub is_admin: bool,
    /// Scopes granted to this credential. A session / API JWT carries
    /// every scope in the catalogue (it represents the user); an API key
    /// carries only its own scopes.
    pub scopes: Vec<String>,
    /// The API key id, when the credential is an API key.
    pub api_key_id: Option<String>,
    /// The key's optional root-folder restriction (`None` = whole drive).
    pub root_folder_id: Option<String>,
}

impl AuthContext {
    /// Whether this credential grants `scope`.
    pub fn has_scope(&self, scope: &str) -> bool {
        self.scopes.iter().any(|granted| granted == scope)
    }
}

/// A user profile as returned by the API. Never contains a password
/// hash (NFR-S6).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserProfile {
    pub id: String,
    pub email: String,
    pub display_name: String,
    pub role: String,
    pub quota_bytes: Option<u64>,
    pub compression_preset: String,
    pub settings: Value,
    /// The avatar URL (`/api/v1/account/avatar`) when the user has
    /// set an avatar, else `None`.
    pub avatar_url: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// A freshly issued web session: the raw cookie token and its expiry
/// (epoch milliseconds, UTC). Only the hash is stored.
#[derive(Debug, Clone)]
pub struct CreatedSession {
    pub token: String,
    pub expires_at_ms: i64,
}

/// Quota usage for `GET /api/v1/storage/usage` (FR-V4: only the current
/// version counts towards the quota; older versions are reported
/// separately so versioning cannot become a quota loophole). FL-57:
/// `quota_bytes` is the EFFECTIVE cap (the stored per-user override,
/// or the deployment default) — never `None`, never unlimited.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuotaInfo {
    pub user_id: String,
    pub quota_bytes: Option<u64>,
    pub used_bytes: u64,
    pub versions_bytes: u64,
    pub unlimited: bool,
}

/// A user profile as returned by the typed `/api/v1` endpoints (Phase
/// 1, item 1.2): the same identity fields as [`UserProfile`], with
/// `locale`/`theme` as typed fields — and no opaque `settings` blob.
/// `avatar_url` is the avatar endpoint when the user has set an
/// avatar, else `None`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TypedUserProfile {
    pub id: String,
    pub email: String,
    pub display_name: String,
    pub role: String,
    pub quota_bytes: Option<u64>,
    pub locale: String,
    pub theme: String,
    pub compression_preset: String,
    pub avatar_url: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// A user found by email lookup (`GET /api/v1/users/lookup`,
/// review-fix item 13): id, email and display name — and nothing
/// else, so the endpoint cannot enumerate any other user data.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserLookup {
    pub id: String,
    pub email: String,
    pub name: String,
}

/// Typed account settings for `GET/PATCH /api/v1/settings` (Phase 1,
/// item 1.2): locale, theme and compression preset, all stored
/// server-side in the `users` table (decision D-05). FL-57:
/// `quota_bytes` is the STORED per-user override (`None` = the
/// deployment default cap applies); `quota_user_editable` is the
/// deployment flag that decides whether the user may change it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserSettings {
    pub locale: String,
    pub theme: String,
    pub compression_preset: String,
    #[serde(default)]
    pub quota_bytes: Option<u64>,
    #[serde(default = "default_quota_user_editable")]
    pub quota_user_editable: bool,
}

/// Serde default for `UserSettings::quota_user_editable`: editable
/// unless the server says otherwise.
fn default_quota_user_editable() -> bool {
    true
}

/// Typed compression settings for `GET/PUT /api/v1/settings/compression`
/// (Phase 1, item 1.2): the preset plus the effective per-format values
/// (preset row + the user's overrides, resolved and clamped by
/// [`resolve_preset`]). `future_uploads_only` is always `true`:
/// compression settings apply to future uploads only — saving settings
/// never re-encodes existing files (decision D-11). `keep_original`
/// is the resolved value (stored override, else the preset row):
/// `false` does not delete or replace the original yet — the original
/// is always kept and downloads return it by default (the pre-existing
/// engine state, recorded in settings for a later replacement flow).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompressionSettings {
    pub preset: String,
    pub jpeg_quality: u8,
    pub png_level: u8,
    pub strip_metadata: bool,
    pub keep_original: bool,
    pub future_uploads_only: bool,
}

/// Storage usage for `GET /api/v1/storage/usage` (Phase 1, item 1.3;
/// FL-57 adds the cap). `total_bytes` is the EFFECTIVE cap (stored
/// per-user override, or the deployment default) — real data, never
/// invented; the UI renders the used-vs-cap meter from it.
/// `quota_user_editable` is the deployment flag (FL-57 gating rule).
/// `used_bytes` and the per-category sums count current versions only
/// (the same rule as [`QuotaInfo::used_bytes`]); `versions_bytes`
/// counts older versions.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StorageUsage {
    pub used_bytes: u64,
    pub versions_bytes: u64,
    pub by_category: StorageByCategory,
    pub calculated_at: i64,
    pub total_bytes: u64,
    #[serde(default = "default_quota_user_editable")]
    pub quota_user_editable: bool,
}

/// Current-version bytes by file category. The keys are the stored
/// `files.category` strings (`image` / `video` / `audio` / `other`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StorageByCategory {
    pub image: u64,
    pub video: u64,
    pub audio: u64,
    pub other: u64,
}

/// An API key as listed. Never contains the key itself (FR-E3).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiKeyInfo {
    pub id: String,
    pub name: Option<String>,
    pub scopes: Vec<String>,
    pub root_folder_id: Option<String>,
    pub origins: Vec<String>,
    pub created_at: i64,
    pub last_used_at: Option<i64>,
    pub revoked_at: Option<i64>,
}

/// An API key at creation — the ONLY response that ever carries the raw
/// key (FR-E3: shown once). Callers must display it once and forget it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiKeyCreated {
    pub id: String,
    pub name: Option<String>,
    #[serde(rename = "key")]
    pub raw_key: String,
    pub scopes: Vec<String>,
    pub root_folder_id: Option<String>,
    pub origins: Vec<String>,
    pub created_at: i64,
}

/// A verified API key, as used by the upload-token minting endpoint.
#[derive(Debug, Clone)]
pub struct ApiKeyAuth {
    pub key_id: String,
    pub owner_id: String,
    pub scopes: Vec<String>,
    pub root_folder_id: Option<String>,
    pub origins: Vec<String>,
}

impl ApiKeyAuth {
    /// Whether this key grants `scope`.
    pub fn has_scope(&self, scope: &str) -> bool {
        self.scopes.iter().any(|granted| granted == scope)
    }
}

/// A minted upload JWT (FR-E4) and its scope, for the response body.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UploadToken {
    pub token: String,
    pub expires_at: i64,
    pub expires_in_secs: u64,
    pub folder_id: String,
    pub operations: Vec<String>,
}

/// Claims of a login API JWT (`kind = "api"`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiClaims {
    pub sub: String,
    pub exp: u64,
    pub iat: u64,
    pub jti: String,
    pub kind: String,
    pub scopes: Vec<String>,
}

/// Claims of a minted upload JWT (`kind = "upload"`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UploadClaims {
    pub sub: String,
    pub exp: u64,
    pub iat: u64,
    pub jti: String,
    pub kind: String,
    pub folder_id: String,
    pub operations: Vec<String>,
    pub api_key_id: String,
}

/// Patch fields for the legacy opaque-settings profile update
/// (`PATCH /v1/users/me`, removed with the `/v1` mount in Phase 1,
/// Batch 6; the typed `/api/v1/me` uses `update_typed_profile`).
/// Every field is optional; only supplied fields change.
#[derive(Debug, Clone, Default)]
pub struct UpdateProfilePatch {
    pub display_name: Option<String>,
    pub compression_preset: Option<String>,
    /// Top-level settings keys to merge into `users.settings`.
    pub settings: Option<Value>,
}

// ---------------------------------------------------------------------------
// Rows
// ---------------------------------------------------------------------------

#[derive(Debug, sqlx::FromRow)]
struct UserRow {
    id: String,
    email: String,
    password_hash: String,
    display_name: String,
    role: String,
    quota_bytes: Option<i64>,
    compression_preset: String,
    locale: String,
    theme: String,
    settings: String,
    /// BLAKE3 hash of the avatar bytes in the blob store
    /// (`users.avatar_blob_hash`, migration 0033), or `None`.
    avatar_blob_hash: Option<String>,
    created_at: i64,
    updated_at: i64,
}

impl UserRow {
    fn into_profile(self) -> AppResult<UserProfile> {
        let settings: Value = serde_json::from_str(&self.settings)?;
        Ok(UserProfile {
            id: self.id,
            email: self.email,
            display_name: self.display_name,
            role: self.role,
            quota_bytes: self
                .quota_bytes
                .map(|quota| u64::try_from(quota).unwrap_or(0)),
            compression_preset: self.compression_preset,
            settings,
            avatar_url: self.avatar_blob_hash.map(|_| AVATAR_URL.to_string()),
            created_at: self.created_at,
            updated_at: self.updated_at,
        })
    }

    /// The typed `/api/v1` profile: typed `locale`/`theme`, no
    /// `settings` blob (Phase 1, item 1.2).
    fn into_typed_profile(self) -> TypedUserProfile {
        TypedUserProfile {
            id: self.id,
            email: self.email,
            display_name: self.display_name,
            role: self.role,
            quota_bytes: self
                .quota_bytes
                .map(|quota| u64::try_from(quota).unwrap_or(0)),
            locale: self.locale,
            theme: self.theme,
            compression_preset: self.compression_preset,
            avatar_url: self.avatar_blob_hash.map(|_| AVATAR_URL.to_string()),
            created_at: self.created_at,
            updated_at: self.updated_at,
        }
    }
}

#[derive(Debug, sqlx::FromRow)]
struct ApiKeyRow {
    id: String,
    name: Option<String>,
    scopes: String,
    root_folder_id: Option<String>,
    origins: String,
    created_at: i64,
    last_used_at: Option<i64>,
    revoked_at: Option<i64>,
}

impl ApiKeyRow {
    fn into_info(self) -> ApiKeyInfo {
        ApiKeyInfo {
            id: self.id,
            name: self.name,
            scopes: split_csv(&self.scopes),
            root_folder_id: self.root_folder_id,
            origins: split_csv(&self.origins),
            created_at: self.created_at,
            last_used_at: self.last_used_at,
            revoked_at: self.revoked_at,
        }
    }
}

// ---------------------------------------------------------------------------
// Small helpers
// ---------------------------------------------------------------------------

/// Current UTC time as Unix epoch seconds (JWT `exp`/`iat` are seconds).
fn now_epoch_secs() -> u64 {
    u64::try_from(now_epoch_ms() / MILLIS_PER_SECOND).unwrap_or(0)
}

/// Split a comma-separated stored list, dropping empties.
fn split_csv(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(ToString::to_string)
        .collect()
}

/// Join a list for storage as comma-separated text.
fn join_csv(values: &[String]) -> String {
    values.join(",")
}

/// The HMAC secret, rejected when empty: jsonwebtoken 12 refuses
/// zero-length HMAC keys (CVE GHSA-698m-q5wh-jf73, fixed in 12.0.0),
/// and an empty secret must never silently become a valid key.
fn jwt_secret(config: &Config) -> AppResult<&str> {
    if config.secret_key.trim().is_empty() {
        return Err(AppError::Internal);
    }
    Ok(config.secret_key.as_str())
}

/// Decrement one user's refcount on one blob row (avatar replace /
/// delete), inside the caller's transaction. The row stays for the
/// blob GC job, which removes `ref_count = 0` blobs — the same rule
/// as file deletion.
async fn release_avatar_blob(
    tx: &mut Transaction<'_, Sqlite>,
    user_id: &str,
    hash: &str,
) -> AppResult<()> {
    sqlx::query(
        "UPDATE blobs SET ref_count = ref_count - 1 \
         WHERE owner_id = ? AND hash = ? AND ref_count > 0",
    )
    .bind(user_id)
    .bind(hash)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Validate an email address (shape only: one `@`, non-empty local and
/// domain parts, a dot in the domain, no spaces, length cap). No regex
/// crate is pulled in for a check this small.
fn validate_email(email: &str) -> AppResult<String> {
    let normalised = email.trim().to_lowercase();
    let too_long = normalised.chars().count() > EMAIL_MAX_CHARS;
    let parts: Vec<&str> = normalised.split('@').collect();
    let shape_ok = parts.len() == 2
        && !parts[0].is_empty()
        && !parts[1].is_empty()
        && parts[1].contains('.')
        && !normalised.contains(' ');
    if normalised.is_empty() || too_long || !shape_ok {
        return Err(AppError::validation_failed("auth.invalid_email"));
    }
    Ok(normalised)
}

/// Validate a password against the configured length bounds (FR-A1).
/// Length is counted in characters, not bytes.
fn validate_password(password: &str) -> AppResult<()> {
    let len = password.chars().count();
    if !(PASSWORD_MIN_CHARS..=PASSWORD_MAX_CHARS).contains(&len) {
        return Err(AppError::validation_failed("auth.invalid_password"));
    }
    Ok(())
}

/// Validate a display name (non-empty after trimming, length cap).
fn validate_display_name(name: &str) -> AppResult<String> {
    let trimmed = name.trim().to_string();
    if trimmed.is_empty() || trimmed.chars().count() > DISPLAY_NAME_MAX_CHARS {
        return Err(AppError::validation_failed("auth.invalid_display_name"));
    }
    Ok(trimmed)
}

/// Validate the scopes requested for a new API key: non-empty, every
/// scope known (see `data/api-scopes.json`), no duplicates.
fn validate_scopes(requested: &[String]) -> AppResult<Vec<String>> {
    if requested.is_empty() {
        return Err(AppError::validation_failed("auth.scopes_empty"));
    }
    let mut seen: Vec<String> = Vec::new();
    for scope in requested {
        if !is_valid_scope(scope)? {
            return Err(AppError::validation_failed("auth.unknown_scope"));
        }
        if !seen.contains(scope) {
            seen.push(scope.clone());
        }
    }
    Ok(seen)
}

/// Validate CORS origins for an API key (FR-E7): each must be an
/// `http(s)` origin with no spaces. The check is deliberately shallow;
/// the CORS middleware (Stream 7 / coordinator) enforces the list.
fn validate_origins(origins: &[String]) -> AppResult<Vec<String>> {
    for origin in origins {
        let ok = (origin.starts_with("http://") || origin.starts_with("https://"))
            && !origin.contains(' ')
            && !origin.ends_with('/');
        if !ok {
            return Err(AppError::validation_failed("auth.invalid_origin"));
        }
    }
    Ok(origins.to_vec())
}

/// Record one auth event in its own transaction (for failed logins and
/// other events that accompany no state change of their own).
async fn record_standalone_event(db: &Db, event: &ActivityEvent) -> AppResult<()> {
    let mut tx = db.pool().begin().await?;
    crate::audit::record(&mut tx, event).await?;
    tx.commit().await?;
    Ok(())
}

/// Build the shared auth-event skeleton for `action` on a user target.
/// `details` carries only stable keys / counts, never secrets (FR-L8).
fn auth_event(
    action: &str,
    actor_id: Option<&str>,
    outcome: Outcome,
    actor_ip: Option<&str>,
    user_agent: Option<&str>,
    details: Value,
) -> ActivityEvent {
    ActivityEvent {
        actor_id: actor_id.map(|value| value.to_string()),
        actor_kind: ActorKind::User,
        actor_label: None,
        actor_ip: actor_ip.map(|value| value.to_string()),
        user_agent: user_agent.map(|value| value.to_string()),
        action: action.to_string(),
        target_type: Some("user".to_string()),
        target_id: actor_id.map(|value| value.to_string()),
        file_id: None,
        outcome,
        file_name_snapshot: None,
        file_path_snapshot: None,
        version_id: None,
        details,
        correlation_id: Some(Id::new().to_string()),
    }
}

// ---------------------------------------------------------------------------
// AuthService
// ---------------------------------------------------------------------------

/// The auth service. Cheap to clone (the pool, config and rate limiter
/// are all shared handles); handlers build one per request from
/// `AppState` via the server-side `from_state` helper in
/// `crates/server/src/routes/auth.rs`.
#[derive(Debug, Clone)]
pub struct AuthService {
    db: Db,
    config: Arc<Config>,
    rate_limiter: RateLimiter,
}

/// Parameters for [`AuthService::create_api_key`], grouped into one
/// struct so the method stays within the argument-count lint.
#[derive(Debug)]
pub struct CreateApiKeyParams<'a> {
    pub owner_id: &'a str,
    pub name: Option<&'a str>,
    pub scopes: &'a [String],
    pub root_folder_id: Option<&'a str>,
    pub origins: &'a [String],
    pub actor_ip: Option<&'a str>,
    pub user_agent: Option<&'a str>,
}

impl AuthService {
    /// Build a service from its pieces.
    pub fn new(db: Db, config: Arc<Config>, rate_limiter: RateLimiter) -> Self {
        Self {
            db,
            config,
            rate_limiter,
        }
    }

    /// The database handle (for handlers that need one extra query).
    pub fn db(&self) -> &Db {
        &self.db
    }

    /// The resolved config.
    pub fn config(&self) -> &Config {
        &self.config
    }

    // -- users ---------------------------------------------------------------

    /// Fetch a profile by user id. `Err(NotFound)` when there is none.
    pub async fn get_profile(&self, user_id: &str) -> AppResult<UserProfile> {
        let row: Option<UserRow> = sqlx::query_as(
            "SELECT id, email, password_hash, display_name, role, quota_bytes, \
             compression_preset, locale, theme, settings, avatar_blob_hash, created_at, updated_at \
             FROM users WHERE id = ?",
        )
        .bind(user_id)
        .fetch_optional(self.db.pool())
        .await?;
        row.ok_or(AppError::NotFound)?.into_profile()
    }

    /// Register a user (FR-A1). Creates the user, a web session and a
    /// login API JWT, and records `admin.user_created` in the same
    /// transaction as the insert. The first user is still a plain
    /// `user`; admin promotion is an admin action (Stream 6), never
    /// self-granted at registration.
    pub async fn register(
        &self,
        email: &str,
        password: &str,
        display_name: Option<&str>,
        actor_ip: Option<&str>,
        user_agent: Option<&str>,
    ) -> AppResult<(UserProfile, CreatedSession, String)> {
        let key = register_rate_limit_key(actor_ip.unwrap_or("unknown"));
        if self.rate_limiter.is_limited(
            &key,
            self.config.register_rate_limit_max_attempts,
            crate::config::REGISTER_RATE_LIMIT_WINDOW_SECS,
        ) {
            return Err(AppError::RateLimited);
        }
        self.rate_limiter
            .record(&key, crate::config::REGISTER_RATE_LIMIT_WINDOW_SECS);
        let email = validate_email(email)?;
        validate_password(password)?;
        let display_name = match display_name {
            Some(name) => validate_display_name(name)?,
            None => email
                .split('@')
                .next()
                .unwrap_or(DISPLAY_NAME_FALLBACK)
                .to_string(),
        };
        let password_hash = hash_password(password)?;
        let user_id = Id::new().to_string();
        let now_ms = now_epoch_ms();
        let mut tx = self.db.pool().begin().await?;
        let created = sqlx::query(
            "INSERT INTO users (id, email, password_hash, display_name, role, \
             quota_bytes, compression_preset, settings, created_at, updated_at) \
             VALUES (?, ?, ?, ?, 'user', NULL, ?, '{}', ?, ?)",
        )
        .bind(&user_id)
        .bind(&email)
        .bind(&password_hash)
        .bind(&display_name)
        .bind(COMPRESSION_PRESET_DEFAULT)
        .bind(now_ms)
        .bind(now_ms)
        .execute(&mut *tx)
        .await;
        if let Err(err) = created {
            if is_unique_violation(&err) {
                return Err(AppError::Conflict);
            }
            return Err(err.into());
        }
        let session =
            create_session_in_tx(&mut tx, &user_id, self.config.session_expiry_secs).await?;
        crate::audit::record(
            &mut tx,
            &auth_event(
                "admin.user_created",
                Some(&user_id),
                Outcome::Success,
                actor_ip,
                user_agent,
                Value::Null,
            ),
        )
        .await?;
        tx.commit().await?;
        let profile = self.get_profile(&user_id).await?;
        let api_jwt = self.issue_api_jwt(&user_id).await?;
        Ok((profile, session, api_jwt))
    }

    /// Log a user in (FR-A1, FR-A4). On success creates a web session
    /// and a login API JWT and records `auth.login_success` in the same
    /// transaction as the session insert. On failure records
    /// `auth.login_failure` (outcome `failure`) and consumes one unit
    /// of rate-limit budget; a rate-limited attempt records the failure
    /// with outcome `denied` instead. The response is identical whether
    /// the email exists or the password is wrong, and a missing user
    /// still pays for one password hash so the timing does not leak
    /// which half was wrong.
    pub async fn login(
        &self,
        email: &str,
        password: &str,
        actor_ip: Option<&str>,
        user_agent: Option<&str>,
    ) -> AppResult<(UserProfile, CreatedSession, String)> {
        let ip = actor_ip.unwrap_or("unknown");
        let key = login_rate_limit_key(ip);
        if self.rate_limiter.is_limited(
            &key,
            AUTH_RATE_LIMIT_MAX_ATTEMPTS,
            AUTH_RATE_LIMIT_WINDOW_SECS,
        ) {
            let _ = record_standalone_event(
                &self.db,
                &auth_event(
                    "auth.login_failure",
                    None,
                    Outcome::Denied,
                    actor_ip,
                    user_agent,
                    serde_json::json!({ "reason": "rate_limited" }),
                ),
            )
            .await;
            return Err(AppError::RateLimited);
        }
        let email = validate_email(email)?;
        let row: Option<UserRow> = sqlx::query_as(
            "SELECT id, email, password_hash, display_name, role, quota_bytes, \
             compression_preset, locale, theme, settings, avatar_blob_hash, created_at, updated_at \
             FROM users WHERE email = ?",
        )
        .bind(&email)
        .fetch_optional(self.db.pool())
        .await?;
        let Some(user) = row else {
            // Pay for a hash so a missing user costs the same as a
            // wrong password; the result is discarded.
            let _ = hash_password(password);
            self.rate_limiter.record(&key, AUTH_RATE_LIMIT_WINDOW_SECS);
            let _ = record_standalone_event(
                &self.db,
                &auth_event(
                    "auth.login_failure",
                    None,
                    Outcome::Failure,
                    actor_ip,
                    user_agent,
                    serde_json::json!({ "reason": "invalid_credentials" }),
                ),
            )
            .await;
            return Err(AppError::Unauthorized);
        };
        let password_ok = verify_password(&user.password_hash, password)?;
        if !password_ok {
            self.rate_limiter.record(&key, AUTH_RATE_LIMIT_WINDOW_SECS);
            let _ = record_standalone_event(
                &self.db,
                &auth_event(
                    "auth.login_failure",
                    Some(&user.id),
                    Outcome::Failure,
                    actor_ip,
                    user_agent,
                    serde_json::json!({ "reason": "invalid_credentials" }),
                ),
            )
            .await;
            return Err(AppError::Unauthorized);
        }
        let user_id = user.id.clone();
        let mut tx = self.db.pool().begin().await?;
        let session =
            create_session_in_tx(&mut tx, &user_id, self.config.session_expiry_secs).await?;
        crate::audit::record(
            &mut tx,
            &auth_event(
                "auth.login_success",
                Some(&user_id),
                Outcome::Success,
                actor_ip,
                user_agent,
                Value::Null,
            ),
        )
        .await?;
        tx.commit().await?;
        let profile = user.into_profile()?;
        let api_jwt = self.issue_api_jwt(&user_id).await?;
        Ok((profile, session, api_jwt))
    }

    /// Log out: revoke the web session server-side (FR-A3) and record
    /// `auth.logout` in the same transaction. The session id comes from
    /// [`AuthService::authenticate_session`]; an unknown session is
    /// already unauthenticated, so it is an error, not a silent success.
    pub async fn logout(
        &self,
        session_id: &str,
        actor_ip: Option<&str>,
        user_agent: Option<&str>,
    ) -> AppResult<()> {
        let mut tx = self.db.pool().begin().await?;
        let revoked = sqlx::query(
            "UPDATE sessions SET revoked_at = ? \
             WHERE id = ? AND revoked_at IS NULL",
        )
        .bind(now_epoch_ms())
        .bind(session_id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if revoked == 0 {
            return Err(AppError::Unauthorized);
        }
        let user_id: Option<String> =
            sqlx::query_scalar("SELECT user_id FROM sessions WHERE id = ?")
                .bind(session_id)
                .fetch_optional(&mut *tx)
                .await?;
        crate::audit::record(
            &mut tx,
            &auth_event(
                "auth.logout",
                user_id.as_deref(),
                Outcome::Success,
                actor_ip,
                user_agent,
                Value::Null,
            ),
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Change a password (FR-A3). Verifies the current password, stores
    /// the new argon2 hash, revokes every *other* session of the user,
    /// and records `auth.password_change` (plus one
    /// `auth.session_revoked` when sessions were revoked) in the same
    /// transaction. The current session stays valid so the user is not
    /// logged out of the device they are changing the password on.
    pub async fn change_password(
        &self,
        user_id: &str,
        current_password: &str,
        new_password: &str,
        current_session_id: Option<&str>,
        actor_ip: Option<&str>,
        user_agent: Option<&str>,
    ) -> AppResult<UserProfile> {
        validate_password(new_password)?;
        let row: Option<UserRow> = sqlx::query_as(
            "SELECT id, email, password_hash, display_name, role, quota_bytes, \
             compression_preset, locale, theme, settings, avatar_blob_hash, created_at, updated_at \
             FROM users WHERE id = ?",
        )
        .bind(user_id)
        .fetch_optional(self.db.pool())
        .await?;
        let user = row.ok_or(AppError::NotFound)?;
        if !verify_password(&user.password_hash, current_password)? {
            return Err(AppError::Unauthorized);
        }
        let new_hash = hash_password(new_password)?;
        let now_ms = now_epoch_ms();
        let mut tx = self.db.pool().begin().await?;
        sqlx::query("UPDATE users SET password_hash = ?, updated_at = ? WHERE id = ?")
            .bind(&new_hash)
            .bind(now_ms)
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
        let revoked: u64 = match current_session_id {
            Some(session_id) => sqlx::query(
                "UPDATE sessions SET revoked_at = ? \
                 WHERE user_id = ? AND id <> ? AND revoked_at IS NULL",
            )
            .bind(now_ms)
            .bind(user_id)
            .bind(session_id)
            .execute(&mut *tx)
            .await?
            .rows_affected(),
            None => sqlx::query(
                "UPDATE sessions SET revoked_at = ? \
                 WHERE user_id = ? AND revoked_at IS NULL",
            )
            .bind(now_ms)
            .bind(user_id)
            .execute(&mut *tx)
            .await?
            .rows_affected(),
        };
        crate::audit::record(
            &mut tx,
            &auth_event(
                "auth.password_change",
                Some(user_id),
                Outcome::Success,
                actor_ip,
                user_agent,
                Value::Null,
            ),
        )
        .await?;
        if revoked > 0 {
            crate::audit::record(
                &mut tx,
                &auth_event(
                    "auth.session_revoked",
                    Some(user_id),
                    Outcome::Success,
                    actor_ip,
                    user_agent,
                    serde_json::json!({ "revoked_sessions": revoked, "reason": "password_change" }),
                ),
            )
            .await?;
        }
        tx.commit().await?;
        self.get_profile(user_id).await
    }

    /// Update a profile (FR-C1 settings surface): display name,
    /// compression preset, and a merge of top-level settings keys.
    /// Unknown settings keys are stored (forward compatibility); the
    /// known numeric/boolean keys are validated against the named
    /// constants in `config.rs`. `compression_preset` inside `settings`
    /// is dropped — the `users.compression_preset` column is the source
    /// of truth. No audit event exists in the catalogue for a user
    /// settings change (Stream 6 may add `user.settings_changed`).
    pub async fn update_profile(
        &self,
        user_id: &str,
        patch: &UpdateProfilePatch,
    ) -> AppResult<UserProfile> {
        let current = self.get_profile(user_id).await?;
        let display_name = match &patch.display_name {
            Some(name) => validate_display_name(name)?,
            None => current.display_name.clone(),
        };
        let compression_preset = match &patch.compression_preset {
            Some(preset) => {
                if !valid_compression_presets()?
                    .iter()
                    .any(|name| name == preset)
                {
                    return Err(AppError::validation_failed(
                        "auth.invalid_compression_preset",
                    ));
                }
                preset.clone()
            }
            None => current.compression_preset.clone(),
        };
        let mut settings = current.settings.clone();
        if let Some(patch_settings) = &patch.settings {
            let patch_object = patch_settings
                .as_object()
                .ok_or_else(|| AppError::validation_failed("auth.settings_not_object"))?;
            let merged = settings.as_object_mut().ok_or(AppError::Internal)?;
            for (key, value) in patch_object {
                validate_setting_value(key, value)?;
                merged.insert(key.clone(), value.clone());
            }
            merged.remove("compression_preset");
        }
        let settings_json = serde_json::to_string(&settings)?;
        sqlx::query(
            "UPDATE users SET display_name = ?, compression_preset = ?, \
             settings = ?, updated_at = ? WHERE id = ?",
        )
        .bind(&display_name)
        .bind(&compression_preset)
        .bind(&settings_json)
        .bind(now_epoch_ms())
        .bind(user_id)
        .execute(self.db.pool())
        .await?;
        self.get_profile(user_id).await
    }

    /// Quota usage (FR-V4, FL-57): `used_bytes` counts current versions
    /// only; `versions_bytes` counts every non-current version.
    /// `quota_bytes` is the EFFECTIVE cap (stored override, or the
    /// deployment default); `unlimited` is always `false` — the
    /// default cap always applies.
    pub async fn quota(&self, user_id: &str) -> AppResult<QuotaInfo> {
        // Existence check (`Err(NotFound)` when there is no user).
        self.get_profile(user_id).await?;
        let used_bytes: i64 = sqlx::query_scalar(
            "SELECT COALESCE(SUM(v.size_bytes), 0) FROM files f \
             JOIN versions v ON v.id = f.current_version_id \
             WHERE f.owner_id = ? AND f.is_deleted = 0",
        )
        .bind(user_id)
        .fetch_one(self.db.pool())
        .await?;
        let versions_bytes: i64 = sqlx::query_scalar(
            "SELECT COALESCE(SUM(v.size_bytes), 0) FROM versions v \
             JOIN files f ON f.id = v.file_id \
             WHERE f.owner_id = ? AND f.is_deleted = 0 \
             AND (f.current_version_id IS NULL OR v.id <> f.current_version_id)",
        )
        .bind(user_id)
        .fetch_one(self.db.pool())
        .await?;
        let effective =
            effective_quota_bytes(&self.db, user_id, self.config.default_quota_bytes).await?;
        Ok(QuotaInfo {
            user_id: user_id.to_string(),
            quota_bytes: Some(effective),
            used_bytes: u64::try_from(used_bytes).unwrap_or(0),
            versions_bytes: u64::try_from(versions_bytes).unwrap_or(0),
            unlimited: false,
        })
    }

    // -- typed settings (Phase 1, item 1.2) ----------------------------------

    /// Typed profile for `GET /api/v1/me`: typed `locale`/`theme`, no
    /// opaque `settings` blob. `Err(NotFound)` when there is no user.
    pub async fn get_typed_profile(&self, user_id: &str) -> AppResult<TypedUserProfile> {
        let row: Option<UserRow> = sqlx::query_as(
            "SELECT id, email, password_hash, display_name, role, quota_bytes, \
             compression_preset, locale, theme, settings, avatar_blob_hash, created_at, updated_at \
             FROM users WHERE id = ?",
        )
        .bind(user_id)
        .fetch_optional(self.db.pool())
        .await?;
        Ok(row.ok_or(AppError::NotFound)?.into_typed_profile())
    }

    /// Update the typed profile (`PATCH /api/v1/me`): display name,
    /// locale, theme and compression preset. Each `Some` value is
    /// validated; `None` leaves the stored value alone. The opaque
    /// `settings` blob is never read or written here.
    pub async fn update_typed_profile(
        &self,
        user_id: &str,
        display_name: Option<String>,
        locale: Option<String>,
        theme: Option<String>,
        compression_preset: Option<String>,
    ) -> AppResult<TypedUserProfile> {
        let current = self.get_typed_profile(user_id).await?;
        let display_name = match display_name {
            Some(name) => validate_display_name(&name)?,
            None => current.display_name.clone(),
        };
        let locale = match locale {
            Some(locale) => {
                validate_locale(&locale)?;
                locale
            }
            None => current.locale.clone(),
        };
        let theme = match theme {
            Some(theme) => {
                validate_theme(&theme)?;
                theme
            }
            None => current.theme.clone(),
        };
        let compression_preset = match compression_preset {
            Some(preset) => {
                validate_compression_preset_name(&preset)?;
                preset
            }
            None => current.compression_preset.clone(),
        };
        sqlx::query(
            "UPDATE users SET display_name = ?, compression_preset = ?, \
             locale = ?, theme = ?, updated_at = ? WHERE id = ?",
        )
        .bind(&display_name)
        .bind(&compression_preset)
        .bind(&locale)
        .bind(&theme)
        .bind(now_epoch_ms())
        .bind(user_id)
        .execute(self.db.pool())
        .await?;
        self.get_typed_profile(user_id).await
    }

    /// Look a user up by exact email (case-insensitive), for share
    /// grants (review-fix item 13). Returns only id, email and
    /// display name — no other user data — and `user.not_found` (404)
    /// when no account matches. The route rate-limits this like
    /// search (120/min per user). A malformed email is a 422
    /// (`auth.invalid_email`), not a 404.
    pub async fn lookup_user_by_email(&self, email: &str) -> AppResult<UserLookup> {
        let normalised = validate_email(email)?;
        let row: Option<(String, String, String)> = sqlx::query_as(
            "SELECT id, email, display_name FROM users WHERE email = ? COLLATE NOCASE",
        )
        .bind(&normalised)
        .fetch_optional(self.db.pool())
        .await?;
        let (id, email, name) = row.ok_or_else(|| AppError::not_found_detail("user.not_found"))?;
        Ok(UserLookup { id, email, name })
    }

    /// Store a new avatar for the user (review-fix item 10): `bytes`
    /// must be an image (sniffed by magic, not by filename) and no
    /// larger than the configured avatar cap. The bytes live in the
    /// content-addressed blob store (with a `blobs` row + refcount,
    /// like derived blobs); `users.avatar_blob_hash` holds only the
    /// hash. Avatar bytes never count toward the storage quota (quota
    /// sums file versions only). Replacing an avatar releases the old
    /// blob's refcount (the GC job removes `ref_count = 0` blobs, the
    /// same rule as file deletion). Returns the avatar URL.
    pub async fn set_avatar(
        &self,
        blobs: &impl BlobStore,
        user_id: &str,
        bytes: &[u8],
    ) -> AppResult<String> {
        if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > self.config.avatar_max_bytes {
            return Err(AppError::PayloadTooLarge);
        }
        let is_image = infer::get(bytes).is_some_and(|kind| kind.mime_type().starts_with("image/"));
        if !is_image {
            return Err(AppError::validation_failed("account.avatar_not_image"));
        }
        let hash = hash_bytes(bytes);
        let sha256 = sha256_hex(bytes);
        // Bytes first (a content-addressed put is idempotent), then
        // the metadata transaction — the same order as file finalize.
        // A failed transaction leaves an unreferenced store file,
        // which the blob GC removes; a failed put leaves no row.
        blobs
            .put(&hash, Box::pin(std::io::Cursor::new(bytes.to_vec())))
            .await?;
        let mut tx = self.db.pool().begin().await?;
        sqlx::query(
            "INSERT INTO blobs (owner_id, hash, size_bytes, ref_count, sha256, created_at) \
             VALUES (?, ?, ?, 1, ?, ?) \
             ON CONFLICT(owner_id, hash) DO UPDATE SET ref_count = ref_count + 1",
        )
        .bind(user_id)
        .bind(&hash)
        .bind(i64::try_from(bytes.len()).unwrap_or(i64::MAX))
        .bind(&sha256)
        .bind(now_epoch_ms())
        .execute(&mut *tx)
        .await?;
        let old: Option<Option<String>> =
            sqlx::query_scalar("SELECT avatar_blob_hash FROM users WHERE id = ?")
                .bind(user_id)
                .fetch_optional(&mut *tx)
                .await?;
        let old_hash = match old {
            // Unknown user: the transaction rolls back on drop.
            None => return Err(AppError::NotFound),
            // The user exists; `None` just means no avatar yet.
            Some(hash) => hash,
        };
        sqlx::query("UPDATE users SET avatar_blob_hash = ?, updated_at = ? WHERE id = ?")
            .bind(&hash)
            .bind(now_epoch_ms())
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
        // Always release the old reference when there was one, even
        // when the new avatar has the same bytes (the upsert above
        // bumped the refcount, so the net effect is exactly one
        // reference).
        if let Some(old_hash) = old_hash {
            release_avatar_blob(&mut tx, user_id, &old_hash).await?;
        }
        tx.commit().await?;
        Ok(AVATAR_URL.to_string())
    }

    /// Read a user's avatar bytes (`None` when no avatar is set, or
    /// when the stored blob is missing). The MIME type is sniffed
    /// from the bytes at serve time, never trusted from the upload.
    pub async fn avatar_bytes(
        &self,
        blobs: &impl BlobStore,
        user_id: &str,
    ) -> AppResult<Option<(Vec<u8>, String)>> {
        let hash: Option<Option<String>> =
            sqlx::query_scalar("SELECT avatar_blob_hash FROM users WHERE id = ?")
                .bind(user_id)
                .fetch_optional(self.db.pool())
                .await?;
        let Some(Some(hash)) = hash else {
            return Ok(None);
        };
        let Some(stream) = blobs.get(&hash).await? else {
            return Ok(None);
        };
        use futures::StreamExt;
        let mut bytes = Vec::new();
        let mut stream = stream;
        while let Some(chunk) = stream.next().await {
            bytes.extend_from_slice(&chunk?);
        }
        let mime = infer::get(&bytes)
            .map(|kind| kind.mime_type().to_string())
            .unwrap_or_else(|| "application/octet-stream".to_string());
        Ok(Some((bytes, mime)))
    }

    /// Clear a user's avatar: the hash column is nulled and the old
    /// blob's refcount released (the GC job removes `ref_count = 0`
    /// blobs). Clearing an unset avatar is a no-op success.
    pub async fn delete_avatar(&self, user_id: &str) -> AppResult<()> {
        let mut tx = self.db.pool().begin().await?;
        let old: Option<Option<String>> =
            sqlx::query_scalar("SELECT avatar_blob_hash FROM users WHERE id = ?")
                .bind(user_id)
                .fetch_optional(&mut *tx)
                .await?;
        let Some(Some(old_hash)) = old else {
            return Ok(());
        };
        sqlx::query("UPDATE users SET avatar_blob_hash = NULL, updated_at = ? WHERE id = ?")
            .bind(now_epoch_ms())
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
        release_avatar_blob(&mut tx, user_id, &old_hash).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Typed settings for `GET /api/v1/settings`.
    pub async fn get_settings(&self, user_id: &str) -> AppResult<UserSettings> {
        let row: Option<(String, String, String, Option<i64>)> = sqlx::query_as(
            "SELECT locale, theme, compression_preset, quota_bytes FROM users WHERE id = ?",
        )
        .bind(user_id)
        .fetch_optional(self.db.pool())
        .await?;
        let (locale, theme, compression_preset, quota_bytes) = row.ok_or(AppError::NotFound)?;
        Ok(UserSettings {
            locale,
            theme,
            compression_preset,
            quota_bytes: quota_bytes.map(|value| u64::try_from(value).unwrap_or(0)),
            quota_user_editable: self.config.quota_user_editable,
        })
    }

    /// Update typed settings (`PATCH /api/v1/settings`). Each `Some`
    /// value is validated against the named constants; `None` leaves
    /// the stored value alone. `quota` is tri-state (FL-57): `None`
    /// leaves the stored override alone, `Some(None)` resets it to the
    /// deployment default (stores NULL), `Some(Some(bytes))` sets a new
    /// override (must be positive). A quota change when
    /// `quota_user_editable` is false is a 422
    /// (`settings.quota_not_editable`) — the server enforces the flag,
    /// never the UI alone.
    pub async fn update_settings(
        &self,
        user_id: &str,
        locale: Option<String>,
        theme: Option<String>,
        compression_preset: Option<String>,
        quota: Option<Option<u64>>,
    ) -> AppResult<UserSettings> {
        let current = self.get_settings(user_id).await?;
        let locale = match locale {
            Some(locale) => {
                validate_locale(&locale)?;
                locale
            }
            None => current.locale.clone(),
        };
        let theme = match theme {
            Some(theme) => {
                validate_theme(&theme)?;
                theme
            }
            None => current.theme.clone(),
        };
        let compression_preset = match compression_preset {
            Some(preset) => {
                validate_compression_preset_name(&preset)?;
                preset
            }
            None => current.compression_preset.clone(),
        };
        let quota_bytes: Option<i64> = match quota {
            None => current
                .quota_bytes
                .map(|value| i64::try_from(value).unwrap_or(0)),
            Some(change) => {
                // Any quota change — set or reset — is refused when the
                // deployment flag forbids user edits (FL-57 gating).
                if !self.config.quota_user_editable {
                    return Err(AppError::validation_failed("settings.quota_not_editable"));
                }
                match change {
                    None => None,
                    Some(bytes) => {
                        if bytes == 0 {
                            return Err(AppError::validation_failed("settings.invalid_quota"));
                        }
                        Some(i64::try_from(bytes).unwrap_or(i64::MAX))
                    }
                }
            }
        };
        sqlx::query(
            "UPDATE users SET locale = ?, theme = ?, compression_preset = ?, \
             quota_bytes = ?, updated_at = ? WHERE id = ?",
        )
        .bind(&locale)
        .bind(&theme)
        .bind(&compression_preset)
        .bind(quota_bytes)
        .bind(now_epoch_ms())
        .bind(user_id)
        .execute(self.db.pool())
        .await?;
        self.get_settings(user_id).await
    }

    /// Typed compression settings for `GET /api/v1/settings/compression`:
    /// the preset row plus the user's overrides, resolved and clamped.
    pub async fn get_compression_settings(&self, user_id: &str) -> AppResult<CompressionSettings> {
        let row: Option<(String, String)> =
            sqlx::query_as("SELECT compression_preset, settings FROM users WHERE id = ?")
                .bind(user_id)
                .fetch_optional(self.db.pool())
                .await?;
        let (preset, settings_json) = row.ok_or(AppError::NotFound)?;
        let resolved = resolve_preset(&preset, Some(&settings_json))?;
        Ok(CompressionSettings {
            preset: resolved.preset.as_str().to_string(),
            jpeg_quality: resolved.jpeg_quality,
            png_level: resolved.png_level,
            strip_metadata: resolved.strip_metadata,
            keep_original: resolved.keep_original,
            future_uploads_only: true,
        })
    }

    /// Update typed compression settings (`PUT /api/v1/settings/compression`).
    /// Each `Some` value is validated against the named config ranges;
    /// `None` leaves the stored value alone, so a partial PUT returns
    /// the full resolved settings. Overrides are stored as top-level
    /// keys in `users.settings` JSON (the storage
    /// [`resolve_preset`] already reads); a preset change updates the
    /// `users.compression_preset` column. `keep_original` is stored
    /// the same way (review-fix item 11 reverses the Phase 1 removal):
    /// the engine still models it, and the resolved value is what
    /// `get_compression_settings` returns.
    pub async fn update_compression_settings(
        &self,
        user_id: &str,
        preset: Option<String>,
        jpeg_quality: Option<u8>,
        png_level: Option<u8>,
        strip_metadata: Option<bool>,
        keep_original: Option<bool>,
    ) -> AppResult<CompressionSettings> {
        if let Some(preset) = &preset {
            validate_compression_preset_name(preset)?;
        }
        if let Some(quality) = jpeg_quality
            && !(JPEG_QUALITY_MIN..=JPEG_QUALITY_MAX).contains(&quality)
        {
            return Err(AppError::validation_failed("settings.invalid_jpeg_quality"));
        }
        if let Some(level) = png_level
            && !(PNG_OPTIMIZATION_MIN..=PNG_OPTIMIZATION_MAX).contains(&level)
        {
            return Err(AppError::validation_failed("settings.invalid_png_level"));
        }
        let row: Option<(String, String)> =
            sqlx::query_as("SELECT compression_preset, settings FROM users WHERE id = ?")
                .bind(user_id)
                .fetch_optional(self.db.pool())
                .await?;
        let (current_preset, settings_json) = row.ok_or(AppError::NotFound)?;
        let mut settings: Value =
            serde_json::from_str(&settings_json).unwrap_or(Value::Object(Default::default()));
        let merged = settings
            .as_object_mut()
            .ok_or_else(|| AppError::validation_failed("auth.settings_not_object"))?;
        if let Some(quality) = jpeg_quality {
            merged.insert("jpeg_quality".to_string(), Value::from(u64::from(quality)));
        }
        if let Some(level) = png_level {
            merged.insert("png_level".to_string(), Value::from(u64::from(level)));
        }
        if let Some(strip) = strip_metadata {
            merged.insert("strip_metadata".to_string(), Value::from(strip));
        }
        if let Some(keep) = keep_original {
            merged.insert("keep_original".to_string(), Value::from(keep));
        }
        let new_preset = preset.unwrap_or(current_preset);
        let settings_json = serde_json::to_string(&settings)?;
        sqlx::query(
            "UPDATE users SET compression_preset = ?, settings = ?, updated_at = ? \
             WHERE id = ?",
        )
        .bind(&new_preset)
        .bind(&settings_json)
        .bind(now_epoch_ms())
        .bind(user_id)
        .execute(self.db.pool())
        .await?;
        self.get_compression_settings(user_id).await
    }

    /// Storage usage for `GET /api/v1/storage/usage`
    /// (Phase 1, item 1.3; FL-57 adds the effective cap). Live
    /// aggregates; `used_bytes` and the per-category sums count current
    /// versions only (the [`AuthService::quota`] rule); the sums are
    /// grouped by the stored `files.category` value. `total_bytes` is
    /// the effective cap; `quota_user_editable` is the deployment flag.
    pub async fn storage_usage(&self, user_id: &str) -> AppResult<StorageUsage> {
        let quota = self.quota(user_id).await?;
        let rows: Vec<(String, i64)> = sqlx::query_as(
            "SELECT f.category, COALESCE(SUM(v.size_bytes), 0) FROM files f \
             JOIN versions v ON v.id = f.current_version_id \
             WHERE f.owner_id = ? AND f.is_deleted = 0 GROUP BY f.category",
        )
        .bind(user_id)
        .fetch_all(self.db.pool())
        .await?;
        let mut by_category = StorageByCategory::default();
        for (category, bytes) in rows {
            let bytes = u64::try_from(bytes).unwrap_or(0);
            match category.as_str() {
                "image" => by_category.image += bytes,
                "video" => by_category.video += bytes,
                "audio" => by_category.audio += bytes,
                _ => by_category.other += bytes,
            }
        }
        Ok(StorageUsage {
            used_bytes: quota.used_bytes,
            versions_bytes: quota.versions_bytes,
            by_category,
            calculated_at: now_epoch_ms(),
            total_bytes: quota.quota_bytes.unwrap_or(self.config.default_quota_bytes),
            quota_user_editable: self.config.quota_user_editable,
        })
    }
}

/// Validate a locale code against the supported list (`config.rs` —
/// the single server-side list, mirroring the frontend picker).
/// Anything else is a 422 naming the field.
pub fn validate_locale(locale: &str) -> AppResult<()> {
    if SUPPORTED_LOCALES.contains(&locale) {
        Ok(())
    } else {
        Err(AppError::validation_failed("settings.invalid_locale"))
    }
}

/// Validate an appearance theme (`light` / `dark` / `system`).
pub fn validate_theme(theme: &str) -> AppResult<()> {
    if SUPPORTED_THEMES.contains(&theme) {
        Ok(())
    } else {
        Err(AppError::validation_failed("settings.invalid_theme"))
    }
}

/// Validate a compression preset name against the data file
/// (`data/compression-presets.json` — the single source of truth for
/// preset names, never a re-listed literal array).
fn validate_compression_preset_name(preset: &str) -> AppResult<()> {
    if valid_compression_presets()?
        .iter()
        .any(|name| name == preset)
    {
        Ok(())
    } else {
        Err(AppError::validation_failed(
            "settings.invalid_compression_preset",
        ))
    }
}

/// Validate one known settings key against the named config constants.
/// Unknown keys pass (forward compatibility); known keys must have the
/// right JSON type and range, or the whole patch is rejected.
fn validate_setting_value(key: &str, value: &Value) -> AppResult<()> {
    let invalid = || AppError::validation_failed("auth.invalid_setting_value");
    match key {
        "jpeg_quality" => {
            let quality = value.as_u64().ok_or_else(invalid)?;
            if quality < u64::from(JPEG_QUALITY_MIN) || quality > u64::from(JPEG_QUALITY_MAX) {
                return Err(invalid());
            }
        }
        // Phase 1, item 1.11: the wire key is `png_level` (the route
        // merges the flat field as `png_level` and the compression
        // service reads `png_level`), but this validator used to check
        // only `png_optimization` — so a `png_level` value saved via
        // the removed `PATCH /v1/users/me` fell into the pass-through arm and
        // bypassed range validation entirely. Both spellings are
        // validated now; `png_optimization` stays accepted for any
        // client that already sends it.
        "png_level" | "png_optimization" => {
            let level = value.as_u64().ok_or_else(invalid)?;
            if level < u64::from(PNG_OPTIMIZATION_MIN) || level > u64::from(PNG_OPTIMIZATION_MAX) {
                return Err(invalid());
            }
        }
        "strip_metadata" | "keep_original" if !value.is_boolean() => {
            return Err(invalid());
        }
        _ => {}
    }
    Ok(())
}

/// Whether a sqlx error is a UNIQUE-constraint violation (duplicate
/// email on registration). SQLite reports it as
/// [`SQLITE_UNIQUE_CONSTRAINT_CODE`]; the message text is never
/// inspected for anything else.
fn is_unique_violation(err: &sqlx::Error) -> bool {
    match err {
        sqlx::Error::Database(db_err) => db_err
            .code()
            .is_some_and(|code| code == SQLITE_UNIQUE_CONSTRAINT_CODE),
        _ => false,
    }
}

/// Insert a session row inside the caller's transaction and return the
/// raw cookie token. Only the SHA-256 hash is stored (NFR-S1).
async fn create_session_in_tx(
    tx: &mut Transaction<'_, Sqlite>,
    user_id: &str,
    expiry_secs: u64,
) -> AppResult<CreatedSession> {
    let raw_token = generate_token_hex(SESSION_TOKEN_BYTES);
    let token_hash = sha256_hex(raw_token.as_bytes());
    let now_ms = now_epoch_ms();
    let expires_at_ms = now_ms.saturating_add(
        i64::try_from(expiry_secs)
            .unwrap_or(0)
            .saturating_mul(MILLIS_PER_SECOND),
    );
    sqlx::query(
        "INSERT INTO sessions (id, user_id, token_hash, created_at, expires_at) \
         VALUES (?, ?, ?, ?, ?)",
    )
    .bind(Id::new().to_string())
    .bind(user_id)
    .bind(&token_hash)
    .bind(now_ms)
    .bind(expires_at_ms)
    .execute(&mut **tx)
    .await?;
    Ok(CreatedSession {
        token: raw_token,
        expires_at_ms,
    })
}

// ---------------------------------------------------------------------------
// Sessions, JWTs, API keys, upload tokens (second impl block: credentials)
// ---------------------------------------------------------------------------

impl AuthService {
    // -- web sessions ---------------------------------------------------------

    /// Resolve a raw cookie token to `(user_id, session_id)`. The token
    /// must exist, be unrevoked and unexpired; `last_used_at` is
    /// refreshed on every successful lookup.
    pub async fn authenticate_session(&self, raw_token: &str) -> AppResult<(String, String)> {
        let token_hash = sha256_hex(raw_token.as_bytes());
        let now_ms = now_epoch_ms();
        let row: Option<(String, String)> = sqlx::query_as(
            "SELECT user_id, id FROM sessions \
             WHERE token_hash = ? AND revoked_at IS NULL AND expires_at > ?",
        )
        .bind(&token_hash)
        .bind(now_ms)
        .fetch_optional(self.db.pool())
        .await?;
        let (user_id, session_id) = row.ok_or(AppError::Unauthorized)?;
        sqlx::query("UPDATE sessions SET last_used_at = ? WHERE id = ?")
            .bind(now_ms)
            .bind(&session_id)
            .execute(self.db.pool())
            .await?;
        Ok((user_id, session_id))
    }

    /// Revoke every session of a user (used by admin tooling and by the
    /// password-change path, which revokes all *other* sessions).
    /// Returns the number of sessions revoked.
    pub async fn revoke_all_sessions(&self, user_id: &str) -> AppResult<u64> {
        let revoked = sqlx::query(
            "UPDATE sessions SET revoked_at = ? \
             WHERE user_id = ? AND revoked_at IS NULL",
        )
        .bind(now_epoch_ms())
        .bind(user_id)
        .execute(self.db.pool())
        .await?
        .rows_affected();
        Ok(revoked)
    }

    // -- Bearer JWTs ----------------------------------------------------------

    /// Issue a login API JWT for `user_id` (`kind = "api"`, HS256,
    /// lifetime from `config.api_jwt_lifetime_secs`). It carries every
    /// scope in the catalogue: it represents the user, not a restricted
    /// key. It is short-lived and is NOT revoked on logout — the web
    /// session is the revocable credential; a leaked API JWT expires
    /// on its own within the configured lifetime.
    pub async fn issue_api_jwt(&self, user_id: &str) -> AppResult<String> {
        let now_secs = now_epoch_secs();
        let claims = ApiClaims {
            sub: user_id.to_string(),
            exp: now_secs.saturating_add(self.config.api_jwt_lifetime_secs),
            iat: now_secs,
            jti: Id::new().to_string(),
            kind: TOKEN_KIND_API.to_string(),
            scopes: valid_scopes()?.clone(),
        };
        encode_claims(&claims, jwt_secret(&self.config)?)
    }

    /// Verify a login API JWT. Rejects anything that is not a valid,
    /// unexpired `kind = "api"` token — including a minted upload JWT
    /// (`kind = "upload"`), which must never authenticate as a user.
    pub fn verify_api_jwt(&self, token: &str) -> AppResult<ApiClaims> {
        let claims = decode_claims::<ApiClaims>(token, jwt_secret(&self.config)?)?;
        if claims.kind != TOKEN_KIND_API {
            return Err(AppError::Unauthorized);
        }
        Ok(claims)
    }

    /// Verify a minted upload JWT. Rejects anything that is not a valid,
    /// unexpired `kind = "upload"` token — including a login API JWT.
    pub fn verify_upload_token(&self, token: &str) -> AppResult<UploadClaims> {
        let claims = decode_claims::<UploadClaims>(token, jwt_secret(&self.config)?)?;
        if claims.kind != TOKEN_KIND_UPLOAD {
            return Err(AppError::Unauthorized);
        }
        if claims.folder_id.is_empty() || claims.operations.is_empty() {
            return Err(AppError::Unauthorized);
        }
        Ok(claims)
    }

    // -- API keys (FR-E3) -----------------------------------------------------

    /// Create a scoped API key. The raw key (`odk_` + 32 random bytes,
    /// hex) is returned exactly once, in [`ApiKeyCreated`]; only its
    /// SHA-256 hash is stored. Creation is recorded as
    /// `auth.api_key_created` in the same transaction.
    pub async fn create_api_key(&self, params: CreateApiKeyParams<'_>) -> AppResult<ApiKeyCreated> {
        let CreateApiKeyParams {
            owner_id,
            name,
            scopes,
            root_folder_id,
            origins,
            actor_ip,
            user_agent,
        } = params;
        let scopes = validate_scopes(scopes)?;
        let origins = validate_origins(origins)?;
        let name = match name {
            Some(name) if !name.trim().is_empty() => {
                if name.chars().count() > crate::config::API_KEY_NAME_MAX_CHARS {
                    return Err(AppError::validation_failed("auth.invalid_api_key_name"));
                }
                Some(name.trim().to_string())
            }
            _ => None,
        };
        if let Some(folder_id) = root_folder_id {
            ensure_folder_owned(self.db.pool(), folder_id, owner_id).await?;
        }
        let raw_key = format!("{API_KEY_PREFIX}{}", generate_token_hex(API_KEY_BYTES));
        let key_hash = sha256_hex(raw_key.as_bytes());
        let key_id = Id::new().to_string();
        let now_ms = now_epoch_ms();
        let mut tx = self.db.pool().begin().await?;
        sqlx::query(
            "INSERT INTO api_keys (id, key_hash, owner_id, scopes, root_folder_id, \
             origins, name, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&key_id)
        .bind(&key_hash)
        .bind(owner_id)
        .bind(join_csv(&scopes))
        .bind(root_folder_id)
        .bind(join_csv(&origins))
        .bind(&name)
        .bind(now_ms)
        .execute(&mut *tx)
        .await?;
        crate::audit::record(
            &mut tx,
            &auth_event(
                "auth.api_key_created",
                Some(owner_id),
                Outcome::Success,
                actor_ip,
                user_agent,
                serde_json::json!({ "api_key_id": key_id }),
            ),
        )
        .await?;
        tx.commit().await?;
        Ok(ApiKeyCreated {
            id: key_id,
            name,
            raw_key,
            scopes,
            root_folder_id: root_folder_id.map(ToString::to_string),
            origins,
            created_at: now_ms,
        })
    }

    /// List the caller's API keys, newest first, cursor-paginated
    /// (FR-F8). The raw key is never in the result (FR-E3).
    pub async fn list_api_keys(
        &self,
        owner_id: &str,
        params: &PageParams,
        order: SortOrder,
    ) -> AppResult<Page<ApiKeyInfo>> {
        let page_size = params.page_size();
        let fetch_limit = page_size.saturating_add(u32::try_from(PAGE_OVERFETCH_ROWS).unwrap_or(1));
        let cursor = params.cursor()?;
        let mut query = sqlx::QueryBuilder::new(
            "SELECT id, name, scopes, root_folder_id, origins, created_at, \
             last_used_at, revoked_at FROM api_keys WHERE owner_id = ",
        );
        query.push_bind(owner_id);
        if let Some(cursor) = &cursor {
            let op = order.keyset_op();
            query.push(" AND (created_at ");
            query.push(op);
            query.push(" ");
            query.push_bind(cursor.created_at_ms);
            query.push(" OR (created_at = ");
            query.push_bind(cursor.created_at_ms);
            query.push(" AND id ");
            query.push(op);
            query.push(" ");
            query.push_bind(&cursor.id);
            query.push("))");
        }
        query.push(" ORDER BY created_at ");
        query.push(order.sql());
        query.push(", id ");
        query.push(order.sql());
        query.push(" LIMIT ");
        query.push_bind(i64::from(fetch_limit));
        let rows: Vec<ApiKeyRow> = query.build_query_as().fetch_all(self.db.pool()).await?;
        let has_next = rows.len() > page_size as usize;
        let items: Vec<ApiKeyInfo> = rows
            .into_iter()
            .take(page_size as usize)
            .map(ApiKeyRow::into_info)
            .collect();
        let next_page_token = if has_next {
            items.last().map(|last| {
                Cursor {
                    created_at_ms: last.created_at,
                    id: last.id.clone(),
                }
                .encode()
            })
        } else {
            None
        };
        Ok(Page {
            items,
            next_page_token,
        })
    }

    /// Revoke an API key (FR-E3: instantly revocable). A soft revoke
    /// (`revoked_at`); the row stays for the audit trail. Recorded as
    /// `auth.api_key_revoked` in the same transaction.
    pub async fn revoke_api_key(
        &self,
        owner_id: &str,
        key_id: &str,
        actor_ip: Option<&str>,
        user_agent: Option<&str>,
    ) -> AppResult<()> {
        let mut tx = self.db.pool().begin().await?;
        let revoked = sqlx::query(
            "UPDATE api_keys SET revoked_at = ? \
             WHERE id = ? AND owner_id = ? AND revoked_at IS NULL",
        )
        .bind(now_epoch_ms())
        .bind(key_id)
        .bind(owner_id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if revoked == 0 {
            return Err(AppError::NotFound);
        }
        crate::audit::record(
            &mut tx,
            &auth_event(
                "auth.api_key_revoked",
                Some(owner_id),
                Outcome::Success,
                actor_ip,
                user_agent,
                serde_json::json!({ "api_key_id": key_id }),
            ),
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Verify a raw API key (FR-E3). The key must carry the `odk_`
    /// prefix and match a stored, unrevoked hash; `last_used_at` is
    /// refreshed. A failed verification records `system.access_denied`
    /// (FR-L2: denied attempts are events too) without storing the
    /// presented key — only its absence from the table is recorded.
    pub async fn verify_api_key(&self, raw_key: &str) -> AppResult<ApiKeyAuth> {
        let Some(key_body) = raw_key.strip_prefix(API_KEY_PREFIX) else {
            return Err(AppError::Unauthorized);
        };
        if key_body.is_empty() {
            return Err(AppError::Unauthorized);
        }
        let key_hash = sha256_hex(raw_key.as_bytes());
        let row: Option<(String, String, String, Option<String>, String)> = sqlx::query_as(
            "SELECT id, owner_id, scopes, root_folder_id, origins FROM api_keys \
             WHERE key_hash = ? AND revoked_at IS NULL",
        )
        .bind(&key_hash)
        .fetch_optional(self.db.pool())
        .await?;
        let Some((key_id, owner_id, scopes, root_folder_id, origins)) = row else {
            let _ = record_standalone_event(
                &self.db,
                &ActivityEvent {
                    actor_id: None,
                    actor_kind: ActorKind::User,
                    actor_label: None,
                    actor_ip: None,
                    user_agent: None,
                    action: "system.access_denied".to_string(),
                    target_type: Some("api_key".to_string()),
                    target_id: None,
                    file_id: None,
                    outcome: Outcome::Denied,
                    file_name_snapshot: None,
                    file_path_snapshot: None,
                    version_id: None,
                    details: serde_json::json!({ "reason": "invalid_api_key" }),
                    correlation_id: Some(Id::new().to_string()),
                },
            )
            .await;
            return Err(AppError::Unauthorized);
        };
        sqlx::query("UPDATE api_keys SET last_used_at = ? WHERE id = ?")
            .bind(now_epoch_ms())
            .bind(&key_id)
            .execute(self.db.pool())
            .await?;
        Ok(ApiKeyAuth {
            key_id,
            owner_id,
            scopes: split_csv(&scopes),
            root_folder_id,
            origins: split_csv(&origins),
        })
    }

    // -- upload tokens (FR-E4) -------------------------------------------------

    /// Mint a short-lived upload JWT from a verified API key. The token
    /// is scoped to one folder (which must belong to the key owner and,
    /// when the key has a `root_folder_id`, lie inside it) and one
    /// operation set. The lifetime defaults to the configured upload-JWT
    /// lifetime and is clamped to the FR-E4 range (5–15 minutes).
    /// Minting requires the `files:write` or `uploads:create` scope on
    /// the key. A full API key must never reach browser JavaScript —
    /// only this token does (AC25).
    pub async fn mint_upload_token(
        &self,
        key: &ApiKeyAuth,
        folder_id: &str,
        operations: Option<Vec<String>>,
        lifetime_secs: Option<u64>,
    ) -> AppResult<UploadToken> {
        if !key.has_scope("files:write") && !key.has_scope("uploads:create") {
            return Err(AppError::Forbidden);
        }
        ensure_folder_owned(self.db.pool(), folder_id, &key.owner_id).await?;
        if let Some(root_folder_id) = &key.root_folder_id {
            ensure_folder_within_root(self.db.pool(), folder_id, root_folder_id).await?;
        }
        let operations = match operations {
            Some(operations) if !operations.is_empty() => {
                for operation in &operations {
                    if !valid_upload_operations()?
                        .iter()
                        .any(|known| known == operation)
                    {
                        return Err(AppError::validation_failed("auth.unknown_upload_operation"));
                    }
                }
                operations
            }
            _ => vec!["upload".to_string()],
        };
        let lifetime_secs = lifetime_secs
            .unwrap_or(self.config.upload_jwt_lifetime_secs)
            .clamp(UPLOAD_JWT_LIFETIME_SECS_MIN, UPLOAD_JWT_LIFETIME_SECS_MAX);
        let now_secs = now_epoch_secs();
        let claims = UploadClaims {
            sub: key.owner_id.clone(),
            exp: now_secs.saturating_add(lifetime_secs),
            iat: now_secs,
            jti: Id::new().to_string(),
            kind: TOKEN_KIND_UPLOAD.to_string(),
            folder_id: folder_id.to_string(),
            operations: operations.clone(),
            api_key_id: key.key_id.clone(),
        };
        let token = encode_claims(&claims, jwt_secret(&self.config)?)?;
        Ok(UploadToken {
            token,
            expires_at: i64::try_from(claims.exp).unwrap_or(0),
            expires_in_secs: lifetime_secs,
            folder_id: folder_id.to_string(),
            operations,
        })
    }

    // -- credential resolution -------------------------------------------------

    /// Resolve the caller's credential to an [`AuthContext`], trying in
    /// order: session cookie, Bearer API JWT, API key. A present but
    /// invalid credential is an error — it never falls through to the
    /// next kind, so a stolen/expired cookie cannot silently become an
    /// anonymous call. No credential at all is also an error.
    pub async fn authenticate(
        &self,
        session_token: Option<&str>,
        bearer_token: Option<&str>,
        api_key: Option<&str>,
    ) -> AppResult<AuthContext> {
        let (user_id, method, scopes, api_key_id, root_folder_id) =
            if let Some(raw_session) = session_token {
                let (user_id, _session_id) = self.authenticate_session(raw_session).await?;
                (
                    user_id,
                    AuthMethod::Session,
                    valid_scopes()?.clone(),
                    None,
                    None,
                )
            } else if let Some(token) = bearer_token {
                let claims = self.verify_api_jwt(token)?;
                (claims.sub, AuthMethod::ApiJwt, claims.scopes, None, None)
            } else if let Some(raw_key) = api_key {
                let key = self.verify_api_key(raw_key).await?;
                (
                    key.owner_id.clone(),
                    AuthMethod::ApiKey,
                    key.scopes.clone(),
                    Some(key.key_id.clone()),
                    key.root_folder_id.clone(),
                )
            } else {
                return Err(AppError::Unauthorized);
            };
        Ok(AuthContext {
            user_id: user_id.clone(),
            method,
            is_admin: self.user_is_admin(&user_id).await?,
            scopes,
            api_key_id,
            root_folder_id,
        })
    }

    /// Whether `user_id` has the `admin` role (drives
    /// `AuthContext::is_admin` and the `CurrentUser` the auth
    /// middleware inserts for other streams).
    async fn user_is_admin(&self, user_id: &str) -> AppResult<bool> {
        let role: Option<String> = sqlx::query_scalar("SELECT role FROM users WHERE id = ?")
            .bind(user_id)
            .fetch_optional(self.db.pool())
            .await?;
        Ok(role.as_deref() == Some("admin"))
    }
}

// ---------------------------------------------------------------------------
// JWT encode/decode (jsonwebtoken 12, HS256, rust_crypto backend)
// ---------------------------------------------------------------------------

/// Encode claims to a signed JWT. In jsonwebtoken 12 `from_secret`
/// returns a `Result` (it rejects empty HMAC keys); the error is
/// internal — the secret itself is never logged or returned.
fn encode_claims<T: Serialize>(claims: &T, secret: &str) -> AppResult<String> {
    let key = jsonwebtoken::EncodingKey::from_secret(secret.as_bytes())
        .map_err(|_| AppError::Internal)?;
    jsonwebtoken::encode(&jsonwebtoken::Header::default(), claims, &key)
        .map_err(|_| AppError::Internal)
}

/// Decode and verify a JWT. Any failure — bad signature, wrong
/// algorithm, expired, malformed — is `Unauthorized`, with no detail
/// leaked to the caller.
fn decode_claims<T: serde::de::DeserializeOwned>(token: &str, secret: &str) -> AppResult<T> {
    let key = jsonwebtoken::DecodingKey::from_secret(secret.as_bytes())
        .map_err(|_| AppError::Unauthorized)?;
    let validation = jsonwebtoken::Validation {
        validate_exp: true,
        ..Default::default()
    };
    jsonwebtoken::decode::<T>(token, &key, &validation)
        .map(|data| data.claims)
        .map_err(|_| AppError::Unauthorized)
}

// ---------------------------------------------------------------------------
// Folder ownership / scoping
// ---------------------------------------------------------------------------

/// The folder must exist and belong to `owner_id`. A missing folder
/// and another user's folder both return `NotFound` (no existence leak).
async fn ensure_folder_owned(
    pool: &sqlx::SqlitePool,
    folder_id: &str,
    owner_id: &str,
) -> AppResult<()> {
    let owner: Option<String> = sqlx::query_scalar("SELECT owner_id FROM folders WHERE id = ?")
        .bind(folder_id)
        .fetch_optional(pool)
        .await?;
    match owner {
        Some(found) if found == owner_id => Ok(()),
        _ => Err(AppError::NotFound),
    }
}

/// The folder must be `root_folder_id` itself or a descendant of it.
/// Walks the parent chain with a bounded depth guard
/// (`FOLDER_MAX_DEPTH`); a folder outside the root is `Forbidden`.
async fn ensure_folder_within_root(
    pool: &sqlx::SqlitePool,
    folder_id: &str,
    root_folder_id: &str,
) -> AppResult<()> {
    let mut current = folder_id.to_string();
    for _ in 0..FOLDER_MAX_DEPTH {
        if current == root_folder_id {
            return Ok(());
        }
        let parent: Option<Option<String>> =
            sqlx::query_scalar("SELECT parent_id FROM folders WHERE id = ?")
                .bind(&current)
                .fetch_optional(pool)
                .await?;
        match parent {
            Some(Some(parent_id)) => current = parent_id,
            _ => break,
        }
    }
    Err(AppError::Forbidden)
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::DEFAULT_QUOTA_BYTES;
    use sqlx::SqlitePool;

    /// Test-only secret; never a real secret.
    const TEST_SECRET: &str = "test-only-secret-key-for-auth-service";

    /// Test-only user password (inside the configured length bounds).
    const TEST_PASSWORD: &str = "correct-horse-battery-staple";

    /// Build a service backed by an in-memory SQLite database with the
    /// full migration set applied.
    async fn test_service() -> AuthService {
        let pool = SqlitePool::connect("sqlite::memory:")
            .await
            .expect("in-memory pool");
        sqlx::migrate!("../../migrations")
            .run(&pool)
            .await
            .expect("migrations must run");
        let mut vars = std::collections::HashMap::new();
        vars.insert("OPEN_DRIVE_SECRET_KEY".to_string(), TEST_SECRET.to_string());
        let config = Arc::new(Config::from_map(&vars).expect("test config"));
        AuthService::new(Db::from_pool(pool), config, RateLimiter::new())
    }

    /// Register one user and return the profile.
    async fn registered_user(service: &AuthService) -> UserProfile {
        let (profile, _, _) = service
            .register("ada@example.com", TEST_PASSWORD, Some("Ada"), None, None)
            .await
            .expect("registration must work");
        profile
    }

    /// Create one folder owned by `owner_id` and return its id.
    async fn owned_folder(service: &AuthService, owner_id: &str) -> String {
        let folder_id = Id::new().to_string();
        sqlx::query(
            "INSERT INTO folders (id, parent_id, owner_id, name, created_at, updated_at) \
             VALUES (?, NULL, ?, 'test-folder', ?, ?)",
        )
        .bind(&folder_id)
        .bind(owner_id)
        .bind(now_epoch_ms())
        .bind(now_epoch_ms())
        .execute(service.db().pool())
        .await
        .expect("folder insert must work");
        folder_id
    }

    #[test]
    fn email_validation_accepts_a_normal_address_and_rejects_shapes() {
        assert_eq!(
            validate_email("  Ada@Example.COM ").expect("valid email"),
            "ada@example.com"
        );
        assert!(validate_email("not-an-email").is_err());
        assert!(validate_email("a@b").is_err());
        assert!(validate_email("a b@example.com").is_err());
        assert!(validate_email("").is_err());
    }

    #[test]
    fn password_validation_enforces_the_configured_bounds() {
        assert!(validate_password(TEST_PASSWORD).is_ok());
        assert!(validate_password("short").is_err());
        let too_long = "x".repeat(PASSWORD_MAX_CHARS + 1);
        assert!(validate_password(&too_long).is_err());
    }

    #[test]
    fn rate_limiter_blocks_after_the_budget_and_is_per_key() {
        let limiter = RateLimiter::new();
        let key = "login:203.0.113.1";
        let other_key = "login:203.0.113.2";
        assert!(!limiter.is_limited(key, 2, 60));
        limiter.record(key, 60);
        assert!(!limiter.is_limited(key, 2, 60));
        limiter.record(key, 60);
        assert!(limiter.is_limited(key, 2, 60));
        assert!(!limiter.is_limited(other_key, 2, 60));
    }

    #[test]
    fn try_acquire_records_within_budget_and_blocks_past_it() {
        // Phase 1, item 1.10: the upload/search limiter consumes one
        // attempt per request and refuses past the budget.
        let limiter = RateLimiter::new();
        let key = upload_create_rate_limit_key("user-1");
        let other_key = upload_create_rate_limit_key("user-2");
        assert!(limiter.try_acquire(&key, 2, 60));
        assert!(limiter.try_acquire(&key, 2, 60));
        assert!(!limiter.try_acquire(&key, 2, 60));
        // A limited key reports a positive Retry-After; an untouched
        // key reports zero.
        assert!(limiter.retry_after_secs(&key, 60) >= 1);
        assert!(limiter.retry_after_secs(&key, 60) <= 60);
        assert_eq!(limiter.retry_after_secs(&other_key, 60), 0);
        // Budgets are per key: the other user is unaffected.
        assert!(limiter.try_acquire(&other_key, 2, 60));
        // The key builders namespace upload and search separately, so
        // a search never consumes upload budget (or the reverse).
        assert_ne!(key, search_rate_limit_key("user-1"));
        assert!(limiter.try_acquire(&search_rate_limit_key("user-1"), 2, 60));
    }

    #[test]
    fn scope_catalogue_lists_the_documented_scopes_only() {
        let scopes = valid_scopes().expect("catalogue");
        assert!(scopes.contains(&"files:read".to_string()));
        assert!(scopes.contains(&"files:write".to_string()));
        assert!(scopes.contains(&"shares:create".to_string()));
        assert!(scopes.contains(&"uploads:create".to_string()));
        assert!(is_valid_scope("files:read").expect("scope check"));
        assert!(!is_valid_scope("files:delete").expect("scope check"));
        assert!(!is_valid_scope("admin:*").expect("scope check"));
        let operations = valid_upload_operations().expect("operations");
        assert_eq!(operations, &vec!["upload".to_string()]);
    }

    #[tokio::test]
    async fn register_then_login_issues_a_session_and_an_api_jwt() {
        let service = test_service().await;
        let (profile, session, api_jwt) = service
            .register("ada@example.com", TEST_PASSWORD, Some("Ada"), None, None)
            .await
            .expect("registration must work");
        assert_eq!(profile.email, "ada@example.com");
        assert_eq!(profile.role, "user");
        assert_eq!(profile.compression_preset, COMPRESSION_PRESET_DEFAULT);
        assert!(!session.token.is_empty());
        let (user_id, _session_id) = service
            .authenticate_session(&session.token)
            .await
            .expect("session must resolve");
        assert_eq!(user_id, profile.id);
        let claims = service.verify_api_jwt(&api_jwt).expect("jwt must verify");
        assert_eq!(claims.sub, profile.id);
        assert_eq!(claims.kind, TOKEN_KIND_API);
        // The same token must NOT verify as an upload token.
        assert!(service.verify_upload_token(&api_jwt).is_err());
    }

    #[tokio::test]
    async fn duplicate_email_registration_conflicts() {
        let service = test_service().await;
        registered_user(&service).await;
        let err = service
            .register("ada@example.com", TEST_PASSWORD, None, None, None)
            .await
            .expect_err("duplicate email must fail");
        assert_eq!(err.code(), "conflict");
    }

    #[tokio::test]
    async fn wrong_password_is_unauthorized_and_logged() {
        let service = test_service().await;
        let profile = registered_user(&service).await;
        let err = service
            .login(
                "ada@example.com",
                "wrong-password",
                Some("203.0.113.1"),
                None,
            )
            .await
            .expect_err("wrong password must fail");
        assert_eq!(err.code(), "unauthorized");
        let failures: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM activity_events \
             WHERE event_type = 'auth.login_failure' AND actor_id = ?",
        )
        .bind(&profile.id)
        .fetch_one(service.db().pool())
        .await
        .expect("count failures");
        assert_eq!(failures, 1);
    }

    #[tokio::test]
    async fn unknown_email_login_is_unauthorized_and_logged_without_an_actor() {
        let service = test_service().await;
        let err = service
            .login(
                "ghost@example.com",
                TEST_PASSWORD,
                Some("203.0.113.1"),
                None,
            )
            .await
            .expect_err("unknown email must fail");
        assert_eq!(err.code(), "unauthorized");
        let failures: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM activity_events \
             WHERE event_type = 'auth.login_failure' AND actor_id IS NULL",
        )
        .fetch_one(service.db().pool())
        .await
        .expect("count failures");
        assert_eq!(failures, 1);
    }

    #[tokio::test]
    async fn login_rate_limit_blocks_after_five_failures() {
        let service = test_service().await;
        registered_user(&service).await;
        for _ in 0..AUTH_RATE_LIMIT_MAX_ATTEMPTS {
            let err = service
                .login(
                    "ada@example.com",
                    "wrong-password",
                    Some("203.0.113.9"),
                    None,
                )
                .await
                .expect_err("wrong password must fail");
            assert_eq!(err.code(), "unauthorized");
        }
        let err = service
            .login(
                "ada@example.com",
                "wrong-password",
                Some("203.0.113.9"),
                None,
            )
            .await
            .expect_err("sixth attempt must be rate limited");
        assert_eq!(err.code(), "rate_limited");
        // A denied (rate-limited) attempt is recorded too (FR-L2).
        let denied: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM activity_events \
             WHERE event_type = 'auth.login_failure' AND outcome = 'denied'",
        )
        .fetch_one(service.db().pool())
        .await
        .expect("count denied");
        assert_eq!(denied, 1);
    }

    #[tokio::test]
    async fn logout_revokes_the_session_server_side() {
        let service = test_service().await;
        let profile = registered_user(&service).await;
        let (_, session, _) = service
            .login("ada@example.com", TEST_PASSWORD, None, None)
            .await
            .expect("login must work");
        let (user_id, session_id) = service
            .authenticate_session(&session.token)
            .await
            .expect("session must resolve");
        assert_eq!(user_id, profile.id);
        service
            .logout(&session_id, None, None)
            .await
            .expect("logout must work");
        assert!(service.authenticate_session(&session.token).await.is_err());
        let logouts: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM activity_events WHERE event_type = 'auth.logout'",
        )
        .fetch_one(service.db().pool())
        .await
        .expect("count logouts");
        assert_eq!(logouts, 1);
    }

    #[tokio::test]
    async fn change_password_revokes_other_sessions_and_keeps_the_current_one() {
        let service = test_service().await;
        registered_user(&service).await;
        let (_, first_session, _) = service
            .login("ada@example.com", TEST_PASSWORD, None, None)
            .await
            .expect("first login must work");
        let (_, second_session, _) = service
            .login("ada@example.com", TEST_PASSWORD, None, None)
            .await
            .expect("second login must work");
        let (user_id, current_session_id) = service
            .authenticate_session(&second_session.token)
            .await
            .expect("second session must resolve");
        let err = service
            .change_password(
                &user_id,
                "not-the-password",
                "new-password-123",
                None,
                None,
                None,
            )
            .await
            .expect_err("wrong current password must fail");
        assert_eq!(err.code(), "unauthorized");
        service
            .change_password(
                &user_id,
                TEST_PASSWORD,
                "new-password-123",
                Some(&current_session_id),
                None,
                None,
            )
            .await
            .expect("password change must work");
        // The other session is revoked; the current one still works.
        assert!(
            service
                .authenticate_session(&first_session.token)
                .await
                .is_err()
        );
        assert!(
            service
                .authenticate_session(&second_session.token)
                .await
                .is_ok()
        );
        // The old password no longer works; the new one does.
        assert!(
            service
                .login("ada@example.com", TEST_PASSWORD, None, None)
                .await
                .is_err()
        );
        assert!(
            service
                .login("ada@example.com", "new-password-123", None, None)
                .await
                .is_ok()
        );
    }

    #[tokio::test]
    async fn update_profile_validates_preset_and_settings() {
        let service = test_service().await;
        let profile = registered_user(&service).await;
        let err = service
            .update_profile(
                &profile.id,
                &UpdateProfilePatch {
                    compression_preset: Some("ultra".to_string()),
                    ..UpdateProfilePatch::default()
                },
            )
            .await
            .expect_err("unknown preset must fail");
        assert_eq!(err.code(), "validation_failed");
        let err = service
            .update_profile(
                &profile.id,
                &UpdateProfilePatch {
                    settings: Some(serde_json::json!({ "jpeg_quality": 10 })),
                    ..UpdateProfilePatch::default()
                },
            )
            .await
            .expect_err("out-of-range jpeg quality must fail");
        assert_eq!(err.code(), "validation_failed");
        let updated = service
            .update_profile(
                &profile.id,
                &UpdateProfilePatch {
                    display_name: Some("Ada Lovelace".to_string()),
                    compression_preset: Some("maximum".to_string()),
                    settings: Some(serde_json::json!({ "jpeg_quality": 80 })),
                },
            )
            .await
            .expect("valid patch must work");
        assert_eq!(updated.display_name, "Ada Lovelace");
        assert_eq!(updated.compression_preset, "maximum");
        assert_eq!(updated.settings["jpeg_quality"], 80);
    }

    #[tokio::test]
    async fn quota_reports_zero_usage_for_a_new_user() {
        let service = test_service().await;
        let profile = registered_user(&service).await;
        let quota = service.quota(&profile.id).await.expect("quota must work");
        assert_eq!(quota.used_bytes, 0);
        assert_eq!(quota.versions_bytes, 0);
        // FL-57: a new user has no stored override, so the effective
        // cap is the deployment default (100 GB) — never unlimited.
        assert!(!quota.unlimited);
        assert_eq!(quota.quota_bytes, Some(DEFAULT_QUOTA_BYTES));
    }

    #[tokio::test]
    async fn storage_usage_reports_the_effective_cap() {
        let service = test_service().await;
        let profile = registered_user(&service).await;
        let usage = service
            .storage_usage(&profile.id)
            .await
            .expect("usage must work");
        assert_eq!(usage.used_bytes, 0);
        assert_eq!(usage.total_bytes, DEFAULT_QUOTA_BYTES);
        assert!(usage.quota_user_editable);
    }

    #[tokio::test]
    async fn keep_original_round_trips_through_compression_settings() {
        // Review-fix item 11: the setting returns (the Phase 1
        // removal is reversed). The default is the preset row's value
        // (`true` for every preset in the data file); an explicit
        // `false` is stored and resolved.
        let service = test_service().await;
        let profile = registered_user(&service).await;
        let settings = service
            .get_compression_settings(&profile.id)
            .await
            .expect("get must work");
        assert!(settings.keep_original);
        let updated = service
            .update_compression_settings(&profile.id, None, None, None, None, Some(false))
            .await
            .expect("update must work");
        assert!(!updated.keep_original);
        let again = service
            .get_compression_settings(&profile.id)
            .await
            .expect("get must work");
        assert!(!again.keep_original);
    }

    #[tokio::test]
    async fn email_lookup_returns_only_id_email_and_name() {
        let service = test_service().await;
        let profile = registered_user(&service).await;
        let found = service
            .lookup_user_by_email("ADA@example.com")
            .await
            .expect("lookup must work");
        assert_eq!(found.id, profile.id);
        assert_eq!(found.email, "ada@example.com");
        assert_eq!(found.name, "Ada");
        // No match: 404 with the `user.not_found` code.
        let missing = service
            .lookup_user_by_email("nobody@example.com")
            .await
            .expect_err("unknown email must miss");
        assert_eq!(missing.code(), "user.not_found");
        assert_eq!(missing.status_code(), axum::http::StatusCode::NOT_FOUND);
        // A malformed email is a 422, not a 404.
        assert!(matches!(
            service.lookup_user_by_email("not-an-email").await,
            Err(AppError::ValidationFailed { .. })
        ));
    }

    #[tokio::test]
    async fn avatar_set_get_replace_delete() {
        // A 1x1 transparent PNG (magic bytes `infer` recognises).
        const PNG_1X1: &[u8] = &[
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78,
            0x9C, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00,
            0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];
        let service = test_service().await;
        let profile = registered_user(&service).await;
        let dir = std::env::temp_dir().join(format!("od-avatar-test-{}", Id::new()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let blobs = crate::storage::LocalBlobStore::new(dir.join("blobs"));
        // No avatar yet: no bytes, no URL in the profile.
        assert!(
            service
                .avatar_bytes(&blobs, &profile.id)
                .await
                .expect("read must work")
                .is_none()
        );
        assert!(
            service
                .get_typed_profile(&profile.id)
                .await
                .expect("profile must work")
                .avatar_url
                .is_none()
        );
        // A non-image is refused; an oversize image is refused.
        assert!(matches!(
            service
                .set_avatar(&blobs, &profile.id, b"not an image")
                .await,
            Err(AppError::ValidationFailed { .. })
        ));
        let oversize = vec![0x89u8; (service.config.avatar_max_bytes + 1) as usize];
        assert!(matches!(
            service.set_avatar(&blobs, &profile.id, &oversize).await,
            Err(AppError::PayloadTooLarge)
        ));
        // Set: bytes round-trip with the sniffed MIME, profile gains
        // the URL, and the avatar bytes do not count toward quota.
        let url = service
            .set_avatar(&blobs, &profile.id, PNG_1X1)
            .await
            .expect("set must work");
        assert_eq!(url, "/api/v1/account/avatar");
        let (bytes, mime) = service
            .avatar_bytes(&blobs, &profile.id)
            .await
            .expect("read must work")
            .expect("avatar must exist");
        assert_eq!(bytes, PNG_1X1);
        assert_eq!(mime, "image/png");
        assert_eq!(
            service
                .get_typed_profile(&profile.id)
                .await
                .expect("profile must work")
                .avatar_url
                .as_deref(),
            Some("/api/v1/account/avatar")
        );
        let usage = service
            .storage_usage(&profile.id)
            .await
            .expect("usage must work");
        assert_eq!(usage.used_bytes, 0);
        // Replace with the same bytes: still one avatar, one blob.
        service
            .set_avatar(&blobs, &profile.id, PNG_1X1)
            .await
            .expect("replace must work");
        let refcount: i64 = sqlx::query_scalar("SELECT ref_count FROM blobs WHERE owner_id = ?")
            .bind(&profile.id)
            .fetch_one(service.db().pool())
            .await
            .expect("blob row must exist");
        assert_eq!(refcount, 1);
        // Delete: bytes gone, URL gone, refcount released.
        service
            .delete_avatar(&profile.id)
            .await
            .expect("delete must work");
        assert!(
            service
                .avatar_bytes(&blobs, &profile.id)
                .await
                .expect("read must work")
                .is_none()
        );
        assert!(
            service
                .get_typed_profile(&profile.id)
                .await
                .expect("profile must work")
                .avatar_url
                .is_none()
        );
        // Deleting again is a no-op success.
        service
            .delete_avatar(&profile.id)
            .await
            .expect("second delete must work");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn settings_quota_override_and_reset() {
        let service = test_service().await;
        let profile = registered_user(&service).await;
        // Set a 1 GiB override: stored, and the effective cap follows.
        let updated = service
            .update_settings(&profile.id, None, None, None, Some(Some(1_073_741_824)))
            .await
            .expect("quota set must work");
        assert_eq!(updated.quota_bytes, Some(1_073_741_824));
        let quota = service.quota(&profile.id).await.expect("quota must work");
        assert_eq!(quota.quota_bytes, Some(1_073_741_824));
        // Reset to the default: stored NULL again.
        let reset = service
            .update_settings(&profile.id, None, None, None, Some(None))
            .await
            .expect("quota reset must work");
        assert_eq!(reset.quota_bytes, None);
        let quota = service.quota(&profile.id).await.expect("quota must work");
        assert_eq!(quota.quota_bytes, Some(DEFAULT_QUOTA_BYTES));
        // Zero is not a quota.
        assert!(matches!(
            service
                .update_settings(&profile.id, None, None, None, Some(Some(0)))
                .await,
            Err(AppError::ValidationFailed { .. })
        ));
    }

    #[tokio::test]
    async fn api_key_create_verify_list_revoke() {
        let service = test_service().await;
        let profile = registered_user(&service).await;
        let created = service
            .create_api_key(CreateApiKeyParams {
                owner_id: &profile.id,
                name: Some("CI key"),
                scopes: &["files:read".to_string(), "files:write".to_string()],
                root_folder_id: None,
                origins: &["https://example.com".to_string()],
                actor_ip: None,
                user_agent: None,
            })
            .await
            .expect("key creation must work");
        assert!(created.raw_key.starts_with(API_KEY_PREFIX));
        // Only the hash is stored: the raw key is not in the table.
        let stored_hash: String = sqlx::query_scalar("SELECT key_hash FROM api_keys WHERE id = ?")
            .bind(&created.id)
            .fetch_one(service.db().pool())
            .await
            .expect("fetch hash");
        assert_ne!(stored_hash, created.raw_key);
        assert_eq!(stored_hash, sha256_hex(created.raw_key.as_bytes()));
        let verified = service
            .verify_api_key(&created.raw_key)
            .await
            .expect("key must verify");
        assert_eq!(verified.owner_id, profile.id);
        assert!(verified.has_scope("files:read"));
        assert!(!verified.has_scope("shares:create"));
        // An unknown scope is rejected at creation.
        let err = service
            .create_api_key(CreateApiKeyParams {
                owner_id: &profile.id,
                name: None,
                scopes: &["files:delete".to_string()],
                root_folder_id: None,
                origins: &[],
                actor_ip: None,
                user_agent: None,
            })
            .await
            .expect_err("unknown scope must fail");
        assert_eq!(err.code(), "validation_failed");
        // Listing never reveals the key.
        let page = service
            .list_api_keys(&profile.id, &PageParams::default(), SortOrder::Desc)
            .await
            .expect("list must work");
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].name.as_deref(), Some("CI key"));
        let listed = serde_json::to_string(&page.items).expect("serialise list");
        assert!(!listed.contains(&created.raw_key));
        // Revoke, then verification fails.
        service
            .revoke_api_key(&profile.id, &created.id, None, None)
            .await
            .expect("revoke must work");
        assert!(service.verify_api_key(&created.raw_key).await.is_err());
        let page = service
            .list_api_keys(&profile.id, &PageParams::default(), SortOrder::Desc)
            .await
            .expect("list must work");
        assert!(page.items[0].revoked_at.is_some());
    }

    #[tokio::test]
    async fn upload_token_minting_is_scoped_clamped_and_kind_separated() {
        let service = test_service().await;
        let profile = registered_user(&service).await;
        let folder_id = owned_folder(&service, &profile.id).await;
        let read_only = service
            .create_api_key(CreateApiKeyParams {
                owner_id: &profile.id,
                name: None,
                scopes: &["files:read".to_string()],
                root_folder_id: None,
                origins: &[],
                actor_ip: None,
                user_agent: None,
            })
            .await
            .expect("read-only key must be created");
        let read_key = service
            .verify_api_key(&read_only.raw_key)
            .await
            .expect("read-only key must verify");
        // Minting requires files:write or uploads:create.
        let err = service
            .mint_upload_token(&read_key, &folder_id, None, None)
            .await
            .expect_err("read-only key must not mint");
        assert_eq!(err.code(), "forbidden");
        let write_key = service
            .create_api_key(CreateApiKeyParams {
                owner_id: &profile.id,
                name: None,
                scopes: &["files:write".to_string()],
                root_folder_id: None,
                origins: &[],
                actor_ip: None,
                user_agent: None,
            })
            .await
            .expect("write key must be created");
        let write_auth = service
            .verify_api_key(&write_key.raw_key)
            .await
            .expect("write key must verify");
        // A lifetime below the FR-E4 floor clamps up to 5 minutes.
        let token = service
            .mint_upload_token(&write_auth, &folder_id, None, Some(60))
            .await
            .expect("minting must work");
        assert_eq!(token.expires_in_secs, UPLOAD_JWT_LIFETIME_SECS_MIN);
        assert_eq!(token.folder_id, folder_id);
        assert_eq!(token.operations, vec!["upload".to_string()]);
        assert_eq!(token.token.matches('.').count(), 2);
        let claims = service
            .verify_upload_token(&token.token)
            .expect("upload token must verify");
        assert_eq!(claims.kind, TOKEN_KIND_UPLOAD);
        assert_eq!(claims.folder_id, folder_id);
        assert_eq!(claims.api_key_id, write_auth.key_id);
        // An upload token must NOT verify as an API JWT (kind separation).
        assert!(service.verify_api_jwt(&token.token).is_err());
        // A lifetime above the FR-E4 ceiling clamps down to 15 minutes.
        let token = service
            .mint_upload_token(&write_auth, &folder_id, None, Some(3600))
            .await
            .expect("minting must work");
        assert_eq!(token.expires_in_secs, UPLOAD_JWT_LIFETIME_SECS_MAX);
        // An unknown operation is rejected.
        let err = service
            .mint_upload_token(
                &write_auth,
                &folder_id,
                Some(vec!["delete_everything".to_string()]),
                None,
            )
            .await
            .expect_err("unknown operation must fail");
        assert_eq!(err.code(), "validation_failed");
    }

    #[tokio::test]
    async fn upload_token_respects_a_root_folder_restriction() {
        let service = test_service().await;
        let profile = registered_user(&service).await;
        let root_id = owned_folder(&service, &profile.id).await;
        let other_id = owned_folder(&service, &profile.id).await;
        let key = service
            .create_api_key(CreateApiKeyParams {
                owner_id: &profile.id,
                name: None,
                scopes: &["files:write".to_string()],
                root_folder_id: Some(&root_id),
                origins: &[],
                actor_ip: None,
                user_agent: None,
            })
            .await
            .expect("restricted key must be created");
        let auth = service
            .verify_api_key(&key.raw_key)
            .await
            .expect("key must verify");
        assert!(
            service
                .mint_upload_token(&auth, &root_id, None, None)
                .await
                .is_ok()
        );
        let err = service
            .mint_upload_token(&auth, &other_id, None, None)
            .await
            .expect_err("folder outside the root must fail");
        assert_eq!(err.code(), "forbidden");
    }

    #[tokio::test]
    async fn authenticate_prefers_session_and_rejects_an_invalid_cookie() {
        let service = test_service().await;
        let profile = registered_user(&service).await;
        let (_, session, api_jwt) = service
            .login("ada@example.com", TEST_PASSWORD, None, None)
            .await
            .expect("login must work");
        let context = service
            .authenticate(Some(&session.token), Some(&api_jwt), None)
            .await
            .expect("session must win");
        assert_eq!(context.method, AuthMethod::Session);
        assert_eq!(context.user_id, profile.id);
        let context = service
            .authenticate(None, Some(&api_jwt), None)
            .await
            .expect("bearer must work");
        assert_eq!(context.method, AuthMethod::ApiJwt);
        // A present-but-invalid cookie never falls through to the bearer.
        let err = service
            .authenticate(Some("deadbeef"), Some(&api_jwt), None)
            .await
            .expect_err("invalid cookie must fail");
        assert_eq!(err.code(), "unauthorized");
        assert!(service.authenticate(None, None, None).await.is_err());
    }

    #[test]
    fn tampered_and_expired_jwts_are_rejected() {
        let mut vars = std::collections::HashMap::new();
        vars.insert("OPEN_DRIVE_SECRET_KEY".to_string(), TEST_SECRET.to_string());
        let config = Config::from_map(&vars).expect("test config");
        let secret = jwt_secret(&config).expect("secret");
        // An expired upload token, signed with the right secret. The
        // expiry is an hour in the past, past jsonwebtoken's default
        // 60-second leeway, so validation must reject it.
        let expired = UploadClaims {
            sub: "user-1".to_string(),
            exp: now_epoch_secs().saturating_sub(3600),
            iat: now_epoch_secs().saturating_sub(1000),
            jti: Id::new().to_string(),
            kind: TOKEN_KIND_UPLOAD.to_string(),
            folder_id: "folder-1".to_string(),
            operations: vec!["upload".to_string()],
            api_key_id: "key-1".to_string(),
        };
        let token = encode_claims(&expired, secret).expect("encode must work");
        assert!(decode_claims::<UploadClaims>(&token, secret).is_err());
        // A tampered token (one payload character changed) fails too.
        let good = ApiClaims {
            sub: "user-1".to_string(),
            exp: now_epoch_secs() + 3600,
            iat: now_epoch_secs(),
            jti: Id::new().to_string(),
            kind: TOKEN_KIND_API.to_string(),
            scopes: vec!["files:read".to_string()],
        };
        let token = encode_claims(&good, secret).expect("encode must work");
        // A tampered token (one extra character) fails signature checks.
        let tampered = format!("{token}x");
        assert!(decode_claims::<ApiClaims>(&tampered, secret).is_err());
        // The untampered token decodes.
        assert_eq!(
            decode_claims::<ApiClaims>(&token, secret)
                .expect("decode must work")
                .sub,
            "user-1"
        );
    }
}
