//! B575n scratch (never merged): a test that passes only when another test
//! ran first, as it does in libtest's default (name) order.

use std::sync::atomic::{AtomicBool, Ordering};

static SEEDED: AtomicBool = AtomicBool::new(false);

/// Seeds the state the next test reads.
#[test]
fn a_seed_is_written() {
    SEEDED.store(true, Ordering::SeqCst);
}

/// Reads the state the test before it seeded.
#[test]
fn b_the_seed_is_read() {
    assert!(SEEDED.load(Ordering::SeqCst), "the seed is there");
}
