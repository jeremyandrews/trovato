//! Form service for building, processing, and AJAX handling.

use std::collections::HashMap;
use std::sync::Arc;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::PgPool;
use tower_sessions::Session;
use tracing::{debug, warn};

use crate::services::human_check::HumanCheck;
use crate::tap::{RequestState, TapDispatcher};
use crate::theme::ThemeEngine;

use super::ajax::AjaxResponse;
use super::csrf::{generate_csrf_token, verify_csrf_token};
use super::types::Form;

/// The library `trovato_ai`'s AI Assist buttons need, and the class each
/// button carries.
const ASSIST_LIBRARY: &str = "ai_assist";
/// The class token an AI Assist button carries.
const ASSIST_CLASS: &str = "ai-assist-btn";

/// `html` without its AI Assist buttons: each `<button>` whose class list
/// holds [`ASSIST_CLASS`], through its `</button>`. Any other markup stays.
fn strip_assist_buttons(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(start) = rest.find("<button") {
        let Some(open_end) = rest[start..].find('>').map(|i| start + i + 1) else {
            break;
        };
        let tag = &rest[start..open_end];
        let is_assist = tag
            .split("class=\"")
            .nth(1)
            .and_then(|value| value.split('"').next())
            .is_some_and(|classes| classes.split_whitespace().any(|c| c == ASSIST_CLASS));
        let close = rest[open_end..]
            .find("</button>")
            .map(|i| open_end + i + "</button>".len());
        match (is_assist, close) {
            (true, Some(close)) => {
                out.push_str(&rest[..start]);
                rest = &rest[close..];
            }
            _ => {
                out.push_str(&rest[..open_end]);
                rest = &rest[open_end..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Take the AI Assist buttons a plugin added, and their script, off `form`
/// while the AI switch refuses generation (B409b), or a hosted site has no AI
/// provider of its own: a control that would only
/// be refused is not shown. The buttons work only through their script, so
/// only a form that names it asks the switch.
async fn hide_assist_when_off(form: &mut Form, state: &RequestState) {
    fn strip(elements: &mut std::collections::BTreeMap<String, super::FormElement>) {
        for element in elements.values_mut() {
            if let Some(suffix) = element.suffix.as_deref()
                && suffix.contains(ASSIST_CLASS)
            {
                let kept = strip_assist_buttons(suffix);
                element.suffix = (!kept.trim().is_empty()).then_some(kept);
            }
            strip(&mut element.children);
        }
    }
    if !form.libraries.iter().any(|l| l == ASSIST_LIBRARY) {
        return;
    }
    let refused = match state.services().and_then(|s| s.ai_providers.as_ref()) {
        Some(ai) => {
            !ai.ai_offered(crate::services::ai_switch::AiFeature::Generation)
                .await
        }
        // No AI service to ask: nothing could answer the buttons.
        None => true,
    };
    if refused {
        form.libraries.retain(|l| l != ASSIST_LIBRARY);
        strip(&mut form.elements);
    }
}

/// Form service for managing forms.
pub struct FormService {
    pool: PgPool,
    dispatcher: Arc<TapDispatcher>,
    theme: Arc<ThemeEngine>,
    /// The `form.human_check` slot: the built in provider (no form marked)
    /// unless [`Self::with_human_check`] set the operator's choice.
    human_check: Arc<HumanCheck>,
}

/// Take every human check element out of `elements`: only the kernel adds
/// one, after the plugins have had the form.
pub(super) fn strip_human_checks(
    elements: &mut std::collections::BTreeMap<String, super::FormElement>,
) {
    elements.retain(|_, e| !matches!(e.element_type, super::ElementType::HumanCheck { .. }));
    for element in elements.values_mut() {
        strip_human_checks(&mut element.children);
    }
}

/// Whether `element` is a submit button or holds one.
fn holds_submit(element: &super::FormElement) -> bool {
    matches!(element.element_type, super::ElementType::Submit { .. })
        || element.children.values().any(holds_submit)
}

/// Add the human check widget to `form`, just above its first button (or
/// last, when it has none), so no alteration can move or remove it.
fn add_human_check(form: &mut Form, widget: Option<&crate::services::human_check::Widget>) {
    let weight = form
        .elements
        .values()
        .filter(|e| holds_submit(e))
        .map(|e| e.weight)
        .min()
        .map(|w| w.saturating_sub(1))
        .or_else(|| {
            form.elements
                .values()
                .map(|e| e.weight)
                .max()
                .map(|w| w.saturating_add(1))
        })
        .unwrap_or(0);
    form.elements.insert(
        crate::services::human_check::ELEMENT.to_string(),
        super::FormElement::human_check(widget).weight(weight),
    );
}

impl FormService {
    /// Create a new form service.
    pub fn new(pool: PgPool, dispatcher: Arc<TapDispatcher>, theme: Arc<ThemeEngine>) -> Self {
        Self {
            pool,
            dispatcher,
            theme,
            human_check: Arc::new(HumanCheck::default()),
        }
    }

    /// The service with the operator's `form.human_check` choice.
    #[must_use]
    pub fn with_human_check(mut self, human_check: Arc<HumanCheck>) -> Self {
        self.human_check = human_check;
        self
    }

    /// The `form.human_check` slot this service checks marked forms with.
    pub fn human_check(&self) -> &HumanCheck {
        &self.human_check
    }

    /// The human check for a submission of `form_id` that does not come
    /// through [`Self::process`] (a JSON request standing for the form): the
    /// token is read from `values` under the provider's token field. `Ok`
    /// when the form is not marked or `state`'s viewer is signed in.
    ///
    /// `values` must hold only the body's fields the request does not read
    /// itself (a `#[serde(flatten)]` remainder), so a token field naming one
    /// of the request's own fields, a password among them, finds nothing
    /// there and the submission is refused for want of a token.
    ///
    /// # Errors
    ///
    /// The refusal's words, as [`HumanCheck::verify`] gives them.
    pub async fn human_check_values(
        &self,
        form_id: &str,
        values: &serde_json::Map<String, Value>,
        state: &RequestState,
        client_address: &str,
    ) -> std::result::Result<(), String> {
        if !self.human_check.applies(form_id, &state.user) {
            return Ok(());
        }
        self.human_check
            .verify(
                &self.dispatcher,
                state,
                form_id,
                &[],
                |field| {
                    values
                        .get(field)
                        .and_then(Value::as_str)
                        .map(str::to_string)
                },
                client_address,
            )
            .await
    }

    /// Finish building `form`: mint its CSRF token, let plugins alter it, and
    /// save `form_state` with the inputs the altered form renders. A GET form
    /// is only altered: it gets no token and nothing is saved.
    ///
    /// `tap_form_alter` runs once per implementing plugin in weight order, each
    /// receiving the previous plugin's output, so two plugins altering one form
    /// compose. An empty or unparsable answer leaves the form as it was. A
    /// plugin cannot change the form's id, build id, method, action or
    /// associated inputs, nor the type, name or presence of an element the
    /// kernel built (`alter_guard`, B364). Whether a token and saved state
    /// exist is decided by the method before alteration, so a plugin turning a
    /// GET form into a POST one would get a form that can never submit. The
    /// CSRF token is minted after the plugins ran, so none is handed it. On an
    /// account form (an id starting `user_`) every alteration is discarded.
    ///
    /// The rendered input list ([`Form::rendered_inputs`]) is taken after
    /// alteration and kept server side in `form_state`; the submission builder
    /// writes those inputs and nothing else.
    pub async fn build(
        &self,
        form: Form,
        session: &Session,
        state: &RequestState,
        form_state: FormState,
    ) -> Result<Form> {
        crate::shallow::shallow(self.build_boxed(form, session, state, form_state)).await
    }

    /// `build`'s body, boxed by it (`crate::shallow`).
    async fn build_boxed(
        &self,
        mut form: Form,
        session: &Session,
        state: &RequestState,
        mut form_state: FormState,
    ) -> Result<Form> {
        // A GET form (a listing's filter, a search box) changes nothing, so it
        // carries no token and no saved state: only plugins' alterations.
        let get = form.method.eq_ignore_ascii_case("get");
        // What the kernel built: each alteration is held to it, and the
        // token is minted only after the plugins have seen the form, so no
        // plugin is ever handed it.
        let kernel = form.clone();
        let account = super::alter_guard::is_account_form(&kernel.form_id);
        let (form_id, build_id, associated) = (
            kernel.form_id.clone(),
            kernel.form_build_id.clone(),
            kernel.associated_inputs.clone(),
        );

        for handler in self
            .dispatcher
            .registry()
            .get_handlers("tap_form_alter")
            .iter()
        {
            let plugin = handler.plugin.info.name.clone();
            let input = serde_json::to_string(&form)?;
            let Some(result) = self
                .dispatcher
                .dispatch_to_plugin("tap_form_alter", &input, &plugin, state.clone())
                .await
            else {
                continue;
            };
            if result.output.is_empty() || result.output == "{}" {
                continue;
            }
            match serde_json::from_str::<Form>(&result.output) {
                Ok(altered) if account => {
                    // The account forms take no alteration at all (B364).
                    let unchanged =
                        serde_json::to_value(&altered).ok() == serde_json::to_value(&form).ok();
                    if !unchanged {
                        warn!(
                            plugin = %plugin,
                            form_id = %form_id,
                            "discarded a plugin's alteration of an account form"
                        );
                    }
                }
                Ok(altered) => {
                    debug!(plugin = %plugin, form_id = %form_id, "form altered by plugin");
                    form = super::alter_guard::guard(&plugin, &kernel, altered);
                    form.form_id = form_id.clone();
                    form.form_build_id = build_id.clone();
                    form.token.clear();
                    form.associated_inputs = associated.clone();
                    form.ajax_token.clear();
                }
                Err(e) => {
                    warn!(plugin = %plugin, error = %e, "failed to parse form alteration");
                }
            }
        }

        hide_assist_when_off(&mut form, state).await;

        // The human check widget, after every alteration so none can remove
        // or change it; any a plugin put on the form is taken out first. A
        // refused description still adds the element, which then says the
        // form cannot be sent, and `process` refuses every submission.
        strip_human_checks(&mut form.elements);
        if !get && self.human_check.applies(&form_id, &state.user) {
            // Every name the form holds, by base name, the kernel's hidden
            // fields with them: the provider's token field may be none of
            // them, or reading it would hand the provider that input.
            let mut taken: Vec<String> = form
                .all_elements()
                .iter()
                .map(|(name, _)| name.split('[').next().unwrap_or(name).to_string())
                .chain(
                    ["_token", "_form_build_id", "_ajax_token"]
                        .into_iter()
                        .map(str::to_string),
                )
                .chain(
                    form.associated_inputs
                        .iter()
                        .map(|n| n.split('[').next().unwrap_or(n).to_string()),
                )
                .collect();
            taken.sort();
            taken.dedup();
            let held = taken
                .iter()
                .any(|n| n == crate::services::human_check::ELEMENT);
            let widget = self
                .human_check
                .describe(&self.dispatcher, state)
                .await
                .ok()
                .filter(|w| {
                    let refs: Vec<&str> = taken.iter().map(String::as_str).collect();
                    !crate::services::human_check::collides(&w.token_field, &refs)
                });
            if held {
                // The widget's name is the kernel's on a marked form: the
                // form keeps its own element, gets no widget and, with no
                // names recorded, refuses every anonymous submission.
                tracing::error!(
                    form_id = %form_id,
                    "a form marked for the human check holds an element named `human_check`, which the kernel reserves: anonymous submissions are refused"
                );
            } else {
                if widget.is_none() {
                    warn!(form_id = %form_id, "no usable human check description for this form: anonymous submissions are refused");
                } else {
                    form_state.extra.insert(
                        crate::services::human_check::TAKEN_NAMES.to_string(),
                        Value::from(taken),
                    );
                }
                add_human_check(&mut form, widget.as_deref());
            }
        }

        if get {
            return Ok(form);
        }
        form.token = generate_csrf_token(session).await;
        if form.uses_ajax() {
            form.ajax_token = generate_csrf_token(session).await;
        }
        // How many values each "Add another" field shows, so the next one
        // the server builds takes the next delta.
        for (name, element) in form.all_elements() {
            if element.attr(super::types::ADD_ANOTHER).is_some() {
                let count = element
                    .attr(super::types::SLOT_COUNT)
                    .and_then(|n| n.as_u64())
                    .and_then(|n| usize::try_from(n).ok())
                    .unwrap_or(element.children.len());
                form_state
                    .extra
                    .insert(format!("{name}_count"), Value::from(count));
            }
        }

        // An admin form renders through the admin templates, and so must the
        // values an AJAX call adds to it later.
        if form.action.starts_with("/admin") {
            form_state
                .extra
                .insert(ADMIN_FORM.to_string(), Value::Bool(true));
        }
        form_state.form_id = form_id;
        form_state.form_build_id = build_id.clone();
        form_state.rendered_fields = form.rendered_inputs();
        if let Err(e) = self.save_state(&build_id, &form_state).await {
            // The submission then answers "expired" rather than guessing.
            warn!(error = %e, "failed to save form state");
        }

        Ok(form)
    }

    /// Check a submission of the form saved under `form_build_id`.
    ///
    /// Verifies the CSRF token, recalls the form state (built for this user),
    /// runs the built-in checks `validate` performs (for an item form, the
    /// submission builder), then `tap_form_validate`. Returns the state and
    /// the value `validate` produced, or every error at once.
    ///
    /// `tap_form_submit` is not dispatched here: the caller saves first and
    /// then calls [`Self::submitted`], so a plugin never hears of a submission
    /// the save refused.
    pub async fn process<T>(
        &self,
        form_build_id: &str,
        posted: &crate::content::submission::PostedForm,
        session: &Session,
        state: &RequestState,
        validate: impl FnOnce(&FormState) -> std::result::Result<T, Vec<ValidationError>>,
    ) -> std::result::Result<(FormState, T), ProcessError> {
        let csrf_token = posted.get("_token").unwrap_or("");
        if !verify_csrf_token(session, csrf_token)
            .await
            .unwrap_or(false)
        {
            return Err(ProcessError::Csrf);
        }

        let Some(form_state) = self.recall(form_build_id, state.user.id).await else {
            return Err(ProcessError::Invalid(vec![ValidationError::form(
                FORM_EXPIRED,
            )]));
        };

        let built = validate(&form_state);
        let mut errors = match &built {
            Ok(_) => Vec::new(),
            Err(errors) => errors.clone(),
        };

        // The human check of a marked form an anonymous visitor posts, once,
        // before any plugin hears of the submission. The token is read from
        // the raw submission: the provider's script adds its field in the
        // browser, so it is never one of the rendered inputs. A refusal is
        // shown beside the widget and no plugin is asked.
        if self.human_check.applies(&form_state.form_id, &state.user) {
            let client = crate::services::audit::AuditActor::current().ip;
            // The names the form held when it was built; a form that was
            // built without a usable widget recorded none and is refused.
            let taken: Option<Vec<&str>> = form_state
                .extra
                .get(crate::services::human_check::TAKEN_NAMES)
                .and_then(Value::as_array)
                .map(|names| names.iter().filter_map(Value::as_str).collect());
            let checked = match &taken {
                None => Err(crate::services::human_check::TRY_AGAIN.to_string()),
                Some(taken) => {
                    self.human_check
                        .verify(
                            &self.dispatcher,
                            state,
                            &form_state.form_id,
                            taken,
                            |field| posted.get(field).map(str::to_string),
                            &client,
                        )
                        .await
                }
            };
            if let Err(message) = checked {
                errors.push(ValidationError::field(
                    crate::services::human_check::ELEMENT,
                    message,
                ));
                return Err(ProcessError::Invalid(errors));
            }
        }

        errors.extend(
            self.validate_values(
                &form_state,
                posted_values(posted, &form_state.rendered_fields),
                state,
            )
            .await,
        );

        match built {
            Ok(value) if errors.is_empty() => Ok((form_state, value)),
            _ => Err(ProcessError::Invalid(errors)),
        }
    }

    /// `tap_form_validate` for `values` of the form `form_state` saved: every
    /// plugin's errors, in dispatch order. [`Self::process`] runs it on a
    /// posted form; a submission that arrives another way (an AJAX trigger
    /// that saves) runs it itself, with `values_of_rendered` applied, so
    /// plugins check it as they would the post.
    pub async fn validate_values(
        &self,
        form_state: &FormState,
        values: serde_json::Map<String, Value>,
        state: &RequestState,
    ) -> Vec<ValidationError> {
        self.dispatch_validate(&form_state.form_id, &values, form_state.item_id, state)
            .await
    }

    /// Dispatch `tap_form_validate` with `{form_id, values, item_id}` and
    /// collect every plugin's errors. `item_id` is the item an edit form
    /// edits (`None` on an add form), so a plugin validating a field it owns
    /// can read the item's stored state (B326); symmetric with
    /// `tap_form_submit`, which has carried it since B71.
    async fn dispatch_validate(
        &self,
        form_id: &str,
        values: &serde_json::Map<String, Value>,
        item_id: Option<uuid::Uuid>,
        state: &RequestState,
    ) -> Vec<ValidationError> {
        let validate_input = serde_json::json!({
            "form_id": form_id,
            "values": values,
            "item_id": item_id,
        });
        let input = serde_json::to_string(&validate_input).unwrap_or_default();
        let mut errors = Vec::new();
        for result in self
            .dispatcher
            .dispatch("tap_form_validate", &input, state.clone())
            .await
        {
            if result.output.is_empty() || result.output == "{}" {
                continue;
            }
            match serde_json::from_str::<TapValidationResult>(&result.output) {
                Ok(tap) => errors.extend(tap.errors.into_iter().map(TapError::into_error)),
                Err(e) => warn!(
                    plugin = %result.plugin_name,
                    error = %e,
                    "failed to parse tap_form_validate result"
                ),
            }
        }
        errors
    }

    /// `tap_form_validate` for a submission that is not a form: the JSON item
    /// API (B326).
    ///
    /// A JSON body keeps its own contract (no CSRF form, no `form_build_id`,
    /// `fields` sent as is, see `routes::item::submitted_fields`), so it
    /// never calls [`Self::process`]. But a plugin that owns an undeclared
    /// `fields` key (scheduled publishing's `field_publish_on` /
    /// `field_unpublish_on`, for one) still needs to refuse a bad value on
    /// this path, or the HTML form would be the only guard. This dispatches
    /// the same `tap_form_validate` the form path uses, with a synthetic
    /// `form_id` (`json_item_{item_type}`) a plugin can recognize alongside
    /// its real form ids, so one function validates both paths.
    pub async fn validate_fields(
        &self,
        item_type: &str,
        fields: &serde_json::Map<String, Value>,
        item_id: Option<uuid::Uuid>,
        state: &RequestState,
    ) -> Vec<ValidationError> {
        self.dispatch_validate(&format!("json_item_{item_type}"), fields, item_id, state)
            .await
    }

    /// `tap_form_validate` for a JSON request that stands for the form
    /// `form_id`, with the values that form posts: the comment API's
    /// `comment_form`, `comment_edit` and `comment_delete`.
    pub async fn validate_submission(
        &self,
        form_id: &str,
        values: &serde_json::Map<String, Value>,
        item_id: Option<uuid::Uuid>,
        state: &RequestState,
    ) -> Vec<ValidationError> {
        self.dispatch_validate(form_id, values, item_id, state)
            .await
    }

    /// Tell plugins a submission was saved: `tap_form_submit`, once.
    ///
    /// The input is `{form_id, values, item_id}`: the posted values of the
    /// inputs the form rendered, and the item the save created or updated, if
    /// any.
    pub async fn submitted(
        &self,
        form_state: &FormState,
        posted: &crate::content::submission::PostedForm,
        item_id: Option<uuid::Uuid>,
        state: &RequestState,
    ) {
        self.submitted_values(
            form_state,
            posted_values(posted, &form_state.rendered_fields),
            item_id,
            state,
        )
        .await;
    }

    /// [`Self::submitted`] for `values` already taken from the submission
    /// (an AJAX trigger that saves; see [`Self::validate_values`]).
    pub async fn submitted_values(
        &self,
        form_state: &FormState,
        values: serde_json::Map<String, Value>,
        item_id: Option<uuid::Uuid>,
        state: &RequestState,
    ) {
        let input = serde_json::json!({
            "form_id": form_state.form_id,
            "values": values,
            "item_id": item_id,
        });
        self.dispatcher
            .dispatch(
                "tap_form_submit",
                &serde_json::to_string(&input).unwrap_or_default(),
                state.clone(),
            )
            .await;
    }

    /// Dispatch `tap_form_ajax` for a trigger the kernel does not handle
    /// itself, and combine the commands the plugins return.
    ///
    /// The caller has checked the CSRF header, that the form state was built
    /// for this user and that they may still open the form; `state` carries
    /// the services, so a plugin can read its tables.
    ///
    /// Of an account form only the inputs its plugins may hear of are passed,
    /// as a post does: no password and no one time code.
    pub async fn ajax_tap(
        &self,
        trigger: &str,
        form_state: &FormState,
        values: &serde_json::Map<String, Value>,
        state: &RequestState,
    ) -> AjaxResponse {
        let kept = super::alter_guard::is_account_form(&form_state.form_id)
            .then(|| values_of_rendered(values, &form_state.rendered_fields));
        let values = kept.as_ref().unwrap_or(values);
        let input = serde_json::json!({
            "trigger": trigger,
            "form_id": form_state.form_id,
            // The item the form edits, which the kernel has checked the user may
            // edit; `null` on a form that is not an item form.
            "item_id": form_state.item_id,
            "values": values,
        });
        let mut response = AjaxResponse::new();
        for result in self
            .dispatcher
            .dispatch(
                "tap_form_ajax",
                &serde_json::to_string(&input).unwrap_or_default(),
                state.clone(),
            )
            .await
        {
            if result.output.is_empty() || result.output == "{}" {
                continue;
            }
            match serde_json::from_str::<AjaxResponse>(&result.output) {
                Ok(tap) => response.commands.extend(tap.commands),
                Err(e) => warn!(
                    plugin = %result.plugin_name,
                    error = %e,
                    "failed to parse tap_form_ajax result"
                ),
            }
        }
        response
    }

    /// Save form state for AJAX/multi-step forms.
    pub async fn save_state(&self, form_build_id: &str, state: &FormState) -> Result<()> {
        let state_json = serde_json::to_value(state)?;
        let now = chrono::Utc::now().timestamp();

        sqlx::query(
            r#"
            INSERT INTO form_state_cache (form_build_id, form_id, state, created, updated)
            VALUES ($1, $2, $3, $4, $4)
            ON CONFLICT (form_build_id) DO UPDATE
            SET state = EXCLUDED.state, updated = EXCLUDED.updated
            "#,
        )
        .bind(form_build_id)
        .bind(&state.form_id)
        .bind(&state_json)
        .bind(now)
        .execute(&self.pool)
        .await
        .context("failed to save form state")?;

        Ok(())
    }

    /// Load form state.
    pub async fn load_state(&self, form_build_id: &str) -> Result<Option<FormState>> {
        let row: Option<(Value,)> =
            sqlx::query_as("SELECT state FROM form_state_cache WHERE form_build_id = $1")
                .bind(form_build_id)
                .fetch_optional(&self.pool)
                .await
                .context("failed to load form state")?;

        let Some((state_json,)) = row else {
            return Ok(None);
        };

        let state: FormState =
            serde_json::from_value(state_json).context("failed to deserialize form state")?;

        Ok(Some(state))
    }

    /// The state saved under `form_build_id`, if it was built for `user_id`.
    ///
    /// A missing, expired or unreadable state and one built for another user
    /// are the same answer: `None`, and the caller treats the form as expired.
    pub async fn recall(&self, form_build_id: &str, user_id: uuid::Uuid) -> Option<FormState> {
        if form_build_id.is_empty() {
            return None;
        }
        match self.load_state(form_build_id).await {
            Ok(Some(state)) if state.user_id == Some(user_id) => Some(state),
            Ok(_) => None,
            Err(e) => {
                warn!(error = %e, "failed to load form state");
                None
            }
        }
    }

    /// Clean up expired form states.
    pub async fn cleanup_expired(&self) -> Result<u64> {
        let cutoff = chrono::Utc::now().timestamp() - 6 * 3600; // 6 hours

        let result = sqlx::query("DELETE FROM form_state_cache WHERE updated < $1")
            .bind(cutoff)
            .execute(&self.pool)
            .await
            .context("failed to clean up expired form states")?;

        Ok(result.rows_affected())
    }
}

impl std::fmt::Debug for FormService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FormService").finish()
    }
}

/// The [`FormState::extra`] key set on a form built for an `/admin` action.
pub const ADMIN_FORM: &str = "admin_form";

/// Form state stored for AJAX/multi-step forms.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FormState {
    /// Form ID.
    pub form_id: String,

    /// Form build ID.
    pub form_build_id: String,

    /// Current form values.
    pub values: HashMap<String, Value>,

    /// Current step (for multi-step forms).
    #[serde(default)]
    pub step: usize,

    /// Extra state data (e.g., item counts for multi-value fields).
    #[serde(default)]
    pub extra: HashMap<String, Value>,

    /// The user the form was built for. A submission or AJAX request from
    /// anyone else finds no state.
    #[serde(default)]
    pub user_id: Option<uuid::Uuid>,

    /// The item an edit form edits; `None` on an add form.
    #[serde(default)]
    pub item_id: Option<uuid::Uuid>,

    /// The content type an item form is for.
    #[serde(default)]
    pub item_type: Option<String>,

    /// The fields the built form rendered as inputs, after alteration and
    /// field access. The submission builder writes these and only these; it
    /// is kept here, server side, so a request cannot widen it.
    #[serde(default)]
    pub rendered_fields: Vec<String>,
}

impl FormState {
    /// Create a new form state.
    pub fn new(form_id: impl Into<String>, form_build_id: impl Into<String>) -> Self {
        Self {
            form_id: form_id.into(),
            form_build_id: form_build_id.into(),
            values: HashMap::new(),
            step: 0,
            extra: HashMap::new(),
            user_id: None,
            item_id: None,
            item_type: None,
            rendered_fields: Vec::new(),
        }
    }
}

/// The error a submission gets when its form state is missing, expired or
/// another user's.
pub const FORM_EXPIRED: &str = "This form has expired. Reload the page and submit again.";

/// Why [`FormService::process`] refused a submission.
#[derive(Debug)]
pub enum ProcessError {
    /// The CSRF token was missing, used or wrong: a forged or replayed
    /// request, answered 403 rather than shown on the form.
    Csrf,
    /// Errors to show on the form: an expired state, built-in validation or a
    /// `tap_form_validate` refusal.
    Invalid(Vec<ValidationError>),
}

/// Result of form processing.
#[derive(Debug)]
pub enum FormResult {
    /// Form processed successfully.
    Success,

    /// Redirect to a URL.
    Redirect(String),

    /// Re-display form with errors.
    ValidationFailed(Vec<ValidationError>),

    /// Rebuild form (e.g., after AJAX update).
    Rebuild(Box<Form>),

    /// AJAX response.
    Ajax(AjaxResponse),
}

/// Validation error.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ValidationError {
    /// Field name (None for form-level errors).
    pub field: Option<String>,

    /// Error message.
    pub message: String,
}

impl ValidationError {
    /// Create a field-level error.
    pub fn field(name: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            field: Some(name.into()),
            message: message.into(),
        }
    }

    /// Create a form-level error.
    pub fn form(message: impl Into<String>) -> Self {
        Self {
            field: None,
            message: message.into(),
        }
    }
}

/// Response from tap_form_validate.
#[derive(Debug, Deserialize)]
struct TapValidationResult {
    #[serde(default)]
    errors: Vec<TapError>,
}

/// One error from `tap_form_validate`: a message for the whole form, or
/// `{field, message}` for one field, which the form shows beside it.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum TapError {
    Form(String),
    Field { field: String, message: String },
}

impl TapError {
    fn into_error(self) -> ValidationError {
        match self {
            Self::Form(message) => ValidationError::form(message),
            Self::Field { field, message } => ValidationError::field(field, message),
        }
    }
}

/// The posted values as plugins receive them: each name once, a repeated or
/// `name[i]` name as an array in delta order.
///
/// Only the inputs the form rendered are passed (`rendered`, from
/// [`Form::rendered_inputs`]), so form machinery (`_token`, `_form_build_id`),
/// anything a client added to the body, and password inputs, which that list
/// never holds, do not reach a plugin.
pub(crate) fn posted_values(
    posted: &crate::content::submission::PostedForm,
    rendered: &[String],
) -> serde_json::Map<String, Value> {
    let mut out = serde_json::Map::new();
    for (name, _) in &posted.0 {
        let base = name.split('[').next().unwrap_or(name);
        if out.contains_key(base) || !rendered.iter().any(|r| r == base) {
            continue;
        }
        // `name[0]`, `name[1]`… in delta order, then a bare `name`, then
        // `name[]` (a multiple select, a listing's row checkboxes) as posted.
        let list = format!("{base}[]");
        let mut values = posted.values_of(base);
        values.extend(
            posted
                .0
                .iter()
                .filter(|(k, _)| *k == list)
                .map(|(_, v)| v.as_str()),
        );
        let value = if name.contains('[') || values.len() > 1 {
            Value::Array(
                values
                    .into_iter()
                    .map(|v| Value::String(v.to_string()))
                    .collect(),
            )
        } else {
            Value::String(values.first().copied().unwrap_or_default().to_string())
        };
        out.insert(base.to_string(), value);
    }
    out
}

/// The values of an AJAX request as plugins receive them: only the inputs
/// the form rendered (`rendered`), as [`posted_values`] keeps them for a post.
pub(crate) fn values_of_rendered(
    values: &serde_json::Map<String, Value>,
    rendered: &[String],
) -> serde_json::Map<String, Value> {
    values
        .iter()
        .filter(|(name, _)| rendered.iter().any(|r| r == *name))
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect()
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// Only the AI Assist button leaves a suffix; markup around it, and a
    /// button of another class, stay.
    #[test]
    fn stripping_assist_buttons_keeps_other_suffix_markup() {
        let button =
            r#"<button type="button" class="ai-assist-btn" data-field="title">AI Assist</button>"#;
        let other = r#"<button type="button" class="ai-assist-btn-help">Help</button>"#;
        assert_eq!(strip_assist_buttons(button), "");
        assert_eq!(
            strip_assist_buttons(&format!(
                r#"<span class="hint">Max 80</span>{button}{other}"#
            )),
            format!(r#"<span class="hint">Max 80</span>{other}"#)
        );
        assert_eq!(
            strip_assist_buttons(r#"<button class="small ai-assist-btn">AI</button> <em>tip</em>"#),
            " <em>tip</em>"
        );
    }

    /// A form that names the assist script loses the buttons and the script
    /// when nothing can answer them; a form that does not name it is left
    /// alone, whatever its suffixes say.
    #[tokio::test]
    async fn assist_buttons_go_only_from_a_form_that_loads_their_script() {
        let state = RequestState::without_services(crate::tap::UserContext::anonymous());
        let suffix = r#"<small>Shown on cards</small><button type="button" class="ai-assist-btn" data-field="title">AI Assist</button>"#;
        let form = || {
            Form::new("test_form").element(
                "title",
                super::super::FormElement::textfield().suffix(suffix),
            )
        };

        let mut plain = form();
        hide_assist_when_off(&mut plain, &state).await;
        assert_eq!(plain.elements["title"].suffix.as_deref(), Some(suffix));

        let mut assisted = form();
        assisted.libraries.push(ASSIST_LIBRARY.to_string());
        hide_assist_when_off(&mut assisted, &state).await;
        assert!(assisted.libraries.is_empty());
        assert_eq!(
            assisted.elements["title"].suffix.as_deref(),
            Some("<small>Shown on cards</small>")
        );
    }

    #[test]
    fn a_name_with_empty_brackets_is_a_list_of_its_values() {
        use crate::content::submission::PostedForm;
        let posted = PostedForm(vec![
            ("ids[]".into(), "a".into()),
            ("ids[]".into(), "b".into()),
            ("one[]".into(), "x".into()),
        ]);
        let values = posted_values(&posted, &["ids".to_string(), "one".to_string()]);
        assert_eq!(values["ids"], serde_json::json!(["a", "b"]));
        assert_eq!(values["one"], serde_json::json!(["x"]));
    }

    #[test]
    fn ajax_values_keep_only_the_rendered_inputs() {
        let mut values = serde_json::Map::new();
        values.insert("label".into(), Value::from("Body"));
        values.insert("smuggled".into(), Value::from("x"));
        let kept = values_of_rendered(&values, &["label".to_string()]);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept["label"], "Body");
    }

    #[test]
    fn plugins_see_only_the_rendered_inputs() {
        use crate::content::submission::PostedForm;
        use crate::form::{Form, FormElement};

        let form = Form::new("f")
            .element("name", FormElement::textfield())
            .element("current_password", FormElement::password())
            .element("note", FormElement::markup("<p>x</p>"));
        let rendered = form.rendered_inputs();
        assert_eq!(rendered, vec!["name".to_string()]);

        let posted = PostedForm(vec![
            ("_token".into(), "t".into()),
            ("name".into(), "Ada".into()),
            ("current_password".into(), "hunter2".into()),
            ("smuggled".into(), "x".into()),
        ]);
        let values = posted_values(&posted, &rendered);
        assert_eq!(values.len(), 1, "{values:?}");
        assert_eq!(values["name"], "Ada");
    }

    #[test]
    fn test_form_state_new() {
        let state = FormState::new("test_form", "build-123");
        assert_eq!(state.form_id, "test_form");
        assert_eq!(state.form_build_id, "build-123");
        assert_eq!(state.step, 0);
    }

    #[test]
    fn test_validation_error() {
        let field_error = ValidationError::field("email", "Invalid email");
        assert_eq!(field_error.field, Some("email".to_string()));

        let form_error = ValidationError::form("Form expired");
        assert!(form_error.field.is_none());
    }

    #[test]
    fn test_form_state_serialization() {
        let mut state = FormState::new("test", "build-1");
        state
            .values
            .insert("name".to_string(), Value::String("John".to_string()));
        state.step = 2;

        let json = serde_json::to_string(&state).unwrap();
        let parsed: FormState = serde_json::from_str(&json).unwrap();

        assert_eq!(parsed.form_id, "test");
        assert_eq!(parsed.step, 2);
        assert_eq!(
            parsed.values.get("name"),
            Some(&Value::String("John".to_string()))
        );
    }
}
