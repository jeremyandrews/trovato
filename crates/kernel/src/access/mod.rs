//! Item access (B401): the one rule that decides whether a viewer may see,
//! update or delete an item, groups included.
//!
//! - [`decide`]: the rule itself, [`decide_item_access`], a pure function
//!   over plain facts ([`AccessFacts`]). `ItemService::check_access` gathers
//!   the facts and calls it; nothing else decides item access.
//! - [`sql`]: the site rule's steps as SQL over the `item` row, for the
//!   listings that pre select visible items, built from the same table of
//!   role grants ([`decide::ROLE_GRANTS`]) step 6 reads.
//!
//! See the access section of `docs/design/Design-Content-Model.md`.

pub mod decide;
pub mod sql;

pub use decide::{
    AccessDecision, AccessFacts, AccessStep, GroupAccessFacts, GroupDecision, GroupRoleFacts,
    GroupStanding, GroupTypeFacts, ItemFacts, Membership, PluginVerdict, StageFacts,
    StageVisibilityFact, Standing, ViewerFacts, decide_item_access,
};

#[cfg(test)]
// Test code: a failed expectation is the test failing.
#[allow(clippy::expect_used)]
mod lean_schema_test;
