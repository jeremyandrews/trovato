//! The translated titles of the pages a site's menu links lead to, and who sees them
//! (BG15 part 21).
//!
//! A menu is drawn on every page for every viewer, so nothing here asks the database for
//! one of them: what decides the access of a page is read with its title, once for each
//! filling of the menu cache, and [`decide_item_access`] is asked with it in memory.

use std::collections::HashMap;
use std::sync::Arc;

use anyhow::{Context, Result};
use sqlx::AssertSqlSafe;
use uuid::Uuid;

use super::ItemService;
use crate::access::{
    AccessFacts, GroupAccessFacts, ItemFacts, StageFacts, ViewerFacts, decide, decide_item_access,
};
use crate::group::GroupTypeSet;
use crate::models::stage::LIVE_STAGE_ID;
use crate::tap::UserContext;

/// A page a link leads to that is translated into the menu's language.
#[derive(Debug, Clone)]
pub struct TranslatedPage {
    /// Its title as written.
    pub original: String,
    /// Its title in the language.
    pub translated: String,
    /// What decides who may see it.
    pub facts: Arc<PageOfLink>,
}

/// What decides who may see a page that a menu link leads to.
#[derive(Debug, Clone)]
pub struct PageOfLink {
    item: ItemFacts,
    live: bool,
    /// The type of each group it is in.
    groups: Vec<String>,
}

#[derive(sqlx::FromRow)]
struct Row {
    id: Uuid,
    translated: String,
    title: String,
    kind: i16,
    item_type: String,
    status: i16,
    stage_id: Uuid,
    author_id: Uuid,
    groups: Vec<String>,
}

impl ItemService {
    /// The pages among `item_ids` that are translated into `language`, by their id, each
    /// with what [`Self::sees_pages_of_links`] asks. One statement.
    ///
    /// Holds only the items of the request's site: an id may come from a path somebody
    /// typed.
    ///
    /// # Errors
    ///
    /// The database failed.
    pub(crate) async fn pages_of_links(
        &self,
        item_ids: &[Uuid],
        language: &str,
    ) -> Result<HashMap<Uuid, TranslatedPage>> {
        if item_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let rows: Vec<Row> = sqlx::query_as(AssertSqlSafe(format!(
            "SELECT i.id, t.title AS translated, i.title, i.kind, i.type AS item_type, i.status, \
                    i.stage_id, i.author_id, \
                    ARRAY(SELECT g.type::text FROM group_relationship gc \
                          JOIN item g ON g.id = gc.group_id \
                          WHERE gc.target_type = 'item' AND gc.target_id = i.id \
                            AND gc.kind = 'content') AS groups \
             FROM item t \
             JOIN item i ON i.id = t.host_id \
             WHERE t.host_id = ANY($1) AND t.language = $2 AND t.kind = 8 AND t.status = 1{}",
            crate::tenant_scope::sql_filter("i.tenant_id")
        )))
        .bind(item_ids)
        .bind(language)
        .fetch_all(self.pool())
        .await
        .context("failed to load the translated pages of the menu links")?;
        Ok(rows
            .into_iter()
            .map(|row| {
                let facts = PageOfLink {
                    item: ItemFacts::stored(
                        row.id,
                        row.item_type,
                        row.author_id,
                        row.status == 1,
                        row.kind,
                    ),
                    live: row.stage_id == LIVE_STAGE_ID,
                    groups: row.groups,
                };
                let page = TranslatedPage {
                    original: row.title,
                    translated: row.translated,
                    facts: Arc::new(facts),
                };
                (row.id, page)
            })
            .collect())
    }

    /// Whether `user` may see each page a menu link leads to, asked without a statement:
    /// the item access rule, with the facts [`Self::pages_of_links`] read. `groups` are the
    /// group types the site has, `None` when they could not be read.
    ///
    /// A `true` is the answer [`Self::check_access`] has for `view`. A `false` may be for
    /// want of a fact that only a statement would tell:
    ///
    /// - which groups a signed in person is a member of. A page in a group is seen only
    ///   when the rule lets them see it whether they are a member or not
    ///   ([`GroupTypeSet::whoever_is_a_member`]);
    /// - what a plugin that decides access says of a page that nothing before it decides;
    /// - the stage of a page that is not on Live, and what the rule of another kind than
    ///   content asks.
    pub(crate) fn sees_pages_of_links<'a>(
        &self,
        user: &UserContext,
        groups: Option<&'a GroupTypeSet>,
    ) -> impl Fn(&PageOfLink) -> bool + use<'a> {
        let plugins_vote = self.plugins_vote_on_access();
        let viewer = ViewerFacts::of(user);
        move |page| {
            let mut facts = AccessFacts {
                operation: "view".to_string(),
                viewer: viewer.clone(),
                item: page.item.clone(),
                stage: StageFacts::live(),
                groups: GroupAccessFacts::none(),
                plugins: Vec::new(),
            };
            if decide::step_bypass(&facts).is_some() {
                return true;
            }
            if !page.live || page.item.kind != super::kind::CONTENT_CODE {
                return false;
            }
            let standings = groups.and_then(|types| {
                types.whoever_is_a_member(
                    &page.item.item_type,
                    "view",
                    &page.groups,
                    viewer.authenticated,
                )
            });
            standings.is_some_and(|standings| {
                standings.into_iter().all(|standing| {
                    facts.groups = standing;
                    let asks_a_plugin = plugins_vote
                        && decide::step_groups(&facts).is_none()
                        && decide::step_published(&facts).is_none();
                    !asks_a_plugin && decide_item_access(&facts).allowed
                })
            })
        }
    }
}
