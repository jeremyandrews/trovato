#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Whatever shape a gather has, who may read a person's profile but not its
//! fields learns nothing of a field from it (BG11 part 14).
//!
//! Reviews kept finding one more shape that told: a sort, a join, an operator
//! that reads a field under a column's name. So this asserts the property and not
//! the holes. The same gathers are run three times, with another value in a
//! person's hidden fields and in a translation of them each time, and give a
//! holder of `access user profiles` the same rows, in the same order, with the
//! same total and the same filter options.
//!
//! The shapes are made from lists: every kind a gather can list, by every way to
//! read a field, in every place a definition can name one, beside every way to
//! reach another row. A new operator, place or relationship mode goes into its
//! list. That the shapes do read the fields is shown by runs of some of them as
//! somebody who administers accounts, for whom the answers differ.
//!
//! The gathers of items that join another item are in `profile_gather_joins_test`, and the lists in
//! `common/profile_shapes.rs`.

mod common;
#[path = "common/profile_shapes.rs"]
mod shapes;

use shapes::{INCLUDED, Shape, filtered, included, ranked, recorded, related, say_nothing, sorted};

#[test]
fn no_filter_of_a_gather_says_what_a_hidden_field_holds() {
    let made = |tag, shapes: &mut Vec<Shape>| {
        filtered(tag, shapes);
        shapes.retain(|s| ["fixed", "grouped"].contains(&s.place));
    };
    say_nothing(made, &["fixed", "grouped"]);
}

#[test]
fn no_filter_a_visitor_sets_says_what_a_hidden_field_holds() {
    let made = |tag, shapes: &mut Vec<Shape>| {
        filtered(tag, shapes);
        shapes.retain(|s| !["fixed", "grouped"].contains(&s.place));
    };
    say_nothing(made, &["exposed", "url argument"]);
}

#[test]
fn no_order_or_option_of_a_gather_says_what_a_hidden_field_holds() {
    say_nothing(|_, shapes| sorted(shapes), &["sort"]);
}

#[test]
fn no_gather_within_a_gather_says_what_a_hidden_field_holds() {
    say_nothing(included, &INCLUDED);
}

#[test]
fn no_ranked_filter_says_what_a_hidden_field_holds() {
    say_nothing(ranked, &[]);
}

#[test]
fn no_gather_of_records_says_what_a_hidden_field_holds() {
    say_nothing(recorded, &[]);
}

#[test]
fn no_existence_a_gather_asks_for_says_what_a_hidden_field_holds() {
    let made = |tag, shapes: &mut Vec<Shape>| {
        related(tag, shapes);
        shapes.retain(|s| s.group.contains("exist") || s.group.contains("nested"));
    };
    say_nothing(made, &[]);
}
