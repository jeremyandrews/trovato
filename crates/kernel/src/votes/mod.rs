//! Votes (B294a): one vote per kind per target, exact aggregates, reactions.
//!
//! A *kind* is configuration ([`kinds`]): stars, up or down, or one reaction
//! from a set. A *target* is an item or a comment. [`store`] casts, changes
//! and retracts votes and keeps `vote_aggregate` and `vote_reaction_count`
//! exact in the same transaction; [`service`] adds the rules (who may vote on
//! what) that the REST routes apply.

pub mod kinds;
pub mod service;
pub mod store;

pub use kinds::{KindType, ListVisibility, Reaction, VoteKind};
