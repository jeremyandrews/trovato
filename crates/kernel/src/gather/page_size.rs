//! How many results a page shows, chosen by the visitor
//! (`docs/design/display.md`, section 4, "Items per page").
//!
//! A gather's display may offer a closed list of page sizes
//! ([`PageSizes`](super::types::PageSizes)) and, with `all`, every result on
//! one page. The choice rides the exposed form as `?per_page=`, so it works
//! without script, is part of the address and stays in every pager link.
//! Anything the gather does not offer is no choice.
//!
//! The most rows one page may hold is the site's (`gather_show_all_cap`,
//! 200 unless changed). "All" is offered only when it is true, that is when
//! every result fits under that cap; on a longer list the same choice is the
//! cap's own number, and the pager reaches the rest.

use std::collections::HashMap;

use super::types::{GatherQuery, GatherResult, QueryDisplay};

/// The query parameter naming the choice.
pub const PARAM: &str = "per_page";
/// Its value for every result.
pub const ALL: &str = "all";
/// The `site_config` key of the cap.
pub const CAP_SETTING: &str = "gather_show_all_cap";
/// The cap until an administrator changes it.
pub const DEFAULT_CAP: u32 = 200;
/// The largest cap an administrator may set.
pub const MAX_CAP: u32 = 1000;
/// The most page sizes one gather may offer.
pub const MAX_OFFERED: usize = 10;

/// Whether `query` offers its visitors a page size. One with an exposed
/// filter of the parameter's own name does not, whatever its display says
/// (only a configuration import stores both): the filter keeps its parameter.
pub fn offered(query: &GatherQuery) -> bool {
    query.display.layout.page_sizes.is_some()
        && !query
            .definition
            .filters
            .iter()
            .any(|filter| filter.exposed && filter.field == PARAM)
}

/// The page sizes one gather offers its visitors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    /// The gather's own size, shown when none is chosen.
    own: u32,
    /// Every size offered, its own among them, ascending.
    sizes: Vec<u32>,
    /// Whether every result may be asked for.
    all: bool,
    /// The most rows a page may hold.
    cap: u32,
}

impl Offer {
    /// What `display` offers, its own page size being `own`; `None` when it
    /// offers no choice. A size over the cap is left out, and a gather whose
    /// own is over it shows the cap's number: where a visitor chooses the
    /// size, no page holds more.
    pub fn of(display: &QueryDisplay, own: u32, cap: u32) -> Option<Self> {
        let offered = display.layout.page_sizes.as_ref()?;
        let cap = cap.max(1);
        let own = own.clamp(1, cap);
        let mut sizes: Vec<u32> = offered
            .sizes
            .iter()
            .copied()
            .filter(|n| (1..=cap).contains(n))
            .chain([own])
            .collect();
        sizes.sort_unstable();
        sizes.dedup();
        (offered.all || sizes.len() > 1).then_some(Self {
            own,
            sizes,
            all: offered.all,
            cap,
        })
    }

    /// The most rows a page may hold.
    pub fn cap(&self) -> u32 {
        self.cap
    }

    /// How many rows a page shows for the request's `params`: the size they
    /// choose, else the gather's own.
    pub fn rows(&self, params: &HashMap<String, String>) -> u32 {
        match params.get(PARAM).map(|v| v.trim()) {
            Some(ALL) if self.all => self.cap,
            Some(text) => text
                .parse()
                .ok()
                .filter(|n| self.sizes.contains(n) || (self.all && *n == self.cap))
                .unwrap_or(self.own),
            None => self.own,
        }
    }

    /// Whether one page of the cap's size holds every row of `result`, an
    /// exact count.
    fn holds_all(&self, result: &GatherResult) -> bool {
        result.cursor.is_none()
            && !result.total_is_lower_bound
            && result.total <= u64::from(self.cap)
    }

    /// What the choice of `rows` rows is called in the address: `all` when
    /// it shows every row, the number otherwise, and nothing for the
    /// gather's own size, so one page has one address.
    pub fn value(&self, rows: u32, result: &GatherResult) -> Option<String> {
        if self.all && rows == self.cap && self.holds_all(result) {
            Some(ALL.to_string())
        } else {
            (rows != self.own).then(|| rows.to_string())
        }
    }

    /// The choices for `result`: `(value, label)`, `all_label` naming the one
    /// that shows every row.
    pub fn options(&self, result: &GatherResult, all_label: &str) -> Vec<(String, String)> {
        let every = self.all && self.holds_all(result);
        let mut sizes = self.sizes.clone();
        if every {
            sizes.retain(|n| *n != self.cap || *n == self.own);
        } else if self.all && !sizes.contains(&self.cap) {
            sizes.push(self.cap);
            sizes.sort_unstable();
        }
        let mut options: Vec<(String, String)> = sizes
            .iter()
            .map(|n| (n.to_string(), n.to_string()))
            .collect();
        if every {
            options.push((ALL.to_string(), all_label.to_string()));
        }
        options
    }

    /// The value of the option `rows` rows are, for the select.
    pub fn selected(&self, rows: u32, result: &GatherResult) -> String {
        self.value(rows, result)
            .unwrap_or_else(|| self.own.to_string())
    }
}

/// Strict on write: the problems of a display's `page_sizes`, the offered
/// sizes sorted and each kept once.
pub fn check(display: &mut QueryDisplay, exposed: &[&str]) -> Vec<String> {
    let Some(offered) = display.layout.page_sizes.as_mut() else {
        return Vec::new();
    };
    let mut errors = Vec::new();
    if let Some(bad) = offered.sizes.iter().find(|n| !(1..=MAX_CAP).contains(*n)) {
        errors.push(format!("page size {bad} must be 1 to {MAX_CAP}"));
    }
    offered.sizes.sort_unstable();
    offered.sizes.dedup();
    if offered.sizes.len() > MAX_OFFERED {
        errors.push(format!("at most {MAX_OFFERED} page sizes can be offered"));
    }
    if exposed.contains(&PARAM) {
        errors.push(format!(
            "page sizes are chosen with ?{PARAM}=, which an exposed filter of this gather already is"
        ));
    }
    if offered.sizes.is_empty() && !offered.all {
        display.layout.page_sizes = None;
    }
    errors
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::gather::types::PageSizes;

    fn display(sizes: &[u32], all: bool) -> QueryDisplay {
        let mut display = QueryDisplay::default();
        display.layout.page_sizes = Some(PageSizes {
            sizes: sizes.to_vec(),
            all,
        });
        display
    }

    fn result(total: u64) -> GatherResult {
        GatherResult::new(Vec::new(), total, 1, 10)
    }

    fn asked(value: &str) -> HashMap<String, String> {
        HashMap::from([(PARAM.to_string(), value.to_string())])
    }

    fn values(offer: &Offer, total: u64) -> Vec<String> {
        offer
            .options(&result(total), "All")
            .into_iter()
            .map(|(v, _)| v)
            .collect()
    }

    #[test]
    fn only_an_offered_size_is_a_choice() {
        let offer = Offer::of(&display(&[50, 25], false), 10, 200).unwrap();
        assert_eq!(offer.rows(&HashMap::new()), 10);
        assert_eq!(offer.rows(&asked("25")), 25);
        for bad in ["26", "all", "200", "-1", "", "25;"] {
            assert_eq!(offer.rows(&asked(bad)), 10, "{bad}");
        }
        assert_eq!(values(&offer, 5), ["10", "25", "50"]);
        assert!(Offer::of(&QueryDisplay::default(), 10, 200).is_none());
        // Only its own size is no choice.
        assert!(Offer::of(&display(&[10], false), 10, 200).is_none());
        assert!(Offer::of(&display(&[500], false), 10, 200).is_none());
    }

    #[test]
    fn all_is_offered_only_when_it_shows_every_row() {
        let offer = Offer::of(&display(&[25], true), 10, 200).unwrap();
        assert_eq!(values(&offer, 200), ["10", "25", "all"]);
        assert_eq!(values(&offer, 201), ["10", "25", "200"]);
        assert_eq!(offer.rows(&asked("all")), 200);
        assert_eq!(offer.rows(&asked("200")), 200);
        // A link to `all` on a list that outgrew the cap names the number.
        assert_eq!(offer.value(200, &result(200)).as_deref(), Some("all"));
        assert_eq!(offer.value(200, &result(201)).as_deref(), Some("200"));
        assert_eq!(offer.value(10, &result(201)), None);
        assert_eq!(offer.selected(10, &result(201)), "10");
        // A count that stopped early may hide more rows.
        let mut bound = result(150);
        bound.total_is_lower_bound = true;
        assert_eq!(offer.value(200, &bound).as_deref(), Some("200"));
    }

    #[test]
    fn no_choice_is_over_the_cap() {
        let offer = Offer::of(&display(&[25, 5], true), 50, 8).unwrap();
        assert_eq!(offer.rows(&HashMap::new()), 8);
        for over in ["50", "25"] {
            assert_eq!(offer.rows(&asked(over)), 8, "{over}");
        }
        assert_eq!(values(&offer, 60), ["5", "8"]);
        assert_eq!(values(&offer, 7), ["5", "8", "all"]);
    }

    #[test]
    fn a_filter_of_the_parameters_name_keeps_it() {
        let mut query = GatherQuery {
            display: display(&[25], true),
            ..GatherQuery::default()
        };
        assert!(offered(&query));
        query.definition.filters = vec![
            serde_json::from_value(serde_json::json!({
                "field": PARAM, "operator": "equals", "value": null, "exposed": true
            }))
            .unwrap(),
        ];
        assert!(!offered(&query));
        query.definition.filters.clear();
        query.display.layout.page_sizes = None;
        assert!(!offered(&query));
    }

    #[test]
    fn a_saved_list_is_sorted_and_checked() {
        let mut good = display(&[50, 10, 50], true);
        assert!(check(&mut good, &["title"]).is_empty());
        assert_eq!(good.layout.page_sizes.unwrap().sizes, [10, 50]);
        assert_eq!(check(&mut display(&[0], false), &[]).len(), 1);
        assert_eq!(check(&mut display(&[MAX_CAP + 1], false), &[]).len(), 1);
        assert_eq!(check(&mut display(&[10], false), &[PARAM]).len(), 1);
        let mut none = display(&[], false);
        assert!(check(&mut none, &[]).is_empty());
        assert!(none.layout.page_sizes.is_none());
    }
}
