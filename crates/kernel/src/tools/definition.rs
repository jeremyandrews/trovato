//! What a tool is: its metadata, its schemas and its handler.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;

use super::error::ToolError;
use super::principal::{Channel, Principal};
use crate::state::AppState;
use crate::tap::UserContext;

/// What a tool does to the site.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Effect {
    /// Changes nothing.
    Read,
    /// Changes something a person can undo from the UI.
    Write,
    /// A delete, or anything a person cannot undo from the UI.
    Destructive,
}

impl Effect {
    /// The word the audit row stores.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
            Self::Destructive => "destructive",
        }
    }
}

/// What running a tool with some input would do, said without doing it.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Description {
    /// One sentence a person can read before agreeing.
    pub summary: String,
    /// The same, structured.
    pub details: Value,
}

/// What a handler is given: the site, the caller and how they came.
#[derive(Clone)]
pub struct ToolContext {
    /// The kernel's services.
    pub state: AppState,
    /// The caller, with permissions loaded for this call.
    pub user: Arc<UserContext>,
    /// Who the caller is and how they proved it.
    pub principal: Principal,
    /// The surface the call came by.
    pub channel: Channel,
}

type BoxFut<T> = Pin<Box<dyn Future<Output = Result<T, ToolError>> + Send>>;
type ExecuteFn = Arc<dyn Fn(ToolContext, Value) -> BoxFut<Value> + Send + Sync>;
type DescribeFn = Arc<dyn Fn(ToolContext, Value) -> BoxFut<Description> + Send + Sync>;

/// One named operation.
#[derive(Clone)]
pub struct Tool {
    name: String,
    title: String,
    description: String,
    effect: Effect,
    idempotent: bool,
    permission: String,
    input_schema: Value,
    output_schema: Value,
    pub(super) input_validator: Option<Arc<jsonschema::Validator>>,
    pub(super) output_validator: Option<Arc<jsonschema::Validator>>,
    execute: ExecuteFn,
    describe: Option<DescribeFn>,
}

impl std::fmt::Debug for Tool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tool")
            .field("name", &self.name)
            .field("effect", &self.effect)
            .finish_non_exhaustive()
    }
}

/// The JSON Schema 2020-12 of `T`, as a JSON value.
pub(super) fn schema_of<T: JsonSchema>() -> Value {
    let settings = schemars::generate::SchemaSettings::draft2020_12();
    let schema = settings.into_generator().into_root_schema_for::<T>();
    serde_json::to_value(schema).unwrap_or_else(|_| serde_json::json!({"type": "object"}))
}

/// Every object schema that lists `properties` and says nothing about
/// `additionalProperties` refuses them.
fn deny_additional_properties(schema: &mut Value) {
    match schema {
        Value::Object(map) => {
            if map.contains_key("properties") && !map.contains_key("additionalProperties") {
                map.insert("additionalProperties".to_string(), Value::Bool(false));
            }
            for value in map.values_mut() {
                deny_additional_properties(value);
            }
        }
        Value::Array(items) => items.iter_mut().for_each(deny_additional_properties),
        _ => {}
    }
}

fn compile(schema: &Value) -> Option<Arc<jsonschema::Validator>> {
    jsonschema::options()
        .should_validate_formats(true)
        .build(schema)
        .ok()
        .map(Arc::new)
}

impl Tool {
    /// Declare a tool. `I` and `O` are the input and output types: their
    /// schemas are generated from them, and the input is validated against
    /// its schema before `execute` ever sees it.
    pub fn new<I, O, F, Fut>(
        name: &str,
        title: &str,
        description: &str,
        effect: Effect,
        permission: &str,
        execute: F,
    ) -> Self
    where
        I: DeserializeOwned + JsonSchema + Send + 'static,
        O: Serialize + JsonSchema + Send + 'static,
        F: Fn(ToolContext, I) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<O, ToolError>> + Send + 'static,
    {
        let mut input_schema = schema_of::<I>();
        deny_additional_properties(&mut input_schema);
        let output_schema = schema_of::<O>();
        let execute: ExecuteFn = Arc::new(move |ctx, input| {
            let parsed: Result<I, _> = serde_json::from_value(input);
            match parsed {
                Err(e) => Box::pin(std::future::ready(Err(ToolError::invalid(
                    "",
                    e.to_string(),
                )))),
                Ok(parsed) => {
                    let fut = execute(ctx, parsed);
                    Box::pin(async move {
                        let out = fut.await?;
                        serde_json::to_value(out).map_err(ToolError::internal)
                    })
                }
            }
        });
        Self {
            name: name.to_string(),
            title: title.to_string(),
            description: description.to_string(),
            effect,
            idempotent: effect == Effect::Read,
            permission: permission.to_string(),
            input_validator: compile(&input_schema),
            output_validator: compile(&output_schema),
            input_schema,
            output_schema,
            execute,
            describe: None,
        }
    }

    /// Mark the tool idempotent (or not): calling it twice with the same
    /// input leaves the site as calling it once does. Reads are by default.
    #[must_use]
    pub fn idempotent(mut self, idempotent: bool) -> Self {
        self.idempotent = idempotent;
        self
    }

    /// The tool's `describe`: what `execute` would do, without doing it.
    /// Every write and destructive tool needs one.
    #[must_use]
    pub fn with_describe<I, F, Fut>(mut self, describe: F) -> Self
    where
        I: DeserializeOwned + Send + 'static,
        F: Fn(ToolContext, I) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Description, ToolError>> + Send + 'static,
    {
        self.describe = Some(Arc::new(move |ctx, input| {
            let parsed: Result<I, _> = serde_json::from_value(input);
            match parsed {
                Err(e) => Box::pin(std::future::ready(Err(ToolError::invalid(
                    "",
                    e.to_string(),
                )))),
                Ok(parsed) => Box::pin(describe(ctx, parsed)),
            }
        }));
        self
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn description(&self) -> &str {
        &self.description
    }

    pub fn effect(&self) -> Effect {
        self.effect
    }

    pub fn is_idempotent(&self) -> bool {
        self.idempotent
    }

    /// The site permission the caller must hold to see or call the tool.
    pub fn permission(&self) -> &str {
        &self.permission
    }

    /// The input schema (JSON Schema 2020-12, an object).
    pub fn input_schema(&self) -> Value {
        self.input_schema.clone()
    }

    /// The input schema, borrowed.
    pub fn input_schema_ref(&self) -> &Value {
        &self.input_schema
    }

    /// The output schema (JSON Schema 2020-12, an object).
    pub fn output_schema(&self) -> Value {
        self.output_schema.clone()
    }

    /// Whether the tool carries a `describe`.
    pub fn has_describe(&self) -> bool {
        self.describe.is_some()
    }

    /// Run the handler. Private to the invoker: nothing else calls it, and a
    /// test scans the source tree to keep it so.
    pub(super) fn call_execute(&self, ctx: ToolContext, input: Value) -> BoxFut<Value> {
        (self.execute)(ctx, input)
    }

    /// Run `describe`. Private to the invoker, like [`Self::call_execute`].
    pub(super) fn call_describe(&self, ctx: ToolContext, input: Value) -> BoxFut<Description> {
        match &self.describe {
            Some(describe) => describe(ctx, input),
            None => Box::pin(std::future::ready(Err(ToolError::Internal))),
        }
    }

    /// What a caller is told about the tool.
    pub fn descriptor(&self) -> ToolDescriptor {
        ToolDescriptor {
            name: self.name.clone(),
            title: self.title.clone(),
            description: self.description.clone(),
            effect: self.effect,
            idempotent: self.idempotent,
            permission: self.permission.clone(),
            input_schema: self.input_schema.clone(),
            output_schema: self.output_schema.clone(),
        }
    }
}

/// A tool as a surface lists it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ToolDescriptor {
    pub name: String,
    pub title: String,
    pub description: String,
    pub effect: Effect,
    pub idempotent: bool,
    pub permission: String,
    pub input_schema: Value,
    pub output_schema: Value,
}
