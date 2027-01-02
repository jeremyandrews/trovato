//! A hosted site's own settings screen (BG146): `/admin/config/site` on the
//! site's own host.
//!
//! The address is the network's settings page everywhere else
//! ([`super::admin_config`], which sends a request on a site's own host
//! here). This one is for holders of `administer site settings`, which the
//! seeded `owner` role has, and shows the settings that are the site's: name,
//! slogan, email address, front page, privacy notice and `llms.txt` text.
//! Nothing of the network's settings is on it, and a posted field it does not
//! have is ignored.
//!
//! It saves through the tool `site_settings_save`. Only the fields the owner
//! changed are sent: the values a form was drawn with wait in its saved
//! state, so an inherited value left alone is never stored as the site's
//! own, not even when the network's changed while the form was open.

use std::collections::HashMap;

use axum::response::{IntoResponse, Redirect, Response};
use serde::{Deserialize, Serialize};
use tower_sessions::Session;
use uuid::Uuid;

use crate::content::submission::PostedForm;
use crate::form::{Form, FormElement, ValidationError};
use crate::i18n::UiMessage;
use crate::models::User;
use crate::services::site_settings::{self, ADMINISTER_SITE_SETTINGS, Changes, SiteSettings};
use crate::state::AppState;
use crate::tools::site_settings_ops::SITE_SETTINGS_SAVE;

use super::admin_config::PATH;
use super::admin_form;
use super::admin_nav::AdminText;
use super::helpers::{render_admin_template, render_server_error, require_permission};
use super::{flash, web_tool};

/// The form id.
const FORM_ID: &str = "site_own_settings_form";

/// Where a form's saved state keeps the values it was drawn with.
const SHOWN: &str = "shown";

/// The text of each field, as the form shows it or as it was posted.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Values {
    site_name: String,
    site_slogan: String,
    site_mail: String,
    front_page: String,
    llms_txt: String,
    // A form drawn before these fields existed kept no value for them.
    #[serde(default)]
    privacy_notice: String,
    #[serde(default)]
    privacy_notice_version: String,
}

impl Values {
    fn of(settings: &SiteSettings) -> Self {
        Self {
            site_name: settings.site_name.value.clone(),
            site_slogan: settings.site_slogan.value.clone(),
            site_mail: settings.site_mail.value.clone(),
            front_page: settings.front_page.clone(),
            llms_txt: settings.llms_txt.clone(),
            privacy_notice: settings.privacy_notice.clone(),
            privacy_notice_version: settings.privacy_notice_version.clone(),
        }
    }

    /// The fields as `posted`; one that was not posted is as it was `shown`.
    fn posted(posted: &PostedForm, shown: &Self) -> Self {
        let text = |name: &str, shown: &str| posted.get(name).unwrap_or(shown).to_string();
        Self {
            site_name: text("site_name", &shown.site_name),
            site_slogan: text("site_slogan", &shown.site_slogan),
            site_mail: text("site_mail", &shown.site_mail),
            front_page: text("front_page", &shown.front_page),
            llms_txt: text("llms_txt", &shown.llms_txt),
            privacy_notice: text("privacy_notice", &shown.privacy_notice),
            privacy_notice_version: text("privacy_notice_version", &shown.privacy_notice_version),
        }
    }

    /// What the owner changed: each field that differs from what was `shown`
    /// by more than the white space and line ends a browser may change.
    fn changes_from(&self, shown: &Self) -> Changes {
        let changed = |now: &str, then: &str| {
            let plain = |text: &str| text.replace("\r\n", "\n").trim().to_string();
            (plain(now) != plain(then)).then(|| Some(now.to_string()))
        };
        Changes {
            site_name: changed(&self.site_name, &shown.site_name),
            site_slogan: changed(&self.site_slogan, &shown.site_slogan),
            site_mail: changed(&self.site_mail, &shown.site_mail),
            front_page: changed(&self.front_page, &shown.front_page),
            llms_txt: changed(&self.llms_txt, &shown.llms_txt),
            privacy_notice: changed(&self.privacy_notice, &shown.privacy_notice),
            privacy_notice_version: changed(
                &self.privacy_notice_version,
                &shown.privacy_notice_version,
            ),
        }
    }
}

/// The form showing `values`. A setting still inherited in `settings` says
/// so in its description.
fn form(settings: &SiteSettings, values: &Values) -> Form {
    let described = |inherited: bool, from_network: &'static str, own: &'static str| {
        if inherited { from_network } else { own }
    };
    Form::new(FORM_ID)
        .action(PATH)
        .element(
            "general",
            FormElement::fieldset()
                .title("General")
                .weight(0)
                .child(
                    "site_name",
                    FormElement::textfield()
                        .title("Site name")
                        .description(described(
                            settings.site_name.inherited,
                            "Inherited from the network. This site follows the network's name until you change it here.",
                            "Shown on every page, in page titles and as the sender's name on the site's mail.",
                        ))
                        .default_value(values.site_name.clone())
                        .required()
                        .weight(0),
                )
                .child(
                    "site_slogan",
                    FormElement::textfield()
                        .title("Site slogan")
                        .description(described(
                            settings.site_slogan.inherited,
                            "Inherited from the network. This site follows the network's slogan until you change it here.",
                            "A short line some themes show beside the site name. Leave empty for none.",
                        ))
                        .default_value(values.site_slogan.clone())
                        .weight(1),
                )
                .child(
                    "site_mail",
                    FormElement::input("email")
                        .title("Email address for replies")
                        .description(described(
                            settings.site_mail.inherited,
                            "Inherited from the network. Replies to mail this site sends go to this address. It is not the From address, which belongs to the network. Change it to receive the replies yourself.",
                            "Replies to mail this site sends go to this address. It is not the From address, which belongs to the network. Leave empty to use the network's address.",
                        ))
                        .default_value(values.site_mail.clone())
                        .attribute("autocomplete", "email")
                        .attribute("spellcheck", "false")
                        .weight(2),
                ),
        )
        .element(
            "front",
            FormElement::fieldset()
                .title("Front page")
                .weight(1)
                .child(
                    "front_page",
                    FormElement::textfield()
                        .title("Default front page")
                        .description(
                            "Any path on this site that a visitor can open (for example /blog). The front page shows exactly what that path shows. Leave empty for the promoted items listing.",
                        )
                        .default_value(values.front_page.clone())
                        .placeholder("/")
                        .attribute("spellcheck", "false")
                        .weight(0),
                ),
        )
        .element(
            "privacy",
            notice_fieldset(
                described(
                    settings.privacy_notice.is_empty(),
                    "This site has no privacy notice. A site that takes registrations, comments or messages should have one. Write it as a page here and give its path (for example /privacy), or give the address of one elsewhere, beginning with https://. Every page then links it.",
                    "A path on this site (for example /privacy) or an address beginning with https://. Every page, the registration form and the comment form link it. Leave empty for no link.",
                ),
                &values.privacy_notice,
                &values.privacy_notice_version,
            )
            .weight(2),
        )
        .element(
            "ai",
            FormElement::fieldset()
                .title("Text for AI assistants")
                .weight(3)
                .child(
                    "llms_txt",
                    FormElement::textarea(8)
                        .title("llms.txt")
                        .description(
                            "Served as plain text at /llms.txt, where AI assistants look for a short guide to a site. Leave empty for none.",
                        )
                        .default_value(values.llms_txt.clone())
                        .attribute("spellcheck", "false")
                        .weight(0),
                ),
        )
        .element("op", FormElement::submit("Save settings").weight(10))
}

/// The "Privacy" fieldset, on this form and on the network's: where the
/// site's notice is, as `described`, and the label of its present text.
pub(super) fn notice_fieldset(described: &'static str, notice: &str, version: &str) -> FormElement {
    FormElement::fieldset()
        .title("Privacy")
        .child(
            "privacy_notice",
            FormElement::textfield()
                .title("Privacy notice")
                .description(described)
                .default_value(notice)
                .placeholder("/privacy")
                .attribute("spellcheck", "false")
                .weight(0),
        )
        .child(
            "privacy_notice_version",
            FormElement::textfield()
                .title("Label of the notice's text")
                .description(
                    "A short name for the text as it is now, such as January 2027. Change it each time you change what the notice says, so the time of the change is kept. At most 64 characters. Visitors do not see it.",
                )
                .default_value(version)
                .weight(1),
        )
}

/// Draw the page with `values` in the fields. `shown` is what the next
/// submission is compared with.
async fn render_page(
    state: &AppState,
    session: &Session,
    user: &User,
    settings: &SiteSettings,
    values: &Values,
    shown: &Values,
    errors: &[ValidationError],
) -> Response {
    let viewer = super::helpers::user_context_for(state, user).await;
    let text = AdminText::for_page(state, &viewer, PATH).await;
    let extra = match serde_json::to_value(shown) {
        Ok(shown) => HashMap::from([(SHOWN.to_string(), shown)]),
        Err(e) => {
            tracing::error!(error = %e, "failed to keep the values a form shows");
            return render_server_error("The form could not be displayed.");
        }
    };
    let form = form(settings, values);
    let form = match admin_form::build_with(state, session, &viewer, form, extra).await {
        Ok(form) => form,
        Err(response) => return response,
    };
    let html = match text.scope(|| state.theme().render_form_with_errors(&form, errors)) {
        Ok(html) => html,
        Err(e) => {
            tracing::error!(error = %e, "failed to render the site's settings form");
            return render_server_error("The form could not be displayed.");
        }
    };
    let mut context = tera::Context::new();
    context.insert("site_form", &html);
    context.insert("path", PATH);
    render_admin_template(state, &viewer, "admin/config/site-own.html", context).await
}

async fn load(state: &AppState, site: Uuid) -> Result<SiteSettings, Response> {
    site_settings::read(state.db(), site).await.map_err(|e| {
        tracing::error!(error = %e, "failed to read a site's settings");
        render_server_error("Failed to load site settings.")
    })
}

/// GET /admin/config/site on `site`'s own host.
pub(super) async fn show(state: &AppState, session: &Session, site: Uuid) -> Response {
    let user = match require_permission(state, session, ADMINISTER_SITE_SETTINGS).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let settings = match load(state, site).await {
        Ok(settings) => settings,
        Err(response) => return response,
    };
    let values = Values::of(&settings);
    render_page(state, session, &user, &settings, &values, &values, &[]).await
}

/// POST /admin/config/site on `site`'s own host.
pub(super) async fn submit(
    state: &AppState,
    session: &Session,
    site: Uuid,
    posted: &PostedForm,
) -> Response {
    let user = match require_permission(state, session, ADMINISTER_SITE_SETTINGS).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let settings = match load(state, site).await {
        Ok(settings) => settings,
        Err(response) => return response,
    };
    // What this form was drawn with; what is stored now, for a form whose
    // state has expired, which `check` refuses below.
    let shown = state
        .forms()
        .recall(posted.get("_form_build_id").unwrap_or_default(), user.id)
        .await
        .and_then(|mut form| form.extra.remove(SHOWN))
        .and_then(|shown| serde_json::from_value(shown).ok())
        .unwrap_or_else(|| Values::of(&settings));
    let values = Values::posted(posted, &shown);
    let changes = values.changes_from(&shown);

    // The tool checks again and decides; asked here first so every problem
    // is shown at its field, in the owner's language.
    let locale = state.locale().map(|l| &**l);
    let viewer = super::helpers::user_context_for(state, &user).await;
    let text = AdminText::for_page(state, &viewer, PATH).await;
    let problems = site_settings::problems(state, site, &changes)
        .await
        .into_iter()
        .map(|p| ValidationError::field(p.field, p.message.text(locale, &text.lang)))
        .collect();
    let form_state = match admin_form::check(state, session, &user, posted, FORM_ID, problems).await
    {
        Ok(form_state) => form_state,
        Err(Ok(errors)) => {
            return render_page(state, session, &user, &settings, &values, &shown, &errors).await;
        }
        Err(Err(response)) => return response,
    };

    let input = match serde_json::to_value(&changes) {
        Ok(input) => input,
        Err(e) => {
            tracing::error!(error = %e, "failed to write a settings change as JSON");
            return render_server_error("Failed to save site settings.");
        }
    };
    if let Err(error) = web_tool::run(state, user.id, SITE_SETTINGS_SAVE, input).await {
        if let Some(errors) = web_tool::form_errors(&error) {
            return render_page(state, session, &user, &settings, &values, &shown, &errors).await;
        }
        return web_tool::failure(&error, "Failed to save site settings.");
    }
    admin_form::submitted(state, &user, &form_state, posted).await;
    flash::set(
        session,
        flash::Level::Status,
        UiMessage::new("Settings saved successfully."),
    )
    .await;
    Redirect::to(PATH).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn values(name: &str, llms: &str) -> Values {
        Values {
            site_name: name.to_string(),
            llms_txt: llms.to_string(),
            ..Values::default()
        }
    }

    /// Only what the owner typed differently is a change: not the line ends
    /// and last line break a browser changes.
    #[test]
    fn a_field_left_alone_is_no_change() {
        let shown = values("Name", "# A\n> b\n");
        assert_eq!(
            values("Name", "# A\r\n> b").changes_from(&shown),
            Changes::default()
        );
        let changes = values("Other", "").changes_from(&shown);
        assert_eq!(changes.site_name, Some(Some("Other".to_string())));
        assert_eq!(changes.llms_txt, Some(Some(String::new())));
        assert_eq!(changes.site_slogan, None);
    }

    /// A field the browser did not send is not a cleared one.
    #[test]
    fn a_field_not_posted_is_as_it_was_shown() {
        let shown = values("Name", "text\n");
        let posted = PostedForm(vec![("site_name".to_string(), "New".to_string())]);
        assert_eq!(Values::posted(&posted, &shown), values("New", "text\n"));
    }
}
