//! Which items the options of an exposed filter may come from (B436).
//!
//! A gather page's filter controls list values its items hold: the distinct
//! values of a field, and the tags in use. A value can exist only in an item
//! the viewer may not open (in a private group, unpublished, on a stage they
//! do not read), and listing it would reveal what the results hide. So the
//! options are drawn from the items the results may show this viewer:
//! [`FacetAccess`] is that rule as SQL, built once per page by
//! [`GatherService::facet_access`] from the builders the results use, and
//! every option query adds it.

use std::time::{Duration, Instant};

use uuid::Uuid;

use super::access::ListedKinds;
use super::gather_service::GatherService;
use super::handlers::is_safe_identifier;
use super::item_links::{ItemLinkFields, MayHold};
use super::types::{FilterOperator, QueryDefinition};
use crate::access::ViewerFacts;
use crate::access::decide::{ACCESS_CONTENT, has_permission};
use crate::access::sql::{id_list, roles_may_grant};
use crate::content::kind::kinds_predicate;
use crate::models::stage::LIVE_STAGE_ID;
use crate::search::SearchVisibility;
use crate::tap::UserContext;

/// The items one viewer's filter options may come from, on the stages of one
/// request.
#[derive(Debug, Clone)]
pub struct FacetAccess {
    /// ` AND ...` over the `item` row: the kind, the stages and the access
    /// rule. No parameters: every value is inlined, escaped by the query
    /// builder.
    rows: String,
    /// Whether an option list read under this rule may be cached.
    shareable: bool,
    /// The links to items that no option says anything of
    /// (`GatherQueryBuilder::with_item_link_fields`), and the rows that may hold one.
    links: (ItemLinkFields, MayHold),
    /// What else holds where profiles or translations are listed to a viewer who is not
    /// shown every field of them.
    profiles: Option<ProfileFacets>,
    /// The rest of the rule where it is too costly to ask of every row: of comments.
    each: Option<EachRule>,
}

/// How long all the lists of one page whose rule is an [`EachRule`] may take together.
/// Past it a filter offers what was found and the page is shown.
pub(super) const EACH_RULE_TIME: Duration = Duration::from_secs(2);

/// A rule asked once for each value, of one row that holds it: a comment is shown to who
/// may view the item it is on, with every comment above it there, and reading both for
/// each of a million comments takes seconds. The values are read first, by
/// [`FacetAccess::candidate_rows`] and [`FacetAccess::own_rows`], and may be of rows the
/// viewer is not shown: none goes further than the question.
#[derive(Debug, Clone)]
struct EachRule {
    /// ` AND ...` over the `item` row, as [`FacetAccess::rows`].
    rule: String,
    /// Whether the viewer is shown unpublished rows of everybody. The values only such
    /// rows hold are not asked for otherwise, or whoever writes many comments that wait
    /// for review would use up the time of every visitor.
    unpublished: bool,
    /// The author whose own unpublished rows are shown to them, as an SQL list.
    own: Option<String>,
    /// When the page stops asking.
    until: Instant,
}

/// The rows of profiles, and of translations, an option may come from: by which fields
/// the list reads, as the results of a gather do
/// (`GatherQueryBuilder::add_profile_field_rule`).
#[derive(Debug, Clone)]
struct ProfileFacets {
    /// The fields of somebody else's profile the viewer is shown.
    shown: std::collections::HashSet<String>,
    /// Those a limit or a plugin keeps from the viewer in any profile; `None` is all.
    refused: Option<std::collections::HashSet<String>>,
    /// ` AND ...` for a list that reads none of these, and only what they are shown.
    open: String,
    /// ` AND ...` for any other that reads none of these.
    closed: String,
    /// ` AND ...` for one that reads one of them: nobody's gives a value.
    none: String,
}

impl FacetAccess {
    /// The conditions an option query that reads `fields`, by their paths below
    /// `fields.`, adds, each led by ` AND `; and whether its list may be kept.
    ///
    /// One drawn from somebody else's profile is not: it would offer a value the person
    /// changed, or one of an account that was blocked, until it ran out.
    pub(super) fn rows_by<'a>(&self, fields: impl IntoIterator<Item = &'a str>) -> (String, bool) {
        let Some(profiles) = &self.profiles else {
            return (self.rows.clone(), self.shareable());
        };
        let fields: Vec<&str> = fields
            .into_iter()
            .map(super::access::governing_field)
            .collect();
        let refused = match &profiles.refused {
            Some(refused) => fields.iter().any(|name| refused.contains(*name)),
            None => true,
        };
        let open = !refused && fields.iter().all(|name| profiles.shown.contains(*name));
        let rule = if refused {
            &profiles.none
        } else if open {
            &profiles.open
        } else {
            &profiles.closed
        };
        (format!("{}{rule}", self.rows), self.shareable() && !open)
    }

    /// The conditions an option query that reads `fields` adds: [`Self::rows_by`], and no
    /// row that holds a link to an item in one of them, as the rows of a gather are not
    /// chosen by one. Every row they admit is one the viewer is shown.
    pub(super) fn option_rows<'a>(&self, fields: impl IntoIterator<Item = &'a str>) -> String {
        let mut rows = self.rows_of(fields);
        if let Some(each) = &self.each {
            rows.push_str(&each.rule);
        }
        rows
    }

    /// The rows whose values are asked for one by one ([`Self::asks_each`]): among them
    /// may be values the viewer is not shown. The same for everybody who asks for them.
    pub(super) fn candidate_rows<'a>(&self, fields: impl IntoIterator<Item = &'a str>) -> String {
        let mut rows = self.rows_of(fields);
        if self.each.as_ref().is_some_and(|each| !each.unpublished) {
            rows.push_str(" AND item.status = 1");
        }
        rows
    }

    /// The rows of the viewer's own that [`Self::candidate_rows`] leaves out.
    pub(super) fn own_rows<'a>(&self, fields: impl IntoIterator<Item = &'a str>) -> Option<String> {
        let own = self.each.as_ref()?.own.as_ref()?;
        let rows = self.rows_of(fields);
        Some(format!(
            "{rows} AND item.status <> 1 AND item.author_id IN {own}"
        ))
    }

    /// [`Self::option_rows`] without the rule that is asked for each value.
    fn rows_of<'a>(&self, fields: impl IntoIterator<Item = &'a str>) -> String {
        let fields: Vec<&str> = fields.into_iter().collect();
        let (mut rows, _) = self.rows_by(fields.iter().copied());
        let (links, may) = &self.links;
        for name in fields.into_iter().map(super::access::governing_field) {
            if let Some(linking) = links.hold("item", name, *may) {
                let linking = crate::group::rules::render(linking);
                rows.push_str(&format!(" AND NOT ({linking})"));
            }
        }
        rows
    }

    /// Whether the values are read first, and each is then asked for under the whole rule.
    pub(super) fn asks_each(&self) -> bool {
        self.each.is_some()
    }

    /// The time left for the statements of such a list; `None` for any other.
    pub(super) fn time_left(&self) -> Option<Duration> {
        let each = self.each.as_ref()?;
        Some(each.until.saturating_duration_since(Instant::now()))
    }

    /// This rule with `left` of the time of its lists.
    #[cfg(feature = "test-hooks")]
    #[must_use]
    pub fn with_time_left(mut self, left: Duration) -> Self {
        if let Some(each) = &mut self.each {
            each.until = Instant::now() + left;
        }
        self
    }

    /// This rule without the items of `types`: those on which a field an
    /// option list reads is hidden from the viewer, in a gather of every type.
    pub(crate) fn without_types(&self, types: &[&str]) -> Self {
        let mut access = self.clone();
        if types.iter().any(|t| !is_safe_identifier(t)) {
            // Written into the SQL as a literal: no such type, no rows.
            access.rows.push_str(" AND FALSE");
        } else if !types.is_empty() {
            access
                .rows
                .push_str(&format!(" AND item.type NOT IN ('{}')", types.join("', '")));
        }
        access
    }

    /// Whether an option list read under this rule may be kept and given to
    /// whoever has the same rule. The rule's text is the whole of what a
    /// viewer's grants decide (their id is in it only where an own item grant
    /// reads it), except for two things that change under an unchanged text,
    /// so neither is cached: a signed in viewer's group memberships, and the
    /// rows a plugin decided for this viewer. Nor is one of comments, which would go on
    /// offering what a comment just hidden holds.
    pub fn shareable(&self) -> bool {
        self.shareable && self.each.is_none()
    }
}

/// The values an exposed filter offers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OptionValues {
    /// The values, in order, at most the cap.
    pub values: Vec<String>,
    /// Whether more values exist than are listed.
    pub more: bool,
}

/// The `status` a definition fixes for every visitor (a filter that is not
/// exposed), as most listings of published content do.
fn fixed_status(definition: &QueryDefinition) -> Option<i64> {
    definition
        .filters
        .iter()
        .find(|f| {
            !f.exposed
                && f.field == "status"
                && f.table_alias.as_deref().is_none_or(|alias| alias == "item")
                && matches!(f.operator, FilterOperator::Equals)
        })
        .and_then(|f| f.value.as_i64())
}

impl GatherService {
    /// The rule for the options of `definition`'s exposed filters, for
    /// `viewer` reading `stage_ids`: the kinds, the stages, the site rule and
    /// the group predicate the results are read by.
    ///
    /// The rows a `tap_item_access` plugin may decide are put to the plugins
    /// once, here, in one bounded batch
    /// ([`crate::search::PLUGIN_REGION_LIMIT`]); past the bound all of them
    /// are left out, so options go missing and none is revealed. A media
    /// listing is read by the SQL media rule, which leaves out a media item
    /// only a group or another stage opens.
    ///
    /// A `status` the definition fixes narrows the options too, so a listing
    /// of published items never offers an editor the value of a draft.
    ///
    /// # Errors
    ///
    /// When the stages cannot be read for a gather that is not stage aware, or the type
    /// of a comment or a profile for one that lists them.
    pub async fn facet_access(
        &self,
        definition: &QueryDefinition,
        viewer: &UserContext,
        stage_ids: &[Uuid],
    ) -> anyhow::Result<FacetAccess> {
        let facts = ViewerFacts::of(viewer);
        let item_type = definition.item_type.as_deref();
        // Written into the SQL as a literal below: no such type, no rows.
        if item_type.is_some_and(|t| !is_safe_identifier(t)) {
            return Ok(FacetAccess {
                rows: " AND FALSE".to_string(),
                shareable: false,
                links: Default::default(),
                profiles: None,
                each: None,
            });
        }
        let mut visibility = match self.item_service() {
            Some(items) => {
                // A gather that is not stage aware lists every stage, and the
                // rule still refuses what the viewer may not see on each.
                let stages: Vec<Uuid> = if definition.stage_aware {
                    stage_ids.to_vec()
                } else {
                    let view = items.stage_view().await?;
                    view.stages().iter().map(|s| s.id).collect()
                };
                let queried = item_type.map(|t| vec![t.to_string()]);
                items
                    .item_visibility(viewer, &stages, &id_list(&[viewer.id]), queried.as_deref())
                    .await
            }
            // A narrow test harness with no item service: published on Live.
            None => SearchVisibility::public([LIVE_STAGE_ID]),
        };

        let status = fixed_status(definition);
        // The results show an anonymous visitor no unpublished row unless a
        // role or a group grants one (`GatherQueryBuilder::add_access_predicate`),
        // whatever a plugin would answer; the options follow them.
        let published_only = status == Some(1)
            || (!viewer.authenticated
                && !roles_may_grant(&facts, "view")
                && !visibility
                    .group
                    .as_ref()
                    .is_some_and(crate::group::GroupPredicate::may_allow_unpublished));
        // A published item on Live is open to a holder of `access content`
        // before any plugin is asked, so there is nothing to ask about.
        if published_only
            && has_permission(&facts, ACCESS_CONTENT)
            && visibility.stage_ids.iter().all(|id| *id == LIVE_STAGE_ID)
        {
            visibility.plugins = None;
        }

        let without_plugins = visibility.item_rule_sql();
        let lists = ListedKinds::of(definition);
        // Comments are decided by their own rule alone, which reads the item each is on.
        let of_comments = lists.comments && !visibility.admin_bypass;
        let each = if of_comments {
            let rule = self.comment_facets(viewer).await?;
            let moderates = has_permission(&facts, crate::access::comment::ADMINISTER_COMMENTS);
            Some(EachRule {
                rule,
                unpublished: moderates,
                own: (!moderates && facts.signed_in_person()).then(|| id_list(&[viewer.id])),
                until: Instant::now() + EACH_RULE_TIME,
            })
        } else {
            None
        };
        let mut rule = if of_comments {
            "TRUE".to_string()
        } else if visibility.plugins.is_some() {
            let mut candidates = kinds_predicate(&definition.kinds);
            if let Some(item_type) = item_type {
                candidates.push_str(&format!(" AND item.type = '{item_type}'"));
            }
            if published_only {
                candidates.push_str(" AND item.status = 1");
            }
            visibility
                .item_rule_with_plugins(self.db(), &candidates)
                .await
        } else {
            without_plugins.clone()
        };

        // (For comments, whether the candidates are: no word of theirs is the viewer's.)
        let shareable = of_comments
            || (rule == without_plugins && (visibility.group.is_none() || !viewer.authenticated));

        // The rule above decides content rows; media rows are decided by the
        // media rule alone, as in the results.
        if lists.media
            && let Some(media) = visibility
                .site_rule
                .as_ref()
                .and_then(crate::access::sql::SiteRule::media_sql)
        {
            rule = format!("({rule} OR {media})");
        }
        // And menu links by theirs.
        if lists.links
            && let Some((links, _)) = visibility
                .site_rule
                .as_ref()
                .and_then(crate::access::sql::SiteRule::link_sql)
        {
            rule = format!("({rule} OR {links})");
        }
        // And profiles by theirs.
        if lists.profiles
            && let Some((profiles, _)) = visibility
                .site_rule
                .as_ref()
                .and_then(crate::access::sql::SiteRule::profile_sql)
        {
            rule = format!("({rule} OR {profiles})");
        }

        let mut rows = format!(" AND {}", kinds_predicate(&definition.kinds));
        if visibility.stage_ids.is_empty() {
            rows.push_str(" AND FALSE");
        } else {
            rows.push_str(&format!(
                " AND item.stage_id IN {}",
                id_list(&visibility.stage_ids)
            ));
        }
        if let Some(status) = status {
            rows.push_str(&format!(" AND item.status = {status}"));
        }
        rows.push_str(&format!(" AND ({rule})"));
        // An option is the value of a field: a profile gives its own only to
        // who is shown that field, and so do the translations of it.
        let profiles = if lists.profiles || lists.translations {
            use crate::content::profile_kind::{shown_fields, shown_open_fields};
            // Translations of other content alone are nobody's profile to ask about.
            let everywhere = definition.network_wide;
            let (shown, refused) = match self.item_service() {
                Some(items)
                    if lists.profiles
                        || items.lists_translated_profiles(viewer, everywhere).await =>
                {
                    (
                        items.shown_profile_fields(viewer).await,
                        items.refused_profile_fields(viewer, None).await,
                    )
                }
                _ => (None, Some(Default::default())),
            };
            let rule = |sql: Option<_>| {
                let sql = sql.map(|sql| format!(" AND ({})", crate::group::rules::render(sql)));
                sql.unwrap_or_default()
            };
            // Options are the site's own, also of a gather of every site.
            let closed = shown_fields(Some(viewer), false);
            let every = closed.is_none() && refused.as_ref().is_some_and(|r| r.is_empty());
            (!every).then(|| ProfileFacets {
                shown: shown.unwrap_or_default(),
                refused,
                open: rule(shown_open_fields(Some(viewer), false)),
                closed: rule(closed),
                none: rule(shown_fields(None, false)),
            })
        } else {
            None
        };
        // Of the site's own types, as above.
        let comments = self.comment_type_fields(definition, false).await?;
        let links = self.item_link_fields(definition, &comments, false).await?;
        Ok(FacetAccess {
            rows,
            shareable,
            links: (links, MayHold::base_of(definition)),
            profiles,
            each,
        })
    }

    /// The comments an option may come from, as ` AND ...` over the `item` row: those the
    /// comment rule ([`crate::access::comment::step_comment`]) shows `viewer`. Each is on
    /// an item they may view, whichever stage and group it is in, with every comment above
    /// it there, and is published, their own, or one they moderate.
    ///
    /// The items comments are on are judged as the options of a gather of them are, plugins
    /// asked once about those they decide. An item of a kind whose rule is not SQL, a tag's
    /// or a tile's, opens no comment here: options go missing and none is revealed.
    ///
    /// # Errors
    ///
    /// When the stages cannot be read.
    async fn comment_facets(&self, viewer: &UserContext) -> anyhow::Result<String> {
        use crate::access::comment::ADMINISTER_COMMENTS;
        use crate::content::kind::{COMMENT_CODE, standalone_predicate_on};

        let Some(items) = self.item_service() else {
            return Ok(" AND FALSE".to_string());
        };
        let view = items.stage_view().await?;
        let stages: Vec<Uuid> = view.stages().iter().map(|s| s.id).collect();
        let author = id_list(&[viewer.id]);
        let hosts = items.item_visibility(viewer, &stages, &author, None).await;
        if hosts.stage_ids.is_empty() {
            return Ok(" AND FALSE".to_string());
        }
        let facts = ViewerFacts::of(viewer);
        // Asked of the few items a plugin decides, each by its own comments.
        let mut commented = format!(
            "(SELECT 1 FROM item c WHERE c.host_id = item.id AND c.kind = {COMMENT_CODE} \
             LIMIT 1) IS NOT NULL"
        );
        // Open to them before any plugin is asked, as above.
        if has_permission(&facts, ACCESS_CONTENT) {
            commented.push_str(&format!(
                " AND NOT (item.status = 1 AND item.stage_id = '{LIVE_STAGE_ID}')"
            ));
        }
        let mut host = hosts.item_rule_with_plugins(self.db(), &commented).await;
        if let Some(media) = hosts
            .site_rule
            .as_ref()
            .and_then(crate::access::sql::SiteRule::media_sql)
        {
            host = format!("({host} OR {media})");
        }

        let shown = if has_permission(&facts, ADMINISTER_COMMENTS) {
            String::new()
        } else if facts.signed_in_person() {
            format!(" AND (item.status = 1 OR item.author_id IN {author})")
        } else {
            " AND item.status = 1".to_string()
        };
        // Each lookup is a scalar subquery, which is asked of the one row at hand: the
        // planner turns an `EXISTS` into a join that reads every item, or a whole thread
        // for each reply. In the first, `item` is the item commented on, and `said` has
        // the comment's words for it. A thread key names the comments above it.
        Ok(format!(
            "{shown} AND (SELECT (SELECT item.id FROM item WHERE item.id = said.host_id \
             AND {standalone}{tenant} AND item.stage_id IN {stages} AND {host}) \
             FROM (SELECT item.host_id) AS said) IS NOT NULL \
             AND NOT EXISTS (SELECT 1 FROM generate_series(1, \
             cardinality(string_to_array(item.thread, '.')) - 1) AS above(level) \
             WHERE (SELECT a.id FROM item a WHERE a.kind = {COMMENT_CODE} \
             AND a.host_id = item.host_id AND a.thread = \
             array_to_string((string_to_array(item.thread, '.'))[1:above.level], '.') \
             LIMIT 1) IS NULL)",
            standalone = standalone_predicate_on("item"),
            tenant = crate::tenant_scope::sql_filter("item.tenant_id"),
            stages = id_list(&hosts.stage_ids),
        ))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn definition(filters: serde_json::Value) -> QueryDefinition {
        serde_json::from_value(serde_json::json!({
            "base_table": "item", "item_type": "page", "filters": filters
        }))
        .unwrap()
    }

    #[test]
    fn types_are_left_out_by_name_and_a_strange_name_leaves_out_everything() {
        let access = FacetAccess {
            rows: " AND TRUE".to_string(),
            shareable: true,
            links: Default::default(),
            profiles: None,
            each: None,
        };
        let rows = |access: FacetAccess| access.rows_by(["topic"]).0;
        assert_eq!(rows(access.without_types(&[])), " AND TRUE");
        assert_eq!(
            rows(access.without_types(&["page", "post"])),
            " AND TRUE AND item.type NOT IN ('page', 'post')"
        );
        assert_eq!(
            rows(access.without_types(&["page", "x' OR 'a"])),
            " AND TRUE AND FALSE"
        );
    }

    #[test]
    fn a_fixed_status_is_read_from_a_filter_no_visitor_sets() {
        let fixed = definition(serde_json::json!([
            { "field": "status", "operator": "equals", "value": 1 }
        ]));
        assert_eq!(fixed_status(&fixed), Some(1));
        let exposed = definition(serde_json::json!([
            { "field": "status", "operator": "equals", "value": 1, "exposed": true }
        ]));
        assert_eq!(fixed_status(&exposed), None);
        let other = definition(serde_json::json!([
            { "field": "status", "operator": "not_equals", "value": 1 }
        ]));
        assert_eq!(fixed_status(&other), None);
    }
}
