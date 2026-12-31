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
//!
//! # Functions
//!
//! A statement may call the functions on one list and no others
//! ([`super::sql_functions`]).
//!
//! # Where the parser and PostgreSQL disagree
//!
//! The verdict is on the parser's tree, and PostgreSQL runs the text. Where the
//! two read a statement differently, a table can stand where this module never
//! sees it, so every such place that is known is refused rather than judged:
//! text the parser leaves over, a reserved word it takes for a name
//! (`RESERVED`), and strings, quoted names and comments that the two end in
//! different places (`sql_text`).

use std::ops::ControlFlow;

use sqlparser::ast::{
    Expr, FromTable, FunctionArguments, Ident, ObjectName, Query, Select, SetExpr, Statement,
    TableFactor, TableObject, TableWithJoins, Visit, Visitor,
};
use sqlparser::dialect::PostgreSqlDialect;
use sqlparser::parser::Parser;
use sqlparser::tokenizer::{Token, Tokenizer};

use super::sql_scope::ScopeRefusal;
use super::{sql_functions, sql_text};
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
    /// The statement has a shape the parser reads differently from PostgreSQL,
    /// so what it names cannot be known.
    Ambiguous(String),
    /// The statement calls a function that is not one raw SQL may call.
    DeniedFunction(String),
    /// The statement has a name after a value and a dot, which PostgreSQL can
    /// read as the call of a function.
    FieldCall(String),
    /// The same after the alias of a function in `FROM`: the alias, the name.
    AliasFieldCall(String, String),
    /// The statement has a name for which PostgreSQL would call a function
    /// that is not its own.
    OtherFunction(String),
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
            Self::Ambiguous(what) => write!(f, "raw SQL may not use {what}"),
            Self::DeniedFunction(n) => write!(
                f,
                "raw SQL calls the function {n}, which is not one a plugin may call; \
                 docs/plugin-capabilities.md lists those"
            ),
            Self::FieldCall(n) => write!(
                f,
                "raw SQL has {n} after a value in brackets, where PostgreSQL can read it as a \
                 call of a function of that name; select a table's column as table.{n}, or \
                 the whole value and read {n} in the plugin; see docs/plugin-capabilities.md"
            ),
            Self::OtherFunction(n) => write!(
                f,
                "raw SQL has {n}, and this database has a function of that name that is not \
                 PostgreSQL's own and could be called for it; write pg_catalog.{n}(...) for \
                 PostgreSQL's, or give the column another name; see \
                 docs/plugin-capabilities.md"
            ),
            Self::AliasFieldCall(alias, n) => write!(
                f,
                "raw SQL has {alias}.{n}, which PostgreSQL can read as a call of the function \
                 {n}, because {alias} is a function in FROM; name its columns, as in \
                 AS {alias}({n}), and use the alias {alias} nowhere else in the statement; \
                 see docs/plugin-capabilities.md"
            ),
        }
    }
}

/// The words PostgreSQL reserves, which name no column, function or table unless
/// they are quoted, less the ones that are values or calls of their own
/// (`current_date`, `default`, `null`, `user`) and `array`.
///
/// The parser takes some of them for a name: in `SELECT pass OR FROM users`,
/// which PostgreSQL reads as a column labelled `or` of the table `users`, it
/// sees `pass OR "from"` with the alias `users`, and no table at all. Sorted.
const RESERVED: &[&str] = &[
    "all",
    "analyse",
    "analyze",
    "and",
    "any",
    "as",
    "asc",
    "asymmetric",
    "authorization",
    "binary",
    "both",
    "case",
    "cast",
    "check",
    "collate",
    "collation",
    "column",
    "concurrently",
    "constraint",
    "create",
    "cross",
    "deferrable",
    "desc",
    "distinct",
    "do",
    "else",
    "end",
    "except",
    "fetch",
    "for",
    "foreign",
    "freeze",
    "from",
    "full",
    "grant",
    "group",
    "having",
    "ilike",
    "in",
    "initially",
    "inner",
    "intersect",
    "into",
    "is",
    "isnull",
    "join",
    "lateral",
    "leading",
    "left",
    "like",
    "limit",
    "natural",
    "not",
    "notnull",
    "offset",
    "on",
    "only",
    "or",
    "order",
    "outer",
    "overlaps",
    "placing",
    "primary",
    "references",
    "returning",
    "right",
    "select",
    "similar",
    "some",
    "symmetric",
    "table",
    "tablesample",
    "then",
    "to",
    "trailing",
    "union",
    "unique",
    "using",
    "variadic",
    "verbose",
    "when",
    "where",
    "window",
    "with",
];

/// The reserved words PostgreSQL also lets a function be called.
const RESERVED_FUNCTIONS: &[&str] = &["left", "right"];

/// The reserved words that come before a table. One of these without quotes is
/// refused wherever the parser took it for a name, a label after `AS`
/// included: a table is named behind it, or the author can quote it.
const INTRODUCES_A_TABLE: &[&str] = &["from", "into", "join", "only", "table", "using"];

/// The word, when `ident` is a reserved one without quotes.
fn reserved(ident: &Ident) -> Option<String> {
    let word = ident.value.to_ascii_lowercase();
    (ident.quote_style.is_none() && RESERVED.binary_search(&word.as_str()).is_ok()).then_some(word)
}

/// Refuse `word` standing where only a name can.
fn not_a_name(word: &str) -> ControlFlow<RawSqlReject> {
    ControlFlow::Break(RawSqlReject::Ambiguous(format!(
        "the reserved word {} as a name; quote it if it is one",
        word.to_ascii_uppercase()
    )))
}

/// Parse to exactly one statement, or say why not.
///
/// Not `Parser::parse_sql`, which stops without an error at the word `END`:
/// PostgreSQL reads `SELECT 1 END, name FROM users` to its end, so this does.
fn parse_one(sql: &str) -> Result<Statement, RawSqlReject> {
    let dialect = PostgreSqlDialect {};
    let tokens = Tokenizer::new(&dialect, sql)
        .tokenize_with_location()
        .map_err(|e| RawSqlReject::Unparseable(e.to_string()))?;
    sql_text::check(sql, &tokens).map_err(|what| RawSqlReject::Ambiguous(what.to_string()))?;
    let mut parser = Parser::new(&dialect).with_tokens_with_locations(tokens);
    let statement = parser
        .parse_statement()
        .map_err(|e| RawSqlReject::Unparseable(e.to_string()))?;
    while parser.consume_token(&Token::SemiColon) {}
    match parser.peek_token().token {
        Token::EOF => Ok(statement),
        _ => Err(RawSqlReject::NotOneStatement),
    }
}

/// Whether `sql` reads as exactly `statement`.
pub(super) fn reads_as(sql: &str, statement: &Statement) -> bool {
    parse_one(sql).is_ok_and(|read| read == *statement)
}

/// What `query-raw` will carry: one read, with no write anywhere inside it,
/// of tables `policy` opens to its plugin.
pub fn check_query_raw(sql: &str, policy: &DbPolicy) -> Result<(), RawSqlReject> {
    let statement = parse_one(sql)?;
    if !matches!(statement, Statement::Query(_)) {
        return Err(RawSqlReject::NotAQuery);
    }
    walk(sql, &statement, Mode::Read, &[], policy)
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

/// The table whose tags are items since BG11 part 13.
const CATEGORY_TAG: &str = "category_tag";

/// A statement `sql` the guard has judged, with every read of a table
/// whose rows moved read from the view that holds them under its columns:
/// `category_tag` is read as `category_tag_rows`, the tag items and the
/// stages. A plugin that declared the table reads what it read before. The
/// statement as it is when it names none of them, or writes the table.
///
/// # Errors
///
/// A [`ScopeRefusal`] when the statement cannot be read or written back, and
/// for a `WITH` query named as the table: the guard takes a name for such a
/// query without asking the plugin's tables, so it must never become the view.
pub fn moved_relations(sql: &str) -> Result<std::borrow::Cow<'_, str>, ScopeRefusal> {
    /// Reads every table `category_tag` of a statement from its view, under
    /// the table's own name when it had no alias: a column the statement or
    /// the site's filter (`sql_scope`) qualifies with the table's name still
    /// names it.
    struct Moved(bool);
    impl sqlparser::ast::VisitorMut for Moved {
        type Break = ScopeRefusal;
        fn pre_visit_query(&mut self, query: &mut Query) -> ControlFlow<Self::Break> {
            let hidden = query.with.as_ref().is_some_and(|with| {
                with.cte_tables
                    .iter()
                    .any(|cte| cte.alias.name.value.eq_ignore_ascii_case(CATEGORY_TAG))
            });
            if hidden {
                return ControlFlow::Break(ScopeRefusal::Unsupported(
                    "a WITH query named as the tag table",
                ));
            }
            ControlFlow::Continue(())
        }

        fn pre_visit_table_factor(
            &mut self,
            factor: &mut sqlparser::ast::TableFactor,
        ) -> ControlFlow<Self::Break> {
            if let sqlparser::ast::TableFactor::Table { name, alias, .. } = factor
                && last_ident(name).as_deref() == Some(CATEGORY_TAG)
            {
                let own = name.0.last().and_then(|part| part.as_ident()).cloned();
                if alias.is_none()
                    && let Some(own) = own
                {
                    *alias = Some(sqlparser::ast::TableAlias {
                        explicit: true,
                        name: own,
                        columns: Vec::new(),
                        at: None,
                    });
                }
                *name = ObjectName::from(vec![sqlparser::ast::Ident::new("category_tag_rows")]);
                self.0 = true;
            }
            ControlFlow::Continue(())
        }
    }
    if !sql.to_ascii_lowercase().contains(CATEGORY_TAG) {
        return Ok(std::borrow::Cow::Borrowed(sql));
    }
    let mut statement = parse_one(sql)
        .map_err(|_| ScopeRefusal::Unparseable("the tag table's read".to_string()))?;
    // A write of the table itself is the table's: only the stages are there.
    let writes_it = write_targets(&statement).is_some_and(|targets| {
        targets
            .iter()
            .any(|target| last_ident(target).as_deref() == Some(CATEGORY_TAG))
    });
    if writes_it {
        return Ok(std::borrow::Cow::Borrowed(sql));
    }
    let mut moved = Moved(false);
    if let ControlFlow::Break(refusal) = sqlparser::ast::VisitMut::visit(&mut statement, &mut moved)
    {
        return Err(refusal);
    }
    if !moved.0 {
        return Ok(std::borrow::Cow::Borrowed(sql));
    }
    let printed = statement.to_string();
    if !reads_as(&printed, &statement) {
        return Err(ScopeRefusal::PrintsDifferently);
    }
    Ok(std::borrow::Cow::Owned(printed))
}

/// What `execute-raw` will carry: one INSERT, UPDATE or DELETE and nothing
/// else, that writes and reads tables `policy` opens to its plugin.
pub fn check_execute_raw(sql: &str, policy: &DbPolicy) -> Result<(), RawSqlReject> {
    let statement = parse_one(sql)?;
    let targets = write_targets(&statement).ok_or(RawSqlReject::NotARowChange)?;
    walk(sql, &statement, Mode::Write, &targets, policy)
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

/// Walk the parsed statement for tables closed to the plugin, functions that
/// are not listed and, on the read path, anything that writes; then its text,
/// for the calls the tree does not show.
fn walk(
    sql: &str,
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
        function: None,
        written: sql_functions::Written::default(),
    };
    if let Statement::Insert(insert) = statement
        && let TableObject::TableName(name) = &insert.table
    {
        let alias = insert.table_alias.as_ref().map(|alias| &alias.alias);
        if let Some(name) = alias.or_else(|| name.0.last()?.as_ident()) {
            guard.written.add_columns_behind(name);
        }
    }
    if let ControlFlow::Break(reject) = statement.visit(&mut guard) {
        return Err(reject);
    }
    sql_functions::check(sql, &guard.written, &sql_functions::others()).map_err(|refused| {
        match refused {
            sql_functions::Refused::Call(name) => RawSqlReject::DeniedFunction(name),
            sql_functions::Refused::Field(name) => RawSqlReject::FieldCall(name),
            sql_functions::Refused::AliasField { alias, name } => {
                RawSqlReject::AliasFieldCall(alias, name)
            }
            sql_functions::Refused::Other(name) => RawSqlReject::OtherFunction(name),
            sql_functions::Refused::Operator => {
                RawSqlReject::Ambiguous("OPERATOR(...); write the operator by itself".to_string())
            }
            sql_functions::Refused::CatalogType(name) => RawSqlReject::Ambiguous(format!(
                "the name {name}, which can be a type that reads the server's catalog"
            )),
        }
    })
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
    /// The name, in the statement itself, of the function the walk last found
    /// called where a table can stand (`FROM generate_series(1, 3)`).
    function: Option<*const ObjectName>,
    /// What the search for calls in the text needs to know of the tree.
    written: sql_functions::Written,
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
}

/// Refuse a call of `name` unless it is one raw SQL may make. `bare` is a
/// function with no parentheses.
fn check_function(name: &ObjectName, bare: bool) -> ControlFlow<RawSqlReject> {
    match sql_functions::is_allowed(name, bare) {
        Ok(()) => ControlFlow::Continue(()),
        Err(name) => ControlFlow::Break(RawSqlReject::DeniedFunction(name)),
    }
}

/// Refuse a `TABLE name` command in `body`: the parser takes the two tokens
/// after the name with it and drops them, so what it says of the rest cannot
/// be relied on.
fn refuse_table_commands(body: &SetExpr) -> ControlFlow<RawSqlReject> {
    match body {
        SetExpr::Table(_) => ControlFlow::Break(RawSqlReject::Ambiguous(
            "the TABLE command; write SELECT * FROM".to_string(),
        )),
        SetExpr::SetOperation { left, right, .. } => {
            refuse_table_commands(left)?;
            refuse_table_commands(right)
        }
        _ => ControlFlow::Continue(()),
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
            for cte in &with.cte_tables {
                self.written.add_columns_behind(&cte.alias.name);
            }
            own.recursive = with.recursive;
            if own.recursive {
                own.visible = own.named.len();
            }
        }
        self.ctes.push(own);
        refuse_table_commands(&query.body)
    }

    fn pre_visit_table_factor(&mut self, factor: &TableFactor) -> ControlFlow<Self::Break> {
        let (function, alias, numbered) = match factor {
            TableFactor::Table {
                name,
                args: Some(_),
                alias,
                with_ordinality,
                ..
            } => {
                self.function = Some(std::ptr::from_ref(name));
                (Some(name), alias, *with_ordinality)
            }
            // `FROM LATERAL f()`, whose name the walk does not report.
            TableFactor::Function {
                name,
                alias,
                with_ordinality,
                ..
            } => {
                check_function(name, false)?;
                (Some(name), alias, *with_ordinality)
            }
            TableFactor::UNNEST {
                alias,
                with_ordinality,
                ..
            } => (None, alias, *with_ordinality),
            TableFactor::Table { alias, .. }
            | TableFactor::Derived { alias, .. }
            | TableFactor::NestedJoin { alias, .. } => {
                if let Some(alias) = alias {
                    self.written.add_columns_behind(&alias.name);
                }
                return ControlFlow::Continue(());
            }
            // Every other kind begins with a word and `(`, which the list of
            // functions does not have.
            _ => return ControlFlow::Continue(()),
        };
        if let Some(alias) = alias {
            self.written.add_columns_behind(&alias.name);
        }
        // With `WITH ORDINALITY` its alias is a row, as a table's is.
        if !numbered {
            self.written.add_function(
                function.and_then(|name| name.0.last()?.as_ident()),
                alias.as_ref().map(|alias| &alias.name),
                alias.iter().flat_map(|a| a.columns.iter().map(|c| &c.name)),
            );
        }
        ControlFlow::Continue(())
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
        // `FROM ONLY users` is the table `users`, less the tables that inherit
        // from it. The parser takes `ONLY` for the name and `users` for its
        // alias.
        if let [part] = relation.0.as_slice()
            && let Some(word) = part.as_ident().and_then(reserved)
        {
            return not_a_name(&word);
        }
        let Some(name) = last_ident(relation) else {
            return ControlFlow::Continue(());
        };
        // A function called in `FROM` is judged as one, not as a table.
        if self
            .function
            .is_some_and(|called| std::ptr::eq(called, relation))
        {
            return check_function(relation, false);
        }
        // `FROM current_user` is a function there, and its alias a value.
        if sql_functions::is_value_word(relation) {
            return ControlFlow::Break(RawSqlReject::DeniedFunction(name));
        }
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

    fn pre_visit_ident(&mut self, ident: &Ident) -> ControlFlow<Self::Break> {
        // `id ISNULL` is a test to PostgreSQL. The parser takes it for `id` with
        // a label, and would print it as that.
        if ident.quote_style.is_none()
            && ["isnull", "notnull"]
                .iter()
                .any(|word| ident.value.eq_ignore_ascii_case(word))
        {
            return ControlFlow::Break(RawSqlReject::Ambiguous(format!(
                "the word {}; write IS NULL or IS NOT NULL",
                ident.value.to_ascii_uppercase()
            )));
        }
        match reserved(ident) {
            Some(word) if INTRODUCES_A_TABLE.contains(&word.as_str()) => not_a_name(&word),
            _ => ControlFlow::Continue(()),
        }
    }

    fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<Self::Break> {
        // A name before a dot is as reserved as one alone; after the dot it is
        // not, and neither is a label after `AS`.
        let first = match expr {
            Expr::Identifier(ident) => Some(ident),
            Expr::CompoundIdentifier(parts) => parts.first(),
            _ => None,
        };
        if let Some(word) = first.and_then(reserved) {
            return not_a_name(&word);
        }
        if let Expr::Function(function) = expr
            && let [part] = function.name.0.as_slice()
            && let Some(word) = part.as_ident().and_then(reserved)
            && !RESERVED_FUNCTIONS.contains(&word.as_str())
        {
            return not_a_name(&word);
        }
        if let Expr::Function(function) = expr {
            let bare = matches!(function.args, FunctionArguments::None);
            return check_function(&function.name, bare);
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

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn the_reserved_words_are_sorted() {
        assert!(RESERVED.is_sorted(), "binary_search needs them so");
    }

    #[test]
    fn a_read_of_the_moved_tags_reads_where_they_are() {
        let sql =
            "SELECT id::text AS id FROM category_tag WHERE category_id = $1 AND label = $2 LIMIT 1";
        let moved = moved_relations(sql).unwrap();
        assert!(
            moved.contains("FROM category_tag_rows AS category_tag WHERE"),
            "{moved}"
        );
        assert!(moved.contains("label = $2"), "{moved}");
        let joined = moved_relations(
            "SELECT t.label FROM category_tag AS t JOIN category_tag_hierarchy AS h ON h.tag_id = t.id",
        )
        .unwrap();
        assert!(joined.contains("FROM category_tag_rows AS t"), "{joined}");
        assert!(
            joined.contains("JOIN category_tag_hierarchy AS h"),
            "{joined}"
        );
        // Unaliased, and qualified by its name: the view keeps the name.
        let named = moved_relations("SELECT category_tag.label FROM category_tag").unwrap();
        assert!(
            named.contains("FROM category_tag_rows AS category_tag"),
            "{named}"
        );
        let other = "SELECT label FROM category_tag_hierarchy";
        assert!(matches!(
            moved_relations(other),
            Ok(std::borrow::Cow::Borrowed(_))
        ));
    }

    /// A `WITH` query named as the tag table is judged by its name alone, so
    /// it is refused and never read from the view of the tags: a plugin that
    /// did not declare the table would read them through it.
    #[test]
    fn a_with_query_named_as_the_tag_table_is_refused() {
        for sql in [
            "WITH category_tag AS (SELECT 1 AS id) SELECT id FROM category_tag",
            "WITH Category_Tag AS (SELECT 1 AS id) SELECT id FROM category_tag",
            "SELECT * FROM (WITH category_tag AS (SELECT 1 AS id) SELECT id FROM category_tag) q",
            "INSERT INTO note (id) WITH category_tag AS (SELECT 1 AS id) SELECT id FROM category_tag",
        ] {
            assert!(
                matches!(moved_relations(sql), Err(ScopeRefusal::Unsupported(_))),
                "{sql}"
            );
        }
        // Another name, over the table, reads the view.
        let other =
            moved_relations("WITH t AS (SELECT id FROM category_tag) SELECT id FROM t").unwrap();
        assert!(
            other.contains("FROM category_tag_rows AS category_tag"),
            "{other}"
        );
    }

    /// A write that reads the tags reads them where they are; a write of the
    /// table itself stays the table's.
    #[test]
    fn a_write_reads_the_moved_tags_and_writes_the_table() {
        for sql in [
            "INSERT INTO note (id) SELECT id FROM category_tag",
            "UPDATE note SET label = t.label FROM category_tag t WHERE t.id = note.id",
            "DELETE FROM note WHERE id IN (SELECT id FROM category_tag)",
        ] {
            assert!(
                moved_relations(sql).unwrap().contains("category_tag_rows"),
                "{sql}"
            );
        }
        for sql in [
            "INSERT INTO category_tag (id) VALUES ($1)",
            "UPDATE category_tag SET label = $1",
            "DELETE FROM category_tag WHERE id = $1",
        ] {
            assert_eq!(moved_relations(sql).unwrap(), sql);
        }
    }

    /// On a site's host the site's filter names an unaliased table by its
    /// name; the read of the moved tags still parses there and keeps it.
    #[test]
    fn a_site_hosts_read_of_the_moved_tags_keeps_its_filter() {
        let site = uuid::Uuid::from_u128(0x0b11_0013);
        let Ok(crate::host::sql_scope::Scoped::Rewritten { sql: scoped, .. }) =
            crate::host::sql_scope::scope(
                "SELECT id, label FROM category_tag WHERE weight > 0",
                site,
            )
        else {
            panic!("category_tag is a table of sites' rows");
        };
        let moved = moved_relations(&scoped).unwrap();
        assert!(
            moved.contains("FROM category_tag_rows AS category_tag"),
            "{moved}"
        );
        assert!(
            moved.contains(&site.to_string()),
            "the site's filter stays: {moved}"
        );
        assert!(parse_one(&moved).is_ok(), "{moved}");
    }
}
