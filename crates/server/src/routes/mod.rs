//! Stream 5 HTTP routes: shares, comments (+ notifications) and activity.
//!
//! Every handler here is a thin translation layer: it extracts the
//! authenticated caller, builds [`RequestMeta`] from headers, and calls
//! a service in `open-drive-core`. No business rule lives in a handler.

pub mod account;
pub mod activity;
pub mod api_v1;
pub mod auth;
pub mod auth_api;
pub mod classifications;
pub mod comments;
pub mod compression;
pub mod csrf;
pub mod envelope;
pub mod favorites;
pub mod files;
pub mod media;
pub mod notifications;
pub mod playlists;
pub mod rate_limit;
pub mod search;
pub mod shares;
pub mod system;
pub mod tus;
