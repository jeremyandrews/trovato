//! Item access (B401): the one rule that decides whether a viewer may see,
//! update or delete an item, groups included.
//!
//! - [`decide`]: the rule itself, [`decide_item_access`], a pure function
//!   over plain facts ([`AccessFacts`]). `ItemService::check_access` gathers
//!   the facts and calls it; nothing else decides item access.
//! - [`sql`]: the site rule's steps as SQL over the `item` row, for the
//!   listings that pre select visible items, built from the same table of
//!   role grants ([`decide::ROLE_GRANTS`]) step 6 reads.
//! - [`media`]: the media rule (BG15 part 4), which decides a media item in
//!   place of the Kind step's deny, and "the media the viewer may use".
//! - [`comment`]: the comment rule (BG11 part 8), which decides a comment item
//!   the same way.
//! - [`tag`]: the tag rule (BG11 part 12), which decides a tag item the same
//!   way.
//! - [`tile`]: the tile rule (BG15 part 13), which decides a tile item outside
//!   rendering the same way.
//! - [`menu_link`]: the menu link rule (BG15 part 18), for a menu link item.
//! - [`profile`]: the profile rule (BG11 part 14), for an account's profile.
//! - [`translation`]: the translation rule (BG167), for a translation item, by
//!   what the viewer may do with the item it is a translation of.
//!
//! See the access section of `docs/design/Design-Content-Model.md`.

pub mod comment;
pub mod decide;
pub(crate) mod files;
pub mod media;
pub mod menu_link;
pub mod profile;
pub mod sql;
pub mod tag;
pub mod tile;
pub mod translation;

pub use decide::{
    AccessDecision, AccessFacts, AccessStep, GroupAccessFacts, GroupDecision, GroupRoleFacts,
    GroupStanding, GroupTypeFacts, ItemFacts, Membership, OriginalFacts, PluginVerdict, StageFacts,
    StageVisibilityFact, Standing, ViewerFacts, decide_item_access,
};

#[cfg(test)]
// Test code: a failed expectation is the test failing.
#[allow(clippy::expect_used)]
mod lean_schema_test;

/// Recent plugin and tap pairs that returned unreadable access decisions.
static UNREADABLE: std::sync::Mutex<std::collections::VecDeque<(String, &'static str)>> =
    std::sync::Mutex::new(std::collections::VecDeque::new());

/// List the unreadable access answers for the administrator's status report.
pub(crate) fn unreadable_access_answers() -> Vec<(String, &'static str)> {
    UNREADABLE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .cloned()
        .collect()
}

/// Report each plugin and tap once while it is in the bounded history.
pub(crate) fn warn_unreadable(plugin: &str, tap: &'static str) {
    let mut seen = UNREADABLE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if seen
        .iter()
        .any(|(name, kind)| name == plugin && *kind == tap)
    {
        return;
    }
    if seen.len() == 1024 {
        seen.pop_front();
    }
    seen.push_back((plugin.to_owned(), tap));
    drop(seen);
    tracing::warn!(plugin, tap, "Unreadable access decision denied");
}
