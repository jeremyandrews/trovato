//! Verifiers for the password hashes a Drupal site stores, so an account
//! imported with one can sign in with its old password.
//!
//! Only an import stores one of these (`import::user`); Trovato never writes
//! one. The first successful sign in replaces it with an Argon2id hash
//! (`User::upgrade_legacy_password`).
//!
//! The formats and where Drupal 10.3.x defines them (all under
//! `core/lib/Drupal/Core/Password/`):
//!
//! - `$2y$` bcrypt, from PHP `password_hash`, what Drupal 10.1 and later write:
//!   `PhpPassword::check` (`PhpPassword.php`, line 43, `password_verify` at
//!   line 53). Passwords over 512 bytes never match (line 45).
//! - `$S$` salted SHA 512 portable hash, Drupal 7 to 10.0:
//!   `PhpassHashedPasswordBase::check` (`PhpassHashedPasswordBase.php`, line
//!   262; the `$S$` case at line 280) and `crypt` (line 192): the 12
//!   character setting (`$S$`, one character of the log2 iteration count, an
//!   8 character salt), `hash(salt . password)`, then `2^count` rounds of
//!   `hash(previous . password)`, encoded with the crypt base 64 alphabet
//!   `./0-9A-Za-z` (`$ITOA64`, line 37; `base64Encode`, line 96) and
//!   truncated to 55 characters (`HASH_LENGTH`, line 29). The count must be
//!   between 7 and 30 (`MIN_HASH_COUNT` and `MAX_HASH_COUNT`, lines 19 and
//!   24); the compare is `hash_equals` (line 302).
//! - `$P$` and `$H$` portable MD5 hash (phpass, phpBB3; Drupal 6 and imported
//!   accounts): the same function with MD5 (lines 285 to 290).
//! - `U$` prefix, an account Drupal 6 migrated to 7 (`user_update_7000`): the
//!   rest of the string is a `$S$` (or `$P$`) hash of the lowercase hex MD5
//!   of the password (lines 267 to 272).
//!
//! Every comparison is constant time. The cost of a portable hash is the
//! stored iteration count, capped at 2^20 here to bound the work an imported
//! value can demand (Drupal's own default is 2^16); a bcrypt cost over 16 is
//! likewise refused (Drupal allows up to 30 and PHP up to 31). Neither limit
//! is a weakening: a hash beyond it is simply not recognised, import refuses
//! it, and the account resets its password.

use md5::Digest as _;
use subtle::ConstantTimeEq;

/// `PasswordInterface::PASSWORD_MAX_LENGTH`: Drupal refuses a longer password.
const PASSWORD_MAX_LENGTH: usize = 512;
/// `PhpassHashedPasswordBase::MIN_HASH_COUNT`.
const MIN_COUNT_LOG2: usize = 7;
/// Drupal allows 30; this verifier stops at 20 (see the module docs).
const MAX_COUNT_LOG2: usize = 20;
/// The highest bcrypt cost accepted.
const MAX_BCRYPT_COST: u32 = 16;
/// `PhpassHashedPasswordBase::$ITOA64`.
const ITOA64: &[u8; 64] = b"./0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

/// Which function a portable hash iterates.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Portable {
    Sha512,
    Md5,
}

/// A recognised legacy format, with the string to verify.
enum Format<'a> {
    Bcrypt,
    /// A portable hash; `premd5` is the `U$` form, whose password is first
    /// replaced by its hex MD5.
    Portable {
        algo: Portable,
        hash: &'a str,
        premd5: bool,
    },
}

/// Recognise `hash` as one of the supported formats, with a well formed
/// setting; `None` otherwise.
fn recognise(hash: &str) -> Option<Format<'_>> {
    if let Some(rest) = hash.strip_prefix("$2y$") {
        // `$2y$` + two digit cost + `$` + 53 characters of salt and hash.
        let cost: u32 = rest.get(..2)?.parse().ok()?;
        let valid = rest.len() == 56
            && rest.as_bytes()[2] == b'$'
            && (4..=MAX_BCRYPT_COST).contains(&cost)
            && rest.as_bytes()[3..]
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || *b == b'.' || *b == b'/');
        return valid.then_some(Format::Bcrypt);
    }
    let (premd5, stored) = match hash.strip_prefix('U').filter(|_| hash.starts_with("U$")) {
        Some(rest) => (true, rest),
        None => (false, hash),
    };
    let algo = match stored.get(..3)? {
        "$S$" => Portable::Sha512,
        "$P$" | "$H$" => Portable::Md5,
        _ => return None,
    };
    let b = stored.as_bytes();
    // 3 + count + 8 salt + the encoded digest (86 characters, truncated to 55
    // in all, for SHA 512; 22 for MD5).
    let expected = match algo {
        Portable::Sha512 => 55,
        Portable::Md5 => 34,
    };
    if b.len() != expected {
        return None;
    }
    let count = ITOA64.iter().position(|c| *c == b[3])?;
    // The last character of a 22 character MD5 digest carries two bits, so
    // only `.`, `/`, `0` and `1` can end one; any other can never match.
    let tail_ok = algo == Portable::Sha512 || matches!(b[33], b'.' | b'/' | b'0' | b'1');
    let valid = (MIN_COUNT_LOG2..=MAX_COUNT_LOG2).contains(&count)
        && tail_ok
        && b[4..].iter().all(|c| ITOA64.contains(c));
    valid.then_some(Format::Portable {
        algo,
        hash: stored,
        premd5,
    })
}

/// Whether `hash` is in a format [`verify`] checks.
#[must_use]
pub fn is_legacy_hash(hash: &str) -> bool {
    recognise(hash).is_some()
}

/// Whether `password` matches the legacy `hash`. `false` for a hash in no
/// recognised format.
#[must_use]
pub fn verify(hash: &str, password: &str) -> bool {
    if password.len() > PASSWORD_MAX_LENGTH {
        return false;
    }
    match recognise(hash) {
        None => false,
        Some(Format::Bcrypt) => {
            // PHP truncates to 72 bytes; the crate refuses a longer input.
            let bytes = password.as_bytes();
            let bytes = &bytes[..bytes.len().min(72)];
            // The crate compares in constant time. A NUL byte is an error,
            // which is a mismatch.
            bcrypt::verify(bytes, hash).unwrap_or(false)
        }
        Some(Format::Portable { algo, hash, premd5 }) => {
            let computed = if premd5 {
                let hex = hex::encode(md5::Md5::digest(password.as_bytes()));
                portable(algo, hex.as_bytes(), hash)
            } else {
                portable(algo, password.as_bytes(), hash)
            };
            bool::from(computed.as_bytes().ct_eq(hash.as_bytes()))
        }
    }
}

/// `PhpassHashedPasswordBase::crypt`: the hash of `password` under the
/// setting in the first 12 characters of `setting`, truncated to its length.
fn portable(algo: Portable, password: &[u8], setting: &str) -> String {
    let setting = &setting.as_bytes()[..12];
    // `recognise` checked the count character is in the alphabet.
    let count_log2 = ITOA64.iter().position(|c| *c == setting[3]).unwrap_or(0);
    let salt = &setting[4..12];
    let digest = match algo {
        Portable::Sha512 => iterate::<sha2::Sha512>(salt, password, count_log2),
        Portable::Md5 => iterate_md5(salt, password, count_log2),
    };
    let mut out = setting.to_vec();
    out.extend(base64_encode(&digest));
    out.truncate(55);
    String::from_utf8(out).unwrap_or_default()
}

/// `hash(salt . password)`, then `2^count_log2` rounds of
/// `hash(previous . password)`.
fn iterate<D: sha2::Digest>(salt: &[u8], password: &[u8], count_log2: usize) -> Vec<u8> {
    let mut h = D::new()
        .chain_update(salt)
        .chain_update(password)
        .finalize();
    for _ in 0..(1usize << count_log2) {
        h = D::new().chain_update(&h).chain_update(password).finalize();
    }
    h.to_vec()
}

/// [`iterate`] for MD5, which sits on the `md-5` crate's `Digest` trait.
fn iterate_md5(salt: &[u8], password: &[u8], count_log2: usize) -> Vec<u8> {
    let mut h = md5::Md5::new()
        .chain_update(salt)
        .chain_update(password)
        .finalize();
    for _ in 0..(1usize << count_log2) {
        h = md5::Md5::new()
            .chain_update(h)
            .chain_update(password)
            .finalize();
    }
    h.to_vec()
}

/// `PhpassHashedPasswordBase::base64Encode`: little endian groups of three
/// bytes, six bits at a time, in the crypt alphabet, no padding.
fn base64_encode(input: &[u8]) -> Vec<u8> {
    let count = input.len();
    let mut out = Vec::with_capacity(count * 4 / 3 + 2);
    let mut i = 0;
    loop {
        let mut value = u32::from(input[i]);
        i += 1;
        out.push(ITOA64[(value & 0x3f) as usize]);
        if i < count {
            value |= u32::from(input[i]) << 8;
        }
        out.push(ITOA64[((value >> 6) & 0x3f) as usize]);
        if i >= count {
            break;
        }
        i += 1;
        if i < count {
            value |= u32::from(input[i]) << 16;
        }
        out.push(ITOA64[((value >> 12) & 0x3f) as usize]);
        if i >= count {
            break;
        }
        i += 1;
        out.push(ITOA64[((value >> 18) & 0x3f) as usize]);
        if i >= count {
            break;
        }
    }
    out
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// Vectors made with PHP 8.4: `password_hash($p, PASSWORD_BCRYPT,
    /// ["cost" => 5])`, and a line for line port of Drupal 10.3.x
    /// `PhpassHashedPasswordBase::crypt` for the portable ones.
    const VECTORS: &[(&str, &str)] = &[
        (
            "$2y$05$XDmb0DlTuoaOuNS5WJL22e20PVe4OEoqrUBGtR9L/WJI63ZOacHh6",
            "pw1",
        ),
        (
            "$2y$05$ZfvmH9wRKcICL1.qnvLvWeI9CUUwyMxplYmQI/gs5xBLKPl4YRqGC",
            "pässword",
        ),
        (
            "$S$7abcdefghVlN8QUJsB/yphZcPoBD0ZQWAjUbSR75Cm7eZ4DAs9Ja",
            "correct horse",
        ),
        (
            "$S$5Zx9.Qw/kz3rAa0nLjAmRUp0F8hlGpQB/8XMBYAyxKuaFiMiZBcQ",
            "pässword",
        ),
        ("$P$712345678fCTPDEK5pWc9v/SzXbiP60", "phpass-pw"),
        ("$H$6saltsaltS6PsuTt5wlCGAro3AVVcD/", "phpbb-pw"),
        (
            "U$S$9abcdefghZG.oWloBvzyWdnp4x.SdsGO0Xd27zN4aCkoQ//FM87x",
            "oldsite6",
        ),
        ("U$P$9abcdefgha8SFJQbGAZsLtB1EE.84h0", "oldsite6"),
    ];

    #[test]
    fn every_format_verifies_its_password() {
        for (hash, password) in VECTORS {
            assert!(is_legacy_hash(hash), "{hash} not recognised");
            assert!(verify(hash, password), "{hash} did not verify");
        }
    }

    #[test]
    fn a_wrong_password_never_verifies() {
        for (hash, password) in VECTORS {
            assert!(!verify(hash, &format!("{password}x")));
            assert!(!verify(hash, ""));
        }
    }

    #[test]
    fn unrecognised_formats_are_false() {
        for hash in [
            "",
            "plain",
            "$2a$05$XDmb0DlTuoaOuNS5WJL22e20PVe4OEoqrUBGtR9L/WJI63ZOacHh6",
            "$2y$31$XDmb0DlTuoaOuNS5WJL22e20PVe4OEoqrUBGtR9L/WJI63ZOacHh6",
            "$S$7abcdefg",
            "$S$zabcdefghVlN8QUJsB/yphZcPoBD0ZQWAjUbSR75Cm7eZ4DAs9Ja",
            "$Q$7abcdefghVlN8QUJsB/yphZcPoBD0ZQWAjUbSR75Cm7eZ4DAs9Ja",
            "U$$2y$05$XDmb0DlTuoaOuNS5WJL22e20PVe4OEoqrUBGtR9L/WJI63ZOacHh6",
        ] {
            assert!(!is_legacy_hash(hash), "{hash}");
            assert!(!verify(hash, "pw1"), "{hash}");
        }
    }

    #[test]
    fn an_md5_hash_no_digest_can_equal_is_not_recognised() {
        // The final character of the valid `$P$` vector, replaced by one a
        // 16 byte digest can never end in.
        let bad = "$P$712345678fCTPDEK5pWc9v/SzXbiP6z";
        assert!(!is_legacy_hash(bad));
        assert!(is_legacy_hash(VECTORS[4].0));
    }

    #[test]
    fn a_password_over_the_drupal_limit_never_matches() {
        // A bcrypt hash of 72 'a's: PHP truncates to 72 bytes, so 512 'a's
        // match it and only the 512 byte limit refuses 513.
        let hash = bcrypt::hash_with_result("a".repeat(72), 4)
            .unwrap()
            .to_string()
            .replacen("$2b$", "$2y$", 1);
        assert!(is_legacy_hash(&hash));
        assert!(verify(&hash, &"a".repeat(72)));
        assert!(verify(&hash, &"a".repeat(512)));
        assert!(!verify(&hash, &"a".repeat(513)));
    }

    #[test]
    fn a_non_ascii_character_in_a_hash_does_not_panic() {
        assert!(!verify(
            "$S$7ab\u{e9}defghVlN8QUJsB/yphZcPoBD0ZQWAjUbSR75Cm7eZ4DAs9Ja",
            "x"
        ));
        assert!(!verify("$P$7ab\u{e9}", "x"));
    }
}
