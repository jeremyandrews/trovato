#![allow(clippy::unwrap_used, clippy::expect_used)]
//! What `profile_gather_shapes_test` asserts, for the gathers of items that reach
//! another item by a relationship that joins it.
//!
//! Requires Postgres and Redis.

mod common;
#[path = "common/profile_shapes.rs"]
mod shapes;

use shapes::{Shape, related, say_nothing};

#[test]
fn no_inner_join_of_a_gather_says_what_a_hidden_field_holds() {
    let made = |tag, shapes: &mut Vec<Shape>| {
        related(tag, shapes);
        shapes.retain(|s| s.group.starts_with("inner"));
    };
    say_nothing(made, &[]);
}

#[test]
fn no_left_join_of_a_gather_says_what_a_hidden_field_holds() {
    let made = |tag, shapes: &mut Vec<Shape>| {
        related(tag, shapes);
        shapes.retain(|s| s.group.starts_with("left"));
    };
    say_nothing(made, &[]);
}

#[test]
fn no_right_join_of_a_gather_says_what_a_hidden_field_holds() {
    let made = |tag, shapes: &mut Vec<Shape>| {
        related(tag, shapes);
        shapes.retain(|s| s.group.starts_with("right"));
    };
    say_nothing(made, &[]);
}
