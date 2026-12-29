//! Account lockout service using Redis.
//!
//! Tracks failed login attempts and temporarily locks sign-in after too many
//! failures, at two levels:
//!
//! - **Per username and client address.** Five failures from one address in
//!   `ATTEMPT_WINDOW_SECS` lock that address out of that account for
//!   `LOCKOUT_DURATION_SECS`. Someone guessing from one place locks only
//!   themselves out; the owner, signing in from anywhere else, is unaffected.
//! - **Per username, across every address.** `MAX_FAILED_ATTEMPTS_PER_USER`
//!   failures in the same window, from any mix of addresses, lock the account
//!   everywhere. This is the ceiling on guessing spread across many addresses.
//!
//! Every key is built from the username lower-cased and trimmed, in this module
//! itself, because login matches usernames case-insensitively: `Admin`, `admin`
//! and ` ADMIN ` are one account and must be one counter, and no caller can
//! forget to normalise.
//!
//! A person signs in by username or by email address, and a lock is on what
//! was typed. So whoever holds the *account* ([`LockoutService::clear_account`],
//! [`LockoutService::account_locks`]) works on both, in the account's own
//! tenant.
//!
//! Wrong codes of a second factor are counted under a third name too
//! ([`code_name`]), which a new password does not clear.

use std::collections::HashMap;

use crate::models::User;
use crate::redis_conn::BoundedRedis;
use anyhow::{Context, Result};
use redis::AsyncCommands;
use redis::Client as RedisClient;
use uuid::Uuid;

/// Failed attempts from one address before that address is locked out of the
/// account.
const MAX_FAILED_ATTEMPTS: u32 = 5;

/// Failed attempts from all addresses together before the account is locked
/// everywhere.
///
/// Fifty in the window: ten times the per-address limit. An owner who mistypes
/// their password cannot plausibly get there, so it never locks a real user out
/// by accident; it takes ten addresses each spending their full five guesses.
/// And it caps guessing spread across many addresses at fifty tries per account
/// per window instead of leaving it unbounded. Lower would hand a small set of
/// addresses the old lock-the-owner-out lever again; higher would let a
/// distributed guesser try more passwords before anything stops them.
const MAX_FAILED_ATTEMPTS_PER_USER: u32 = 50;

/// Lockout duration in seconds (15 minutes).
const LOCKOUT_DURATION_SECS: u64 = 15 * 60;

/// Failed attempt tracking window in seconds (15 minutes).
const ATTEMPT_WINDOW_SECS: u64 = 15 * 60;

/// Account lockout service.
#[derive(Clone)]
pub struct LockoutService {
    redis: RedisClient,
    /// What of an address the lockout warning may log. The Redis keys always
    /// hold the full address: they are counters, and they expire.
    ip_storage: crate::client_addr::ClientIpStorage,
}

impl LockoutService {
    /// Create a new lockout service.
    pub fn new(redis: RedisClient) -> Self {
        Self {
            redis,
            ip_storage: crate::client_addr::ClientIpStorage::Full,
        }
    }

    /// Log only what `CLIENT_IP_STORAGE` allows of an address. The warning is a
    /// `system_log` row, which outlives the lockout.
    #[must_use]
    pub fn with_ip_storage(mut self, ip_storage: crate::client_addr::ClientIpStorage) -> Self {
        self.ip_storage = ip_storage;
        self
    }

    async fn conn(&self) -> Result<crate::redis_conn::SharedConnection> {
        self.redis
            .bounded_connection()
            .await
            .context("failed to get Redis connection")
    }

    /// Whether sign-in to `username` from `client_ip` is currently locked:
    /// that address is locked out of the account, or the account is locked
    /// everywhere.
    pub async fn is_locked(&self, username: &str, client_ip: &str) -> Result<bool> {
        Ok(self
            .get_lockout_remaining(username, client_ip)
            .await?
            .is_some())
    }

    /// Record a failed sign-in attempt on `username` from `client_ip`.
    ///
    /// Returns (is_now_locked, attempts_remaining) for that address.
    pub async fn record_failed_attempt(
        &self,
        username: &str,
        client_ip: &str,
    ) -> Result<(bool, u32)> {
        let mut conn = self.conn().await?;

        // The account-wide counter first: it counts every failure, whichever
        // address it came from.
        let user_attempts = bump(&mut conn, &attempts_key(username)).await?;
        if user_attempts >= MAX_FAILED_ATTEMPTS_PER_USER {
            conn.set_ex::<_, _, ()>(&lockout_key(username), "locked", LOCKOUT_DURATION_SECS)
                .await
                .context("failed to set account lockout")?;
            conn.del::<_, ()>(&attempts_key(username))
                .await
                .context("failed to clear account attempt counter")?;
            tracing::warn!(
                username = %normalize(username),
                "account locked everywhere after failures from many addresses"
            );
        }

        // Remember which addresses have counters, so `clear_all` can find them.
        let ips = ips_key(username);
        conn.sadd::<_, _, ()>(&ips, client_ip)
            .await
            .context("failed to record the attempting address")?;
        conn.expire::<_, ()>(&ips, (ATTEMPT_WINDOW_SECS + LOCKOUT_DURATION_SECS) as i64)
            .await
            .context("failed to set the address set expiry")?;

        let pair_attempts = bump(&mut conn, &pair_attempts_key(username, client_ip)).await?;
        if pair_attempts >= MAX_FAILED_ATTEMPTS {
            conn.set_ex::<_, _, ()>(
                &pair_lockout_key(username, client_ip),
                "locked",
                LOCKOUT_DURATION_SECS,
            )
            .await
            .context("failed to set lockout")?;
            conn.del::<_, ()>(&pair_attempts_key(username, client_ip))
                .await
                .context("failed to clear attempt counter")?;
            tracing::warn!(
                username = %normalize(username),
                client_ip = %self.ip_storage.kept_or_empty(client_ip),
                "sign-in locked for one address after failed attempts"
            );
            return Ok((true, 0));
        }

        if user_attempts >= MAX_FAILED_ATTEMPTS_PER_USER {
            return Ok((true, 0));
        }
        Ok((false, MAX_FAILED_ATTEMPTS - pair_attempts))
    }

    /// Clear the failed attempts of one address after it signs in successfully.
    ///
    /// Only that address's counter: a success from one place says nothing
    /// about failures from another, and clearing the account-wide counter here
    /// would let a guesser who also knows one valid sign-in reset the ceiling.
    pub async fn clear_attempts(&self, username: &str, client_ip: &str) -> Result<()> {
        let mut conn = self.conn().await?;
        conn.del::<_, ()>(&pair_attempts_key(username, client_ip))
            .await
            .context("failed to clear attempt counter")?;
        Ok(())
    }

    /// Clear all lockout state for a username: every address's attempts and
    /// lock, and the account-wide counter and lock.
    pub async fn clear_all(&self, username: &str) -> Result<()> {
        let mut conn = self.conn().await?;
        let ips: Vec<String> = conn
            .smembers(ips_key(username))
            .await
            .context("failed to read the attempting addresses")?;
        for ip in &ips {
            conn.del::<_, ()>(&pair_attempts_key(username, ip))
                .await
                .context("failed to clear attempt counter")?;
            conn.del::<_, ()>(&pair_lockout_key(username, ip))
                .await
                .context("failed to clear lockout flag")?;
        }
        for key in [
            ips_key(username),
            attempts_key(username),
            lockout_key(username),
        ] {
            conn.del::<_, ()>(&key)
                .await
                .context("failed to clear lockout state")?;
        }
        Ok(())
    }

    /// Clear every lock and failure counter of `user`, typed as the username
    /// or as the email address, in the account's own tenant whatever the
    /// current scope. Returns whether there was a lock.
    ///
    /// The `login` rate limit is a second refusal: five attempts a minute from
    /// one address, whoever they are for, and five wrong passwords spend it.
    /// So the bucket of each address that was locked out of this account is
    /// emptied too. That gives a guesser nothing: a lock takes as many
    /// attempts as the bucket gives back.
    ///
    /// # Errors
    ///
    /// When Redis cannot be reached; some of the keys may then be cleared.
    pub async fn clear_account(&self, user: &User) -> Result<bool> {
        let passwords = self.clear_passwords(user).await?;
        Ok(self.clear_names(user, &[code_name(user.id)]).await? || passwords)
    }

    /// [`Self::clear_account`] for what wrong passwords left. The count of
    /// wrong codes stays: whoever can set a new password, from the account's
    /// mailbox say, has not shown the second factor.
    ///
    /// # Errors
    ///
    /// As [`Self::clear_account`].
    pub async fn clear_passwords(&self, user: &User) -> Result<bool> {
        self.clear_names(user, &typed_forms(user)).await
    }

    async fn clear_names(&self, user: &User, names: &[String]) -> Result<bool> {
        crate::tenant_scope::scope(scope_of(user), async {
            let mut locked = false;
            for typed in names {
                let mut conn = self.conn().await?;
                let everywhere: bool = conn
                    .exists(lockout_key(typed))
                    .await
                    .context("failed to read the account lock")?;
                locked |= everywhere;
                let ips: Vec<String> = conn
                    .smembers(ips_key(typed))
                    .await
                    .context("failed to read the attempting addresses")?;
                for ip in &ips {
                    let here: bool = conn
                        .exists(pair_lockout_key(typed, ip))
                        .await
                        .context("failed to read an address's lock")?;
                    if here {
                        locked = true;
                        conn.del::<_, ()>(crate::middleware::rate_limit::counter_key("login", ip))
                            .await
                            .context("failed to empty an address's sign in limit")?;
                    }
                }
                drop(conn);
                self.clear_all(typed).await?;
            }
            Ok(locked)
        })
        .await
    }

    /// Which of `users` have a sign in lock now, and for how many seconds
    /// more: the longest of the account's locks, by either name it is typed
    /// as and from whichever address. In two round trips, whatever their
    /// number.
    ///
    /// # Errors
    ///
    /// When Redis cannot be reached.
    pub async fn account_locks(&self, users: &[User]) -> Result<HashMap<Uuid, u64>> {
        // Each account's typed forms, by the keys of its own tenant.
        let mut keys: Vec<(Uuid, String, String, String)> = Vec::new();
        for user in users {
            crate::tenant_scope::scope(scope_of(user), async {
                for typed in typed_forms(user).into_iter().chain([code_name(user.id)]) {
                    // The name part every address's key ends with.
                    let name = normalize(&typed);
                    keys.push((user.id, lockout_key(&typed), ips_key(&typed), name));
                }
            })
            .await;
        }
        let mut locks = HashMap::new();
        if keys.is_empty() {
            return Ok(locks);
        }
        let mut keep = |id: Uuid, ttl: i64| {
            if let Ok(ttl) = u64::try_from(ttl)
                && ttl > 0
            {
                let longest = locks.entry(id).or_insert(ttl);
                *longest = ttl.max(*longest);
            }
        };
        let mut conn = self.conn().await?;
        let mut pipe = redis::pipe();
        for (_, lock, ips, _) in &keys {
            pipe.ttl(lock).smembers(ips);
        }
        let found: Vec<redis::Value> = pipe
            .query_async(&mut conn)
            .await
            .context("failed to read the sign in locks")?;
        let mut pairs = redis::pipe();
        let mut paired = Vec::new();
        for ((id, _, _, name), answer) in keys.iter().zip(found.chunks(2)) {
            let [ttl, ips] = answer else { continue };
            keep(*id, redis::from_redis_value(ttl).unwrap_or(0));
            let ips: Vec<String> = redis::from_redis_value(ips).unwrap_or_default();
            for ip in ips {
                pairs.ttl(pair_lockout_key_of(name, &ip));
                paired.push(*id);
            }
        }
        if !paired.is_empty() {
            let ttls: Vec<i64> = pairs
                .query_async(&mut conn)
                .await
                .context("failed to read the addresses' locks")?;
            for (id, ttl) in paired.into_iter().zip(ttls) {
                keep(id, ttl);
            }
        }
        Ok(locks)
    }

    /// Remaining lockout time in seconds for `username` from `client_ip`, the
    /// longer of the address lock and the account lock, or `None` if neither.
    pub async fn get_lockout_remaining(
        &self,
        username: &str,
        client_ip: &str,
    ) -> Result<Option<u64>> {
        let mut conn = self.conn().await?;
        let pair: i64 = conn
            .ttl(pair_lockout_key(username, client_ip))
            .await
            .context("failed to get lockout TTL")?;
        let account: i64 = conn
            .ttl(lockout_key(username))
            .await
            .context("failed to get lockout TTL")?;
        let ttl = pair.max(account);
        Ok((ttl > 0).then_some(ttl as u64))
    }
}

/// Increment a windowed counter, starting its window on the first increment.
async fn bump(conn: &mut crate::redis_conn::SharedConnection, key: &str) -> Result<u32> {
    let attempts: u32 = conn
        .incr(key, 1)
        .await
        .context("failed to increment attempt counter")?;
    if attempts == 1 {
        conn.expire::<_, ()>(key, ATTEMPT_WINDOW_SECS as i64)
            .await
            .context("failed to set attempt expiry")?;
    }
    Ok(attempts)
}

/// The form of a username every key is built from. A site's accounts are its
/// own, so a name on a site keeps its failures apart from the same name on
/// the network or on another site: the tenant leads the name, except for the
/// default tenant, whose keys are what they always were.
fn normalize(username: &str) -> String {
    let name = username.trim().to_lowercase();
    match crate::tenant_scope::tenant() {
        Some(tenant) if tenant != crate::models::tenant::DEFAULT_TENANT_ID => {
            format!("{tenant}:{name}")
        }
        _ => name,
    }
}

/// Account-wide failure counter.
fn attempts_key(username: &str) -> String {
    format!("lockout:attempts:{}", normalize(username))
}

/// Account-wide lock.
fn lockout_key(username: &str) -> String {
    format!("lockout:locked:{}", normalize(username))
}

/// Failure counter for one address. The address comes first and cannot contain
/// `|`, so the key is unambiguous whatever the username contains.
fn pair_attempts_key(username: &str, client_ip: &str) -> String {
    format!("lockout:pair:attempts:{client_ip}|{}", normalize(username))
}

/// Lock for one address.
fn pair_lockout_key(username: &str, client_ip: &str) -> String {
    pair_lockout_key_of(&normalize(username), client_ip)
}

/// [`pair_lockout_key`] for a name already normalised.
fn pair_lockout_key_of(name: &str, client_ip: &str) -> String {
    format!("lockout:pair:locked:{client_ip}|{name}")
}

/// What a person may type to sign in as `user`: the username, and the email
/// address when there is one.
fn typed_forms(user: &User) -> Vec<String> {
    std::iter::once(user.name.as_str())
        .chain(user.mail_address())
        .map(str::to_owned)
        .collect()
}

/// The name an account's wrong codes are counted under, beside the names it
/// signs in with. No username holds a colon followed by an account's id.
pub(crate) fn code_name(user: Uuid) -> String {
    format!("second-factor:{user}")
}

/// The scope of a request on `user`'s own host, whose keys theirs are.
fn scope_of(user: &User) -> crate::tenant_scope::Scope {
    crate::tenant_scope::Scope {
        tenant: user.tenant_id,
        network_host: user.tenant_id == crate::models::tenant::DEFAULT_TENANT_ID,
    }
}

/// The addresses with failure state for an account, for
/// [`LockoutService::clear_all`] and [`LockoutService::clear_account`].
fn ips_key(username: &str) -> String {
    format!("lockout:ips:{}", normalize(username))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Login matches usernames case-insensitively (`LOWER(name) = LOWER($1)`),
    /// so the lockout must count every spelling of one account together, and a
    /// stray space must not buy a fresh counter either.
    #[test]
    fn every_capitalisation_and_padding_of_a_username_shares_its_keys() {
        for variant in ["Admin", "ADMIN", "admin", " admin", "admin ", "\tAdMiN\n"] {
            assert_eq!(attempts_key(variant), attempts_key("admin"), "{variant:?}");
            assert_eq!(lockout_key(variant), lockout_key("admin"), "{variant:?}");
        }
    }

    #[test]
    fn the_per_address_keys_are_normalised_too_and_keep_addresses_apart() {
        assert_eq!(
            pair_attempts_key(" Admin", "10.0.0.1"),
            pair_attempts_key("admin", "10.0.0.1")
        );
        assert_eq!(
            pair_lockout_key("ADMIN", "::1"),
            pair_lockout_key("admin", "::1")
        );
        assert_ne!(
            pair_attempts_key("admin", "10.0.0.1"),
            pair_attempts_key("admin", "10.0.0.2")
        );
        assert_ne!(
            pair_attempts_key("admin", "10.0.0.1"),
            attempts_key("admin")
        );
    }

    /// Guard: already true before normalisation; kept so lower-casing can never
    /// merge two different accounts.
    #[test]
    fn different_usernames_keep_different_keys() {
        assert_ne!(attempts_key("alice"), attempts_key("bob"));
        assert_ne!(lockout_key("alice"), lockout_key("bob"));
    }
}

#[cfg(test)]
mod tenant_tests {
    use super::*;
    use crate::tenant_scope::{Scope, scope};
    use uuid::Uuid;

    /// Two sites' `alice` are two accounts: their failure counters and locks
    /// are two sets of keys, and the network's keys are what they were.
    #[tokio::test]
    async fn the_same_name_on_two_tenants_has_separate_keys() {
        let at = |tenant: Uuid| Scope {
            tenant,
            network_host: false,
        };
        let (one, two) = (Uuid::now_v7(), Uuid::now_v7());
        let key_one = scope(at(one), async { attempts_key("alice") }).await;
        let key_two = scope(at(two), async { attempts_key("alice") }).await;
        assert_ne!(key_one, key_two);
        assert_ne!(key_one, attempts_key("alice"));
        let network = scope(at(crate::models::tenant::DEFAULT_TENANT_ID), async {
            attempts_key("alice")
        })
        .await;
        assert_eq!(network, attempts_key("alice"));
    }
}
