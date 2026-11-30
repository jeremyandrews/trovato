//! The site's password policy (B351): minimum length, which character
//! classes it requires, and how long a password may stand before it must be
//! changed.
//!
//! Stored as plain [`SiteConfig`] keys, read fresh on every check (as
//! [`crate::models::site_config::RegistrationMode`] is): an administrator who
//! tightens the rule on one server tightens it for every server at once, with
//! nothing to restart.

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;

use super::SiteConfig;

/// The minimum length a site may configure, whatever it asks for. The
/// settings form refuses anything lower; this is the floor a stray config
/// import cannot get under either.
pub const MIN_LENGTH_FLOOR: usize = 8;

/// The minimum length a freshly installed site enforces.
pub const DEFAULT_MIN_LENGTH: usize = 12;

/// The longest password accepted, whatever the policy: Argon2's own limit on
/// what is worth hashing, unrelated to the site's minimum.
pub const MAX_LENGTH: usize = 128;

const MIN_LENGTH_KEY: &str = "password_min_length";
const REQUIRE_LOWER_KEY: &str = "password_require_lowercase";
const REQUIRE_UPPER_KEY: &str = "password_require_uppercase";
const REQUIRE_DIGIT_KEY: &str = "password_require_digit";
const REQUIRE_SYMBOL_KEY: &str = "password_require_symbol";
const MAX_AGE_DAYS_KEY: &str = "password_max_age_days";
const MAX_AGE_SINCE_KEY: &str = "password_max_age_since";

/// A boolean setting, off when unset or unreadable.
async fn bool_setting(pool: &PgPool, key: &str) -> bool {
    SiteConfig::get(pool, key)
        .await
        .ok()
        .flatten()
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

/// The site's password policy, loaded from [`SiteConfig`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PasswordPolicy {
    /// Minimum length, in characters (never bytes). At least
    /// [`MIN_LENGTH_FLOOR`].
    pub min_length: usize,
    /// Whether at least one lowercase letter is required.
    pub require_lowercase: bool,
    /// Whether at least one uppercase letter is required.
    pub require_uppercase: bool,
    /// Whether at least one digit is required.
    pub require_digit: bool,
    /// Whether at least one symbol (neither a letter nor a digit) is required.
    pub require_symbol: bool,
    /// How many days a password may stand before it must be changed. `0`
    /// means no limit.
    pub max_age_days: u32,
    /// When the maximum age rule was last switched on from off. `None` when
    /// it has never been on, or is off now and was cleared. Read only as the
    /// fallback start of a password's age when its own `pass_changed` is
    /// `None` (see [`Self::expired`]).
    pub max_age_since: Option<DateTime<Utc>>,
}

impl Default for PasswordPolicy {
    fn default() -> Self {
        Self {
            min_length: DEFAULT_MIN_LENGTH,
            require_lowercase: false,
            require_uppercase: false,
            require_digit: false,
            require_symbol: false,
            max_age_days: 0,
            max_age_since: None,
        }
    }
}

impl PasswordPolicy {
    /// Load the effective policy.
    pub async fn load(pool: &PgPool) -> Self {
        let min_length = SiteConfig::get(pool, MIN_LENGTH_KEY)
            .await
            .ok()
            .flatten()
            .and_then(|v| v.as_u64())
            .map(|n| n as usize)
            .unwrap_or(DEFAULT_MIN_LENGTH)
            .max(MIN_LENGTH_FLOOR);
        let max_age_days = SiteConfig::get(pool, MAX_AGE_DAYS_KEY)
            .await
            .ok()
            .flatten()
            .and_then(|v| v.as_u64())
            .map(|n| n as u32)
            .unwrap_or(0);
        let max_age_since = SiteConfig::get(pool, MAX_AGE_SINCE_KEY)
            .await
            .ok()
            .flatten()
            .and_then(|v| v.as_str().map(str::to_string))
            .and_then(|s| DateTime::parse_from_rfc3339(&s).ok())
            .map(|dt| dt.with_timezone(&Utc));
        Self {
            min_length,
            require_lowercase: bool_setting(pool, REQUIRE_LOWER_KEY).await,
            require_uppercase: bool_setting(pool, REQUIRE_UPPER_KEY).await,
            require_digit: bool_setting(pool, REQUIRE_DIGIT_KEY).await,
            require_symbol: bool_setting(pool, REQUIRE_SYMBOL_KEY).await,
            max_age_days,
            max_age_since,
        }
    }

    /// Save the policy: every field as its own [`SiteConfig`] key, with
    /// [`resolve_since`] deciding `max_age_since` from what was stored
    /// before, all in one transaction so the settings never land half
    /// written.
    pub async fn save(pool: &PgPool, new: PasswordPolicyInput) -> Result<()> {
        let before = Self::load(pool).await;
        let since = resolve_since(
            before.max_age_days,
            before.max_age_since,
            new.max_age_days,
            Utc::now(),
        );
        let mut tx = pool.begin().await?;
        SiteConfig::set_in(&mut *tx, MIN_LENGTH_KEY, serde_json::json!(new.min_length)).await?;
        SiteConfig::set_in(
            &mut *tx,
            REQUIRE_LOWER_KEY,
            serde_json::json!(new.require_lowercase),
        )
        .await?;
        SiteConfig::set_in(
            &mut *tx,
            REQUIRE_UPPER_KEY,
            serde_json::json!(new.require_uppercase),
        )
        .await?;
        SiteConfig::set_in(
            &mut *tx,
            REQUIRE_DIGIT_KEY,
            serde_json::json!(new.require_digit),
        )
        .await?;
        SiteConfig::set_in(
            &mut *tx,
            REQUIRE_SYMBOL_KEY,
            serde_json::json!(new.require_symbol),
        )
        .await?;
        SiteConfig::set_in(
            &mut *tx,
            MAX_AGE_DAYS_KEY,
            serde_json::json!(new.max_age_days),
        )
        .await?;
        match since {
            Some(since) => {
                SiteConfig::set_in(
                    &mut *tx,
                    MAX_AGE_SINCE_KEY,
                    serde_json::json!(since.to_rfc3339()),
                )
                .await?;
            }
            None => {
                sqlx::query("DELETE FROM site_config WHERE key = $1")
                    .bind(MAX_AGE_SINCE_KEY)
                    .execute(&mut *tx)
                    .await
                    .context("failed to clear password_max_age_since")?;
            }
        }
        tx.commit().await?;
        // Every server drops its in-memory site config, as a plain
        // `SiteConfig::set` would for any one of these keys.
        crate::cache::generation::bump(crate::cache::generation::CacheKind::SiteConfig);
        Ok(())
    }

    /// Check `password` against the policy. The first problem found, as the
    /// site's own words for it; counts characters, not bytes, so a site that
    /// asks for 16 characters is not quietly satisfied by 16 bytes of a
    /// multi-byte script.
    pub fn validate(&self, password: &str) -> Result<(), String> {
        if password.is_empty() {
            return Err("Password is required.".to_string());
        }
        let length = password.chars().count();
        if length < self.min_length {
            return Err(format!(
                "Password must be at least {} characters.",
                self.min_length
            ));
        }
        if length > MAX_LENGTH {
            return Err(format!(
                "Password must be {MAX_LENGTH} characters or fewer."
            ));
        }
        if self.require_lowercase && !password.chars().any(|c| c.is_lowercase()) {
            return Err("Password must contain at least one lowercase letter.".to_string());
        }
        if self.require_uppercase && !password.chars().any(|c| c.is_uppercase()) {
            return Err("Password must contain at least one uppercase letter.".to_string());
        }
        if self.require_digit && !password.chars().any(|c| c.is_ascii_digit()) {
            return Err("Password must contain at least one digit.".to_string());
        }
        if self.require_symbol && !password.chars().any(|c| !c.is_alphanumeric()) {
            return Err("Password must contain at least one symbol.".to_string());
        }
        Ok(())
    }

    /// The age of a password requires a starting point; `pass_changed` is it,
    /// falling back to [`Self::max_age_since`] when the account has none of
    /// its own (a password set before the column existed, or before the rule
    /// was ever on).
    fn age_start(&self, pass_changed: Option<DateTime<Utc>>) -> Option<DateTime<Utc>> {
        pass_changed.or(self.max_age_since)
    }

    /// Whether a password with this account's `pass_changed` has outlived
    /// [`Self::max_age_days`], as of `now`. Always `false` when the rule is
    /// off, or when there is no starting point to measure from at all.
    pub fn expired(&self, pass_changed: Option<DateTime<Utc>>, now: DateTime<Utc>) -> bool {
        if self.max_age_days == 0 {
            return false;
        }
        let Some(start) = self.age_start(pass_changed) else {
            return false;
        };
        now - start > chrono::Duration::days(i64::from(self.max_age_days))
    }
}

/// The fields a save submits; `max_age_since` is not among them; [`resolve_since`]
/// decides it.
#[derive(Debug, Clone, Copy)]
pub struct PasswordPolicyInput {
    pub min_length: usize,
    pub require_lowercase: bool,
    pub require_uppercase: bool,
    pub require_digit: bool,
    pub require_symbol: bool,
    pub max_age_days: u32,
}

/// What `max_age_since` becomes when a save moves the maximum age from
/// `old_days` (which held `old_since`) to `new_days`.
///
/// Set fresh the moment the rule switches on (`old_days` was `0`, `new_days`
/// is not): every account's age is measured from here when it has no
/// `pass_changed` of its own, so switching the rule on does not force every
/// existing account to change at once. Left alone while already on — raising
/// or lowering the number of days does not reset anyone's clock. Cleared when
/// switched off, so turning it on again later starts fresh rather than
/// reusing a date from the last time it was on.
pub fn resolve_since(
    old_days: u32,
    old_since: Option<DateTime<Utc>>,
    new_days: u32,
    now: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    match (old_days, new_days) {
        (0, 0) => None,
        (0, _) => Some(now),
        (_, 0) => None,
        (_, _) => old_since.or(Some(now)),
    }
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn at(secs: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(secs, 0).unwrap()
    }

    #[test]
    fn an_empty_password_is_required() {
        let policy = PasswordPolicy::default();
        assert_eq!(
            policy.validate(""),
            Err("Password is required.".to_string())
        );
    }

    #[test]
    fn length_counts_characters_not_bytes() {
        let policy = PasswordPolicy {
            min_length: 12,
            ..PasswordPolicy::default()
        };
        // Twelve multi-byte characters: 24 bytes, 12 characters.
        let password = "\u{e9}".repeat(12);
        assert_eq!(password.chars().count(), 12);
        assert!(password.len() > 12);
        assert!(policy.validate(&password).is_ok());
    }

    #[test]
    fn a_password_under_the_minimum_is_refused() {
        let policy = PasswordPolicy {
            min_length: 16,
            ..PasswordPolicy::default()
        };
        assert_eq!(
            policy.validate("short1234567"),
            Err("Password must be at least 16 characters.".to_string())
        );
        assert!(policy.validate("sixteencharacter").is_ok());
    }

    #[test]
    fn a_password_over_the_maximum_is_refused() {
        let policy = PasswordPolicy::default();
        assert!(policy.validate(&"a".repeat(128)).is_ok());
        assert!(policy.validate(&"a".repeat(129)).is_err());
    }

    #[test]
    fn each_character_class_rule_is_enforced_only_when_on() {
        let base = PasswordPolicy {
            min_length: 8,
            ..PasswordPolicy::default()
        };
        assert!(base.validate("alllowercase").is_ok());

        let upper = PasswordPolicy {
            require_uppercase: true,
            ..base
        };
        assert!(upper.validate("alllowercase").is_err());
        assert!(upper.validate("hasUppercase").is_ok());

        let digit = PasswordPolicy {
            require_digit: true,
            ..base
        };
        assert!(digit.validate("nodigitshere").is_err());
        assert!(digit.validate("hasdigit1234").is_ok());

        let symbol = PasswordPolicy {
            require_symbol: true,
            ..base
        };
        assert!(symbol.validate("nosymbolhere").is_err());
        assert!(symbol.validate("has-a-symbol").is_ok());
    }

    #[test]
    fn switching_the_rule_on_starts_the_clock_now() {
        assert_eq!(resolve_since(0, None, 90, at(1000)), Some(at(1000)));
    }

    #[test]
    fn changing_the_day_count_while_on_does_not_reset_the_clock() {
        assert_eq!(
            resolve_since(90, Some(at(500)), 30, at(1000)),
            Some(at(500))
        );
    }

    #[test]
    fn switching_the_rule_off_clears_the_clock() {
        assert_eq!(resolve_since(90, Some(at(500)), 0, at(1000)), None);
    }

    #[test]
    fn staying_off_stays_cleared() {
        assert_eq!(resolve_since(0, None, 0, at(1000)), None);
    }

    #[test]
    fn a_rule_that_is_off_never_expires_anything() {
        let policy = PasswordPolicy::default();
        assert!(!policy.expired(Some(at(0)), at(1_000_000_000)));
        assert!(!policy.expired(None, at(1_000_000_000)));
    }

    #[test]
    fn a_password_changed_before_the_window_is_expired() {
        let policy = PasswordPolicy {
            max_age_days: 90,
            ..PasswordPolicy::default()
        };
        let changed = at(0);
        let just_inside = changed + chrono::Duration::days(89);
        let just_outside = changed + chrono::Duration::days(91);
        assert!(!policy.expired(Some(changed), just_inside));
        assert!(policy.expired(Some(changed), just_outside));
    }

    #[test]
    fn a_null_pass_changed_falls_back_to_when_the_rule_switched_on() {
        let policy = PasswordPolicy {
            max_age_days: 90,
            max_age_since: Some(at(0)),
            ..PasswordPolicy::default()
        };
        assert!(!policy.expired(None, at(0) + chrono::Duration::days(89)));
        assert!(policy.expired(None, at(0) + chrono::Duration::days(91)));
    }

    #[test]
    fn with_nothing_to_measure_from_nobody_is_expired() {
        let policy = PasswordPolicy {
            max_age_days: 90,
            max_age_since: None,
            ..PasswordPolicy::default()
        };
        assert!(!policy.expired(None, at(1_000_000_000)));
    }
}
