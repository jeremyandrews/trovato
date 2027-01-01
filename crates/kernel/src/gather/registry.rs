//! Every gather of the install in memory, by site and id.
//!
//! The catalogue is held once, and each site's own beside it: a site that
//! changed nothing costs nothing. Nothing is evicted: a gather that is not here
//! is not served, so a cache with a limit would answer 404 for it.

use std::collections::HashMap;
use std::sync::Arc;

use uuid::Uuid;

use super::audience::GatherAudiences;
use super::store::Own;
use super::types::GatherQuery;

/// See the module docs.
#[derive(Debug, Default)]
pub(crate) struct Registry {
    catalogue: HashMap<String, Arc<GatherQuery>>,
    sites: HashMap<Uuid, HashMap<String, Arc<Own>>>,
}

impl Registry {
    /// Hold `catalogue` and `sites` in place of everything.
    pub(crate) fn replace(
        &mut self,
        catalogue: impl IntoIterator<Item = GatherQuery>,
        sites: impl IntoIterator<Item = (Uuid, Own)>,
    ) {
        self.catalogue = catalogue
            .into_iter()
            .map(|query| (query.query_id.clone(), Arc::new(query)))
            .collect();
        self.sites.clear();
        for (site, own) in sites {
            self.put_own(site, own);
        }
    }

    /// Hold `own` in place of everything `site` has of its own.
    pub(crate) fn replace_site(&mut self, site: Uuid, own: impl IntoIterator<Item = Own>) {
        self.sites.remove(&site);
        for own in own {
            self.put_own(site, own);
        }
    }

    /// Hold the catalogue's gather `query`.
    pub(crate) fn put_shipped(&mut self, query: GatherQuery) {
        self.catalogue
            .insert(query.query_id.clone(), Arc::new(query));
    }

    /// Hold `site`'s own gather.
    pub(crate) fn put_own(&mut self, site: Uuid, own: Own) {
        self.sites
            .entry(site)
            .or_default()
            .insert(own.query.query_id.clone(), Arc::new(own));
    }

    /// Forget `site`'s own gather `query_id`.
    pub(crate) fn remove_own(&mut self, site: Uuid, query_id: &str) {
        if let Some(own) = self.sites.get_mut(&site) {
            own.remove(query_id);
            if own.is_empty() {
                self.sites.remove(&site);
            }
        }
    }

    /// `site`'s own gather `query_id`.
    pub(crate) fn own(&self, site: Uuid, query_id: &str) -> Option<&Own> {
        Some(self.sites.get(&site)?.get(query_id)?)
    }

    /// The catalogue's gather `query_id`.
    pub(crate) fn shipped(&self, query_id: &str) -> Option<&GatherQuery> {
        self.catalogue.get(query_id).map(Arc::as_ref)
    }

    /// The gather `query_id` as `site` reads it: its own, else the catalogue's.
    pub(crate) fn get(&self, site: Uuid, query_id: &str) -> Option<&GatherQuery> {
        self.own(site, query_id)
            .map(|own| &own.query)
            .or_else(|| self.shipped(query_id))
    }

    /// Every gather `site` reads: its own, and the catalogue's of other ids.
    pub(crate) fn of(&self, site: Uuid) -> impl Iterator<Item = &GatherQuery> {
        let own = self.sites.get(&site);
        own.into_iter()
            .flat_map(|own| own.values().map(|own| &own.query))
            .chain(
                self.catalogue
                    .values()
                    .map(Arc::as_ref)
                    .filter(move |query| own.is_none_or(|own| !own.contains_key(&query.query_id))),
            )
    }

    /// Every gather of every site, the catalogue's among them.
    pub(crate) fn every(&self) -> impl Iterator<Item = &GatherQuery> {
        self.catalogue.values().map(Arc::as_ref).chain(
            self.sites
                .values()
                .flat_map(|own| own.values().map(|own| &own.query)),
        )
    }

    /// Every site's own gathers, each with its site.
    pub(crate) fn owned(&self) -> impl Iterator<Item = (Uuid, &Own)> {
        self.sites
            .iter()
            .flat_map(|(site, own)| own.values().map(|own| (*site, own.as_ref())))
    }

    /// A copy of it all, split by who is served what.
    pub(crate) fn audiences(&self) -> GatherAudiences {
        GatherAudiences {
            catalogue: self
                .catalogue
                .values()
                .map(|query| query.as_ref().clone())
                .collect(),
            sites: self
                .sites
                .iter()
                .map(|(site, own)| (*site, own.values().map(|own| own.query.clone()).collect()))
                .collect(),
        }
    }
}
