//! Which gathers share one set of paths (hosted tenancy, BG55).
//!
//! A shared gather (no owner) is served on every host; a blog's own gather
//! (`gather_query.tenant_id` set) only on that blog's host. The live routes
//! build one router per audience from this split (`routes::live`), and the
//! checks that refuse a gather path another gather holds before a save (the
//! admin form and `trovato config import`) compare by the same split, so the
//! routers and the checks never disagree about who can collide with whom.

use std::collections::BTreeMap;

use uuid::Uuid;

use super::types::GatherQuery;

/// The gathers of an install split by owner: the shared ones, served on every
/// host, and each blog's own, served on that blog's host alone.
#[derive(Debug, Clone, Default)]
pub struct GatherAudiences {
    /// The gathers no blog owns.
    pub shared: Vec<GatherQuery>,
    /// Each blog's own gathers, by blog id.
    pub owned: BTreeMap<Uuid, Vec<GatherQuery>>,
}

impl GatherAudiences {
    /// Split `gathers`, each with the blog that owns it (`None` when shared).
    pub fn split(gathers: impl IntoIterator<Item = (GatherQuery, Option<Uuid>)>) -> Self {
        let mut audiences = Self::default();
        for (query, owner) in gathers {
            match owner {
                Some(owner) => audiences.owned.entry(owner).or_default().push(query),
                None => audiences.shared.push(query),
            }
        }
        audiences
    }

    /// The gathers a gather owned by `owner` (`None` for shared) is served
    /// beside, each with its own owner: what its paths must not collide with.
    ///
    /// In `host` mode a blog's own gather meets the shared gathers and that
    /// blog's own, and a shared gather meets every gather, since it is served
    /// on every blog. Outside `host` mode every gather meets every other.
    pub fn beside(
        &self,
        owner: Option<Uuid>,
        host_mode: bool,
    ) -> Vec<(&GatherQuery, Option<Uuid>)> {
        let mut beside: Vec<(&GatherQuery, Option<Uuid>)> =
            self.shared.iter().map(|query| (query, None)).collect();
        for (blog, own) in &self.owned {
            if !host_mode || owner.is_none() || owner == Some(*blog) {
                beside.extend(own.iter().map(|query| (query, Some(*blog))));
            }
        }
        beside
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn query(id: &str) -> GatherQuery {
        GatherQuery {
            query_id: id.to_string(),
            label: id.to_string(),
            description: None,
            definition: Default::default(),
            display: Default::default(),
            plugin: "core".to_string(),
            created: 0,
            changed: 0,
        }
    }

    fn ids(beside: &[(&GatherQuery, Option<Uuid>)]) -> Vec<String> {
        let mut ids: Vec<String> = beside.iter().map(|(q, _)| q.query_id.clone()).collect();
        ids.sort();
        ids
    }

    fn audiences() -> (GatherAudiences, Uuid, Uuid) {
        let (one, two) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let audiences = GatherAudiences::split([
            (query("shared"), None),
            (query("one_a"), Some(one)),
            (query("one_b"), Some(one)),
            (query("two_a"), Some(two)),
        ]);
        (audiences, one, two)
    }

    #[test]
    fn a_blogs_own_gather_meets_the_shared_gathers_and_its_blogs_own() {
        let (audiences, one, two) = audiences();
        assert_eq!(
            ids(&audiences.beside(Some(one), true)),
            ["one_a", "one_b", "shared"]
        );
        assert_eq!(ids(&audiences.beside(Some(two), true)), ["shared", "two_a"]);
        // A blog that owns nothing yet meets the shared gathers alone.
        assert_eq!(
            ids(&audiences.beside(Some(Uuid::from_u128(3)), true)),
            ["shared"]
        );
    }

    #[test]
    fn a_shared_gather_meets_every_gather() {
        let (audiences, _, two) = audiences();
        let beside = audiences.beside(None, true);
        assert_eq!(ids(&beside), ["one_a", "one_b", "shared", "two_a"]);
        assert!(
            beside
                .iter()
                .any(|(q, owner)| q.query_id == "two_a" && *owner == Some(two)),
            "each gather keeps its owner"
        );
    }

    #[test]
    fn outside_host_mode_every_gather_meets_every_other() {
        let (audiences, one, _) = audiences();
        assert_eq!(
            ids(&audiences.beside(Some(one), false)),
            ["one_a", "one_b", "shared", "two_a"]
        );
    }
}
