//! Passwords, device tokens, login rate limiting and the `AuthUser` extractor.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use argon2::Argon2;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use axum::extract::FromRequestParts;
use axum::http::header::AUTHORIZATION;
use axum::http::request::Parts;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest, Sha256};
use tokio::sync::{OnceCell, Semaphore};

use crate::AppState;
use crate::accounts::{self, User};
use crate::error::ApiError;

// ---------- passwords ----------

/// Hashes and checks passwords with Argon2id (the crate's recommended, OWASP
/// parameters). Argon2 is slow on purpose, which makes stolen hashes hard to
/// crack, but also makes it a way to exhaust the CPU: logins with made-up
/// usernames get past the per-username limiter. So at most `max` run at once
/// (on the blocking pool); the rest wait in line for up to [`Self::WAIT`],
/// then get `503 busy` with `Retry-After`.
pub struct Passwords {
    permits: Semaphore,
    /// How many are running now, and the most at once (for tests and logs).
    running: AtomicUsize,
    peak: AtomicUsize,
    dummy: OnceCell<String>,
}

impl Passwords {
    pub const WAIT: Duration = Duration::from_secs(10);

    pub fn new(max: usize) -> Self {
        Self {
            permits: Semaphore::new(max.max(1)),
            running: AtomicUsize::new(0),
            peak: AtomicUsize::new(0),
            dummy: OnceCell::new(),
        }
    }

    pub async fn hash(&self, password: String) -> Result<String, ApiError> {
        self.limited(move || {
            let mut salt = [0u8; 16];
            getrandom::fill(&mut salt).map_err(|e| anyhow::anyhow!("no randomness: {e}"))?;
            let salt = SaltString::encode_b64(&salt).map_err(|e| anyhow::anyhow!("{e}"))?;
            Argon2::default()
                .hash_password(password.as_bytes(), &salt)
                .map(|h| h.to_string())
                .map_err(|e| anyhow::anyhow!("hashing password: {e}"))
        })
        .await
    }

    /// Check `password` against `hash`. With no hash (unknown user) it
    /// verifies against a dummy hash anyway, so response time doesn't reveal
    /// whether a username exists.
    pub async fn verify(&self, password: String, hash: Option<String>) -> Result<bool, ApiError> {
        let dummy = self.dummy.get_or_try_init(|| self.hash("pronto-dummy-password".into())).await?.clone();
        let known_user = hash.is_some();
        let hash = hash.unwrap_or(dummy);
        self.limited(move || {
            let parsed = PasswordHash::new(&hash).map_err(|e| anyhow::anyhow!("stored hash is invalid: {e}"))?;
            Ok(Argon2::default().verify_password(password.as_bytes(), &parsed).is_ok() && known_user)
        })
        .await
    }

    /// Run `work` on the blocking pool once a permit is free.
    async fn limited<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
    ) -> Result<T, ApiError> {
        let Ok(Ok(_permit)) = tokio::time::timeout(Self::WAIT, self.permits.acquire()).await else {
            tracing::warn!("password hashing is saturated; asking the client to retry");
            return Err(ApiError::busy(Self::WAIT.as_secs()));
        };
        let now = self.running.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(now, Ordering::SeqCst);
        let result = tokio::task::spawn_blocking(work).await;
        self.running.fetch_sub(1, Ordering::SeqCst);
        Ok(result.map_err(anyhow::Error::from)??)
    }
}

// ---------- device tokens ----------

const TOKEN_PREFIX: &str = "pronto_";

/// A new random device token (256 bits). Shown to the client once.
pub fn new_token() -> anyhow::Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| anyhow::anyhow!("no randomness: {e}"))?;
    Ok(format!("{TOKEN_PREFIX}{}", URL_SAFE_NO_PAD.encode(bytes)))
}

/// What we store instead of the token. Tokens are random and long, so a fast
/// hash is enough: there's nothing to brute-force.
pub fn token_hash(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

// ---------- extractor ----------

/// The logged-in user, from `Authorization: Bearer <token>`. Add it as a
/// handler argument to require authentication.
pub struct AuthUser {
    pub user: User,
    pub device_id: uuid::Uuid,
}

impl FromRequestParts<Arc<AppState>> for AuthUser {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &Arc<AppState>) -> Result<Self, ApiError> {
        let token = parts
            .headers
            .get(AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .map(str::trim)
            .filter(|t| t.starts_with(TOKEN_PREFIX))
            .ok_or_else(ApiError::unauthorized)?;
        let (user, device_id) =
            accounts::authenticate(&state.db, &token_hash(token)).await?.ok_or_else(ApiError::unauthorized)?;
        Ok(AuthUser { user, device_id })
    }
}

/// Like [`AuthUser`], but rejects non-admins.
pub struct AdminUser(pub AuthUser);

impl FromRequestParts<Arc<AppState>> for AdminUser {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &Arc<AppState>) -> Result<Self, ApiError> {
        let auth = AuthUser::from_request_parts(parts, state).await?;
        if !auth.user.is_admin {
            return Err(ApiError::forbidden("admin_only", "Only an admin can do this."));
        }
        Ok(AdminUser(auth))
    }
}

// ---------- login rate limiting ----------

/// Limits failed logins per username: after `MAX_FAILURES` within `WINDOW`,
/// further attempts are refused until the window passes. In memory: a restart
/// resets it, which is fine for a self-hosted server.
///
/// Memory is bounded: expired entries are dropped, and at most `MAX_TRACKED`
/// usernames are remembered (the oldest go first), so logins with endless
/// made-up usernames can't fill the server's memory.
#[derive(Default)]
pub struct LoginLimiter {
    failures: Mutex<HashMap<String, (u32, Instant)>>,
}

impl LoginLimiter {
    pub const MAX_FAILURES: u32 = 5;
    pub const WINDOW: Duration = Duration::from_secs(15 * 60);
    pub const MAX_TRACKED: usize = 10_000;

    /// `Err(seconds to wait)` if this username is currently locked.
    pub fn check(&self, username: &str) -> Result<(), u64> {
        let mut map = self.failures.lock().expect("limiter lock poisoned");
        match map.get(username) {
            Some((_, since)) if since.elapsed() >= Self::WINDOW => {
                map.remove(username);
                Ok(())
            }
            Some((count, since)) if *count >= Self::MAX_FAILURES => {
                Err((Self::WINDOW - since.elapsed()).as_secs().max(1))
            }
            _ => Ok(()),
        }
    }

    pub fn record_failure(&self, username: &str) {
        let mut map = self.failures.lock().expect("limiter lock poisoned");
        if !map.contains_key(username) && map.len() >= Self::MAX_TRACKED {
            map.retain(|_, (_, since)| since.elapsed() < Self::WINDOW);
            if map.len() >= Self::MAX_TRACKED
                && let Some(oldest) = map.iter().min_by_key(|(_, (_, since))| *since).map(|(name, _)| name.clone())
            {
                map.remove(&oldest);
            }
        }
        let entry = map.entry(username.to_owned()).or_insert((0, Instant::now()));
        entry.0 += 1;
    }

    pub fn record_success(&self, username: &str) {
        self.failures.lock().expect("limiter lock poisoned").remove(username);
    }
}

// ---------- input validation ----------

pub fn normalize_username(raw: &str) -> Result<String, ApiError> {
    let username = raw.trim().to_lowercase();
    let valid_chars = username.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-');
    if !(3..=32).contains(&username.len()) || !valid_chars || username.starts_with('-') {
        return Err(ApiError::bad_request(
            "invalid_username",
            "Username must be 3–32 characters: letters, digits, `_` or `-`.",
        ));
    }
    Ok(username)
}

pub fn validate_password(password: &str) -> Result<(), ApiError> {
    let len = password.chars().count();
    if len < 8 {
        return Err(ApiError::bad_request("weak_password", "Password must be at least 8 characters."));
    }
    if len > 1024 {
        return Err(ApiError::bad_request("invalid_password", "Password must be at most 1024 characters."));
    }
    Ok(())
}

/// Trimmed, non-empty, at most 100 characters; `fallback` when missing/blank.
pub fn clean_name(raw: Option<&str>, fallback: &str) -> Result<String, ApiError> {
    let name = raw.map(str::trim).filter(|s| !s.is_empty()).unwrap_or(fallback);
    if name.chars().count() > 100 {
        return Err(ApiError::bad_request("name_too_long", "Names must be at most 100 characters."));
    }
    Ok(name.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn password_roundtrip() {
        let p = Passwords::new(2);
        let hash = p.hash("correct horse".into()).await.unwrap();
        assert!(hash.starts_with("$argon2id$"));
        assert!(p.verify("correct horse".into(), Some(hash.clone())).await.unwrap());
        assert!(!p.verify("wrong".into(), Some(hash)).await.unwrap());
        assert!(!p.verify("anything".into(), None).await.unwrap());
    }

    #[tokio::test]
    async fn at_most_max_hashes_run_at_once() {
        let p = Arc::new(Passwords::new(2));
        let tasks: Vec<_> = (0..8)
            .map(|i| {
                let p = p.clone();
                tokio::spawn(async move { p.hash(format!("password {i}")).await })
            })
            .collect();
        for t in tasks {
            assert!(t.await.unwrap().is_ok());
        }
        assert_eq!(p.peak.load(Ordering::SeqCst), 2, "8 hashes, never more than 2 together");
    }

    #[tokio::test(start_paused = true)]
    async fn a_long_queue_answers_busy() {
        let p = Passwords::new(1);
        let _held = p.permits.acquire().await.unwrap(); // someone else is hashing
        let err = p.hash("x".into()).await.unwrap_err();
        assert_eq!((err.status.as_u16(), err.code), (503, "busy"));
        assert_eq!(err.retry_after_secs, Some(Passwords::WAIT.as_secs()));
    }

    #[test]
    fn tokens_are_unique_and_prefixed() {
        let (a, b) = (new_token().unwrap(), new_token().unwrap());
        assert_ne!(a, b);
        assert!(a.starts_with("pronto_") && a.len() > 40);
        assert_eq!(token_hash(&a).len(), 32);
    }

    #[test]
    fn usernames() {
        assert_eq!(normalize_username(" John_C ").unwrap(), "john_c");
        for bad in ["jo", "-john", "john doe", "jöhn", "a/b", &"x".repeat(33)] {
            assert!(normalize_username(bad).is_err(), "{bad} should be rejected");
        }
    }

    #[test]
    fn limiter_memory_is_bounded() {
        let limiter = LoginLimiter::default();
        for i in 0..LoginLimiter::MAX_TRACKED + 500 {
            limiter.record_failure(&format!("made-up-{i}"));
        }
        assert_eq!(limiter.failures.lock().unwrap().len(), LoginLimiter::MAX_TRACKED);
        // Real users are still limited.
        for _ in 0..LoginLimiter::MAX_FAILURES {
            limiter.record_failure("john");
        }
        assert!(limiter.check("john").is_err());
    }

    #[test]
    fn limiter_locks_after_max_failures() {
        let limiter = LoginLimiter::default();
        for _ in 0..LoginLimiter::MAX_FAILURES {
            assert!(limiter.check("john").is_ok());
            limiter.record_failure("john");
        }
        assert!(limiter.check("john").is_err());
        assert!(limiter.check("ana").is_ok());
        limiter.record_success("john");
        assert!(limiter.check("john").is_ok());
    }
}
