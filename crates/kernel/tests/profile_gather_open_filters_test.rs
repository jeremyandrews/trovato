#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The filters of `profile_gather_shapes_test` over fields a site opened: who is shown a
//! field is listed the profiles by it as an administrator of accounts is, and to who is
//! not, it says nothing, though they are shown another field of the same profile (BG11
//! part 14).
//!
//! Requires Postgres and Redis.

mod common;
#[path = "common/profile_shapes.rs"]
mod shapes;

use shapes::{filtered, say_to_whom_it_is_shown};

#[test]
fn a_filter_reads_a_field_for_who_is_shown_it() {
    say_to_whom_it_is_shown(filtered);
}
