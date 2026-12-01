//! A tool, declared once (B419a design §1): its schema, its effect, its
//! permission, and the handler the invoker alone may run.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::state::AppState;
use crate::tap::UserContext;
use crate::tools::error::ToolError;

/// A future a tool handler returns, boxed so [`ToolDef`] can hold handlers of
/// different concrete types behind one field.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// What running a tool does to the site's data.
///
/// `Write` and `Destructive` tools must carry a `describe` handler (the
/// registry refuses to build otherwise); `Read` need not.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Effect {
    /// Looks, changes nothing.
    Read,
    /// Changes something a person could undo from the UI.
    Write,
    /// A delete, or anything a person cannot undo from the UI.
    Destructive,
}

impl Effect {
    /// The word stored in the audit row and used to build the rate-limit
    /// bucket name (`tool_<effect>`).
    pub fn as_str(self) -> &'static str {
        match self {
            Effect::Read => "read",
            Effect::Write => "write",
            Effect::Destructive => "destructive",
        }
    }
}

/// Which way in a call to `tools::invoke` arrived through.
///
/// More surfaces arrive in later parts of B419; this part knows the two that
/// exist today.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Channel {
    /// The JSON API, reached with a browser's session cookie: a person
    /// looking at their own screen.
    HttpSession,
    /// The JSON API, reached with a `Bearer` API token: a machine caller.
    HttpToken,
    /// The MCP server.
    Mcp,
}

impl Channel {
    /// The word stored in the audit row.
    pub fn as_str(self) -> &'static str {
        match self {
            Channel::HttpSession => "http_session",
            Channel::HttpToken => "http_token",
            Channel::Mcp => "mcp",
        }
    }

    /// Whether this channel is driven by an AI model rather than a person at
    /// a keyboard, for the AI token budget step. MCP is the one AI channel
    /// this part knows; the Assistant and the in site AI join it later.
    pub fn is_ai(self) -> bool {
        matches!(self, Channel::Mcp)
    }

    /// Whether this channel is a person looking at their own screen: the one
    /// case a successful read is not audited (design §5).
    pub fn is_interactive_browser(self) -> bool {
        matches!(self, Channel::HttpSession)
    }
}

/// What a `Write` or `Destructive` tool's `describe` reports: what `execute`
/// would do, without doing it.
#[derive(Debug, Clone, Serialize)]
pub struct Description {
    /// One line, for a person approving a proposal to read at a glance.
    pub summary: String,
    /// Whatever detail the tool wants to show alongside the summary.
    pub details: Value,
}

/// What a handler is given to run with: the site, who is calling, and
/// through which surface.
#[derive(Clone)]
pub struct ToolContext {
    /// The running site.
    pub state: AppState,
    /// Who is calling, already resolved to their permissions.
    pub principal: UserContext,
    /// The surface the call arrived through.
    pub channel: Channel,
}

tokio::task_local! {
    /// Set for the lifetime of a handler call made by `tools::invoke`, and by
    /// nothing else. [`ToolDef::execute`] and [`ToolDef::describe`] both
    /// check it before doing anything, so a second code path calling a
    /// handler directly — the defect `tests/tools_registry_test.rs` guards
    /// against — fails rather than silently working.
    static IN_INVOKER: ();
}

/// Run `fut` marked as a call the invoker is making. The only place this is
/// called is `tools::invoke`.
pub(crate) async fn invoker_scope<F: Future>(fut: F) -> F::Output {
    IN_INVOKER.scope((), fut).await
}

/// `Ok(())` inside [`invoker_scope`], `Err` everywhere else.
fn require_invoker() -> Result<(), ToolError> {
    if IN_INVOKER.try_with(|()| ()).is_ok() {
        Ok(())
    } else {
        Err(ToolError::Internal)
    }
}

type ExecuteFn =
    Arc<dyn Fn(ToolContext, Value) -> BoxFuture<'static, Result<Value, ToolError>> + Send + Sync>;
type DescribeFn = Arc<
    dyn Fn(ToolContext, Value) -> BoxFuture<'static, Result<Description, ToolError>> + Send + Sync,
>;

/// One declared tool: its name, its schemas, its effect and permission, and
/// the handler [`tools::invoke`](crate::tools::invoke) alone may run.
pub struct ToolDef {
    name: &'static str,
    title: &'static str,
    description: &'static str,
    input_schema: Value,
    output_schema: Value,
    input_validator: jsonschema::Validator,
    output_validator: jsonschema::Validator,
    effect: Effect,
    idempotent: bool,
    permission: &'static str,
    execute: ExecuteFn,
    describe: Option<DescribeFn>,
}

impl std::fmt::Debug for ToolDef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolDef")
            .field("name", &self.name)
            .field("effect", &self.effect)
            .field("permission", &self.permission)
            .field("has_describe", &self.describe.is_some())
            .finish_non_exhaustive()
    }
}

impl ToolDef {
    /// Start declaring a tool named `name`: its input and output schemas are
    /// generated from `I` and `O` right away, with `schemars`.
    pub fn builder<I, O>(
        name: &'static str,
        title: &'static str,
        description: &'static str,
    ) -> ToolDefBuilder<I, O>
    where
        I: schemars::JsonSchema,
        O: schemars::JsonSchema,
    {
        ToolDefBuilder::new(name, title, description)
    }

    /// `[a-z][a-z0-9_]*`, at most 64 characters, prefixed by its owner.
    pub fn name(&self) -> &'static str {
        self.name
    }

    /// A short label for a person, not a model.
    pub fn title(&self) -> &'static str {
        self.title
    }

    /// Written for a model to read.
    pub fn description(&self) -> &'static str {
        self.description
    }

    /// A JSON Schema 2020-12 object.
    pub fn input_schema(&self) -> &Value {
        &self.input_schema
    }

    /// A JSON Schema 2020-12 object.
    pub fn output_schema(&self) -> &Value {
        &self.output_schema
    }

    /// What running this tool does to the site's data.
    pub fn effect(&self) -> Effect {
        self.effect
    }

    /// Whether calling this tool twice with the same input has the same
    /// effect as calling it once.
    pub fn idempotent(&self) -> bool {
        self.idempotent
    }

    /// The site permission the caller must hold to see or call this tool.
    pub fn permission(&self) -> &'static str {
        self.permission
    }

    /// Whether this tool carries a `describe` handler.
    pub fn has_describe(&self) -> bool {
        self.describe.is_some()
    }

    /// Validate `input` against [`Self::input_schema`], the invoker's second
    /// step. `Err` names the JSON Pointer of the first value that failed.
    pub fn validate_input(&self, input: &Value) -> Result<(), ToolError> {
        if let Some(error) = self.input_validator.iter_errors(input).next() {
            return Err(ToolError::InvalidInput {
                pointer: pointer_for(&error),
                message: error.to_string(),
            });
        }
        Ok(())
    }

    /// In debug builds and under `cfg(test)`, log (never surface) a mismatch
    /// between `output` and [`Self::output_schema`] — the invoker's step 10:
    /// a handler whose output drifts from its declared schema is the
    /// kernel's own bug.
    pub(crate) fn check_output_schema(&self, output: &Value) {
        if cfg!(any(debug_assertions, test))
            && let Some(error) = self.output_validator.iter_errors(output).next()
        {
            tracing::error!(
                tool = self.name,
                error = %error,
                "tool output does not match its own output_schema"
            );
        }
    }

    /// Run the handler. Refuses with [`ToolError::Internal`] unless called
    /// from inside [`invoker_scope`] — in production that means from
    /// [`tools::invoke`](crate::tools::invoke) and nowhere else.
    pub async fn execute(&self, ctx: ToolContext, input: Value) -> Result<Value, ToolError> {
        require_invoker()?;
        (self.execute)(ctx, input).await
    }

    /// Run the `describe` handler, or answer `Ok(None)` for a tool that
    /// carries none (every `Read` tool). Same guard as [`Self::execute`].
    pub async fn describe(
        &self,
        ctx: ToolContext,
        input: Value,
    ) -> Result<Option<Description>, ToolError> {
        require_invoker()?;
        match &self.describe {
            Some(handler) => handler(ctx, input).await.map(Some),
            None => Ok(None),
        }
    }
}

/// Builds one [`ToolDef`]. `I` is the input type, `O` the output type; both
/// must implement `schemars::JsonSchema`, and the handlers given to
/// [`Self::execute`] and [`Self::describe`] additionally need `I:
/// DeserializeOwned` and (for `execute`) `O: Serialize`.
pub struct ToolDefBuilder<I, O> {
    name: &'static str,
    title: &'static str,
    description: &'static str,
    input_schema: Value,
    output_schema: Value,
    effect: Effect,
    idempotent: bool,
    permission: &'static str,
    execute: Option<ExecuteFn>,
    describe: Option<DescribeFn>,
    _types: std::marker::PhantomData<fn() -> (I, O)>,
}

impl<I, O> ToolDefBuilder<I, O>
where
    I: schemars::JsonSchema,
    O: schemars::JsonSchema,
{
    fn new(name: &'static str, title: &'static str, description: &'static str) -> Self {
        Self {
            name,
            title,
            description,
            input_schema: schema_for::<I>(),
            output_schema: schema_for::<O>(),
            effect: Effect::Read,
            idempotent: false,
            permission: "",
            execute: None,
            describe: None,
            _types: std::marker::PhantomData,
        }
    }

    /// What running this tool does to the site's data. `Read` unless set.
    #[must_use]
    pub fn effect(mut self, effect: Effect) -> Self {
        self.effect = effect;
        self
    }

    /// Whether calling this tool twice with the same input has the same
    /// effect as calling it once. `false` unless set.
    #[must_use]
    pub fn idempotent(mut self, idempotent: bool) -> Self {
        self.idempotent = idempotent;
        self
    }

    /// The site permission the caller must hold to see or call this tool.
    #[must_use]
    pub fn permission(mut self, permission: &'static str) -> Self {
        self.permission = permission;
        self
    }

    /// The handler `tools::invoke` runs: given the context and the typed
    /// input, produce the typed output or fail. A failure is logged and
    /// reported to the caller as [`ToolError::Internal`] unless it carries a
    /// more specific meaning the invoker recognizes (`content::WriteDenied`,
    /// or the `ItemService` "access denied" convention).
    #[must_use]
    pub fn execute<F, Fut>(mut self, handler: F) -> Self
    where
        I: DeserializeOwned + Send + 'static,
        O: Serialize + Send + 'static,
        F: Fn(ToolContext, I) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = anyhow::Result<O>> + Send + 'static,
    {
        let handler = Arc::new(handler);
        self.execute = Some(Arc::new(move |ctx, value| {
            let handler = Arc::clone(&handler);
            Box::pin(async move {
                let input: I = serde_json::from_value(value).map_err(|e| {
                    tracing::error!(error = %e, "tool input passed schema validation but failed to deserialize");
                    ToolError::Internal
                })?;
                let output = handler(ctx, input).await.map_err(map_handler_error)?;
                serde_json::to_value(output).map_err(|e| {
                    tracing::error!(error = %e, "tool output failed to serialize");
                    ToolError::Internal
                })
            })
        }));
        self
    }

    /// The handler for `describe`: reports what `execute` would do, without
    /// doing it. Required for a `Write` or `Destructive` tool; the registry
    /// refuses to build otherwise.
    #[must_use]
    pub fn describe<F, Fut>(mut self, handler: F) -> Self
    where
        I: DeserializeOwned + Send + 'static,
        F: Fn(ToolContext, I) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = anyhow::Result<Description>> + Send + 'static,
    {
        let handler = Arc::new(handler);
        self.describe = Some(Arc::new(move |ctx, value| {
            let handler = Arc::clone(&handler);
            Box::pin(async move {
                let input: I = serde_json::from_value(value).map_err(|e| {
                    tracing::error!(error = %e, "tool input passed schema validation but failed to deserialize");
                    ToolError::Internal
                })?;
                handler(ctx, input).await.map_err(map_handler_error)
            })
        }));
        self
    }

    /// Finish the declaration. Does not validate the name or require
    /// `describe`: that is [`crate::tools::registry::ToolRegistryBuilder::build`]'s
    /// job, once, for every tool at once.
    ///
    /// # Panics
    ///
    /// If [`Self::execute`] was never called.
    #[allow(clippy::expect_used)]
    pub fn build(self) -> ToolDef {
        let input_validator = jsonschema::validator_for(&self.input_schema)
            .expect("a schema generated by schemars must compile as JSON Schema 2020-12");
        let output_validator = jsonschema::validator_for(&self.output_schema)
            .expect("a schema generated by schemars must compile as JSON Schema 2020-12");
        ToolDef {
            name: self.name,
            title: self.title,
            description: self.description,
            input_schema: self.input_schema,
            output_schema: self.output_schema,
            input_validator,
            output_validator,
            effect: self.effect,
            idempotent: self.idempotent,
            permission: self.permission,
            execute: self
                .execute
                .expect("a tool must declare an execute handler"),
            describe: self.describe,
        }
    }
}

/// Map a handler's `anyhow::Error` to the `ToolError` it means, where the
/// handler used a type the invoker recognizes; otherwise log it and report
/// [`ToolError::Internal`], never the message itself.
fn map_handler_error(e: anyhow::Error) -> ToolError {
    if let Some(denied) = e.downcast_ref::<crate::content::WriteDenied>() {
        return ToolError::Forbidden {
            permission: denied.to_string(),
        };
    }
    // `ItemService`'s long-standing convention (routes::item, the MCP tools
    // this part replaces): item-level access denial is reported as "not
    // found", so a caller who may not see an item cannot tell it apart from
    // one that does not exist.
    if e.to_string().contains("access denied") {
        return ToolError::NotFound;
    }
    tracing::error!(error = %e, "tool handler failed");
    ToolError::Internal
}

/// The JSON Pointer naming what failed. For most keywords that is simply the
/// instance path `jsonschema` already found the error at; a missing
/// `required` property has nothing at its own location to point to (there is
/// no value there), so its pointer is the instance path with the missing
/// property's name appended, which is what names the actual problem.
fn pointer_for(error: &jsonschema::ValidationError<'_>) -> String {
    let base = error.instance_path.to_string();
    if let jsonschema::error::ValidationErrorKind::Required { property } = &error.kind
        && let Some(name) = property.as_str()
    {
        return format!("{base}/{name}");
    }
    base
}

/// A JSON Schema 2020-12 object for `T`, with `"additionalProperties": false`
/// added when `T` is an object schema that does not already say otherwise
/// (design §1: an input object defaults closed).
fn schema_for<T: schemars::JsonSchema>() -> Value {
    let settings = schemars::generate::SchemaSettings::draft2020_12();
    let schema = settings.into_generator().into_root_schema_for::<T>();
    let mut value = serde_json::to_value(schema).unwrap_or_else(|_| serde_json::json!({}));
    if let Value::Object(map) = &mut value
        && map.get("type").and_then(Value::as_str) == Some("object")
        && !map.contains_key("additionalProperties")
    {
        map.insert("additionalProperties".to_string(), Value::Bool(false));
    }
    value
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[derive(Debug, serde::Deserialize, serde::Serialize, schemars::JsonSchema)]
    struct In {
        name: String,
    }

    #[test]
    fn schema_for_an_object_defaults_additional_properties_false() {
        let schema = schema_for::<In>();
        assert_eq!(schema["additionalProperties"], Value::Bool(false));
        assert_eq!(schema["properties"]["name"]["type"], "string");
    }

    // The guard itself — a handler called outside `invoker_scope` refuses,
    // inside it runs — is exercised end to end, with a real `AppState`, by
    // `tests/tools_registry_test.rs::calling_a_handler_directly_trips_the_guard`.
}
