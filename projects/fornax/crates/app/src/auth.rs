use crate::error::ServiceError;
use argon2::password_hash::SaltString;
use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier};
use rand_core::OsRng;
use sha2::{Digest, Sha256};
use uuid::Uuid;

/// Shortest password this platform accepts.
///
/// The only place a password is hashed, so it is the only place the rule can be enforced:
/// `AccountRole::Admin` short-circuits every project check (`api-http`'s `can_contribute` /
/// `can_dispose` / `can_manage_members`), so the first admin's password is the platform's
/// whole access control. Rejecting only the empty string quietly allowed one-character
/// passwords for exactly that account.
pub const MIN_PASSWORD_LEN: usize = 12;

pub fn hash_password(password: &str) -> Result<String, ServiceError> {
    if password.chars().count() < MIN_PASSWORD_LEN {
        return Err(ServiceError::Validation(format!(
            "password must be at least {MIN_PASSWORD_LEN} characters"
        )));
    }
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|hash| hash.to_string())
        .map_err(|error| ServiceError::Internal(format!("password hashing failed: {error}")))
}

/// Hash a password on the blocking pool.
///
/// Argon2id (the default profile) allocates ~19 MiB and burns tens of milliseconds of CPU per
/// call, and these calls sit on unauthenticated request paths (`/login`, `POST /api/v1/accounts`,
/// password changes). Run inline they hold a tokio worker for the whole computation, so a burst
/// of logins past the worker count stalls the entire HTTP surface. The only hashing entry point
/// is here, so this is also where the executor is kept out of it.
pub async fn hash_password_off_thread(password: String) -> Result<String, ServiceError> {
    tokio::task::spawn_blocking(move || hash_password(&password))
        .await
        .map_err(|error| ServiceError::Internal(format!("password hashing failed: {error}")))?
}

/// Verify a password on the blocking pool. See [`hash_password_off_thread`].
pub async fn verify_password_off_thread(password: String, password_hash: String) -> bool {
    tokio::task::spawn_blocking(move || verify_password(&password, &password_hash))
        .await
        .unwrap_or(false)
}

pub fn verify_password(password: &str, password_hash: &str) -> bool {
    let Ok(parsed) = PasswordHash::new(password_hash) else {
        return false;
    };
    Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok()
}

/// A hash that matches nothing, verified instead of returning early when there is no account or
/// no password hash.
///
/// The failure message is the same either way, but the *time* was not: the "no such handle"
/// path skipped Argon2 entirely, so an unauthenticated caller could enumerate handles by
/// response time. Verifying against this constant costs the same as a real check.
pub fn dummy_password_hash() -> &'static str {
    static HASH: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    HASH.get_or_init(|| hash_password("not-a-real-password").expect("hashing a literal"))
}

/// Two UUIDv7 values give enough randomness for a session token. The token is
/// returned once and only its hash is stored.
pub fn new_session_token() -> String {
    format!("{}{}", Uuid::now_v7().simple(), Uuid::now_v7().simple())
}

pub fn hash_token(token: &str) -> String {
    let digest = Sha256::digest(token.as_bytes());
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn password_round_trip() {
        let hash = hash_password("correct horse battery staple").unwrap();
        assert!(verify_password("correct horse battery staple", &hash));
        assert!(!verify_password("wrong", &hash));
    }

    #[test]
    fn short_password_is_rejected() {
        assert!(hash_password("short").is_err());
        assert!(hash_password("elevenchars").is_err());
        assert!(hash_password("twelve-chars").is_ok());
    }

    #[test]
    fn empty_password_is_rejected() {
        assert!(hash_password("").is_err());
    }

    #[test]
    fn token_hash_is_stable_and_not_the_token() {
        let token = new_session_token();
        assert_eq!(hash_token(&token), hash_token(&token));
        assert_ne!(hash_token(&token), token);
    }
}
