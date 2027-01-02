//! Admin routes for content type management.
//!
//! Every form these screens serve is built and checked by the kernel's form
//! pipeline (`super::admin_form`): the content type add and edit form, the
//! add-field form on the field list, the field edit form, the field delete
//! confirmation, and the search settings page's forms.

use super::flash;
use crate::routes::routing::{Erase as _, get, post};
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Redirect, Response};
use axum::{Form, Json, Router};
use tower_sessions::Session;
use uuid::Uuid;

use crate::content::comment_fields::COMMENT_TYPE_SETTING;
use crate::content::comment_kind::COMMENT_TYPE;
use crate::content::kind::{COMMENT_KIND, PROFILE_TYPE};
use crate::content::media::is_system_field;
use crate::content::profile_kind::Visibility;
use crate::content::submission::PostedForm;
use crate::content::translation::{self, Part};
use crate::content::unique;
use crate::content::unique_check::UniqueCheck;
use crate::content::{AddFieldError, CreateContentTypeError, media_field, profile_kind, rich_text};
use crate::form::{FormElement, ValidationError};
use crate::search::{SearchSwitches, weights};
use crate::services::image_style;
use crate::services::type_admin;
use crate::state::AppState;
use crate::tools::content_type_ops;

use super::admin_form;
use super::admin_type_rules::{Action as RulesAction, TypeRulesForm};
use super::helpers::{
    MACHINE_NAME_ERROR, html_escape, is_valid_machine_name, render_admin_template, render_error,
    render_not_found, render_server_error, require_permission,
};

/// Require the permission that administers item types here
/// ([`type_admin::permission_here`]). A type named in the path that this host
/// does not administer ([`type_admin::administered_here`]) answers as a missing
/// one. The Field access screen (`super::admin_field_access`) asks it too.
pub(super) async fn require_type_admin(
    state: &AppState,
    session: &Session,
    type_name: Option<&str>,
) -> Result<crate::models::User, axum::response::Response> {
    let user = require_permission(state, session, type_admin::permission_here()).await?;
    if let Some(name) = type_name
        && !type_admin::administered_here(state, name).await
    {
        return Err(render_not_found());
    }
    Ok(user)
}

// =============================================================================
// Form data
// =============================================================================

/// The form id of the content type add and edit form.
const CONTENT_TYPE_FORM_ID: &str = "content_type_form";

/// Posted by the add form of a comment type: the kind of the type to make.
const KIND_FIELD: &str = "kind";

/// The form id of the field edit form.
const FIELD_EDIT_FORM_ID: &str = "field_edit_form";

/// The form id of the confirmation that puts a type back as shipped.
const TYPE_RESTORE_FORM_ID: &str = "type_restore_form";

/// The form id of the field delete confirmation.
const FIELD_DELETE_FORM_ID: &str = "field_delete_form";

/// The form id of the add-field form on the field list of `type_name`.
///
/// It names the content type because the form's "Add field" button also
/// works over AJAX, and [`handle_ajax_add_field`] reads which content type
/// to add the field to from the saved form state's id, never from the
/// request.
fn field_add_form_id(type_name: &str) -> String {
    format!("manage_fields_{type_name}")
}

/// The field types the add-field form offers: value and English label,
/// translated by the select template. `File` is not among them: a new field
/// that holds pictures or documents is a `Media` field.
const FIELD_TYPE_OPTIONS: &[(&str, &str)] = &[
    ("text", "Text (plain)"),
    ("text_long", "Text (long)"),
    ("integer", "Integer"),
    ("float", "Float"),
    ("boolean", "Boolean"),
    ("date", "Date"),
    ("email", "Email"),
    ("record_reference", "Reference"),
    ("category_reference", "Category reference (tags)"),
    ("link", "Link"),
    ("list", "List (fixed choices)"),
    ("telephone", "Telephone"),
    ("datetime", "Date and time"),
    ("media", "Media"),
];

/// The preview choices of a content type: value and English label,
/// translated by the select template. Each label says what it means on its
/// own, so none needs a translation context.
const PREVIEW_OPTIONS: &[(&str, &str)] = &[
    ("disabled", "No preview"),
    ("optional", "Preview offered"),
    ("required", "Preview required before saving"),
];

/// The choices of the comment settings fieldset, value and label.
const COMMENT_MODE_OPTIONS: &[(&str, &str)] = &[
    ("open", "Open"),
    ("closed", "Closed: shown, no new comments"),
    ("hidden", "Hidden: not shown, no new comments"),
];
const COMMENT_THREADING_OPTIONS: &[(&str, &str)] = &[
    (
        "threaded",
        "Threaded: replies under the comment they answer",
    ),
    ("flat", "Flat: every comment in date order"),
];
const COMMENT_ORDER_OPTIONS: &[(&str, &str)] =
    &[("oldest", "Oldest first"), ("newest", "Newest first")];

/// A constant option list as the form's select takes it.
fn options(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter()
        .map(|(value, label)| ((*value).to_string(), (*label).to_string()))
        .collect()
}

/// The string at `key` of a form's values, or `fallback` when it is missing
/// or empty.
fn value_or(values: &serde_json::Value, key: &str, fallback: &str) -> String {
    match values.get(key).and_then(serde_json::Value::as_str) {
        Some(s) if !s.is_empty() => s.to_string(),
        _ => fallback.to_string(),
    }
}

/// The Cancel link beside a form's button, back to `href`, in the viewer's
/// admin language.
async fn cancel_link(state: &AppState, user: &crate::models::User, href: &str) -> String {
    let viewer = super::helpers::user_context_for(state, user).await;
    let text = super::admin_nav::AdminText::for_page(state, &viewer, href).await;
    format!(
        r#"<a href="{}" class="button button--secondary">{}</a>"#,
        html_escape(href),
        text.html("Cancel", &[])
    )
}

/// Content type form data, as posted.
#[derive(Debug)]
struct ContentTypeFormData {
    label: String,
    machine_name: String,
    description: Option<String>,
    title_label: Option<String>,
    published_default: Option<String>,
    revision_default: Option<String>,
    promote_default: Option<String>,
    sticky_default: Option<String>,
    moderation: Option<String>,
    moderation_workflow: Option<String>,
    sitemap: Option<String>,
    sitemap_exclude_field: Option<String>,
    preview_mode: Option<String>,
    comment_type: Option<String>,
    comment_mode: Option<String>,
    comment_threading: Option<String>,
    comment_order: Option<String>,
    comment_per_page: Option<String>,
    /// Whether items of this type answer at their own URL, are in the
    /// sitemap and in search (B306). Kept out of [`DEFAULT_SWITCHES`]: every
    /// key there defaults to off when its checkbox is unchecked, and this one
    /// defaults to on.
    has_page: Option<String>,
    allow_anonymous_release: Option<String>,
    /// The menus the item form offers, `None` when the form that was sent did
    /// not ask ([`MENUS_SHOWN`]): what is stored then stays.
    menus: Option<Vec<String>>,
}

/// Posted beside the menu checkboxes: none ticked posts nothing, so without
/// it "no menu" and "never asked" are the same request.
const MENUS_SHOWN: &str = "_menus_shown";

/// The per-type defaults the content type form edits, by settings key. Each
/// is a checkbox, stored as a boolean in the type's `settings`.
const DEFAULT_SWITCHES: &[&str] = &[
    "published_default",
    "revision_default",
    "promote_default",
    "sticky_default",
    // Content moderation (`content::moderation`): Draft, Published and
    // Archived, with a permission per transition.
    "moderation",
];

impl ContentTypeFormData {
    /// Read the posted fields.
    fn from_posted(posted: &PostedForm) -> Self {
        let get = |name: &str| posted.get(name).map(str::to_string);
        Self {
            label: get("label").unwrap_or_default(),
            machine_name: get("machine_name").unwrap_or_default(),
            description: get("description"),
            title_label: get("title_label"),
            published_default: get("published_default"),
            revision_default: get("revision_default"),
            promote_default: get("promote_default"),
            sticky_default: get("sticky_default"),
            moderation: get("moderation"),
            moderation_workflow: get("moderation_workflow"),
            sitemap: get("sitemap"),
            sitemap_exclude_field: get("sitemap_exclude_field"),
            preview_mode: get("preview_mode"),
            comment_type: get(COMMENT_TYPE_SETTING),
            comment_mode: get("comment_mode"),
            comment_threading: get("comment_threading"),
            comment_order: get("comment_order"),
            comment_per_page: get("comment_per_page"),
            has_page: get("has_page"),
            allow_anonymous_release: get("allow_anonymous_release"),
            menus: posted.contains(MENUS_SHOWN).then(|| {
                posted
                    .checkbox_values(crate::services::menu_edit::TYPE_SETTING)
                    .into_iter()
                    .map(str::to_string)
                    .collect()
            }),
        }
    }

    /// Whether the checkbox for settings key `key` was checked.
    fn switch(&self, key: &str) -> bool {
        match key {
            "published_default" => self.published_default.is_some(),
            "revision_default" => self.revision_default.is_some(),
            "promote_default" => self.promote_default.is_some(),
            "sticky_default" => self.sticky_default.is_some(),
            "moderation" => self.moderation.is_some(),
            _ => false,
        }
    }

    /// The settings this submission stores, merged into what the type holds.
    fn settings(&self) -> serde_json::Value {
        let mut settings = serde_json::Map::new();
        settings.insert(
            "title_label".to_string(),
            serde_json::Value::from(
                self.title_label
                    .clone()
                    .unwrap_or_else(|| "Title".to_string()),
            ),
        );
        for key in DEFAULT_SWITCHES {
            settings.insert(
                (*key).to_string(),
                serde_json::Value::Bool(self.switch(key)),
            );
        }
        settings.insert("sitemap".to_string(), self.sitemap.is_some().into());
        settings.insert(
            "sitemap_exclude_field".to_string(),
            self.exclude_field().into(),
        );
        settings.insert(
            crate::services::anonymous_release::SETTING.to_string(),
            serde_json::Value::Bool(self.allow_anonymous_release.is_some()),
        );
        settings.insert(
            crate::content::moderation::WORKFLOW_SETTING.to_string(),
            serde_json::Value::from(self.moderation_workflow()),
        );
        settings.insert(
            "has_page".to_string(),
            serde_json::Value::Bool(self.has_page.is_some()),
        );
        settings.insert(
            crate::content::preview::SETTING.to_string(),
            serde_json::Value::from(self.preview_mode().as_str()),
        );
        for (key, value) in self.comment_settings().to_settings() {
            settings.insert(key.to_string(), value);
        }
        // A form that did not ask leaves what is stored.
        if self.comment_type.is_some() {
            settings.insert(
                COMMENT_TYPE_SETTING.to_string(),
                serde_json::Value::from(self.comment_type()),
            );
        }
        if let Some(menus) = &self.menus {
            settings.insert(
                crate::services::menu_edit::TYPE_SETTING.to_string(),
                serde_json::json!(menus),
            );
        }
        serde_json::Value::Object(settings)
    }

    /// The comment type its items' comments are of, the kernel's own for none.
    fn comment_type(&self) -> &str {
        self.comment_type
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .unwrap_or(COMMENT_TYPE)
    }

    /// The field that leaves a page out of the sitemap, empty for none.
    fn exclude_field(&self) -> &str {
        self.sitemap_exclude_field
            .as_deref()
            .unwrap_or_default()
            .trim()
    }

    /// The preview mode this submission asks for; an unknown value is the
    /// default.
    fn preview_mode(&self) -> crate::content::preview::PreviewMode {
        crate::content::preview::PreviewMode::parse(self.preview_mode.as_deref())
    }

    /// The moderation workflow this submission asks for; an empty or absent
    /// value is [`crate::content::moderation::EDITORIAL`].
    fn moderation_workflow(&self) -> String {
        self.moderation_workflow
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| crate::content::moderation::EDITORIAL.to_string())
    }

    /// The comment settings this submission asks for; anything unrecognised
    /// is the default.
    fn comment_settings(&self) -> crate::content::comment_settings::CommentSettings {
        use crate::content::comment_settings::{CommentMode, CommentSettings};
        CommentSettings {
            mode: CommentMode::parse(self.comment_mode.as_deref()),
            threaded: self.comment_threading.as_deref() != Some("flat"),
            newest_first: self.comment_order.as_deref() == Some("newest"),
            per_page: CommentSettings::clamp_per_page(
                self.comment_per_page
                    .as_deref()
                    .and_then(|v| v.trim().parse().ok()),
            ),
        }
    }

    /// The values to show this submission again with.
    fn values(&self) -> serde_json::Value {
        let mut values = serde_json::json!({
            "label": self.label,
            "machine_name": self.machine_name,
            "description": self.description,
            "title_label": self.title_label,
        });
        for key in DEFAULT_SWITCHES {
            values[*key] = serde_json::Value::Bool(self.switch(key));
        }
        values["moderation_workflow"] = serde_json::Value::from(self.moderation_workflow());
        values["has_page"] = serde_json::Value::Bool(self.has_page.is_some());
        values[crate::services::anonymous_release::SETTING] =
            serde_json::Value::Bool(self.allow_anonymous_release.is_some());
        values["sitemap"] = self.sitemap.is_some().into();
        values["sitemap_exclude_field"] = self.exclude_field().into();
        values[crate::content::preview::SETTING] =
            serde_json::Value::from(self.preview_mode().as_str());
        for (key, value) in self.comment_settings().to_settings() {
            values[key] = value;
        }
        values[COMMENT_TYPE_SETTING] = self.comment_type().into();
        if let Some(menus) = &self.menus {
            values[crate::services::menu_edit::TYPE_SETTING] = serde_json::json!(menus);
        }
        values
    }
}

/// The checkbox fields of content type `type_name` (none on the add page), as
/// `(machine name, label)`.
fn boolean_fields_of(state: &AppState, type_name: Option<&str>) -> Vec<(String, String)> {
    type_name
        .and_then(|name| state.content_types().get(name))
        .map(|def| {
            def.fields
                .iter()
                .filter(|f| matches!(f.field_type, trovato_sdk::types::FieldType::Boolean))
                .map(|f| (f.field_name.clone(), f.label.clone()))
                .collect()
        })
        .unwrap_or_default()
}

/// The options of the sitemap exclusion select: none, then each checkbox field.
fn sitemap_field_options(boolean_fields: &[(String, String)]) -> Vec<(String, String)> {
    std::iter::once((String::new(), "None".to_string()))
        .chain(boolean_fields.iter().cloned())
        .collect()
}

/// The refusal of `field` as the sitemap's exclusion field of `type_name`
/// (none on the add page), unless it is empty or one of the type's own
/// checkbox fields.
fn sitemap_field_error(
    state: &AppState,
    type_name: Option<&str>,
    field: &str,
) -> Option<ValidationError> {
    (!field.is_empty()
        && !boolean_fields_of(state, type_name)
            .iter()
            .any(|(name, _)| name == field))
    .then(|| {
        ValidationError::field(
            "sitemap_exclude_field",
            "Choose one of this content type's checkbox fields.",
        )
    })
}

/// The refusals of the moderation workflow a submission names, one for each of
/// its problems, when the type is moderated: a workflow that is not valid, or
/// that the site does not have, moderates nothing.
async fn workflow_errors(state: &AppState, form: &ContentTypeFormData) -> Vec<ValidationError> {
    if !form.switch(crate::content::moderation::SETTING) {
        return Vec::new();
    }
    let id = form.moderation_workflow();
    let problems = match state.items().moderation_workflow_problems(&id).await {
        Ok(problems) => problems,
        Err(e) => {
            tracing::error!(error = %e, "failed to read the moderation workflows");
            vec!["The moderation workflows could not be read. Try again.".to_string()]
        }
    };
    problems
        .into_iter()
        .map(|problem| ValidationError::field("moderation_workflow", problem))
        .collect()
}

/// What a content or comment type form starts with: its name, its machine name,
/// read only when `editing`, and its description, each with its help.
fn type_identity_form(
    action: &str,
    editing: bool,
    values: &serde_json::Value,
    name_help: &str,
    description_help: &str,
) -> crate::form::Form {
    let mut machine_name = FormElement::textfield()
        .title("Machine name")
        .description(
            "A unique machine-readable name. Can only contain lowercase letters, numbers, and \
             underscores.",
        )
        .default_value(value_or(values, "machine_name", ""))
        .required()
        .attribute("pattern", "[a-z][a-z0-9_]*")
        .attribute("spellcheck", "false")
        .attribute("autocapitalize", "none")
        .weight(1);
    if editing {
        machine_name = machine_name.attribute("readonly", "readonly");
    }
    crate::form::Form::new(CONTENT_TYPE_FORM_ID)
        .action(action)
        .element(
            "label",
            FormElement::textfield()
                .title("Name")
                .description(name_help)
                .default_value(value_or(values, "label", ""))
                .required()
                .attribute("data-machine-name-source", "machine_name")
                .weight(0),
        )
        .element("machine_name", machine_name)
        .element(
            "description",
            FormElement::textarea(3)
                .title("Description")
                .description(description_help)
                .default_value(value_or(values, "description", ""))
                .weight(2),
        )
}

/// The add and edit form of a comment type, showing `values`: nothing that is
/// about an item's page, its publishing or its own comments.
fn comment_type_form(
    action: &str,
    editing: bool,
    values: &serde_json::Value,
    cancel: String,
) -> crate::form::Form {
    type_identity_form(
        action,
        editing,
        values,
        "The human-readable name of this comment type.",
        "Describe this comment type. The text will be displayed on the content type \
         administration page.",
    )
    .element(
        KIND_FIELD,
        FormElement::hidden().default_value(COMMENT_KIND).weight(3),
    )
    .element(
        "op",
        FormElement::submit("Save comment type")
            .suffix(cancel)
            .weight(12),
    )
}

/// The content type add and edit form, showing `values`. On the edit form
/// the machine name is read only. `cancel` is the Cancel link beside the
/// button. `comment_types` are those its items' comments can be of.
#[allow(clippy::too_many_arguments)] // each is one choice list the form shows
fn content_type_form(
    action: &str,
    editing: bool,
    values: &serde_json::Value,
    boolean_fields: &[(String, String)],
    cancel: String,
    workflows: &[crate::content::moderation::ModerationWorkflow],
    menus: Vec<(String, String)>,
    comment_types: Vec<(String, String)>,
) -> crate::form::Form {
    let switch = |key: &str| {
        values
            .get(key)
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
    };
    // Unlike the switches above, this one is on when nothing is stored.
    let allow_release = values
        .get(crate::services::anonymous_release::SETTING)
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(true);
    let per_page = values
        .get(crate::content::comment_settings::PER_PAGE)
        .cloned()
        .unwrap_or_else(|| serde_json::Value::from(50));
    let has_page = values
        .get("has_page")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(true);
    type_identity_form(
        action,
        editing,
        values,
        "The human-readable name of this content type.",
        "Describe this content type. The text will be displayed on the content \
         type administration page.",
    )
    .element(
        "submission_settings",
        FormElement::fieldset()
            .title("Submission form settings")
            .weight(3)
            .child(
                "title_label",
                FormElement::textfield()
                    .title("Title field label")
                    .default_value(value_or(values, "title_label", "Title")),
            ),
    )
    .element(
        "preview_settings",
        FormElement::fieldset()
            .title("Preview before submitting")
            .weight(4)
            .child(
                "preview_mode",
                FormElement::select(options(PREVIEW_OPTIONS))
                    .title("Preview")
                    .description(
                        "Whether the item form offers a Preview button, and whether an \
                             item must be previewed before it can be saved.",
                    )
                    .default_value(value_or(
                        values,
                        crate::content::preview::SETTING,
                        "optional",
                    )),
            ),
    )
    .element(
        "comment_settings",
        FormElement::fieldset()
            .title("Comment settings")
            .weight(5)
            .child(
                "comment_mode",
                FormElement::select(options(COMMENT_MODE_OPTIONS))
                    .title("Comments")
                    .description(
                        "Open: readers with permission may comment. Closed: existing \
                             comments are shown and no new ones are taken. Hidden: no comments \
                             are shown and none are taken.",
                    )
                    .default_value(value_or(values, "comment_mode", "open"))
                    .weight(0),
            )
            .child(
                "comment_threading",
                FormElement::select(options(COMMENT_THREADING_OPTIONS))
                    .title("Display mode")
                    .default_value(value_or(values, "comment_threading", "threaded"))
                    .weight(1),
            )
            .child(
                "comment_order",
                FormElement::select(options(COMMENT_ORDER_OPTIONS))
                    .title("Display order")
                    .description(
                        "In threaded mode this orders the threads; replies stay under the \
                             comment they answer, in the order they were written.",
                    )
                    .default_value(value_or(values, "comment_order", "oldest"))
                    .weight(2),
            )
            .child(
                "comment_per_page",
                FormElement::input("number")
                    .title("Comments per page")
                    .default_value(per_page)
                    .attribute("min", "1")
                    .attribute("max", "300")
                    .weight(3),
            )
            .child(
                COMMENT_TYPE_SETTING,
                FormElement::select(comment_types)
                    .data_options()
                    .title("Comment type")
                    .description(
                        "The fields a comment on these items has. Comments already \
                             posted keep their own type and fields.",
                    )
                    .default_value(value_or(values, COMMENT_TYPE_SETTING, COMMENT_TYPE))
                    .required()
                    .weight(4),
            ),
    )
    .element(
        "visibility",
        FormElement::fieldset().title("Visibility").weight(6).child(
            "has_page",
            FormElement::checkbox()
                .title("Items of this type have their own page")
                .description(
                    "Unchecked, an item of this type answers 404 at its own address \
                             (to an administrator, its page with a warning), is left out of \
                             the sitemap, and is left out of search. It still appears where it \
                             is embedded, referenced or listed.",
                )
                .default_value(has_page)
                .weight(0),
        ),
    )
    .element(
        "publishing_options",
        FormElement::fieldset()
            .title("Publishing options")
            .weight(7)
            .child(
                "published_default",
                FormElement::checkbox()
                    .title("Published by default")
                    .default_value(switch("published_default"))
                    .weight(0),
            )
            .child(
                "revision_default",
                FormElement::checkbox()
                    .title("Create new revision by default")
                    .default_value(switch("revision_default"))
                    .weight(1),
            )
            .child(
                "promote_default",
                FormElement::checkbox()
                    .title("Promoted to front page by default")
                    .default_value(switch("promote_default"))
                    .weight(2),
            )
            .child(
                "sticky_default",
                FormElement::checkbox()
                    .title("Sticky at top of lists by default")
                    .default_value(switch("sticky_default"))
                    .weight(3),
            )
            .child(
                "moderation",
                FormElement::checkbox()
                    .title("Moderate content of this type")
                    .description(
                        "Items move between the chosen workflow's states by transitions \
                             each role is granted (use <workflow> transition …). A save into a \
                             state that is not the default revision, over a published item, \
                             waits beside it: visitors keep seeing the published version until \
                             a later transition publishes it.",
                    )
                    .default_value(switch("moderation"))
                    .weight(4),
            )
            .child(
                "moderation_workflow",
                FormElement::select(
                    workflows
                        .iter()
                        .map(|w| (w.id.clone(), w.label.clone()))
                        .collect(),
                )
                .title("Moderation workflow")
                .description(
                    "Which workflow's states and transitions this type's items move \
                         through. Workflows are defined through config import.",
                )
                .default_value(value_or(
                    values,
                    crate::content::moderation::WORKFLOW_SETTING,
                    crate::content::moderation::EDITORIAL,
                ))
                .weight(5),
            )
            .child(
                "allow_anonymous_release",
                FormElement::checkbox()
                    .title("Allow release as anonymous")
                    .description(
                        "When a person deletes their account they may choose to keep their \
                             posts and comments without their name. Untick this to delete \
                             items of this type (and comments on them) with the account \
                             regardless of that choice.",
                    )
                    .default_value(allow_release)
                    .weight(5),
            ),
    )
    .element(
        "sitemap_settings",
        FormElement::fieldset()
            .title("Sitemap")
            .weight(7)
            .child(
                "sitemap",
                FormElement::checkbox()
                    .title("List this type's pages in the sitemap")
                    .default_value(
                        values
                            .get("sitemap")
                            .and_then(serde_json::Value::as_bool)
                            .unwrap_or(true),
                    )
                    .weight(0),
            )
            .child(
                "sitemap_exclude_field",
                FormElement::select(sitemap_field_options(boolean_fields))
                    .title("Leave a page out of the sitemap when this field is checked")
                    .description(
                        "One of this type's checkbox fields. Empty lists every page of the \
                             type.",
                    )
                    .default_value(value_or(values, "sitemap_exclude_field", ""))
                    .weight(1),
            ),
    )
    .element(
        "menu_settings",
        FormElement::fieldset()
            .title("Menus")
            .weight(8)
            .child(
                crate::services::menu_edit::TYPE_SETTING,
                FormElement::checkboxes(menus)
                    .title("Menus an item can be added to")
                    .description(
                        "The menus the item form offers under Menu settings. None ticked \
                             leaves the menu settings out of the form. A menu that already has \
                             a link to an item is always offered for that item.",
                    )
                    .default_value(serde_json::json!(
                        crate::services::menu_edit::menus_of_type(Some(values))
                    ))
                    .data_options()
                    .weight(0),
            )
            .child(
                MENUS_SHOWN,
                FormElement::hidden().default_value("1").weight(1),
            ),
    )
    .element(
        "op",
        FormElement::submit("Save content type")
            .suffix(cancel)
            .weight(12),
    )
}

// =============================================================================
// Content Type Management
// =============================================================================

/// List all content types.
///
/// GET /admin/structure/types
async fn list_content_types(State(state): State<AppState>, session: Session) -> Response {
    if let Err(redirect) = require_type_admin(&state, &session, None).await {
        return redirect;
    }

    let content_types = state.content_types().list_all().await;
    let comment_types = match state.content_types().comment_types().await {
        Ok(types) => types,
        Err(e) => {
            tracing::error!(error = %e, "failed to read the comment types");
            return render_server_error("Failed to load the comment types.");
        }
    };
    let changed: Vec<&str> = content_types
        .iter()
        .chain(&comment_types)
        .map(|t| t.machine_name.as_str())
        .filter(|name| state.content_types().is_changed(name))
        .collect();

    let mut context = tera::Context::new();
    context.insert("content_types", &content_types);
    context.insert("comment_types", &comment_types);
    context.insert("may_add_comment_type", &may_add_comment_type());
    context.insert("changed", &changed);
    context.insert("path", "/admin/structure/types");

    render_admin_template(
        &state,
        &crate::routes::helpers::get_user_context(&session, &state).await,
        "admin/content-types.html",
        context,
    )
    .await
}

/// The content type add or edit page: the form at `action` showing `values`
/// and `errors`. `editing` is the machine name of the type being edited,
/// `None` on the add page, where `values` says when it is a comment type.
async fn render_content_type_form(
    state: &AppState,
    session: &Session,
    user: &crate::models::User,
    editing: Option<&str>,
    values: &serde_json::Value,
    rules: Option<&TypeRulesForm>,
    errors: &[ValidationError],
) -> Response {
    let action = match editing {
        Some(type_name) => format!("/admin/structure/types/{type_name}/edit"),
        None => "/admin/structure/types/add".to_string(),
    };
    let of_comments = match editing {
        Some(type_name) => is_comment_type(state, type_name),
        None => values.get(KIND_FIELD).and_then(serde_json::Value::as_str) == Some(COMMENT_KIND),
    };
    let boolean_fields = boolean_fields_of(state, editing);
    let cancel = cancel_link(state, user, "/admin/structure/types").await;
    let workflows = state
        .items()
        .list_moderation_workflows()
        .await
        .unwrap_or_else(|_| vec![crate::content::moderation::builtin_editorial()]);
    let mut menus: Vec<(String, String)> = match crate::models::Menu::list(state.db()).await {
        Ok(menus) => menus
            .into_iter()
            .map(|menu| (menu.name, menu.label))
            .collect(),
        Err(e) => {
            tracing::error!(error = %e, "failed to list the menus");
            return render_server_error("Failed to load menus.");
        }
    };
    // A menu the type names that is not here keeps its place, marked, so
    // saving the type does not drop it.
    for name in crate::services::menu_edit::menus_of_type(Some(values)) {
        if !menus.iter().any(|(menu, _)| *menu == name) {
            menus.push((name.clone(), format!("{name} (no such menu here)")));
        }
    }
    let mut form = if of_comments {
        comment_type_form(&action, editing.is_some(), values, cancel)
    } else {
        content_type_form(
            &action,
            editing.is_some(),
            values,
            &boolean_fields,
            cancel,
            &workflows,
            menus,
            match comment_type_options(state, values).await {
                Ok(options) => options,
                Err(e) => {
                    tracing::error!(error = %e, "failed to read the comment types");
                    return render_server_error("Failed to load the comment types.");
                }
            },
        )
    };
    if editing == Some(PROFILE_TYPE) {
        for fieldset in form.elements.values_mut() {
            for name in [
                crate::content::moderation::SETTING,
                crate::content::moderation::WORKFLOW_SETTING,
            ] {
                fieldset.children.remove(name);
            }
        }
    }
    if let (Some(rules), Some(mut def)) =
        (rules, editing.and_then(|t| state.content_types().get(t)))
    {
        if of_comments {
            def.fields.retain(|f| !is_system_field(f));
        }
        let viewer = super::helpers::user_context_for(state, user).await;
        let text = super::admin_nav::AdminText::for_page(state, &viewer, &action).await;
        let title_label = value_or(values, "title_label", "Title");
        let anchored = def
            .fields
            .iter()
            .any(|f| f.settings.get("rules").is_some_and(|r| !r.is_null()));
        for (weight, (name, element)) in
            (10..).zip(rules.elements(&def.fields, &title_label, anchored, &text))
        {
            form = form.element(name, element.weight(weight));
        }
        // The form's first button, which Enter in a text box presses: Save,
        // not the first rule's Remove button. Hidden from sight and from
        // the keyboard's Tab order; the visible Save at the end is the same.
        form = form.element(
            "default_save",
            FormElement::submit(if of_comments {
                "Save comment type"
            } else {
                "Save content type"
            })
            .attribute("class", "visually-hidden")
            .attribute("tabindex", "-1")
            .attribute("aria-hidden", "true")
            .weight(-100),
        );
    }
    let form_html = match admin_form::render(state, session, user, form, errors).await {
        Ok(html) => html,
        Err(response) => return response,
    };
    let restore = editing.filter(|name| state.content_types().is_changed(name));
    let viewer = super::helpers::user_context_for(state, user).await;
    let mut context = tera::Context::new();
    context.insert("editing", &editing.is_some());
    context.insert("of_comments", &of_comments);
    context.insert("restore", &restore);
    context.insert("values", values);
    context.insert("form", &form_html);
    context.insert("path", &action);
    render_admin_template(state, &viewer, "admin/content-type-form.html", context).await
}

/// The choices of the comment type select: every comment type, and the one
/// `values` names when it is not there, marked, so the form shows what is
/// stored.
async fn comment_type_options(
    state: &AppState,
    values: &serde_json::Value,
) -> anyhow::Result<Vec<(String, String)>> {
    let mut options: Vec<(String, String)> = state
        .content_types()
        .comment_types()
        .await?
        .into_iter()
        .map(|t| (t.machine_name, t.label))
        .collect();
    let named = value_or(values, COMMENT_TYPE_SETTING, COMMENT_TYPE);
    if !options.iter().any(|(name, _)| *name == named) {
        options.push((
            named.clone(),
            format!("{named} (no such comment type here)"),
        ));
    }
    Ok(options)
}

/// Whether this host makes comment types: the main site or a single site. A
/// site writes content types itself, and changes the comment types it was given.
fn may_add_comment_type() -> bool {
    crate::tenant_scope::site_host_tenant().is_none()
}

/// The refusal of a comment type a submission names that is none of this site.
fn comment_type_error(state: &AppState, form: &ContentTypeFormData) -> Option<ValidationError> {
    let named = form.comment_type();
    let known = named == COMMENT_TYPE || is_comment_type(state, named);
    (!known).then(|| {
        let refused = CreateContentTypeError::UnknownCommentType {
            name: named.to_string(),
        };
        ValidationError::field(COMMENT_TYPE_SETTING, refused.to_string())
    })
}

/// Whether `type_name` is a comment type.
fn is_comment_type(state: &AppState, type_name: &str) -> bool {
    state.content_types().kind_of(type_name) == COMMENT_KIND
}

/// Whether `field_name` is one every comment has, on a comment type: the kernel's
/// to define, so no screen edits or removes it.
fn is_comments_own(state: &AppState, type_name: &str, field_name: &str) -> bool {
    crate::content::comment_fields::OWN.contains(&field_name) && is_comment_type(state, type_name)
}

/// Whether the type does not let the field go: one the kernel keeps on every comment, or
/// in every profile (`profile_kind::refuse_changing_own_fields`).
fn is_kept(state: &AppState, type_name: &str, field_name: &str) -> bool {
    is_comments_own(state, type_name, field_name)
        || (type_name == PROFILE_TYPE && profile_kind::is_the_kernels(field_name))
}

/// What the add page is asked for.
#[derive(Debug, serde::Deserialize)]
struct AddTypeQuery {
    /// `comment` for a comment type; anything else is a content type.
    kind: Option<String>,
}

/// Show add content type form, or with `?kind=comment` the comment type's.
///
/// GET /admin/structure/types/add
async fn add_content_type_form(
    State(state): State<AppState>,
    session: Session,
    axum::extract::Query(query): axum::extract::Query<AddTypeQuery>,
) -> Response {
    let user = match require_type_admin(&state, &session, None).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    if query.kind.as_deref() == Some(COMMENT_KIND) && !may_add_comment_type() {
        return render_not_found();
    }
    render_content_type_form(
        &state,
        &session,
        &user,
        None,
        &serde_json::json!({ KIND_FIELD: query.kind }),
        None,
        &[],
    )
    .await
}

/// Handle add content type form submission.
///
/// POST /admin/structure/types/add
async fn add_content_type_submit(
    State(state): State<AppState>,
    session: Session,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_type_admin(&state, &session, None).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let form = ContentTypeFormData::from_posted(&posted);

    // Validate
    let mut errors = Vec::new();

    if form.label.trim().is_empty() {
        errors.push(ValidationError::field("label", "Name is required."));
    }
    let of_comments = posted.get(KIND_FIELD) == Some(COMMENT_KIND);
    if of_comments && !may_add_comment_type() {
        return render_not_found();
    }
    let shown_again = || {
        let mut values = form.values();
        if of_comments {
            values[KIND_FIELD] = COMMENT_KIND.into();
        }
        values
    };
    if !of_comments {
        errors.extend(sitemap_field_error(&state, None, form.exclude_field()));
        errors.extend(comment_type_error(&state, &form));
        errors.extend(workflow_errors(&state, &form).await);
    }

    if form.machine_name.trim().is_empty() {
        errors.push(ValidationError::field(
            "machine_name",
            "Machine name is required.",
        ));
    } else if !is_valid_machine_name(&form.machine_name) {
        errors.push(ValidationError::field("machine_name", MACHINE_NAME_ERROR));
    }

    // Check if machine name already exists. The cache answers the common
    // case; `create` refuses a name only the database knows.
    if state.content_types().get(&form.machine_name).is_some() {
        errors.push(ValidationError::field(
            "machine_name",
            CreateContentTypeError::AlreadyExists {
                machine_name: form.machine_name.clone(),
            }
            .to_string(),
        ));
    }

    let form_state = match admin_form::check(
        &state,
        &session,
        &user,
        &posted,
        CONTENT_TYPE_FORM_ID,
        errors,
    )
    .await
    {
        Ok(form_state) => form_state,
        Err(Ok(errors)) => {
            return render_content_type_form(
                &state,
                &session,
                &user,
                None,
                &shown_again(),
                None,
                &errors,
            )
            .await;
        }
        Err(Err(response)) => return response,
    };

    // Create the type
    let types = state.content_types();
    let created = if of_comments {
        types
            .create_comment_type(&form.machine_name, &form.label, form.description.as_deref())
            .await
    } else {
        types
            .create(
                &form.machine_name,
                &form.label,
                form.description.as_deref(),
                form.settings(),
            )
            .await
    };
    match created {
        Ok(()) => {
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            tracing::info!(machine_name = %form.machine_name, "content type created");
            Redirect::to("/admin/structure/types").into_response()
        }
        Err(e @ CreateContentTypeError::AlreadyExists { .. }) => {
            render_content_type_form(
                &state,
                &session,
                &user,
                None,
                &shown_again(),
                None,
                &[ValidationError::field("machine_name", e.to_string())],
            )
            .await
        }
        Err(
            e @ (CreateContentTypeError::InvalidRules { .. }
            | CreateContentTypeError::UnknownCommentType { .. }),
        ) => {
            render_content_type_form(
                &state,
                &session,
                &user,
                None,
                &shown_again(),
                None,
                &[ValidationError::form(e.to_string())],
            )
            .await
        }
        Err(CreateContentTypeError::Other(e)) => {
            tracing::error!(error = %e, "failed to create content type");
            render_server_error("Failed to create content type.")
        }
    }
}

/// Show edit content type form.
///
/// GET /admin/structure/types/{type}/edit
async fn edit_content_type_form(
    State(state): State<AppState>,
    session: Session,
    Path(type_name): Path<String>,
) -> Response {
    let user = match require_type_admin(&state, &session, Some(&type_name)).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };

    let Some(content_type) = state.content_types().get(&type_name) else {
        return render_not_found();
    };

    // Load the database model to access settings (not available on ContentTypeDefinition)
    let Some(db_type) =
        stored_for_form(crate::models::ItemType::find_by_type(state.db(), &type_name).await)
    else {
        return render_server_error("Failed to load the content type.");
    };
    let title_label = db_type
        .as_ref()
        .and_then(|it| it.title_label.as_deref())
        .unwrap_or("Title");
    let mut values = serde_json::json!({
        "label": content_type.label,
        "machine_name": content_type.machine_name,
        "description": content_type.description,
        "title_label": title_label,
    });
    for key in DEFAULT_SWITCHES {
        values[*key] = serde_json::Value::Bool(
            db_type
                .as_ref()
                .and_then(|it| it.settings.get(*key))
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false),
        );
    }
    // Defaults to on, unlike every key above: a missing key (a type never
    // saved through this form) reads as having its own page.
    values["has_page"] = serde_json::Value::Bool(
        db_type
            .as_ref()
            .and_then(|it| it.settings.get("has_page"))
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(true),
    );
    values[crate::services::anonymous_release::SETTING] = serde_json::Value::Bool(
        db_type
            .as_ref()
            .is_none_or(|it| crate::services::anonymous_release::type_allows(&it.settings)),
    );
    let setting = |key: &str| db_type.as_ref().and_then(|it| it.settings.get(key));
    values["sitemap"] = setting("sitemap")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(true)
        .into();
    values["sitemap_exclude_field"] = setting("sitemap_exclude_field")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .into();
    values[crate::content::preview::SETTING] = serde_json::Value::from(
        crate::content::preview::PreviewMode::of(db_type.as_ref().map(|it| &it.settings)).as_str(),
    );
    for (key, value) in crate::content::comment_settings::CommentSettings::of(
        db_type.as_ref().map(|it| &it.settings),
    )
    .to_settings()
    {
        values[key] = value;
    }
    values[COMMENT_TYPE_SETTING] =
        crate::content::comment_fields::type_of(db_type.as_ref().map(|it| &it.settings)).into();
    values[crate::content::moderation::WORKFLOW_SETTING] = serde_json::Value::from(
        db_type
            .as_ref()
            .map(|it| crate::content::moderation::workflow_of(&it.settings))
            .unwrap_or_else(|| crate::content::moderation::EDITORIAL.to_string()),
    );
    values[crate::services::menu_edit::TYPE_SETTING] = serde_json::json!(
        crate::services::menu_edit::menus_of_type(db_type.as_ref().map(|it| &it.settings))
    );

    let rules = TypeRulesForm::from_settings(
        db_type
            .as_ref()
            .map_or(&serde_json::Value::Null, |it| &it.settings),
    );
    render_content_type_form(
        &state,
        &session,
        &user,
        Some(&type_name),
        &values,
        Some(&rules),
        &[],
    )
    .await
}

/// The stored type the edit form is built from, `None` (logged) when the
/// read failed: the form is then not shown, since one built from no settings
/// would show every rule and switch empty, and its save would store them so.
fn stored_for_form(
    read: anyhow::Result<Option<crate::models::ItemType>>,
) -> Option<Option<crate::models::ItemType>> {
    read.inspect_err(|e| tracing::error!(error = %e, "failed to load the content type to edit"))
        .ok()
}

/// Handle edit content type form submission.
///
/// POST /admin/structure/types/{type}/edit
async fn edit_content_type_submit(
    State(state): State<AppState>,
    session: Session,
    Path(type_name): Path<String>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_type_admin(&state, &session, Some(&type_name)).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };

    let Some(mut content_type) = state.content_types().get(&type_name) else {
        return render_not_found();
    };
    let of_comments = is_comment_type(&state, &type_name);
    if of_comments {
        content_type.fields.retain(|f| !is_system_field(f));
    }
    let mut form = ContentTypeFormData::from_posted(&posted);
    if of_comments {
        // Its form does not ask what the subject is called.
        form.title_label = content_type.title_label.clone();
    }
    let (mut rules, action) = TypeRulesForm::from_posted(&posted);
    // The machine name cannot change: a form shown again shows the type's own.
    let shown_again = || {
        let mut values = form.values();
        values["machine_name"] = serde_json::Value::from(type_name.as_str());
        values
    };

    // "Add rule" and "Remove this rule" show the form again with the row
    // added or gone, and save nothing.
    if action != RulesAction::Save {
        let errors = match admin_form::check(
            &state,
            &session,
            &user,
            &posted,
            CONTENT_TYPE_FORM_ID,
            Vec::new(),
        )
        .await
        {
            Ok(_) => Vec::new(),
            Err(Ok(errors)) => errors,
            Err(Err(response)) => return response,
        };
        rules.apply(&action);
        return render_content_type_form(
            &state,
            &session,
            &user,
            Some(&type_name),
            &shown_again(),
            Some(&rules),
            &errors,
        )
        .await;
    }

    // Validate
    let mut errors = Vec::new();
    let rule_settings = match rules.settings(&content_type.fields) {
        Ok(settings) => Some(settings),
        Err(refused) => {
            errors.extend(refused);
            None
        }
    };

    if form.label.trim().is_empty() {
        errors.push(ValidationError::field("label", "Name is required."));
    }
    errors.extend(sitemap_field_error(
        &state,
        Some(&type_name),
        form.exclude_field(),
    ));
    if !of_comments {
        errors.extend(comment_type_error(&state, &form));
        if type_name != PROFILE_TYPE {
            errors.extend(workflow_errors(&state, &form).await);
        } else if form.switch(crate::content::moderation::SETTING) {
            // The form has no such box, so there is no element to say it beside.
            errors.push(ValidationError::form(
                crate::content::profile_kind::NOT_MODERATED,
            ));
        }
    }

    let form_state = match admin_form::check(
        &state,
        &session,
        &user,
        &posted,
        CONTENT_TYPE_FORM_ID,
        errors,
    )
    .await
    {
        Ok(form_state) => form_state,
        Err(Ok(errors)) => {
            return render_content_type_form(
                &state,
                &session,
                &user,
                Some(&type_name),
                &shown_again(),
                Some(&rules),
                &errors,
            )
            .await;
        }
        Err(Err(response)) => return response,
    };

    // Update the content type
    // A comment type has none of the settings an item's page or its own comments
    // have, and its form asks for none.
    let mut settings = if of_comments {
        serde_json::json!({})
    } else {
        form.settings()
    };
    if let (Some((rule_list, title_constraints)), Some(patch)) =
        (rule_settings, settings.as_object_mut())
    {
        patch.insert("rules".to_string(), rule_list);
        patch.insert("title_constraints".to_string(), title_constraints);
    }
    let had_page = state.content_types().has_page(&type_name);
    // The title's constraints as they stand and as this save sets them: a
    // tighter one is set all the same, with a count of the titles it refuses.
    let titles_before = state.content_types().cached_rules(&type_name).title.clone();
    let titles_after = settings.get("title_constraints").map(|tc| {
        crate::content::rules::TypeRules::from_settings(
            &type_name,
            &serde_json::json!({ "title_constraints": tc }),
            &[],
            form.title_label.as_deref(),
        )
    });

    match state
        .content_types()
        .update(
            &type_name,
            &form.label,
            form.description.as_deref(),
            settings,
        )
        .await
    {
        Ok(_) => {
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            tracing::info!(machine_name = %type_name, "content type updated");
            // `has_page` takes a type's items out of search and the sitemap
            // (or back in): only when it changed, recompute the type's vectors
            // and queue it for the Pagefind index (`reindex_own_type` does both),
            // as a search switches save does. Any other edit leaves the index
            // alone.
            if !of_comments
                && had_page != form.has_page.is_some()
                && let Err(e) = state.search().reindex_own_type(&type_name).await
            {
                tracing::error!(error = %e, content_type = %type_name, "failed to reindex after content type save");
            }
            if let Some(after) = titles_after.filter(|a| title_tightened(&titles_before, &a.title))
            {
                match count_breaking_titles(&state, &type_name, &after).await {
                    Ok(0) => {}
                    Ok(count) => {
                        flash::set(
                            &session,
                            flash::Level::Warning,
                            crate::i18n::UiMessage::new(
                                "{count} item already has a title these title rules refuse. It keeps its title, and still saves while the title is left as it is.",
                            )
                            .plural(
                                "{count} items already have a title these title rules refuse. They keep their titles, and still save while the title is left as it is.",
                                count,
                            ),
                        )
                        .await;
                        return Redirect::to(&format!("/admin/structure/types/{type_name}/edit"))
                            .into_response();
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "failed to count the titles a new title rule refuses");
                    }
                }
            }
            Redirect::to("/admin/structure/types").into_response()
        }
        Err(e) => {
            if let Some(
                refused @ (CreateContentTypeError::InvalidRules { .. }
                | CreateContentTypeError::UnknownCommentType { .. }),
            ) = e.downcast_ref::<CreateContentTypeError>()
            {
                return render_content_type_form(
                    &state,
                    &session,
                    &user,
                    Some(&type_name),
                    &shown_again(),
                    Some(&rules),
                    &[ValidationError::form(refused.to_string())],
                )
                .await;
            }
            tracing::error!(error = %e, "failed to update content type");
            render_server_error("Failed to update content type.")
        }
    }
}

// =============================================================================
// Put a type back as shipped
// =============================================================================

/// The address of the page that puts `type_name` back.
fn restore_path(type_name: &str) -> String {
    format!("/admin/structure/types/{type_name}/restore")
}

/// Ask before putting a changed type back as shipped.
///
/// GET /admin/structure/types/{type}/restore
async fn restore_type_form(
    State(state): State<AppState>,
    session: Session,
    Path(type_name): Path<String>,
) -> Response {
    let user = match require_type_admin(&state, &session, Some(&type_name)).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let going = match content_type_ops::restore_changes(&state, &type_name).await {
        Ok(Some(going)) => going,
        Ok(None) => return render_not_found(),
        Err(e) => {
            tracing::error!(error = %e, "failed to compare the type with what is shipped");
            return render_server_error("Failed to load the content type.");
        }
    };
    let path = restore_path(&type_name);
    let form = crate::form::Form::new(TYPE_RESTORE_FORM_ID)
        .action(path.clone())
        .element(
            "op",
            FormElement::submit("Put back as shipped")
                .attribute("class", "button--danger")
                .weight(10),
        );
    let form_html = match admin_form::render(&state, &session, &user, form, &[]).await {
        Ok(html) => html,
        Err(response) => return response,
    };
    let viewer = super::helpers::user_context_for(&state, &user).await;
    let mut context = tera::Context::new();
    context.insert("type_name", &type_name);
    context.insert("of_comments", &is_comment_type(&state, &type_name));
    context.insert("going", &going);
    context.insert("form", &form_html);
    context.insert("path", &path);
    render_admin_template(&state, &viewer, "admin/content-type-restore.html", context).await
}

/// Put a changed type back as shipped, through the tool
/// [`CONTENT_TYPE_RESTORE`](content_type_ops::CONTENT_TYPE_RESTORE).
///
/// POST /admin/structure/types/{type}/restore
async fn restore_type_submit(
    State(state): State<AppState>,
    session: Session,
    Path(type_name): Path<String>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_type_admin(&state, &session, Some(&type_name)).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let form_state = match admin_form::check(
        &state,
        &session,
        &user,
        &posted,
        TYPE_RESTORE_FORM_ID,
        Vec::new(),
    )
    .await
    {
        Ok(form_state) => form_state,
        Err(Ok(errors)) => return super::admin_form::refused(&errors),
        Err(Err(response)) => return response,
    };
    match super::web_tool::run(
        &state,
        user.id,
        content_type_ops::CONTENT_TYPE_RESTORE,
        serde_json::json!({ "content_type": type_name }),
    )
    .await
    {
        Ok(_) => {}
        Err(error @ crate::tools::ToolError::Internal) => {
            return super::web_tool::failure(&error, "The content type could not be put back.");
        }
        Err(error) => {
            return super::web_tool::refusal(&error, "You cannot put this content type back.");
        }
    }
    admin_form::submitted(&state, &user, &form_state, &posted).await;
    super::flash::set(
        &session,
        super::flash::Level::Status,
        if is_comment_type(&state, &type_name) {
            "The comment type is as shipped again."
        } else {
            "The content type is as shipped again."
        },
    )
    .await;
    Redirect::to(&format!("/admin/structure/types/{type_name}/edit")).into_response()
}

// =============================================================================
// Field list and add field
// =============================================================================

/// The add-field form's posted values, kept to show a refused add again.
#[derive(Debug, Default)]
struct FieldFormData {
    label: String,
    name: String,
    field_type: String,
    /// The category a `category_reference` field holds tags of.
    category: Option<String>,
}

impl FieldFormData {
    /// Read the posted fields.
    fn from_posted(posted: &PostedForm) -> Self {
        Self {
            label: posted.get("label").unwrap_or_default().to_string(),
            name: posted.get("name").unwrap_or_default().to_string(),
            field_type: posted.get("field_type").unwrap_or_default().to_string(),
            category: posted
                .get("category")
                .filter(|c| !c.is_empty())
                .map(str::to_string),
        }
    }
}

/// The add-field form of `type_name`'s field list, showing `values`.
///
/// Its button adds the field over AJAX when scripts run
/// ([`handle_ajax_add_field`]) and posts the form when they do not.
fn field_add_form(
    type_name: &str,
    values: &FieldFormData,
    category_options: Vec<(String, String)>,
    plugin_kinds: &crate::content::field_kinds::FieldKinds,
    page_builder_enabled: bool,
    of_comments: bool,
) -> crate::form::Form {
    // The built in kinds, then each kind an enabled plugin declares, as
    // `plugin:<kind>`, labelled with the kind's label and its plugin.
    let mut type_options = options(FIELD_TYPE_OPTIONS);
    // Comments hold no files and no page layouts, and a profile no media
    // (`profile_kind::refuse_changing_own_fields`).
    if of_comments || type_name == PROFILE_TYPE {
        type_options.retain(|(kind, _)| kind != "media");
    }
    if page_builder_enabled && !of_comments {
        type_options.push(("page_builder".into(), "Page layout (page builder)".into()));
    }
    type_options.extend(plugin_kinds.iter().map(|k| {
        (
            format!("plugin:{}", k.kind.name),
            format!("{} ({})", k.kind.label, k.plugin),
        )
    }));
    let mut machine_name = FormElement::textfield()
        .title("Machine name")
        .default_value(values.name.clone())
        .required()
        .attribute("pattern", "[a-z][a-z0-9_]*")
        .attribute("spellcheck", "false")
        .attribute("autocapitalize", "none")
        .weight(1);
    if type_name == PROFILE_TYPE {
        machine_name = machine_name.description(
            "If a deleted field had this name, what people entered there comes back with it, \
             and becomes visible to everybody you show the field to.",
        );
    }
    crate::form::Form::new(field_add_form_id(type_name))
        .action(format!("/admin/structure/types/{type_name}/fields/add"))
        .element(
            "label",
            FormElement::textfield()
                .title("Label")
                .default_value(values.label.clone())
                .required()
                .attribute("data-machine-name-source", "name")
                .attribute("data-machine-name-prefix", "field_")
                .attribute("data-machine-name-max", "32")
                .weight(0),
        )
        .element("name", machine_name)
        .element(
            "field_type",
            FormElement::select(type_options)
                .title("Type")
                .default_value(values.field_type.clone())
                .required()
                .weight(2),
        )
        .element(
            "category",
            FormElement::select(category_options)
                .data_options()
                .title("Category")
                .description(
                    "Required for a category reference: the field holds tags of this category.",
                )
                .default_value(values.category.clone().unwrap_or_default())
                .weight(3),
        )
        .element(
            "op",
            FormElement::submit("Add field")
                .attribute("data-ajax-trigger", "add_field")
                .attribute("data-ajax-wrapper", "#fields-wrapper")
                .weight(10),
        )
}

/// The manage-fields page of `type_name`, its add-field form showing
/// `values` and `errors`, so a refused add does not make the person type it
/// again.
async fn render_field_list(
    state: &AppState,
    session: &Session,
    user: &crate::models::User,
    type_name: &str,
    values: &FieldFormData,
    errors: &[ValidationError],
) -> Response {
    let Some(mut content_type) = state.content_types().get(type_name) else {
        return render_not_found();
    };
    let of_comments = is_comment_type(state, type_name);
    if of_comments {
        // What the kernel keeps on every comment is no field of the type's.
        content_type.fields.retain(|f| !is_system_field(f));
    }

    let form_html = match admin_form::render(
        state,
        session,
        user,
        field_add_form(
            type_name,
            values,
            category_options(state).await,
            state.field_kinds(),
            state.is_plugin_enabled(crate::plugin::names::PAGE_BUILDER),
            of_comments,
        ),
        errors,
    )
    .await
    {
        Ok(html) => html,
        Err(response) => return response,
    };

    let mut context = tera::Context::new();
    context.insert("content_type", &content_type);
    context.insert("fields", &content_type.fields);
    context.insert("of_comments", &of_comments);
    let kept: Vec<&str> = content_type
        .fields
        .iter()
        .map(|f| f.field_name.as_str())
        .filter(|name| is_kept(state, type_name, name))
        .collect();
    context.insert("kept_fields", &kept);
    field_index_context(
        state,
        &content_type.machine_name,
        &content_type.fields,
        &mut context,
    )
    .await;
    if content_type.machine_name == PROFILE_TYPE {
        let seen: std::collections::HashMap<&str, &str> = content_type
            .fields
            .iter()
            .map(|f| (f.field_name.as_str(), seen_by(Visibility::of(&f.settings))))
            .collect();
        context.insert("visibility", &seen);
    }
    context.insert("add_field_form", &form_html);
    context.insert(
        "path",
        &format!("/admin/structure/types/{type_name}/fields"),
    );

    let viewer = super::helpers::user_context_for(state, user).await;
    render_admin_template(state, &viewer, "admin/field-list.html", context).await
}

/// Show manage fields page.
///
/// GET /admin/structure/types/{type}/fields
async fn manage_fields(
    State(state): State<AppState>,
    session: Session,
    Path(type_name): Path<String>,
) -> Response {
    let user = match require_type_admin(&state, &session, Some(&type_name)).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    render_field_list(
        &state,
        &session,
        &user,
        &type_name,
        &FieldFormData::default(),
        &[],
    )
    .await
}

/// Every category, for the category select a category reference field needs.
async fn categories(state: &AppState) -> Vec<crate::models::Category> {
    state
        .categories()
        .list_categories()
        .await
        .unwrap_or_else(|e| {
            tracing::warn!(error = %e, "failed to list categories for the field screens");
            Vec::new()
        })
}

/// The category select's choices: id and label. The labels are the site's
/// data, shown as they are.
async fn category_options(state: &AppState) -> Vec<(String, String)> {
    categories(state)
        .await
        .into_iter()
        .map(|c| (c.id, c.label))
        .collect()
}

/// Add a field to a content type.
///
/// POST /admin/structure/types/{type}/fields/add
async fn add_field(
    State(state): State<AppState>,
    session: Session,
    Path(type_name): Path<String>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_type_admin(&state, &session, Some(&type_name)).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };

    let Some(_content_type) = state.content_types().get(&type_name) else {
        return render_not_found();
    };
    let form = FieldFormData::from_posted(&posted);

    // Validate
    let mut errors = Vec::new();

    if form.label.trim().is_empty() {
        errors.push(ValidationError::field("label", "Label is required."));
    }

    if form.name.trim().is_empty() {
        errors.push(ValidationError::field("name", "Machine name is required."));
    } else if !is_valid_machine_name(&form.name) {
        errors.push(ValidationError::field("name", MACHINE_NAME_ERROR));
    }

    if form.field_type.is_empty() {
        errors.push(ValidationError::field(
            "field_type",
            "Field type is required.",
        ));
    }

    let form_state = match admin_form::check(
        &state,
        &session,
        &user,
        &posted,
        &field_add_form_id(&type_name),
        errors,
    )
    .await
    {
        Ok(form_state) => form_state,
        Err(Ok(errors)) => {
            return render_field_list(&state, &session, &user, &type_name, &form, &errors).await;
        }
        Err(Err(response)) => return response,
    };

    // Add the field
    match state
        .content_types()
        .add_field_in_category(
            &type_name,
            &form.name,
            &form.label,
            &form.field_type,
            form.category.as_deref(),
        )
        .await
    {
        Ok(_) => {
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            tracing::info!(
                content_type = %type_name,
                field = %form.name,
                "field added"
            );
            Redirect::to(&format!("/admin/structure/types/{type_name}/fields")).into_response()
        }
        // The ones the person at the screen can fix are shown to them. The
        // registry owns the wording, so it is not written out again here.
        Err(
            e @ (AddFieldError::DuplicateFieldName { .. }
            | AddFieldError::UnknownFieldType { .. }
            | AddFieldError::CategoryRequired
            | AddFieldError::Refused { .. }
            | AddFieldError::UnknownCategory { .. }
            | AddFieldError::NameNotForComments { .. }
            | AddFieldError::TypeNotForComments { .. }),
        ) => {
            let field = match e {
                AddFieldError::UnknownFieldType { .. }
                | AddFieldError::TypeNotForComments { .. } => "field_type",
                AddFieldError::CategoryRequired | AddFieldError::UnknownCategory { .. } => {
                    "category"
                }
                _ => "name",
            };
            render_field_list(
                &state,
                &session,
                &user,
                &type_name,
                &form,
                &[ValidationError::field(field, e.to_string())],
            )
            .await
        }
        Err(e) => {
            tracing::error!(error = %e, "failed to add field");
            render_server_error("Failed to add field.")
        }
    }
}

// =============================================================================
// Field Edit / Delete
// =============================================================================

/// Each field's index column on the field list (B207): `field_indexes`, by
/// field name, with whether the field is marked and its index's state and
/// build progress; and `field_indexes_building`, so the page refreshes
/// itself while a build runs.
async fn field_index_context(
    state: &AppState,
    type_name: &str,
    fields: &[trovato_sdk::types::FieldDefinition],
    context: &mut tera::Context,
) {
    use crate::gather::field_index;
    let used = field_index::fields_used_by_gathers(state.gather());
    let statuses = field_index::statuses(state.db(), type_name)
        .await
        .unwrap_or_default();
    let mut by_field = serde_json::Map::new();
    let mut building = false;
    for field in fields {
        let available = crate::gather::field_sql::FieldKind::of(field).is_some();
        let marked = available
            && field_index::is_marked(
                field,
                used.contains(&(type_name.to_string(), field.field_name.clone())),
            );
        let status = statuses.iter().find(|s| s.field_name == field.field_name);
        building |= status.is_some_and(|s| s.state == "queued" || s.state == "building");
        by_field.insert(
            field.field_name.clone(),
            serde_json::json!({
                "available": available,
                "marked": marked,
                "status": status,
            }),
        );
    }
    context.insert("field_indexes", &by_field);
    context.insert("field_indexes_building", &building);
}

/// The "Filterable and sortable" facts the field form shows (B207): whether
/// the field can have an index, whether it is marked, whether that is its
/// own setting or the default, and its index's state.
struct Filterable {
    available: bool,
    marked: bool,
    own: bool,
    used_by_gathers: bool,
    status: Option<crate::gather::field_index::FieldIndexStatus>,
}

impl Filterable {
    /// The facts of `field` of `type_name`.
    async fn of(
        state: &AppState,
        type_name: &str,
        field: &trovato_sdk::types::FieldDefinition,
    ) -> Self {
        use crate::gather::field_index;
        let used = field_index::fields_used_by_gathers(state.gather())
            .contains(&(type_name.to_string(), field.field_name.clone()));
        let status = field_index::statuses(state.db(), type_name)
            .await
            .unwrap_or_default()
            .into_iter()
            .find(|s| s.field_name == field.field_name);
        Self {
            available: crate::gather::field_sql::FieldKind::of(field).is_some(),
            marked: field_index::is_marked(field, used),
            own: field_index::has_own_setting(field),
            used_by_gathers: used,
            status,
        }
    }

    /// The checkbox's hint: what an index does, and why it is on or off.
    fn hint(&self) -> &'static str {
        if self.own {
            "An index on this field lets listings filter and sort on it quickly at any size. \
             It costs a little time on every save and some disk space. Without one, a listing \
             that filters or sorts on this field reads every item of this type, which is slow \
             on large sites."
        } else if self.used_by_gathers {
            "On by default: a listing filters or sorts on this field. Without an index, such a \
             listing reads every item of this type, which is slow on large sites. An index \
             costs a little time on every save and some disk space."
        } else {
            "Off by default: no listing filters or sorts on this field yet. Turn it on before \
             you add one, so it is fast on large sites. An index costs a little time on every \
             save and some disk space."
        }
    }
}

/// The category a field holds tags of, when it is a category reference.
fn field_category(field: &trovato_sdk::types::FieldDefinition) -> Option<&str> {
    match &field.field_type {
        trovato_sdk::types::FieldType::CategoryReference(category) => Some(category),
        _ => None,
    }
}

/// A field type's name as the field screens show it: the type's variant
/// name, which the template filter `field_type_label` also gives.
fn field_type_name(field_type: &trovato_sdk::types::FieldType) -> String {
    match serde_json::to_value(field_type) {
        Ok(serde_json::Value::String(s)) => s,
        Ok(serde_json::Value::Object(map)) => map
            .keys()
            .next()
            .cloned()
            .unwrap_or_else(|| "Unknown".to_string()),
        _ => "Unknown".to_string(),
    }
}

/// What the field is and cannot become, shown in the edit form below its
/// label: facts, not fields.
fn field_facts_markup(
    text: &super::admin_nav::AdminText,
    field: &trovato_sdk::types::FieldDefinition,
) -> String {
    format!(
        r#"<dl class="field-facts">
    <div class="field-facts__row">
        <dt>{machine_name}</dt>
        <dd><code>{name}</code></dd>
        <dd class="description">{name_fixed}</dd>
    </div>
    <div class="field-facts__row">
        <dt>{field_type}</dt>
        <dd><code>{type_label}</code></dd>
        <dd class="description">{type_fixed}</dd>
    </div>
</dl>"#,
        machine_name = text.html("Machine name", &[]),
        name = crate::i18n::data_html(&field.field_name),
        name_fixed = text.html("Machine names cannot be changed after creation.", &[]),
        field_type = text.html("Field type", &[]),
        type_label = text.html(&field_type_name(&field.field_type), &[]),
        type_fixed = text.html("Field types cannot be changed after creation.", &[]),
    )
}

/// The state of the field's index, shown under the "Filterable and
/// sortable" checkbox.
fn index_state_markup(
    text: &super::admin_nav::AdminText,
    status: &crate::gather::field_index::FieldIndexStatus,
) -> String {
    let words = match status.state.as_str() {
        "ready" => text.html("Index: built.", &[]),
        "building" => {
            let mut words = text.html("Index: building", &[]);
            if let Some(percent) = status.percent.filter(|p| *p != 0) {
                words.push_str(&format!(
                    r#" <progress max="100" value="{percent}">{percent}%</progress> {percent}%"#
                ));
            }
            words
        }
        "queued" => text.html("Index: queued.", &[]),
        "failed" => format!(
            "{} {}",
            text.html("Index: failed.", &[]),
            crate::i18n::data_html(status.error.as_deref().unwrap_or_default())
        ),
        "dropping" => text.html("Index: being dropped.", &[]),
        _ => String::new(),
    };
    format!(
        r#"<p class="field-index-state" data-field-index="{}">{words}</p>"#,
        html_escape(&status.state)
    )
}

/// The values the field edit form shows: the field's own, or a refused
/// submission's.
struct FieldEditValues {
    label: String,
    required: bool,
    cardinality: i32,
    category: Option<String>,
    filterable: bool,
    /// A List field's allowed values, one `key|label` per line.
    allowed_values: Option<String>,
    /// A Date and time field's default zone, `None` for any other kind.
    default_zone: Option<String>,
    /// How people edit a long text field, `None` for any other kind.
    editor: Option<String>,
    /// The constraints the field's type can hold, as typed.
    constraints: ConstraintValues,
    /// A Media field's types and image style, `None` for any other kind.
    media: Option<MediaSettings>,
    /// How much of the field is translated.
    translated: Part,
    /// Whether the choice above is there to make: no comment is translated.
    translatable: bool,
    /// The translations a refused choice would hide a value of.
    held: Option<HeldValues>,
    /// Who sees a field of a profile, as chosen; read for no other type.
    visibility: Option<String>,
    /// Whether two items may hold one value, `None` for a kind that cannot be unique.
    unique: Option<UniqueChoice>,
}

/// The name of the box that makes a field unique, and of the one that compares its text
/// without case.
const UNIQUE: &str = "unique";
const UNIQUE_IGNORE_CASE: &str = "unique_ignore_case";

/// Whether no two items may hold one value of a field, as the form asks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct UniqueChoice {
    on: bool,
    /// `None` for a kind other than Text, whose values the kernel compares its own way.
    ignore_case: Option<bool>,
}

impl UniqueChoice {
    /// What `field` has, or is being checked for: `None` for a kind that cannot be unique.
    fn of(
        field: &trovato_sdk::types::FieldDefinition,
        check: Option<&UniqueCheck>,
    ) -> Option<Self> {
        if !unique::takes_unique(&field.field_type) {
            return None;
        }
        let stored = field.settings.pointer("/constraints/unique");
        let asked = check
            .filter(|check| check.is_ours())
            .map(|check| &check.asked);
        let asked = asked.or(stored).unwrap_or(&serde_json::Value::Null);
        let text = matches!(field.field_type, trovato_sdk::types::FieldType::Text { .. });
        Some(Self {
            on: asked.is_object() || asked.as_bool() == Some(true),
            ignore_case: text
                .then(|| asked.get("case_insensitive") == Some(&serde_json::Value::Bool(true))),
        })
    }

    /// The choice as posted; `held` when the form did not offer it.
    fn posted(posted: &PostedForm, held: Self) -> Self {
        if !posted.contains("unique_offered") {
            return held;
        }
        let on = posted.contains(UNIQUE);
        Self {
            on,
            ignore_case: held
                .ignore_case
                .map(|_| on && posted.contains(UNIQUE_IGNORE_CASE)),
        }
    }

    /// `constraints.unique` for it, `None` to have none.
    fn setting(self) -> Option<serde_json::Value> {
        self.on.then(|| match self.ignore_case {
            Some(true) => serde_json::json!({ "case_insensitive": true }),
            _ => serde_json::Value::Bool(true),
        })
    }
}

/// The translations that hold a value of the field which the choice asked for
/// would not show: their number, and the first few as the list shows them.
struct HeldValues {
    count: i64,
    /// The address of each translation's screen, its title and its language.
    first: Vec<(String, String, String)>,
}

/// The name of the choice how much of a field is translated.
const TRANSLATED: &str = "translated";

/// The box that confirms a choice which hides what translations hold.
const TRANSLATED_CONFIRM: &str = "translated_confirm";

/// The most translations the form names.
const HELD_SHOWN: i64 = 10;

/// `part` as the form names it.
fn part_name(part: Part) -> &'static str {
    match part {
        Part::Whole => "each",
        Part::Title => "title",
        Part::Shared => "same",
    }
}

/// The parts a field can be translated in, as the form offers them: the title
/// alone of a link, and none of a system field, whose value the kernel writes.
fn part_options(field: &trovato_sdk::types::FieldDefinition) -> Vec<(Part, &'static str)> {
    let mut options = Vec::new();
    if crate::content::media::is_system_field(field) {
        return options;
    }
    if matches!(field.field_type, trovato_sdk::types::FieldType::Link) {
        options.push((
            Part::Title,
            "Each language has its own title, and the same address",
        ));
        options.push((Part::Whole, "Each language has its own address and title"));
    } else {
        options.push((Part::Whole, "Each language has its own value"));
    }
    options.push((Part::Shared, "The same in every language"));
    options
}

/// What `field`'s settings hold for `part`: `null` where it is what a field of
/// its type is anyway. The `null` is stored and says something: without it a
/// tile's setting is shared, whatever its type ([`Part::of`]).
fn part_setting(field: &trovato_sdk::types::FieldDefinition, part: Part) -> serde_json::Value {
    if part == Part::by_type(&field.field_type) {
        serde_json::Value::Null
    } else {
        serde_json::Value::Bool(part == Part::Whole)
    }
}

/// The constraint controls of the field edit form, as the form shows them:
/// `None` for a constraint the field's type cannot hold, which the form
/// offers no control for ([`crate::content::constraints::applies`]).
/// Each control is keyed by its constraint (one of [`CONSTRAINT_KEYS`]);
/// `allowed_values`, for a Text or Integer field (a List field keeps its own
/// list), holds one allowed value per line.
#[derive(Debug, Clone, Default)]
struct ConstraintValues(std::collections::BTreeMap<&'static str, String>);

/// The constraint keys the form edits, by control name: each control is
/// named for its key.
const CONSTRAINT_KEYS: [&str; 6] = [
    "min_length",
    "max_length",
    "min",
    "max",
    "pattern",
    "allowed_values",
];

impl ConstraintValues {
    /// The value of `key`, `None` when the form does not offer it.
    fn get(&self, key: &str) -> Option<&String> {
        self.0.get(key)
    }

    /// Whether the field's form offers the control `key`: the field's type
    /// can hold it, and for allowed values the field is not a List, whose
    /// own list the form edits apart.
    fn offered(key: &str, field: &trovato_sdk::types::FieldDefinition) -> bool {
        crate::content::constraints::applies(key, &field.field_type)
    }

    /// The field's stored constraints, for each control its type takes.
    fn of(field: &trovato_sdk::types::FieldDefinition) -> Self {
        let stored = field.settings.get("constraints");
        let mut values = Self::default();
        for key in CONSTRAINT_KEYS {
            if !Self::offered(key, field) {
                continue;
            }
            let shown = match stored.and_then(|c| c.get(key)) {
                None | Some(serde_json::Value::Null) => String::new(),
                Some(serde_json::Value::String(text)) => text.clone(),
                Some(serde_json::Value::Array(list)) => list
                    .iter()
                    .map(|v| match v {
                        serde_json::Value::String(text) => text.clone(),
                        other => other.to_string(),
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
                Some(other) => other.to_string(),
            };
            values.0.insert(key, shown);
        }
        values
    }

    /// The controls of a submission, for each control `field`'s type takes.
    fn posted(posted: &PostedForm, field: &trovato_sdk::types::FieldDefinition) -> Self {
        let mut values = Self::default();
        for key in CONSTRAINT_KEYS {
            if !Self::offered(key, field) {
                continue;
            }
            let text = posted.get(key).unwrap_or_default();
            let text = if key == "pattern" || key == "allowed_values" {
                text.to_string()
            } else {
                text.trim().to_string()
            };
            values.0.insert(key, text);
        }
        values
    }

    /// The `settings.constraints` the submission stores: the field's own
    /// with each offered key set from its control (removed when empty), every
    /// key the form does not edit (`unique`) kept. Each refusal is beside its
    /// control. The kernel's own check of a definition
    /// ([`crate::content::constraints::definition_problems`]) decides what is
    /// usable; this only reads what was typed.
    fn constraints(
        &self,
        field: &trovato_sdk::types::FieldDefinition,
    ) -> Result<serde_json::Value, Vec<ValidationError>> {
        use trovato_sdk::types::FieldType;
        let mut constraints = field
            .settings
            .get("constraints")
            .and_then(serde_json::Value::as_object)
            .cloned()
            .unwrap_or_default();
        let mut errors = Vec::new();
        for key in CONSTRAINT_KEYS {
            let Some(text) = self.get(key) else {
                continue;
            };
            if text.trim().is_empty() {
                constraints.remove(key);
                continue;
            }
            let value = match (key, &field.field_type) {
                ("min_length" | "max_length", _) => text
                    .parse::<u64>()
                    .map(serde_json::Value::from)
                    .map_err(|_| "Enter a whole number, 0 or more."),
                ("min" | "max", FieldType::Integer) => text
                    .parse::<i64>()
                    .map(serde_json::Value::from)
                    .map_err(|_| "Enter a whole number."),
                ("min" | "max", FieldType::Date) => Ok(serde_json::Value::from(text.as_str())),
                ("min" | "max", _) => text
                    .parse::<f64>()
                    .ok()
                    .and_then(serde_json::Number::from_f64)
                    .map(serde_json::Value::Number)
                    .ok_or("Enter a number."),
                ("allowed_values", FieldType::Integer) => text
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .map(|l| l.parse::<i64>().map(serde_json::Value::from))
                    .collect::<Result<Vec<_>, _>>()
                    .map(serde_json::Value::Array)
                    .map_err(|_| "Every allowed value must be a whole number, one per line."),
                ("allowed_values", _) => Ok(serde_json::Value::Array(
                    text.lines()
                        .map(str::trim)
                        .filter(|l| !l.is_empty())
                        .map(serde_json::Value::from)
                        .collect(),
                )),
                _ => Ok(serde_json::Value::from(text.as_str())),
            };
            match value {
                Ok(value) => {
                    constraints.insert(key.to_string(), value);
                }
                Err(message) => errors.push(ValidationError::field(key, message)),
            }
        }
        if !errors.is_empty() {
            return Err(errors);
        }
        let mut candidate = field.clone();
        if !candidate.settings.is_object() {
            candidate.settings = serde_json::json!({});
        }
        candidate.settings["constraints"] = serde_json::Value::Object(constraints.clone());
        for problem in crate::content::constraints::definition_problems(&candidate) {
            let key = problem.key.as_deref().unwrap_or_default();
            let message = match key {
                "min_length" | "max_length" if problem.text.contains("is above") => {
                    "The shortest length is above the longest."
                }
                "min_length" | "max_length" => "Enter a whole number, 0 or more.",
                "min" | "max" if problem.text.contains("is above") => {
                    "The minimum is above the maximum."
                }
                "min" | "max" if matches!(field.field_type, FieldType::Date) => {
                    "Enter a date as YYYY-MM-DD."
                }
                "min" | "max" => "Enter a number.",
                "pattern" if problem.text.contains("longer than") => {
                    "A pattern may be at most 1024 bytes."
                }
                "pattern" => {
                    "This pattern cannot be used: it is not a regular expression the site \
                     understands."
                }
                "allowed_values" => "Enter one allowed value per line.",
                _ => {
                    errors.push(ValidationError::form(problem.text.clone()));
                    continue;
                }
            };
            let control = if self.get(key).is_some() {
                key
            } else {
                "label"
            };
            errors.push(ValidationError::field(control, message));
        }
        if errors.is_empty() {
            Ok(serde_json::Value::Object(constraints))
        } else {
            Err(errors)
        }
    }
}

/// The settings of a Media field as its edit form shows them.
#[derive(Clone)]
struct MediaSettings {
    /// The media types it takes, none for every type.
    types: Vec<String>,
    /// The image style its images are drawn through, or empty.
    style: String,
}

impl MediaSettings {
    /// Those of `field`, when it is a Media field.
    fn of(field: &trovato_sdk::types::FieldDefinition) -> Option<Self> {
        media_field::is_media_field(field).then(|| Self {
            types: media_field::allowed_types(field),
            style: media_field::image_style(field)
                .unwrap_or_default()
                .to_string(),
        })
    }
}

/// What a Media field's settings may name: the site's media types and its image
/// styles, each its name and its label.
#[derive(Default)]
struct MediaOptions {
    types: Vec<(String, String)>,
    styles: Vec<(String, String)>,
}

impl MediaOptions {
    /// Those of the site, and what `held` names that is not there any more, by
    /// its name: saving the form again keeps it.
    async fn of(state: &AppState, held: &MediaSettings) -> Self {
        let mut types: Vec<(String, String)> = Vec::new();
        for definition in state.content_types().list_all().await {
            if state.content_types().kind_of(&definition.machine_name)
                == crate::content::kind::MEDIA_KIND
            {
                types.push((definition.machine_name.clone(), definition.label.clone()));
            }
        }
        types.sort_by(|a, b| a.1.cmp(&b.1));
        let mut styles = Vec::new();
        if state.image_styles().is_some() {
            styles.extend(
                image_style::stored_styles()
                    .into_iter()
                    .map(|style| (style.name, style.label)),
            );
        }
        let missing = |options: &[(String, String)], name: &str| {
            !name.is_empty() && !options.iter().any(|(value, _)| value == name)
        };
        for name in &held.types {
            if missing(&types, name) {
                types.push((name.clone(), name.clone()));
            }
        }
        if missing(&styles, &held.style) {
            styles.push((held.style.clone(), held.style.clone()));
        }
        Self { types, styles }
    }

    /// Why `chosen` cannot be saved: a type or a style that is not offered.
    fn problems(&self, chosen: &MediaSettings) -> Vec<ValidationError> {
        let offered =
            |options: &[(String, String)], name: &str| options.iter().any(|(v, _)| v == name);
        let mut errors = Vec::new();
        if chosen.types.iter().any(|t| !offered(&self.types, t)) {
            errors.push(ValidationError::field(
                media_field::MEDIA_TYPES_SETTING,
                "Choose media types from the list.",
            ));
        }
        // A width the kernel makes itself (`w400`) is a style though none is listed.
        if !chosen.style.is_empty()
            && !offered(&self.styles, &chosen.style)
            && image_style::resolve(&chosen.style).is_none()
        {
            errors.push(ValidationError::field(
                media_field::IMAGE_STYLE_SETTING,
                "Choose an image style from the list.",
            ));
        }
        errors
    }
}

/// Parse a List field's "Allowed values" textarea: one `key|label` per line,
/// blank lines skipped, a line with no `|` using its text as both. Keys must
/// be non empty, at most 255 characters, hold no `|` and be unique; labels
/// must be non empty. Returns every refused line's message, or the parsed
/// pairs.
fn parse_allowed_values(text: &str) -> Result<Vec<(String, String)>, String> {
    let mut seen = std::collections::HashSet::new();
    let mut values = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let (key, label) = match line.split_once('|') {
            Some((k, l)) => (k.trim(), l.trim()),
            None => (line, line),
        };
        if key.is_empty() {
            return Err(format!("\"{line}\": the key must not be empty."));
        }
        if key.chars().count() > 255 {
            return Err(format!(
                "\"{key}\": the key must be at most 255 characters."
            ));
        }
        if label.is_empty() {
            return Err(format!("\"{key}\": the label must not be empty."));
        }
        if !seen.insert(key.to_string()) {
            return Err(format!("\"{key}\": every key must be unique."));
        }
        values.push((key.to_string(), label.to_string()));
    }
    Ok(values)
}

/// A List field's allowed values as the edit form's textarea shows them, one
/// `key|label` per line.
fn allowed_values_text(field: &trovato_sdk::types::FieldDefinition) -> String {
    crate::content::field_value::list_options(&field.settings)
        .into_iter()
        .map(|(key, label)| format!("{key}|{label}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The translations that hold a value of `field` which readers would not be
/// shown if `after` of it were translated, `None` when there are none.
async fn held_values(
    state: &AppState,
    type_name: &str,
    field: &trovato_sdk::types::FieldDefinition,
    after: Part,
) -> anyhow::Result<Option<HeldValues>> {
    let mut conn = state.db().acquire().await?;
    let (count, first) = translation::values_held(
        &mut conn,
        type_name,
        crate::tenant_scope::write_tenant(),
        &field.field_name,
        (Part::of(field), after),
        HELD_SHOWN,
    )
    .await?;
    if count == 0 {
        return Ok(None);
    }
    let names: std::collections::HashMap<String, String> =
        crate::models::Language::list_all(state.db())
            .await?
            .into_iter()
            .map(|l| (l.id, l.label))
            .collect();
    let first = first
        .into_iter()
        .map(|held| {
            (
                format!(
                    "/admin/content/{}/translate/{}",
                    held.item_id, held.language
                ),
                held.title,
                names.get(&held.language).cloned().unwrap_or(held.language),
            )
        })
        .collect();
    Ok(Some(HeldValues { count, first }))
}

/// The list of [`HeldValues`], each translation a link to its screen.
fn held_values_markup(text: &super::admin_nav::AdminText, held: &HeldValues) -> String {
    let mut out = String::from(r#"<ul class="held-translations">"#);
    for (address, title, language) in &held.first {
        out.push_str(&format!(
            r#"<li><a href="{}">{}</a> ({})</li>"#,
            html_escape(address),
            crate::i18n::data_html(title),
            crate::i18n::data_html(language),
        ));
    }
    let rest = held.count - held.first.len() as i64;
    if rest > 0 {
        out.push_str(&format!(
            "<li>{}</li>",
            text.html("and {count} more", &[("count", &rest.to_string())])
        ));
    }
    out.push_str("</ul>");
    out
}

/// The constraints fieldset of the field edit form: a control for each
/// constraint `field`'s type can hold, showing `values`; `None` for a type
/// that holds none.
fn constraint_fieldset(
    field: &trovato_sdk::types::FieldDefinition,
    values: &ConstraintValues,
) -> Option<FormElement> {
    use trovato_sdk::types::FieldType;
    let date = matches!(field.field_type, FieldType::Date);
    let mut set = FormElement::fieldset()
        .title("Rules for the value")
        .description(
            "Checked whenever an item is saved with a new value in this field, through the \
             form, the API or an import. Values saved before a rule is set are kept, and the \
             item still saves while the value is left as it is.",
        );
    let mut any = false;
    if let Some(value) = values.get("min_length") {
        any = true;
        set = set.child(
            "min_length",
            FormElement::input("number")
                .title("Shortest value, in characters")
                .description(
                    "Counted after leading and trailing spaces are removed. Empty: no minimum.",
                )
                .default_value(value.clone())
                .attribute("min", "0")
                .weight(0),
        );
    }
    if let Some(value) = values.get("max_length") {
        any = true;
        let description = match &field.field_type {
            FieldType::TextLong => "Counted in the text, not its markup. Empty: no maximum.",
            FieldType::Text {
                max_length: Some(_),
            } => "Empty: the field type's own limit.",
            _ => "Empty: no maximum.",
        };
        set = set.child(
            "max_length",
            FormElement::input("number")
                .title("Longest value, in characters")
                .description(description)
                .default_value(value.clone())
                .attribute("min", "0")
                .weight(1),
        );
    }
    let bound = |title: &str, value: &String, weight: i32| {
        let mut control = FormElement::input(if date { "date" } else { "number" })
            .title(title)
            .description("Inclusive. Empty: no limit.")
            .default_value(value.clone())
            .weight(weight);
        if matches!(field.field_type, FieldType::Float) {
            control = control.attribute("step", "any");
        }
        control
    };
    if let Some(value) = values.get("min") {
        any = true;
        let title = if date {
            "Earliest date"
        } else {
            "Smallest value"
        };
        set = set.child("min", bound(title, value, 2));
    }
    if let Some(value) = values.get("max") {
        any = true;
        let title = if date { "Latest date" } else { "Largest value" };
        set = set.child("max", bound(title, value, 3));
    }
    if let Some(value) = values.get("pattern") {
        any = true;
        set = set.child(
            "pattern",
            FormElement::textfield()
                .title("Pattern the value matches")
                .description(
                    "A regular expression the whole value must match, such as [a-z]+ for \
                     lowercase letters only. Empty: any value.",
                )
                .default_value(value.clone())
                .attribute("spellcheck", "false")
                .attribute("autocapitalize", "none")
                .weight(4),
        );
    }
    if let Some(value) = values.get("allowed_values") {
        any = true;
        set = set.child(
            "allowed_values",
            FormElement::textarea(4)
                .title("Allowed values")
                .description("One value per line; a value must be one of them. Empty: any value.")
                .default_value(value.clone())
                .weight(5),
        );
    }
    any.then_some(set)
}

/// Who sees a profile field of `visibility`, as the field screens say it.
fn seen_by(visibility: Visibility) -> &'static str {
    match visibility {
        Visibility::Public => "Everybody who may see the profile",
        Visibility::Members => "People who are signed in",
        Visibility::Private => "Only the person and who administers accounts",
    }
}

/// The part of the edit form of a profile's field that says who sees it: a choice, or
/// the fact for a field of the kernel's own.
fn visibility_element(
    field_name: &str,
    held: Option<&str>,
    text: &super::admin_nav::AdminText,
) -> FormElement {
    if !profile_kind::is_told_on_a_page(field_name) {
        return FormElement::markup(format!(
            r#"<p class="field-visibility"><strong>{}</strong> {}</p>"#,
            text.html("Who sees this:", &[]),
            text.html(seen_by(Visibility::Private), &[]),
        ));
    }
    let options = Visibility::ALL
        .into_iter()
        .map(|v| (v.as_str().to_string(), seen_by(v).to_string()))
        .collect();
    FormElement::radio(options)
        .title("Who sees this")
        .description(
            "The person and who administers accounts always see it. Everybody else sees it on \
             the profile, in listings and through the API only when this says so. If you let \
             more people see it, what people have already entered becomes visible to them too.",
        )
        .default_value(held.unwrap_or(Visibility::Private.as_str()))
        .required()
}

/// The field edit form of `field` of `type_name`, showing `values`.
fn field_edit_form(
    type_name: &str,
    field: &trovato_sdk::types::FieldDefinition,
    values: &FieldEditValues,
    filterable: &Filterable,
    category_options: Vec<(String, String)>,
    media_options: MediaOptions,
    text: &super::admin_nav::AdminText,
    cancel: String,
) -> crate::form::Form {
    let mut form = crate::form::Form::new(FIELD_EDIT_FORM_ID)
        .action(format!(
            "/admin/structure/types/{type_name}/fields/{}/edit",
            field.field_name
        ))
        .element(
            "label",
            FormElement::textfield()
                .title("Label")
                .default_value(values.label.clone())
                .required()
                .weight(0),
        )
        .element(
            "field_facts",
            FormElement::markup(field_facts_markup(text, field)).weight(1),
        );
    if type_name == PROFILE_TYPE {
        let held = values.visibility.as_deref();
        form = form.element(
            profile_kind::VISIBILITY,
            visibility_element(&field.field_name, held, text).weight(2),
        );
    }
    if let Some(category) = &values.category {
        form = form.element(
            "category",
            FormElement::select(category_options)
                .data_options()
                .title("Category")
                .description(
                    "The field holds tags of this category. Values already saved are not \
                     changed; the next save of the field is checked against the category \
                     chosen here.",
                )
                .default_value(category.clone())
                .required()
                .weight(2),
        );
    }
    if let Some(default_zone) = &values.default_zone {
        form = form.element(
            "default_zone",
            FormElement::select(Vec::new())
                .title("Default time zone")
                .description(
                    "The zone the time zone select starts on for new values. Leave empty \
                     for UTC.",
                )
                .option_groups(crate::content::datetime::zone_option_groups())
                .data_options()
                .default_value(default_zone.clone())
                .weight(2),
        );
    }
    if let Some(editor) = &values.editor {
        form = form.element(
            rich_text::SETTING,
            FormElement::radio(vec![
                (
                    rich_text::RICH_TEXT.to_string(),
                    "Rich text editor".to_string(),
                ),
                (rich_text::PLAIN.to_string(), "Plain text box".to_string()),
            ])
            .title("How people edit this field")
            .description(if field.cardinality == 1 {
                "The rich text editor shows headings, lists and links as they will look, and \
                 offers only what the text format keeps. Text already saved is not changed."
            } else {
                "The rich text editor shows headings, lists and links as they will look. This \
                 field holds several values, and a new one is always plain text, so only a \
                 value already saved as HTML opens in the editor."
            })
            .default_value(editor.clone())
            .required()
            .weight(2),
        );
    }
    if let Some(media) = &values.media {
        form = form
            .element(
                media_field::MEDIA_TYPES_SETTING,
                FormElement::checkboxes(media_options.types)
                    .data_options()
                    .title("Media types")
                    .description(
                        "The types of media this field takes. Leave all unchecked for every \
                         type. Media already chosen is not changed.",
                    )
                    .default_value(serde_json::json!(media.types))
                    .weight(2),
            )
            .element(
                media_field::IMAGE_STYLE_SETTING,
                FormElement::select(media_options.styles)
                    .data_options()
                    .title("Image style")
                    .placeholder("- The theme's sizes -")
                    .description(
                        "The style this field's images are shown through, when the image \
                         styles plugin is enabled.",
                    )
                    .default_value(media.style.clone())
                    .weight(2),
            );
    }
    if let Some(allowed_values) = &values.allowed_values {
        form = form.element(
            "allowed_values",
            FormElement::textarea(6)
                .title("Allowed values")
                .description(
                    "One value per line, as key|label (a line with no | uses the text as \
                     both). Values already saved that name a key you remove here are not \
                     changed.",
                )
                .default_value(allowed_values.clone())
                .required()
                .weight(2),
        );
    }
    let parts = part_options(field);
    if values.translatable && !parts.is_empty() {
        form = form.element(
            TRANSLATED,
            FormElement::radio(
                parts
                    .into_iter()
                    .map(|(part, label)| (part_name(part).to_string(), label.to_string()))
                    .collect(),
            )
            .title("In other languages")
            .description(
                if matches!(
                    field.field_type,
                    trovato_sdk::types::FieldType::Text { .. }
                        | trovato_sdk::types::FieldType::TextLong
                        | trovato_sdk::types::FieldType::Link
                ) {
                    "What translators are asked for. A value that is the same in every language is \
                     changed once, on the item itself."
                } else {
                    "A value that is the same in every language is changed once, on the item itself. \
                     The translation form does not ask for this kind of value yet: a language gets \
                     its own through an import, the API or a plugin."
                },
            )
            .default_value(part_name(values.translated))
            .required()
            .weight(3),
        );
    }
    if let Some(held) = &values.held {
        form = form
            .element(
                "translated_held",
                FormElement::markup(held_values_markup(text, held)).weight(3),
            )
            .element(
                TRANSLATED_CONFIRM,
                FormElement::checkbox()
                    .title("Show the item's own value in these translations")
                    .description(
                        "The values stay in the translations and are shown again if you change \
                         this back.",
                    )
                    .default_value(false)
                    .weight(3),
            );
    }
    form = form
        .element(
            "required",
            FormElement::checkbox()
                .title("Required")
                .description(
                    "If checked, this field must be filled in when creating or editing content.",
                )
                .default_value(values.required)
                .weight(3),
        )
        .element(
            "cardinality",
            FormElement::input("number")
                .title("Number of values")
                .description(
                    if matches!(field.field_type, trovato_sdk::types::FieldType::Link) {
                        "A Link field holds a single value: this must be 1."
                    } else if matches!(field.field_type, trovato_sdk::types::FieldType::DateTime) {
                        "A Date and time field holds a single value: this must be 1."
                    } else {
                        "Maximum number of values. Use 1 for a single value, -1 for unlimited."
                    },
                )
                .default_value(values.cardinality.to_string())
                .attribute("min", "-1")
                .weight(4),
        );
    if filterable.available {
        form = form
            .element(
                "filterable_offered",
                FormElement::hidden().default_value("1").weight(5),
            )
            .element(
                "filterable",
                FormElement::checkbox()
                    .title("Filterable and sortable")
                    .description(filterable.hint())
                    .default_value(values.filterable)
                    .weight(6),
            );
        if let Some(status) = &filterable.status {
            form = form.element(
                "field_index_state",
                FormElement::markup(index_state_markup(text, status)).weight(7),
            );
        }
    }
    if let Some(unique) = &values.unique {
        form = form
            .element(
                "unique_offered",
                FormElement::hidden().default_value("1").weight(7),
            )
            .element(
                UNIQUE,
                FormElement::checkbox()
                    .title("No two items may have the same value")
                    .description(
                        "Saving an item with a value another item of this type already has is \
                         refused. When items have values already, the site checks them first, and \
                         lists the values that more than one item has.",
                    )
                    .default_value(unique.on)
                    .weight(7),
            );
        if let Some(ignore_case) = unique.ignore_case {
            form = form.element(
                UNIQUE_IGNORE_CASE,
                FormElement::checkbox()
                    .title("Ignore upper and lower case")
                    .description(
                        "With the box above: a value that differs from another only in upper and \
                         lower case counts as the same value.",
                    )
                    .default_value(ignore_case)
                    .weight(7),
            );
        }
    }
    if let Some(set) = constraint_fieldset(field, &values.constraints) {
        form = form.element("constraints", set.weight(8));
    }
    form.element("op", FormElement::submit("Save").suffix(cancel).weight(10))
}

/// The field edit page of `field_name` of `type_name`. `values` are a
/// refused submission's, shown with `errors`; `None` shows the field's own.
async fn render_field_edit(
    state: &AppState,
    session: &Session,
    user: &crate::models::User,
    type_name: &str,
    field_name: &str,
    values: Option<FieldEditValues>,
    errors: &[ValidationError],
) -> Response {
    let Some(content_type) = state.content_types().get(type_name) else {
        return render_not_found();
    };
    let Some(field) = content_type
        .fields
        .iter()
        .find(|f| f.field_name == field_name)
    else {
        return render_not_found();
    };

    let check = match UniqueCheck::find(state.db(), type_name, field_name).await {
        Ok(check) => check,
        Err(e) => {
            tracing::error!(error = %e, "failed to read the check of a field");
            return render_server_error("Failed to load the field.");
        }
    };
    let filterable = Filterable::of(state, type_name, field).await;
    let is_list_field = matches!(field.field_type, trovato_sdk::types::FieldType::List);
    let values = values.unwrap_or_else(|| FieldEditValues {
        label: field.label.clone(),
        required: field.required,
        cardinality: field.cardinality,
        category: field_category(field).map(str::to_string),
        filterable: filterable.marked,
        allowed_values: is_list_field.then(|| allowed_values_text(field)),
        default_zone: matches!(field.field_type, trovato_sdk::types::FieldType::DateTime)
            .then(|| crate::content::datetime::default_zone_setting(&field.settings)),
        editor: matches!(field.field_type, trovato_sdk::types::FieldType::TextLong)
            .then(|| rich_text::editor_of(field).to_string()),
        constraints: ConstraintValues::of(field),
        media: MediaSettings::of(field),
        translated: Part::of(field),
        translatable: !is_comment_type(state, type_name),
        held: None,
        visibility: Some(Visibility::of(&field.settings).as_str().to_string()),
        unique: UniqueChoice::of(field, check.as_ref()),
    });
    let media_options = match MediaSettings::of(field) {
        Some(held) => MediaOptions::of(state, &held).await,
        None => MediaOptions::default(),
    };
    let path = format!("/admin/structure/types/{type_name}/fields/{field_name}/edit");
    let viewer = super::helpers::user_context_for(state, user).await;
    let text = super::admin_nav::AdminText::for_page(state, &viewer, &path).await;
    let cancel = cancel_link(
        state,
        user,
        &format!("/admin/structure/types/{type_name}/fields"),
    )
    .await;
    let form = field_edit_form(
        type_name,
        field,
        &values,
        &filterable,
        category_options(state).await,
        media_options,
        &text,
        cancel,
    );
    let form_html = match admin_form::render(state, session, user, form, errors).await {
        Ok(html) => html,
        Err(response) => return response,
    };

    let others = match UniqueCheck::of_others(state.db(), type_name, field_name).await {
        Ok(others) => others,
        Err(e) => {
            tracing::error!(error = %e, "failed to read the check of a field");
            return render_server_error("Failed to load the field.");
        }
    };
    let mut panels = Vec::new();
    for (check, of_others) in [(&check, false), (&others, true)] {
        let Some(check) = check else { continue };
        match super::admin_unique_check::panel(state, session, user, &viewer, check, of_others)
            .await
        {
            Ok(panel) => panels.push(panel),
            Err(response) => return response,
        }
    }

    let mut context = tera::Context::new();
    context.insert("type_name", type_name);
    context.insert("field", field);
    context.insert("form", &form_html);
    context.insert("unique_checks", &panels);
    context.insert("path", &path);
    render_admin_template(state, &viewer, "admin/field-edit.html", context).await
}

/// Show field edit form.
///
/// GET /admin/structure/types/{type}/fields/{field}/edit
async fn edit_field_form(
    State(state): State<AppState>,
    session: Session,
    Path((type_name, field_name)): Path<(String, String)>,
) -> Response {
    let user = match require_type_admin(&state, &session, Some(&type_name)).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    if is_comments_own(&state, &type_name, &field_name) {
        return render_not_found();
    }
    render_field_edit(&state, &session, &user, &type_name, &field_name, None, &[]).await
}

/// Handle field edit form submission.
///
/// POST /admin/structure/types/{type}/fields/{field}/edit
async fn edit_field_submit(
    State(state): State<AppState>,
    session: Session,
    Path((type_name, field_name)): Path<(String, String)>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_type_admin(&state, &session, Some(&type_name)).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    if is_comments_own(&state, &type_name, &field_name) {
        return render_not_found();
    }

    let Some(content_type) = state.content_types().get(&type_name) else {
        return render_not_found();
    };

    let Some(field) = content_type
        .fields
        .iter()
        .find(|f| f.field_name == field_name)
    else {
        return render_not_found();
    };

    let label = posted.get("label").unwrap_or_default().to_string();
    let required = posted.contains("required");
    let filterable_offered = posted.contains("filterable_offered");
    let filterable = posted.contains("filterable");

    // Validate
    let mut errors = Vec::new();

    if label.trim().is_empty() {
        errors.push(ValidationError::field("label", "Label is required."));
    }

    // An empty or missing number is a single value; one that is not a number
    // at all is refused like any other invalid count.
    let cardinality = match posted.get("cardinality").map(str::trim) {
        None | Some("") => Some(1),
        Some(raw) => raw.parse::<i32>().ok(),
    };
    let cardinality = match cardinality {
        Some(n) if n != 0 && n >= -1 => n,
        other => {
            errors.push(ValidationError::field(
                "cardinality",
                "Number of values must be 1 or more, or -1 for unlimited.",
            ));
            other.unwrap_or(1)
        }
    };
    if matches!(field.field_type, trovato_sdk::types::FieldType::Link) && cardinality != 1 {
        errors.push(ValidationError::field(
            "cardinality",
            "A Link field holds a single value: Number of values must be 1.",
        ));
    }
    if matches!(field.field_type, trovato_sdk::types::FieldType::DateTime) && cardinality != 1 {
        errors.push(ValidationError::field(
            "cardinality",
            "A Date and time field holds a single value: Number of values must be 1.",
        ));
    }

    let is_datetime_field = matches!(field.field_type, trovato_sdk::types::FieldType::DateTime);
    let default_zone_input = posted
        .get("default_zone")
        .unwrap_or_default()
        .trim()
        .to_string();
    if is_datetime_field
        && !default_zone_input.is_empty()
        && default_zone_input.parse::<chrono_tz::Tz>().is_err()
    {
        errors.push(ValidationError::field(
            "default_zone",
            "The default time zone is not a time zone the kernel knows.",
        ));
    }
    // A form that did not offer the choice changes nothing.
    let editor = matches!(field.field_type, trovato_sdk::types::FieldType::TextLong).then(|| {
        posted
            .get(rich_text::SETTING)
            .unwrap_or_else(|| rich_text::editor_of(field))
            .to_string()
    });
    if let Some(editor) = &editor
        && ![rich_text::RICH_TEXT, rich_text::PLAIN].contains(&editor.as_str())
    {
        errors.push(ValidationError::field(
            rich_text::SETTING,
            "Choose the rich text editor or the plain text box.",
        ));
    }
    let media = match MediaSettings::of(field) {
        Some(held) => {
            let chosen = MediaSettings {
                types: posted
                    .checkbox_values(media_field::MEDIA_TYPES_SETTING)
                    .into_iter()
                    .map(str::to_string)
                    .collect(),
                style: posted
                    .get(media_field::IMAGE_STYLE_SETTING)
                    .unwrap_or_default()
                    .trim()
                    .to_string(),
            };
            errors.extend(MediaOptions::of(&state, &held).await.problems(&chosen));
            Some(chosen)
        }
        None => None,
    };
    let is_list_field = matches!(field.field_type, trovato_sdk::types::FieldType::List);
    let allowed_values_input = posted.get("allowed_values").unwrap_or_default().to_string();
    let allowed_values = if is_list_field {
        match parse_allowed_values(&allowed_values_input) {
            Ok(values) if values.is_empty() => {
                errors.push(ValidationError::field(
                    "allowed_values",
                    "At least one allowed value is required.",
                ));
                None
            }
            Ok(values) => Some(values),
            Err(message) => {
                errors.push(ValidationError::field("allowed_values", message));
                None
            }
        }
    } else {
        None
    };

    // The constraints the field's type can hold, as typed; the kernel's own
    // check of a definition decides what can be stored.
    let constraint_values = ConstraintValues::posted(&posted, field);
    let check = match UniqueCheck::find(state.db(), &type_name, &field_name).await {
        Ok(check) => check,
        Err(e) => {
            tracing::error!(error = %e, "failed to read the check of a field");
            return render_server_error("Failed to update field.");
        }
    };
    let held_unique = UniqueChoice::of(field, check.as_ref());
    let unique = held_unique.map(|held| UniqueChoice::posted(&posted, held));
    let unique_changed = unique != held_unique;
    let constraints = match constraint_values.constraints(field) {
        Ok(mut constraints) => {
            // Left alone, the field's own stays as it is, and so does a check.
            if let (true, Some(unique), Some(stored)) =
                (unique_changed, unique, constraints.as_object_mut())
            {
                match unique.setting() {
                    Some(setting) => stored.insert(UNIQUE.to_string(), setting),
                    None => stored.remove(UNIQUE),
                };
            }
            Some(constraints)
        }
        Err(refused) => {
            errors.extend(refused);
            None
        }
    };

    // A category reference keeps a category: the one chosen, which must exist.
    let category = match field_category(field) {
        Some(current) => {
            let chosen = posted.get("category").map(str::trim).unwrap_or(current);
            if chosen.is_empty() {
                errors.push(ValidationError::field(
                    "category",
                    AddFieldError::CategoryRequired.to_string(),
                ));
            } else if !categories(&state).await.iter().any(|c| c.id == chosen) {
                errors.push(ValidationError::field(
                    "category",
                    AddFieldError::UnknownCategory {
                        category: chosen.to_string(),
                    }
                    .to_string(),
                ));
            }
            Some(chosen.to_string())
        }
        None => None,
    };

    // A form that did not offer the choice changes nothing.
    let offered = posted
        .get(TRANSLATED)
        .filter(|_| !is_comment_type(&state, &type_name));
    let translated = match offered {
        None => Part::of(field),
        Some(chosen) => {
            let offered = part_options(field);
            match offered.iter().find(|(part, _)| part_name(*part) == chosen) {
                Some((part, _)) => *part,
                None => {
                    errors.push(ValidationError::field(
                        TRANSLATED,
                        "Choose what the field is in other languages.",
                    ));
                    Part::of(field)
                }
            }
        }
    };
    // Who sees a field of a profile. A post that leaves it out changes nothing.
    let visibility = posted
        .get(profile_kind::VISIBILITY)
        .filter(|_| type_name == PROFILE_TYPE)
        .map(str::to_string);
    if let Some(chosen) = &visibility
        && Visibility::parse(chosen).is_none()
    {
        errors.push(ValidationError::field(
            profile_kind::VISIBILITY,
            "Choose who sees this field.",
        ));
    }
    if type_name == PROFILE_TYPE {
        let mut next = field.settings.clone();
        if let Some(constraints) = &constraints {
            next["constraints"] = constraints.clone();
        }
        // A field being checked is held to what a unique one is.
        if let Some(setting) = unique.and_then(UniqueChoice::setting) {
            next["constraints"][UNIQUE] = setting;
        }
        if let Some(chosen) = &visibility {
            next[profile_kind::VISIBILITY] = chosen.as_str().into();
        }
        if profile_kind::makes_closed_unique(Some(&field.settings), &next) {
            errors.push(ValidationError::field(
                profile_kind::VISIBILITY,
                profile_kind::UNIQUE_AND_CLOSED,
            ));
        }
    }

    // What readers would no longer be shown is named first, and hidden only
    // when the person says so.
    let mut held = None;
    if !posted.contains(TRANSLATED_CONFIRM) {
        match held_values(&state, &type_name, field, translated).await {
            Ok(None) => {}
            Ok(Some(found)) => {
                errors.push(ValidationError::field(
                    TRANSLATED,
                    if found.count == 1 {
                        "1 translation has its own value here, which would no longer be shown. \
                         Tick the box below to do it anyway."
                            .to_string()
                    } else {
                        format!(
                            "{} translations have their own values here, which would no longer \
                             be shown. Tick the box below to do it anyway.",
                            found.count
                        )
                    },
                ));
                held = Some(found);
            }
            Err(e) => {
                tracing::error!(error = %e, "failed to look for translated values");
                return render_server_error("Failed to update field.");
            }
        }
    }

    let checked =
        admin_form::check(&state, &session, &user, &posted, FIELD_EDIT_FORM_ID, errors).await;
    // What was typed, for the form shown again.
    let typed = FieldEditValues {
        label: label.clone(),
        required,
        cardinality,
        category: category.clone(),
        filterable,
        allowed_values: is_list_field.then_some(allowed_values_input),
        default_zone: is_datetime_field.then(|| default_zone_input.clone()),
        editor: editor.clone(),
        constraints: constraint_values,
        media: media.clone(),
        translated,
        translatable: !is_comment_type(&state, &type_name),
        held,
        visibility: visibility
            .clone()
            .or_else(|| Some(Visibility::of(&field.settings).as_str().to_string())),
        unique,
    };
    let form_state = match checked {
        Ok(form_state) => form_state,
        Err(Ok(errors)) => {
            return render_field_edit(
                &state,
                &session,
                &user,
                &type_name,
                &field_name,
                Some(typed),
                &errors,
            )
            .await;
        }
        Err(Err(response)) => return response,
    };

    // The whole edit is one write: a refused part changes nothing.
    let filterable_setting = [(
        crate::gather::field_index::SETTING,
        serde_json::Value::Bool(filterable),
    )];
    let mut settings_changes = Vec::new();
    if filterable_offered {
        settings_changes.extend(filterable_setting);
    }
    if is_datetime_field {
        settings_changes.push((
            "default_zone",
            if default_zone_input.is_empty() {
                serde_json::Value::Null
            } else {
                serde_json::Value::String(default_zone_input.clone())
            },
        ));
    }
    if let Some(editor) = editor
        && editor != rich_text::editor_of(field)
    {
        settings_changes.push((rich_text::SETTING, serde_json::Value::String(editor)));
    }
    // The constraints, written only when the form changed them, so a save
    // that leaves them alone writes the field's own back as it was.
    let before = field
        .settings
        .get("constraints")
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    let tightened = match constraints {
        Some(constraints)
            if constraints != before
                && !(before.is_null() && constraints.as_object().is_some_and(|o| o.is_empty())) =>
        {
            let added = constraints_added(&before, &constraints);
            settings_changes.push(("constraints", constraints));
            added
        }
        _ => false,
    };
    if let Some(media) = media {
        settings_changes.push((
            media_field::MEDIA_TYPES_SETTING,
            if media.types.is_empty() {
                serde_json::Value::Null
            } else {
                serde_json::json!(media.types)
            },
        ));
        settings_changes.push((
            media_field::IMAGE_STYLE_SETTING,
            if media.style.is_empty() {
                serde_json::Value::Null
            } else {
                media.style.into()
            },
        ));
    }
    if let Some(chosen) = visibility.as_deref().and_then(Visibility::parse)
        && chosen != Visibility::of(&field.settings)
    {
        settings_changes.push((profile_kind::VISIBILITY, chosen.as_str().into()));
    }
    if translated != Part::of(field) {
        settings_changes.push((translation::SETTING, part_setting(field, translated)));
    }
    let edit = crate::content::FieldEdit {
        label: &label,
        required,
        cardinality,
        category: category.as_deref(),
        allowed_values: allowed_values.as_deref(),
        settings: &settings_changes,
        unique: unique.filter(|_| unique_changed).map(|unique| unique.on),
    };
    match state
        .content_types()
        .edit_field(&type_name, &field_name, edit)
        .await
    {
        Ok(labels_changed) => {
            // A List label renamed or removed: the stored search text of the
            // type's items still holds the old label until it is recomputed.
            if labels_changed && let Err(e) = state.search().reindex_own_type(&type_name).await {
                tracing::error!(error = %e, content_type = %type_name, "failed to reindex after a list label change");
            }
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            // Build or drop the field's index in the background (B207).
            state.reconcile_field_indexes();
            tracing::info!(
                content_type = %type_name,
                field = %field_name,
                required = %required,
                "field updated"
            );
            // A constraint items already break is set all the same: say how
            // many, on the field's own form. Those items keep their values
            // and save while the value is left alone.
            if tightened
                && let Some(stored) = state.content_types().get(&type_name)
                && let Some(edited) = stored.fields.iter().find(|f| f.field_name == field_name)
            {
                match count_breaking(&state, &type_name, edited).await {
                    Ok(0) => {}
                    Ok(count) => {
                        flash::set(
                            &session,
                            flash::Level::Warning,
                            crate::i18n::UiMessage::new(
                                "{count} item already holds a value this field now refuses. It keeps its value, and still saves while the value is left as it is.",
                            )
                            .plural(
                                "{count} items already hold a value this field now refuses. They keep their values, and still save while the value is left as it is.",
                                count,
                            ),
                        )
                        .await;
                        return Redirect::to(&format!(
                            "/admin/structure/types/{type_name}/fields/{field_name}/edit"
                        ))
                        .into_response();
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "failed to count the items a new constraint refuses");
                    }
                }
            }
            // Saved, all but the rule, which waits for the check: its progress is there.
            if unique_changed
                && unique.is_some_and(|unique| unique.on)
                && UniqueCheck::find(state.db(), &type_name, &field_name)
                    .await
                    .is_ok_and(|check| check.is_some_and(|check| check.is_ours()))
            {
                flash::set(
                    &session,
                    flash::Level::Status,
                    "The field is saved. Its values are being checked before two items are kept from having the same one.",
                )
                .await;
                return Redirect::to(&format!(
                    "/admin/structure/types/{type_name}/fields/{field_name}/edit"
                ))
                .into_response();
            }
            Redirect::to(&format!("/admin/structure/types/{type_name}/fields")).into_response()
        }
        // What the type itself refuses, such as a change of one of the kernel's own
        // fields of a profile.
        Err(AddFieldError::Refused { problem }) => {
            render_field_edit(
                &state,
                &session,
                &user,
                &type_name,
                &field_name,
                Some(typed),
                &[ValidationError::form(problem)],
            )
            .await
        }
        Err(e) => {
            tracing::error!(error = %e, "failed to update field");
            render_server_error("Failed to update field.")
        }
    }
}

/// How many stored items of `type_name` hold a value in `field` that its
/// constraints, as now set, refuse: each judged as a new value would be
/// ([`crate::content::constraints::check`]), an empty one not counted. An item
/// counts once, for a value of its own or of a published translation that is
/// shown instead of it. The items of the request's site, whose type it is.
async fn count_breaking(
    state: &AppState,
    type_name: &str,
    field: &trovato_sdk::types::FieldDefinition,
) -> anyhow::Result<i64> {
    use tokio_stream::StreamExt;
    const VALUES: &str = "SELECT id, fields -> $2 FROM item \
           WHERE type = $1 AND jsonb_exists(fields, $2) AND tenant_id = $4 \
         UNION ALL SELECT i.id, t.fields -> $2 FROM item i \
           JOIN item t ON t.host_id = i.id AND t.kind = 8 AND t.status = 1 \
           WHERE i.type = $1 AND $3 AND jsonb_exists(t.fields, $2) AND i.tenant_id = $4";
    let each =
        crate::content::translation::Part::of(field) == crate::content::translation::Part::Whole;
    let query = sqlx::query_as::<_, (Uuid, serde_json::Value)>(VALUES)
        .bind(type_name)
        .bind(&field.field_name)
        .bind(each)
        .bind(crate::tenant_scope::write_tenant());
    let mut rows = query.fetch(state.db());
    let mut breaking = std::collections::HashSet::new();
    while let Some(row) = rows.next().await {
        let (item, value) = row?;
        let mut input = serde_json::Map::new();
        input.insert(field.field_name.clone(), value);
        let input = serde_json::Value::Object(input);
        if crate::content::constraints::check(field, None, &input)
            .iter()
            .any(|e| e.code != crate::content::constraints::REQUIRED)
        {
            breaking.insert(item);
        }
    }
    Ok(i64::try_from(breaking.len())?)
}

/// Whether `after`, a field's new `settings.constraints`, sets or changes a
/// constraint `before` did not have: only that can refuse a stored value, so
/// a save that only removes some reads no item. `unique` refuses none: its own
/// check looks at what is stored ([`UniqueCheck`]).
fn constraints_added(before: &serde_json::Value, after: &serde_json::Value) -> bool {
    after.as_object().is_some_and(|after| {
        after
            .iter()
            .any(|(key, value)| key != UNIQUE && before.get(key) != Some(value))
    })
}

/// Whether `after` refuses a title `before` let through: a title newly
/// required, a shortest length set or raised, a longest length set or
/// lowered, or a pattern set or changed. Loosening or removing one never is,
/// so it reads no item.
fn title_tightened(
    before: &crate::content::rules::TitleConstraints,
    after: &crate::content::rules::TitleConstraints,
) -> bool {
    (after.required && !before.required)
        || after
            .min_length
            .is_some_and(|min| before.min_length.is_none_or(|b| min > b))
        || after
            .max_length
            .is_some_and(|max| before.max_length.is_none_or(|b| max < b))
        || (after.pattern.is_some() && after.pattern != before.pattern)
}

/// How many stored items of `type_name` have a title `rules` (the title's
/// constraints) refuse, each judged as a new title would be
/// ([`crate::content::rules::check`]). An item counts once, for its own title
/// or that of a published translation. The items of the request's site.
async fn count_breaking_titles(
    state: &AppState,
    type_name: &str,
    rules: &crate::content::rules::TypeRules,
) -> anyhow::Result<i64> {
    use tokio_stream::StreamExt;
    // A translation without a title shows the original's.
    const TITLES: &str = "SELECT id, title FROM item WHERE type = $1 AND tenant_id = $2 \
         UNION ALL SELECT i.id, t.title FROM item i \
           JOIN item t ON t.host_id = i.id AND t.kind = 8 AND t.status = 1 \
           WHERE i.type = $1 AND i.tenant_id = $2 AND t.title <> ''";
    let query = sqlx::query_as::<_, (Uuid, String)>(TITLES)
        .bind(type_name)
        .bind(crate::tenant_scope::write_tenant());
    let empty = serde_json::Value::Object(serde_json::Map::new());
    let mut rows = query.fetch(state.db());
    let mut breaking = std::collections::HashSet::new();
    while let Some(row) = rows.next().await {
        let (item, title) = row?;
        let values = crate::content::rules::Values {
            title: &title,
            fields: &empty,
            status: None,
        };
        if !crate::content::rules::check(rules, &[], values, None).is_empty() {
            breaking.insert(item);
        }
    }
    Ok(i64::try_from(breaking.len())?)
}

/// Ask before deleting a field.
///
/// GET /admin/structure/types/{type}/fields/{field}/delete
async fn delete_field_form(
    State(state): State<AppState>,
    session: Session,
    Path((type_name, field_name)): Path<(String, String)>,
) -> Response {
    let user = match require_type_admin(&state, &session, Some(&type_name)).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    if is_kept(&state, &type_name, &field_name) {
        return render_not_found();
    }
    let Some(content_type) = state.content_types().get(&type_name) else {
        return render_not_found();
    };
    let Some(field) = content_type
        .fields
        .iter()
        .find(|f| f.field_name == field_name)
    else {
        return render_not_found();
    };
    let path = format!("/admin/structure/types/{type_name}/fields/{field_name}/delete");
    let form = crate::form::Form::new(FIELD_DELETE_FORM_ID)
        .action(path.clone())
        .element(
            "op",
            FormElement::submit("Delete")
                .attribute("class", "button--danger")
                .weight(10),
        );
    let form_html = match admin_form::render(&state, &session, &user, form, &[]).await {
        Ok(html) => html,
        Err(response) => return response,
    };
    let viewer = super::helpers::user_context_for(&state, &user).await;
    let mut context = tera::Context::new();
    context.insert("type_name", &type_name);
    context.insert("field", field);
    let limits = crate::content::field_limits::FieldLimits::from_settings(&field.settings);
    context.insert("limited", &(limits.view || limits.edit));
    context.insert("of_comments", &is_comment_type(&state, &type_name));
    context.insert("of_profiles", &(type_name == PROFILE_TYPE));
    context.insert("form", &form_html);
    context.insert("path", &path);
    render_admin_template(&state, &viewer, "admin/field-delete.html", context).await
}

/// Handle field deletion.
///
/// POST /admin/structure/types/{type}/fields/{field}/delete
async fn delete_field_submit(
    State(state): State<AppState>,
    session: Session,
    Path((type_name, field_name)): Path<(String, String)>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_type_admin(&state, &session, Some(&type_name)).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    if is_kept(&state, &type_name, &field_name) {
        return render_not_found();
    }

    let form_state = match admin_form::check(
        &state,
        &session,
        &user,
        &posted,
        FIELD_DELETE_FORM_ID,
        Vec::new(),
    )
    .await
    {
        Ok(form_state) => form_state,
        Err(Ok(errors)) => return super::admin_form::refused(&errors),
        Err(Err(response)) => return response,
    };

    let Some(_content_type) = state.content_types().get(&type_name) else {
        return render_not_found();
    };

    // Its field permissions go from the roles it concerned first (B531): a failed revoke
    // leaves the field in place, so a later field of the same name can never
    // inherit an old grant.
    if let Err(e) = state
        .roles()
        .revoke_field_permissions(&type_name, Some(&field_name))
        .await
    {
        tracing::error!(error = %e, "failed to revoke the field's permissions");
        return render_server_error("Failed to delete field.");
    }

    match state
        .content_types()
        .delete_field(&type_name, &field_name)
        .await
    {
        Ok(_) => {
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            tracing::info!(
                content_type = %type_name,
                field = %field_name,
                "field deleted"
            );
            // Drop the deleted field's index, if it had one (B207).
            state.reconcile_field_indexes();
            Redirect::to(&format!("/admin/structure/types/{type_name}/fields")).into_response()
        }
        Err(e) => {
            // A rule across fields still names the field: say so.
            if let Some(refused @ CreateContentTypeError::InvalidRules { .. }) =
                e.downcast_ref::<CreateContentTypeError>()
            {
                return render_error(&refused.to_string());
            }
            if let Some(busy) = e.downcast_ref::<crate::content::unique_check::Busy>() {
                return render_error(&busy.to_string());
            }
            tracing::error!(error = %e, "failed to delete field");
            render_server_error("Failed to delete field.")
        }
    }
}

// =============================================================================
// Search Configuration
// =============================================================================

/// The form id of the search switches form.
const SEARCH_SWITCHES_FORM_ID: &str = "search_switches_form";

/// The form id of the "Weight a field" form.
const SEARCH_WEIGHT_FORM_ID: &str = "search_weight_form";

/// The form id of the confirmation that removes a field's search weight.
const SEARCH_WEIGHT_DELETE_FORM_ID: &str = "search_weight_delete_form";

/// The form id of the confirmation that goes back to the shipped weights.
const SEARCH_WEIGHTS_RESTORE_FORM_ID: &str = "search_weights_restore_form";

/// The form id of the "Reindex content" form.
const SEARCH_REINDEX_FORM_ID: &str = "search_reindex_form";

/// The weights a field may be given (A is the title's): value and English
/// label, translated by the select template.
const SEARCH_WEIGHT_OPTIONS: &[(&str, &str)] = &[
    ("B", "B - High priority"),
    ("C", "C - Normal priority"),
    ("D", "D - Low priority"),
];

/// A content type's search switches as stored, defaults when it has none.
async fn stored_search_switches(state: &AppState, type_name: &str) -> SearchSwitches {
    match crate::models::ItemType::find_by_type(state.db(), type_name).await {
        Ok(Some(row)) => SearchSwitches::from_settings(&row.settings),
        Ok(None) => SearchSwitches::default(),
        Err(e) => {
            tracing::warn!(error = %e, content_type = %type_name, "failed to read search switches");
            SearchSwitches::default()
        }
    }
}

/// The two checkboxes, through the kernel's form pipeline.
fn search_switches_form(type_name: &str, switches: SearchSwitches) -> crate::form::Form {
    crate::form::Form::new(SEARCH_SWITCHES_FORM_ID)
        .action(format!("/admin/structure/types/{type_name}/search"))
        .element(
            "include",
            FormElement::checkbox()
                .title("Include this content type in search")
                .description(
                    "Unchecked, no item of this type is found by site search, in the browser \
                     index or on the server.",
                )
                .default_value(switches.include)
                .weight(0),
        )
        .element(
            "comments",
            FormElement::checkbox()
                .title("Include comments in search")
                .description(
                    "Unchecked, an item of this type is no longer found by words that appear \
                     only in its published comments.",
                )
                .default_value(switches.comments)
                .weight(1),
        )
        .element("op", FormElement::submit("Save search settings").weight(10))
}

/// The "Weight a field" form: one of the fields with no weight yet, and the
/// weight to give it, `weight` chosen.
fn search_weight_form(
    type_name: &str,
    unweighted: Vec<(String, String)>,
    field_name: &str,
    weight: &str,
) -> crate::form::Form {
    crate::form::Form::new(SEARCH_WEIGHT_FORM_ID)
        .action(format!("/admin/structure/types/{type_name}/search/add"))
        .element(
            "field_name",
            FormElement::select(unweighted)
                .data_options()
                .title("Field")
                .default_value(field_name.to_string())
                .required()
                .weight(0),
        )
        .element(
            "weight",
            FormElement::select(options(SEARCH_WEIGHT_OPTIONS))
                .title("Weight")
                .default_value(if weight.is_empty() { "C" } else { weight })
                .required()
                .weight(1),
        )
        .element("op", FormElement::submit("Set weight").weight(10))
}

/// Interface text for a form field's value: `source` translated into
/// `lang` with `args` filled, not escaped (the form template escapes it).
fn field_text(state: &AppState, lang: &str, source: &str, args: &[(&str, &str)]) -> String {
    let args: Vec<(String, String)> = args
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect();
    crate::i18n::translate(
        state.locale().map(|l| l.as_ref()),
        lang,
        &crate::i18n::Message::new(source),
        &args,
    )
}

/// The "Reindex content" form. It asks first (`?confirm`, see
/// `super::admin_confirm`), with the question and the button of the
/// confirmation page in its hidden fields, in the viewer's admin language.
fn search_reindex_form(
    state: &AppState,
    lang: &str,
    type_name: &str,
    type_label: &str,
) -> crate::form::Form {
    let args = [("type", type_label)];
    crate::form::Form::new(SEARCH_REINDEX_FORM_ID)
        .action(format!(
            "/admin/structure/types/{type_name}/search/reindex?confirm"
        ))
        .element(
            "_confirm",
            FormElement::hidden()
                .default_value(field_text(
                    state,
                    lang,
                    "This will update the search index for all {type} content. Continue?",
                    &args,
                ))
                .weight(0),
        )
        .element(
            "_confirm_label",
            FormElement::hidden()
                .default_value(field_text(state, lang, "Reindex all {type} content", &args))
                .weight(1),
        )
        .element(
            "op",
            FormElement::submit("Reindex all content")
                .attribute("class", "button--secondary")
                .weight(10),
        )
}

/// What the search settings page shows in its forms: the switches, and the
/// "Weight a field" form's choice, each with its errors.
struct SearchPageForms {
    switches: SearchSwitches,
    switch_errors: Vec<ValidationError>,
    weight_field: String,
    weight: String,
    weight_errors: Vec<ValidationError>,
}

impl SearchPageForms {
    /// The forms as stored: no choice made, no errors.
    fn stored(switches: SearchSwitches) -> Self {
        Self {
            switches,
            switch_errors: Vec::new(),
            weight_field: String::new(),
            weight: String::new(),
            weight_errors: Vec::new(),
        }
    }
}

/// [`require_type_admin`] for a page on how the items of `type_name` are searched, which
/// a comment type has none of: a comment is found by all it says alike, and as its
/// item, whose type has the switch and the boost. Nor have the site's profiles: no profile
/// is searched.
async fn require_search_admin(
    state: &AppState,
    session: &Session,
    type_name: &str,
) -> Result<crate::models::User, axum::response::Response> {
    if type_name == PROFILE_TYPE {
        return Err(render_not_found());
    }
    let user = require_type_admin(state, session, Some(type_name)).await?;
    if is_comment_type(state, type_name) {
        return Err(render_not_found());
    }
    Ok(user)
}

/// Manage search field configuration for a content type.
///
/// GET /admin/structure/types/{type}/search
async fn manage_search_config(
    State(state): State<AppState>,
    session: Session,
    Path(type_name): Path<String>,
) -> Response {
    let user = match require_search_admin(&state, &session, &type_name).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let switches = stored_search_switches(&state, &type_name).await;
    render_search_config(
        &state,
        &session,
        &user,
        &type_name,
        SearchPageForms::stored(switches),
    )
    .await
}

/// The search settings page, its forms showing `forms`.
async fn render_search_config(
    state: &AppState,
    session: &Session,
    user: &crate::models::User,
    type_name: &str,
    forms: SearchPageForms,
) -> Response {
    let Some(content_type) = state.content_types().get(type_name) else {
        return render_not_found();
    };

    let switches_form = match admin_form::render(
        state,
        session,
        user,
        search_switches_form(type_name, forms.switches),
        &forms.switch_errors,
    )
    .await
    {
        Ok(html) => html,
        Err(response) => return response,
    };

    // Get current search configs
    let search_configs = match state.search().list_field_configs(type_name).await {
        Ok(configs) => configs,
        Err(e) => {
            tracing::error!(error = %e, "failed to list search configs");
            vec![]
        }
    };

    let site = crate::tenant_scope::write_tenant();
    let own_weights = match weights::is_own(state.db(), site, type_name).await {
        Ok(own) => own,
        Err(e) => {
            tracing::error!(error = %e, "failed to look for the site's own search weights");
            false
        }
    };

    // Build a map of field_name -> weight for easy template access
    let config_map: std::collections::HashMap<String, char> = search_configs
        .iter()
        .map(|c| (c.field_name.clone(), c.weight))
        .collect();

    // Every text field is searched whether or not it has a weight here; the
    // page says so rather than calling it "not indexed".
    let text_fields: Vec<&str> = content_type
        .fields
        .iter()
        .filter(|f| crate::search::is_text_field(&f.field_type))
        .map(|f| f.field_name.as_str())
        .collect();

    // The weight form, when there are fields to weight.
    let weight_form = if content_type.fields.is_empty() {
        None
    } else {
        let unweighted: Vec<(String, String)> = content_type
            .fields
            .iter()
            .filter(|f| !config_map.contains_key(&f.field_name))
            .map(|f| (f.field_name.clone(), f.label.clone()))
            .collect();
        match admin_form::render(
            state,
            session,
            user,
            search_weight_form(type_name, unweighted, &forms.weight_field, &forms.weight),
            &forms.weight_errors,
        )
        .await
        {
            Ok(html) => Some(html),
            Err(response) => return response,
        }
    };

    let viewer = super::helpers::user_context_for(state, user).await;
    let path = format!("/admin/structure/types/{type_name}/search");
    let text = super::admin_nav::AdminText::for_page(state, &viewer, &path).await;
    let reindex_form = match admin_form::render(
        state,
        session,
        user,
        search_reindex_form(state, &text.lang, type_name, &content_type.label),
        &[],
    )
    .await
    {
        Ok(html) => html,
        Err(response) => return response,
    };

    let mut context = tera::Context::new();
    context.insert("content_type", &content_type);
    context.insert("fields", &content_type.fields);
    context.insert("search_configs", &config_map);
    context.insert("own_weights", &own_weights);
    context.insert("text_fields", &text_fields);
    context.insert("switches_form", &switches_form);
    context.insert("weight_form", &weight_form);
    context.insert("reindex_form", &reindex_form);
    context.insert("path", &path);

    render_admin_template(state, &viewer, "admin/search-config.html", context).await
}

/// Save a content type's two search switches.
///
/// POST /admin/structure/types/{type}/search
///
/// Stores them in the type's `settings` (merged, so nothing else there
/// changes), recomputes the type's full text vectors so `/search` follows at
/// once, and queues every item of the type for the Pagefind index, which the
/// next cron run updates.
async fn save_search_switches(
    State(state): State<AppState>,
    session: Session,
    Path(type_name): Path<String>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_search_admin(&state, &session, &type_name).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let Some(content_type) = state.content_types().get(&type_name) else {
        return render_not_found();
    };
    let wanted = SearchSwitches {
        include: posted.contains("include"),
        comments: posted.contains("comments"),
    };
    let form_state = match admin_form::check(
        &state,
        &session,
        &user,
        &posted,
        SEARCH_SWITCHES_FORM_ID,
        Vec::new(),
    )
    .await
    {
        Ok(form_state) => form_state,
        Err(Ok(errors)) => {
            let mut forms = SearchPageForms::stored(wanted);
            forms.switch_errors = errors;
            return render_search_config(&state, &session, &user, &type_name, forms).await;
        }
        Err(Err(response)) => return response,
    };

    let patch = serde_json::json!({ SearchSwitches::SETTINGS_KEY: wanted });
    if let Err(e) = state
        .content_types()
        .update(
            &type_name,
            &content_type.label,
            Some(content_type.description.as_str()),
            patch,
        )
        .await
    {
        tracing::error!(error = %e, content_type = %type_name, "failed to save search switches");
        return render_server_error("The search settings could not be saved.");
    }
    admin_form::submitted(&state, &user, &form_state, &posted).await;
    if let Err(e) = state.search().reindex_own_type(&type_name).await {
        tracing::error!(error = %e, content_type = %type_name, "failed to reindex after search switches");
    }
    // Every page of the type may change, or leave the index: queue them all.
    if let Err(e) = crate::search::index_queue::enqueue_type(
        state.db(),
        Some(crate::tenant_scope::write_tenant()),
        &type_name,
        "type_settings",
    )
    .await
    {
        tracing::error!(error = %e, content_type = %type_name, "failed to queue the type for the search index");
    }

    tracing::info!(
        log_type = "config",
        user_id = %user.id,
        content_type = %type_name,
        include = wanted.include,
        comments = wanted.comments,
        "search switches changed"
    );
    flash::set(
        &session,
        flash::Level::Status,
        "The search settings were saved. The search index is rebuilt at the next cron run.",
    )
    .await;
    Redirect::to(&format!("/admin/structure/types/{type_name}/search")).into_response()
}

/// Add or update a search field configuration.
///
/// POST /admin/structure/types/{type}/search/add
async fn add_search_config(
    State(state): State<AppState>,
    session: Session,
    Path(type_name): Path<String>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_search_admin(&state, &session, &type_name).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };

    let Some(content_type) = state.content_types().get(&type_name) else {
        return render_not_found();
    };

    let field_name = posted.get("field_name").unwrap_or_default().to_string();
    let weight_raw = posted.get("weight").unwrap_or_default().to_string();

    // Validate weight
    let weight = weight_raw.chars().next().unwrap_or('C');
    let mut errors = Vec::new();
    if !['A', 'B', 'C', 'D'].contains(&weight) {
        errors.push(ValidationError::field(
            "weight",
            "Invalid weight. Must be A, B, C, or D.",
        ));
    }
    if !content_type
        .fields
        .iter()
        .any(|f| f.field_name == field_name)
    {
        errors.push(ValidationError::field(
            "field_name",
            "This content type has no such field.",
        ));
    }

    let form_state = match admin_form::check(
        &state,
        &session,
        &user,
        &posted,
        SEARCH_WEIGHT_FORM_ID,
        errors,
    )
    .await
    {
        Ok(form_state) => form_state,
        Err(Ok(errors)) => {
            let switches = stored_search_switches(&state, &type_name).await;
            let mut forms = SearchPageForms::stored(switches);
            forms.weight_field = field_name;
            forms.weight = weight_raw;
            forms.weight_errors = errors;
            return render_search_config(&state, &session, &user, &type_name, forms).await;
        }
        Err(Err(response)) => return response,
    };

    // Configure the field
    match state
        .search()
        .configure_field(&type_name, &field_name, weight)
        .await
    {
        Ok(changed) => {
            if changed {
                let details = serde_json::json!({ "field": field_name, "weight": weight });
                record_weights(&state, &user, &type_name, details).await;
            }
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            tracing::info!(
                content_type = %type_name,
                field = %field_name,
                weight = %weight,
                "search field configured"
            );
            Redirect::to(&format!("/admin/structure/types/{type_name}/search")).into_response()
        }
        Err(e) => {
            tracing::error!(error = %e, "failed to configure search field");
            render_server_error("Failed to configure search field.")
        }
    }
}

/// Ask before removing a field's search weight.
///
/// GET /admin/structure/types/{type}/search/{field}/delete
async fn remove_search_config_form(
    State(state): State<AppState>,
    session: Session,
    Path((type_name, field_name)): Path<(String, String)>,
) -> Response {
    let user = match require_search_admin(&state, &session, &type_name).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let Some(content_type) = state.content_types().get(&type_name) else {
        return render_not_found();
    };
    let Some(field) = content_type
        .fields
        .iter()
        .find(|f| f.field_name == field_name)
    else {
        return render_not_found();
    };
    let path = format!("/admin/structure/types/{type_name}/search/{field_name}/delete");
    let form = crate::form::Form::new(SEARCH_WEIGHT_DELETE_FORM_ID)
        .action(path.clone())
        .element(
            "op",
            FormElement::submit("Remove weight")
                .attribute("class", "button--danger")
                .weight(10),
        );
    let form_html = match admin_form::render(&state, &session, &user, form, &[]).await {
        Ok(html) => html,
        Err(response) => return response,
    };
    let viewer = super::helpers::user_context_for(&state, &user).await;
    let mut context = tera::Context::new();
    context.insert("type_name", &type_name);
    context.insert("field", field);
    context.insert("form", &form_html);
    context.insert("path", &path);
    render_admin_template(&state, &viewer, "admin/search-weight-delete.html", context).await
}

/// Record a change of the site's search weights of `type_name` on its audit log.
async fn record_weights(
    state: &AppState,
    user: &crate::models::User,
    type_name: &str,
    details: serde_json::Value,
) {
    state
        .audit_trail()
        .record(
            "update",
            weights::AUDIT_ENTITY,
            type_name,
            Some(user.id),
            details,
        )
        .await;
}

/// Remove a search field configuration.
///
/// POST /admin/structure/types/{type}/search/{field}/delete
async fn remove_search_config(
    State(state): State<AppState>,
    session: Session,
    Path((type_name, field_name)): Path<(String, String)>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_search_admin(&state, &session, &type_name).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };

    let form_state = match admin_form::check(
        &state,
        &session,
        &user,
        &posted,
        SEARCH_WEIGHT_DELETE_FORM_ID,
        Vec::new(),
    )
    .await
    {
        Ok(form_state) => form_state,
        Err(Ok(errors)) => return super::admin_form::refused(&errors),
        Err(Err(response)) => return response,
    };

    let Some(_content_type) = state.content_types().get(&type_name) else {
        return render_not_found();
    };

    match state
        .search()
        .remove_field_config(&type_name, &field_name)
        .await
    {
        Ok(removed) => {
            if removed {
                let details =
                    serde_json::json!({ "field": field_name, "weight": weights::REMOVED });
                record_weights(&state, &user, &type_name, details).await;
            }
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            tracing::info!(
                content_type = %type_name,
                field = %field_name,
                "search field config removed"
            );
            Redirect::to(&format!("/admin/structure/types/{type_name}/search")).into_response()
        }
        Err(e) => {
            tracing::error!(error = %e, "failed to remove search field config");
            render_server_error("Failed to remove search field configuration.")
        }
    }
}

/// The address of the page that goes back to the shipped weights of
/// `type_name`.
fn weights_restore_path(type_name: &str) -> String {
    format!("/admin/structure/types/{type_name}/search/restore")
}

/// Ask before going back to the shipped search weights.
///
/// GET /admin/structure/types/{type}/search/restore
async fn restore_search_weights_form(
    State(state): State<AppState>,
    session: Session,
    Path(type_name): Path<String>,
) -> Response {
    let user = match require_search_admin(&state, &session, &type_name).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let Some(content_type) = state.content_types().get(&type_name) else {
        return render_not_found();
    };
    let shipped = match content_type_ops::weights_restored(&state, &type_name).await {
        Ok(Some(shipped)) => shipped,
        Ok(None) => return render_not_found(),
        Err(e) => {
            tracing::error!(error = %e, "failed to read the shipped search weights");
            return render_server_error("Failed to load the search weights.");
        }
    };
    let path = weights_restore_path(&type_name);
    let form = crate::form::Form::new(SEARCH_WEIGHTS_RESTORE_FORM_ID)
        .action(path.clone())
        .element(
            "op",
            FormElement::submit("Go back to the shipped weights")
                .attribute("class", "button--danger")
                .weight(10),
        );
    let form_html = match admin_form::render(&state, &session, &user, form, &[]).await {
        Ok(html) => html,
        Err(response) => return response,
    };
    let shipped: Vec<serde_json::Value> = shipped
        .into_iter()
        .map(|w| {
            let field = content_type
                .fields
                .iter()
                .find(|f| f.field_name == w.field_name);
            serde_json::json!({
                "label": field.map_or(w.field_name.as_str(), |f| f.label.as_str()),
                "weight": w.weight,
            })
        })
        .collect();
    let viewer = super::helpers::user_context_for(&state, &user).await;
    let mut context = tera::Context::new();
    context.insert("content_type", &content_type);
    context.insert("shipped", &shipped);
    context.insert("form", &form_html);
    context.insert("path", &path);
    render_admin_template(
        &state,
        &viewer,
        "admin/search-weights-restore.html",
        context,
    )
    .await
}

/// Go back to the shipped search weights, through the tool
/// [`SEARCH_WEIGHTS_RESTORE`](content_type_ops::SEARCH_WEIGHTS_RESTORE).
///
/// POST /admin/structure/types/{type}/search/restore
async fn restore_search_weights_submit(
    State(state): State<AppState>,
    session: Session,
    Path(type_name): Path<String>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_search_admin(&state, &session, &type_name).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let form_state = match admin_form::check(
        &state,
        &session,
        &user,
        &posted,
        SEARCH_WEIGHTS_RESTORE_FORM_ID,
        Vec::new(),
    )
    .await
    {
        Ok(form_state) => form_state,
        Err(Ok(errors)) => return super::admin_form::refused(&errors),
        Err(Err(response)) => return response,
    };
    match super::web_tool::run(
        &state,
        user.id,
        content_type_ops::SEARCH_WEIGHTS_RESTORE,
        serde_json::json!({ "content_type": type_name }),
    )
    .await
    {
        Ok(_) => {}
        Err(error @ crate::tools::ToolError::Internal) => {
            return super::web_tool::failure(&error, "The search weights could not be changed.");
        }
        Err(error) => {
            return super::web_tool::refusal(&error, "You cannot change these search weights.");
        }
    }
    admin_form::submitted(&state, &user, &form_state, &posted).await;
    flash::set(
        &session,
        flash::Level::Status,
        "This content type has its shipped search weights again.",
    )
    .await;
    Redirect::to(&format!("/admin/structure/types/{type_name}/search")).into_response()
}

/// Reindex all content of a specific type on the request's site.
///
/// POST /admin/structure/types/{type}/search/reindex
async fn reindex_content_type(
    State(state): State<AppState>,
    session: Session,
    Path(type_name): Path<String>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_search_admin(&state, &session, &type_name).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };

    let form_state = match admin_form::check(
        &state,
        &session,
        &user,
        &posted,
        SEARCH_REINDEX_FORM_ID,
        Vec::new(),
    )
    .await
    {
        Ok(form_state) => form_state,
        Err(Ok(errors)) => return super::admin_form::refused(&errors),
        Err(Err(response)) => return response,
    };

    let Some(_content_type) = state.content_types().get(&type_name) else {
        return render_not_found();
    };

    match state.search().reindex_own_type(&type_name).await {
        Ok(count) => {
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            tracing::info!(
                content_type = %type_name,
                count = %count,
                "content type reindexed"
            );
            Redirect::to(&format!("/admin/structure/types/{type_name}/search")).into_response()
        }
        Err(e) => {
            tracing::error!(error = %e, "failed to reindex content type");
            render_server_error("Failed to reindex content.")
        }
    }
}

// =============================================================================
// AJAX Handler
// =============================================================================

/// Handle AJAX add_field trigger for manage_fields forms.
///
/// The same submission as the form's own post (`add_field`), so it is checked
/// the same way: the caller has asked for [`type_admin::permission_here`], the state
/// must be this user's and a field form's, its content type must be one this
/// host administers ([`type_admin::administered_here`], a JSON 404 otherwise), plugins'
/// `tap_form_validate` may refuse it, and `tap_form_submit` hears of it once
/// the field is added.
pub(crate) async fn handle_ajax_add_field(
    state: &AppState,
    user: &crate::models::User,
    request: &crate::form::AjaxRequest,
    lang: &str,
) -> Response {
    use crate::form::{AjaxCommand, AjaxResponse};

    // The state this user's field screen saved, and the content type it is for.
    let Some(form_state) = state
        .forms()
        .recall(&request.form_build_id, user.id)
        .await
        .filter(|fs| fs.form_id.starts_with("manage_fields_"))
    else {
        return Json(AjaxResponse::new().alert("Form session expired. Please reload the page."))
            .into_response();
    };
    let type_name = form_state
        .form_id
        .strip_prefix("manage_fields_")
        .unwrap_or_default();
    // The state says who opened the form, not on which host.
    if !type_admin::administered_here(state, type_name).await {
        return crate::error::AppError::not_found("content type").into_response();
    }
    let values = crate::form::values_of_rendered(&request.values, &form_state.rendered_fields);
    let viewer = super::helpers::user_context_for(state, user).await;
    let tap_state = super::item_form::tap_state(state, &viewer);

    // Get field values from request
    let label = request
        .values
        .get("label")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    let name = request
        .values
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    let field_type = request
        .values
        .get("field_type")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    let category = request.values.get("category").and_then(|v| v.as_str());

    // Validate
    if label.is_empty() {
        return Json(AjaxResponse::new().alert("Label is required.")).into_response();
    }
    if name.is_empty() {
        return Json(AjaxResponse::new().alert("Machine name is required.")).into_response();
    }
    if !is_valid_machine_name(name) {
        return Json(AjaxResponse::new().alert(MACHINE_NAME_ERROR)).into_response();
    }
    if field_type.is_empty() {
        return Json(AjaxResponse::new().alert("Field type is required.")).into_response();
    }
    let refused = state
        .forms()
        .validate_values(&form_state, values.clone(), &tap_state)
        .await;
    if !refused.is_empty() {
        let message = refused
            .iter()
            .map(|e| e.message.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        return Json(AjaxResponse::new().alert(message)).into_response();
    }

    // Add the field
    match state
        .content_types()
        .add_field_in_category(type_name, name, label, field_type, category)
        .await
    {
        Ok(()) => {}
        // Same user-fixable refusals as the form post, same wording: the
        // registry owns the message.
        Err(
            e @ (AddFieldError::DuplicateFieldName { .. }
            | AddFieldError::UnknownFieldType { .. }
            | AddFieldError::CategoryRequired
            | AddFieldError::Refused { .. }
            | AddFieldError::UnknownCategory { .. }
            | AddFieldError::NameNotForComments { .. }
            | AddFieldError::TypeNotForComments { .. }),
        ) => {
            return Json(AjaxResponse::new().alert(e.to_string())).into_response();
        }
        Err(e) => {
            tracing::error!(error = %e, "failed to add field via AJAX");
            return Json(AjaxResponse::new().alert("Failed to add field.")).into_response();
        }
    }

    tracing::info!(content_type = %type_name, field = %name, "field added via AJAX");
    state
        .forms()
        .submitted_values(&form_state, values, None, &tap_state)
        .await;

    // The new row, as `admin/field-list.html` draws one, in the viewer's
    // admin language. Strings are stripped of i18n markers: this HTML never
    // passes through a template.
    if let Some(locale) = state.locale() {
        locale.ensure_loaded(lang).await;
    }
    let tr = |source: &str, context: &str| {
        crate::i18n::strip_markers(&crate::i18n::translate(
            state.locale().map(|l| l.as_ref()),
            lang,
            &crate::i18n::Message {
                context,
                ..crate::i18n::Message::new(source)
            },
            &[],
        ))
    };
    // The row's key in its ids, as the template's: the machine name, which
    // field names always are (`[a-z0-9_]`); never the label.
    let key = if !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
    {
        name.to_string()
    } else {
        "new".to_string()
    };
    // A profile's new field is the person's own until somebody opens it.
    let seen = if type_name == PROFILE_TYPE {
        let words = tr(seen_by(Visibility::Private), "");
        format!("<td>{}</td>", html_escape(&words))
    } else {
        String::new()
    };
    let row_html = format!(
        r#"<tr data-field="{name_esc}">
            <th scope="row"><span id="row-{key}">{label_esc}</span></th>
            <td><code>{name_esc}</code></td>
            <td>{type_esc}</td>
            <td>{no}</td>{seen}
            <td class="field-index" data-field-index="none">{not_indexed}</td>
            <td class="operations">
                <a id="act-edit-{key}" aria-labelledby="act-edit-{key} row-{key}" href="/admin/structure/types/{ct_esc}/fields/{name_esc}/edit">{edit}</a>
            </td>
        </tr>"#,
        name_esc = html_escape(name),
        label_esc = html_escape(label),
        type_esc = html_escape(field_type),
        ct_esc = html_escape(type_name),
        no = html_escape(&tr("No", "")),
        not_indexed = html_escape(&tr("Not indexed", "")),
        edit = html_escape(&tr("Edit", "row action")),
    );

    // Return AJAX response to append row and reset form
    Json(
        AjaxResponse::new()
            .append("#fields-tbody", row_html)
            .invoke("Trovato.resetAddFieldForm", serde_json::json!({}))
            .command(AjaxCommand::Remove {
                selector: "#no-fields-message".to_string(),
            }),
    )
    .into_response()
}

// =============================================================================
// Router
// =============================================================================

/// Build the content type admin router.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/admin/structure/types", get(list_content_types))
        .route(
            "/admin/structure/types/add",
            get(add_content_type_form).post(add_content_type_submit.erased()),
        )
        .route(
            "/admin/structure/types/{type}/edit",
            get(edit_content_type_form).post(edit_content_type_submit.erased()),
        )
        .route(
            "/admin/structure/types/{type}/restore",
            get(restore_type_form).post(restore_type_submit),
        )
        .route("/admin/structure/types/{type}/fields", get(manage_fields))
        .route("/admin/structure/types/{type}/fields/add", post(add_field))
        .route(
            "/admin/structure/types/{type}/fields/{field}/edit",
            get(edit_field_form).post(edit_field_submit.erased()),
        )
        .route(
            "/admin/structure/types/{type}/fields/{field}/edit/check-again",
            post(super::admin_unique_check::check_again),
        )
        .route(
            "/admin/structure/types/{type}/fields/{field}/edit/check-cancel",
            post(super::admin_unique_check::check_cancel),
        )
        .route(
            "/admin/structure/types/{type}/fields/{field}/delete",
            get(delete_field_form).post(delete_field_submit.erased()),
        )
        .route(
            "/admin/structure/types/{type}/search",
            get(manage_search_config).post(save_search_switches.erased()),
        )
        .route(
            "/admin/structure/types/{type}/search/add",
            post(add_search_config),
        )
        .route(
            "/admin/structure/types/{type}/search/{field}/delete",
            get(remove_search_config_form).post(remove_search_config.erased()),
        )
        .route(
            "/admin/structure/types/{type}/search/restore",
            get(restore_search_weights_form).post(restore_search_weights_submit),
        )
        .route(
            "/admin/structure/types/{type}/search/reindex",
            post(reindex_content_type),
        )
}

#[cfg(test)]
mod page_layout_choice_tests {
    use super::*;

    /// Only a constraint set or changed, on a field or on the title, makes a
    /// save count the stored items it refuses; removing or loosening one
    /// reads no item.
    #[test]
    fn only_a_tighter_constraint_counts_the_items_it_refuses() {
        use serde_json::json;
        let before = json!({ "max_length": 5, "pattern": "[a-z]+" });
        assert!(!constraints_added(&before, &json!({ "max_length": 5 })));
        assert!(!constraints_added(&before, &json!({})));
        assert!(constraints_added(&before, &json!({ "max_length": 4 })));
        assert!(constraints_added(&json!(null), &json!({ "min": 1 })));

        let title = |required, min_length, max_length, pattern: Option<&str>| {
            crate::content::rules::TitleConstraints {
                required,
                min_length,
                max_length,
                pattern: pattern.map(str::to_string),
            }
        };
        let set = title(false, Some(2), Some(40), Some("[A-Z].*"));
        assert!(!title_tightened(&set, &title(false, None, None, None)));
        assert!(!title_tightened(
            &set,
            &title(false, Some(1), Some(50), Some("[A-Z].*"))
        ));
        assert!(title_tightened(
            &set,
            &title(true, Some(2), Some(40), Some("[A-Z].*"))
        ));
        assert!(title_tightened(
            &set,
            &title(false, Some(3), Some(40), Some("[A-Z].*"))
        ));
        assert!(title_tightened(
            &set,
            &title(false, Some(2), Some(30), Some("[A-Z].*"))
        ));
        assert!(title_tightened(
            &set,
            &title(false, Some(2), Some(40), Some("[a-z].*"))
        ));
    }

    /// A failed read of the stored type shows a server error, never a form
    /// built from no settings, whose save would empty the type's rules.
    #[test]
    fn a_failed_read_of_the_type_shows_an_error_and_no_form() {
        assert!(
            stored_for_form(Err(anyhow::anyhow!("connection lost"))).is_none(),
            "a form from a failed read"
        );
        assert!(matches!(stored_for_form(Ok(None)), Some(None)));
    }

    #[test]
    fn page_layout_choice_follows_the_plugin() {
        for enabled in [false, true] {
            let form = field_add_form(
                "page",
                &FieldFormData::default(),
                vec![],
                &Default::default(),
                enabled,
                false,
            );
            let crate::form::ElementType::Select { options, .. } =
                &form.elements["field_type"].element_type
            else {
                panic!("field type selector");
            };
            assert_eq!(
                options
                    .iter()
                    .any(|(key, label)| key == "page_builder"
                        && label == "Page layout (page builder)"),
                enabled
            );
        }
    }
}
