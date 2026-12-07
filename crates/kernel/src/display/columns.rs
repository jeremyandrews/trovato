//! Typed gather columns (`docs/design/display.md`, section 2, "Records and
//! computed columns"): what field type each key of a gather's result row
//! holds, so a record or an aggregate column can be drawn with the looks of
//! its type, as an item field is.
//!
//! An item field takes its item type's type; a record's structural columns
//! (`title`, `created`, `changed`) theirs; a kernel column the fixed table
//! below; `count` is Integer, `sum` and `avg` are Float, `min`, `max` and a
//! `group_by` key the type of the column they read. A column with no known
//! type is untyped and can only use `text_plain`.

use std::collections::BTreeMap;

use trovato_sdk::types::{FieldDefinition, FieldType};

use crate::gather::types::{AggregateFunction, QueryDefinition};

/// The type of one result column; `None` is untyped.
pub type ColumnType = Option<FieldType>;

/// The type of a kernel column of an item, a record's structural column or
/// a user's, by its name.
pub fn kernel_column(name: &str) -> ColumnType {
    Some(match name {
        "title" | "label" | "name" | "type" | "language" | "slug" => {
            FieldType::Text { max_length: None }
        }
        "created" | "changed" | "access" | "login" => FieldType::Date,
        "status" | "promote" | "sticky" => FieldType::Boolean,
        "weight" | "count" => FieldType::Integer,
        "mail" => FieldType::Email,
        "description" => FieldType::TextLong,
        _ => return None,
    })
}

/// The type of the column `name` reads: an item field (`fields.<name>`) by
/// the item type's `fields`, anything else as a kernel column.
fn column(name: &str, fields: &[FieldDefinition]) -> ColumnType {
    match name.strip_prefix("fields.") {
        Some(path) => {
            let field = path.split('.').next().unwrap_or(path);
            fields
                .iter()
                .find(|f| f.field_name == field)
                .map(|f| f.field_type.clone())
        }
        None => kernel_column(name),
    }
}

/// Every key of `definition`'s result rows with its type: the projected
/// fields (by result key), then the `group_by` keys and aggregate labels.
/// `fields` is the item type's field list, empty for a record gather.
pub fn row_schema(
    definition: &QueryDefinition,
    fields: &[FieldDefinition],
) -> BTreeMap<String, ColumnType> {
    let mut schema = BTreeMap::new();
    for field in &definition.fields {
        schema.insert(
            field.result_key().to_string(),
            column(&field.field_name, fields),
        );
    }
    for key in &definition.aggregation.group_by {
        schema.insert(key.clone(), column(key, fields));
    }
    for aggregate in &definition.aggregation.aggregates {
        let kind = match aggregate.function {
            AggregateFunction::Count => Some(FieldType::Integer),
            AggregateFunction::Sum | AggregateFunction::Avg => Some(FieldType::Float),
            AggregateFunction::Min | AggregateFunction::Max => {
                aggregate.field.as_deref().and_then(|f| column(f, fields))
            }
        };
        schema.insert(aggregate.label.clone(), kind);
    }
    schema
}

/// Field definitions for a row schema, so a lens can be resolved and
/// validated over it: each typed column as its type, each untyped one as
/// Text (drawn only with `text_plain`, [`allows`]).
pub fn definitions(schema: &BTreeMap<String, ColumnType>) -> Vec<FieldDefinition> {
    schema
        .iter()
        .map(|(key, kind)| {
            FieldDefinition::new(
                key,
                kind.clone().unwrap_or(FieldType::Text { max_length: None }),
            )
            .label(key)
        })
        .collect()
}

/// Whether `look` may draw a column of `kind`: any look of its type, and
/// only `text_plain` for an untyped one.
pub fn allows(kind: &ColumnType, look: &str) -> bool {
    match kind {
        None => look == "text_plain",
        Some(kind) => super::looks::find(look).is_some_and(|l| l.accepts(kind)),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn json(kind: &ColumnType) -> serde_json::Value {
        serde_json::to_value(kind).unwrap()
    }

    #[test]
    fn every_column_is_typed_from_the_definition() {
        let definition: QueryDefinition = serde_json::from_value(serde_json::json!({
            "base_table": "item",
            "item_type": "event",
            "fields": [
                { "field_name": "title", "table_alias": null, "label": null },
                { "field_name": "fields.field_when", "table_alias": null, "label": "When" },
                { "field_name": "fields.field_seats", "table_alias": null, "label": null },
                { "field_name": "mystery", "table_alias": null, "label": null }
            ],
            "group_by": ["created"],
            "aggregates": [
                { "function": "count", "label": "n" },
                { "function": "avg", "field": "fields.field_seats", "label": "mean" },
                { "function": "max", "field": "fields.field_when", "label": "last" }
            ]
        }))
        .unwrap();
        let fields = vec![
            FieldDefinition::new("field_when", FieldType::Date),
            FieldDefinition::new("field_seats", FieldType::Integer),
        ];
        let schema = row_schema(&definition, &fields);
        assert_eq!(
            json(&schema["title"]),
            json(&Some(FieldType::Text { max_length: None }))
        );
        assert_eq!(json(&schema["When"]), json(&Some(FieldType::Date)));
        assert_eq!(
            json(&schema["field_seats"]),
            json(&Some(FieldType::Integer))
        );
        assert_eq!(json(&schema["mystery"]), json(&None::<FieldType>));
        assert_eq!(json(&schema["created"]), json(&Some(FieldType::Date)));
        assert_eq!(json(&schema["n"]), json(&Some(FieldType::Integer)));
        assert_eq!(json(&schema["mean"]), json(&Some(FieldType::Float)));
        assert_eq!(json(&schema["last"]), json(&Some(FieldType::Date)));

        // Typed columns take their type's looks; an untyped one only text_plain.
        assert!(allows(&schema["n"], "number_compact"));
        assert!(allows(&schema["last"], "date_relative"));
        assert!(!allows(&schema["mystery"], "text_trimmed"));
        assert!(allows(&schema["mystery"], "text_plain"));
        assert_eq!(definitions(&schema).len(), schema.len());
    }
}
