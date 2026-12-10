//! Open Drive core library — the shared foundation for the server, the
//! desktop app and later mobile (doc 03 §1, principle 2).
//!
//! This crate owns: the single config/defaults module (NFR-C4), errors,
//! the SQLite pool + migrations, the blob store, hashing, password
//! hashing, the durable job queue, the single audit writer, and shared
//! DTOs. It owns **no** HTTP routes and **no** business endpoints —
//! those live in `crates/server` and the later streams' services.

pub mod audit;
pub mod auth;
pub mod calendar;
pub mod config;
pub mod db;
pub mod error;
pub mod hash;
pub mod jobs;
pub mod services;
pub mod storage;
pub mod types;

pub use audit::{ActivityEvent, ActorKind, Outcome};
pub use config::Config;
pub use db::Db;
pub use error::{AppError, AppResult};
pub use jobs::{Job, JobDto, JobHandler, JobKind, JobQueue, JobStatus};
pub use storage::{BlobStore, LocalBlobStore};
pub use types::{Cursor, Id, Page, PageParams, SortOrder, SortedCursor};

pub use services::auth_service::{
    ApiClaims, ApiKeyAuth, ApiKeyCreated, ApiKeyInfo, AuthContext, AuthMethod, AuthService,
    CreatedSession, QuotaInfo, RateLimiter, UpdateProfilePatch, UploadClaims, UploadToken,
    UserProfile,
};
pub use services::compression::{
    CompressionMode, CompressionPreset, CompressionReport, ResolvedPreset,
};
pub use services::extraction::{
    ExtractCtx, ExtractPayload, handle_extract_job, handle_extract_text,
};
pub use services::files::{
    Category, Classification, CompletedUpload, FileDto, FolderDto, ListItem,
};
pub use services::job_handlers::{JobCtx, dispatch};
pub use services::media::{Detection, FileCategory, FileMetadata, ThumbnailStore};
pub use services::search::{SearchCursor, SearchHit, sanitize_match_query, search_files};
pub use services::tus::{AppendOutcome, TusMetadata, UploadSession};
pub use services::versions::{GcStats, PruneStats, QuotaStatus, VersionDto};
