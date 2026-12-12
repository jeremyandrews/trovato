//! What the structured `db` host functions need to know of a table beyond
//! its name (BG54a, `docs/design/hosted-tenancy.md`, "Plugin storage per
//! blog"): each column's type, whether it has a `tenant_id` and whether that
//! may be `NULL`, and its unique keys.
//!
//! Read from the catalog once per table and kept for the life of the process,
//! so a structured call pays for it the first time it names a table and never
//! again. A plugin migration run here forgets every shape it may have changed
//! ([`forget_all`]); a caller that finds a shape missing something it expects
//! asks again with [`refresh`].

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, LazyLock, RwLock};

use sqlx::PgPool;

/// One column of a table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Column {
    /// The column's type as the catalog prints it (`format_type`): `uuid`,
    /// `character varying(64)`, `bigint`.
    pub sql_type: String,
    /// Whether the type is one of the string types, which a text value binds
    /// to as it is.
    pub textual: bool,
    /// Whether the column may hold `NULL`.
    pub nullable: bool,
}

/// A table's columns and unique keys.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TableShape {
    columns: HashMap<String, Column>,
    /// The key column sets of every unique index over plain columns with no
    /// predicate, primary key included (an INCLUDE column is not part of
    /// the key): the keys an `ON CONFLICT (...)` can name.
    unique_keys: Vec<BTreeSet<String>>,
}

impl TableShape {
    /// A shape from its parts: `(name, sql_type, textual, nullable)` per
    /// column, and the column names of each unique key.
    pub fn new<'a, C, U>(columns: C, unique_keys: U) -> Self
    where
        C: IntoIterator<Item = (&'a str, &'a str, bool, bool)>,
        U: IntoIterator<Item = Vec<&'a str>>,
    {
        Self {
            columns: columns
                .into_iter()
                .map(|(name, sql_type, textual, nullable)| {
                    (
                        name.to_string(),
                        Column {
                            sql_type: sql_type.to_string(),
                            textual,
                            nullable,
                        },
                    )
                })
                .collect(),
            unique_keys: unique_keys
                .into_iter()
                .map(|key| key.into_iter().map(str::to_string).collect())
                .collect(),
        }
    }

    /// The column `name`, if the table has it.
    pub fn column(&self, name: &str) -> Option<&Column> {
        self.columns.get(name)
    }

    /// The `tenant_id` column, if the table has one.
    pub fn tenant(&self) -> Option<&Column> {
        self.column("tenant_id")
    }

    /// The type a text value bound for `column` is cast to: `None` for a
    /// string column, and for a column the table does not have.
    pub fn cast_for(&self, column: &str) -> Option<&str> {
        self.column(column)
            .filter(|column| !column.textual)
            .map(|column| column.sql_type.as_str())
    }

    /// Whether exactly `columns` are one of the table's unique keys.
    pub fn has_unique_key<'a>(&self, columns: impl IntoIterator<Item = &'a str>) -> bool {
        let wanted: BTreeSet<String> = columns.into_iter().map(str::to_string).collect();
        self.unique_keys.contains(&wanted)
    }
}

/// Every shape read so far, by table name.
static SHAPES: LazyLock<RwLock<HashMap<String, Arc<TableShape>>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));

/// The one catalog read: the columns and the plain unique keys of `$1`.
const SHAPE_SQL: &str = "SELECT \
    COALESCE((SELECT jsonb_agg(jsonb_build_array(a.attname, format_type(a.atttypid, a.atttypmod), \
                                                 t.typcategory = 'S', NOT a.attnotnull)) \
              FROM pg_attribute a JOIN pg_type t ON t.oid = a.atttypid \
              WHERE a.attrelid = c.oid AND a.attnum > 0 AND NOT a.attisdropped), '[]'::jsonb), \
    COALESCE((SELECT jsonb_agg(k.cols) FROM ( \
                SELECT (SELECT jsonb_agg(a.attname) \
                        FROM unnest((i.indkey::int2[])[0:i.indnkeyatts - 1]) AS n(attnum) \
                        JOIN pg_attribute a ON a.attrelid = i.indrelid AND a.attnum = n.attnum) AS cols \
                FROM pg_index i \
                WHERE i.indrelid = c.oid AND i.indisunique AND i.indpred IS NULL \
                  AND i.indexprs IS NULL) k), '[]'::jsonb) \
    FROM pg_class c WHERE c.oid = to_regclass($1)";

/// The shape of `table`, read from the catalog the first time and kept;
/// `None` when there is no such table.
///
/// # Errors
///
/// The database error of the catalog read.
pub async fn of(pool: &PgPool, table: &str) -> Result<Option<Arc<TableShape>>, sqlx::Error> {
    if let Some(shape) = cached(table) {
        return Ok(Some(shape));
    }
    refresh(pool, table).await
}

/// [`of`], read from the catalog whatever is kept.
///
/// # Errors
///
/// The database error of the catalog read.
pub async fn refresh(pool: &PgPool, table: &str) -> Result<Option<Arc<TableShape>>, sqlx::Error> {
    let row: Option<(serde_json::Value, serde_json::Value)> = sqlx::query_as(SHAPE_SQL)
        .bind(table)
        .fetch_optional(pool)
        .await?;
    let Some((columns, keys)) = row else {
        return Ok(None);
    };
    let shape = Arc::new(parse(&columns, &keys));
    SHAPES
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(table.to_string(), shape.clone());
    Ok(Some(shape))
}

/// The kept shape of `table`, if there is one.
fn cached(table: &str) -> Option<Arc<TableShape>> {
    SHAPES
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(table)
        .cloned()
}

/// Forget every kept shape: a migration may have changed any table.
pub fn forget_all() {
    SHAPES
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clear();
}

/// The shape the catalog read describes. Anything malformed is left out.
fn parse(columns: &serde_json::Value, keys: &serde_json::Value) -> TableShape {
    let columns = columns
        .as_array()
        .map(|columns| {
            columns
                .iter()
                .filter_map(|column| {
                    let name = column.get(0)?.as_str()?;
                    Some((
                        name.to_string(),
                        Column {
                            sql_type: column.get(1)?.as_str()?.to_string(),
                            textual: column.get(2)?.as_bool()?,
                            nullable: column.get(3)?.as_bool()?,
                        },
                    ))
                })
                .collect()
        })
        .unwrap_or_default();
    let unique_keys = keys
        .as_array()
        .map(|keys| {
            keys.iter()
                .filter_map(|key| {
                    key.as_array().map(|names| {
                        names
                            .iter()
                            .filter_map(|n| n.as_str().map(str::to_string))
                            .collect()
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    TableShape {
        columns,
        unique_keys,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn a_catalog_answer_reads_as_a_shape() {
        let shape = parse(
            &serde_json::json!([
                ["id", "uuid", false, false],
                ["slug", "text", true, false],
                ["tenant_id", "uuid", false, true]
            ]),
            &serde_json::json!([["id"], ["tenant_id", "slug"]]),
        );
        assert_eq!(shape.cast_for("id"), Some("uuid"));
        assert_eq!(shape.cast_for("slug"), None);
        assert_eq!(shape.cast_for("missing"), None);
        assert!(shape.tenant().unwrap().nullable);
        assert!(shape.has_unique_key(["slug", "tenant_id"]));
        assert!(!shape.has_unique_key(["slug"]));
    }
}
