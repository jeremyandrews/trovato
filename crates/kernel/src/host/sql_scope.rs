//! Scoping a plugin's raw SQL to its site (hosted tenancy, BG54b).
//!
//! On a site's own host, `query-raw` and `execute-raw` statements are parsed
//! (with the parser [`super::sql_guard`] already uses), and every instance of
//! a table that holds site rows gains its site predicate; the rewritten
//! statement is printed and run. Off a site host the statement runs byte for
//! byte as the plugin wrote it, but for two tables: the item types
//! ([`read_types_of`]) and the categories ([`scope_categories`]), which every
//! site has of one name.
//!
//! Where the predicate goes, for each relation instance named by its alias
//! (or its name when unaliased):
//!
//! * the `WHERE` of the `SELECT`, `UPDATE` or `DELETE` that names the table
//!   in `FROM`, `USING` or an inner join;
//! * the `ON` of an outer join that names it on the nullable side, so a
//!   `LEFT JOIN` keeps its outer rows;
//! * every subquery, CTE, `UNION` branch and `EXISTS` on its own.
//!
//! A table in [`SITE_TAGGED_TABLES`] is read as `(t.tenant_id = <site> OR
//! t.tenant_id IS NULL)`, because a `NULL` site is the network's, which every
//! site sees; written, and every other scoped table, as `t.tenant_id =
//! <site>`. The site is a printed [`Uuid`], never plugin input.
//!
//! Writes: `INSERT` into a scoped table gains the `tenant_id` column set to
//! the site (a value the plugin supplied is overridden, with a warning);
//! `ON CONFLICT` must name a target, which gains `tenant_id`; an `UPDATE`
//! that sets `tenant_id` is refused.
//!
//! The rewriter fails closed. A shape it does not handle is a
//! [`ScopeRefusal`], and the caller refuses the statement: it never runs
//! unscoped. After the rewrite, the number of scoped relation instances the
//! statement named is compared with the number that received a predicate, so
//! a table the rewriter could not see (and so did not scope) refuses the
//! statement instead of slipping through.

use std::ops::ControlFlow;

use sqlparser::ast::{
    BinaryOperator, ConflictTarget, Delete, Expr, FromTable, Ident, Insert, Join, JoinConstraint,
    JoinOperator, ObjectName, OnConflictAction, OnInsert, Query, Select, SelectItem, SetExpr,
    Statement, TableFactor, TableObject, TableWithJoins, Update, UpdateTableFromKind, Values,
    Visit, VisitMut, VisitorMut,
};
use sqlparser::dialect::PostgreSqlDialect;
use sqlparser::parser::Parser;
use uuid::Uuid;

use super::with_names::WithNames;
use crate::tenant_scope::{
    KERNEL_WRITTEN_TABLES, PLUGIN_SITE_TABLES, READ_ONLY_ON_A_SITE, is_declared_site_table,
    is_refused_on_site_host, reads_the_networks_rows,
};

/// The column every scoped table names its site in.
const TENANT: &str = "tenant_id";

/// Why a raw statement could not be scoped; the caller refuses it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScopeRefusal {
    /// The statement does not parse (the guard judges that first).
    Unparseable(String),
    /// A shape the rewriter does not handle, with what it was.
    Unsupported(&'static str),
    /// The statement changes `tenant_id` of a scoped table.
    SetsTenant,
    /// The rewritten statement, printed, does not read as itself.
    PrintsDifferently,
    /// A scoped table the rewriter saw but could not place a predicate on.
    Uncovered {
        /// Scoped relation instances the statement names.
        named: usize,
        /// Scoped relation instances that received a predicate.
        scoped: usize,
    },
}

impl std::fmt::Display for ScopeRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unparseable(e) => write!(f, "raw SQL does not parse: {e}"),
            Self::Unsupported(why) => write!(f, "a shape that cannot be scoped to a site: {why}"),
            Self::SetsTenant => write!(f, "an UPDATE may not set tenant_id"),
            Self::PrintsDifferently => {
                write!(
                    f,
                    "a string, type or expression that cannot be written back as it was read; \
                     try a simpler form or a parameter"
                )
            }
            Self::Uncovered { named, scoped } => write!(
                f,
                "{named} scoped table instances named, only {scoped} could be scoped"
            ),
        }
    }
}

/// The outcome of scoping a statement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scoped {
    /// The statement names no table that holds site rows: run it as written.
    Unchanged,
    /// The statement, scoped to the site.
    Rewritten {
        /// The printed, rewritten statement.
        sql: String,
        /// The trigger stamped plugin tables ([`PLUGIN_SITE_TABLES`]) the
        /// statement writes: their trigger stores the item's site whatever
        /// the statement says, so the caller checks what landed.
        stamped: Vec<&'static str>,
    },
}

/// How a table's rows name their site.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Class {
    /// `tenant_id = <site>` only.
    Site,
    /// A `NULL` site is the network's: read as `= <site> OR IS NULL`.
    Shared,
}

/// Kernel tables listed as site tagged whose rows carry no `tenant_id` of
/// their own (their site is their group's, or for `item_aggregate` its
/// key's subject): a raw statement cannot be scoped
/// over them, and the structured calls refuse them too.
const NO_SITE_COLUMN: &[&str] = &["group_stats", "group_membership_role", "item_aggregate"];

/// Functions that read site tables inside the database, past the relation
/// walk and without a site predicate.
const READS_INTERNALLY: &[&str] = &["ts_stat", "item_search_vector"];

/// Whether, and how, `table` (folded to lower case) holds site rows.
fn class_of(table: &str) -> Option<Class> {
    if reads_the_networks_rows(table) {
        Some(Class::Shared)
    } else if is_refused_on_site_host(table)
        || PLUGIN_SITE_TABLES.contains(&table)
        || is_declared_site_table(table)
    {
        Some(Class::Site)
    } else {
        None
    }
}

/// The bare lowercased name an [`ObjectName`] ends in.
fn bare(name: &ObjectName) -> Option<String> {
    name.0
        .last()?
        .as_ident()
        .map(|ident| ident.value.to_ascii_lowercase())
}

/// Scope `sql`, one statement the guard has accepted, to `site`.
///
/// # Errors
///
/// A [`ScopeRefusal`] when the statement has a shape that cannot be scoped.
pub fn scope(sql: &str, site: Uuid) -> Result<Scoped, ScopeRefusal> {
    let mut statements = Parser::parse_sql(&PostgreSqlDialect {}, sql)
        .map_err(|e| ScopeRefusal::Unparseable(e.to_string()))?;
    if statements.len() != 1 {
        return Err(ScopeRefusal::Unsupported("not exactly one statement"));
    }
    let statement = statements.remove(0);

    // What hides a table from the relation walk is refused whatever else the
    // statement names.
    let mut finder = TableFinder;
    if statement.visit(&mut finder).is_break() {
        return Err(ScopeRefusal::Unsupported(
            "a TABLE command or a function that runs SQL text",
        ));
    }

    let mut named = 0usize;
    let mut unscopable = false;
    each_table(&statement, |name| {
        if NO_SITE_COLUMN.contains(&name) || crate::tenant_scope::is_network_only_table(name) {
            unscopable = true;
        } else if class_of(name).is_some() {
            named += 1;
        }
    });
    if unscopable {
        return Err(ScopeRefusal::Unsupported(
            "a table with no site column, or one only the network reads",
        ));
    }
    if named == 0 {
        // Nothing here holds site rows.
        return Ok(Scoped::Unchanged);
    }

    rewrite(statement, site, None, named)
}

/// The table of categories, whose machine name alone names one on every site.
const CATEGORY: &str = "category";

/// Scope the categories `sql` names, and nothing else, to `site`: what a
/// statement off a site's own host reads and writes of them is the main site's,
/// which a category's machine name means there. `ON CONFLICT (id)` gains the
/// site, as the key has it.
///
/// # Errors
///
/// A [`ScopeRefusal`] when the statement names the table in a shape that cannot
/// be scoped.
pub fn scope_categories(sql: &str, site: Uuid) -> Result<Scoped, ScopeRefusal> {
    if !sql.to_ascii_lowercase().contains(CATEGORY) {
        return Ok(Scoped::Unchanged);
    }
    let statement = Parser::parse_sql(&PostgreSqlDialect {}, sql)
        .map_err(|e| ScopeRefusal::Unparseable(e.to_string()))?
        .into_iter()
        .next()
        .ok_or(ScopeRefusal::Unsupported("no statement"))?;
    if statement.visit(&mut HiddenCategory).is_break() {
        return Err(ScopeRefusal::Unsupported(
            "a TABLE command or a function that runs SQL text",
        ));
    }
    let mut named = 0usize;
    each_table(&statement, |name| named += usize::from(name == CATEGORY));
    if named == 0 {
        return Ok(Scoped::Unchanged);
    }
    rewrite(statement, site, Some(CATEGORY), named)
}

/// Call `found` with the bare lowercased name of every table `statement` names, each
/// time it names one: not with a name that a visible `WITH` query defines, which is
/// that query ([`WithNames`]).
fn each_table(statement: &Statement, found: impl FnMut(&str)) {
    struct Tables<F> {
        with: WithNames,
        found: F,
    }
    impl<F: FnMut(&str)> sqlparser::ast::Visitor for Tables<F> {
        type Break = ();

        fn pre_visit_query(&mut self, query: &Query) -> ControlFlow<()> {
            self.with.enter(query);
            ControlFlow::Continue(())
        }

        fn post_visit_query(&mut self, query: &Query) -> ControlFlow<()> {
            self.with.leave(query);
            ControlFlow::Continue(())
        }

        fn pre_visit_relation(&mut self, relation: &ObjectName) -> ControlFlow<()> {
            if !self.with.defines(relation)
                && let Some(name) = bare(relation)
            {
                (self.found)(&name);
            }
            ControlFlow::Continue(())
        }
    }
    let _ = statement.visit(&mut Tables {
        with: WithNames::default(),
        found,
    });
}

/// Finds what hides the categories from the relation walk: `TABLE category`, and
/// `ts_stat`, which runs the SQL text it is given.
struct HiddenCategory;

impl sqlparser::ast::Visitor for HiddenCategory {
    type Break = ();

    fn pre_visit_query(&mut self, query: &Query) -> ControlFlow<()> {
        fn table_names_it(body: &SetExpr) -> bool {
            match body {
                SetExpr::Table(table) => table
                    .table_name
                    .as_deref()
                    .is_some_and(|name| name.trim_matches('"').eq_ignore_ascii_case(CATEGORY)),
                SetExpr::SetOperation { left, right, .. } => {
                    table_names_it(left) || table_names_it(right)
                }
                _ => false,
            }
        }
        if table_names_it(&query.body) {
            return ControlFlow::Break(());
        }
        ControlFlow::Continue(())
    }

    fn pre_visit_relation(&mut self, relation: &ObjectName) -> ControlFlow<()> {
        if bare(relation).as_deref() == Some("ts_stat") {
            return ControlFlow::Break(());
        }
        ControlFlow::Continue(())
    }

    fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
        match expr {
            Expr::Function(function) if bare(&function.name).as_deref() == Some("ts_stat") => {
                ControlFlow::Break(())
            }
            _ => ControlFlow::Continue(()),
        }
    }
}

/// `statement` with its `named` instances of the scoped tables (of `only`, when
/// given) scoped to `site`, printed.
fn rewrite(
    mut statement: Statement,
    site: Uuid,
    only: Option<&'static str>,
    named: usize,
) -> Result<Scoped, ScopeRefusal> {
    let mut rewriter = Rewriter {
        site_literal: site_literal(site)?,
        only,
        with: WithNames::default(),
        scoped: 0,
        stamped: Vec::new(),
    };
    if let ControlFlow::Break(refusal) = VisitMut::visit(&mut statement, &mut rewriter) {
        return Err(refusal);
    }
    if rewriter.scoped != named {
        return Err(ScopeRefusal::Uncovered {
            named,
            scoped: rewriter.scoped,
        });
    }
    rewriter.stamped.sort_unstable();
    rewriter.stamped.dedup();
    // The parser leaves the quotes out of some strings it prints, and what was
    // text is then code that nobody judged.
    let printed = statement.to_string();
    if !super::sql_guard::reads_as(&printed, &statement) {
        return Err(ScopeRefusal::PrintsDifferently);
    }
    Ok(Scoped::Rewritten {
        sql: printed,
        stamped: rewriter.stamped,
    })
}

/// The table a plugin reads the item types from, whatever its site reads.
const ITEM_TYPE: &str = "item_type";

/// `sql` with every read of `item_type` answered by the types `site` reads (its
/// own, else the catalogue's, and the main site's templates there), through the
/// database function `item_types_of`, which has the table's columns; `None` when
/// it names no such table. On the main site too: its own copy of a type is not
/// in the table.
///
/// # Errors
///
/// A [`ScopeRefusal`] when the statement cannot be read or written back.
pub fn read_types_of(sql: &str, site: Uuid) -> Result<Option<String>, ScopeRefusal> {
    if !sql.to_ascii_lowercase().contains(ITEM_TYPE) {
        return Ok(None);
    }
    let mut statement = Parser::parse_sql(&PostgreSqlDialect {}, sql)
        .map_err(|e| ScopeRefusal::Unparseable(e.to_string()))?
        .into_iter()
        .next()
        .ok_or(ScopeRefusal::Unsupported("no statement"))?;
    let mut types = TypesOfSite {
        site,
        with: WithNames::default(),
        replaced: false,
    };
    if let ControlFlow::Break(refusal) = VisitMut::visit(&mut statement, &mut types) {
        return Err(refusal);
    }
    if !types.replaced {
        return Ok(None);
    }
    let printed = statement.to_string();
    if !super::sql_guard::reads_as(&printed, &statement) {
        return Err(ScopeRefusal::PrintsDifferently);
    }
    Ok(Some(printed))
}

/// What stands for the table `item_type` where `site`'s types are read. The
/// site is a [`Uuid`], whose printed form is hex and hyphens.
fn types_of(site: Uuid) -> String {
    format!("item_types_of('{site}'::uuid) AS {ITEM_TYPE}")
}

/// What a structured select over `table` reads instead of it: `site`'s types
/// for the item types ([`read_types_of`]), `None` for any other table.
pub fn types_table(table: &str, site: Uuid) -> Option<String> {
    table
        .eq_ignore_ascii_case(ITEM_TYPE)
        .then(|| types_of(site))
}

/// The visitor of [`read_types_of`].
struct TypesOfSite {
    site: Uuid,
    with: WithNames,
    replaced: bool,
}

impl VisitorMut for TypesOfSite {
    type Break = ScopeRefusal;

    fn pre_visit_table_factor(&mut self, factor: &mut TableFactor) -> ControlFlow<Self::Break> {
        let TableFactor::Table {
            name, alias, args, ..
        } = factor
        else {
            return ControlFlow::Continue(());
        };
        if args.is_some() || bare(name).as_deref() != Some(ITEM_TYPE) || self.with.defines(name) {
            return ControlFlow::Continue(());
        }
        let alias = alias.take();
        let text = types_of(self.site);
        let read = Parser::new(&PostgreSqlDialect {})
            .try_with_sql(&text)
            .and_then(|mut parser| parser.parse_table_factor());
        *factor = match read {
            Ok(read) => read,
            Err(e) => return ControlFlow::Break(ScopeRefusal::Unparseable(e.to_string())),
        };
        if let (TableFactor::Table { alias: named, .. }, Some(alias)) = (factor, alias) {
            *named = Some(alias);
        }
        self.replaced = true;
        ControlFlow::Continue(())
    }

    fn pre_visit_query(&mut self, query: &mut Query) -> ControlFlow<Self::Break> {
        self.with.enter(query);
        ControlFlow::Continue(())
    }

    fn post_visit_query(&mut self, query: &mut Query) -> ControlFlow<Self::Break> {
        self.with.leave(query);
        ControlFlow::Continue(())
    }
}

/// Finds what hides a table from the relation walk: a `TABLE name` command,
/// and `ts_stat`, which runs the SQL text it is given.
struct TableFinder;

impl sqlparser::ast::Visitor for TableFinder {
    type Break = ();

    fn pre_visit_query(&mut self, query: &Query) -> ControlFlow<()> {
        match table_command(query) {
            Some(()) => ControlFlow::Break(()),
            None => ControlFlow::Continue(()),
        }
    }

    fn pre_visit_relation(&mut self, relation: &ObjectName) -> ControlFlow<()> {
        match bare(relation).as_deref() {
            Some(n) if READS_INTERNALLY.contains(&n) => ControlFlow::Break(()),
            _ => ControlFlow::Continue(()),
        }
    }

    fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
        match expr {
            Expr::Function(function)
                if bare(&function.name).is_some_and(|n| READS_INTERNALLY.contains(&n.as_str())) =>
            {
                ControlFlow::Break(())
            }
            _ => ControlFlow::Continue(()),
        }
    }
}

/// A `TABLE name` command anywhere in `query`'s body.
fn table_command(query: &Query) -> Option<()> {
    fn walk(body: &SetExpr) -> bool {
        match body {
            SetExpr::Table(_) => true,
            SetExpr::SetOperation { left, right, .. } => walk(left) || walk(right),
            _ => false,
        }
    }
    walk(&query.body).then_some(())
}

/// `'<site>'::uuid` as an expression. The site is a [`Uuid`], whose printed
/// form is hex and hyphens.
fn site_literal(site: Uuid) -> Result<Expr, ScopeRefusal> {
    let text = format!("'{site}'::uuid");
    Parser::new(&PostgreSqlDialect {})
        .try_with_sql(&text)
        .and_then(|mut parser| parser.parse_expr())
        .map_err(|e| ScopeRefusal::Unparseable(e.to_string()))
}

/// The rewriting visitor: scopes each `SELECT`, and the `INSERT`, `UPDATE` and
/// `DELETE` statements themselves.
struct Rewriter {
    site_literal: Expr,
    /// The one table to scope ([`scope_categories`]); every one that holds site
    /// rows when `None`.
    only: Option<&'static str>,
    /// The `WITH` queries that can be named where the walk is.
    with: WithNames,
    /// Scoped relation instances that received a predicate.
    scoped: usize,
    /// Trigger stamped tables written.
    stamped: Vec<&'static str>,
}

impl VisitorMut for Rewriter {
    type Break = ScopeRefusal;

    fn pre_visit_statement(&mut self, statement: &mut Statement) -> ControlFlow<Self::Break> {
        let result = match statement {
            Statement::Insert(insert) => self.insert(insert),
            Statement::Update(update) => self.update(update),
            Statement::Delete(delete) => self.delete(delete),
            _ => Ok(()),
        };
        into_flow(result)
    }

    fn pre_visit_query(&mut self, query: &mut Query) -> ControlFlow<Self::Break> {
        if table_command(query).is_some() {
            return ControlFlow::Break(ScopeRefusal::Unsupported("a TABLE command"));
        }
        self.with.enter(query);
        ControlFlow::Continue(())
    }

    fn post_visit_query(&mut self, query: &mut Query) -> ControlFlow<Self::Break> {
        self.with.leave(query);
        ControlFlow::Continue(())
    }

    fn pre_visit_select(&mut self, select: &mut Select) -> ControlFlow<Self::Break> {
        let mut predicates = Vec::new();
        for table in &mut select.from {
            if let Err(refusal) = self.table_with_joins(table, Use::Read, &mut predicates) {
                return ControlFlow::Break(refusal);
            }
        }
        and_into(&mut select.selection, predicates);
        ControlFlow::Continue(())
    }

    fn pre_visit_expr(&mut self, expr: &mut Expr) -> ControlFlow<Self::Break> {
        // `ts_stat` runs the SQL text it is given, which names its tables
        // where the parser cannot see them.
        if let Expr::Function(function) = expr
            && bare(&function.name).is_some_and(|name| name == "ts_stat")
        {
            return ControlFlow::Break(ScopeRefusal::Unsupported("a function that runs SQL text"));
        }
        ControlFlow::Continue(())
    }
}

/// `Continue` for `Ok`, `Break` for a refusal.
fn into_flow(result: Result<(), ScopeRefusal>) -> ControlFlow<ScopeRefusal> {
    match result {
        Ok(()) => ControlFlow::Continue(()),
        Err(refusal) => ControlFlow::Break(refusal),
    }
}

/// How a relation is used by the statement that names it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Use {
    Read,
    /// The target of an `UPDATE` or `DELETE`.
    Write,
}

impl Rewriter {
    /// Whether, and how, this rewrite scopes `table`.
    fn class(&self, table: &str) -> Option<Class> {
        match self.only {
            Some(only) if only != table => None,
            _ => class_of(table),
        }
    }

    /// The scoping predicate for one relation instance.
    fn predicate(
        &self,
        name: &ObjectName,
        alias: Option<&Ident>,
        class: Class,
        usage: Use,
    ) -> Result<Expr, ScopeRefusal> {
        let qualifier = match alias {
            Some(alias) => alias.clone(),
            None => name
                .0
                .last()
                .and_then(|part| part.as_ident())
                .cloned()
                .ok_or(ScopeRefusal::Unsupported("a relation with no name"))?,
        };
        let column = Expr::CompoundIdentifier(vec![qualifier, Ident::new(TENANT)]);
        let own = Expr::BinaryOp {
            left: Box::new(column.clone()),
            op: BinaryOperator::Eq,
            right: Box::new(self.site_literal.clone()),
        };
        Ok(match (class, usage) {
            (Class::Shared, Use::Read) => Expr::Nested(Box::new(Expr::BinaryOp {
                left: Box::new(own),
                op: BinaryOperator::Or,
                right: Box::new(Expr::IsNull(Box::new(column))),
            })),
            _ => own,
        })
    }

    /// Scope the relations of one `FROM` item and its joins. A predicate for
    /// a relation that is not on a nullable side goes to `predicates` (the
    /// caller's `WHERE`); one that is goes into its join's `ON`.
    fn table_with_joins(
        &mut self,
        table: &mut TableWithJoins,
        usage: Use,
        predicates: &mut Vec<Expr>,
    ) -> Result<(), ScopeRefusal> {
        // What is to the left of the join being looked at, not yet placed.
        let mut left = Vec::new();
        self.factor(&mut table.relation, usage, &mut left)?;
        for join in &mut table.joins {
            let mut right = Vec::new();
            self.factor(&mut join.relation, Use::Read, &mut right)?;
            match nullable_side(join) {
                Nullable::Neither => left.append(&mut right),
                Nullable::Right => place_in_on(join, right)?,
                Nullable::Left => {
                    place_in_on(join, std::mem::take(&mut left))?;
                    left.append(&mut right);
                }
                Nullable::Both => {
                    if !(left.is_empty() && right.is_empty()) {
                        return Err(ScopeRefusal::Unsupported(
                            "a FULL JOIN over a table that holds site rows",
                        ));
                    }
                }
                Nullable::Unknown => {
                    if !(left.is_empty() && right.is_empty()) {
                        return Err(ScopeRefusal::Unsupported(
                            "a join kind that cannot be scoped",
                        ));
                    }
                }
            }
        }
        predicates.append(&mut left);
        Ok(())
    }

    /// Scope one table factor. A derived table's own query is scoped by the
    /// visitor, on its own.
    fn factor(
        &mut self,
        factor: &mut TableFactor,
        usage: Use,
        predicates: &mut Vec<Expr>,
    ) -> Result<(), ScopeRefusal> {
        match factor {
            TableFactor::Table {
                name, alias, args, ..
            } => {
                let Some(table) = bare(name) else {
                    return Ok(());
                };
                // `ts_stat('SELECT ...')` runs SQL text, which names its tables
                // where the parser cannot see them.
                if args.is_some() && table == "ts_stat" {
                    return Err(ScopeRefusal::Unsupported("a function that runs SQL text"));
                }
                if usage == Use::Read && self.with.defines(name) {
                    return Ok(());
                }
                let Some(class) = self.class(&table) else {
                    return Ok(());
                };
                if args.is_some() {
                    return Err(ScopeRefusal::Unsupported("a table used as a function"));
                }
                if usage == Use::Write {
                    self.written(&table)?;
                }
                if alias.as_ref().is_some_and(|a| !a.columns.is_empty()) {
                    return Err(ScopeRefusal::Unsupported(
                        "a column alias list on a table that holds site rows",
                    ));
                }
                let alias = alias.as_ref().map(|alias| &alias.name);
                predicates.push(self.predicate(name, alias, class, usage)?);
                self.scoped += 1;
                Ok(())
            }
            TableFactor::NestedJoin {
                table_with_joins,
                alias,
            } => {
                let before = self.scoped;
                self.table_with_joins(table_with_joins, usage, predicates)?;
                if alias.is_some() && self.scoped != before {
                    // The alias hides the inner names the predicates use.
                    return Err(ScopeRefusal::Unsupported(
                        "an aliased join over a table that holds site rows",
                    ));
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// Note a write to `table`: refused when only the kernel writes it (on a
    /// site),
    /// remembered when a trigger stamps its rows.
    fn written(&mut self, table: &str) -> Result<(), ScopeRefusal> {
        if KERNEL_WRITTEN_TABLES.contains(&table) || READ_ONLY_ON_A_SITE.contains(&table) {
            return Err(ScopeRefusal::Unsupported("a table only the kernel writes"));
        }
        if let Some(stamped) = PLUGIN_SITE_TABLES.iter().find(|name| **name == table) {
            self.stamped.push(stamped);
        }
        Ok(())
    }

    fn update(&mut self, update: &mut Update) -> Result<(), ScopeRefusal> {
        let mut predicates = Vec::new();
        let target_scoped = matches!(
            &update.table.relation,
            TableFactor::Table { name, .. } if bare(name).is_some_and(|n| self.class(&n).is_some())
        );
        self.table_with_joins(&mut update.table, Use::Write, &mut predicates)?;
        if let Some(UpdateTableFromKind::BeforeSet(from) | UpdateTableFromKind::AfterSet(from)) =
            &mut update.from
        {
            for table in from {
                self.table_with_joins(table, Use::Read, &mut predicates)?;
            }
        }
        if target_scoped && sets_tenant(update.assignments.iter().map(|a| &a.target)) {
            return Err(ScopeRefusal::SetsTenant);
        }
        and_into(&mut update.selection, predicates);
        Ok(())
    }

    fn delete(&mut self, delete: &mut Delete) -> Result<(), ScopeRefusal> {
        if !delete.tables.is_empty() {
            return Err(ScopeRefusal::Unsupported("a multi table DELETE"));
        }
        let mut predicates = Vec::new();
        let (FromTable::WithFromKeyword(from) | FromTable::WithoutKeyword(from)) = &mut delete.from;
        for table in from {
            self.table_with_joins(table, Use::Write, &mut predicates)?;
        }
        for table in delete.using.iter_mut().flatten() {
            self.table_with_joins(table, Use::Read, &mut predicates)?;
        }
        and_into(&mut delete.selection, predicates);
        Ok(())
    }

    fn insert(&mut self, insert: &mut Insert) -> Result<(), ScopeRefusal> {
        let TableObject::TableName(name) = &insert.table else {
            return Ok(());
        };
        let Some(table) = bare(name) else {
            return Ok(());
        };
        if self.class(&table).is_none() {
            return Ok(());
        }
        self.written(&table)?;
        if !insert.assignments.is_empty() {
            return Err(ScopeRefusal::Unsupported("INSERT ... SET"));
        }
        if insert.columns.is_empty() {
            return Err(ScopeRefusal::Unsupported("an INSERT with no column list"));
        }
        let Some(source) = insert.source.as_mut() else {
            return Err(ScopeRefusal::Unsupported("an INSERT with no source rows"));
        };

        let at = insert
            .columns
            .iter()
            .position(|column| bare(column).is_some_and(|c| c == TENANT));
        if at.is_some() {
            tracing::warn!(
                table = table.as_str(),
                "plugin raw INSERT named tenant_id of a table that is the site's: overridden"
            );
        }
        match source.body.as_mut() {
            SetExpr::Values(Values { rows, .. }) => {
                for row in rows {
                    set_or_push(&mut row.content, at, self.site_literal.clone())?;
                }
            }
            SetExpr::Select(select) => {
                if select.projection.iter().any(|item| {
                    !matches!(
                        item,
                        SelectItem::UnnamedExpr(_) | SelectItem::ExprWithAlias { .. }
                    )
                }) {
                    return Err(ScopeRefusal::Unsupported(
                        "INSERT ... SELECT with a wildcard",
                    ));
                }
                let site = SelectItem::UnnamedExpr(self.site_literal.clone());
                match at {
                    Some(at) if at < select.projection.len() => select.projection[at] = site,
                    Some(_) => {
                        return Err(ScopeRefusal::Unsupported("INSERT ... SELECT column count"));
                    }
                    None => select.projection.push(site),
                }
            }
            _ => {
                return Err(ScopeRefusal::Unsupported(
                    "an INSERT source that is not VALUES or a plain SELECT",
                ));
            }
        }
        if at.is_none() {
            insert
                .columns
                .push(ObjectName::from(vec![Ident::new(TENANT)]));
        }

        match insert.on.as_mut() {
            None => {}
            Some(OnInsert::OnConflict(conflict)) => {
                match conflict.conflict_target.as_mut() {
                    Some(ConflictTarget::Columns(columns)) => {
                        // A trigger stamped table is keyed by its item (a primary
                        // key, which stays as it is, and which no two sites share),
                        // so its target names one site's row already; the stamp
                        // check after the write catches a row of another site.
                        let keyed_by_item = PLUGIN_SITE_TABLES.contains(&table.as_str());
                        if !keyed_by_item
                            && !columns.iter().any(|c| c.value.eq_ignore_ascii_case(TENANT))
                        {
                            columns.push(Ident::new(TENANT));
                        }
                    }
                    Some(ConflictTarget::OnConstraint(_)) => {
                        return Err(ScopeRefusal::Unsupported("ON CONFLICT ON CONSTRAINT"));
                    }
                    None => {
                        return Err(ScopeRefusal::Unsupported("ON CONFLICT with no target"));
                    }
                }
                if let OnConflictAction::DoUpdate(update) = &conflict.action
                    && moves_item(&table, update.assignments.iter().map(|a| &a.target))
                {
                    return Err(ScopeRefusal::Unsupported(
                        "ON CONFLICT DO UPDATE that moves a trigger stamped row to another item",
                    ));
                }
                if let OnConflictAction::DoUpdate(update) = &conflict.action
                    && sets_tenant(update.assignments.iter().map(|a| &a.target))
                {
                    return Err(ScopeRefusal::SetsTenant);
                }
            }
            Some(_) => {
                return Err(ScopeRefusal::Unsupported("ON DUPLICATE KEY UPDATE"));
            }
        }
        self.scoped += 1;
        Ok(())
    }
}

/// Set the value at `at` to `site`, or add it as a last value.
fn set_or_push(row: &mut Vec<Expr>, at: Option<usize>, site: Expr) -> Result<(), ScopeRefusal> {
    match at {
        Some(at) if at < row.len() => row[at] = site,
        Some(_) => return Err(ScopeRefusal::Unsupported("INSERT row width")),
        None => row.push(site),
    }
    Ok(())
}

/// Whether `table` is trigger stamped and `targets` assign its `item_id`: the
/// trigger would stamp the existing row with the new item's site.
fn moves_item<'a>(
    table: &str,
    targets: impl Iterator<Item = &'a sqlparser::ast::AssignmentTarget>,
) -> bool {
    use sqlparser::ast::AssignmentTarget;
    let mut targets = targets;
    PLUGIN_SITE_TABLES.contains(&table)
        && targets.any(|target| match target {
            AssignmentTarget::ColumnName(name) => bare(name).is_some_and(|n| n == "item_id"),
            AssignmentTarget::Tuple(names) => names
                .iter()
                .any(|n| bare(n).is_some_and(|n| n == "item_id")),
        })
}

/// Whether any of `targets` is the `tenant_id` column.
fn sets_tenant<'a>(targets: impl Iterator<Item = &'a sqlparser::ast::AssignmentTarget>) -> bool {
    use sqlparser::ast::AssignmentTarget;
    let mut targets = targets;
    targets.any(|target| match target {
        AssignmentTarget::ColumnName(name) => bare(name).is_some_and(|n| n == TENANT),
        AssignmentTarget::Tuple(names) => {
            names.iter().any(|n| bare(n).is_some_and(|n| n == TENANT))
        }
    })
}

/// `selection AND predicates...`, the existing condition parenthesized.
fn and_into(selection: &mut Option<Expr>, predicates: Vec<Expr>) {
    let Some(first) = predicates.into_iter().reduce(and) else {
        return;
    };
    *selection = Some(match selection.take() {
        Some(existing) => and(first, Expr::Nested(Box::new(existing))),
        None => first,
    });
}

fn and(left: Expr, right: Expr) -> Expr {
    Expr::BinaryOp {
        left: Box::new(left),
        op: BinaryOperator::And,
        right: Box::new(right),
    }
}

/// Which side of a join may be null-extended.
enum Nullable {
    Neither,
    Left,
    Right,
    Both,
    Unknown,
}

fn nullable_side(join: &Join) -> Nullable {
    match join.join_operator {
        JoinOperator::Join(_) | JoinOperator::Inner(_) | JoinOperator::CrossJoin(_) => {
            Nullable::Neither
        }
        JoinOperator::Left(_) | JoinOperator::LeftOuter(_) => Nullable::Right,
        JoinOperator::Right(_) | JoinOperator::RightOuter(_) => Nullable::Left,
        JoinOperator::FullOuter(_) => Nullable::Both,
        _ => Nullable::Unknown,
    }
}

/// Put `predicates` in the `ON` of an outer `join`.
fn place_in_on(join: &mut Join, predicates: Vec<Expr>) -> Result<(), ScopeRefusal> {
    if predicates.is_empty() {
        return Ok(());
    }
    let (JoinOperator::Left(constraint)
    | JoinOperator::LeftOuter(constraint)
    | JoinOperator::Right(constraint)
    | JoinOperator::RightOuter(constraint)) = &mut join.join_operator
    else {
        return Err(ScopeRefusal::Unsupported(
            "a join kind that cannot be scoped",
        ));
    };
    match constraint {
        JoinConstraint::On(on) => {
            let existing = std::mem::replace(on, Expr::Value(sqlparser::ast::Value::Null.into()));
            // One at a time: `a AND (b AND c)` prints without the brackets it
            // has no node for, and would not read back as itself.
            *on = predicates
                .into_iter()
                .fold(Expr::Nested(Box::new(existing)), and);
            Ok(())
        }
        _ => Err(ScopeRefusal::Unsupported(
            "an outer join with USING or NATURAL over a table that holds site rows",
        )),
    }
}

#[cfg(test)]
#[path = "sql_scope_tests.rs"]
mod tests;
