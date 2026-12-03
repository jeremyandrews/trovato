//! The shared integration test fixture, from `trovato-kernel-test-common`
//! (crates/kernel-test-common).
//!
//! It lives in a library so it is compiled once, not again into every test
//! binary that says `mod common;`: compiled here, it was about four fifths
//! of each binary's build (B396). Test files keep `mod common;` and
//! `common::...` paths; this re-exports the whole crate.
//!
//! `fake_s3.rs` and `fake_redis.rs` beside this file are not part of it: the
//! two targets that use them include them with `#[path]`.

// A target that declares `mod common;` and uses none of it is not an error,
// as it was not when the module held the code.
#![allow(unused_imports)]

pub use trovato_kernel_test_common::*;
