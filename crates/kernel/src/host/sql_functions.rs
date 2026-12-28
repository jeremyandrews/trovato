//! The functions a plugin's raw SQL may call: the list, and how a call is
//! found.
//!
//! None of them runs SQL text, reads a file, changes the session, or reads a
//! table, a sequence or a setting by its name. `plugin_raw_functions_test`
//! compares the list with `pg_proc`.
//!
//! # Finding the calls
//!
//! The parser's tree is not asked where the calls are. In PostgreSQL's grammar
//! a call is always a name and then `(`, so [`check`] reads the statement's own
//! names ([`sql_text::lexemes`]) and wants a reason for every one that stands
//! there: it is on the list, it is a word of the grammar, or it is a name the
//! parser saw columns listed behind (`INSERT INTO t (a)`, `AS t(a)`). A call in
//! a place the parser does not know, or does not show, is refused like any
//! other. The guard asks [`is_allowed`] about the calls the parser does see as
//! well, so a word of the grammar passes only as one.
//!
//! PostgreSQL has one more way to write a call: a function of one argument as a
//! field of it, `(1::int8).pg_advisory_lock`. That looks like a column, so what
//! may stand after the dot depends on what is before it.
//!
//! * After a value in brackets or a parameter: only [`FIELDS`] and the listed
//!   functions.
//! * After the name of a function in `FROM` that gives plain values
//!   (`generate_series(1, 3) g`, then `g.x`): those, and the columns the
//!   statement names for it ([`Written::add_function`]).
//! * After any other name, which is a table, a CTE or a subquery: anything. The
//!   argument would be a whole row, and the only functions PostgreSQL has for
//!   one, whatever its type, are plain ones such as `to_json` and `count`.
//!
//! # What else runs a function
//!
//! * An operator runs its function. Only the ones on the search path can be
//!   written, which are PostgreSQL's and those of an extension the operator
//!   installed. `OPERATOR(schema.+)`, which reaches others, is refused.
//! * A cast runs the input function of its type or the cast's own. PostgreSQL's
//!   compute from the value and the session's settings alone, except the types
//!   that look a name up in the catalog ([`CATALOG_TYPES`]), which are refused.
//! * `current_user` and its like take no argument and say who is connected.
//!
//! A name with no schema is looked for in `pg_catalog` first, but a function of
//! the same name in `public` whose argument types fit better is the one that
//! runs. Only a migration or an administrator can put one there, and either can
//! already do more than it could.

use std::collections::{BTreeSet, HashMap};

use sqlparser::ast::{Ident, ObjectName};
use sqlparser::tokenizer::Location;

use super::sql_text::{self, Lexeme};

/// The functions, sorted. Each is in `pg_catalog` of every PostgreSQL release
/// Trovato supports.
pub const ALLOWED: &[&str] = &[
    "abbrev",
    "abs",
    "acos",
    "acosd",
    "acosh",
    "age",
    "array_agg",
    "array_append",
    "array_cat",
    "array_dims",
    "array_fill",
    "array_length",
    "array_lower",
    "array_ndims",
    "array_position",
    "array_positions",
    "array_prepend",
    "array_remove",
    "array_replace",
    "array_to_json",
    "array_to_string",
    "array_to_tsvector",
    "array_upper",
    "ascii",
    "asin",
    "asind",
    "asinh",
    "atan",
    "atan2",
    "atan2d",
    "atand",
    "atanh",
    "avg",
    "bit_and",
    "bit_count",
    "bit_length",
    "bit_or",
    "bit_xor",
    "bool",
    "bool_and",
    "bool_or",
    "box",
    "broadcast",
    "btrim",
    "cardinality",
    "cbrt",
    "ceil",
    "ceiling",
    "char_length",
    "character_length",
    "chr",
    "circle",
    "clock_timestamp",
    "concat",
    "concat_ws",
    "convert_from",
    "convert_to",
    "corr",
    "cos",
    "cosd",
    "cosh",
    "cot",
    "cotd",
    "count",
    "covar_pop",
    "covar_samp",
    "cume_dist",
    "date",
    "date_bin",
    "date_part",
    "date_trunc",
    "datemultirange",
    "daterange",
    "decode",
    "degrees",
    "dense_rank",
    "div",
    "encode",
    "enum_first",
    "enum_last",
    "enum_range",
    "every",
    "exp",
    "extract",
    "factorial",
    "family",
    "first_value",
    "float4",
    "float8",
    "floor",
    "format",
    "gcd",
    "gen_random_uuid",
    "generate_series",
    "generate_subscripts",
    "get_bit",
    "get_byte",
    "hashtext",
    "hashtextextended",
    "host",
    "hostmask",
    "inet_merge",
    "inet_same_family",
    "initcap",
    "int2",
    "int4",
    "int4multirange",
    "int4range",
    "int8",
    "int8multirange",
    "int8range",
    "is_normalized",
    "isempty",
    "isfinite",
    "json_agg",
    "json_array_elements",
    "json_array_elements_text",
    "json_array_length",
    "json_build_array",
    "json_build_object",
    "json_each",
    "json_each_text",
    "json_extract_path",
    "json_extract_path_text",
    "json_object",
    "json_object_agg",
    "json_object_keys",
    "json_populate_record",
    "json_populate_recordset",
    "json_strip_nulls",
    "json_to_record",
    "json_to_recordset",
    "json_to_tsvector",
    "json_typeof",
    "jsonb_agg",
    "jsonb_array_elements",
    "jsonb_array_elements_text",
    "jsonb_array_length",
    "jsonb_build_array",
    "jsonb_build_object",
    "jsonb_each",
    "jsonb_each_text",
    "jsonb_extract_path",
    "jsonb_extract_path_text",
    "jsonb_insert",
    "jsonb_object",
    "jsonb_object_agg",
    "jsonb_object_keys",
    "jsonb_path_exists",
    "jsonb_path_exists_tz",
    "jsonb_path_match",
    "jsonb_path_match_tz",
    "jsonb_path_query",
    "jsonb_path_query_array",
    "jsonb_path_query_array_tz",
    "jsonb_path_query_first",
    "jsonb_path_query_first_tz",
    "jsonb_path_query_tz",
    "jsonb_populate_record",
    "jsonb_populate_recordset",
    "jsonb_pretty",
    "jsonb_set",
    "jsonb_set_lax",
    "jsonb_strip_nulls",
    "jsonb_to_record",
    "jsonb_to_recordset",
    "jsonb_to_tsvector",
    "jsonb_typeof",
    "justify_days",
    "justify_hours",
    "justify_interval",
    "lag",
    "last_value",
    "lcm",
    "lead",
    "left",
    "length",
    "ln",
    "log",
    "log10",
    "lower",
    "lower_inc",
    "lower_inf",
    "lpad",
    "ltrim",
    "make_date",
    "make_interval",
    "make_time",
    "make_timestamp",
    "make_timestamptz",
    "masklen",
    "max",
    "md5",
    "min",
    "min_scale",
    "mod",
    "mode",
    "multirange",
    "netmask",
    "network",
    "normalize",
    "now",
    "nth_value",
    "ntile",
    "num_nonnulls",
    "num_nulls",
    "nummultirange",
    "numnode",
    "numrange",
    "octet_length",
    "overlay",
    "parse_ident",
    "percent_rank",
    "percentile_cont",
    "percentile_disc",
    "pg_advisory_xact_lock",
    "pg_advisory_xact_lock_shared",
    "pg_size_pretty",
    "pg_try_advisory_xact_lock",
    "pg_try_advisory_xact_lock_shared",
    "phraseto_tsquery",
    "pi",
    "plainto_tsquery",
    "point",
    "position",
    "pow",
    "power",
    "querytree",
    "quote_ident",
    "quote_literal",
    "quote_nullable",
    "radians",
    "random",
    "range_agg",
    "range_intersect_agg",
    "range_merge",
    "rank",
    "regexp_count",
    "regexp_instr",
    "regexp_like",
    "regexp_match",
    "regexp_matches",
    "regexp_replace",
    "regexp_split_to_array",
    "regexp_split_to_table",
    "regexp_substr",
    "regr_avgx",
    "regr_avgy",
    "regr_count",
    "regr_intercept",
    "regr_r2",
    "regr_slope",
    "regr_sxx",
    "regr_sxy",
    "regr_syy",
    "repeat",
    "replace",
    "reverse",
    "right",
    "round",
    "row_number",
    "row_to_json",
    "rpad",
    "rtrim",
    "scale",
    "set_bit",
    "set_byte",
    "set_masklen",
    "setweight",
    "sha224",
    "sha256",
    "sha384",
    "sha512",
    "sign",
    "sin",
    "sind",
    "sinh",
    "split_part",
    "sqrt",
    "starts_with",
    "statement_timestamp",
    "stddev",
    "stddev_pop",
    "stddev_samp",
    "string_agg",
    "string_to_array",
    "string_to_table",
    "strip",
    "strpos",
    "substr",
    "substring",
    "sum",
    "tan",
    "tand",
    "tanh",
    "text",
    "timezone",
    "to_char",
    "to_date",
    "to_hex",
    "to_json",
    "to_jsonb",
    "to_number",
    "to_timestamp",
    "to_tsquery",
    "to_tsvector",
    "transaction_timestamp",
    "translate",
    "trim_array",
    "trim_scale",
    "trunc",
    "ts_delete",
    "ts_filter",
    "ts_headline",
    "ts_rank",
    "ts_rank_cd",
    "tsmultirange",
    "tsquery_phrase",
    "tsrange",
    "tstzmultirange",
    "tstzrange",
    "tsvector_to_array",
    "unnest",
    "upper",
    "upper_inc",
    "upper_inf",
    "var_pop",
    "var_samp",
    "variance",
    "websearch_to_tsquery",
    "width_bucket",
];

/// The listed functions that are words of PostgreSQL's grammar and not
/// functions of its catalog, so they are what they seem only without quotes.
pub const KEYWORD_FUNCTIONS: &[&str] = &[
    "coalesce",
    "current_time",
    "current_timestamp",
    "greatest",
    "grouping",
    "json_array",
    "json_arrayagg",
    "json_exists",
    "json_objectagg",
    "json_query",
    "json_value",
    "least",
    "localtime",
    "localtimestamp",
    "nullif",
    "trim",
];

/// The values PostgreSQL writes as a word with no parentheses.
const VALUE_WORDS: &[&str] = &[
    "current_catalog",
    "current_date",
    "current_role",
    "current_schema",
    "current_time",
    "current_timestamp",
    "current_user",
    "localtime",
    "localtimestamp",
    "session_user",
    "system_user",
    "user",
];

/// The words of the grammar, and the types with a length, that can have `(`
/// behind them. None is the name of a function a statement could call.
pub const GRAMMAR: &[&str] = &[
    // Words.
    "all",
    "and",
    "any",
    "array",
    "as",
    "asymmetric",
    "between",
    "both",
    "by",
    "case",
    "conflict",
    "cube",
    "distinct",
    "else",
    "escape",
    "except",
    "exists",
    "filter",
    "first",
    "for",
    "from",
    "group",
    "groups",
    "having",
    "ilike",
    "in",
    "intersect",
    "join",
    "lateral",
    "leading",
    "like",
    "limit",
    "materialized",
    "next",
    "not",
    "offset",
    "on",
    "or",
    "over",
    "overlaps",
    "placing",
    "range",
    "repeatable",
    "returning",
    "rollup",
    "row",
    "rows",
    "second",
    "select",
    "set",
    "sets",
    "some",
    "symmetric",
    "then",
    "to",
    "trailing",
    "union",
    "using",
    "value",
    "values",
    "variadic",
    "when",
    "where",
    "zone",
    // The methods of `TABLESAMPLE`. PostgreSQL has a function for each, which
    // only it can call.
    "bernoulli",
    "system",
    // `CAST (`, whose type is judged with every other name.
    "cast",
    // Types.
    "bit",
    "char",
    "character",
    "dec",
    "decimal",
    "float",
    "interval",
    "nchar",
    "numeric",
    "time",
    "timestamp",
    "varchar",
    "varying",
];

/// Types with a length that PostgreSQL also has a function named like, which
/// casts to the type.
const CASTING_TYPES: &[&str] = &[
    "bpchar",
    "halfvec",
    "sparsevec",
    "timestamptz",
    "timetz",
    "varbit",
    "vector",
];

/// The columns PostgreSQL gives the rows of the listed functions. None is the
/// name of a function.
pub const FIELDS: &[&str] = &[
    "key",
    "lexeme",
    "ordinality",
    "positions",
    "value",
    "weights",
];

/// The listed functions that name their one column themselves. The column of
/// any other with one is called by its alias in `FROM`; for these a name like
/// the alias is no column, and so is a call.
pub const NAMES_ITS_COLUMN: &[&str] = &[
    "json_array_elements",
    "json_array_elements_text",
    "jsonb_array_elements",
    "jsonb_array_elements_text",
];

/// The listed functions that always give a whole row, of a type the statement
/// names.
const GIVES_A_ROW: &[&str] = &[
    "json_populate_record",
    "json_populate_recordset",
    "jsonb_populate_record",
    "jsonb_populate_recordset",
];

/// The types whose text is the name of something in the server's catalog, which
/// a cast looks up. `regconfig` and `regdictionary` are not here: they name the
/// text search settings that `to_tsvector` takes.
const CATALOG_TYPES: &[&str] = &[
    "regclass",
    "regcollation",
    "regnamespace",
    "regoper",
    "regoperator",
    "regproc",
    "regprocedure",
    "regrole",
    "regtype",
];

/// Why [`check`] refuses a statement.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Refused {
    /// It calls this function.
    Call(String),
    /// It has this name after a value, where it can be a call.
    Field(String),
    /// It has this name after the alias of a function in `FROM`.
    AliasField { alias: String, name: String },
    /// It names an operator's schema.
    Operator,
    /// It uses this type.
    CatalogType(String),
}

/// A name as PostgreSQL knows it: in lower case unless it is quoted, and no
/// longer than 63 bytes.
fn known_as(value: &str, quoted: bool) -> String {
    const LONGEST: usize = 63;
    let mut name = if quoted {
        value.to_string()
    } else {
        value.to_ascii_lowercase()
    };
    if name.len() > LONGEST {
        let mut end = LONGEST;
        while !name.is_char_boundary(end) {
            end -= 1;
        }
        name.truncate(end);
    }
    name
}

fn ident(ident: &Ident) -> (String, bool) {
    let quoted = ident.quote_style.is_some();
    (known_as(&ident.value, quoted), quoted)
}

/// Whether a statement may call the function spelled by `chain`: each part of
/// its name and whether that part is quoted.
fn may_call(chain: &[(String, bool)]) -> bool {
    match chain {
        [(name, quoted)] => {
            ALLOWED.binary_search(&name.as_str()).is_ok()
                || (!quoted && KEYWORD_FUNCTIONS.contains(&name.as_str()))
        }
        // PostgreSQL's own schema and no other: `public.lower` is not `lower`.
        [(schema, _), (name, _)] => {
            schema == "pg_catalog" && ALLOWED.binary_search(&name.as_str()).is_ok()
        }
        _ => false,
    }
}

fn spelled(chain: &[(String, bool)]) -> String {
    let names: Vec<&str> = chain.iter().map(|(name, _)| name.as_str()).collect();
    names.join(".")
}

/// Whether a statement may call `name`, which the parser took for a function's;
/// the name as PostgreSQL knows it when not. `bare` is a function the parser
/// saw no parentheses behind.
pub(super) fn is_allowed(name: &ObjectName, bare: bool) -> Result<(), String> {
    let chain: Option<Vec<_>> = name.0.iter().map(|p| p.as_ident().map(ident)).collect();
    let Some(chain) = chain else {
        return Err(name.to_string());
    };
    if let [(name, false)] = chain.as_slice() {
        // The constructors `ROW(...)` and `ARRAY(SELECT ...)`.
        let constructor = matches!(name.as_str(), "row" | "array");
        if constructor || (bare && VALUE_WORDS.contains(&name.as_str())) {
            return Ok(());
        }
    }
    if may_call(&chain) {
        Ok(())
    } else {
        Err(spelled(&chain))
    }
}

/// Whether `name`, standing where a table can, is one of the values with no
/// parentheses. PostgreSQL takes `FROM current_user` for a function there.
pub(super) fn is_value_word(name: &ObjectName) -> bool {
    match name.0.as_slice() {
        [part] => part
            .as_ident()
            .map(ident)
            .is_some_and(|(name, quoted)| !quoted && VALUE_WORDS.contains(&name.as_str())),
        _ => false,
    }
}

/// What the parser says of a statement that its names alone do not.
#[derive(Default)]
pub(super) struct Written {
    /// Where the names stand that have a list of columns behind them.
    with_columns: Vec<Location>,
    /// The functions in `FROM`, by the name the rest of the statement has for
    /// each, with the columns it can be sure of.
    functions: HashMap<String, BTreeSet<String>>,
}

impl Written {
    /// `name` has a list of its columns behind it.
    pub(super) fn add_columns_behind(&mut self, name: &Ident) {
        self.with_columns.push(name.span.start);
    }

    /// `function` is called in `FROM`, as `alias` with these `columns`.
    pub(super) fn add_function<'a>(
        &mut self,
        function: Option<&Ident>,
        alias: Option<&Ident>,
        columns: impl Iterator<Item = &'a Ident>,
    ) {
        let function = function.map_or_else(|| "unnest".to_string(), |name| ident(name).0);
        if GIVES_A_ROW.contains(&function.as_str()) {
            return;
        }
        let name = alias.map_or_else(|| function.clone(), |alias| ident(alias).0);
        let mut columns: BTreeSet<String> = columns.map(|column| ident(column).0).collect();
        if columns.is_empty() && !NAMES_ITS_COLUMN.contains(&function.as_str()) {
            columns.insert(name.clone());
        }
        // One name can stand for two functions, in two subqueries: only a
        // column of both is one wherever the name is used. It can stand for a
        // table in another, too, and is judged as the function there.
        self.functions
            .entry(name)
            .and_modify(|known| known.retain(|column| columns.contains(column)))
            .or_insert(columns);
    }
}

/// Refuse `sql` if it calls a function that is not listed, by a name before
/// `(` or after a dot, or casts to a type that reads the catalog.
pub(super) fn check(sql: &str, written: &Written) -> Result<(), Refused> {
    let lexemes = sql_text::lexemes(sql);
    let mut i = 0;
    while i < lexemes.len() {
        // A name and those joined to it by dots.
        let begin = i;
        let mut chain = Vec::new();
        let mut last = None;
        while let Some(Lexeme::Name { text, quoted, at }) = lexemes.get(i) {
            chain.push((known_as(text, *quoted), *quoted));
            last = Some(*at);
            i += 1;
            if lexemes.get(i) != Some(&Lexeme::Dot)
                || !matches!(lexemes.get(i + 1), Some(Lexeme::Name { .. }))
            {
                break;
            }
            i += 1;
        }
        let Some(last) = last else {
            i += 1;
            continue;
        };
        if let Some((name, _)) = chain
            .iter()
            .find(|(name, _)| CATALOG_TYPES.contains(&name.trim_start_matches('_')))
        {
            return Err(Refused::CatalogType(name.clone()));
        }

        let is_field = |name: &str| FIELDS.contains(&name) || ALLOWED.binary_search(&name).is_ok();
        let called = lexemes.get(i) == Some(&Lexeme::Open);
        let of_a_value = begin > 0 && lexemes[begin - 1] == Lexeme::Dot;
        if of_a_value {
            if called {
                return Err(Refused::Call(spelled(&chain)));
            }
            if let Some((name, _)) = chain.iter().find(|(name, _)| !is_field(name)) {
                return Err(Refused::Field(name.clone()));
            }
        } else if called {
            if matches!(chain.as_slice(), [(name, false)] if name == "operator") {
                return Err(Refused::Operator);
            }
            let of_the_grammar = match chain.as_slice() {
                [(name, false)] => {
                    GRAMMAR.contains(&name.as_str()) || CASTING_TYPES.contains(&name.as_str())
                }
                [(schema, _), (name, false)] => {
                    schema == "pg_catalog" && CASTING_TYPES.contains(&name.as_str())
                }
                _ => false,
            };
            if !of_the_grammar && !may_call(&chain) && !written.with_columns.contains(&last) {
                return Err(Refused::Call(spelled(&chain)));
            }
        } else if let [.., (of, _), (name, _)] = chain.as_slice()
            && let Some(columns) = written.functions.get(of)
            && !columns.contains(name)
            && !is_field(name)
        {
            return Err(Refused::AliasField {
                alias: of.clone(),
                name: name.clone(),
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_is_sorted_and_names_each_function_once() {
        assert!(
            ALLOWED.is_sorted_by(|a, b| a < b),
            "binary_search needs it so"
        );
        for name in KEYWORD_FUNCTIONS.iter().chain(GRAMMAR) {
            assert!(!ALLOWED.contains(name), "{name} is on two lists");
        }
        for name in NAMES_ITS_COLUMN.iter().chain(GIVES_A_ROW) {
            assert!(ALLOWED.contains(name), "{name} is not on the list");
        }
    }
}
