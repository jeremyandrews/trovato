//! B575n scratch (never merged): each test seeds what it reads.

use std::sync::atomic::{AtomicBool, Ordering};

/// Seeds its own state and reads it.
#[test]
fn a_seed_is_written() {
    let seeded = AtomicBool::new(false);
    seeded.store(true, Ordering::SeqCst);
    assert!(seeded.load(Ordering::SeqCst));
}

/// Seeds the state it reads itself, whatever ran before it.
#[test]
fn b_the_seed_is_read() {
    let seeded = AtomicBool::new(false);
    seeded.store(true, Ordering::SeqCst);
    assert!(seeded.load(Ordering::SeqCst), "the seed is there");
}
