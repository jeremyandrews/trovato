//! Encryption at rest for small secrets (B350): the TOTP secret today, a
//! future caller tomorrow.
//!
//! One master key, `ENCRYPTION_KEY` (see [`crate::config::Config::encryption_key`]),
//! never used to encrypt anything directly. Each caller passes a `purpose`
//! label, and [`SecretBox::seal`]/[`SecretBox::open`] derive a key scoped to
//! that label with HKDF-SHA256 before touching AES-256-GCM, so a key leaked
//! or reused for one purpose says nothing about any other. The caller also
//! supplies associated data (typically the owning row's id) bound into the
//! ciphertext: a sealed value moved to a different row fails to open.
//!
//! The nonce is 96 bits, drawn fresh from the thread-local CSPRNG (seeded
//! from the OS) for every call, and stored alongside the ciphertext rather
//! than derived or reused. This is the standard AES-GCM construction, where
//! nonce reuse under the same key breaks confidentiality.

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use hkdf::Hkdf;
use rand::RngCore;
use sha2::Sha256;

/// Bytes of the random nonce prepended to every sealed value.
const NONCE_LEN: usize = 12;

/// Something went wrong opening a sealed value: wrong key, wrong purpose,
/// wrong associated data, or a value that was never valid ciphertext.
///
/// Deliberately not more specific: an oracle that distinguishes "bad key"
/// from "bad associated data" from "truncated" is a side channel, and nothing
/// a caller does differs by which of these happened.
#[derive(Debug, thiserror::Error)]
#[error("could not open the sealed value")]
pub struct OpenError;

/// Encrypts and decrypts small secrets under the deployment's `ENCRYPTION_KEY`.
///
/// Holds the 32-byte master key only; every operation derives a
/// purpose-scoped key from it rather than using it directly.
pub struct SecretBox {
    master_key: [u8; 32],
}

impl SecretBox {
    /// Wrap a 32-byte master key (the parsed `ENCRYPTION_KEY`).
    pub fn new(master_key: [u8; 32]) -> Self {
        Self { master_key }
    }

    /// Derive a 32-byte key for one `purpose`: HKDF-SHA256 over the master
    /// key, with `purpose` as the HKDF `info`. Two different purpose labels
    /// never share a derived key, even under the same master key.
    ///
    /// `pub(crate)` rather than private: a caller that needs a keyed MAC
    /// rather than authenticated encryption (recovery code hashing, B350)
    /// derives its own key this way instead of (ab)using [`Self::seal`] for a
    /// one-way hash.
    pub(crate) fn derive_key(&self, purpose: &str) -> [u8; 32] {
        let hk = Hkdf::<Sha256>::new(None, &self.master_key);
        let mut key = [0u8; 32];
        #[allow(clippy::expect_used)] // 32 bytes is always a valid HKDF-SHA256 output length.
        hk.expand(purpose.as_bytes(), &mut key)
            .expect("32 bytes is a valid HKDF-SHA256 output length");
        key
    }

    /// A name for this master key, stored beside a sealed value so a later
    /// reader can say "sealed under another `ENCRYPTION_KEY`".
    ///
    /// 64 bits of a value derived under a purpose of its own: it says nothing
    /// about the master key or about any key derived for another purpose.
    pub fn key_id(&self) -> String {
        hex::encode(&self.derive_key("secret_box.key_id")[..8])
    }

    /// Encrypt `plaintext` under the key derived for `purpose`, binding
    /// `aad` (associated data, e.g. the owning user id) into the ciphertext.
    ///
    /// Returns the random nonce followed by the ciphertext (AES-GCM's tag is
    /// already part of it); store the whole thing and hand it back to
    /// [`Self::open`] unchanged.
    pub fn seal(&self, purpose: &str, aad: &[u8], plaintext: &[u8]) -> Vec<u8> {
        let key = self.derive_key(purpose);
        #[allow(clippy::expect_used)] // `derive_key` always returns exactly 32 bytes.
        let cipher = Aes256Gcm::new_from_slice(&key).expect("32-byte key");

        let mut nonce_bytes = [0u8; NONCE_LEN];
        rand::thread_rng().fill_bytes(&mut nonce_bytes);
        let nonce = Nonce::from_slice(&nonce_bytes);

        let payload = aes_gcm::aead::Payload {
            msg: plaintext,
            aad,
        };
        #[allow(clippy::expect_used)] // Encryption under a freshly generated nonce cannot fail.
        let ciphertext = cipher
            .encrypt(nonce, payload)
            .expect("encryption under a freshly generated nonce cannot fail");

        let mut out = Vec::with_capacity(NONCE_LEN + ciphertext.len());
        out.extend_from_slice(&nonce_bytes);
        out.extend_from_slice(&ciphertext);
        out
    }

    /// Decrypt a value [`Self::seal`] produced for the same `purpose` and
    /// `aad`. Fails when the key, purpose, associated data or ciphertext
    /// bytes do not all match what was sealed, or when `sealed` is too short
    /// to contain a nonce.
    pub fn open(&self, purpose: &str, aad: &[u8], sealed: &[u8]) -> Result<Vec<u8>, OpenError> {
        if sealed.len() < NONCE_LEN {
            return Err(OpenError);
        }
        let (nonce_bytes, ciphertext) = sealed.split_at(NONCE_LEN);
        let key = self.derive_key(purpose);
        #[allow(clippy::expect_used)] // `derive_key` always returns exactly 32 bytes.
        let cipher = Aes256Gcm::new_from_slice(&key).expect("32-byte key");
        let nonce = Nonce::from_slice(nonce_bytes);
        let payload = aes_gcm::aead::Payload {
            msg: ciphertext,
            aad,
        };
        cipher.decrypt(nonce, payload).map_err(|_| OpenError)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn key(byte: u8) -> [u8; 32] {
        [byte; 32]
    }

    #[test]
    fn round_trips_under_the_same_purpose_and_aad() {
        let sb = SecretBox::new(key(1));
        let sealed = sb.seal("totp.secret", b"user-123", b"hello secret");
        let opened = sb.open("totp.secret", b"user-123", &sealed).unwrap();
        assert_eq!(opened, b"hello secret");
    }

    #[test]
    fn two_seals_of_the_same_plaintext_differ() {
        // Different random nonces each time, so the ciphertext itself does
        // not leak "the same secret was sealed again".
        let sb = SecretBox::new(key(1));
        let a = sb.seal("totp.secret", b"user-123", b"hello secret");
        let b = sb.seal("totp.secret", b"user-123", b"hello secret");
        assert_ne!(a, b);
    }

    #[test]
    fn wrong_associated_data_fails_to_open() {
        let sb = SecretBox::new(key(1));
        let sealed = sb.seal("totp.secret", b"user-123", b"hello secret");
        assert!(sb.open("totp.secret", b"user-456", &sealed).is_err());
    }

    #[test]
    fn wrong_purpose_fails_to_open() {
        let sb = SecretBox::new(key(1));
        let sealed = sb.seal("totp.secret", b"user-123", b"hello secret");
        assert!(sb.open("totp.recovery", b"user-123", &sealed).is_err());
    }

    #[test]
    fn wrong_key_fails_to_open() {
        let sb1 = SecretBox::new(key(1));
        let sb2 = SecretBox::new(key(2));
        let sealed = sb1.seal("totp.secret", b"user-123", b"hello secret");
        assert!(sb2.open("totp.secret", b"user-123", &sealed).is_err());
    }

    #[test]
    fn the_key_id_names_the_key_and_is_not_part_of_it() {
        let id = SecretBox::new(key(1)).key_id();
        assert_eq!(id, SecretBox::new(key(1)).key_id());
        assert_ne!(id, SecretBox::new(key(2)).key_id());
        assert_eq!(id.len(), 16);
        assert!(!hex::encode(key(1)).contains(&id));
    }

    #[test]
    fn truncated_input_fails_to_open_rather_than_panic() {
        let sb = SecretBox::new(key(1));
        assert!(sb.open("totp.secret", b"user-123", &[1, 2, 3]).is_err());
        assert!(sb.open("totp.secret", b"user-123", &[]).is_err());
    }
}
