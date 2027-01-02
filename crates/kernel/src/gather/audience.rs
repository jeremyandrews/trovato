//! Which gathers share one set of addresses (hosted tenancy, BG55 and part S7).
//!
//! A site is served its own gathers and the catalogue's, its own in place of the
//! catalogue's of the same id, and nothing of another site's. The live routes
//! build one router per site from this split (`routes::live`), and the checks
//! that refuse an address another gather holds before a save (the admin form and
//! `trovato config import`) compare by it too, so the routers and the checks never
//! disagree about who can collide with whom.

use std::collections::{BTreeMap, HashSet};

use uuid::Uuid;

use super::types::GatherQuery;

/// The gathers of an install: what the code ships, and each site's own.
#[derive(Debug, Clone, Default)]
pub struct GatherAudiences {
    /// The catalogue's gathers.
    pub catalogue: Vec<GatherQuery>,
    /// Each site's own gathers, by site id.
    pub sites: BTreeMap<Uuid, Vec<GatherQuery>>,
}

impl GatherAudiences {
    /// The gathers `site` is served, in the order in which two that ask for one
    /// address get it: its own by id, then the catalogue's by id.
    pub fn of(&self, site: Uuid) -> Vec<&GatherQuery> {
        let own = self.sites.get(&site).map_or(&[][..], Vec::as_slice);
        served(&self.catalogue, own)
    }
}

/// What a site with the gathers `own` is served beside `catalogue`, in the order
/// of [`GatherAudiences::of`].
pub fn served<'a>(catalogue: &'a [GatherQuery], own: &'a [GatherQuery]) -> Vec<&'a GatherQuery> {
    let by_id = |mut queries: Vec<&'a GatherQuery>| {
        queries.sort_by(|a, b| a.query_id.cmp(&b.query_id));
        queries
    };
    let replaced: HashSet<&str> = own.iter().map(|query| query.query_id.as_str()).collect();
    let mut all = by_id(own.iter().collect());
    all.extend(by_id(
        catalogue
            .iter()
            .filter(|query| !replaced.contains(query.query_id.as_str()))
            .collect(),
    ));
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    fn query(id: &str, label: &str) -> GatherQuery {
        GatherQuery {
            query_id: id.to_string(),
            label: label.to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn a_site_is_served_its_own_first_and_no_other_sites() {
        let (one, two) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let audiences = GatherAudiences {
            catalogue: vec![query("m", "shipped"), query("a", "shipped")],
            sites: BTreeMap::from([
                (one, vec![query("z", "one"), query("m", "one")]),
                (two, vec![query("z", "two")]),
            ]),
        };
        let names = |site: Uuid| -> Vec<(String, String)> {
            audiences
                .of(site)
                .into_iter()
                .map(|q| (q.query_id.clone(), q.label.clone()))
                .collect()
        };
        let pair = |id: &str, label: &str| (id.to_string(), label.to_string());
        assert_eq!(
            names(one),
            [pair("m", "one"), pair("z", "one"), pair("a", "shipped")]
        );
        assert_eq!(
            names(two),
            [pair("z", "two"), pair("a", "shipped"), pair("m", "shipped")]
        );
        // A site that owns nothing is served the catalogue.
        assert_eq!(
            names(Uuid::from_u128(3)),
            [pair("a", "shipped"), pair("m", "shipped")]
        );
    }
}
