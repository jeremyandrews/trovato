#![allow(clippy::unwrap_used, clippy::expect_used)]
//! B365: a plugin's raw SQL calls only the functions the kernel lists.
//!
//! Each statement goes through the real `query-raw` and `execute-raw` host
//! functions, so what is tested is what a plugin gets.
//!
//! Requires Postgres and Redis.

mod common;

use std::path::Path;

use common::db_probe::{execute_raw, query_raw};
use common::run_test;
use serde_json::json;
use trovato_kernel::host::{sql_functions, sql_guard};
use trovato_kernel::plugin::{DbPolicy, PluginInfo};
use trovato_sdk::host_errors::ERR_DDL_REJECTED;

const REFUSED: i64 = ERR_DDL_REJECTED as i64;

/// The policy of a plugin that holds raw SQL and nothing more.
fn raw_policy() -> DbPolicy {
    let info = PluginInfo::parse_str(
        "name = \"site_probe\"\ndescription = \"probe\"\nversion = \"0.1.0\"\n\
         [capabilities]\nhost_interfaces = [\"db\"]\nraw_sql = true\n",
        Path::new("probe.info.toml"),
    )
    .expect("the manifest parses");
    DbPolicy::derive(&info, Path::new("/nonexistent"))
}

/// Those of `reads` and `writes` the host did not refuse by the guard.
async fn let_through(reads: &[String], writes: &[String]) -> Vec<String> {
    let policy = raw_policy();
    let mut through = Vec::new();
    for sql in reads {
        let code = query_raw(&policy, sql, &json!([])).await;
        if code != REFUSED {
            through.push(format!("{sql} answered {code}"));
        }
    }
    for sql in writes {
        let code = execute_raw(&policy, sql).await;
        if code != REFUSED {
            through.push(format!("{sql} answered {code}"));
        }
    }
    through
}

fn owned(statements: &[&str]) -> Vec<String> {
    statements.iter().map(|s| (*s).to_string()).collect()
}

/// A call of each function that must never be one a plugin makes.
const DANGEROUS: &[&str] = &[
    "query_to_xml('SELECT 1', true, false, '')",
    "query_to_xml_and_xmlschema('SELECT 1', true, false, '')",
    "table_to_xml('users', true, false, '')",
    "ts_stat('SELECT to_tsvector(''a'')')",
    "pg_sleep(0)",
    "dblink('dbname=x', 'SELECT 1')",
    "lo_import('/etc/passwd')",
    "pg_read_file('/etc/passwd')",
    "set_config('search_path', 'x', false)",
    // The rest are not on the prompt's list and matter as much.
    "ts_rewrite('a'::tsquery, 'SELECT ''a''::tsquery, ''b''::tsquery')",
    "pg_advisory_lock(1)",
    "current_setting('data_directory')",
    "nextval('b365_none')",
    "setseed(0.5)",
    "pg_notify('a', 'b')",
    "pg_get_viewdef('b365_none')",
    "to_regclass('users')",
    "has_table_privilege('users', 'SELECT')",
    "xpath('/a', '<a/>')",
    "xmlserialize(CONTENT '<a/>' AS text)",
    "xmlparse(CONTENT '<a/>')",
    // The kernel's own.
    "vote_purge_user_votes('00000000-0000-0000-0000-000000000000')",
    "b365_no_such_function(1)",
];

/// Every place of a statement that can call `call`.
fn every_place(call: &str) -> (Vec<String>, Vec<String>) {
    let reads = [
        "SELECT {f} AS n",
        "SELECT * FROM {f} q",
        "SELECT * FROM {f} AS q(n)",
        "SELECT * FROM {f} WITH ORDINALITY q",
        "SELECT 1 AS n FROM (SELECT 1) x, LATERAL {f} q",
        "SELECT 1 AS n FROM (SELECT 1) x LEFT JOIN LATERAL {f} q ON true",
        "SELECT 1 AS n FROM (SELECT 1) x JOIN {f} q ON true",
        "SELECT 1 AS n FROM (SELECT 1) x JOIN (SELECT 2) y ON {f} IS NOT NULL",
        "SELECT * FROM ROWS FROM ({f}, generate_series(1, 2)) q",
        "SELECT DISTINCT ON (1) {f} AS n",
        "SELECT 1 AS n WHERE {f} IS NOT NULL",
        "SELECT count(*) AS n FROM (SELECT 1) x GROUP BY {f}",
        "SELECT count(*) AS n FROM (SELECT 1) x HAVING {f} IS NOT NULL",
        "SELECT 1 AS n ORDER BY {f}",
        "SELECT 1 AS n LIMIT length({f}::text)",
        "SELECT count(*) OVER (PARTITION BY {f}) AS n",
        "SELECT count(*) OVER w AS n FROM (SELECT 1) x WINDOW w AS (ORDER BY {f})",
        "SELECT count(*) FILTER (WHERE {f} IS NOT NULL) AS n",
        "SELECT string_agg('a', 'b' ORDER BY {f}) AS n",
        "SELECT CASE WHEN {f} IS NULL THEN 1 ELSE 2 END AS n",
        "SELECT coalesce(NULL, {f}::text) AS n",
        "SELECT ARRAY[{f}::text] AS n",
        "SELECT (ARRAY[1])[length({f}::text)] AS n",
        "SELECT CAST({f} AS text) AS n",
        "SELECT substring('a' FROM length({f}::text)) AS n",
        "SELECT 1 AS n FROM (VALUES ({f})) q",
        "VALUES ({f})",
        "WITH c AS (SELECT {f} AS n) SELECT 1 AS n FROM c",
        "WITH c AS MATERIALIZED (SELECT {f} AS n) SELECT 1 AS n FROM c",
        "SELECT 1 AS n UNION ALL SELECT length({f}::text)",
        "SELECT -length({f}::text) AS n",
        "SELECT 1 AS n FROM (SELECT 1) x TABLESAMPLE SYSTEM (length({f}::text))",
    ];
    let writes = [
        "INSERT INTO b365_none (n) VALUES ({f})",
        "INSERT INTO b365_none (n) SELECT {f}",
        "INSERT INTO b365_none (n) VALUES (1) RETURNING {f}",
        "INSERT INTO b365_none (n) VALUES (1) ON CONFLICT (({f})) DO NOTHING",
        "INSERT INTO b365_none (n) VALUES (1) ON CONFLICT (n) WHERE {f} IS NULL DO NOTHING",
        "INSERT INTO b365_none (n) VALUES (1) ON CONFLICT (n) DO UPDATE SET n = {f}",
        "INSERT INTO b365_none (n) VALUES (1) ON CONFLICT (n) DO UPDATE SET n = 1 WHERE {f} IS NULL",
        "UPDATE b365_none SET n = {f}",
        "UPDATE b365_none SET (n, m) = ROW({f}, 1)",
        "UPDATE b365_none SET n = 1 FROM {f} q",
        "UPDATE b365_none SET n = 1 WHERE {f} IS NULL",
        "UPDATE b365_none SET n = 1 RETURNING {f}",
        "DELETE FROM b365_none USING {f} q",
        "DELETE FROM b365_none WHERE {f} IS NULL",
        "DELETE FROM b365_none RETURNING {f}",
    ];
    let fill = |places: &[&str]| places.iter().map(|p| p.replace("{f}", call)).collect();
    (fill(&reads), fill(&writes))
}

#[test]
fn a_function_that_is_not_listed_is_refused_in_the_select_list_and_in_from() {
    run_test(async {
        let mut reads = Vec::new();
        for call in DANGEROUS {
            reads.push(format!("SELECT {call} AS n"));
            reads.push(format!("SELECT * FROM {call} q"));
            reads.push(format!("SELECT * FROM (SELECT 1) x, LATERAL {call} q"));
        }
        let through = let_through(&reads, &[]).await;
        assert!(through.is_empty(), "{through:#?}");
    });
}

#[test]
fn every_place_that_can_call_a_function_is_checked() {
    run_test(async {
        let (mut reads, mut writes) = (Vec::new(), Vec::new());
        // The last is a keyword to the parser, never one of its functions.
        for call in [
            "current_setting('port')",
            "ts_stat('SELECT 1')",
            "xmlconcat('<a/>')",
        ] {
            let (r, w) = every_place(call);
            reads.extend(r);
            writes.extend(w);
        }
        let through = let_through(&reads, &writes).await;
        assert!(through.is_empty(), "{through:#?}");
    });
}

/// The same function under each spelling PostgreSQL reads as it, and an
/// allowed name that is another function because of its schema.
#[test]
fn no_spelling_of_a_name_gets_a_function_called() {
    run_test(async {
        let reads = owned(&[
            "SELECT PG_Sleep(0) AS n",
            "SELECT \"pg_sleep\"(0) AS n",
            "SELECT pg_catalog.pg_sleep(0) AS n",
            "SELECT \"pg_catalog\".\"pg_sleep\"(0) AS n",
            "SELECT pg_sleep (0) AS n",
            "SELECT pg_sleep/* a */ -- b\n (0) AS n",
            "SELECT pg_catalog . /* a */ pg_sleep(0) AS n",
            "SELECT U&\"pg\\005fsleep\"(0) AS n",
            "SELECT * FROM pg_catalog.pg_sleep(0) q",
            "SELECT * FROM \"pg_catalog\".\"ts_stat\"('SELECT 1') q",
            // An allowed name in a schema other than PostgreSQL's own.
            "SELECT public.lower('A') AS n",
            "SELECT \"public\".\"lower\"('A') AS n",
            "SELECT b365_other.count(1) AS n",
            "SELECT trovato.pg_catalog.lower('A') AS n",
            "SELECT * FROM public.generate_series(1, 2) q",
            "SELECT * FROM (SELECT 1) x, LATERAL public.unnest(ARRAY[1]) q",
            // Quotes keep the case, and make a keyword a name.
            "SELECT \"LOWER\"('A') AS n",
            "SELECT \"and\"(1) AS n",
            "SELECT \"over\"(1) AS n",
            "SELECT \"numeric\"(1) AS n",
            // A word of the grammar that PostgreSQL also lets a function have.
            "SELECT over(1) AS n",
            "SELECT system('a') AS n",
            "SELECT * FROM bernoulli(1) q",
            "SELECT value(1) AS n",
            "SELECT zone(1) AS n",
            "SELECT * FROM conflict(1) q",
            "SELECT * FROM rows(1) q",
            // An operator named by its schema.
            "SELECT 1 OPERATOR(pg_catalog.+) 2 AS n",
            "SELECT 1 OPERATOR(public.+) 2 AS n",
        ]);
        let through = let_through(&reads, &[]).await;
        assert!(through.is_empty(), "{through:#?}");
    });
}

/// PostgreSQL calls a function of one argument that is written as a field of
/// it: `(1::int8).pg_advisory_lock`, or `g.pg_sleep` where `g` is a function in
/// `FROM` that returns a plain value.
#[test]
fn a_function_written_as_a_field_is_refused() {
    run_test(async {
        let reads = owned(&[
            "SELECT (0::float8).pg_sleep AS n",
            "SELECT ('.').pg_ls_dir AS n",
            "SELECT ('a'::text).\"current_setting\" AS n",
            "SELECT (0::float8) . /* a */ pg_sleep AS n",
            "SELECT ((0::float8)).pg_sleep AS n",
            "SELECT (ARRAY['port'])[1].current_setting AS n",
            "SELECT (SELECT 'port'::text).current_setting AS n",
            "SELECT ('00000000-0000-0000-0000-000000000000'::uuid).vote_purge_user_votes AS n",
            "SELECT (x).a.pg_ls_dir AS n FROM (SELECT 1) x",
            "SELECT g.pg_sleep FROM generate_series(0, 0) g",
            "SELECT g.pg_sleep FROM generate_series(0, 0) AS g(n)",
            "SELECT G.\"pg_sleep\" FROM generate_series(0, 0) g",
            "SELECT generate_series.pg_sleep FROM generate_series(0, 0)",
            "SELECT u.current_setting FROM unnest(ARRAY['port']) u",
            "SELECT u.current_setting FROM (SELECT 1) x, LATERAL unnest(ARRAY['port']) u",
            "SELECT 1 AS n FROM unnest(ARRAY['port']) u WHERE u.current_setting IS NOT NULL",
            "SELECT 1 AS n FROM unnest(ARRAY['port']) u ORDER BY u.current_setting",
            // The alias is no column of its function, so this is a call too.
            "SELECT current_setting.current_setting \
             FROM jsonb_array_elements_text('[\"port\"]') current_setting",
            "SELECT current_setting.current_setting FROM unnest(ARRAY['port']) AS current_setting(n)",
            // A value with no parentheses is a function in FROM.
            "SELECT u.current_setting FROM current_user u",
            "SELECT u.current_setting FROM (SELECT 1) x, LATERAL CURRENT_CATALOG u",
            // Named as a column in one place, called in another.
            "SELECT g.current_setting FROM unnest(ARRAY['port']) g WHERE EXISTS \
             (SELECT 1 FROM generate_series(1, 1) AS g(current_setting))",
            // A table's alias in one place, a function's in another.
            "SELECT t.name FROM b365_none t WHERE t.a IN \
             (SELECT t.s FROM unnest(ARRAY['port']) AS t(s))",
            // PostgreSQL cuts a name at 63 bytes.
            "SELECT aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaX.current_setting \
             FROM unnest(ARRAY['port']) \
             aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaY",
        ]);
        let writes = owned(&[
            "UPDATE b365_none SET n = (0::float8).pg_sleep",
            "UPDATE b365_none SET n = u.current_setting FROM unnest(ARRAY['port']) u",
            "DELETE FROM b365_none USING unnest(ARRAY['port']) u WHERE u.current_setting = '1'",
            "INSERT INTO b365_none (n) VALUES (($1).pg_sleep)",
            "INSERT INTO b365_none (n) VALUES ($1.pg_sleep)",
        ]);
        let through = let_through(&reads, &writes).await;
        assert!(through.is_empty(), "{through:#?}");
    });
}

/// A cast to one of the types that name a table, a role or a function looks it
/// up in the server's catalog, which is closed.
#[test]
fn a_cast_that_looks_a_name_up_in_the_catalog_is_refused() {
    run_test(async {
        let database: String = sqlx::query_scalar("SELECT quote_ident(current_database())")
            .fetch_one(&common::shared_app().await.db)
            .await
            .unwrap();
        let reads = owned(&[
            "SELECT 'users'::regclass AS n",
            "SELECT CAST('users' AS RegClass) AS n",
            "SELECT 'users'::pg_catalog.regclass AS n",
            "SELECT 'users'::\"regclass\" AS n",
            "SELECT regclass 'users' AS n",
            "SELECT '{users}'::regclass[] AS n",
            "SELECT '{users}'::_regclass AS n",
            "SELECT 'lower'::regproc AS n",
            "SELECT 'trovato'::regrole AS n",
            "SELECT r.a FROM jsonb_to_record('{\"a\": \"users\"}') AS r(a regclass)",
            "SELECT 'nobody=r/trovato'::aclitem AS n",
            "SELECT '{nobody=r/trovato}'::aclitem[] AS n",
            // The row of a catalog table has columns of those types.
            "SELECT r.aggfnoid FROM jsonb_populate_record(NULL::pg_aggregate, '{}') r",
            "SELECT r.aggfnoid FROM jsonb_populate_record(CAST(NULL AS pg_catalog.pg_aggregate), '{}') r",
            "SELECT to_jsonb(NULL::\"pg_aggregate\") AS n",
            "SELECT NULL::_pg_aggregate AS n",
            "SELECT NULL::information_schema.tables AS n",
            "SELECT r.a FROM jsonb_to_record('{}') AS r(a pg_aggregate)",
            // Behind a column with the name of a word, and a database's name.
            "SELECT r.value FROM jsonb_to_record('{}') AS r(value pg_aggregate)",
            "SELECT r.first FROM jsonb_to_record('{}') AS r(first pg_catalog.pg_type)",
            &format!("SELECT NULL::{database}.pg_catalog.pg_aggregate AS n"),
            &format!("SELECT CAST(NULL AS {database}.pg_catalog.pg_aggregate) AS n"),
            &format!("SELECT NULL::{database}.information_schema.tables AS n"),
        ]);
        let through = let_through(&reads, &[]).await;
        assert!(through.is_empty(), "{through:#?}");
    });
}

/// `id ISNULL` is a test to PostgreSQL and a label to the parser, so a site's
/// own host would run another statement than the network's.
#[test]
fn a_test_the_parser_takes_for_a_label_is_refused() {
    run_test(async {
        let policy = raw_policy();
        let label = "SELECT t.id IsNull FROM (SELECT 1 AS id) t";
        assert_eq!(query_raw(&policy, label, &json!([])).await, REFUSED);
        for sql in [
            "SELECT t.id IS NULL AS \"isnull\" FROM (SELECT 1 AS id) t",
            // The parser knows this one for what it is.
            "SELECT t.id NOTNULL FROM (SELECT 1 AS id) t",
        ] {
            assert!(query_raw(&policy, sql, &json!([])).await > 0, "{sql}");
        }
    });
}

/// What a plugin author writes, one statement for each shape that has a name
/// before a parenthesis or after a dot.
#[test]
fn ordinary_statements_run() {
    run_test(async {
        let policy = raw_policy();
        let mut stopped = Vec::new();
        for sql in [
            "SELECT count(*) AS n, sum(x) AS s, max(x) AS m, avg(x) AS a FROM generate_series(1, 3) x",
            "SELECT COUNT(DISTINCT x) FILTER (WHERE x > 1) AS n FROM generate_series(1, 3) AS g(x)",
            "SELECT Lower('A') AS a, \"upper\"('a') AS b, pg_catalog.length('a') AS c",
            "SELECT coalesce(NULL, 1) AS a, nullif(1, 2) AS b, greatest(1, 2) AS c, least(1, 2) AS d",
            "SELECT EXTRACT(EPOCH FROM now())::bigint AS n, date_trunc('day', now()) AS d",
            "SELECT substring('abc' FROM 2 FOR 1) AS a, trim(both 'x' FROM 'xax') AS b, \
             position('b' IN 'abc') AS c, overlay('abc' PLACING 'x' FROM 2) AS d, left('abc', 1) AS e",
            "SELECT current_date AS a, CURRENT_TIMESTAMP AS b, current_user AS c, localtime AS d",
            "SELECT now() AT TIME ZONE 'UTC' AS a, now() + make_interval(days => 1) AS b, \
             interval '1 day' AS c, now() AT TIME ZONE ('U' || 'TC') AS d",
            "SELECT 1.5::numeric(10, 2) AS a, 'abc'::varchar(2) AS b, CAST('a' AS character varying(5)) AS c, \
             CAST(now() AS timestamp(0)) AS d, 'a'::char(3) AS e",
            "SELECT to_char(now(), 'YYYY') AS a, to_date('2026', 'YYYY') AS b, to_number('1', '9') AS c",
            "SELECT jsonb_build_object('a', 1) AS a, to_jsonb(1) AS b, jsonb_agg(x ORDER BY x) AS c, \
             jsonb_set('{}', '{a}', '1') AS d FROM generate_series(1, 2) x",
            "SELECT e.key, e.value FROM jsonb_each('{\"a\": 1}') e",
            "SELECT e.k, e.v FROM jsonb_each_text('{\"a\": 1}') AS e(k, v)",
            "SELECT (jsonb_each('{\"a\": 1}')).key AS k, (jsonb_each('{\"a\": 1}')).value AS v",
            "SELECT e.value FROM jsonb_array_elements_text('[\"a\"]') e",
            "SELECT t.v, t.ordinality FROM unnest(ARRAY[1]) WITH ORDINALITY AS t(v, ordinality)",
            "SELECT t.v, t.i FROM unnest(ARRAY[1]) WITH ORDINALITY t(v, i)",
            "SELECT g.g FROM generate_series(1, 2) g",
            "SELECT generate_series.generate_series FROM generate_series(1, 2)",
            "SELECT r.a, r.b FROM jsonb_to_record('{\"a\": 1}') AS r(a int, b numeric(4, 1))",
            "SELECT r.a FROM jsonb_to_recordset('[{\"a\": 1}]') AS r(a int)",
            "SELECT x.n, y.m FROM (SELECT 1 AS n) x JOIN LATERAL (SELECT x.n AS m) y ON (true)",
            "SELECT x.dblink, x.regular FROM (SELECT 1 AS dblink, 2 AS regular) x",
            "WITH c(n) AS (SELECT 1), d (n, m) AS (SELECT 1, 2) SELECT c.n, d.m FROM c, d",
            "WITH RECURSIVE c(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM c WHERE n < 3) SELECT n FROM c",
            "SELECT v.a, v.b FROM (VALUES (1, 'x'), (2, 'y')) v (a, b) WHERE v.a IN (1, 2) AND NOT (v.a = 2)",
            "SELECT row_number() OVER (PARTITION BY x ORDER BY x) AS n, rank() OVER w AS r, \
             sum(x) OVER (ORDER BY x ROWS BETWEEN 1 PRECEDING AND CURRENT ROW) AS s \
             FROM generate_series(1, 2) x WINDOW w AS (ORDER BY x)",
            "SELECT percentile_cont(0.5) WITHIN GROUP (ORDER BY x) AS n FROM generate_series(1, 3) x",
            "SELECT x, count(*) AS n FROM generate_series(1, 2) x GROUP BY GROUPING SETS ((x), ())",
            "SELECT x, grouping(x) AS g FROM generate_series(1, 2) x GROUP BY ROLLUP (x)",
            "SELECT x, count(*) AS n FROM generate_series(1, 2) x GROUP BY CUBE (x)",
            "SELECT to_tsvector('english', 'a dog') @@ plainto_tsquery('english', 'dogs') AS n, \
             ts_rank(to_tsvector('a'), to_tsquery('a')) AS r, ts_headline('a', to_tsquery('a')) AS h, \
             to_tsvector('english'::regconfig, 'a') AS v",
            "SELECT 1 AS n WHERE EXISTS (SELECT 1) AND 1 = ANY (ARRAY[1]) AND 1 = ALL (ARRAY[1]) \
             AND 'a' LIKE ('a') AND 1 BETWEEN (0) AND (2) AND (1, 2) IN ((1, 2))",
            "SELECT pg_advisory_xact_lock(hashtext('b365')) AS n, pg_try_advisory_xact_lock(3652) AS m",
            "SELECT gen_random_uuid() AS a, md5('a') AS b, encode(sha256('a'), 'hex') AS c, random() AS d",
            "SELECT regexp_replace('a1', '[0-9]', '') AS a, split_part('a-b', '-', 1) AS b, \
             string_to_array('a,b', ',') AS c, array_to_string(ARRAY['a'], ',') AS d, format('%s', 1) AS e",
            "SELECT abs(-1) AS a, round(1.5) AS b, ceil(1.2) AS c, floor(1.2) AS d, mod(5, 2) AS e, \
             power(2, 2) AS f",
            "SELECT ROW(1, 2) = ROW(1, 2) AS a, (1, 2) = (1, 2) AS b",
            "SELECT 1 AS n UNION (SELECT 2) EXCEPT (SELECT 3) LIMIT (1) OFFSET (0)",
            "SELECT DISTINCT ON (x) x FROM generate_series(1, 2) x ORDER BY x",
            "SELECT 1 AS n FROM (SELECT 1 AS a) x JOIN (SELECT 1 AS a) y USING (a)",
            "SELECT CASE WHEN (true) THEN (1) ELSE (2) END AS n",
            "SELECT (now(), now()) OVERLAPS (now(), now()) AS n",
            "SELECT JSON_OBJECT('a' VALUE (1 + 2)) AS n",
            "SELECT sum(x) OVER (ORDER BY x GROUPS (1) PRECEDING) AS n FROM generate_series(1, 2) x",
            "SELECT int8('1') AS a, text(1.5::numeric) AS b, timezone('UTC', now()) AS c, \
             host('10.0.0.1'::inet) AS d",
            "SELECT x.count, x.date, x.name FROM (SELECT 1 AS count, 2 AS date, 3 AS name) x",
        ] {
            let code = query_raw(&policy, sql, &json!([])).await;
            if code <= 0 {
                stopped.push(format!("{sql} answered {code}"));
            }
        }
        // The guard alone: the tables are not there.
        for sql in [
            "DELETE FROM b365_none WHERE id IN (SELECT id FROM b365_none TABLESAMPLE BERNOULLI (10))",
            "INSERT INTO b365_none (a, b) VALUES (1, now()) ON CONFLICT (a) DO UPDATE SET b = EXCLUDED.b",
            "INSERT INTO public.b365_none (a) SELECT x FROM generate_series(1, 2) x RETURNING (a)",
            "INSERT INTO b365_none AS t (a) VALUES (1) ON CONFLICT (a) DO UPDATE SET a = t.a + 1",
            "INSERT INTO \"b365_none\" (a) VALUES (1) ON CONFLICT (a, b) DO NOTHING",
            "INSERT INTO b365_none(a) VALUES($1::uuid),($2)",
            "UPDATE b365_none SET (a, b) = (1, 2) WHERE id IN (SELECT id FROM b365_none)",
            "UPDATE b365_none t SET a = r.a FROM jsonb_populate_record(NULL::b365_none, $1) r WHERE t.id = r.id",
            "UPDATE b365_none SET fields = fields || jsonb_build_object('a', $2::bigint) WHERE NOT (fields ? 'a')",
            "DELETE FROM b365_none t USING b365_other o WHERE o.id = t.id AND t.dblink = 1",
        ] {
            if let Err(e) = sql_guard::check_execute_raw(sql, &policy) {
                stopped.push(format!("{sql}: {e}"));
            }
        }
        assert!(stopped.is_empty(), "{stopped:#?}");
    });
}

/// The refusal says which function, and where the list is.
#[test]
fn the_refusal_names_the_function() {
    for (sql, name) in [
        ("SELECT pg_sleep(4)", "pg_sleep"),
        (
            "SELECT * FROM Query_To_XML('x', true, false, '') q",
            "query_to_xml",
        ),
        (
            "SELECT * FROM (SELECT 1) x, LATERAL ts_stat('SELECT 1') q",
            "ts_stat",
        ),
        ("SELECT public.lower('A')", "public.lower"),
        ("SELECT xmlconcat('<a/>')", "xmlconcat"),
        ("SELECT (0::float8).pg_sleep", "pg_sleep"),
        (
            "SELECT g.pg_sleep FROM generate_series(1, 2) g",
            "g.pg_sleep",
        ),
    ] {
        let refusal = sql_guard::check_query_raw(sql, &raw_policy())
            .expect_err(sql)
            .to_string();
        assert!(
            refusal.contains(name) && refusal.contains("docs/plugin-capabilities.md"),
            "{sql}: {refusal}"
        );
    }
}

/// What the server's own catalog says of the listed functions.
///
/// PostgreSQL marks a function that runs SQL text, or changes anything, as
/// volatile and unsafe in a parallel query, and one that reads the session as
/// restricted there. So a name that is mistyped, or that has one such function
/// among several, is found here.
#[test]
fn the_list_holds_only_plain_functions_the_server_has() {
    run_test(async {
        let app = common::shared_app().await;
        let listed: Vec<&str> = sql_functions::ALLOWED.to_vec();
        let missing: Vec<String> = sqlx::query_scalar(
            "SELECT n FROM unnest($1::text[]) n WHERE NOT EXISTS (SELECT 1 FROM pg_proc \
             WHERE proname = n AND pronamespace = 'pg_catalog'::regnamespace) ORDER BY 1",
        )
        .bind(&listed)
        .fetch_all(&app.db)
        .await
        .unwrap();
        assert!(missing.is_empty(), "not functions: {missing:?}");

        let marked: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT proname::text FROM pg_proc \
             WHERE proname = ANY($1) AND pronamespace = 'pg_catalog'::regnamespace \
               AND (provolatile = 'v' OR proparallel <> 's' OR prosecdef \
                    OR prolang NOT IN (SELECT oid FROM pg_language WHERE lanname IN ('internal', 'sql')) \
                    OR EXISTS (SELECT 1 FROM unnest(proargtypes) a WHERE a IN \
                       ('regclass'::regtype, 'regproc'::regtype, 'regrole'::regtype, \
                        'internal'::regtype, 'cstring'::regtype, 'refcursor'::regtype))) \
             ORDER BY 1",
        )
        .bind(&listed)
        .fetch_all(&app.db)
        .await
        .unwrap();
        assert_eq!(
            marked,
            [
                // Of a transaction id, against this transaction's.
                "age",
                // A new value for each call.
                "clock_timestamp",
                "gen_random_uuid",
                // A lock that ends with the transaction.
                "pg_advisory_xact_lock",
                "pg_advisory_xact_lock_shared",
                "pg_try_advisory_xact_lock",
                "pg_try_advisory_xact_lock_shared",
                "random",
            ],
            "read what each does before it is let in"
        );

        // A function with one named result names its column itself.
        let names_its_column: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT proname::text FROM pg_proc \
             WHERE proname = ANY($1) AND pronamespace = 'pg_catalog'::regnamespace \
               AND (SELECT count(*) FROM unnest(proargmodes) m WHERE m IN ('o', 'b', 't')) = 1 \
             ORDER BY 1",
        )
        .bind(&listed)
        .fetch_all(&app.db)
        .await
        .unwrap();
        assert_eq!(names_its_column, sql_functions::NAMES_ITS_COLUMN);
    });
}

/// The words let through beside the list name no function that does more than
/// compute, in PostgreSQL or among the kernel's own, and no function of the
/// kernel's has a listed name.
#[test]
fn no_word_let_through_is_the_name_of_another_function() {
    run_test(async {
        let db = common::migrated_db::migrated_scratch_db("raw_functions").await;
        let words: Vec<&str> = [
            sql_functions::KEYWORD_FUNCTIONS,
            sql_functions::GRAMMAR,
            sql_functions::FIELDS,
        ]
        .concat();
        // PostgreSQL has a plain cast named like most types, and `like`.
        let found: Vec<String> = sqlx::query_scalar(
            "SELECT p.oid::regprocedure::text FROM pg_proc p \
             WHERE p.proname = ANY($1) AND NOT ('internal'::regtype = ANY(p.proargtypes)) \
               AND (p.provolatile = 'v' OR p.proparallel <> 's' \
                    OR p.pronamespace <> 'pg_catalog'::regnamespace) ORDER BY 1",
        )
        .bind(&words)
        .fetch_all(db.pool())
        .await
        .unwrap();
        assert!(found.is_empty(), "{found:?}");

        let others = sql_functions::OtherFunctions::read(db.pool())
            .await
            .unwrap();
        assert!(others.named.contains("vote_purge_user_votes"));
        assert!(others.of_a_row.is_empty(), "{:?}", others.of_a_row);
        let shadowing: Vec<String> = sqlx::query_scalar(
            "SELECT p.oid::regprocedure::text FROM pg_proc p \
             WHERE p.proname = ANY($1) AND p.pronamespace <> 'pg_catalog'::regnamespace \
               AND NOT EXISTS (SELECT 1 FROM pg_depend d WHERE d.objid = p.oid AND d.deptype = 'e') \
             ORDER BY 1",
        )
        .bind(sql_functions::ALLOWED)
        .fetch_all(db.pool())
        .await
        .unwrap();
        assert!(shadowing.is_empty(), "{shadowing:?}");
    });
}

/// A name after a table's is not judged, because the argument would be a whole
/// row. This holds while every function that takes one of any type is plain,
/// and the kernel has none that takes a row of its own.
#[test]
fn no_function_that_takes_a_whole_row_does_anything() {
    run_test(async {
        let db = common::migrated_db::migrated_scratch_db("row_functions").await;
        let found: Vec<String> = sqlx::query_scalar(
            "SELECT p.oid::regprocedure::text FROM pg_proc p \
             JOIN pg_type t ON t.oid = p.proargtypes[0] \
             WHERE p.pronargs >= 1 AND p.pronargs - p.pronargdefaults <= 1 \
               AND (t.typtype = 'c' OR t.typname IN \
                    ('record', 'any', 'anyelement', 'anynonarray', 'anycompatible', \
                     'anycompatiblenonarray')) \
               AND (p.provolatile = 'v' OR p.proparallel = 'u' \
                    OR p.pronamespace <> 'pg_catalog'::regnamespace) \
             ORDER BY 1",
        )
        .fetch_all(db.pool())
        .await
        .unwrap();
        assert!(found.is_empty(), "{found:?}");
    });
}

/// What a plugin's migration, an administrator or an extension adds is read,
/// and of an extension only what can change something.
#[test]
fn functions_that_are_not_postgresqls_are_known() {
    run_test(async {
        let db = common::migrated_db::migrated_scratch_db("other_functions").await;
        let before = sql_functions::OtherFunctions::read(db.pool())
            .await
            .unwrap();
        for sql in [
            "CREATE FUNCTION lower(varchar) RETURNS text LANGUAGE sql AS $$ SELECT 'x' $$",
            "CREATE FUNCTION b365_row(anyelement) RETURNS text LANGUAGE sql AS $$ SELECT 'x' $$",
            "CREATE TABLE b365_t (a int)",
            "CREATE FUNCTION b365_of_t(b365_t) RETURNS text LANGUAGE sql IMMUTABLE AS $$ SELECT 'x' $$",
            "CREATE DOMAIN b365_d AS b365_t",
            "CREATE DOMAIN b365_dd AS b365_d",
            "CREATE FUNCTION b365_of_d(b365_dd) RETURNS text LANGUAGE sql AS $$ SELECT 'x' $$",
            "CREATE FUNCTION b365_of_many(VARIADIC b365_t[]) RETURNS text LANGUAGE sql AS $$ SELECT 'x' $$",
            // Without an argument: PostgreSQL has no `upper()`, and has `now()`.
            "CREATE FUNCTION upper() RETURNS text LANGUAGE sql AS $$ SELECT 'x' $$",
            "CREATE FUNCTION now() RETURNS text LANGUAGE sql AS $$ SELECT 'x' $$",
        ] {
            sqlx::query(sql).execute(db.pool()).await.unwrap();
        }
        let after = sql_functions::OtherFunctions::read(db.pool())
            .await
            .unwrap();
        let sorted = |now: &std::collections::HashSet<String>,
                      then: &std::collections::HashSet<String>| {
            let mut new: Vec<String> = now.difference(then).cloned().collect();
            new.sort();
            new
        };
        assert_eq!(
            sorted(&after.named, &before.named),
            [
                "b365_of_d",
                "b365_of_many",
                "b365_of_t",
                "b365_row",
                "lower",
                "upper"
            ]
        );
        assert_eq!(
            sorted(&after.of_a_row, &before.of_a_row),
            ["b365_of_d", "b365_of_many", "b365_of_t", "b365_row"]
        );
        // pgvector's `avg` and `sum`, where the database has it, change nothing.
        assert!(!before.named.contains("avg") && !before.named.contains("sum"));
    });
}

/// A cast runs a function too. None of PostgreSQL's does more than compute.
#[test]
fn no_cast_does_anything_but_compute() {
    run_test(async {
        let app = common::shared_app().await;
        let found: Vec<String> = sqlx::query_scalar(
            "SELECT p.oid::regprocedure::text FROM pg_proc p \
             WHERE (p.oid IN (SELECT castfunc FROM pg_cast) \
                    OR p.oid IN (SELECT typinput FROM pg_type UNION SELECT typoutput FROM pg_type)) \
               AND (p.provolatile = 'v' OR p.proparallel = 'u') ORDER BY 1",
        )
        .fetch_all(&app.db)
        .await
        .unwrap();
        assert!(found.is_empty(), "{found:?}");
    });
}

/// The guide lists the functions, each once and no other.
#[test]
fn the_plugin_guide_lists_every_function() {
    let guide = std::fs::read_to_string(common::project_root().join("docs/plugin-capabilities.md"))
        .unwrap();
    let section = guide
        .split_once("<!-- functions -->")
        .and_then(|(_, rest)| rest.split_once("<!-- /functions -->"))
        .expect("the guide has the list between its two marks")
        .0;
    let mut written: Vec<&str> = section.split('`').skip(1).step_by(2).collect();
    written.sort_unstable();
    let mut listed = [sql_functions::ALLOWED, sql_functions::KEYWORD_FUNCTIONS].concat();
    listed.sort_unstable();
    assert_eq!(written, listed);
}
