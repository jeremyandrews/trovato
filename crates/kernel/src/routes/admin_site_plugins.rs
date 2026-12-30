//! A site's own plugin screen (BG68): `/admin/config/plugins`.
//!
//! On a site's own host, a member holding `administer site plugins` (the
//! seeded `owner` role does) lists the catalogue plugins the site is offered
//! and turns the optional ones on and off. A plugin the network requires is
//! shown as on and locked, with its reason; a plugin the network keeps to
//! itself or assigns by hand is not listed at all, so a site learns nothing
//! about it, and a crafted post naming one gets the same refusal as a name no
//! plugin has.
//!
//! The change itself is [`site_plugins::set_by_member`], which decides under
//! the plugin's policy lock: a policy the operator changed after the page was
//! drawn refuses that plugin with a message. Turning a plugin off asks first
//! on the confirmation page ([`super::admin_confirm`]) and says what the site
//! loses. The page exists on a site's own host in `host` mode only: on the
//! network host and on a single site every route answers the not found page.
//! See `docs/design/hosted-tenancy.md`, "Plugins per site".

use crate::routes::routing::{get, post};
use axum::extract::State;
use axum::response::{IntoResponse, Redirect, Response};
use axum::{Form, Router};
use serde::Serialize;
use tower_sessions::Session;

use crate::content::submission::PostedForm;
use crate::form::FormElement;
use crate::models::User;
use crate::plugin::site_plugins::{self, ADMINISTER_SITE_PLUGINS, MemberRefusal};
use crate::state::AppState;

use super::admin_form;
use super::flash;
use super::helpers::{render_admin_template, render_not_found, render_server_error};

/// The page.
pub const PATH: &str = "/admin/config/plugins";
/// The form every switch button of the page belongs to.
const FORM_ID: &str = "site_plugins_form";

/// What turning a plugin off asks, before it does anything.
const OFF_QUESTION: &str = "Turn this plugin off for this site? Its pages and tiles on this site stop working. Its data stays, and turning it on again brings it back.";
/// The button on the confirmation page.
const OFF_LABEL: &str = "Turn off";

/// The routes. Every one answers the not found page off a site's own host.
pub fn router() -> Router<AppState> {
    Router::new()
        .route(PATH, get(show))
        .route("/admin/config/plugins/on", post(turn_on))
        .route("/admin/config/plugins/off", post(turn_off))
}

/// The member who may switch the site's plugins, or the refusal: the not
/// found page off a site's own host, whoever asks, and the usual sign in or
/// permission refusal on it.
async fn member(state: &AppState, session: &Session) -> Result<User, Response> {
    if crate::tenant_scope::site_host_tenant().is_none() {
        return Err(render_not_found());
    }
    super::helpers::require_permission(state, session, ADMINISTER_SITE_PLUGINS).await
}

/// One plugin as the page draws it.
#[derive(Debug, Serialize)]
struct Row {
    /// The machine name, for the form.
    name: String,
    /// Its plain name.
    label: String,
    /// What it does, in the plugin's own words; empty when it says none.
    description: String,
    /// Whether it runs on this site.
    enabled: bool,
    /// Whether the site may switch it.
    switchable: bool,
    /// Whether it loaded on this server.
    loaded: bool,
}

/// A plugin's plain name: its machine name without the network's prefix,
/// read as words.
fn plain_name(machine: &str) -> String {
    let words = machine
        .strip_prefix("trovato_")
        .unwrap_or(machine)
        .replace('_', " ");
    let mut chars = words.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => words,
    }
}

/// The plugins a site can turn on: enabled network wide, without the ones that
/// did not load, which run nowhere. One that is on stays switchable off.
fn catalogue(state: &AppState, turning_on: bool) -> std::collections::HashSet<String> {
    let mut plugins = state.network_enabled_plugins();
    plugins.retain(|plugin| !(turning_on && state.plugin_did_not_load(plugin)));
    plugins
}

fn rows(state: &AppState, site: uuid::Uuid) -> Vec<Row> {
    let loaded = state.plugin_runtime().plugins();
    site_plugins::offered_to(site, &catalogue(state, false))
        .into_iter()
        .filter(|offered| offered.enabled || !state.plugin_did_not_load(&offered.plugin))
        .map(|offered| Row {
            loaded: !state.plugin_did_not_load(&offered.plugin),
            label: plain_name(&offered.plugin),
            description: loaded
                .get(&offered.plugin)
                .map(|plugin| plugin.info.description.clone())
                .unwrap_or_default(),
            name: offered.plugin,
            enabled: offered.enabled,
            switchable: offered.switchable,
        })
        .collect()
}

async fn render_page(state: &AppState, session: &Session, user: &User) -> Response {
    let Some(site) = crate::tenant_scope::site_host_tenant() else {
        return render_not_found();
    };
    let viewer = super::helpers::user_context_for(state, user).await;
    let text = super::admin_nav::AdminText::for_page(state, &viewer, PATH).await;
    // The question and the button the confirmation page shows, said in the
    // viewer's language; the page asks only when a plugin is turned off.
    let form = crate::form::Form::new(FORM_ID)
        .action(PATH)
        .element(
            "_confirm",
            FormElement::hidden().default_value(text.plain(OFF_QUESTION, &[])),
        )
        .element(
            "_confirm_label",
            FormElement::hidden().default_value(text.plain(OFF_LABEL, &[])),
        );
    let form_html = match admin_form::render_in(state, session, &viewer, &text, form, &[]).await {
        Ok(html) => html,
        Err(response) => return response,
    };
    let mut context = tera::Context::new();
    context.insert("plugins", &rows(state, site));
    context.insert("actions_form", &form_html);
    context.insert("actions_form_id", FORM_ID);
    context.insert("path", PATH);
    render_admin_template(state, &viewer, "admin/site-plugins.html", context).await
}

/// GET /admin/config/plugins
async fn show(State(state): State<AppState>, session: Session) -> Response {
    let user = match member(&state, &session).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    render_page(&state, &session, &user).await
}

/// POST /admin/config/plugins/on
async fn turn_on(
    State(state): State<AppState>,
    session: Session,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    switch(&state, &session, pairs, true).await
}

/// POST /admin/config/plugins/off: reached directly, or from the
/// confirmation page the form sends it to first.
async fn turn_off(
    State(state): State<AppState>,
    session: Session,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    switch(&state, &session, pairs, false).await
}

/// The sentence for a refusal, as plain words: the same for every plugin the
/// site is not offered, and for one that does not exist.
fn refusal_message(refusal: &MemberRefusal) -> &'static str {
    match refusal {
        MemberRefusal::NotOffered | MemberRefusal::NotOnASite => {
            "That plugin is not offered to this site, or is not any more. Nothing was changed."
        }
        MemberRefusal::Required => {
            "That plugin is required on every site, so it stays on. Nothing was changed."
        }
        MemberRefusal::Denied => "You may not change this site's plugins.",
        MemberRefusal::Failed => "The change could not be saved. Nothing was changed.",
    }
}

/// Switch the plugin the form names on or off, then show the page again.
async fn switch(
    state: &AppState,
    session: &Session,
    pairs: Vec<(String, String)>,
    enabled: bool,
) -> Response {
    let user = match member(state, session).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let posted = PostedForm(pairs);
    let form_state =
        match admin_form::check(state, session, &user, &posted, FORM_ID, Vec::new()).await {
            Ok(form_state) => form_state,
            Err(Ok(errors)) => return admin_form::refused(&errors),
            Err(Err(response)) => return response,
        };
    let plugin = posted.get("plugin").unwrap_or_default().to_string();
    let viewer = super::helpers::user_context_for(state, &user).await;
    // The one per site switch (`plugin::lifecycle`): it stores the change
    // and calls the plugin's tap_enable or tap_disable on this site.
    let result = crate::plugin::lifecycle::switch_by_member(
        state,
        &viewer,
        &catalogue(state, enabled),
        &plugin,
        enabled,
    )
    .await;
    match result {
        Ok(outcome) => {
            tracing::info!(
                log_type = "config", user_id = %user.id, plugin = %plugin, enabled,
                "site plugin switched by a member"
            );
            admin_form::submitted(state, &user, &form_state, &posted).await;
            let message = if enabled {
                "The plugin is on for this site."
            } else {
                "The plugin is off for this site."
            };
            flash::set(session, flash::Level::Status, message).await;
            for warning in outcome.warnings {
                let message = if enabled {
                    crate::i18n::UiMessage::new(
                        "The plugin reported a problem turning on: {reason}",
                    )
                } else {
                    crate::i18n::UiMessage::new(
                        "The plugin reported a problem turning off: {reason}",
                    )
                };
                flash::set(
                    session,
                    flash::Level::Warning,
                    message.arg("reason", warning),
                )
                .await;
            }
        }
        Err(Ok(reason)) => {
            flash::set(
                session,
                flash::Level::Error,
                crate::i18n::UiMessage::new("The plugin could not be turned on: {reason}")
                    .arg("reason", reason),
            )
            .await;
        }
        Err(Err(MemberRefusal::Denied)) => {
            return super::helpers::render_forbidden(refusal_message(&MemberRefusal::Denied));
        }
        Err(Err(MemberRefusal::Failed)) => {
            tracing::error!(plugin = %plugin, "failed to store a site's plugin switch");
            return render_server_error(refusal_message(&MemberRefusal::Failed));
        }
        Err(Err(refusal)) => {
            flash::set(session, flash::Level::Error, refusal_message(&refusal)).await;
        }
    }
    Redirect::to(PATH).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plugin_is_named_in_plain_words() {
        assert_eq!(plain_name("trovato_comments"), "Comments");
        assert_eq!(plain_name("trovato_audit_log"), "Audit log");
        assert_eq!(plain_name("probe"), "Probe");
        assert_eq!(plain_name(""), "");
    }

    #[test]
    fn every_refusal_has_a_sentence_that_names_no_plugin() {
        let all = [
            MemberRefusal::NotOnASite,
            MemberRefusal::Denied,
            MemberRefusal::NotOffered,
            MemberRefusal::Required,
            MemberRefusal::Failed,
        ];
        for refusal in &all {
            assert!(refusal_message(refusal).ends_with('.'), "{refusal:?}");
        }
        assert_eq!(
            refusal_message(&MemberRefusal::NotOffered),
            refusal_message(&MemberRefusal::NotOnASite)
        );
    }
}
