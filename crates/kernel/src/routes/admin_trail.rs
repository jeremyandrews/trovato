//! Who reads which rows of the audit trail (BG57s26), for its two reports:
//! the audit log ([`super::admin_audit`]) and the tool invocations
//! ([`super::admin_reports`]).
//!
//! On a site's own host a reader has that site's rows and no other's, and a
//! row a network administrator left there names nobody: neither the name shown
//! nor what a filter or a sort compares. The operator, on the network host and
//! on a single site, has every row with who acted, those of no site included,
//! and on the network host the name of its site and a filter by it.

use sqlx::{Postgres, QueryBuilder};
use uuid::Uuid;

use crate::form::FormElement;
use crate::services::audit::NETWORK_ADMINISTRATOR;
use crate::state::AppState;

use super::admin_list::{ListQuery, PER_PAGE};

/// The value of the `site` filter for the rows that name no site.
const NO_SITE: &str = "none";

/// Who is reading.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Reader {
    /// The people of one site, on its own host.
    Site(Uuid),
    /// The operator. `wanted` is the machine name of the only site asked for,
    /// or [`NO_SITE`].
    Operator {
        hosts_sites: bool,
        wanted: Option<String>,
    },
}

impl Reader {
    /// The reader of the current request, whose `site` parameter is `wanted`.
    /// A site's own host and a single site take no such filter.
    pub(super) fn here(wanted: Option<&String>) -> Self {
        if let Some(site) = crate::tenant_scope::site_host_tenant()
            .filter(|site| *site != crate::models::tenant::DEFAULT_TENANT_ID)
        {
            return Self::Site(site);
        }
        let hosts_sites = crate::tenant_scope::current().is_some();
        Self::Operator {
            hosts_sites,
            wanted: wanted
                .map(|w| w.trim().to_string())
                .filter(|w| hosts_sites && !w.is_empty()),
        }
    }

    /// Whether the report names each row's site.
    pub(super) fn names_sites(&self) -> bool {
        matches!(
            self,
            Self::Operator {
                hosts_sites: true,
                ..
            }
        )
    }

    /// The name of who acted, as this reader may see, filter and sort by it.
    /// The rows are `r`, their account `u`.
    pub(super) fn actor_name(&self) -> String {
        match self {
            Self::Site(_) => {
                format!("CASE WHEN r.by_network THEN '{NETWORK_ADMINISTRATOR}' ELSE u.name END")
            }
            Self::Operator { .. } => "u.name".to_string(),
        }
    }

    /// `site_name`, and `by_network`, whether the row shows a network
    /// administrator in place of a name, as columns.
    pub(super) fn site_columns(&self) -> &'static str {
        match self {
            Self::Site(_) => "NULL::text AS site_name, r.by_network",
            Self::Operator {
                hosts_sites: true, ..
            } => "s.name AS site_name, false AS by_network",
            Self::Operator { .. } => "NULL::text AS site_name, false AS by_network",
        }
    }

    /// A column of the row as this reader has it: for the operator, what
    /// `audit_network_actor` (`n`) keeps of a network administrator's row.
    pub(super) fn column(&self, name: &str) -> String {
        match self {
            Self::Site(_) => format!("r.{name}"),
            Self::Operator { .. } => format!("COALESCE(n.{name}, r.{name})"),
        }
    }

    /// ` FROM {table} r`, what it is joined to, and the rows this reader has.
    /// Ends in a condition, so another one follows with ` AND `. A count that
    /// no filter on who acted narrows needs no join (`joined`), and is read
    /// from an index alone without them.
    pub(super) fn push_from(
        &self,
        sql: &mut QueryBuilder<Postgres>,
        table: &'static str,
        joined: bool,
    ) {
        sql.push(" FROM ").push(table).push(" r");
        match self {
            Self::Site(site) => {
                if joined {
                    sql.push(" LEFT JOIN users u ON u.id = r.user_id");
                }
                sql.push(" WHERE r.tenant_id = ").push_bind(*site);
            }
            Self::Operator { wanted, .. } => {
                if joined {
                    sql.push(
                        " LEFT JOIN audit_network_actor n ON n.row_id = r.id \
                         LEFT JOIN users u ON u.id = COALESCE(n.user_id, r.user_id)",
                    );
                }
                if joined && self.names_sites() {
                    sql.push(" LEFT JOIN tenant s ON s.id = r.tenant_id");
                }
                match wanted.as_deref() {
                    None => sql.push(" WHERE true"),
                    Some(NO_SITE) => sql.push(" WHERE r.tenant_id IS NULL"),
                    Some(machine) => sql
                        .push(
                            " WHERE r.tenant_id = \
                             (SELECT id FROM tenant WHERE machine_name = ",
                        )
                        .push_bind(machine.to_string())
                        .push(")"),
                };
            }
        }
    }

    /// The filter by site, for the operator of a network.
    pub(super) fn site_filter(&self, state: &AppState) -> Option<(&'static str, FormElement)> {
        let Self::Operator {
            hosts_sites: true,
            wanted,
        } = self
        else {
            return None;
        };
        let mut options: Vec<(String, String)> = state
            .tenant_domains()
            .sites()
            .into_iter()
            .map(|site| (site.machine_name.to_string(), site.name.to_string()))
            .collect();
        // One without a domain is not in the directory: the site asked for is
        // still the one shown as chosen.
        if let Some(wanted) = wanted
            && wanted != NO_SITE
            && !options.iter().any(|(machine, _)| machine == wanted)
        {
            options.push((wanted.clone(), wanted.clone()));
        }
        options.sort_by_cached_key(|(_, name)| super::admin_list::natural_key(name));
        options.push((NO_SITE.to_string(), "No site".to_string()));
        Some((
            "site",
            FormElement::select(options)
                .title("Site")
                .placeholder("- Any -")
                .default_value(wanted.clone().unwrap_or_default()),
        ))
    }
}

/// The tools a filter offers `viewer`: the kernel's and the plugins'. On a
/// site's own host only those of the plugins the site runs that they may call:
/// the name of another says what a site beside this one runs.
pub(super) fn offered_tools(state: &AppState, viewer: &crate::tap::UserContext) -> Vec<String> {
    let mut names: Vec<String> = crate::tools::registry()
        .names()
        .into_iter()
        .map(str::to_string)
        .collect();
    names.extend(match Reader::here(None) {
        Reader::Site(_) => state.plugin_tools().names_for(viewer),
        Reader::Operator { .. } => state.plugin_tools().declared_names(),
    });
    names
}

/// The part of an ordered list that a page shows, read from the nearer end:
/// the last page of a long trail costs what the first one does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Window {
    /// The order is turned round, so the rows come back last first.
    pub reversed: bool,
    pub limit: i64,
    pub offset: i64,
}

impl Window {
    /// The window of `query`'s page in `total` rows.
    pub(super) fn of(query: &ListQuery, total: i64) -> Self {
        let offset = query.offset();
        let limit = PER_PAGE.min(total - offset);
        if limit > 0 && offset > total / 2 {
            Self {
                reversed: true,
                limit,
                offset: total - offset - limit,
            }
        } else {
            Self {
                reversed: false,
                limit: PER_PAGE,
                offset,
            }
        }
    }

    /// ` ORDER BY` the expressions of `by`, each with whether it is
    /// descending, and the window.
    pub(super) fn push(self, sql: &mut QueryBuilder<Postgres>, by: &[(&str, bool)]) {
        sql.push(" ORDER BY ");
        for (n, (expression, desc)) in by.iter().enumerate() {
            if n > 0 {
                sql.push(", ");
            }
            sql.push(expression).push(if *desc == self.reversed {
                " ASC"
            } else {
                " DESC"
            });
        }
        sql.push(" LIMIT ").push_bind(self.limit);
        sql.push(" OFFSET ").push_bind(self.offset);
    }

    /// The rows read, in the order the page shows them.
    pub(super) fn in_order<T>(self, mut rows: Vec<T>) -> Vec<T> {
        if self.reversed {
            rows.reverse();
        }
        rows
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// Every page read through its window is the page cut from the whole list,
    /// whichever end it is read from.
    #[test]
    fn a_window_from_either_end_is_the_same_page() {
        for total in [0_i64, 1, 49, 50, 51, 99, 100, 101, 149, 150, 151, 260] {
            let all: Vec<i64> = (0..total).collect();
            for page in 1..=8 {
                let params = HashMap::from([("page".to_string(), page.to_string())]);
                let query = ListQuery::from_params(&params);
                let window = Window::of(&query, total);
                let mut source = all.clone();
                if window.reversed {
                    source.reverse();
                }
                let cut = |from: i64, len: i64, rows: &[i64]| -> Vec<i64> {
                    rows.iter()
                        .copied()
                        .skip(usize::try_from(from).expect("an offset"))
                        .take(usize::try_from(len).expect("a limit"))
                        .collect()
                };
                let read = window.in_order(cut(window.offset, window.limit, &source));
                assert_eq!(
                    read,
                    cut(query.offset(), PER_PAGE, &all),
                    "page {page} of {total}"
                );
            }
        }
    }

    #[test]
    fn a_window_turns_every_direction_round() {
        let text = |reversed| {
            let mut sql = QueryBuilder::new("");
            Window {
                reversed,
                limit: 50,
                offset: 0,
            }
            .push(&mut sql, &[("a", true), ("b", false)]);
            sql.sql().as_str().to_string()
        };
        assert_eq!(text(false), " ORDER BY a DESC, b ASC LIMIT $1 OFFSET $2");
        assert_eq!(text(true), " ORDER BY a ASC, b DESC LIMIT $1 OFFSET $2");
    }
}
