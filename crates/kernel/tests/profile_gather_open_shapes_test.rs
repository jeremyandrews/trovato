#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The orders and the gathers within a gather of `profile_gather_shapes_test` over fields a
//! site opened, as `profile_gather_open_filters_test` has the filters: who is shown a field
//! is listed the profiles by it, and to who is not, it says nothing (BG11 part 14).
//!
//! Requires Postgres and Redis.

mod common;
#[path = "common/profile_shapes.rs"]
mod shapes;

use shapes::{included, say_to_whom_it_is_shown, sorted};

#[test]
fn an_order_reads_a_field_for_who_is_shown_it() {
    say_to_whom_it_is_shown(|_, shapes| sorted(shapes));
}

#[test]
fn a_gather_within_a_gather_reads_a_field_for_who_is_shown_it() {
    say_to_whom_it_is_shown(included);
}
