//! Password hashing and random-token helpers (doc 02 FR-A1, FR-S2,
//! NFR-S1, NFR-S2).
//!
//! This module only hashes and verifies — it contains no routes and no
//! session logic (Stream 2 builds the auth routes on these helpers).
//! Passwords are hashed with argon2id using the OWASP-recommended
//! parameters from [`crate::config`]; plaintext passwords are never stored
//! or logged.

use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::{Algorithm, Argon2, Params, Version};
use rand::RngCore;

use crate::config::{
    ARGON2_ITERATIONS, ARGON2_MEMORY_KIB, ARGON2_OUTPUT_LEN_BYTES, ARGON2_PARALLELISM,
    PASSWORD_SALT_BYTES,
};
use crate::error::AppResult;

/// Build the argon2id instance used for all password hashing, from the
/// named OWASP parameters in `config.rs` (NFR-C1/C4).
fn argon2id() -> AppResult<Argon2<'static>> {
    let params = Params::new(
        ARGON2_MEMORY_KIB,
        ARGON2_ITERATIONS,
        ARGON2_PARALLELISM,
        Some(ARGON2_OUTPUT_LEN_BYTES),
    )
    .map_err(|_| crate::error::AppError::Internal)?;
    Ok(Argon2::new(Algorithm::Argon2id, Version::V0x13, params))
}

/// Hash a password with argon2id. Returns the encoded PHC string, which
/// is the only form ever stored. The same function hashes share-link
/// passwords (FR-S2) — they are never stored plaintext either.
pub fn hash_password(password: &str) -> AppResult<String> {
    // Salt generation: argon2 0.5.3 re-exports rand_core 0.6, whose
    // `OsRng` is gated behind the `getrandom` feature argon2 does not
    // enable, and the workspace `rand` (0.9) RNG does not implement
    // argon2's `CryptoRngCore` trait, so neither can feed
    // `SaltString::generate` directly. Instead fill 16 random bytes
    // from the workspace RNG (already used for tokens below) and
    // encode them with `SaltString::encode_b64` — exactly what
    // `generate` does internally with its own random bytes.
    let mut salt_bytes = [0u8; PASSWORD_SALT_BYTES];
    rand::rng().fill_bytes(&mut salt_bytes);
    let salt = SaltString::encode_b64(&salt_bytes).map_err(|err| {
        tracing::error!(error = %err, "password salt generation failed");
        crate::error::AppError::Internal
    })?;
    let hash = argon2id()?
        .hash_password(password.as_bytes(), &salt)
        .map_err(|err| {
            tracing::error!(error = %err, "password hashing failed");
            crate::error::AppError::Internal
        })?;
    Ok(hash.to_string())
}

/// Verify a password against a stored argon2id hash.
/// Returns `Ok(false)` for a wrong password and `Err` only when the
/// stored hash itself is malformed (a data defect, not a wrong password).
pub fn verify_password(stored_hash: &str, password: &str) -> AppResult<bool> {
    let parsed = PasswordHash::new(stored_hash).map_err(|err| {
        tracing::error!(error = %err, "stored password hash is malformed");
        crate::error::AppError::Internal
    })?;
    match Argon2::default().verify_password(password.as_bytes(), &parsed) {
        Ok(()) => Ok(true),
        Err(argon2::password_hash::Error::Password) => Ok(false),
        Err(err) => {
            tracing::error!(error = %err, "password verification failed");
            Err(crate::error::AppError::Internal)
        }
    }
}

/// Generate a cryptographically random token, hex-encoded.
/// `byte_len` is the number of random bytes before encoding (the encoded
/// string is twice as long). Used for share tokens, API keys and session
/// tokens — see the `*_BYTES` constants in `config.rs`.
pub fn generate_token_hex(byte_len: usize) -> String {
    let mut bytes = vec![0u8; byte_len];
    rand::rng().fill_bytes(&mut bytes);
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Generate a random salt of the configured length, hex-encoded.
/// Exposed for tests and for future key-derivation use.
pub fn generate_salt_hex() -> String {
    generate_token_hex(PASSWORD_SALT_BYTES)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_accepts_the_right_password_and_rejects_the_wrong_one() {
        let hash = hash_password("correct horse battery staple").expect("hashing must work");
        assert!(hash.starts_with("$argon2id$"));
        assert!(verify_password(&hash, "correct horse battery staple").expect("verify must work"));
        assert!(!verify_password(&hash, "wrong password").expect("verify must work"));
    }

    #[test]
    fn two_hashes_of_the_same_password_differ() {
        let first = hash_password("same-password").expect("hashing must work");
        let second = hash_password("same-password").expect("hashing must work");
        assert_ne!(first, second);
    }

    #[test]
    fn malformed_stored_hash_is_an_error_not_a_false() {
        assert!(verify_password("not-a-valid-phc-hash", "password").is_err());
    }

    #[test]
    fn generated_tokens_have_the_requested_entropy() {
        let first = generate_token_hex(32);
        let second = generate_token_hex(32);
        assert_eq!(first.len(), 64);
        assert_ne!(first, second);
    }
}
