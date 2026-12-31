//! The registry of tables a gather relationship may reach.
//!
//! The kernel and plugins register a [`JoinableTable`] at startup. A table
//! may declare which of its columns a gather can read, which column sets are
//! unique (so a `join` to it cannot multiply rows), and a [`RowScope`]
//! compiled into every `ON` clause or subquery that reads it, so a private
//! table can only be read for the viewer's own rows.
//!
//! `GATHER_DENIED_TABLES` always wins: a denied table cannot be registered,
//! and a registered one that is denied is never found.

use super::gather_service::is_denied_gather_table;
use sea_query::{Alias, Cond, Expr, SelectStatement, SimpleExpr};
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, RwLock};
use uuid::Uuid;

/// Which rows of a table a gather may read.
#[derive(Debug, Clone)]
pub enum RowScope {
    /// Only rows whose `column` is the viewer's id. An anonymous viewer is the
    /// nil id, which matches nothing.
    OwnerIsViewer {
        /// The owner column.
        column: String,
    },
    /// Only rows whose boolean `column` is true.
    ColumnIsTrue {
        /// The boolean column.
        column: String,
    },
    /// Only rows whose `column` is one of `values`. An empty list allows
    /// nothing.
    ColumnIn {
        /// The column.
        column: String,
        /// The values it may hold.
        values: Vec<String>,
    },
    /// Only rows whose `column` is a value `query` selects, read when the
    /// gather runs, so a change to the table it reads applies at once and the
    /// scope never holds a copy of its values.
    ColumnInSubquery {
        /// The column.
        column: String,
        /// A query selecting one column; it takes nothing from the viewer.
        query: fn() -> SelectStatement,
    },
    /// Rows any member scope allows.
    Any(Vec<RowScope>),
}

impl RowScope {
    /// The scope as a predicate on `alias`, for `viewer`.
    pub fn predicate(&self, alias: &str, viewer: Option<Uuid>) -> SimpleExpr {
        match self {
            RowScope::OwnerIsViewer { column } => match viewer {
                Some(viewer) => Expr::col((Alias::new(alias), Alias::new(column))).eq(viewer),
                // A visitor who is not signed in owns nothing.
                None => sql_false(),
            },
            RowScope::ColumnIsTrue { column } => {
                Expr::col((Alias::new(alias), Alias::new(column))).eq(true)
            }
            RowScope::ColumnIn { column, values } => {
                if values.is_empty() {
                    return sql_false();
                }
                Expr::col((Alias::new(alias), Alias::new(column))).is_in(values.clone())
            }
            RowScope::ColumnInSubquery { column, query } => {
                Expr::col((Alias::new(alias), Alias::new(column))).in_subquery(query())
            }
            RowScope::Any(scopes) => {
                // An empty `Any` allows nothing.
                if scopes.is_empty() {
                    return sql_false();
                }
                let mut cond = Cond::any();
                for scope in scopes {
                    cond = cond.add(scope.predicate(alias, viewer));
                }
                cond.into()
            }
        }
    }

    /// Every column the scope names.
    fn columns(&self, out: &mut Vec<String>) {
        match self {
            RowScope::OwnerIsViewer { column }
            | RowScope::ColumnIsTrue { column }
            | RowScope::ColumnIn { column, .. }
            | RowScope::ColumnInSubquery { column, .. } => {
                out.push(column.clone());
            }
            RowScope::Any(scopes) => scopes.iter().for_each(|s| s.columns(out)),
        }
    }
}

/// A table a gather relationship may reach.
#[derive(Debug, Clone, Default)]
pub struct JoinableTable {
    /// The table name.
    pub table: String,
    /// The columns a gather may read; `None` is every column.
    pub columns: Option<Vec<String>>,
    /// Column sets that are unique. A `join` to a table that declares any must
    /// bind one of them fully.
    pub unique_keys: Vec<Vec<String>>,
    /// Rows a gather may read.
    pub row_scope: Option<RowScope>,
}

impl JoinableTable {
    /// An unrestricted table: every column, no scope, no unique keys.
    pub fn open(table: &str) -> Self {
        Self {
            table: table.to_string(),
            ..Default::default()
        }
    }

    /// Whether a gather may read `column`.
    pub fn allows_column(&self, column: &str) -> bool {
        // The first segment of a `fields.` path is the column.
        let column = column.split('.').next().unwrap_or(column);
        self.columns
            .as_ref()
            .is_none_or(|columns| columns.iter().any(|c| c == column))
    }
}

/// The table or view a joinable name is read from. `category_tag` keeps its
/// name in a gather, but its tags are items since BG11 part 13: the name reads
/// `category_tag_rows`, the tag items and the workflow stages under the old
/// columns. (`category_tag_hierarchy` is a view of that name.)
pub fn sql_table(name: &str) -> &str {
    match name {
        "category_tag" => "category_tag_rows",
        other => other,
    }
}

/// The seven tables joinable before the registry existed.
const BUILT_IN: &[&str] = &[
    "item",
    "item_translation",
    "category",
    "category_tag",
    "category_tag_hierarchy",
    "url_alias",
    "file_managed",
];

/// The constant `FALSE`: a predicate that restricts. Value free, so it is
/// the one bare custom expression the builder needs for it.
pub(crate) fn sql_false() -> SimpleExpr {
    Expr::cust("FALSE")
}

static REGISTRY: LazyLock<RwLock<HashMap<String, Arc<JoinableTable>>>> = LazyLock::new(|| {
    RwLock::new(
        BUILT_IN
            .iter()
            .map(|t| ((*t).to_string(), Arc::new(JoinableTable::open(t))))
            .collect(),
    )
});

/// Register (or replace) a joinable table.
///
/// Refused for a denied table, an unsafe name, and a declaration whose unique
/// keys or scope name a column outside its own column list.
pub fn register_joinable_table(table: JoinableTable) -> Result<(), String> {
    if !super::handlers::is_safe_identifier(&table.table) {
        return Err(format!("'{}' is not a safe table name", table.table));
    }
    if is_denied_gather_table(&table.table) {
        return Err(format!("'{}' may not be joined by a gather", table.table));
    }
    let mut named: Vec<String> = table.unique_keys.iter().flatten().cloned().collect();
    if let Some(scope) = &table.row_scope {
        scope.columns(&mut named);
    }
    for column in &named {
        if !super::handlers::is_safe_identifier(column) {
            return Err(format!("'{column}' is not a safe column name"));
        }
        if table.columns.is_some() && !table.allows_column(column) {
            return Err(format!(
                "'{}' names column '{column}' outside its column list",
                table.table
            ));
        }
    }
    REGISTRY
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .insert(table.table.clone(), Arc::new(table));
    Ok(())
}

/// Remove a registered table (tests clean up with this).
pub fn unregister_joinable_table(table: &str) {
    REGISTRY
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .remove(table);
}

/// The registration for `table`, unless the denylist refuses it.
pub fn joinable_table(table: &str) -> Option<Arc<JoinableTable>> {
    if is_denied_gather_table(table) {
        return None;
    }
    REGISTRY
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(table)
        .cloned()
}

/// Whether `table` is registered and not denied.
pub fn is_joinable_table(table: &str) -> bool {
    !is_denied_gather_table(table)
        && REGISTRY
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(table)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn the_seven_built_ins_are_open() {
        for t in BUILT_IN {
            let j = joinable_table(t).expect("built in");
            assert!(j.columns.is_none() && j.row_scope.is_none() && j.unique_keys.is_empty());
        }
    }

    #[test]
    fn a_denied_table_cannot_register() {
        assert!(register_joinable_table(JoinableTable::open("users")).is_err());
        assert!(joinable_table("users").is_none());
    }

    #[test]
    fn scope_names_must_be_in_the_column_list() {
        let t = JoinableTable {
            table: "unit_scoped".into(),
            columns: Some(vec!["a".into()]),
            row_scope: Some(RowScope::OwnerIsViewer { column: "b".into() }),
            ..Default::default()
        };
        assert!(register_joinable_table(t).is_err());
    }
}
