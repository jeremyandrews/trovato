//! The site's password policy (B351): minimum length, which character
//! classes it requires, and how long a password may stand before it must be
//! changed.
//!
//! Stored as one JSON value under one [`SiteConfig`] key, activation time
//! included, so it is read with one query and written with one statement, and
//! a reader never sees half of one save and half of another. Read fresh on
//! every check (as [`crate::models::site_config::RegistrationMode`] is): an
//! administrator who tightens the rule on one server tightens it for every
//! server at once, with nothing to restart.
//!
//! A policy that cannot be read is an error, never a weaker policy: every
//! caller turns it into a refusal of the password or the sign in it was
//! checking.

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

/// The site setting holding the whole policy as one JSON object.
pub const POLICY_KEY: &str = "password_policy";

/// What one save changed: the policy as it stood when the save took its lock
/// (`None` when what was stored could not be read), and as it was written.
#[derive(Debug, Clone, Copy)]
pub struct PolicyChange {
    pub before: Option<PasswordPolicy>,
    pub after: PasswordPolicy,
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
    /// Load the effective policy: the default when none is stored, an error
    /// when the stored value cannot be read or does not decode. Never a
    /// partial or weaker policy in place of one that failed to load.
    pub async fn load(pool: &PgPool) -> Result<Self> {
        let stored = SiteConfig::get(pool, POLICY_KEY)
            .await
            .context("failed to read the password policy")?;
        Self::from_stored(stored)
    }

    /// The policy a stored value holds, or the default for none.
    fn from_stored(stored: Option<serde_json::Value>) -> Result<Self> {
        let Some(value) = stored else {
            return Ok(Self::default());
        };
        let policy: Self =
            serde_json::from_value(value).context("the stored password policy does not decode")?;
        // A maximum age is always saved with the moment it was switched on;
        // without it, an account with no `pass_changed` would never expire.
        if policy.max_age_days > 0 && policy.max_age_since.is_none() {
            anyhow::bail!("the stored password policy has a maximum age but no start for it");
        }
        Ok(Self {
            min_length: policy.min_length.clamp(MIN_LENGTH_FLOOR, MAX_LENGTH),
            ..policy
        })
    }

    /// The minimum length to put in a password field's `minlength`: the
    /// policy's, or the floor when the policy cannot be read. Only a hint to
    /// the browser; the server's own check refuses when the policy cannot be
    /// read.
    pub async fn form_min_length(pool: &PgPool) -> usize {
        match Self::load(pool).await {
            Ok(policy) => policy.min_length,
            Err(e) => {
                tracing::error!(error = %e, "failed to load the password policy for a form");
                MIN_LENGTH_FLOOR
            }
        }
    }

    /// Save the policy as one value, with [`resolve_since`] deciding
    /// `max_age_since` from what was stored before. The before value is read
    /// in the same transaction, under a lock every save takes, so two
    /// administrators saving at once each record what they actually replaced.
    pub async fn save(pool: &PgPool, new: PasswordPolicyInput) -> Result<PolicyChange> {
        let mut tx = pool.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1))")
            .bind(POLICY_KEY)
            .execute(&mut *tx)
            .await
            .context("failed to lock the password policy")?;
        let stored: Option<serde_json::Value> =
            // The network's (default tenant's) row: `site_config`'s key is
            // `(tenant_id, key)`, and the policy is network-wide.
            sqlx::query_scalar("SELECT value FROM site_config WHERE key = $1 AND tenant_id = $2")
                .bind(POLICY_KEY)
                .bind(crate::models::tenant::DEFAULT_TENANT_ID)
                .fetch_optional(&mut *tx)
                .await
                .context("failed to read the password policy")?;
        // A stored value that does not decode is replaced, not kept: saving
        // the form is how an administrator repairs it.
        let before = match Self::from_stored(stored) {
            Ok(before) => Some(before),
            Err(e) => {
                tracing::warn!(error = %e, "replacing a password policy that does not decode");
                None
            }
        };
        let (old_days, old_since) = before.map_or((0, None), |b| (b.max_age_days, b.max_age_since));
        let after = Self {
            min_length: new.min_length.clamp(MIN_LENGTH_FLOOR, MAX_LENGTH),
            require_lowercase: new.require_lowercase,
            require_uppercase: new.require_uppercase,
            require_digit: new.require_digit,
            require_symbol: new.require_symbol,
            max_age_days: new.max_age_days,
            max_age_since: resolve_since(old_days, old_since, new.max_age_days, Utc::now()),
        };
        SiteConfig::set_in(
            &mut *tx,
            POLICY_KEY,
            serde_json::to_value(after).context("failed to encode the password policy")?,
            crate::models::tenant::DEFAULT_TENANT_ID,
        )
        .await?;
        tx.commit().await?;
        // Every server drops its in-memory site config, and cached pages
        // carrying a password field's `minlength` go, as a plain
        // `SiteConfig::set` would do.
        crate::cache::generation::bump(crate::cache::generation::CacheKind::SiteConfig);
        super::site_config::purge_for_key(POLICY_KEY);
        Ok(PolicyChange { before, after })
    }

    /// Check `password` against the policy. The first problem found, as the
    /// site's own words for it; counts characters, not bytes, so a site that
    /// asks for 16 characters is not quietly satisfied by 16 bytes of a
    /// multi-byte script.
    pub fn validate(&self, password: &str) -> Result<(), String> {
        if password.is_empty() {
            return Err("Password is required.".to_string());
        }
        // Counting stops one past the maximum: that already decides both
        // rules, whatever the length of what was sent.
        let length = password.chars().take(MAX_LENGTH + 1).count();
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
/// is not): an account with no `pass_changed` of its own (a password last set
/// before the column existed) has its age measured from here, so switching
/// the rule on does not expire those accounts at once. An account with a
/// `pass_changed` is measured from that, whenever it was. Left alone while
/// already on: raising or lowering the number of days does not reset anyone's
/// clock. Cleared when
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
        // Six two byte characters: 12 bytes, 6 characters. A byte count
        // would let it through; a character count refuses it.
        let short = "\u{e9}".repeat(6);
        assert_eq!(short.len(), 12);
        assert_eq!(
            policy.validate(&short),
            Err("Password must be at least 12 characters.".to_string())
        );
        // 128 two byte characters: 256 bytes, 128 characters. A byte count
        // would refuse it as too long; a character count accepts it.
        let long = "\u{e9}".repeat(MAX_LENGTH);
        assert!(long.len() > MAX_LENGTH);
        assert!(policy.validate(&long).is_ok());
    }

    #[test]
    fn nothing_stored_is_the_default_policy() {
        assert_eq!(
            PasswordPolicy::from_stored(None).unwrap(),
            PasswordPolicy::default()
        );
    }

    #[test]
    fn a_stored_policy_that_does_not_decode_is_an_error() {
        assert!(PasswordPolicy::from_stored(Some(serde_json::json!("garbage"))).is_err());
        // A value missing a field is not filled in with a weaker default.
        assert!(
            PasswordPolicy::from_stored(Some(serde_json::json!({ "min_length": 16 }))).is_err()
        );
    }

    #[test]
    fn a_stored_maximum_age_without_its_start_is_an_error() {
        // On, but with nothing to measure an account with no `pass_changed`
        // from: read as is, it would never expire those accounts.
        let stored = serde_json::to_value(PasswordPolicy {
            max_age_days: 90,
            max_age_since: None,
            ..PasswordPolicy::default()
        })
        .unwrap();
        assert!(PasswordPolicy::from_stored(Some(stored)).is_err());
        let mut absent = serde_json::to_value(PasswordPolicy {
            max_age_days: 90,
            ..PasswordPolicy::default()
        })
        .unwrap();
        absent.as_object_mut().unwrap().remove("max_age_since");
        assert!(PasswordPolicy::from_stored(Some(absent)).is_err());
    }

    #[test]
    fn a_stored_minimum_under_the_floor_is_raised_to_it() {
        let stored = serde_json::to_value(PasswordPolicy {
            min_length: 3,
            ..PasswordPolicy::default()
        })
        .unwrap();
        assert_eq!(
            PasswordPolicy::from_stored(Some(stored))
                .unwrap()
                .min_length,
            MIN_LENGTH_FLOOR
        );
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
