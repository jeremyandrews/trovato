# Trovato Design: Gather Query Engine

*Section 9 of the v2.1 Design Document*

---

## 9. The Query Builder (Gather Engine)

### What Gather Actually Does

Gather is a query engine that lets you build database queries through a UI. Under the hood, it's a SQL query builder that starts with a base table, adds SELECT columns, WHERE clauses, ORDER BY, JOINs, contextual filters from the URL, LIMIT/OFFSET, then renders the rows through a Tera template chosen by query id or display format, falling back to plain HTML if no template matches.

We use SeaQuery because it builds SQL as an AST rather than string concatenation — safe and dialect-agnostic.

### The Query Definition

```rust
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueryDefinition {
    pub name: String,
    pub base_table: String,
    pub displays: Vec<QueryDisplay>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueryDisplay {
    pub id: String,
    pub display_type: DisplayType,
    pub fields: Vec<QueryField>,
    pub filters: Vec<QueryFilter>,
    pub sorts: Vec<QuerySort>,
    pub relationships: Vec<QueryRelationship>,
    pub arguments: Vec<QueryArgument>,
    pub pager: PagerSettings,
    pub path: Option<String>,
    pub style: StylePlugin,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueryField {
    pub id: String,
    pub table: String,
    pub column: String,
    pub label: Option<String>,
    pub exclude: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueryFilter {
    pub table: String,
    pub column: String,
    pub operator: FilterOperator,
    pub value: serde_json::Value,
    pub exposed: bool,
    pub group: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum FilterOperator {
    Equals, NotEquals, Contains, StartsWith,
    GreaterThan, LessThan,
    GreaterThanOrEqual, LessThanOrEqual,
    In, NotIn, IsNull, IsNotNull, Between,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueryRelationship {
    pub id: String,
    pub base_table: String,
    pub base_column: String,
    pub target_table: String,
    pub target_column: String,
    pub join_type: JoinType,
    pub required: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueryArgument {
    pub table: String,
    pub column: String,
    pub position: usize,
    pub default_action: ArgumentDefault,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ArgumentDefault {
    Ignore, NotFound, Fixed(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuerySort {
    pub table: String,
    pub column: String,
    pub direction: SortDirection,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum SortDirection {
    Asc, Desc,
}
```

### Building the Query

```rust
use sea_query::{Alias, Cond, Expr, Order, PostgresQueryBuilder, Query};

pub struct GatherQueryBuilder;

impl GatherQueryBuilder {
    pub fn build(
        display: &QueryDisplay,
        base_table: &str,
        url_arguments: &[String],
    ) -> Result<(String, Vec<sea_query::Value>), QueryError> {
        let mut query = Query::select();
        let base = Alias::new(base_table);
        query.from(base.clone());

        for field in &display.fields {
            if !is_base_column(&field.column) {
                query.expr_as(
                    Expr::cust(format!(
                        "\"{}\".\"fields\"->'{}'->>'value'",
                        base_table, field.column
                    )),
                    Alias::new(&field.id),
                );
            } else {
                query.column((
                    Alias::new(&field.table),
                    Alias::new(&field.column),
                ));
            }
        }

        for rel in &display.relationships {
            let jt = if rel.required {
                sea_query::JoinType::InnerJoin
            } else {
                sea_query::JoinType::LeftJoin
            };
            query.join(
                jt, Alias::new(&rel.target_table),
                Expr::col((
                    Alias::new(&rel.base_table),
                    Alias::new(&rel.base_column),
                )).equals((
                    Alias::new(&rel.target_table),
                    Alias::new(&rel.target_column),
                )),
            );
        }

        let mut conditions = Cond::all();
        for filter in &display.filters {
            let is_jsonb = !is_base_column(&filter.column);

            // For JSONB fields, the ->> operator always returns text.
            // For numeric comparisons (GT, LT, GTE, LTE, Between), we
            // must cast to the appropriate type. The filter value's JSON
            // type determines the cast: number → ::numeric, else text.
            let needs_numeric_cast = is_jsonb && matches!(
                &filter.operator,
                FilterOperator::GreaterThan
                | FilterOperator::LessThan
                | FilterOperator::GreaterThanOrEqual
                | FilterOperator::LessThanOrEqual
                | FilterOperator::Between
            ) && filter.value.is_number();

            let col_expr = if is_jsonb {
                if needs_numeric_cast {
                    Expr::cust(format!(
                        "(\"{}\".\"fields\"->'{}'->>'value')::numeric",
                        filter.table, filter.column
                    ))
                } else {
                    Expr::cust(format!(
                        "\"{}\".\"fields\"->'{}'->>'value'",
                        filter.table, filter.column
                    ))
                }
            } else {
                Expr::col((
                    Alias::new(&filter.table),
                    Alias::new(&filter.column),
                ))
            };

            let expr = match &filter.operator {
                FilterOperator::Equals =>
                    col_expr.eq(json_to_sea_value(&filter.value)),
                FilterOperator::NotEquals =>
                    col_expr.ne(json_to_sea_value(&filter.value)),
                FilterOperator::Contains => {
                    let s = filter.value.as_str().unwrap_or("");
                    col_expr.like(format!("%{s}%"))
                }
                FilterOperator::StartsWith => {
                    let s = filter.value.as_str().unwrap_or("");
                    col_expr.like(format!("{s}%"))
                }
                FilterOperator::GreaterThan =>
                    col_expr.gt(json_to_sea_value(&filter.value)),
                FilterOperator::LessThan =>
                    col_expr.lt(json_to_sea_value(&filter.value)),
                FilterOperator::GreaterThanOrEqual =>
                    col_expr.gte(json_to_sea_value(&filter.value)),
                FilterOperator::LessThanOrEqual =>
                    col_expr.lte(json_to_sea_value(&filter.value)),
                FilterOperator::Between => {
                    let arr = filter.value.as_array();
                    match arr {
                        Some(a) if a.len() == 2 =>
                            col_expr.between(
                                json_to_sea_value(&a[0]),
                                json_to_sea_value(&a[1]),
                            ),
                        _ => return Err(QueryError::InvalidFilterValue(
                            format!("{}: Between requires [min, max] array",
                                    filter.column)
                        )),
                    }
                }
                FilterOperator::IsNull => col_expr.is_null(),
                FilterOperator::IsNotNull => col_expr.is_not_null(),
                FilterOperator::In => {
                    let values: Vec<sea_query::Value> =
                        filter.value.as_array()
                            .unwrap_or(&vec![])
                            .iter()
                            .map(json_to_sea_value)
                            .collect();
                    col_expr.is_in(values)
                }
                FilterOperator::NotIn => {
                    let values: Vec<sea_query::Value> =
                        filter.value.as_array()
                            .unwrap_or(&vec![])
                            .iter()
                            .map(json_to_sea_value)
                            .collect();
                    col_expr.is_not_in(values)
                }
            };
            conditions = conditions.add(expr);
        }
        query.cond_where(conditions);

        for arg in &display.arguments {
            match (url_arguments.get(arg.position), &arg.default_action) {
                (Some(val), _) => {
                    query.and_where(
                        Expr::col((
                            Alias::new(&arg.table),
                            Alias::new(&arg.column),
                        )).eq(val.as_str())
                    );
                }
                (None, ArgumentDefault::Ignore) => {}
                (None, ArgumentDefault::NotFound) => {
                    return Err(QueryError::MissingArgument(arg.position));
                }
                (None, ArgumentDefault::Fixed(default)) => {
                    query.and_where(
                        Expr::col((
                            Alias::new(&arg.table),
                            Alias::new(&arg.column),
                        )).eq(default.as_str())
                    );
                }
            }
        }

        for sort in &display.sorts {
            let order = match sort.direction {
                SortDirection::Asc => Order::Asc,
                SortDirection::Desc => Order::Desc,
            };
            if !is_base_column(&sort.column) {
                // JSONB fields: sort by extracted text value.
                // For numeric sorting, an expression index with a cast
                // (see "Expression Indexes" below) is required. Without
                // it, sorting is lexicographic on the text representation.
                query.order_by(
                    Expr::cust(format!(
                        "\"{}\".\"fields\"->'{}'->>'value'",
                        sort.table, sort.column
                    )),
                    order,
                );
            } else {
                query.order_by(
                    (Alias::new(&sort.table), Alias::new(&sort.column)),
                    order,
                );
            }
        }

        query.limit(display.pager.items_per_page);
        if display.pager.offset > 0 {
            query.offset(display.pager.offset);
        }

        Ok(query.build(PostgresQueryBuilder))
    }
}

### Gather Access

A gather definition may carry `access.permission`. When it does, every path that
serves the registered gather (its page and aliases, route aliases, feed, JSON API,
query listing and the MCP tool) calls `gather::authorize_gather` before running
the query, and menu drawing calls it for any `menu_link` whose address serves the
gather. A lightweight-record gather that declares no permission requires
`access content`. This is a gate in front of the query; item access still filters
the rows of a gather the viewer may run. The plugin author's view is in
[Gathers that require a permission](../plugin-development.md#gathers-that-require-a-permission).

### What a Gather May Read

A site gather's `base_table` is `item`, a registered lightweight record type
(named by `record_type`), or one of the admin entity tables in
`GATHER_ENTITY_TABLES` (`gather/types.rs`). Anything else is refused before a
query runs, and a table on `GATHER_DENIED_TABLES` (accounts, credentials,
tokens, permissions, secrets and the logs that record them) is refused
whichever list names it.

An admin entity table is read only by a viewer holding the permission its own
admin screen takes. That permission is checked when the gather runs, so it
applies to a gather's page, its includes and its tiles alike, and
`authorize_gather` asks for it before then, so a page or API request without
it is refused rather than failed. A declared `access.permission` is required
as well, never instead of it:

| `base_table` | Permission | Has stages |
|---|---|---|
| `comment` | `administer comments` | no |
| `url_alias` | `administer site` | yes |
| `category` | `administer categories` | no |
| `redirect` | `administer redirects` | no |
| `audit_log` | `view audit log` | no |

An entity row has no item access of its own (a pending comment is not an
unpublished item), so the permission is the whole grant: the rows are read
like a plugin's own table, counted in SQL, with no item access pass and no
row `url` or `author`. For the same reason an entity table may not join
`item` or `item_translation`, whose rows that pass would have filtered. A
table with no stages is read whole whatever `stage_aware` says; `url_alias`
has stages and honours it (the shipped `core.url_aliases` sets it to `false`
to list every stage's aliases). These listings are for the people who
administer the table; a public "recent comments" list is not one of them.
The comment moderation queue, for example:

```json
{
  "base_table": "comment",
  "filters": [
    {"field": "status", "operator": "equals", "value": null,
     "exposed": true, "exposed_label": "Status"}
  ],
  "sorts": [{"field": "created", "direction": "desc"}]
}
```

### Plugin Queries

A plugin runs a definition through the `query` host interface
(`GatherService::execute_for_plugin`): the same pipeline, for the request's
viewer, read stages and language, which the plugin cannot set. A definition
over `item` cannot set `stage_aware = false`; one over the plugin's own table
reads it with no viewer semantics. Includes and `semantic_similarity` are
refused, and the bounds are 100 rows, 32 filters, 8 sorts and 3 relationships
under a 5 second statement timeout. A filter on the pseudo-field `url`
(`equals` or `in`) is resolved to `id in (...)` against `url_alias` for the
read's stages and language, for any gather. The design and its reasons are
[plugin-query-surface.md](plugin-query-surface.md).

### Filter Groups and Aggregates

`filters` are ANDed. `filter_groups` add parenthesised groups, each ANDed with
the rest, which join their own `filters` and nested `groups` with `and` (the
default) or `or`, at most three deep:

```json
"filter_groups": [{"conjunction": "or", "filters": [
    {"field": "type", "operator": "equals", "value": "blog"},
    {"field": "fields.featured", "operator": "equals", "value": "true"}
]}]
```

A member that places no constraint, such as an empty `in` or an absent URL
argument, is true: an `and` group drops it, and an `or` group holding one
places no constraint. Grouped filters go through the same resolution as
top-level ones, including category hierarchies, custom operators, contextual
values and `url`. Exposed and `semantic_similarity` filters are top-level only.

`group_by`, `aggregates`, `having` and `distinct` summarise the base rows:

```json
"group_by": ["item_id"],
"aggregates": [{"function": "count", "label": "votes"},
               {"function": "sum", "field": "score", "label": "total"}],
"having": [{"field": "votes", "operator": "greater_or_equal", "value": 2}],
"sorts": [{"field": "total", "direction": "desc"}]
```

- Each row holds the `group_by` columns and one key per label.
- The functions are `count`, `sum`, `min`, `max` and `avg`. `count` with no
  field is `COUNT(*)`.
- `having` compares a label with a number.
- Sorts name a `group_by` column or a label.
- The total counts groups.
- Columns are plain base-table columns, and a grouped definition sets no
  `fields`.

These clauses are refused on `item` and on record types. Their rows are
decided one at a time after the query, by item access and field visibility,
so an aggregate would count or sum what the viewer may not see. In practice
they are for a plugin's own tables, through the `query` interface.

The admin gather builder has no control for either shape. It refuses to save
a gather that carries one, rather than drop it; such a gather is changed where
it is defined.

### Filtering on related tables

A gather can ask "items whose author I follow", "items I bookmarked", "items in
a group I belong to" and "sort by a related count" as config. Each compiles to
one SQL statement over indexed columns, with the current user as a value.

A relationship has a `mode`:

- `join` (the default) is today's behaviour: `base.local_field =
  alias.foreign_field`, byte for byte the same SQL for every existing
  definition. A to-many join multiplies rows, so use it for to-one tables.
- `exists` never joins. It compiles to `EXISTS (SELECT 1 FROM <table> AS
  <alias> WHERE <on> AND <conditions>)`, so counts and paging stay exact.

Other relationship keys, all optional:

| Key | Meaning |
| --- | --- |
| `conditions` | Filters on the relationship's own table, with the usual operators and values, including `current_user`, `url_arg`, `current_item` and `current_time`. In the `ON` clause for `join`, in the subquery `WHERE` for `exists`. |
| `local_table` | The alias `local_field` belongs to (default the base table). An `exists` alias here nests this relationship inside that subquery. |

An `exists` relationship is used from `filters` or a `filter_groups` entry as
`{"field": "<alias>", "operator": "exists"}` or `"not_exists"` (no `value`).
One that no filter names is ANDed at the top level. Limits: 3 `join`
relationships, 8 `exists` relationships, nesting depth 3.

A filter or a sort can read a `join` alias with `table_alias`, the same name
and meaning as on a select field. An `exists` alias is only a predicate and is
refused there. A sort on related tables ends with a tie breaker on the base
table's `id`, in the direction of the last sort, so paging is stable.

The anonymous viewer is the nil uuid: `current_user` resolves to it and keeps
constraining, so a feed scoped to the viewer is empty for them, never all rows.

The SQL below is what the builder prints (`gather_relationship_sql_test.rs`
asserts it, and the rows).

**Follow feed**, items whose author the current user follows, newest first:

```json
{
  "base_table": "item",
  "stage_aware": false,
  "filters": [{"field": "status", "operator": "equals", "value": 1}],
  "relationships": [{
    "name": "f", "target_table": "test_follow", "mode": "exists",
    "local_field": "author_id", "foreign_field": "followed_id",
    "conditions": [{"field": "follower_id", "operator": "equals", "value": "current_user"}]
  }],
  "sorts": [{"field": "created", "direction": "desc"}]
}
```

```sql
SELECT "item".* FROM "item" WHERE "item"."status" = '1'
  AND EXISTS(SELECT 1 FROM "test_follow" AS "f"
             WHERE "f"."followed_id" = "item"."author_id"
               AND "f"."follower_id" = '<viewer uuid>')
ORDER BY "item"."created" DESC, "item"."id" DESC LIMIT 21 OFFSET 0
```

**Followed author or bookmarked item, excluding one author.** Three `exists`
relationships (`f` follows, `bm` bookmarks, `nb` matches the author to
exclude), an OR group for the first two and a `not_exists` for the third:

```json
{
  "base_table": "item",
  "stage_aware": false,
  "relationships": [
    {"name": "f", "target_table": "test_follow", "mode": "exists",
     "local_field": "author_id", "foreign_field": "followed_id",
     "conditions": [{"field": "follower_id", "operator": "equals", "value": "current_user"}]},
    {"name": "bm", "target_table": "test_bookmark", "mode": "exists",
     "local_field": "id", "foreign_field": "item_id"},
    {"name": "nb", "target_table": "test_follow", "mode": "exists",
     "local_field": "author_id", "foreign_field": "followed_id",
     "conditions": [{"field": "followed_id", "operator": "equals", "value": "<excluded author uuid>"}]}
  ],
  "filter_groups": [{"conjunction": "or", "filters": [
    {"field": "f", "operator": "exists"},
    {"field": "bm", "operator": "exists"}
  ]}],
  "filters": [{"field": "nb", "operator": "not_exists"}],
  "sorts": [{"field": "created", "direction": "desc"}]
}
```

```sql
SELECT "item".* FROM "item"
WHERE (NOT EXISTS(SELECT 1 FROM "test_follow" AS "nb"
                  WHERE "nb"."followed_id" = "item"."author_id"
                    AND "nb"."followed_id" = '<excluded author uuid>'))
  AND (EXISTS(SELECT 1 FROM "test_follow" AS "f"
              WHERE "f"."followed_id" = "item"."author_id"
                AND "f"."follower_id" = '<viewer uuid>')
       OR EXISTS(SELECT 1 FROM "test_bookmark" AS "bm"
                 WHERE "bm"."item_id" = "item"."id"
                   AND "bm"."user_id" = '<viewer uuid>'))
ORDER BY "item"."created" DESC, "item"."id" DESC LIMIT 21 OFFSET 0
```

**Items in a group the current user belongs to**, chained with `local_table`:

```json
{
  "base_table": "item",
  "stage_aware": false,
  "relationships": [
    {"name": "gc", "target_table": "test_group_content", "mode": "exists",
   "local_field": "id", "foreign_field": "item_id"},
  {"name": "gm", "target_table": "test_group_member", "mode": "exists",
   "local_table": "gc", "local_field": "group_id", "foreign_field": "group_id",
   "conditions": [{"field": "user_id", "operator": "equals", "value": "current_user"}]}
  ],
  "sorts": [{"field": "created", "direction": "desc"}]
}
```

```sql
SELECT "item".* FROM "item" WHERE EXISTS(SELECT 1 FROM "test_group_content" AS "gc"
                 WHERE "gc"."item_id" = "item"."id"
                   AND EXISTS(SELECT 1 FROM "test_group_member" AS "gm"
                              WHERE "gm"."group_id" = "gc"."group_id"
                                AND "gm"."user_id" = '<viewer uuid>'))
ORDER BY "item"."created" DESC, "item"."id" DESC LIMIT 21 OFFSET 0
```

**Sort by a related count**, through a `join` and `table_alias`:

```json
{
  "relationships": [{"name": "cnt", "target_table": "test_count",
                     "local_field": "id", "foreign_field": "item_id"}],
  "sorts": [{"field": "n", "table_alias": "cnt", "direction": "desc"}]
}
```

```sql
SELECT "item".* FROM "item"
INNER JOIN "test_count" AS "cnt" ON "item"."id" = "cnt"."item_id"
ORDER BY "cnt"."n" DESC, "item"."id" DESC LIMIT 21 OFFSET 0
```

The count query is `SELECT COUNT(*) FROM "item" INNER JOIN ...` with the same
join, which is one row per item because `test_count` is unique on `item_id`.

**Page two and the count** of the follow feed use the same predicate. Page two
(`LIMIT 20 OFFSET 20`) ends `... AND "f"."follower_id" = '<viewer uuid>')
ORDER BY "item"."created" DESC, "item"."id" DESC LIMIT 20 OFFSET 20`, and the
count is:

```sql
SELECT COUNT(*) FROM "item" WHERE "item"."status" = '1'
  AND EXISTS(SELECT 1 FROM "test_follow" AS "f"
             WHERE "f"."followed_id" = "item"."author_id"
               AND "f"."follower_id" = '<viewer uuid>')
```

**Private rows.** A relationship to a table with `OwnerIsViewer` always gets
the viewer's own rows, even when a condition names someone else. This `exists`
on `test_bookmark` with `{"field": "user_id", "operator": "equals", "value":
"<other user uuid>"}` compiles to both predicates, so it matches nothing:

```sql
SELECT "item".* FROM "item"
WHERE EXISTS(SELECT 1 FROM "test_bookmark" AS "bm"
             WHERE "bm"."item_id" = "item"."id"
               AND "bm"."user_id" = '<viewer uuid>'
               AND "bm"."user_id" = '<other user uuid>')
LIMIT 21 OFFSET 0
```

For the anonymous viewer, `<viewer uuid>` is the nil uuid
`00000000-0000-0000-0000-000000000000`, which owns no rows: a left join to
`test_bookmark` gets `ON "item"."id" = "bm"."item_id" AND "bm"."user_id" =
'00000000-0000-0000-0000-000000000000'`, and the follow feed returns no rows.
A condition with no usable value (a list, an absent URL argument) compiles to
`FALSE` rather than disappearing. A right join to a scoped table is refused,
since a right join keeps rows the scope removes from `ON`.

#### Registering a joinable table

A gather may only reach tables in the joinable registry
(`trovato_kernel::gather::joinable`). The seven tables joinable before it
existed (`item`, `item_translation`, `category`, `category_tag`,
`category_tag_hierarchy`, `url_alias`, `file_managed`) are registered open. The
kernel registers another at startup from Rust (a Wasm plugin has no declaration for this yet, so a plugin reaches its own tables through the plugin table allowlist):

```rust
register_joinable_table(JoinableTable {
    table: "test_bookmark".into(),
    // Columns a gather may read; None is every column.
    columns: Some(vec!["user_id".into(), "item_id".into()]),
    // Column sets that are unique. A `join` must bind one fully (the
    // foreign_field plus equality conditions) or the definition is refused.
    unique_keys: vec![],
    // Compiled into every ON clause or subquery that reads the table.
    row_scope: Some(RowScope::OwnerIsViewer { column: "user_id".into() }),
})?;
```

`RowScope` is `OwnerIsViewer { column }` (the column equals the viewer id; the
anonymous viewer matches nothing), `ColumnIsTrue { column }`, and
`Any(Vec<RowScope>)` (an OR). A scope is ANDed with the relationship's own
`conditions`, so a condition that names another user's rows finds none.
`GATHER_DENIED_TABLES` always wins: a denied table such as `users` cannot be
registered, and one registered by mistake is never found. A plugin's own
tables keep working through the plugin table allowlist, outside the registry.

Validation (`validate_definition_with`) checks every new key and names the
offending relationship: identifiers, known aliases, mode rules, the column
allowlist, unique keys, and the limits above.

### Stage-Aware Gather Queries

When executing a Gather query in a stage context, the query must:
1. Include items from both the Live stage and the active stage
2. Exclude items marked as deleted in the active stage
3. Use stage revision overrides for modified items

The Gather engine achieves this by wrapping the base item query with stage filters. Rather than modifying every query, the `GatherQueryBuilder` accepts an optional `stage_id` and applies the stage CTE as a prefix:

```rust
impl GatherQueryBuilder {
    /// Wraps a Gather query with stage-awareness.
    /// When stage_id is Some, the query uses stage revision
    /// overrides and excludes stage deletions.
    pub fn with_stage(
        query_sql: &str,
        stage_id: Option<&str>,
    ) -> String {
        match stage_id {
            None => query_sql.to_string(),
            Some(st) => format!(
                "WITH stage_items AS (
                    SELECT i.id, i.type, i.author_id, i.status, i.promote, i.sticky,
                           COALESCE(r.title, i.title) as title,
                           COALESCE(r.fields, i.fields) as fields,
                           COALESCE(r.created, i.created) as created,
                           i.changed, i.search_vector
                    FROM item i
                    LEFT JOIN stage_association sa
                        ON sa.stage_id = '{st}' AND sa.item_id = i.id
                    LEFT JOIN item_revision r ON r.id = sa.target_revision_id
                    WHERE (i.stage_id = 'live' OR i.stage_id = '{st}')
                      AND NOT EXISTS (
                          SELECT 1 FROM stage_deletion sd
                          WHERE sd.stage_id = '{st}'
                            AND sd.entity_type = 'item'
                            AND sd.entity_id = i.id
                      )
                )
                {query_sql}",
                query_sql = query_sql.replace("FROM item", "FROM stage_items AS item")
            ),
        }
    }
}
```

This approach keeps the core query builder stage-agnostic. The stage CTE is applied as a transparent layer that replaces the `item` table with a stage-aware view. All filters, sorts, and field references work identically.

**Performance note:** The CTE adds overhead per query. For the Live stage (the common case), no CTE is needed — the query runs directly against the `item` table with `WHERE stage_id = 'live'`. The CTE only activates when a user is previewing a non-live stage.

fn is_base_column(name: &str) -> bool {
    matches!(
        name,
        "id" | "current_revision_id" | "type" | "title" | "author_id"
        | "status" | "created" | "changed"
        | "promote" | "sticky"
    )
}
```

### JSONB Query Performance and Expression Indexes

GIN indexes on JSONB work well for containment queries (`@>` operator) but not for arbitrary path queries with comparison operators. For `field_price > 100`, the GIN index won't help.

For high-traffic Gather with complex field filters, admins can define "Expression Indexes" in the item type configuration. The Kernel manages the creation of these physical Postgres indexes:

```sql
CREATE INDEX idx_node_price ON item (
    (fields->'field_price'->>'value')::integer
);
```

This is a real limitation of the JSONB approach. EAV tables were slow for JOINs but fast for indexed lookups. JSONB is the opposite tradeoff. For most sites (low tens of thousands of items), JSONB is fine. For millions of items with complex field filters, you'll need expression indexes.

**Materialized cache:** For expensive Gather, cache results in Redis and invalidate on item save using cache tags (see Section 14).

---

