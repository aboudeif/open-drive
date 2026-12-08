//! Content hashing (doc 02 FR-V2, FR-V5; doc 03 §2.2).
//!
//! BLAKE3 is the content address: one hash per file, one blob per unique
//! file per namespace. SHA-256 is stored alongside as an interoperability
//! column only — it is never the address. MD5/SHA-1 are never used.

use tokio::io::{AsyncRead, AsyncReadExt};

use crate::config::IO_CHUNK_SIZE_BYTES;
use crate::error::AppResult;

/// Hash a byte slice with BLAKE3 and return the lowercase hex digest.
pub fn hash_bytes(data: &[u8]) -> String {
    blake3::hash(data).to_hex().to_string()
}

/// Stream-hash an async reader with BLAKE3 without buffering the whole
/// input in memory (NFR-P2). The reader is consumed to EOF.
pub async fn hash_reader<R>(mut reader: R) -> AppResult<String>
where
    R: AsyncRead + Unpin,
{
    let mut hasher = blake3::Hasher::new();
    let mut buffer = vec![0u8; IO_CHUNK_SIZE_BYTES];
    loop {
        let read = reader.read(&mut buffer).await?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hasher.finalize().to_hex().to_string())
}

/// SHA-256 hex digest of a byte slice (FR-V5 interoperability column).
pub fn sha256_hex(data: &[u8]) -> String {
    use sha2::Digest;
    let digest = sha2::Sha256::digest(data);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Length in bytes of a BLAKE3 hex digest (64 hex chars = 32 bytes).
/// Used to sanity-check a hash before it is used as a blob path.
pub const BLAKE3_HEX_LEN: usize = 64;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_bytes_is_stable_and_hex() {
        let first = hash_bytes(b"open-drive");
        let second = hash_bytes(b"open-drive");
        assert_eq!(first, second);
        assert_eq!(first.len(), BLAKE3_HEX_LEN);
        assert!(first.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(first, hash_bytes(b"open-drive!"));
    }

    #[test]
    fn sha256_matches_the_known_empty_digest() {
        // Well-known SHA-256 of the empty input (test vector, not a secret).
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[tokio::test]
    async fn hash_reader_matches_hash_bytes() {
        let data = b"streaming content for the hash test";
        let streamed = hash_reader(&data[..]).await.expect("hashing must work");
        assert_eq!(streamed, hash_bytes(data));
    }

    #[tokio::test]
    async fn hash_reader_handles_empty_input() {
        let streamed = hash_reader(&[][..]).await.expect("hashing must work");
        assert_eq!(streamed, hash_bytes(b""));
    }
}
