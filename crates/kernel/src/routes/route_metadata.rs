//! Route metadata for API documentation and versioning.
//!
//! Builds `/api/v1/openapi.json` from the kernel's API routes and every
//! enabled plugin's `api` menu entries. The kernel half is read from
//! [`kernel_api`](crate::routes::api_v1::kernel_api), the declarations the
//! kernel router is built from; the plugin half through
//! [`served_api_entries`], the same rule the plugin router mounts from. So the
//! document lists exactly the routes the server serves; a test requests every
//! listed path and requires the router to answer it.

use axum::http::Method;
use serde::Serialize;

use crate::menu::MenuDefinition;
use crate::routes::plugin_api::served_api_entries;

/// Metadata describing an API route.
#[derive(Debug, Clone, Serialize)]
pub struct RouteMetadata {
    /// HTTP method.
    pub method: String,

    /// Route path pattern (e.g., "/api/v1/item/{id}").
    pub path: String,

    /// Short summary of the route's purpose.
    pub summary: String,

    /// Parameter descriptions.
    pub parameters: Vec<ParamMeta>,

    /// Description of the response content type.
    pub response_type: String,

    /// Tags for grouping (e.g., "content", "admin").
    pub tags: Vec<String>,

    /// Whether this route is deprecated.
    pub deprecated: bool,

    /// Longer description, when there is something to add to the summary.
    pub description: Option<String>,

    /// The registered tool this route is an adapter of, if it is one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,

    /// Input fields an adapter fills from the path, so a body does not send them.
    #[serde(skip)]
    pub path_fields: Vec<String>,

    /// The body field an adapter reads to describe instead of execute.
    #[serde(skip)]
    pub preview: Option<String>,
}

/// Metadata about a route parameter.
#[derive(Debug, Clone, Serialize)]
pub struct ParamMeta {
    /// Parameter name.
    pub name: String,

    /// Where the parameter comes from: "path", "query", "header".
    pub location: String,

    /// Whether the parameter is required.
    pub required: bool,

    /// Description of the parameter.
    pub description: String,
}

/// Registry of all API route metadata: the kernel's routes and the plugins'.
#[derive(Debug, Default)]
pub struct RouteRegistry {
    routes: Vec<RouteMetadata>,
}

impl RouteRegistry {
    /// Create a new empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Register the kernel's API routes: every route of
    /// [`kernel_api`](crate::routes::api_v1::kernel_api), its versioned path
    /// and any deprecated alias, plus the health check.
    pub fn register_kernel_routes(&mut self) {
        self.routes
            .extend(crate::routes::api_v1::kernel_api().docs());
        self.routes.push(RouteMetadata {
            method: Method::GET.to_string(),
            path: "/health".to_string(),
            summary: "Health check endpoint".to_string(),
            parameters: vec![],
            response_type: "application/json".to_string(),
            tags: vec!["infrastructure".to_string()],
            deprecated: false,
            description: None,
            tool: None,
            path_fields: vec![],
            preview: None,
        });
    }

    /// Register every plugin `api` menu entry the plugin router serves: those
    /// [`served_api_entries`] admits, less the ones in `not_served`, which the
    /// live routes skipped when they were built.
    ///
    /// The summary is the entry's title, the tag its plugin, the path
    /// parameters come from the path, and a required permission is stated in
    /// the description.
    pub fn register_plugin_api_routes(
        &mut self,
        menus: &[MenuDefinition],
        not_served: &[crate::routes::plugin_api::SkippedRoute],
    ) {
        let (served, _skipped) = served_api_entries(menus);
        for entry in served {
            if crate::routes::plugin_api::not_routed(&entry, not_served) {
                continue;
            }
            let parameters = entry
                .path
                .split('/')
                .filter_map(|seg| seg.strip_prefix('{')?.strip_suffix('}'))
                .map(|name| ParamMeta {
                    name: name.to_string(),
                    location: "path".to_string(),
                    required: true,
                    description: String::new(),
                })
                .collect();
            let permission = entry.menu.permission.trim();
            self.routes.push(RouteMetadata {
                method: entry.method,
                path: entry.path,
                summary: entry.menu.title.clone(),
                parameters,
                response_type: "application/json".to_string(),
                tags: vec![entry.menu.plugin.clone()],
                deprecated: false,
                description: (!permission.is_empty())
                    .then(|| format!("Requires the `{permission}` permission.")),
                tool: None,
                path_fields: vec![],
                preview: None,
            });
        }
    }

    /// Get all registered routes.
    pub fn routes(&self) -> &[RouteMetadata] {
        &self.routes
    }

    /// The whole document: kernel routes plus the plugin routes in `menus`,
    /// less those the live routes skipped (`not_served`).
    pub fn openapi_document(
        menus: &[MenuDefinition],
        not_served: &[crate::routes::plugin_api::SkippedRoute],
    ) -> serde_json::Value {
        let mut registry = Self::new();
        registry.register_kernel_routes();
        registry.register_plugin_api_routes(menus, not_served);
        registry.to_openapi_json()
    }

    /// Generate an OpenAPI 3.0 spec from registered routes.
    pub fn to_openapi_json(&self) -> serde_json::Value {
        let mut paths = serde_json::Map::new();
        let mut components = serde_json::Map::new();

        for route in &self.routes {
            let method = route.method.to_lowercase();

            // Build parameters array
            let params: Vec<serde_json::Value> = route
                .parameters
                .iter()
                .map(|p| {
                    serde_json::json!({
                        "name": p.name,
                        "in": p.location,
                        "required": p.required,
                        "description": p.description,
                        "schema": { "type": "string" }
                    })
                })
                .collect();

            let response_type = &route.response_type;
            let mut operation = serde_json::json!({
                "summary": route.summary.clone(),
                "tags": route.tags.clone(),
                "responses": {
                    "200": {
                        "description": "Successful response",
                        "content": {
                            response_type: {
                                "schema": { "type": "object" }
                            }
                        }
                    }
                }
            });

            if !params.is_empty() {
                operation["parameters"] = serde_json::Value::Array(params);
            }

            if let Some(tool) = route
                .tool
                .as_deref()
                .and_then(|name| crate::tools::registry().get(name))
            {
                // Generated from the registry: the tool's own schemas.
                operation["x-tool"] = serde_json::Value::String(tool.name().to_string());
                operation["x-effect"] = serde_json::json!(tool.effect().as_str());
                operation["responses"]["200"]["content"][response_type]["schema"] =
                    localize_schema(tool.output_schema(), &mut components);
                if route.method != "GET" {
                    let mut input = tool.input_schema();
                    // What the body does not send: fields the path supplies,
                    // and the preview switch the adapter reads itself.
                    if let Some(properties) =
                        input.get_mut("properties").and_then(|p| p.as_object_mut())
                    {
                        for field in &route.path_fields {
                            properties.remove(field);
                        }
                        if let Some(preview) = &route.preview {
                            properties.insert(
                                preview.clone(),
                                serde_json::json!({
                                    "type": "boolean",
                                    "description": "true to describe the change instead of making it"
                                }),
                            );
                        }
                    }
                    if let Some(required) = input.get_mut("required").and_then(|r| r.as_array_mut())
                    {
                        required.retain(|r| {
                            !r.as_str()
                                .is_some_and(|r| route.path_fields.iter().any(|f| f == r))
                        });
                    }
                    operation["requestBody"] = serde_json::json!({
                        "content": {"application/json": {"schema": localize_schema(input, &mut components)}}
                    });
                }
                if tool.effect() != crate::tools::Effect::Read {
                    operation["responses"]["202"] = serde_json::json!({
                        "description": "A proposal: a person must apply the change"
                    });
                }
            }

            if route.deprecated {
                operation["deprecated"] = serde_json::Value::Bool(true);
            }

            if let Some(description) = &route.description {
                operation["description"] = serde_json::Value::String(description.clone());
            }

            // Convert {id} to OpenAPI {id} format (already correct)
            let path_entry = paths
                .entry(route.path.clone())
                .or_insert_with(|| serde_json::json!({}));
            path_entry[method] = operation;
        }

        serde_json::json!({
            "openapi": "3.0.3",
            "info": {
                "title": "Trovato API",
                "description": "REST API for the Trovato content management system",
                "version": env!("CARGO_PKG_VERSION"),
                "license": {
                    "name": "MIT OR Apache-2.0",
                    "url": "https://github.com/jeremyandrews/trovato#license"
                }
            },
            "servers": [
                {
                    "url": "/",
                    "description": "Current server"
                }
            ],
            "paths": paths,
            "components": { "schemas": components }
        })
    }
}

/// A tool's standalone JSON Schema made to resolve from the OpenAPI document
/// root: its `$defs` move to `components.schemas` and the references follow.
fn localize_schema(
    mut schema: serde_json::Value,
    components: &mut serde_json::Map<String, serde_json::Value>,
) -> serde_json::Value {
    fn rewrite(value: &mut serde_json::Value) {
        match value {
            serde_json::Value::Object(map) => {
                map.remove("$schema");
                if let Some(serde_json::Value::String(r)) = map.get_mut("$ref")
                    && let Some(name) = r.strip_prefix("#/$defs/")
                {
                    *r = format!("#/components/schemas/{name}");
                }
                map.values_mut().for_each(rewrite);
            }
            serde_json::Value::Array(items) => items.iter_mut().for_each(rewrite),
            _ => {}
        }
    }
    let defs = schema.as_object_mut().and_then(|m| m.remove("$defs"));
    rewrite(&mut schema);
    if let Some(serde_json::Value::Object(defs)) = defs {
        for (name, mut def) in defs {
            rewrite(&mut def);
            components.insert(name, def);
        }
    }
    schema
}

#[cfg(test)]
#[allow(clippy::expect_used)] // tests assert by panicking
mod adapter_schema_tests {
    use super::*;

    /// Every `$ref` in `value` resolves from the root of `doc`.
    fn refs_resolve(doc: &serde_json::Value, value: &serde_json::Value) {
        match value {
            serde_json::Value::Object(map) => {
                if let Some(serde_json::Value::String(r)) = map.get("$ref") {
                    let pointer = r.strip_prefix('#').expect("a local reference");
                    assert!(doc.pointer(pointer).is_some(), "{r} does not resolve");
                }
                map.values().for_each(|v| refs_resolve(doc, v));
            }
            serde_json::Value::Array(items) => items.iter().for_each(|v| refs_resolve(doc, v)),
            _ => {}
        }
    }

    #[test]
    fn adapter_schemas_resolve_and_describe_the_body_the_adapter_reads() {
        let doc = RouteRegistry::openapi_document(&[], &[]);
        let list = &doc["paths"]["/api/v1/stages"]["get"]["responses"]["200"];
        refs_resolve(&doc, list);
        assert!(doc.pointer("/components/schemas/StageSummary").is_some());

        let body = &doc["paths"]["/api/v1/stages/{id}/discard"]["post"]["requestBody"]["content"]["application/json"]
            ["schema"];
        assert!(body["properties"].get("stage").is_none(), "{body}");
        assert!(body["properties"].get("entity").is_some(), "{body}");
        assert_eq!(body["properties"]["preview"]["type"], "boolean");
        let required = body["required"].as_array().cloned().unwrap_or_default();
        assert!(!required.iter().any(|r| r == "stage"), "{body}");
        let publish = &doc["paths"]["/api/v1/stages/{id}/publish"]["post"]["requestBody"]["content"]
            ["application/json"]["schema"];
        assert!(publish["properties"].get("stage").is_none(), "{publish}");
    }
}
