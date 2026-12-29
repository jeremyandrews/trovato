//! TOTP (RFC 6238) enrolment and one-time recovery codes (B350).
//!
//! The stored TOTP secret is never the plain secret: it is sealed under
//! [`crate::secret_box::SecretBox`] with the owning user's id as associated
//! data (see [`seal_secret`]/[`unseal_secret`]). A recovery code is never
//! stored at all — only its HMAC-SHA256 under a second key the same
//! `SecretBox` derives, compared in constant time
//! ([`recovery_code_matches`]), because a one-time code needs no more than a
//! password does.
//!
//! Replay protection is [`checked_step`] returning the matched time step
//! rather than a bare yes/no: the caller persists `last_used_step` with that
//! value in the same statement that checks it was not already used
//! ([`crate::models::UserTotp::advance_step`]), so two requests racing to
//! replay one code cannot both win.

use anyhow::{Context, Result};
use hmac::{Hmac, Mac};
use rand::Rng;
use sha2::Sha256;
use subtle::ConstantTimeEq;
use totp_rs::{Algorithm, Builder, Totp};
use uuid::Uuid;

use crate::secret_box::SecretBox;

/// HKDF purpose label for sealing the TOTP secret.
const TOTP_SECRET_PURPOSE: &str = "totp.secret";
/// HKDF purpose label for the recovery-code HMAC key. Deliberately not
/// [`TOTP_SECRET_PURPOSE`]: a key derived for one purpose must say nothing
/// about a key derived for the other, even under the same master key.
const RECOVERY_CODE_PURPOSE: &str = "totp.recovery_code";

/// How many recovery codes a confirmed enrolment gets.
pub const RECOVERY_CODE_COUNT: usize = 10;
/// Characters per recovery code.
const RECOVERY_CODE_LEN: usize = 10;
/// RFC 4648 base32 alphabet (no padding character needed: every code is a
/// fixed length).
const BASE32_ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

/// Build a [`Totp`]: SHA-1, 6 digits, 30-second step, one step of skew (the
/// RFC 6238 recommended values, and what every authenticator app assumes).
///
/// `secret` is `None` to generate a fresh random secret (new enrolment) or
/// `Some` to rebuild the `Totp` from a previously stored, now-unsealed secret
/// (checking a code). `issuer`/`account_name` are what the QR code and
/// manual-entry label show; a check does not need them to be meaningful, only
/// present (`build` requires them non-empty for `to_url`, which checking
/// never calls). Both are cut to what such an address can carry
/// (no colon, a bounded length), so any site name gives a QR code that scans.
pub fn build_totp(secret: Option<Vec<u8>>, issuer: &str, account_name: &str) -> Result<Totp> {
    let issuer = address_label(issuer);
    let mut builder = Builder::new()
        .with_algorithm(Algorithm::SHA1)
        .with_issuer((!issuer.is_empty()).then_some(issuer.as_str()))
        .with_account_name(address_label(account_name));
    if let Some(secret) = secret {
        builder = builder.with_secret(secret);
    }
    builder.build().map_err(|e| anyhow::anyhow!("{e}"))
}

/// The most characters one name takes in an `otpauth://` address, percent
/// encoded. The address holds the site's name twice and the account's once;
/// at this length the QR code stays coarse enough for a phone to read off a
/// small screen.
const ADDRESS_LABEL_MAX: usize = 120;

/// `name` as an `otpauth://` address can carry it: a colon, which would end
/// the site's name there, and control characters are left out, runs of spaces
/// are one, and a long name is cut at a character.
fn address_label(name: &str) -> String {
    let kept: String = name
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .filter(|c| *c != ':')
        .collect();
    let mut room = ADDRESS_LABEL_MAX;
    let mut label = String::new();
    for c in kept
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
    {
        let length = if c.is_ascii_alphanumeric() {
            1
        } else {
            3 * c.len_utf8()
        };
        if length > room {
            break;
        }
        room -= length;
        label.push(c);
    }
    label.trim_end().to_string()
}

/// Seal `totp`'s secret under `secret_box`, bound to `user_id`.
pub fn seal_secret(secret_box: &SecretBox, user_id: Uuid, totp: &Totp) -> Vec<u8> {
    secret_box.seal(
        TOTP_SECRET_PURPOSE,
        user_id.as_bytes(),
        totp.secret().as_ref(),
    )
}

/// Unseal a secret stored for `user_id`.
pub fn unseal_secret(secret_box: &SecretBox, user_id: Uuid, sealed: &[u8]) -> Result<Vec<u8>> {
    secret_box
        .open(TOTP_SECRET_PURPOSE, user_id.as_bytes(), sealed)
        .map_err(|_| anyhow::anyhow!("could not unseal the stored TOTP secret"))
}

/// The manual-entry secret, base32, as the setup page shows it.
pub fn manual_secret(totp: &Totp) -> String {
    totp.secret().to_base32()
}

/// [`manual_secret`] in groups of four, as a person reads and types it.
/// Authenticator apps ignore the spaces.
pub fn grouped_secret(totp: &Totp) -> String {
    let mut out = String::new();
    for (i, c) in manual_secret(totp).chars().enumerate() {
        if i > 0 && i % 4 == 0 {
            out.push(' ');
        }
        out.push(c);
    }
    out
}

/// Inline `<svg>` for the setup page's QR code, encoding the `otpauth://` URL.
///
/// No inline `<script>` or `<style>`: plain SVG markup with presentation
/// attributes, which the kernel's CSP (no `'unsafe-inline'` on `script-src`)
/// has no opinion about either way. Black on white with the blank border a
/// reader needs, whatever the page's colours are. It carries no text of its
/// own: the page names it, in the reader's language.
pub fn qr_svg(totp: &Totp) -> Result<String> {
    let url = totp.to_url().context("could not build the otpauth URL")?;
    let qr = qrcodegen::QrCode::encode_text(&url, qrcodegen::QrCodeEcc::Medium)
        .map_err(|_| anyhow::anyhow!("the otpauth URL is too long to encode as a QR code"))?;
    Ok(qr_to_svg(&qr, 4))
}

/// Render a [`qrcodegen::QrCode`] as a self-contained `<svg>` element.
fn qr_to_svg(qr: &qrcodegen::QrCode, border: i32) -> String {
    let dimension = qr.size() + border * 2;
    let mut path = String::new();
    for y in 0..qr.size() {
        for x in 0..qr.size() {
            if qr.get_module(x, y) {
                if !path.is_empty() {
                    path.push(' ');
                }
                path.push_str(&format!("M{},{}h1v1h-1z", x + border, y + border));
            }
        }
    }
    format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {dimension} {dimension}\" \
         width=\"272\" height=\"272\" \
         aria-hidden=\"true\" shape-rendering=\"crispEdges\">\
         <rect width=\"100%\" height=\"100%\" fill=\"#ffffff\"/>\
         <path d=\"{path}\" fill=\"#000000\"/></svg>"
    )
}

/// Check `code` against `totp`, accepting only a time step strictly greater
/// than `last_used_step`. Returns the matched step on success, for the caller
/// to persist atomically with [`crate::models::UserTotp::advance_step`].
/// Spaces and dashes are ignored: apps show a code as `123 456`.
///
/// This function alone does not prevent replay — two concurrent calls given
/// the same still-valid code both return the same step. The database
/// statement that conditions the update on `last_used_step < step` is what
/// makes only one of them stick.
pub fn checked_step(totp: &Totp, code: &str, last_used_step: i64) -> Option<i64> {
    let now = u64::try_from(chrono::Utc::now().timestamp()).unwrap_or(0);
    let digits: String = code
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .take(7)
        .collect();
    let step = i64::try_from(totp.check(&digits, now)?).ok()?;
    (step > last_used_step).then_some(step)
}

/// Fresh recovery codes for a confirmed enrolment: each a plaintext code to
/// show once, paired with the HMAC-SHA256 to store instead of it.
pub fn generate_recovery_codes(secret_box: &SecretBox, user_id: Uuid) -> Vec<(String, Vec<u8>)> {
    let mut rng = rand::thread_rng();
    let mut codes: Vec<(String, Vec<u8>)> = Vec::with_capacity(RECOVERY_CODE_COUNT);
    // A repeated draw is discarded: two equal codes would be two spendable rows
    // for one displayed value.
    while codes.len() < RECOVERY_CODE_COUNT {
        let code: String = (0..RECOVERY_CODE_LEN)
            .map(|_| BASE32_ALPHABET[rng.gen_range(0..32)] as char)
            .collect();
        if codes.iter().any(|(c, _)| *c == code) {
            continue;
        }
        let hash = hash_recovery_code(secret_box, user_id, &code);
        codes.push((code, hash));
    }
    codes
}

/// Format a recovery code in groups for display, e.g. `ABCDE-FGHIJ`.
pub fn format_recovery_code(code: &str) -> String {
    let half = code.chars().count() / 2;
    let first: String = code.chars().take(half).collect();
    let rest: String = code.chars().skip(half).collect();
    format!("{first}-{rest}")
}

/// Normalize a recovery code as a user might type it back (stray spaces,
/// the display dash, lower case) before hashing or comparing it.
fn normalize_recovery_code(code: &str) -> String {
    code.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .flat_map(char::to_uppercase)
        .collect()
}

/// HMAC-SHA256 of `code` (normalized) under the recovery-code purpose key,
/// bound to `user_id` — never the code itself.
pub fn hash_recovery_code(secret_box: &SecretBox, user_id: Uuid, code: &str) -> Vec<u8> {
    let key = secret_box.derive_key(RECOVERY_CODE_PURPOSE);
    #[allow(clippy::expect_used)] // HMAC-SHA256 accepts a key of any length.
    let mut mac = Hmac::<Sha256>::new_from_slice(&key).expect("HMAC accepts any key length");
    mac.update(user_id.as_bytes());
    mac.update(normalize_recovery_code(code).as_bytes());
    mac.finalize().into_bytes().to_vec()
}

/// Constant-time: does `hash` match the HMAC of `code` for `user_id`?
pub fn recovery_code_matches(
    secret_box: &SecretBox,
    user_id: Uuid,
    code: &str,
    hash: &[u8],
) -> bool {
    first_recovery_match(secret_box, user_id, code, std::iter::once(hash)).is_some()
}

/// The longest submitted recovery code worth hashing, counting the display
/// dash and stray spaces. Anything longer cannot be a code.
const RECOVERY_INPUT_MAX: usize = 64;

/// The position of the first of `hashes` that matches `code` for `user_id`.
/// The submitted code is bounded and hashed once, then compared in constant
/// time against every hash, so the work does not multiply by the batch size.
pub fn first_recovery_match<'a>(
    secret_box: &SecretBox,
    user_id: Uuid,
    code: &str,
    hashes: impl IntoIterator<Item = &'a [u8]>,
) -> Option<usize> {
    if code.len() > RECOVERY_INPUT_MAX {
        return None;
    }
    let expected = hash_recovery_code(secret_box, user_id, code);
    let mut found = None;
    for (i, hash) in hashes.into_iter().enumerate() {
        if bool::from(expected.as_slice().ct_eq(hash)) && found.is_none() {
            found = Some(i);
        }
    }
    found
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn secret_box() -> SecretBox {
        SecretBox::new([7u8; 32])
    }

    #[test]
    fn a_fresh_totp_has_a_working_secret_and_url() {
        let totp = build_totp(None, "Trovato", "alice").unwrap();
        assert!(!manual_secret(&totp).is_empty());
        assert!(qr_svg(&totp).unwrap().starts_with("<svg"));
    }

    /// The names a QR code holds for a site called `site`, read back from the
    /// address it encodes.
    fn names_in_address(site: &str) -> (String, String) {
        let totp = build_totp(None, site, "alice").unwrap();
        let url = totp.to_url().unwrap();
        // An address with a name twice over in it still draws, at a size a
        // phone reads: version 20 is 97 modules a side.
        let qr = qrcodegen::QrCode::encode_text(&url, qrcodegen::QrCodeEcc::Medium).unwrap();
        assert!(
            qr.version().value() <= 20,
            "{site}: {}",
            qr.version().value()
        );
        let read = Totp::from_url(&url).unwrap();
        assert_eq!(read.secret().as_ref(), totp.secret().as_ref(), "{site}");
        let label = url
            .trim_start_matches("otpauth://totp/")
            .split('?')
            .next()
            .unwrap();
        let (issuer, account) = label.split_once(':').unwrap_or(("", label));
        let parameter = url::Url::parse(&url)
            .unwrap()
            .query_pairs()
            .find(|(k, _)| k == "issuer")
            .map(|(_, v)| v.into_owned())
            .unwrap_or_default();
        let issuer = urlencoding::decode(issuer).unwrap().into_owned();
        assert_eq!(issuer, parameter, "{site}");
        (issuer, account.to_string())
    }

    #[test]
    fn any_site_name_makes_an_address_an_app_reads() {
        for (site, expected) in [
            ("Trovato", "Trovato"),
            ("News: Rome / Milan", "News Rome / Milan"),
            ("Caffè Ünïcode & 東京", "Caffè Ünïcode & 東京"),
            ("50% off? #1 a+b", "50% off? #1 a+b"),
            ("two\nlines", "two lines"),
            (" : ", ""),
        ] {
            let read = names_in_address(site);
            assert_eq!(read, (expected.to_string(), "alice".to_string()), "{site}");
        }
        for long in [
            "a".repeat(255),
            "東".repeat(255),
            "🎉".repeat(255),
            "a b ".repeat(80),
        ] {
            let (issuer, account) = names_in_address(&long);
            assert!(!issuer.is_empty() && long.starts_with(&issuer), "{issuer}");
            assert_eq!(account, "alice");
        }
    }

    #[test]
    fn the_key_to_type_is_the_secret_in_groups() {
        let totp = build_totp(None, "Trovato", "alice").unwrap();
        let grouped = grouped_secret(&totp);
        assert!(grouped.split(' ').all(|g| g.len() == 4), "{grouped}");
        assert_eq!(grouped.replace(' ', ""), manual_secret(&totp));
    }

    #[test]
    fn secret_round_trips_through_the_secret_box() {
        let sb = secret_box();
        let user_id = Uuid::new_v4();
        let totp = build_totp(None, "Trovato", "alice").unwrap();
        let sealed = seal_secret(&sb, user_id, &totp);
        let unsealed = unseal_secret(&sb, user_id, &sealed).unwrap();
        assert_eq!(unsealed, totp.secret().as_ref());
        // Not the plain secret: the sealed bytes must differ from it.
        assert_ne!(sealed, totp.secret().as_ref());
    }

    #[test]
    fn checked_step_rejects_a_replayed_step() {
        let totp = build_totp(None, "Trovato", "alice").unwrap();
        let now = u64::try_from(chrono::Utc::now().timestamp()).unwrap();
        let code = totp.generate(now).to_string();

        let step = checked_step(&totp, &code, 0).expect("a fresh code must check out");
        // The same code again, with `last_used_step` already at the step it
        // matched, must not check out a second time.
        assert_eq!(checked_step(&totp, &code, step), None);
    }

    #[test]
    fn checked_step_rejects_a_wrong_code() {
        let totp = build_totp(None, "Trovato", "alice").unwrap();
        let now = u64::try_from(chrono::Utc::now().timestamp()).unwrap();
        // A code that differs from every step the check accepts.
        let accepted: Vec<String> = [now - 30, now, now + 30]
            .iter()
            .map(|t| totp.generate(*t).to_string())
            .collect();
        let wrong = (0..1_000_000u32)
            .map(|n| format!("{n:06}"))
            .find(|c| !accepted.contains(c))
            .unwrap();
        assert_eq!(checked_step(&totp, &wrong, 0), None);
    }

    #[test]
    fn recovery_codes_are_distinct_and_verify() {
        let sb = secret_box();
        let user_id = Uuid::new_v4();
        let codes = generate_recovery_codes(&sb, user_id);
        assert_eq!(codes.len(), RECOVERY_CODE_COUNT);

        let plain: std::collections::HashSet<_> = codes.iter().map(|(c, _)| c.clone()).collect();
        assert_eq!(plain.len(), RECOVERY_CODE_COUNT, "codes must not repeat");

        for (code, hash) in &codes {
            assert!(recovery_code_matches(&sb, user_id, code, hash));
            // Not stored in the clear: the hash must not be the code's bytes.
            assert_ne!(hash.as_slice(), code.as_bytes());
        }
    }

    #[test]
    fn a_recovery_code_does_not_match_another_users_hash() {
        let sb = secret_box();
        let (code, hash) = &generate_recovery_codes(&sb, Uuid::new_v4())[0];
        let other_user = Uuid::new_v4();
        assert!(!recovery_code_matches(&sb, other_user, code, hash));
    }

    #[test]
    fn formatting_never_panics_on_multibyte_input() {
        assert_eq!(format_recovery_code("é"), "-é");
        assert_eq!(format_recovery_code("éa"), "é-a");
    }

    #[test]
    fn one_hash_pass_finds_the_matching_row_and_bounds_input() {
        let sb = secret_box();
        let user_id = Uuid::new_v4();
        let codes = generate_recovery_codes(&sb, user_id);
        let hashes: Vec<&[u8]> = codes.iter().map(|(_, h)| h.as_slice()).collect();
        assert_eq!(
            first_recovery_match(&sb, user_id, &codes[3].0, hashes.iter().copied()),
            Some(3)
        );
        assert_eq!(
            first_recovery_match(&sb, user_id, "ZZZZZZZZZZ", hashes.iter().copied()),
            None
        );
        let long = "A".repeat(RECOVERY_INPUT_MAX + 1);
        assert_eq!(
            first_recovery_match(&sb, user_id, &long, hashes.iter().copied()),
            None
        );
    }

    #[test]
    fn display_formatting_is_reversible_by_normalization() {
        let code = "ABCDEFGHIJ";
        let shown = format_recovery_code(code);
        assert_eq!(shown, "ABCDE-FGHIJ");
        assert_eq!(normalize_recovery_code(&shown.to_lowercase()), code);
    }
}
