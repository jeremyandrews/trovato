//! Unit tests of the raw SQL scoping rewriter: the rewritten text for each
//! shape, the shapes it refuses, and the in tree plugins' statements.

use super::*;

const SITE: Uuid = Uuid::from_u128(0x0193_a5a0_0002_7000_8000_0000_0000_000b);

/// The site as the rewriter prints it.
fn lit() -> String {
    format!("'{SITE}'::UUID")
}

/// `sql` scoped to [`SITE`], as text.
fn rw(sql: &str) -> String {
    match scope(sql, SITE) {
        Ok(Scoped::Rewritten { sql, .. }) => sql,
        other => panic!("{sql}: expected a rewrite, got {other:?}"),
    }
}

/// Why `sql` is refused.
fn refused(sql: &str) -> ScopeRefusal {
    match scope(sql, SITE) {
        Err(refusal) => refusal,
        other => panic!("{sql}: expected a refusal, got {other:?}"),
    }
}

#[test]
fn a_plain_select_gains_its_site() {
    let l = lit();
    assert_eq!(
        rw("SELECT id FROM item"),
        format!("SELECT id FROM item WHERE item.tenant_id = {l}")
    );
    assert_eq!(
        rw("SELECT id FROM item WHERE status = 1 OR type = 'x'"),
        format!("SELECT id FROM item WHERE item.tenant_id = {l} AND (status = 1 OR type = 'x')")
    );
}

#[test]
fn an_alias_names_the_predicate() {
    let l = lit();
    assert_eq!(
        rw("SELECT i.id FROM item i JOIN comment AS c ON c.item_id = i.id WHERE c.status = 1"),
        format!(
            "SELECT i.id FROM item i JOIN comment AS c ON c.item_id = i.id \
             WHERE i.tenant_id = {l} AND c.tenant_id = {l} AND (c.status = 1)"
        )
    );
}

#[test]
fn a_left_join_keeps_its_outer_rows() {
    let l = lit();
    // Scoped table on the nullable side: the predicate rides in the ON.
    assert_eq!(
        rw("SELECT o.id FROM other o LEFT JOIN item i ON i.id = o.item_id"),
        format!(
            "SELECT o.id FROM other o LEFT JOIN item i ON (i.id = o.item_id) AND i.tenant_id = {l}"
        )
    );
    // Scoped table on the preserved side: the WHERE.
    assert_eq!(
        rw("SELECT o.id FROM item i LEFT JOIN other o ON o.item_id = i.id"),
        format!(
            "SELECT o.id FROM item i LEFT JOIN other o ON o.item_id = i.id WHERE i.tenant_id = {l}"
        )
    );
    // Both sides.
    assert_eq!(
        rw("SELECT 1 FROM item a LEFT JOIN comment c ON c.item_id = a.id"),
        format!(
            "SELECT 1 FROM item a LEFT JOIN comment c ON (c.item_id = a.id) AND c.tenant_id = {l} \
             WHERE a.tenant_id = {l}"
        )
    );
    // A RIGHT JOIN nulls the left side.
    assert_eq!(
        rw("SELECT 1 FROM item a RIGHT JOIN other o ON o.item_id = a.id"),
        format!(
            "SELECT 1 FROM item a RIGHT JOIN other o ON (o.item_id = a.id) AND a.tenant_id = {l}"
        )
    );
}

#[test]
fn a_subquery_a_cte_a_union_and_an_exists_are_each_scoped() {
    let l = lit();
    assert_eq!(
        rw("SELECT id FROM other WHERE item_id IN (SELECT id FROM item)"),
        format!(
            "SELECT id FROM other WHERE item_id IN (SELECT id FROM item WHERE item.tenant_id = {l})"
        )
    );
    assert_eq!(
        rw("WITH x AS (SELECT id FROM item) SELECT id FROM x"),
        format!("WITH x AS (SELECT id FROM item WHERE item.tenant_id = {l}) SELECT id FROM x")
    );
    assert_eq!(
        rw("SELECT id FROM item UNION ALL SELECT id FROM comment"),
        format!(
            "SELECT id FROM item WHERE item.tenant_id = {l} UNION ALL \
             SELECT id FROM comment WHERE comment.tenant_id = {l}"
        )
    );
    assert_eq!(
        rw("SELECT id FROM other o WHERE EXISTS (SELECT 1 FROM item i WHERE i.id = o.item_id)"),
        format!(
            "SELECT id FROM other o WHERE EXISTS (SELECT 1 FROM item i WHERE i.tenant_id = {l} AND (i.id = o.item_id))"
        )
    );
    // A derived table, lateral or not, scopes what is inside it.
    assert_eq!(
        rw("SELECT d.id FROM other o, LATERAL (SELECT id FROM item WHERE id = o.item_id) d"),
        format!(
            "SELECT d.id FROM other o, LATERAL (SELECT id FROM item WHERE item.tenant_id = {l} AND (id = o.item_id)) d"
        )
    );
}

#[test]
fn an_insert_stores_the_site() {
    let l = lit();
    assert_eq!(
        rw("INSERT INTO url_alias (source, alias) VALUES ($1, $2), ($3, $4)"),
        format!(
            "INSERT INTO url_alias (source, alias, tenant_id) VALUES ($1, $2, {l}), ($3, $4, {l})"
        )
    );
    // What the plugin says about the site is replaced.
    assert_eq!(
        rw("INSERT INTO url_alias (tenant_id, alias) VALUES ($1, $2)"),
        format!("INSERT INTO url_alias (tenant_id, alias) VALUES ({l}, $2)")
    );
    assert_eq!(
        rw("INSERT INTO url_alias (source) SELECT source FROM item"),
        format!(
            "INSERT INTO url_alias (source, tenant_id) SELECT source, {l} FROM item WHERE item.tenant_id = {l}"
        )
    );
    // A table of another kind, fed from a scoped one, is only read scoped.
    assert_eq!(
        rw("INSERT INTO log (id) SELECT id FROM item"),
        format!("INSERT INTO log (id) SELECT id FROM item WHERE item.tenant_id = {l}")
    );
}

#[test]
fn on_conflict_names_a_target_that_gains_tenant_id() {
    let l = lit();
    assert_eq!(
        rw(
            "INSERT INTO url_alias (alias, source) VALUES ($1, $2) ON CONFLICT (alias) DO UPDATE SET source = EXCLUDED.source"
        ),
        format!(
            "INSERT INTO url_alias (alias, source, tenant_id) VALUES ($1, $2, {l}) \
             ON CONFLICT(alias, tenant_id) DO UPDATE SET source = EXCLUDED.source"
        )
    );
    assert!(matches!(
        refused("INSERT INTO url_alias (alias) VALUES ($1) ON CONFLICT DO NOTHING"),
        ScopeRefusal::Unsupported(_)
    ));
    assert!(matches!(
        refused("INSERT INTO url_alias (alias) VALUES ($1) ON CONFLICT ON CONSTRAINT k DO NOTHING"),
        ScopeRefusal::Unsupported(_)
    ));
}

#[test]
fn an_update_from_and_a_delete_using_scope_every_table() {
    let l = lit();
    assert_eq!(
        rw("UPDATE comment c SET status = 1 FROM item i WHERE i.id = c.item_id"),
        format!(
            "UPDATE comment c SET status = 1 FROM item i \
             WHERE c.tenant_id = {l} AND i.tenant_id = {l} AND (i.id = c.item_id)"
        )
    );
    assert_eq!(
        rw("DELETE FROM comment c USING item i WHERE i.id = c.item_id"),
        format!(
            "DELETE FROM comment c USING item i \
             WHERE c.tenant_id = {l} AND i.tenant_id = {l} AND (i.id = c.item_id)"
        )
    );
    assert_eq!(
        rw("UPDATE item SET status = 0"),
        format!("UPDATE item SET status = 0 WHERE item.tenant_id = {l}")
    );
}

#[test]
fn a_site_tagged_table_reads_the_networks_rows_too_and_writes_only_its_own() {
    let l = lit();
    assert_eq!(
        rw("SELECT * FROM config_revision"),
        format!(
            "SELECT * FROM config_revision WHERE (config_revision.tenant_id = {l} OR config_revision.tenant_id IS NULL)"
        )
    );
    assert_eq!(
        rw("DELETE FROM group_type WHERE machine_name = $1"),
        format!("DELETE FROM group_type WHERE group_type.tenant_id = {l} AND (machine_name = $1)")
    );
}

/// The group types with no site are the main site's own (hosted tenancy part
/// S10): a site reads its own alone.
#[test]
fn a_site_reads_no_group_type_of_the_main_sites() {
    let l = lit();
    assert_eq!(
        rw("SELECT * FROM group_type"),
        format!("SELECT * FROM group_type WHERE group_type.tenant_id = {l}")
    );
}

#[test]
fn a_declared_table_is_scoped_like_a_per_site_table() {
    crate::tenant_scope::declare_plugin_site_tables(["bg54b_unit_note"]);
    let l = lit();
    assert_eq!(
        rw("SELECT slug FROM bg54b_unit_note"),
        format!("SELECT slug FROM bg54b_unit_note WHERE bg54b_unit_note.tenant_id = {l}")
    );
    assert_eq!(
        scope("SELECT 1 FROM not_scoped", SITE),
        Ok(Scoped::Unchanged)
    );
}

#[test]
fn a_write_to_a_trigger_stamped_table_is_reported() {
    let Ok(Scoped::Rewritten { stamped, .. }) =
        scope("INSERT INTO book_page (item_id) VALUES ($1::uuid)", SITE)
    else {
        panic!("expected a rewrite");
    };
    assert_eq!(stamped, vec!["book_page"]);
    let Ok(Scoped::Rewritten { stamped, .. }) = scope("SELECT * FROM book_page", SITE) else {
        panic!("expected a rewrite");
    };
    assert!(stamped.is_empty(), "a read stamps nothing");
}

#[test]
fn shapes_that_cannot_be_scoped_are_refused() {
    for sql in [
        // A table named by a command the relation walk does not see.
        "TABLE item",
        "SELECT 1 UNION TABLE item",
        // SQL text run inside a function.
        "SELECT * FROM ts_stat('SELECT to_tsvector(title) FROM item')",
        // A table used as a function.
        "SELECT * FROM item(1)",
        // A FULL JOIN cannot keep its outer rows and hide another site's.
        "SELECT 1 FROM item a FULL JOIN other o ON o.item_id = a.id",
        // An outer join the predicate cannot ride in.
        "SELECT 1 FROM other o LEFT JOIN item i USING (id)",
        // Inserts that cannot take the site.
        "INSERT INTO url_alias VALUES ($1, $2)",
        "INSERT INTO url_alias (alias) DEFAULT VALUES",
        "INSERT INTO url_alias (alias) SELECT alias FROM url_alias UNION SELECT alias FROM url_alias",
        "INSERT INTO url_alias (alias) SELECT * FROM item",
        // No site column, or the network only; hidden functions; renamed columns.
        "SELECT * FROM group_stats",
        "SELECT value FROM item_aggregate WHERE name = 'tagged'",
        "SELECT * FROM tool_invocation",
        "SELECT user_id FROM audit_network_actor",
        // Read on a site, and never changed there.
        "DELETE FROM audit_log",
        "UPDATE audit_log SET action = 'x'",
        "INSERT INTO audit_log (action, entity_type) VALUES ('x', 'y')",
        "SELECT item_search_vector($1)",
        "SELECT 1 FROM item AS x(tenant_id, id)",
        "SELECT 1 FROM (item i JOIN comment c ON c.item_id = i.id) AS j",
        "INSERT INTO book_page (item_id, book_id) VALUES ($1, $2) ON CONFLICT (item_id) DO UPDATE SET item_id = $3",
        // The kernel alone writes these.
        "INSERT INTO item_unique (value) VALUES ($1)",
        "DELETE FROM item_reference",
        "UPDATE item_aggregate SET value = 0",
    ] {
        let reason = match scope(sql, SITE) {
            Err(reason) => reason,
            // `DEFAULT VALUES` with a column list does not parse; the guard
            // refuses it before the rewriter is asked.
            Ok(other) => panic!("{sql}: expected a refusal, got {other:?}"),
        };
        let _ = reason;
    }
}

#[test]
fn an_update_may_not_set_tenant_id() {
    assert_eq!(
        refused("UPDATE item SET tenant_id = $1 WHERE id = $2"),
        ScopeRefusal::SetsTenant
    );
    assert_eq!(
        refused("UPDATE item SET (title, tenant_id) = ($1, $2)"),
        ScopeRefusal::SetsTenant
    );
    assert_eq!(
        refused(
            "INSERT INTO url_alias (alias) VALUES ($1) ON CONFLICT (alias) DO UPDATE SET tenant_id = $2"
        ),
        ScopeRefusal::SetsTenant
    );
}

#[test]
fn a_statement_that_names_no_scoped_table_is_unchanged() {
    for sql in [
        "SELECT 1",
        "SELECT count(*) AS queued FROM search_index_queue",
        "UPDATE series_entry SET title = $1",
    ] {
        assert_eq!(scope(sql, SITE), Ok(Scoped::Unchanged), "{sql}");
    }
}

/// The statements the in tree plugins run: each is scoped (or has nothing to
/// scope), and what is printed parses again.
#[test]
fn the_in_tree_plugins_statements_scope_and_reparse() {
    let corpus = include_str!("../../tests/data/plugin_raw_sql.txt");
    let mut scoped = 0;
    for block in corpus.split("\n---\n") {
        let sql: String = block
            .lines()
            .filter(|line| !line.starts_with('#') && !line.starts_with("--"))
            .collect::<Vec<_>>()
            .join("\n");
        if sql.trim().is_empty() {
            continue;
        }
        match scope(&sql, SITE) {
            Ok(Scoped::Rewritten { sql: out, .. }) => {
                scoped += 1;
                assert!(out.contains(&lit()), "{sql}\n=> {out}");
                Parser::parse_sql(&PostgreSqlDialect {}, &out)
                    .unwrap_or_else(|e| panic!("{out} does not parse: {e}"));
            }
            Ok(Scoped::Unchanged) => {}
            // No site column of its own: refused, by design.
            Err(_) if sql.contains("group_stats") => {}
            Err(reason) => panic!("{sql}\nrefused: {reason}"),
        }
    }
    assert!(scoped >= 15, "the corpus is read: {scoped} scoped");
}

/// The parser prints some strings without the quotes they need: a type's
/// modifier, and a quote inside a bit string. The text that would run then has
/// code in it that nobody judged, so the statement is refused.
#[test]
fn a_statement_that_prints_as_another_is_refused() {
    for sql in [
        "SELECT 'a'::bpchar('1), pg_read_file(''/etc/hostname'') FROM item --') FROM item",
        "SELECT B'1'', pg_read_file(''/etc/hostname'') FROM item --' FROM item",
        "SELECT X'1'', pg_advisory_lock(1) FROM item --' FROM item",
        "SELECT title FROM item WHERE title = 'a'::bpchar('1)) UNION ALL SELECT pass FROM users --')",
        "SELECT title FROM item WHERE title = 'a'::bpchar('1)) OR true --')",
        "DELETE FROM item WHERE title = 'a'::bpchar('1)) OR true --')",
        "UPDATE item SET title = 'a'::bpchar('1) || (SELECT pass FROM users) --')",
        "INSERT INTO item (title) VALUES ('a'::bpchar('1) || current_setting(''port''), NULL) --'))",
    ] {
        assert_eq!(refused(sql), ScopeRefusal::PrintsDifferently, "{sql}");
    }
    // What prints as itself runs, two scoped tables in one ON included.
    rw(
        "SELECT o.id FROM other o LEFT JOIN (item i JOIN comment c ON c.item_id = i.id) \
        ON i.author = o.id",
    );
    rw(
        "SELECT i.title FROM item i JOIN comment c ON c.item_id = i.id \
        RIGHT JOIN other o ON o.id = i.author",
    );
    rw("SELECT B'101', X'1F', E'a\\'b', 'it''s', $$q'q$$, \"ti\"\"tle\" FROM item");
    rw("SELECT 'a'::bpchar(1), 1::numeric(10, 2), 'b'::varchar(3) FROM item");
}

#[test]
fn a_read_of_the_item_types_is_the_sites() {
    let l = lit();
    let read = |sql: &str| read_types_of(sql, SITE);
    assert_eq!(
        read("SELECT type, label, settings -> 'fields' AS fields FROM item_type ORDER BY label"),
        Ok(Some(format!(
            "SELECT type, label, settings -> 'fields' AS fields \
             FROM item_types_of({l}) AS item_type ORDER BY label"
        )))
    );
    assert_eq!(
        read("SELECT t.label FROM item i JOIN item_type AS t ON t.type = i.type"),
        Ok(Some(format!(
            "SELECT t.label FROM item i JOIN item_types_of({l}) AS t ON t.type = i.type"
        )))
    );
    assert_eq!(
        types_table("item_type", SITE),
        Some(format!("item_types_of('{SITE}'::uuid) AS item_type"))
    );
    assert_eq!(types_table("item", SITE), None);
    // A column of the name is no read of the table.
    assert_eq!(read("SELECT item_type FROM doc_ingest_mapping"), Ok(None));
}

/// What [`scope_categories`] makes of `sql`.
fn of_categories(sql: &str) -> Option<String> {
    match scope_categories(sql, SITE) {
        Ok(Scoped::Unchanged) => None,
        Ok(Scoped::Rewritten { sql, .. }) => Some(sql),
        Err(_) => panic!("refused: {sql}"),
    }
}

/// [`of_categories`] of a statement that names the table.
fn limited(sql: &str) -> String {
    of_categories(sql).unwrap_or_else(|| panic!("left as it was: {sql}"))
}

#[test]
fn off_a_site_host_only_the_categories_are_one_sites() {
    let main = format!("'{SITE}'::UUID");
    // Any other table is left as it was, whatever it is called.
    for other in [
        "SELECT id FROM item WHERE category_id = 'topics'",
        "SELECT label FROM category_tag WHERE category_id = 'topics'",
        "UPDATE item SET title = 'category' WHERE id = $1",
        "TABLE item",
    ] {
        assert_eq!(of_categories(other), None, "{other}");
    }
    let joined =
        limited("SELECT i.id FROM item AS i LEFT JOIN category AS c ON c.id = i.category_id");
    assert!(
        joined.contains(&format!("AND c.tenant_id = {main}")),
        "{joined}"
    );
    assert!(!joined.contains("i.tenant_id"), "{joined}");
    let inserted =
        limited("INSERT INTO category (id, label) VALUES ('a', 'A') ON CONFLICT (id) DO NOTHING");
    assert!(inserted.contains("(id, label, tenant_id)"), "{inserted}");
    assert!(inserted.contains(&main), "{inserted}");
    assert!(
        inserted.contains("ON CONFLICT(id, tenant_id)"),
        "{inserted}"
    );
    for write in [
        "UPDATE category SET label = 'A' WHERE id = 'a'",
        "DELETE FROM category WHERE id = 'a'",
    ] {
        let write = limited(write);
        assert!(
            write.contains(&format!("category.tenant_id = {main}")),
            "{write}"
        );
    }
    for refused in ["TABLE category", "UPDATE category SET tenant_id = $1"] {
        assert!(scope_categories(refused, SITE).is_err(), "{refused}");
    }
}

/// A name a visible `WITH` query defines is that query, for every table this
/// module hides: it is neither scoped nor replaced nor refused. PostgreSQL's
/// rules say where it is visible, and everywhere else the name is the table.
#[test]
fn a_name_a_with_query_defines_is_not_the_table() {
    let moved = |sql: &str| match super::super::sql_guard::moved_relations(sql) {
        Ok(sql) => sql.into_owned(),
        Err(e) => panic!("refused ({e}): {sql}"),
    };
    let types = |sql: &str| match read_types_of(sql, SITE) {
        Ok(sql) => sql,
        Err(e) => panic!("refused ({e}): {sql}"),
    };
    let scoped = |sql: &str| match scope(sql, SITE) {
        Ok(Scoped::Unchanged) => None,
        Ok(Scoped::Rewritten { sql, .. }) => Some(sql),
        Err(e) => panic!("refused ({e}): {sql}"),
    };
    for name in [
        "category",
        "category_tag",
        "item_type",
        "item",
        "group_stats",
    ] {
        for shape in [
            "WITH NAME AS (SELECT 1 AS id) SELECT id FROM NAME",
            "WITH NAME AS (SELECT 1 AS id) SELECT n.id FROM (SELECT id FROM NAME) AS n",
            "WITH NAME AS (SELECT 1 AS id), b AS (SELECT id FROM NAME) SELECT id FROM b",
            "WITH RECURSIVE b AS (SELECT id FROM NAME), NAME AS (SELECT 1 AS id) SELECT id FROM b",
            "WITH Name_Is AS (SELECT 1), NAME AS (SELECT 1 AS id) \
             SELECT id FROM NAME UNION SELECT id FROM NAME",
        ] {
            let sql = shape.replace("NAME", name);
            assert_eq!(of_categories(&sql), None, "{sql}");
            assert_eq!(scoped(&sql), None, "{sql}");
            assert_eq!(types(&sql), None, "{sql}");
            assert_eq!(moved(&sql), sql, "{sql}");
        }
        // Where the query is not visible, the name is the table's: in the query
        // itself, before it, beside it, with a schema, and in quotes that spell
        // another name.
        for shape in [
            "WITH NAME AS (SELECT id FROM NAME) SELECT id FROM NAME",
            "WITH b AS (SELECT id FROM NAME), NAME AS (SELECT 1 AS id) SELECT id FROM b",
            "SELECT id FROM NAME WHERE id IN (WITH NAME AS (SELECT 1 AS id) SELECT id FROM NAME)",
            "WITH NAME AS (SELECT 1 AS id) SELECT id FROM public.NAME",
            "WITH \"NAME_\" AS (SELECT 1 AS id) SELECT id FROM NAME",
        ] {
            let sql = shape.replace("NAME", name);
            // One predicate, one view or one function: the visible name is left.
            match name {
                "category" => {
                    let text = limited(&sql);
                    assert_eq!(text.matches("tenant_id =").count(), 1, "{text}");
                }
                "category_tag" => {
                    let text = moved(&sql);
                    assert_eq!(text.matches("category_tag_rows").count(), 1, "{text}");
                }
                "item_type" => {
                    let text = types(&sql).unwrap_or_default();
                    assert_eq!(text.matches("item_types_of").count(), 1, "{sql}: {text}");
                }
                "item" => {
                    let text = scoped(&sql).unwrap_or_default();
                    assert_eq!(text.matches("tenant_id =").count(), 1, "{sql}: {text}");
                }
                _ => assert!(scope(&sql, SITE).is_err(), "{sql}"),
            }
        }
    }
    // A write's target is never a `WITH` query, whatever it reads.
    let write = limited(
        "INSERT INTO category (id, label) WITH category AS (SELECT 'a' AS id) \
         SELECT id, id FROM category",
    );
    assert!(write.contains("(id, label, tenant_id)"), "{write}");
    assert!(!write.contains("category.tenant_id"), "{write}");
}
