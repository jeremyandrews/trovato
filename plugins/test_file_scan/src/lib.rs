//! Fixture: a `file.scan` provider whose answer a plugin variable chooses, so
//! the slot's fold, its error policy and its input rule can be tested without
//! a scanner.
//!
//! The variable `verdict` is `clean` (the default), `infected`, `error`,
//! `eicar` (infected when the bytes hold the EICAR test string, clean
//! otherwise), `trap` (the plugin traps) or `junk` (an unreadable answer). The
//! variable `last` is written on every call with what the provider was handed:
//! `{"had_bytes": bool, "size": n, "sha256": "...", "calls": n}`, so a test can
//! prove a hash provider never received bytes.
//!
//! `test_file_scan_hash` includes the same code (`scan.rs`); only its manifest differs.

include!("scan.rs");
