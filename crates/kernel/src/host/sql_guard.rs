//! The raw-SQL guard: what `query-raw` and `execute-raw` will carry.
//!
//! Raw SQL used to be judged by its first keyword. Two things follow from that
//! and both were reachable. A statement can be a read at the front and a write
//! inside — `WITH x AS (DELETE FROM t RETURNING *) SELECT * FROM x` begins with
//! `WITH`, so it read as read-only — and the first keyword is only the first
//! keyword if you skip comments the way the server does. PostgreSQL nests block
//! comments; the old scanner stopped at the first `*/`, so in
//! `/* /* */ SELECT 1 */ DROP TABLE t` it saw `SELECT` where the server saw
//! `DROP TABLE`.
//!
//! So the statement is parsed, with the PostgreSQL dialect, and judged as a
//! tree. Anything that does not parse is refused: an unparseable statement is
//! one whose meaning this module cannot vouch for, and the server would be the
//! only other thing that decides.
//!
//! This is one of two controls on `query-raw` and the weaker of them. The
//! stronger one is the transaction it runs in, which the database opens
//! `READ ONLY`, so a write the parser somehow blessed still cannot land. Raw
//! SQL remains a declared trust grant: a plugin that holds `raw_sql = true` can
//! read any table this guard does not protect, and the per-plugin database role
//! stays the stronger answer after 1.0.
//!
//! # Tables
//!
//! Every relation a statement names is put to the calling plugin's
//! [`DbPolicy`], as a read or as the target of a write: the kernel's tables are
//! closed to plugins, apart from the single tables that policy lists for this
//! one. A name that is one of the statement's own CTEs is not a table, by
//! PostgreSQL's rules for where a CTE's name is visible, so a CTE called
//! `item` neither trips the check nor hides a real `item` beside it.

use std::ops::ControlFlow;

use sqlparser::ast::{
    Expr, FromTable, Ident, ObjectName, Query, Select, SetExpr, Statement, TableFactor,
    TableObject, TableWithJoins, Visit, Visitor,
};
use sqlparser::dialect::PostgreSqlDialect;
use sqlparser::parser::Parser;

use crate::plugin::DbPolicy;
use crate::plugin::db_policy::{TableAccess, is_protected_table};

/// Why a raw-SQL statement was refused. Rendered into the host log; the ABI
/// code the caller sees is unchanged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RawSqlReject {
    /// The statement does not parse as PostgreSQL.
    Unparseable(String),
    /// Not exactly one statement (including a stray semicolon).
    NotOneStatement,
    /// `query-raw` was given something that is not a read.
    NotAQuery,
    /// `execute-raw` was given something that is not one INSERT, UPDATE or DELETE.
    NotARowChange,
    /// A data-modifying statement inside a `query-raw` tree (a writable CTE).
    WriteInsideQuery,
    /// `SELECT ... INTO`, which creates a table.
    SelectInto,
    /// A row-locking clause (`FOR UPDATE` and its relatives).
    RowLock,
    /// The statement names a protected table.
    ProtectedTable(String),
    /// The statement reads or writes a kernel table, or a name the server
    /// keeps for itself, that is closed to the calling plugin.
    ClosedTable(String, TableAccess),
    /// The statement says `ONLY`, which hides the table it names from the
    /// parser.
    Only,
    /// The statement calls a function on the denylist.
    DeniedFunction(String),
}

impl std::fmt::Display for RawSqlReject {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unparseable(e) => write!(f, "raw SQL does not parse: {e}"),
            Self::NotOneStatement => write!(f, "raw SQL must be exactly one statement"),
            Self::NotAQuery => write!(f, "query-raw takes a read, and this is not one"),
            Self::NotARowChange => {
                write!(f, "execute-raw takes one INSERT, UPDATE or DELETE")
            }
            Self::WriteInsideQuery => {
                write!(f, "query-raw statement contains a data-modifying statement")
            }
            Self::SelectInto => write!(f, "SELECT ... INTO creates a table"),
            Self::RowLock => write!(f, "row-locking clauses are not allowed in query-raw"),
            Self::ProtectedTable(t) => write!(f, "raw SQL names the protected table {t}"),
            Self::ClosedTable(t, access) => {
                write!(
                    f,
                    "raw SQL {access} the kernel table {t}, which is closed to this plugin"
                )
            }
            Self::Only => f.write_str("raw SQL may not name a table with ONLY"),
            Self::DeniedFunction(n) => write!(f, "raw SQL calls the denied function {n}"),
        }
    }
}

/// Parse to exactly one statement, or say why not.
fn parse_one(sql: &str) -> Result<Statement, RawSqlReject> {
    let mut statements = Parser::parse_sql(&PostgreSqlDialect {}, sql)
        .map_err(|e| RawSqlReject::Unparseable(e.to_string()))?;
    if statements.len() != 1 {
        return Err(RawSqlReject::NotOneStatement);
    }
    Ok(statements.remove(0))
}

/// What `query-raw` will carry: one read, with no write anywhere inside it,
/// of tables `policy` opens to its plugin.
pub fn check_query_raw(sql: &str, policy: &DbPolicy) -> Result<(), RawSqlReject> {
    let statement = parse_one(sql)?;
    if !matches!(statement, Statement::Query(_)) {
        return Err(RawSqlReject::NotAQuery);
    }
    walk(&statement, Mode::Read, &[], policy)
}

/// Every table `sql` names, bare and lowercased (as the guard sees them), or
/// none if it does not parse. Used after a plugin write to tell the servers'
/// caches which tables changed; a table only read in the statement is named
/// too, which costs at most an extra cache clear.
pub fn relations(sql: &str) -> Vec<String> {
    let Ok(statement) = parse_one(sql) else {
        return Vec::new();
    };
    let mut names = Vec::new();
    let _ = sqlparser::ast::visit_relations(&statement, |relation| {
        if let Some(name) = last_ident(relation) {
            names.push(name);
        }
        ControlFlow::<()>::Continue(())
    });
    names
}

/// What `execute-raw` will carry: one INSERT, UPDATE or DELETE and nothing
/// else, that writes and reads tables `policy` opens to its plugin.
pub fn check_execute_raw(sql: &str, policy: &DbPolicy) -> Result<(), RawSqlReject> {
    let statement = parse_one(sql)?;
    let targets = write_targets(&statement).ok_or(RawSqlReject::NotARowChange)?;
    walk(&statement, Mode::Write, &targets, policy)
}

/// The tables an INSERT, UPDATE or DELETE writes; `None` for any other
/// statement, and for a shape of these three that PostgreSQL does not have, so
/// that no target goes unnamed.
fn write_targets(statement: &Statement) -> Option<Vec<&ObjectName>> {
    fn target(table: &TableWithJoins) -> Option<&ObjectName> {
        match &table.relation {
            TableFactor::Table {
                name, args: None, ..
            } if table.joins.is_empty() => Some(name),
            _ => None,
        }
    }
    match statement {
        Statement::Insert(insert) => match &insert.table {
            TableObject::TableName(name) => Some(vec![name]),
            _ => None,
        },
        Statement::Update(update) => Some(vec![target(&update.table)?]),
        Statement::Delete(delete) if delete.tables.is_empty() => {
            let (FromTable::WithFromKeyword(from) | FromTable::WithoutKeyword(from)) = &delete.from;
            from.iter().map(target).collect()
        }
        _ => None,
    }
}

/// Which path is asking. A write inside the tree is the defect on the read path
/// and the whole point on the write path, and nothing else differs.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Read,
    Write,
}

/// Walk the parsed statement for tables closed to the plugin, denied functions
/// and, on the read path, anything that writes.
fn walk(
    statement: &Statement,
    mode: Mode,
    targets: &[&ObjectName],
    policy: &DbPolicy,
) -> Result<(), RawSqlReject> {
    let mut guard = Guard {
        mode,
        depth: 0,
        targets,
        policy,
        ctes: Vec::new(),
    };
    match statement.visit(&mut guard) {
        ControlFlow::Continue(()) => Ok(()),
        ControlFlow::Break(reject) => Err(reject),
    }
}

struct Guard<'a> {
    mode: Mode,
    /// How many statements deep the walk is. The outermost statement is the one
    /// the caller sent and has already been matched; a statement found below it
    /// is a data-modifying CTE or nothing good.
    depth: usize,
    /// The names, in the statement itself, of the tables it writes.
    targets: &'a [&'a ObjectName],
    policy: &'a DbPolicy,
    /// One entry for each query the walk is inside, outermost first.
    ctes: Vec<Ctes>,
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

impl Guard<'_> {
    /// Whether `relation` is a CTE of a query the walk is inside: a name with
    /// no schema that is visible here.
    fn is_cte(&self, relation: &ObjectName) -> bool {
        let [part] = relation.0.as_slice() else {
            return false;
        };
        let Some(name) = part.as_ident().map(folded) else {
            return false;
        };
        self.ctes
            .iter()
            .any(|query| query.named[..query.visible].iter().any(|(n, _)| *n == name))
    }

    /// The position of `query` among the CTEs of the query it stands in.
    fn cte_position(&self, query: &Query) -> Option<usize> {
        self.ctes
            .last()
            .filter(|outer| !outer.recursive)?
            .named
            .iter()
            .position(|(_, body)| std::ptr::eq(*body, query))
    }

    /// Whether the plugin may use the table called `name` (as `spelled`, with
    /// its schema) as `access`.
    fn check(&self, name: String, spelled: &str, access: TableAccess) -> ControlFlow<RawSqlReject> {
        if is_protected_table(&name) {
            return ControlFlow::Break(RawSqlReject::ProtectedTable(name));
        }
        if self.policy.is_closed(spelled, access) {
            return ControlFlow::Break(RawSqlReject::ClosedTable(name, access));
        }
        ControlFlow::Continue(())
    }

    /// The `TABLE name` commands in `body`, which the walk does not report as
    /// relations. The parser drops the quoting of the name, so it cannot be
    /// matched with a CTE and is always taken for a table.
    fn check_table_commands(&self, body: &SetExpr) -> ControlFlow<RawSqlReject> {
        match body {
            SetExpr::Table(table) => {
                let name = table.table_name.clone().unwrap_or_default();
                let spelled = match &table.schema_name {
                    Some(schema) => format!("{schema}.{name}"),
                    None => name.clone(),
                };
                self.check(name.to_ascii_lowercase(), &spelled, TableAccess::Read)
            }
            SetExpr::SetOperation { left, right, .. } => {
                self.check_table_commands(left)?;
                self.check_table_commands(right)
            }
            _ => ControlFlow::Continue(()),
        }
    }
}

impl Visitor for Guard<'_> {
    type Break = RawSqlReject;

    fn pre_visit_statement(&mut self, statement: &Statement) -> ControlFlow<Self::Break> {
        self.depth += 1;
        // The outermost statement was matched by the caller.
        if self.depth == 1 {
            return ControlFlow::Continue(());
        }
        // Anything nested is a statement smuggled into a query position: a
        // writable CTE on the read path, and on the write path a second
        // statement where exactly one was allowed.
        match statement {
            Statement::Query(_) => ControlFlow::Continue(()),
            _ => ControlFlow::Break(match self.mode {
                Mode::Read => RawSqlReject::WriteInsideQuery,
                Mode::Write => RawSqlReject::NotARowChange,
            }),
        }
    }

    fn post_visit_statement(&mut self, _statement: &Statement) -> ControlFlow<Self::Break> {
        self.depth = self.depth.saturating_sub(1);
        ControlFlow::Continue(())
    }

    fn pre_visit_query(&mut self, query: &Query) -> ControlFlow<Self::Break> {
        // `FOR UPDATE` takes a row lock, which is a write in every sense that
        // matters here and is refused by a read-only transaction anyway.
        if self.mode == Mode::Read && !query.locks.is_empty() {
            return ControlFlow::Break(RawSqlReject::RowLock);
        }
        // A CTE's own query sees the ones before it.
        if let Some(at) = self.cte_position(query)
            && let Some(outer) = self.ctes.last_mut()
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
        self.ctes.push(own);
        self.check_table_commands(&query.body)
    }

    fn post_visit_query(&mut self, query: &Query) -> ControlFlow<Self::Break> {
        self.ctes.pop();
        // Past a CTE's own query, it is visible to what follows.
        if let Some(at) = self.cte_position(query)
            && let Some(outer) = self.ctes.last_mut()
        {
            outer.visible = at + 1;
        }
        ControlFlow::Continue(())
    }

    fn pre_visit_select(&mut self, select: &Select) -> ControlFlow<Self::Break> {
        if select.into.is_some() {
            return ControlFlow::Break(RawSqlReject::SelectInto);
        }
        ControlFlow::Continue(())
    }

    fn pre_visit_relation(&mut self, relation: &ObjectName) -> ControlFlow<Self::Break> {
        // `ONLY` is PostgreSQL's keyword for a table without the ones that
        // inherit from it. The parser takes it for the table's name, and the
        // table for its alias, so the table that is read would go unnamed. The
        // word is reserved: no relation is called that without quotes.
        if let [part] = relation.0.as_slice()
            && let Some(ident) = part.as_ident()
            && ident.quote_style.is_none()
            && ident.value.eq_ignore_ascii_case("only")
        {
            return ControlFlow::Break(RawSqlReject::Only);
        }
        let Some(name) = last_ident(relation) else {
            return ControlFlow::Continue(());
        };
        let written = self.targets.iter().any(|t| std::ptr::eq(*t, relation));
        if !written && self.is_cte(relation) {
            return ControlFlow::Continue(());
        }
        let access = if written {
            TableAccess::Write
        } else {
            TableAccess::Read
        };
        self.check(name, &relation.to_string(), access)
    }

    fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<Self::Break> {
        if let Expr::Function(function) = expr
            && let Some(name) = last_ident(&function.name)
            && is_denied_function(&name)
        {
            return ControlFlow::Break(RawSqlReject::DeniedFunction(name));
        }
        ControlFlow::Continue(())
    }
}

/// The bare name an `ObjectName` ends in, lowercased and unquoted — the schema
/// qualifier dropped, because `public.users` and `users` are the same table.
fn last_ident(name: &ObjectName) -> Option<String> {
    name.0
        .last()?
        .as_ident()
        .map(|ident| ident.value.to_ascii_lowercase())
}

/// Functions a plugin may not call through raw SQL: the ones that change the
/// session the kernel's own queries then run in, reach the server's files, run
/// SQL text of their own, or take a table by name and read it for you.
///
/// `pg_sleep` is deliberately absent — a plugin is allowed to be slow, and the
/// queue worker's timeout test depends on it.
fn is_denied_function(name: &str) -> bool {
    // `set_config('search_path', ..., false)` outlives the transaction on a
    // pooled connection, which is the whole trick.
    if name == "set_config" {
        return true;
    }

    // Session-level advisory locks are held past the call and can wedge the
    // pool. The `_xact_` variants end with the transaction, so they are fine.
    if (name.starts_with("pg_advisory") || name.starts_with("pg_try_advisory"))
        && !name.contains("_xact_")
    {
        return true;
    }

    // Outbound SQL (`dblink`), large objects (`lo_*`, which read and write
    // server files), and the file and log readers.
    if name.starts_with("dblink") || name.starts_with("lo_") || name.starts_with("pg_ls_") {
        return true;
    }

    // The `*_to_xml` families take a table or a query by name and return its
    // contents, which walks straight around the relation check above.
    if name.ends_with("_to_xml")
        || name.ends_with("_to_xmlschema")
        || name.ends_with("_to_xml_and_xmlschema")
    {
        return true;
    }

    matches!(
        name,
        "pg_read_file"
            | "pg_read_binary_file"
            | "pg_stat_file"
            | "pg_terminate_backend"
            | "pg_cancel_backend"
            | "pg_reload_conf"
            | "pg_rotate_logfile"
    )
}
