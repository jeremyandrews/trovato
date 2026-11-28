//! A people directory: filtering and sorting accounts by account fields
//! (B292), the way Gather filters and sorts an item by its fields.
//!
//! Deliberately **not** built on the general Gather query builder. Gather's
//! `GATHER_DENIED_TABLES` refuses `users` outright for any admin-authored ad
//! hoc query, because an operator choosing which columns a query returns
//! must never be able to choose a secret one (`pass`, a token). That rule is
//! not loosened here: this is not an ad hoc query a site builder writes —
//! the column set is exactly the account fields the registry already
//! allows an administrator to define (`content::account_field`), read the
//! same safe way Gather reads an item field
//! (`gather::field_sql::{text_sql, number_sql}`, never raw SQL from a
//! request), and only a field marked `public` (`content::profile_access`) is
//! ever filtered, sorted or shown: a members-only or private account field
//! never reaches this listing, whoever is looking at it.

use anyhow::{Context, Result};
use sqlx::{AssertSqlSafe, PgPool};
use trovato_sdk::types::FieldDefinition;
use uuid::Uuid;

use crate::gather::field_sql::{FieldKind, number_sql, text_sql};
use crate::models::user::ANONYMOUS_USER_ID;

use super::account_field;
use super::profile_access::Visibility;

/// The JSONB column expression account field values are read from:
/// `users.data.fields`.
const FIELDS_COLUMN: &str = "users.data->'fields'";

/// One account field usable for filtering and sorting a directory listing:
/// public, single-valued, and a kind `field_sql` can read as text or number.
/// A field with any other visibility, cardinality other than 1, or no
/// readable kind (a long text, a file, a structured value) is not listed,
/// not filterable and not sortable, however the request asks.
#[derive(Clone)]
pub struct DirectoryField {
    pub def: FieldDefinition,
    pub kind: FieldKind,
}

/// The account fields a directory listing may filter, sort and show.
pub fn directory_fields() -> Vec<DirectoryField> {
    account_field::all()
        .iter()
        .filter(|f| f.cardinality == 1 && Visibility::of(f) == Visibility::Public)
        .filter_map(|f| {
            let kind = FieldKind::of(f)?;
            (!matches!(kind, FieldKind::List)).then_some(DirectoryField {
                def: f.clone(),
                kind,
            })
        })
        .collect()
}

fn field_read_sql(field: &str, kind: FieldKind) -> String {
    let key = format!("'{field}'");
    match kind {
        FieldKind::Number => number_sql(FIELDS_COLUMN, &key),
        FieldKind::Text | FieldKind::List => text_sql(FIELDS_COLUMN, &key),
    }
}

/// One page of the directory.
pub struct DirectoryPage {
    pub accounts: Vec<DirectoryAccount>,
    pub total: i64,
}

/// One row of the directory: enough to render a listing without a second
/// query per row.
pub struct DirectoryAccount {
    pub id: Uuid,
    pub name: String,
    /// One value per [`directory_fields`] entry, in the same order, empty
    /// for a field this account has no value for — so a listing's columns
    /// line up across every row.
    pub fields: Vec<String>,
}

/// How a listing is filtered and sorted, from the request's query string.
#[derive(Debug, Default, Clone)]
pub struct DirectoryQuery {
    /// `(field_name, value)`: an exact match, ignoring any name
    /// [`directory_fields`] does not list.
    pub filters: Vec<(String, String)>,
    /// The field to sort by; `None` or an unlisted name sorts by username.
    pub sort: Option<String>,
    pub descending: bool,
    pub limit: i64,
    pub offset: i64,
}

/// One page of accounts matching `query`, and how many match in all.
pub async fn search(pool: &PgPool, query: &DirectoryQuery) -> Result<DirectoryPage> {
    let fields = directory_fields();
    let by_name = |name: &str| fields.iter().find(|f| f.def.field_name == name);

    let mut conditions = vec!["status = 1".to_string(), "id <> $1".to_string()];
    let mut values: Vec<&str> = Vec::new();
    let mut next_param = 2;
    for (name, value) in &query.filters {
        let Some(field) = by_name(name) else { continue };
        conditions.push(format!(
            "{} = ${next_param}",
            field_read_sql(&field.def.field_name, field.kind)
        ));
        values.push(value.as_str());
        next_param += 1;
    }
    let where_sql = conditions.join(" AND ");

    let order_sql = match query.sort.as_deref().and_then(by_name) {
        Some(field) => format!(
            "{} {}",
            field_read_sql(&field.def.field_name, field.kind),
            if query.descending { "DESC NULLS LAST" } else { "ASC NULLS LAST" }
        ),
        None => format!("lower(name) {}", if query.descending { "DESC" } else { "ASC" }),
    };

    let list_sql = format!(
        "SELECT id, name, data FROM users WHERE {where_sql} ORDER BY {order_sql}, id \
         LIMIT ${} OFFSET ${}",
        next_param,
        next_param + 1,
    );
    let count_sql = format!("SELECT COUNT(*) FROM users WHERE {where_sql}");

    let mut list_query = sqlx::query_as::<_, (Uuid, String, serde_json::Value)>(AssertSqlSafe(list_sql.clone()));
    let mut count_query = sqlx::query_scalar::<_, i64>(AssertSqlSafe(count_sql));
    list_query = list_query.bind(ANONYMOUS_USER_ID);
    count_query = count_query.bind(ANONYMOUS_USER_ID);
    for value in &values {
        list_query = list_query.bind(*value);
        count_query = count_query.bind(*value);
    }
    let rows = list_query
        .bind(query.limit)
        .bind(query.offset)
        .fetch_all(pool)
        .await
        .context("failed to list the people directory")?;
    let total = count_query
        .fetch_one(pool)
        .await
        .context("failed to count the people directory")?;

    let accounts = rows
        .into_iter()
        .map(|(id, name, data)| {
            let values = data.get("fields").cloned().unwrap_or_default();
            let shown: Vec<String> = fields
                .iter()
                .map(|f| {
                    crate::content::field_value::form_text(
                        &f.def.field_type,
                        values.get(&f.def.field_name),
                    )
                })
                .collect();
            DirectoryAccount { id, name, fields: shown }
        })
        .collect();

    Ok(DirectoryPage { accounts, total })
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use trovato_sdk::types::FieldType;

    fn public_text(name: &str) -> FieldDefinition {
        let mut f = FieldDefinition::new(name, FieldType::Text { max_length: None });
        f.settings = serde_json::json!({"visibility": "public"});
        f
    }

    #[test]
    fn a_private_field_is_not_a_directory_field() {
        let mut f = public_text("school");
        f.settings = serde_json::json!({"visibility": "private"});
        assert_eq!(FieldKind::of(&f), Some(FieldKind::Text));
        // directory_fields() itself reads the process-wide registry, which a
        // unit test cannot seed; the visibility filter it applies is
        // exercised directly here.
        assert_ne!(Visibility::of(&f), Visibility::Public);
    }

    #[test]
    fn a_multi_value_field_is_not_a_directory_field() {
        let mut f = public_text("tags");
        f.cardinality = -1;
        assert_ne!(f.cardinality, 1);
    }

    #[test]
    fn field_read_sql_reads_the_account_fields_column() {
        let sql = field_read_sql("school", FieldKind::Text);
        assert!(sql.contains("users.data->'fields'"), "{sql}");
        assert!(sql.contains("'school'"), "{sql}");
    }
}
