//! `content_type_list`: every registered content type and its field schema.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::pagination::Page;
use crate::tools::{Effect, ToolDef};

/// What `content_type_list` takes: nothing.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ContentTypeListInput {}

/// One field of a content type, as `content_type_list` reports it.
///
/// `field_type` and `settings` are reported as raw JSON rather than typed:
/// `trovato_sdk::types::FieldType` is a plugin-facing WASM-boundary type with
/// no schema of its own, and giving it one here would mean a second,
/// kernel-only schema for a type plugins already define (B419e registers
/// plugin tools against their own schemas instead).
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct FieldOutput {
    pub field_name: String,
    pub field_type: Value,
    pub label: String,
    pub required: bool,
    pub cardinality: i32,
}

impl From<&trovato_sdk::types::FieldDefinition> for FieldOutput {
    fn from(field: &trovato_sdk::types::FieldDefinition) -> Self {
        Self {
            field_name: field.field_name.clone(),
            field_type: serde_json::to_value(&field.field_type).unwrap_or(Value::Null),
            label: field.label.clone(),
            required: field.required,
            cardinality: field.cardinality,
        }
    }
}

/// One content type, as `content_type_list` reports it.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct ContentTypeOutput {
    pub machine_name: String,
    pub label: String,
    pub description: String,
    pub title_label: Option<String>,
    pub fields: Vec<FieldOutput>,
}

impl From<trovato_sdk::types::ContentTypeDefinition> for ContentTypeOutput {
    fn from(def: trovato_sdk::types::ContentTypeDefinition) -> Self {
        Self {
            machine_name: def.machine_name,
            label: def.label,
            description: def.description,
            title_label: def.title_label,
            fields: def.fields.iter().map(FieldOutput::from).collect(),
        }
    }
}

pub(super) fn definition() -> ToolDef {
    ToolDef::builder::<ContentTypeListInput, Page<ContentTypeOutput>>(
        "content_type_list",
        "List content types",
        "List all content type definitions. Returns each type's machine name, label, \
         description, and field definitions including field name, type, label, and whether \
         it's required.",
    )
    .effect(Effect::Read)
    .idempotent(true)
    .permission("access content")
    .execute(|ctx, _input: ContentTypeListInput| async move {
        let types = ctx
            .state
            .content_types()
            .list()
            .into_iter()
            .map(ContentTypeOutput::from)
            .collect();
        Ok(Page::all(types))
    })
    .build()
}
