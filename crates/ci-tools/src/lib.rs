//! Repository checks that CI and the local gate run, written in Rust so a
//! clean build is evidence they work.
//!
//! Each check is a binary of this crate, run from the repository root as
//! `cargo run --locked --quiet -p trovato-ci-tools --bin <name> -- [ARGS]`:
//!
//! * `ci-check-image-registries`: no container image from Docker Hub where a
//!   mirror exists ([`image_registries`]).
//! * `ci-check-no-new-python`: no tracked Python file outside the allowlist
//!   ([`no_new_python`]).
//!
//! Nothing here ships: the crate is not a default member, and no release
//! build or image builds it.

pub mod image_registries;
pub mod no_new_python;
pub mod paths;
pub mod pystr;
