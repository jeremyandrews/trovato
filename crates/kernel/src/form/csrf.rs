//! CSRF token generation and verification.

use anyhow::{Result, bail};
use rand::RngCore;
use sha2::{Digest, Sha256};
use tower_sessions::Session;

/// Session key for storing CSRF tokens.
const CSRF_SESSION_KEY: &str = "csrf_tokens";

/// Maximum number of tokens to store per session, the oldest dropped first.
///
/// Every form the pipeline builds mints its own single-use token, so one page
/// view spends several: a signed-in page's meta tag and Log out form, plus
/// each form on it (an assistant conversation spends six). The budget must
/// let a form left open in one tab outlive a reasonable amount of browsing in
/// another; at 10, opening three conversations or a handful of ordinary pages
/// were enough to refuse it.
const MAX_TOKENS: usize = 32;

/// Token validity period in seconds (1 hour).
const TOKEN_VALIDITY_SECS: i64 = 3600;

/// Generate a CSRF token and store it in the session.
///
/// This function is infallible: token generation is pure computation, and
/// session persistence failures are logged internally rather than propagated.
/// If persistence fails, the returned token will not verify on submission,
/// but the form will still render (preferable to a 500 error).
pub async fn generate_csrf_token(session: &Session) -> String {
    // Generate random bytes
    let mut random_bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut random_bytes);

    // Create timestamp
    let timestamp = chrono::Utc::now().timestamp();

    // Hash the random bytes with timestamp
    let mut hasher = Sha256::new();
    hasher.update(random_bytes);
    hasher.update(timestamp.to_le_bytes());
    let hash = hasher.finalize();

    // Encode as hex
    let token = hex::encode(hash);

    // Store in session with timestamp
    let token_data = format!("{token}:{timestamp}");

    // Get existing tokens
    let mut tokens: Vec<String> = session
        .get(CSRF_SESSION_KEY)
        .await
        .unwrap_or(None)
        .unwrap_or_default();

    // Add new token
    tokens.push(token_data);

    // Prune old tokens (keep only MAX_TOKENS most recent)
    if tokens.len() > MAX_TOKENS {
        let skip = tokens.len() - MAX_TOKENS;
        tokens = tokens.into_iter().skip(skip).collect();
    }

    // Save back to session — log on failure so session store issues are
    // visible in logs rather than silently swallowed at call sites.
    // The tracing span from axum's request middleware provides request URI context.
    if let Err(e) = session.insert(CSRF_SESSION_KEY, tokens).await {
        tracing::error!(
            error = %e,
            session_id = ?session.id(),
            "failed to persist CSRF token to session store — form submission will fail CSRF validation"
        );
    }

    token
}

/// Verify a CSRF token against the session.
///
/// Tokens are single-use and time-limited.
pub async fn verify_csrf_token(session: &Session, submitted: &str) -> Result<bool> {
    if submitted.is_empty() {
        bail!("empty CSRF token");
    }

    // Get stored tokens
    let mut tokens: Vec<String> = session
        .get(CSRF_SESSION_KEY)
        .await
        .unwrap_or(None)
        .unwrap_or_default();

    if tokens.is_empty() {
        return Ok(false);
    }

    let now = chrono::Utc::now().timestamp();

    // Find and validate the token
    let mut found_index = None;
    for (i, token_data) in tokens.iter().enumerate() {
        let Some((token, timestamp)) = token_parts(token_data) else {
            continue;
        };

        // Check if token matches (constant-time to prevent timing side-channels)
        if constant_time_eq(token, submitted) {
            // Check if token is still valid
            if now - timestamp <= TOKEN_VALIDITY_SECS {
                found_index = Some(i);
                break;
            }
        }
    }

    // If found, remove the token (single-use)
    if let Some(index) = found_index {
        tokens.remove(index);

        // Clean up expired tokens while we're at it. An entry in another shape
        // is kept: a release beside this one may have minted it, and
        // MAX_TOKENS still bounds the list.
        tokens.retain(|token_data| {
            token_parts(token_data).is_none_or(|(_, at)| now - at <= TOKEN_VALIDITY_SECS)
        });

        // Save back to session
        session
            .insert(CSRF_SESSION_KEY, tokens)
            .await
            .map_err(|e| anyhow::anyhow!("failed to update CSRF tokens: {e}"))?;

        return Ok(true);
    }

    Ok(false)
}

/// A stored token's hex and the Unix second it was minted (`{hex}:{unix}`),
/// or `None` for an entry in any other shape.
pub(crate) fn token_parts(stored: &str) -> Option<(&str, i64)> {
    let (token, minted) = stored.split_once(':')?;
    if minted.contains(':') {
        return None;
    }
    Some((token, minted.parse().ok()?))
}

/// Constant-time string equality comparison.
///
/// Prevents timing side-channels by always comparing every byte,
/// regardless of where the first mismatch occurs.
fn constant_time_eq(a: &str, b: &str) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.as_bytes()
        .iter()
        .zip(b.as_bytes())
        .fold(0u8, |acc, (x, y)| acc | (x ^ y))
        == 0
}

/// Clear all CSRF tokens from the session.
pub async fn clear_csrf_tokens(session: &Session) -> Result<()> {
    session
        .remove::<Vec<String>>(CSRF_SESSION_KEY)
        .await
        .map_err(|e| anyhow::anyhow!("failed to clear CSRF tokens: {e}"))?;
    Ok(())
}

// ─── The next token, after a header token is spent (B85b) ───────────────

/// The response header the next CSRF token travels back in.
pub const CSRF_TOKEN_HEADER: &str = "x-csrf-token";

tokio::task_local! {
    /// Whether the request being handled has spent a token sent in the
    /// `X-CSRF-Token` header. Set by [`note_header_token_spent`], read by
    /// [`scope_request`].
    static HEADER_TOKEN_SPENT: std::cell::Cell<bool>;
}

/// Say that this request spent the token in its `X-CSRF-Token` header.
/// `routes::helpers::require_csrf_header` calls it when the token verifies.
pub fn note_header_token_spent() {
    let _ = HEADER_TOKEN_SPENT.try_with(|spent| spent.set(true));
}

/// Run `next`, a request, and when it spent a header token, answer with the
/// next one in the `X-CSRF-Token` header (unless the response already
/// carries one).
///
/// Tokens are single use. A page's script that posts more than once without
/// reloading (a second chat message, a passkey's `/finish` after its
/// `/start`) needs a fresh token for each post, and only the server can mint
/// one. The assistant and the recovery steps used to do this each for
/// itself; every request that passes the header check gets it now, whatever
/// its status, since the spent token is gone either way. `Trovato.fetch`
/// takes it into the page.
pub async fn scope_request<F>(
    session: Option<tower_sessions::Session>,
    next: F,
) -> axum::response::Response
where
    F: std::future::Future<Output = axum::response::Response>,
{
    HEADER_TOKEN_SPENT
        .scope(std::cell::Cell::new(false), async move {
            let mut response = next.await;
            let spent = HEADER_TOKEN_SPENT.with(std::cell::Cell::get);
            if spent
                && !response.headers().contains_key(CSRF_TOKEN_HEADER)
                && let Some(session) = session
            {
                let token = generate_csrf_token(&session).await;
                if let Ok(value) = axum::http::HeaderValue::from_str(&token) {
                    response.headers_mut().insert(CSRF_TOKEN_HEADER, value);
                }
            }
            response
        })
        .await
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn test_token_format() {
        // Verify token is hex encoded SHA256 (64 chars)
        let token = hex::encode(sha2::Sha256::digest(b"test"));
        assert_eq!(token.len(), 64);
    }

    #[test]
    fn test_constant_time_eq() {
        assert!(constant_time_eq("abc", "abc"));
        assert!(!constant_time_eq("abc", "abd"));
        assert!(!constant_time_eq("abc", "ab"));
        assert!(!constant_time_eq("", "a"));
        assert!(constant_time_eq("", ""));
    }

    /// A token in a shape this release does not mint, from a release beside
    /// it, outlives this release spending one of its own.
    #[tokio::test]
    async fn a_token_in_another_shape_survives_a_verify() {
        let store = std::sync::Arc::new(tower_sessions::MemoryStore::default());
        let session = Session::new(None, store, None);
        let later = "f00d:1798221032:a later shape".to_string();
        session
            .insert(CSRF_SESSION_KEY, vec![later.clone()])
            .await
            .unwrap();
        let mine = generate_csrf_token(&session).await;
        assert!(verify_csrf_token(&session, &mine).await.unwrap());
        let left: Vec<String> = session.get(CSRF_SESSION_KEY).await.unwrap().unwrap();
        assert_eq!(left, vec![later]);
    }
}
