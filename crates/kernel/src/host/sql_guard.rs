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
//! # Where the parser and PostgreSQL disagree
//!
//! The verdict is on the parser's tree, and PostgreSQL runs the text. Where the
//! two read a statement differently, a table can stand where this module never
//! sees it, so every such place that is known is refused rather than judged:
//! text the parser leaves over, a reserved word it takes for a name
//! ([`RESERVED`]), and tokens the two split differently ([`check_tokens`]).

use std::ops::ControlFlow;

use sqlparser::ast::{
    Expr, FromTable, Ident, ObjectName, Query, Select, SetExpr, Statement, TableFactor,
    TableObject, TableWithJoins, Visit, Visitor,
};
use sqlparser::dialect::PostgreSqlDialect;
use sqlparser::parser::Parser;
use sqlparser::tokenizer::{Token, TokenWithSpan, Tokenizer};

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
            Self::Ambiguous(what) => write!(f, "raw SQL may not use {what}"),
            Self::DeniedFunction(n) => write!(f, "raw SQL calls the denied function {n}"),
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

/// Refuse the two places where the parser's tokens are not PostgreSQL's, each
/// of which can turn the rest of a statement into a string only one of them
/// sees.
///
/// - PostgreSQL ends an operator where a comment begins, in `1 >-- '`; the
///   parser takes the dashes into the operator and opens a string at the quote.
/// - A string on the next line continues the one before it. After `E'a'`
///   PostgreSQL reads it with backslash escapes and the parser without.
fn check_tokens(tokens: &[TokenWithSpan]) -> Result<(), RawSqlReject> {
    let is_operator = |text: &str| text.chars().all(|c| "+-*/<>=~!@#%^&|`?".contains(c));
    let mut operator = String::new();
    let mut after_escaped = false;
    for token in tokens {
        if let Token::Whitespace(_) = token.token {
            operator.clear();
            continue;
        }
        if after_escaped && matches!(token.token, Token::SingleQuotedString(_)) {
            return Err(RawSqlReject::Ambiguous(
                "a string that continues an E'' string".to_string(),
            ));
        }
        after_escaped = matches!(token.token, Token::EscapedStringLiteral(_));
        let text = token.token.to_string();
        if is_operator(&text) {
            operator.push_str(&text);
            if operator.contains("--") || operator.contains("/*") {
                return Err(RawSqlReject::Ambiguous(
                    "a comment directly after an operator; put a space before it".to_string(),
                ));
            }
        } else {
            operator.clear();
        }
    }
    Ok(())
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
    check_tokens(&tokens)?;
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
        function: None,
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
    /// The name, in the statement itself, of the function the walk last found
    /// called where a table can stand (`FROM generate_series(1, 3)`).
    function: Option<*const ObjectName>,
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
            own.recursive = with.recursive;
            if own.recursive {
                own.visible = own.named.len();
            }
        }
        self.ctes.push(own);
        refuse_table_commands(&query.body)
    }

    fn pre_visit_table_factor(&mut self, factor: &TableFactor) -> ControlFlow<Self::Break> {
        if let TableFactor::Table {
            name,
            args: Some(_),
            ..
        } = factor
        {
            self.function = Some(std::ptr::from_ref(name));
        }
        // `FROM LATERAL f()`, whose name the walk does not report.
        if let TableFactor::Function { name, .. } = factor
            && let Some(name) = last_ident(name)
            && is_denied_function(&name)
        {
            return ControlFlow::Break(RawSqlReject::DeniedFunction(name));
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
            return if is_denied_function(&name) {
                ControlFlow::Break(RawSqlReject::DeniedFunction(name))
            } else {
                ControlFlow::Continue(())
            };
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_reserved_words_are_sorted() {
        assert!(RESERVED.is_sorted(), "binary_search needs them so");
    }
}
