//! Which names of a parsed statement are its own `WITH` queries.
//!
//! What judges or rewrites a plugin's raw SQL by table name asks this first: a name
//! a visible `WITH` query defines is that query, whatever kernel table is called the
//! same. One answer serves the guard ([`super::sql_guard`]) and the rewriters
//! ([`super::sql_scope`]), so none of them takes for a table what another let pass as
//! a query, or the other way round.

use sqlparser::ast::{Ident, ObjectName, Query};

/// The `WITH` queries that can be named at the point a walk of a statement has
/// reached. The walk calls [`Self::enter`] before each query and [`Self::leave`]
/// after it.
#[derive(Default)]
pub(super) struct WithNames {
    /// One entry for each query the walk is inside, outermost first.
    queries: Vec<Ctes>,
}

/// The CTEs of one query, and which of them can be named at this point of the
/// walk.
#[derive(Default)]
struct Ctes {
    /// Each CTE's name as PostgreSQL folds it, and the address of its query,
    /// which is how the walk knows that it has reached it.
    named: Vec<(String, *const Query)>,
    /// How many of them, from the first, are visible.
    visible: usize,
    /// `WITH RECURSIVE`: every one is visible to every other.
    recursive: bool,
}

/// The name PostgreSQL reads: folded to lower case unless it is quoted.
fn folded(ident: &Ident) -> String {
    match ident.quote_style {
        Some(_) => ident.value.clone(),
        None => ident.value.to_ascii_lowercase(),
    }
}

impl WithNames {
    /// Whether `relation` is a CTE of a query the walk is inside: a name with
    /// no schema that is visible here. The target of a write never is one, which
    /// the caller knows.
    pub(super) fn defines(&self, relation: &ObjectName) -> bool {
        let [part] = relation.0.as_slice() else {
            return false;
        };
        let Some(name) = part.as_ident().map(folded) else {
            return false;
        };
        self.queries
            .iter()
            .any(|query| query.named[..query.visible].iter().any(|(n, _)| *n == name))
    }

    /// The walk is about to go into `query`.
    pub(super) fn enter(&mut self, query: &Query) {
        // A CTE's own query sees the ones before it.
        if let Some(at) = self.position(query)
            && let Some(outer) = self.queries.last_mut()
        {
            outer.visible = at;
        }
        let mut own = Ctes::default();
        if let Some(with) = &query.with {
            own.named = with
                .cte_tables
                .iter()
                .map(|cte| (folded(&cte.alias.name), std::ptr::from_ref(&*cte.query)))
                .collect();
            own.recursive = with.recursive;
            if own.recursive {
                own.visible = own.named.len();
            }
        }
        self.queries.push(own);
    }

    /// The walk has left `query`.
    pub(super) fn leave(&mut self, query: &Query) {
        self.queries.pop();
        // Past a CTE's own query, it is visible to what follows.
        if let Some(at) = self.position(query)
            && let Some(outer) = self.queries.last_mut()
        {
            outer.visible = at + 1;
        }
    }

    /// The position of `query` among the CTEs of the query it stands in.
    fn position(&self, query: &Query) -> Option<usize> {
        self.queries
            .last()
            .filter(|outer| !outer.recursive)?
            .named
            .iter()
            .position(|(_, body)| std::ptr::eq(*body, query))
    }
}
