//! The process wide rustls crypto provider.
//!
//! Every TLS client the kernel builds (Postgres, Redis, SMTP, S3, outbound
//! HTTP, OTLP) takes its provider from rustls' process default, so installing
//! one here, before any pool, transport or client exists, decides what they all
//! offer. It is `aws-lc-rs` because `ring` has no ML-KEM.
//!
//! Key exchange order: the X25519MLKEM768 hybrid first, then P-384, then X25519
//! and P-256 last. No group is removed, so a managed endpoint that offers only
//! classical groups still connects. `sqlx` ignores the process default and builds its
//! own `aws-lc-rs` provider with rustls' default order, so Postgres offers the
//! hybrid first (the `prefer-post-quantum` feature) but P-256 before P-384.

use rustls::crypto::CryptoProvider;
use rustls::crypto::aws_lc_rs::{default_provider, kx_group};

/// The `aws-lc-rs` provider with Trovato's key exchange group order.
pub fn provider() -> CryptoProvider {
    let mut provider = default_provider();
    provider.kx_groups = vec![
        kx_group::X25519MLKEM768,
        kx_group::SECP384R1,
        kx_group::X25519,
        kx_group::SECP256R1,
    ];
    provider
}

/// Installs [`provider`] as the process default. Call it first in `main` and in
/// a test fixture; a second call, or a call after another library installed a
/// provider, leaves the installed one in place.
pub fn install_crypto_provider() {
    // Err means a provider is already installed, which is what a second call wants.
    let _ = provider().install_default();
}

/// The unit test binary's [`install_crypto_provider`], before `main`.
///
/// `main` installs the provider for the server and `TestApp` for the
/// integration tests, but nothing did for the unit tests: a test that built an
/// HTTP client passed only when another test in the same process had installed
/// one first, and panicked "No provider set" alone or in another order (the
/// flake gate's shuffled runs).
// SAFETY: runs before `main`, where only what needs no runtime set up by
// `main` is sound. Building the provider allocates a few vectors and
// `install_default` stores it in a process wide `OnceLock`; neither uses
// threads, thread locals, I/O or anything else `main` initialises.
#[cfg(test)]
#[ctor::ctor(unsafe)]
fn install_for_unit_tests() {
    install_crypto_provider();
}
