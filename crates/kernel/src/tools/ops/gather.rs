//! `gather_run`: execute a named Gather query definition.

use std::collections::HashMap;

use serde::Deserialize;
use serde_json::Value;

use crate::gather::authorize_gather;
use crate::gather::types::{FilterValue, QueryContext};
use crate::models::stage::LIVE_STAGE_ID;
use crate::pagination::Page;
use crate::routes::helpers::is_valid_machine_name;
use crate::tools::{Effect, ToolDef};

/// What `gather_run` takes.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct GatherRunInput {
    /// Gather query machine name.
    pub query_id: String,
    /// Page number (1-indexed, default: 1).
    pub page: Option<u32>,
    /// Exposed filter values as key-value pairs (optional).
    pub filters: Option<HashMap<String, Value>>,
}

/// A `serde_json::Value` filter value converted to a Gather [`FilterValue`].
/// Arrays and objects are not supported filter values.
fn json_to_filter_value(v: &Value) -> Result<FilterValue, &'static str> {
    match v {
        Value::String(s) => Ok(FilterValue::String(s.clone())),
        Value::Number(n) => n
            .as_i64()
            .map(FilterValue::Integer)
            .or_else(|| n.as_f64().map(FilterValue::Float))
            .ok_or("unsupported number"),
        Value::Bool(b) => Ok(FilterValue::Boolean(*b)),
        Value::Null => Ok(FilterValue::Null(())),
        Value::Array(_) => Err("array"),
        Value::Object(_) => Err("object"),
    }
}

pub(super) fn definition() -> ToolDef {
    ToolDef::builder::<GatherRunInput, Page<Value>>(
        "gather_run",
        "Run a Gather query",
        "Execute a named Gather query definition. Gather queries are pre-defined content \
         queries with filters, sorts, and pagination. Returns the query results as JSON.",
    )
    .effect(Effect::Read)
    .idempotent(true)
    .permission("access content")
    .execute(|ctx, input: GatherRunInput| async move {
        if !is_valid_machine_name(&input.query_id) {
            anyhow::bail!("invalid query_id: must be lowercase letters, digits, and underscores");
        }
        // The gather's own permission, checked as every web path checks it.
        if let Some(query) = ctx.state.gather().get_query(&input.query_id) {
            authorize_gather(&ctx.principal, &query)
                .map_err(|denied| anyhow::anyhow!("permission denied: {}", denied.permission()))?;
        }

        let page = input.page.unwrap_or(1).max(1);
        let mut exposed_filters: HashMap<String, FilterValue> = HashMap::new();
        for (key, value) in input.filters.unwrap_or_default() {
            let converted = json_to_filter_value(&value).map_err(|type_name| {
                anyhow::anyhow!("unsupported filter value type for key \"{key}\": {type_name}")
            })?;
            exposed_filters.insert(key, converted);
        }

        let context = QueryContext {
            current_user_id: Some(ctx.principal.id),
            viewer: Some(ctx.principal.clone()),
            url_args: HashMap::new(),
            language: None,
            ..Default::default()
        };

        let result = ctx
            .state
            .gather()
            .execute(
                &input.query_id,
                page,
                exposed_filters,
                LIVE_STAGE_ID,
                &context,
            )
            .await?;

        Ok(Page {
            data: result.items,
            total: result.total,
            page: i64::from(result.page),
            per_page: i64::from(result.per_page),
        })
    })
    .build()
}
