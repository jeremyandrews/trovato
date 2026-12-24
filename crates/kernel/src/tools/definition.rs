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
    /// The proposal this call is for or applies, when it is one.
    pub proposal_id: Option<uuid::Uuid>,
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
    input_validator: Option<Arc<jsonschema::Validator>>,
    output_validator: Option<Arc<jsonschema::Validator>>,
    execute: ExecuteFn,
    describe: Option<DescribeFn>,
    pub(super) input_gate: Option<InputGate>,
    /// The permission that takes the place of `permission` on a site's own
    /// host ([`Tool::on_a_site`]).
    site_permission: Option<String>,
    /// The schemas that take the place of the tool's own on a site's own
    /// host ([`Tool::without_on_a_site`]).
    site_schemas: Option<SiteSchemas>,
}

/// A tool's schemas on a site's own host, and what holds a call to them.
#[derive(Clone)]
struct SiteSchemas {
    input: Value,
    output: Value,
    input_validator: Option<Arc<jsonschema::Validator>>,
    output_validator: Option<Arc<jsonschema::Validator>>,
}

/// A check of the caller against the input, run after the permission check and
/// before a write is stored as a proposal.
pub(super) type InputGate = fn(&UserContext, &Value) -> Result<(), ToolError>;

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

/// Take the properties `names` out of every object schema in `schema`.
fn remove_properties(schema: &mut Value, names: &[&str]) {
    match schema {
        Value::Object(map) => {
            if let Some(Value::Object(properties)) = map.get_mut("properties") {
                properties.retain(|name, _| !names.contains(&name.as_str()));
            }
            if let Some(Value::Array(required)) = map.get_mut("required") {
                required.retain(|name| !name.as_str().is_some_and(|n| names.contains(&n)));
            }
            for value in map.values_mut() {
                remove_properties(value, names);
            }
        }
        Value::Array(items) => {
            for item in items {
                remove_properties(item, names);
            }
        }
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
            input_gate: None,
            site_permission: None,
            site_schemas: None,
        }
    }

    /// Add a check of the caller against the input, for a permission that
    /// depends on it (a content type's own create permission).
    #[must_use]
    pub(super) fn with_input_gate(mut self, gate: InputGate) -> Self {
        self.input_gate = Some(gate);
        self
    }

    /// On a site's own host the tool takes `permission` instead: for one that
    /// reaches only that site's rows there, by a permission a site's role may
    /// hold where the network's may not.
    #[must_use]
    pub(super) fn on_a_site(mut self, permission: &str) -> Self {
        self.site_permission = Some(permission.to_string());
        self
    }

    /// On a site's own host the tool neither takes nor names the properties
    /// `names`: its input refuses them as it refuses any it does not know,
    /// and its schemas do not list them. For a setting that is the network's
    /// alone. The handler must not return them there.
    #[must_use]
    pub(super) fn without_on_a_site(mut self, names: &[&str]) -> Self {
        let mut input = self.input_schema.clone();
        let mut output = self.output_schema.clone();
        remove_properties(&mut input, names);
        remove_properties(&mut output, names);
        self.site_schemas = Some(SiteSchemas {
            input_validator: compile(&input),
            output_validator: compile(&output),
            input,
            output,
        });
        self
    }

    /// The schemas that hold here, when they are not the tool's own.
    fn schemas_here(&self) -> Option<&SiteSchemas> {
        self.site_schemas
            .as_ref()
            .filter(|_| crate::services::people::site().is_some())
    }

    /// Whether every schema of the tool compiled.
    pub(super) fn schemas_compile(&self) -> bool {
        self.input_validator.is_some()
            && self.output_validator.is_some()
            && self
                .site_schemas
                .as_ref()
                .is_none_or(|s| s.input_validator.is_some() && s.output_validator.is_some())
    }

    /// What holds the input to [`Self::input_schema`].
    pub(super) fn input_validator(&self) -> Option<&jsonschema::Validator> {
        match self.schemas_here() {
            Some(site) => site.input_validator.as_deref(),
            None => self.input_validator.as_deref(),
        }
    }

    /// What holds the output to [`Self::output_schema`].
    pub(super) fn output_validator(&self) -> Option<&jsonschema::Validator> {
        match self.schemas_here() {
            Some(site) => site.output_validator.as_deref(),
            None => self.output_validator.as_deref(),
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

    /// The permission a caller must hold here: on a site's own host the one
    /// `on_a_site` names, when the tool has one. Every check and
    /// every descriptor asks this.
    pub fn permission(&self) -> &str {
        match &self.site_permission {
            Some(permission) if crate::services::people::site().is_some() => permission,
            _ => &self.permission,
        }
    }

    /// The input schema (JSON Schema 2020-12, an object).
    pub fn input_schema(&self) -> Value {
        self.input_schema_ref().clone()
    }

    /// The input schema, borrowed.
    pub fn input_schema_ref(&self) -> &Value {
        self.schemas_here()
            .map_or(&self.input_schema, |site| &site.input)
    }

    /// The output schema (JSON Schema 2020-12, an object).
    pub fn output_schema(&self) -> Value {
        self.schemas_here()
            .map_or(&self.output_schema, |site| &site.output)
            .clone()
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
            permission: self.permission().to_string(),
            input_schema: self.input_schema(),
            output_schema: self.output_schema(),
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

/// What a tool declared as plain data (a plugin's `tap_tools` entry) needs to
/// become a [`Tool`].
pub(super) struct Declared {
    pub name: String,
    pub title: String,
    pub description: String,
    pub effect: Effect,
    pub idempotent: bool,
    pub permission: String,
    pub input_schema: Value,
    pub output_schema: Value,
}

/// A handler over raw JSON, for a tool whose types the kernel does not hold.
pub(super) type RawExecute = ExecuteFn;
/// A `describe` over raw JSON.
pub(super) type RawDescribe = DescribeFn;

impl Tool {
    /// A tool built from schemas given as JSON, with handlers over raw JSON.
    /// `Err` names the schema that does not compile.
    pub(super) fn from_declared(
        declared: Declared,
        execute: RawExecute,
        describe: Option<RawDescribe>,
    ) -> Result<Self, String> {
        let mut input_schema = declared.input_schema;
        if !input_schema.is_object()
            || input_schema.get("type").and_then(Value::as_str) != Some("object")
        {
            return Err(
                "input_schema must be a JSON Schema object with \"type\": \"object\"".into(),
            );
        }
        if !declared.output_schema.is_object() {
            return Err("output_schema must be a JSON Schema object".into());
        }
        deny_additional_properties(&mut input_schema);
        let input_validator = compile(&input_schema)
            .ok_or_else(|| "input_schema is not a valid JSON Schema".to_string())?;
        let output_validator = compile(&declared.output_schema)
            .ok_or_else(|| "output_schema is not a valid JSON Schema".to_string())?;
        Ok(Self {
            name: declared.name,
            title: declared.title,
            description: declared.description,
            effect: declared.effect,
            idempotent: declared.idempotent,
            permission: declared.permission,
            input_validator: Some(input_validator),
            output_validator: Some(output_validator),
            input_schema,
            output_schema: declared.output_schema,
            execute,
            describe,
            input_gate: None,
            site_permission: None,
            site_schemas: None,
        })
    }
}
