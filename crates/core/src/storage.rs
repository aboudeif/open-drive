//! Blob storage (doc 03 §2.4).
//!
//! # Deviation from doc 03 (recorded in COMPLIANCE.md)
//! Doc 03 says to code against the `object_store` crate's `ObjectStore`
//! trait. Stream 1 instead defines the project's own narrow [`BlobStore`]
//! trait with the same shape (put/get/delete/exists, streaming both ways).
//! Reasons: the MVP only ever needs the local-filesystem backend; the
//! `object_store` trait carries S3/GCS/Azure surface (multipart uploads,
//! presigned URLs, conditional writes) the MVP does not use, and pinning
//! it would couple every later stream to its version churn. The local
//! implementation below is a drop-in that a future `object_store`-backed
//! implementation can replace without touching callers — the trait shape
//! is deliberately the same.
//!
//! Blobs are immutable and content-addressed: the path is derived from
//! the BLAKE3 hash, `<root>/<hash[0:2]>/<hash[2:4]>/<hash>`, so a digest
//! can never point at different bytes (NFR-R2).

use std::path::{Path, PathBuf};
use std::pin::Pin;

use async_trait::async_trait;
use bytes::Bytes;
use futures::{Stream, StreamExt};
use tokio::fs;
use tokio::io::AsyncRead;
use tokio_util::io::ReaderStream;

use crate::error::{AppError, AppResult};
use crate::hash::BLAKE3_HEX_LEN;
use crate::types::Id;

/// A stream of blob bytes, chunked (never a whole file in memory, NFR-P2).
pub type ByteStream = Pin<Box<dyn Stream<Item = AppResult<Bytes>> + Send>>;

/// The blob-store contract. Implementations must be immutable: `put`
/// for an existing hash stores the same bytes again (identical by
/// definition of content addressing), and nothing ever overwrites a
/// blob with different bytes.
#[async_trait]
pub trait BlobStore: Send + Sync {
    /// Store bytes from a streaming reader under `hash`. Returns the
    /// number of bytes stored.
    async fn put(&self, hash: &str, reader: Pin<Box<dyn AsyncRead + Send>>) -> AppResult<u64>;

    /// Open a blob for streaming reads. `Ok(None)` means "no such blob".
    async fn get(&self, hash: &str) -> AppResult<Option<ByteStream>>;

    /// Open a byte range of a blob for streaming reads: bytes
    /// `start..=end` (both inclusive), as in an HTTP `Range` header.
    /// `Ok(None)` means "no such blob". Callers must guarantee
    /// `start <= end`; a violated bound is a validation error.
    async fn get_range(&self, hash: &str, start: u64, end: u64) -> AppResult<Option<ByteStream>>;

    /// Delete a blob. Deleting a missing blob is a success (idempotent).
    async fn delete(&self, hash: &str) -> AppResult<()>;

    /// Whether a blob exists.
    async fn exists(&self, hash: &str) -> AppResult<bool>;
}

/// Local-filesystem [`BlobStore`] — the default backend (doc 03 §2.4).
#[derive(Debug, Clone)]
pub struct LocalBlobStore {
    root: PathBuf,
}

impl LocalBlobStore {
    /// Create a store rooted at `root`. The directory is created lazily
    /// on first write, not here, so a read-only probe never creates dirs.
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    /// The on-disk path for a hash: `<root>/<hash[0:2]>/<hash[2:4]>/<hash>`.
    /// Two levels of fan-out keep any single directory small.
    pub fn path_for(&self, hash: &str) -> AppResult<PathBuf> {
        if hash.len() != BLAKE3_HEX_LEN || !hash.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(AppError::validation_failed("blob.invalid_hash"));
        }
        Ok(self.root.join(&hash[..2]).join(&hash[2..4]).join(hash))
    }

    /// The root directory (exposed for backup/snapshot tooling, FR-O3).
    pub fn root(&self) -> &Path {
        &self.root
    }
}

#[async_trait]
impl BlobStore for LocalBlobStore {
    async fn put(&self, hash: &str, mut reader: Pin<Box<dyn AsyncRead + Send>>) -> AppResult<u64> {
        let path = self.path_for(hash)?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).await?;
        }
        // Write to a temporary sibling file, then atomically rename into
        // place, so a concurrent reader never sees a half-written blob.
        // The temp name is unique per call: per-user dedup (FR-V2) writes
        // the same hash from two users at once, and a shared temp name
        // would let the two writers interleave into one file.
        let temp_path = path.with_file_name(format!("{hash}.tmp-{}", Id::new().as_str()));
        let mut file = fs::File::create(&temp_path).await?;
        let written = tokio::io::copy(&mut reader, &mut file).await?;
        file.sync_all().await?;
        drop(file);
        fs::rename(&temp_path, &path).await?;
        Ok(written)
    }

    async fn get(&self, hash: &str) -> AppResult<Option<ByteStream>> {
        let path = self.path_for(hash)?;
        match fs::File::open(&path).await {
            Ok(file) => {
                let stream = ReaderStream::new(file).map(|result| {
                    result.map_err(|err| {
                        tracing::error!(error = %err, "blob read error");
                        AppError::Internal
                    })
                });
                Ok(Some(Box::pin(stream)))
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err.into()),
        }
    }

    async fn get_range(&self, hash: &str, start: u64, end: u64) -> AppResult<Option<ByteStream>> {
        use tokio::io::{AsyncReadExt, AsyncSeekExt};
        if start > end {
            return Err(AppError::validation_failed("blob.invalid_range"));
        }
        let path = self.path_for(hash)?;
        match fs::File::open(&path).await {
            Ok(mut file) => {
                file.seek(std::io::SeekFrom::Start(start)).await?;
                let length = end - start + 1;
                let limited = file.take(length);
                let stream = ReaderStream::new(limited).map(|result| {
                    result.map_err(|err| {
                        tracing::error!(error = %err, "blob ranged read error");
                        AppError::Internal
                    })
                });
                Ok(Some(Box::pin(stream)))
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err.into()),
        }
    }

    async fn delete(&self, hash: &str) -> AppResult<()> {
        let path = self.path_for(hash)?;
        match fs::remove_file(&path).await {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err.into()),
        }
    }

    async fn exists(&self, hash: &str) -> AppResult<bool> {
        let path = self.path_for(hash)?;
        Ok(fs::try_exists(&path).await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hash::hash_bytes;
    use futures::StreamExt;

    fn temp_root() -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "open-drive-blob-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system time")
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[tokio::test]
    async fn round_trip_put_get_and_streaming() {
        let root = temp_root();
        let store = LocalBlobStore::new(root.clone());
        let data = b"blob round-trip contents";
        let hash = hash_bytes(data);
        let written = store
            .put(&hash, Box::pin(&data[..]))
            .await
            .expect("put must work");
        assert_eq!(written, data.len() as u64);
        assert!(store.exists(&hash).await.expect("exists must work"));

        let mut stream = store
            .get(&hash)
            .await
            .expect("get must work")
            .expect("blob must exist");
        let mut collected = Vec::new();
        while let Some(chunk) = stream.next().await {
            collected.extend_from_slice(&chunk.expect("chunk must read"));
        }
        assert_eq!(collected, data);

        store.delete(&hash).await.expect("delete must work");
        assert!(!store.exists(&hash).await.expect("exists must work"));
        assert!(store.get(&hash).await.expect("get must work").is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn invalid_hashes_are_rejected() {
        let store = LocalBlobStore::new(temp_root());
        assert!(store.path_for("not-a-hash").is_err());
        assert!(store.path_for("").is_err());
    }

    #[test]
    fn path_fan_out_uses_the_first_four_hex_chars() {
        let store = LocalBlobStore::new(PathBuf::from("/blobs"));
        let hash = "ab".to_string() + "cd" + &"e".repeat(60);
        let path = store.path_for(&hash).expect("valid hash");
        assert_eq!(
            path,
            PathBuf::from("/blobs").join("ab").join("cd").join(&hash)
        );
    }
}
