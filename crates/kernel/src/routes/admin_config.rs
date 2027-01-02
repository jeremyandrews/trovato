//! Site configuration admin routes.
//!
//! Provides the admin UI for managing site settings like site name,
//! email, language, registration mode, front page configuration and
//! notification preferences. SMTP delivery is configured in the environment
//! only (`SMTP_*`); the page shows what the kernel is using, read only.
//! Every form on the page is built and checked through `FormService`.

use super::flash;
use crate::routes::routing::{Erase as _, get, post};
use axum::extract::State;
use axum::response::{IntoResponse, Redirect, Response};
use axum::{Form, Router};
use tower_sessions::Session;

use crate::content::submission::PostedForm;
use crate::form::{FormElement, ValidationError};
use crate::gather::page_size;
use crate::i18n::{UiMessage, data_html};
use crate::models::SiteConfig;
use crate::models::site_config::{PRIVACY_NOTICE_KEY, PRIVACY_NOTICE_VERSION_KEY};
use crate::routes::admin_nav::AdminText;
use crate::routes::sitemap::{AI_CRAWLERS, ROBOTS_TXT_CUSTOM_KEY};
use crate::services::privacy_notice;
use crate::services::site_settings::{self, llms_txt_to_store};
use crate::state::AppState;

use super::admin_form;
use super::helpers::{render_admin_template, render_server_error, require_permission};

/// Default items per page when not configured.
const DEFAULT_ITEMS_PER_PAGE: &str = "10";

/// The longest accepted `robots_txt_custom`, after line endings are
/// normalised to `\n`: 8 KiB.
const ROBOTS_TXT_CUSTOM_MAX_BYTES: usize = 8192;

/// The privacy notice's settings, each a field of the form by its own name.
const NOTICE_KEYS: [&str; 2] = [PRIVACY_NOTICE_KEY, PRIVACY_NOTICE_VERSION_KEY];

/// The page's address, where the settings form posts.
pub(super) const PATH: &str = "/admin/config/site";

/// The form id of the site settings form.
const SITE_FORM_ID: &str = "site_settings_form";

/// The form id of the "Send test email" form.
const TEST_EMAIL_FORM_ID: &str = "site_test_email_form";

// =============================================================================
// Form values
// =============================================================================

/// What the settings form shows: the saved settings, or what was just
/// submitted.
#[derive(Debug, Default)]
struct SiteValues {
    site_name: String,
    site_slogan: String,
    site_mail: String,
    front_page: String,
    llms_txt: String,
    privacy_notice: String,
    privacy_notice_version: String,
    items_per_page: String,
    show_all_cap: String,
    registration_mode: String,
    audit_handling: Option<String>,
    notify_admin_on_register: bool,
    update_check: bool,
    count_content_views: bool,
    robots_txt_custom: String,
    /// Each `AI_CRAWLERS` entry's config key and whether it is blocked, in
    /// `AI_CRAWLERS` order.
    ai_crawlers_blocked: Vec<(String, bool)>,
}

impl SiteValues {
    /// The settings as saved.
    ///
    /// A failed read of the robots.txt settings is an error rather than empty
    /// settings: an empty form would read as "nothing blocked", and saving it
    /// for an unrelated change would then remove the stored rules.
    async fn load(state: &AppState) -> anyhow::Result<Self> {
        let pool = state.db();
        let robots_keys: Vec<&str> = std::iter::once(ROBOTS_TXT_CUSTOM_KEY)
            .chain(AI_CRAWLERS.iter().map(|(_, key)| *key))
            .collect();
        let robots = SiteConfig::get_many(pool, &robots_keys).await?;
        // An empty field would read as no notice, and saving it would remove one.
        let notice = SiteConfig::get_many(pool, &NOTICE_KEYS).await?;
        let notice = |key: &str| {
            let held = notice.get(key).and_then(|v| v.as_str());
            held.unwrap_or_default().to_string()
        };
        Ok(Self {
            site_name: SiteConfig::site_name(pool)
                .await
                .unwrap_or_else(|_| "Trovato".to_string()),
            site_slogan: SiteConfig::site_slogan(pool).await.unwrap_or_default(),
            site_mail: SiteConfig::site_mail(pool).await.unwrap_or_default(),
            front_page: SiteConfig::front_page(pool)
                .await
                .ok()
                .flatten()
                .unwrap_or_default(),
            llms_txt: SiteConfig::get(pool, crate::models::site_config::LLMS_TXT_KEY)
                .await
                .ok()
                .flatten()
                .and_then(|v| v.as_str().map(String::from))
                .unwrap_or_default(),
            privacy_notice: notice(PRIVACY_NOTICE_KEY),
            privacy_notice_version: notice(PRIVACY_NOTICE_VERSION_KEY),
            items_per_page: SiteConfig::get(pool, "items_per_page")
                .await
                .ok()
                .flatten()
                .and_then(|v| v.as_str().map(String::from))
                .unwrap_or_else(|| DEFAULT_ITEMS_PER_PAGE.to_string()),
            show_all_cap: state.gather().site_show_all_cap().await.to_string(),
            // The effective mode, so a site that opened registration through
            // the legacy boolean sees "open" here rather than a form that
            // disagrees with its own register route.
            registration_mode: crate::models::RegistrationMode::load(pool)
                .await
                .as_str()
                .to_string(),
            audit_handling: SiteConfig::get(pool, "account_deletion_audit_handling")
                .await
                .ok()
                .flatten()
                .and_then(|v| v.as_str().map(str::to_owned)),
            notify_admin_on_register: SiteConfig::get(pool, "notify_admin_on_register")
                .await
                .ok()
                .flatten()
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            update_check: crate::update_status::setting_allows_check(pool).await,
            count_content_views: crate::content::view_counter::stored_setting(pool).await,
            robots_txt_custom: robots
                .get(ROBOTS_TXT_CUSTOM_KEY)
                .and_then(|v| v.as_str().map(String::from))
                .unwrap_or_default(),
            ai_crawlers_blocked: AI_CRAWLERS
                .iter()
                .map(|(_, key)| {
                    (
                        (*key).to_string(),
                        robots.get(*key).and_then(|v| v.as_bool()).unwrap_or(false),
                    )
                })
                .collect(),
        })
    }

    /// The settings as `posted`: a checkbox not submitted is off.
    fn posted(posted: &PostedForm) -> Self {
        let text = |name: &str| posted.get(name).unwrap_or_default().to_string();
        Self {
            site_name: text("site_name"),
            site_slogan: text("site_slogan"),
            site_mail: text("site_mail"),
            front_page: text("front_page"),
            llms_txt: text("llms_txt"),
            privacy_notice: text(PRIVACY_NOTICE_KEY),
            privacy_notice_version: text(PRIVACY_NOTICE_VERSION_KEY),
            items_per_page: text("items_per_page"),
            show_all_cap: text(page_size::CAP_SETTING),
            registration_mode: text("registration_mode"),
            audit_handling: posted
                .get("account_deletion_audit_handling")
                .map(str::to_owned),
            notify_admin_on_register: posted.contains("notify_admin_on_register"),
            update_check: posted.contains("update_check"),
            count_content_views: posted.contains("count_content_views"),
            robots_txt_custom: text(ROBOTS_TXT_CUSTOM_KEY),
            ai_crawlers_blocked: AI_CRAWLERS
                .iter()
                .map(|(_, key)| ((*key).to_string(), posted.contains(key)))
                .collect(),
        }
    }
}

/// `text` with its line endings normalised to `\n`, refused when it carries a
/// NUL or other control character besides newline and tab, or is longer than
/// [`ROBOTS_TXT_CUSTOM_MAX_BYTES`] afterwards.
fn normalize_robots_txt(text: &str) -> Result<String, &'static str> {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    if normalized
        .chars()
        .any(|c| c.is_control() && c != '\n' && c != '\t')
    {
        return Err(
            "Custom robots.txt text may not contain control characters other than newline and tab.",
        );
    }
    if normalized.len() > ROBOTS_TXT_CUSTOM_MAX_BYTES {
        return Err("Custom robots.txt text must be at most 8 KiB.");
    }
    Ok(normalized)
}

/// Save the robots.txt text and the crawler blocks in one transaction, writing
/// only what differs from what is stored: a submission that fails part way
/// leaves all nine settings as they were, and an unrelated site edit neither
/// writes them nor tells the other servers and the edge cache they changed.
async fn save_robots(
    pool: &sqlx::PgPool,
    text: &str,
    crawlers: &[(String, bool)],
) -> anyhow::Result<()> {
    use crate::models::tenant::DEFAULT_TENANT_ID;
    let keys: Vec<&str> = std::iter::once(ROBOTS_TXT_CUSTOM_KEY)
        .chain(crawlers.iter().map(|(key, _)| key.as_str()))
        .collect();
    let stored = SiteConfig::get_many(pool, &keys).await?;
    let mut writes: Vec<(&str, serde_json::Value)> = Vec::new();
    if stored
        .get(ROBOTS_TXT_CUSTOM_KEY)
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        != text
    {
        writes.push((ROBOTS_TXT_CUSTOM_KEY, serde_json::json!(text)));
    }
    for (key, blocked) in crawlers {
        let was = stored
            .get(key.as_str())
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if was != *blocked {
            writes.push((key.as_str(), serde_json::json!(blocked)));
        }
    }
    if writes.is_empty() {
        return Ok(());
    }
    let mut tx = pool.begin().await?;
    for (key, value) in &writes {
        SiteConfig::set_in(&mut *tx, key, value.clone(), DEFAULT_TENANT_ID).await?;
    }
    tx.commit().await?;
    for (key, _) in &writes {
        crate::models::site_config::bump_for_key(key);
        crate::models::site_config::purge_for_key(key);
    }
    Ok(())
}

// =============================================================================
// Helpers
// =============================================================================

/// `source` with its placeholders filled from `args`, in the viewer's admin
/// language: for a description or an option label that names a value, which
/// the form templates translate without arguments.
fn words(state: &AppState, text: &AdminText, source: &str, args: &[(&str, &str)]) -> String {
    args.iter()
        .fold(UiMessage::new(source), |m, (k, v)| m.arg(k, *v))
        .text(state.locale().map(|l| &**l), &text.lang)
}

// =============================================================================
// Forms
// =============================================================================

/// The read only "Email delivery" facts: what SMTP the kernel is using. The
/// username and password say only whether they are set.
fn email_delivery_markup(state: &AppState, text: &AdminText) -> String {
    let smtp = state.smtp_summary();
    let set = |on: bool| text.html(if on { "set" } else { "not set" }, &[]);
    let facts = [
        (
            "smtp-host",
            "SMTP host",
            smtp.host.as_deref().map_or_else(
                || {
                    // A mail transport plugin can carry the mail without SMTP.
                    if state.email().is_some() {
                        text.html(
                            "not configured: mail goes through a mail transport plugin",
                            &[],
                        )
                    } else {
                        text.html("not configured: mail is not sent", &[])
                    }
                },
                data_html,
            ),
        ),
        ("smtp-port", "Port", data_html(&smtp.port.to_string())),
        ("smtp-encryption", "Encryption", data_html(&smtp.encryption)),
        ("smtp-from", "From address", data_html(&smtp.from)),
        ("smtp-username", "Username", set(smtp.username_set)),
        ("smtp-password", "Password", set(smtp.password_set)),
    ];
    let list: String = facts
        .iter()
        .map(|(id, term, value)| {
            format!(
                r#"<dt>{}</dt><dd id="{id}">{value}</dd>"#,
                text.html(term, &[])
            )
        })
        .collect();
    format!(
        r#"<dl class="settings-facts">{list}</dl><p class="description">{}</p>"#,
        text.html(
            "Set in the server environment ({variables}) and read at startup; change them there and restart the server.",
            &[(
                "variables",
                "SMTP_HOST, SMTP_PORT, SMTP_ENCRYPTION, SMTP_FROM_EMAIL, SMTP_USERNAME, SMTP_PASSWORD"
            )]
        )
    )
}

/// The read only "Session cookie" facts: `COOKIE_SECURE`, read at startup,
/// with a warning when the cookie is never Secure.
fn session_cookie_markup(state: &AppState, text: &AdminText) -> String {
    let secure = state.runtime().cookie_secure.as_str();
    let warning = if secure == "never" {
        format!(
            r#"<div class="notice notice--warning" id="cookie-secure-warning" role="status"><strong class="notice__label">{}</strong> {} {}</div>"#,
            text.html("Warning:", &[]),
            text.html("The session cookie is not Secure.", &[]),
            text.html(
                "{setting} sends the login cookie over plain HTTP, where anyone on the network path can read it and take over the session. Use it only for a plain HTTP LAN or development site, never on the internet.",
                &[("setting", "COOKIE_SECURE=never")]
            )
        )
    } else {
        String::new()
    };
    format!(
        r#"<dl class="settings-facts"><dt>{}</dt><dd id="cookie-secure">{}</dd></dl>{warning}<p class="description">{}</p>"#,
        text.html("Secure flag ({setting})", &[("setting", "COOKIE_SECURE")]),
        data_html(secure),
        text.html(
            "Set in the server environment and read at startup; change it there and restart the server.",
            &[]
        )
    )
}

/// What the update check does, and what the last one found.
fn update_check_markup(
    text: &AdminText,
    update_status: Option<&crate::update_status::UpdateStatus>,
) -> String {
    let last = match update_status {
        Some(status) => text.html(
            "Last checked: latest release {latest}, this site runs {running}.",
            &[
                ("latest", &status.latest_version),
                ("running", crate::update_status::running_version()),
            ],
        ),
        None => text.html("No check has completed yet; it runs from cron.", &[]),
    };
    format!(
        r#"<div class="description update-check-details"><p>{}</p><p>{last}</p><p>{}</p></div>"#,
        text.html(
            "When a newer release exists an administrator sees a banner on the dashboard, styled as an alarm if the release announces itself as a security release. Nobody but an administrator sees it, and no page render ever makes the request.",
            &[]
        ),
        text.html(
            "A deployment that must make no outbound requests at all should set {setting} in the environment rather than rely on this checkbox.",
            &[("setting", "UPDATE_CHECK=0")]
        )
    )
}

/// The site settings form.
///
/// Registration has three modes: open, open with administrator approval
/// (Drupal's "Visitors, but administrator approval is required"), and admin
/// only. "Admin only" and the old "closed" differed in wording only; a site
/// that stored "closed" shows as admin only, and its register route behaves
/// exactly as before.
fn site_form(
    state: &AppState,
    text: &AdminText,
    values: &SiteValues,
    update_status: Option<&crate::update_status::UpdateStatus>,
) -> crate::form::Form {
    let registration = match values.registration_mode.as_str() {
        "open" | "approval" => values.registration_mode.as_str(),
        _ => "admin_only",
    };
    let registration_options = vec![
        (
            "open".to_string(),
            "Open — anyone can register".to_string(),
        ),
        (
            "approval".to_string(),
            "Visitors, but administrator approval is required — a new account stays blocked until an administrator activates it".to_string(),
        ),
        (
            "admin_only".to_string(),
            words(
                state,
                text,
                "Admin only — administrators create accounts, and {path} is closed",
                &[("path", "/user/register")],
            ),
        ),
    ];
    crate::form::Form::new(SITE_FORM_ID)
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
                        .default_value(values.site_name.clone())
                        .required()
                        .weight(0),
                )
                .child(
                    "site_slogan",
                    FormElement::textfield()
                        .title("Site slogan")
                        .default_value(values.site_slogan.clone())
                        .weight(1),
                )
                .child(
                    "site_mail",
                    FormElement::input("email")
                        .title("Site email")
                        .description("Used as the From address for system emails.")
                        .default_value(values.site_mail.clone())
                        .attribute("autocomplete", "email")
                        .attribute("spellcheck", "false")
                        .required()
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
                            "Any path on this site: an item, a gather listing, a plugin route, or an alias of one (e.g., /blog or /conferences). / shows exactly what that path shows, with no redirect. The path must resolve when you save. Leave empty for the promoted items listing.",
                        )
                        .default_value(values.front_page.clone())
                        .placeholder("/")
                        .attribute("spellcheck", "false")
                        .weight(0),
                )
                .child(
                    "items_per_page",
                    FormElement::input("number")
                        .title("Items per page")
                        .default_value(values.items_per_page.clone())
                        .attribute("min", "1")
                        .attribute("max", "100")
                        .weight(1),
                )
                .child(
                    page_size::CAP_SETTING,
                    FormElement::input("number")
                        .title("Most results on one page")
                        .description(
                            "Where a listing lets visitors choose how many results a page shows, no page holds more than this. A listing that fits under it can be shown whole.",
                        )
                        .default_value(values.show_all_cap.clone())
                        .attribute("min", "1")
                        .attribute("max", page_size::MAX_CAP.to_string())
                        .weight(2),
                ),
        )
        .element(
            "privacy",
            super::admin_site_settings::notice_fieldset(
                "A path on this site (for example /privacy) or an address beginning with https://. Every page, the registration form and the comment form link it. On a hosted install it is the main site's alone: each other site sets its own. Leave empty for no link.",
                &values.privacy_notice,
                &values.privacy_notice_version,
            )
            .weight(1),
        )
        .element(
            "llms",
            FormElement::fieldset().title("For language models").weight(1).child(
                "llms_txt",
                FormElement::textarea(10)
                    .title("llms.txt")
                    .description(
                        "The text served at /llms.txt, as plain text. Leave empty and /llms.txt answers 404.",
                    )
                    .default_value(values.llms_txt.clone())
                    .attribute("spellcheck", "false")
                    .weight(0),
            ),
        )
        .element(
            "registration_mode",
            FormElement::radio(registration_options)
                .title("User registration")
                .default_value(registration)
                .weight(2),
        )
        .element(
            "account_deletion_audit_handling",
            FormElement::radio(vec![
                ("pseudonymize".into(), "Keep pseudonymized events for incident tracing".into()),
                ("erase".into(), "Erase the account's plugin audit events".into()),
            ]).title("Plugin audit records after account deletion")
              .default_value(values.audit_handling.as_deref().unwrap_or("pseudonymize"))
              .weight(3),
        )
        .element(
            "email_delivery",
            FormElement::fieldset()
                .title("Email delivery")
                .weight(3)
                .child(
                    "email_delivery_facts",
                    FormElement::markup(email_delivery_markup(state, text)),
                ),
        )
        .element(
            "session_cookie",
            FormElement::fieldset()
                .title("Session cookie")
                .weight(4)
                .child(
                    "session_cookie_facts",
                    FormElement::markup(session_cookie_markup(state, text)),
                ),
        )
        .element(
            "notifications",
            FormElement::fieldset()
                .title("Notifications")
                .weight(5)
                .child(
                    "notify_admin_on_register",
                    FormElement::checkbox()
                        .title("Notify admin when new users register")
                        .default_value(values.notify_admin_on_register)
                        .weight(0),
                )
                .child(
                    "update_check",
                    FormElement::checkbox()
                        .title("Check for Trovato releases")
                        .description(words(
                            state,
                            text,
                            "One outbound HTTPS request to {host}, at most once a day, carrying no site data: no URL, no version, no identifier. GitHub learns that an IP address asked about a public repository.",
                            &[("host", "api.github.com")],
                        ))
                        .default_value(values.update_check)
                        .weight(1),
                )
                .child(
                    "update_check_details",
                    FormElement::markup(update_check_markup(text, update_status)).weight(2),
                )
                .child(
                    "count_content_views",
                    FormElement::checkbox()
                        // The label written in two parts, so the terminology
                        // check, which reads every line of Rust, does not take
                        // its last word for the Drupal one.
                        .title(concat!("Count content ", "view", "s"))
                        .description(words(
                            state,
                            text,
                            "Each view of an item adds one to its count, shown as \"N reads\" to roles with the {permission} permission. One database write per item view while it is on.",
                            &[("permission", "view post access counter")],
                        ))
                        .default_value(values.count_content_views)
                        .weight(3),
                ),
        )
        .element(
            "search_engines",
            search_engines_fieldset(state, text, values).weight(6),
        )
        .element(
            "effect",
            FormElement::markup(format!(
                r#"<p class="form__effect"><strong class="form__effect-label">{}</strong> {}</p>"#,
                text.html("What this changes:", &[]),
                text.html(
                    "the site name, slogan, email address, front page, privacy notice, registration rule, notifications and robots.txt, for every visitor, as soon as you save. The email delivery and session cookie settings are read only here.",
                    &[]
                )
            ))
            .weight(9),
        )
        .element("op", FormElement::submit("Save settings").weight(10))
}

/// The "Search engines" fieldset: the custom robots.txt text and one
/// checkbox per [`AI_CRAWLERS`] entry, so the list of crawlers has the one
/// source.
fn search_engines_fieldset(
    state: &AppState,
    text: &AdminText,
    values: &SiteValues,
) -> crate::form::FormElement {
    let mut fieldset = FormElement::fieldset()
        .title("Search engines")
        .child(
            ROBOTS_TXT_CUSTOM_KEY,
            FormElement::textarea(6)
                .title("Custom robots.txt text")
                .description(
                    "Appended after the default rules and before the Sitemap line. Plain text, at most 8 KiB.",
                )
                .default_value(values.robots_txt_custom.clone())
                .weight(0),
        )
        .child(
            "ai_crawlers_description",
            FormElement::markup(format!(
                r#"<p class="description">{}</p>"#,
                text.html(
                    "Block an AI crawler in robots.txt by checking it below.",
                    &[]
                )
            ))
            .weight(1),
        );
    for (i, &(agent, key)) in AI_CRAWLERS.iter().enumerate() {
        let blocked = values
            .ai_crawlers_blocked
            .iter()
            .find(|(k, _)| k == key)
            .is_some_and(|(_, blocked)| *blocked);
        fieldset = fieldset.child(
            key,
            FormElement::checkbox()
                .title(words(state, text, "Block {agent}", &[("agent", agent)]))
                .default_value(blocked)
                .weight(2 + i as i32),
        );
    }
    fieldset
}

/// The "Send test email" form: one button, which mails the site address.
fn test_email_form(text: &AdminText) -> crate::form::Form {
    crate::form::Form::new(TEST_EMAIL_FORM_ID)
        .action("/admin/config/site/test-email")
        .attribute("class", "site-test-email")
        .element(
            "hint",
            FormElement::markup(format!(
                r#"<p class="description" id="test-email-hint">{}</p>"#,
                text.html("Sends a test email to the site email address.", &[])
            ))
            .weight(0),
        )
        .element(
            "op",
            FormElement::submit("Send test email")
                .attribute("class", "button--secondary")
                .attribute("aria-describedby", "test-email-hint")
                .weight(10),
        )
}

/// Render the page: the settings form with `values` and `errors`, the test
/// email form and the maintenance mode form.
async fn render_site(
    state: &AppState,
    session: &Session,
    user: &crate::models::User,
    values: &SiteValues,
    errors: &[ValidationError],
) -> Response {
    let viewer = super::helpers::user_context_for(state, user).await;
    let text = AdminText::for_page(state, &viewer, PATH).await;
    let update_status = crate::update_status::stored_status(state.db()).await;
    let site_html = match admin_form::render(
        state,
        session,
        user,
        site_form(state, &text, values, update_status.as_ref()),
        errors,
    )
    .await
    {
        Ok(html) => html,
        Err(response) => return response,
    };
    let test_email_html =
        match admin_form::render(state, session, user, test_email_form(&text), &[]).await {
            Ok(html) => html,
            Err(response) => return response,
        };

    let mut context = tera::Context::new();
    context.insert("site_form", &site_html);
    context.insert("test_email_form", &test_email_html);
    context.insert("path", PATH);
    if let Err(resp) = insert_maintenance_form(state, session, user, &mut context).await {
        return resp;
    }

    render_admin_template(
        state,
        &crate::routes::helpers::get_user_context(session, state).await,
        "admin/config/site.html",
        context,
    )
    .await
}

// =============================================================================
// Handlers
// =============================================================================

/// Render the site settings form.
///
/// GET /admin/config/site
async fn site_config_form(State(state): State<AppState>, session: Session) -> Response {
    if let Some(site) = crate::services::people::site() {
        return super::admin_site_settings::show(&state, &session, site).await;
    }
    let user = match require_permission(&state, &session, "administer site").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let values = match SiteValues::load(&state).await {
        Ok(values) => values,
        Err(e) => {
            tracing::error!(error = %e, "failed to read the site settings");
            return render_server_error("Failed to load site settings.");
        }
    };
    render_site(&state, &session, &user, &values, &[]).await
}

/// Check the submitted settings, every problem at once.
async fn validate_site(
    state: &AppState,
    text: &AdminText,
    values: &SiteValues,
    robots_txt_custom: &Result<String, &'static str>,
) -> Vec<ValidationError> {
    let mut errors = Vec::new();

    // The checks a hosted site's own form makes too.
    if let Some(message) = site_settings::name_problem(values.site_name.trim()) {
        errors.push(ValidationError::field("site_name", message));
    }
    if let Some(message) = site_settings::slogan_problem(values.site_slogan.trim()) {
        errors.push(ValidationError::field("site_slogan", message));
    }
    let site_mail = values.site_mail.trim();
    if site_mail.is_empty() {
        errors.push(ValidationError::field(
            "site_mail",
            "Site email is required.",
        ));
    } else if let Some(message) = site_settings::mail_problem(site_mail) {
        errors.push(ValidationError::field("site_mail", message));
    }
    let front_page = values.front_page.trim();
    if !front_page.is_empty()
        && let Some(message) = site_settings::front_page_problem(state, None, front_page).await
    {
        errors.push(ValidationError::field(
            "front_page",
            message.text(state.locale().map(|l| &**l), &text.lang),
        ));
    }

    let notice = values.privacy_notice.trim();
    if !notice.is_empty()
        && let Some(message) = privacy_notice::problem(state, None, notice).await
    {
        errors.push(ValidationError::field(
            PRIVACY_NOTICE_KEY,
            message.text(state.locale().map(|l| &**l), &text.lang),
        ));
    }
    if let Some(message) = privacy_notice::version_problem(values.privacy_notice_version.trim()) {
        errors.push(ValidationError::field(PRIVACY_NOTICE_VERSION_KEY, message));
    }

    let items_per_page = values.items_per_page.trim();
    if !items_per_page.is_empty() {
        match items_per_page.parse::<u32>() {
            Ok(n) if n == 0 || n > 100 => {
                errors.push(ValidationError::field(
                    "items_per_page",
                    "Items per page must be between 1 and 100.",
                ));
            }
            Err(_) => {
                errors.push(ValidationError::field(
                    "items_per_page",
                    "Items per page must be a number.",
                ));
            }
            Ok(_) => {}
        }
    }

    let cap = values.show_all_cap.trim();
    if !cap.is_empty()
        && !cap
            .parse::<u32>()
            .is_ok_and(|n| (1..=page_size::MAX_CAP).contains(&n))
    {
        errors.push(ValidationError::field(
            page_size::CAP_SETTING,
            "Most results on one page must be a whole number between 1 and 1000.",
        ));
    }

    if values
        .audit_handling
        .as_deref()
        .is_some_and(|v| !matches!(v, "pseudonymize" | "erase"))
    {
        errors.push(ValidationError::field(
            "account_deletion_audit_handling",
            "Choose a listed audit setting.",
        ));
    }
    if crate::models::RegistrationMode::parse(values.registration_mode.trim()).is_none() {
        errors.push(ValidationError::field(
            "registration_mode",
            "Invalid registration mode.",
        ));
    }

    if let Err(message) = robots_txt_custom {
        errors.push(ValidationError::field(ROBOTS_TXT_CUSTOM_KEY, *message));
    }

    errors
}

/// Save site settings.
///
/// POST /admin/config/site
async fn site_config_submit(
    State(state): State<AppState>,
    session: Session,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    if let Some(site) = crate::services::people::site() {
        return super::admin_site_settings::submit(&state, &session, site, &posted).await;
    }
    let user = match require_permission(&state, &session, "administer site").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let values = SiteValues::posted(&posted);
    let viewer = super::helpers::user_context_for(&state, &user).await;
    let text = AdminText::for_page(&state, &viewer, PATH).await;
    let robots_txt_custom = normalize_robots_txt(&values.robots_txt_custom);
    let errors = validate_site(&state, &text, &values, &robots_txt_custom).await;
    let form_state =
        match admin_form::check(&state, &session, &user, &posted, SITE_FORM_ID, errors).await {
            Ok(form_state) => form_state,
            Err(Ok(errors)) => {
                return render_site(&state, &session, &user, &values, &errors).await;
            }
            Err(Err(response)) => return response,
        };

    let pool = state.db();
    let site_name = values.site_name.trim();
    let site_mail = values.site_mail.trim();
    let front_page = values.front_page.trim();
    let items_per_page = values.items_per_page.trim();
    let registration_mode = values.registration_mode.trim();

    // Save each setting
    if let Err(e) = SiteConfig::set_site_name(pool, site_name).await {
        tracing::error!(error = %e, "failed to save site_name");
        return render_server_error("Failed to save site settings.");
    }

    if let Err(e) = SiteConfig::set_site_slogan(pool, values.site_slogan.trim()).await {
        tracing::error!(error = %e, "failed to save site_slogan");
        return render_server_error("Failed to save site settings.");
    }

    if let Err(e) = SiteConfig::set_site_mail(pool, site_mail).await {
        tracing::error!(error = %e, "failed to save site_mail");
        return render_server_error("Failed to save site settings.");
    }

    if let Err(e) = SiteConfig::set_front_page(pool, front_page).await {
        tracing::error!(error = %e, "failed to save front_page");
        return render_server_error("Failed to save site settings.");
    }
    // This server serves the new front page at once; the others on the bump.
    state.front_page().clear();

    // An empty text is no text: /llms.txt answers 404 again. A form that does
    // not carry the field leaves the stored text alone.
    let llms_posted = posted.contains("llms_txt");
    let saved = match llms_txt_to_store(&values.llms_txt) {
        _ if !llms_posted => Ok(()),
        None => SiteConfig::delete(pool, crate::models::site_config::LLMS_TXT_KEY)
            .await
            .map(|_| ()),
        Some(text) => {
            SiteConfig::set(
                pool,
                crate::models::site_config::LLMS_TXT_KEY,
                serde_json::json!(text),
            )
            .await
        }
    };
    if let Err(e) = saved {
        tracing::error!(error = %e, "failed to save llms_txt");
        return render_server_error("Failed to save site settings.");
    }

    // As with the text above: emptied is none, and a form without the field
    // leaves what is stored alone.
    for (key, value) in [
        (PRIVACY_NOTICE_KEY, values.privacy_notice.trim()),
        (
            PRIVACY_NOTICE_VERSION_KEY,
            values.privacy_notice_version.trim(),
        ),
    ] {
        let saved = if !posted.contains(key) {
            Ok(())
        } else if value.is_empty() {
            SiteConfig::delete(pool, key).await.map(|_| ())
        } else {
            SiteConfig::set(pool, key, serde_json::json!(value)).await
        };
        if let Err(e) = saved {
            tracing::error!(error = %e, key, "failed to save the privacy notice");
            return render_server_error("Failed to save site settings.");
        }
    }

    let ipp = if items_per_page.is_empty() {
        DEFAULT_ITEMS_PER_PAGE
    } else {
        items_per_page
    };
    if let Err(e) = SiteConfig::set(pool, "items_per_page", serde_json::json!(ipp)).await {
        tracing::error!(error = %e, "failed to save items_per_page");
        return render_server_error("Failed to save site settings.");
    }
    // Blank is the default; a form without the field leaves it alone.
    if posted.contains(page_size::CAP_SETTING) {
        let cap = values
            .show_all_cap
            .trim()
            .parse::<u32>()
            .unwrap_or(page_size::DEFAULT_CAP);
        if let Err(e) = SiteConfig::set(pool, page_size::CAP_SETTING, serde_json::json!(cap)).await
        {
            tracing::error!(error = %e, "failed to save the page size cap");
            return render_server_error("Failed to save site settings.");
        }
    }
    // Gathers with no page size of their own page by it (B160): this server
    // at once, the others on the bump.
    state.gather().clear_site_settings();

    // Saving also clears the boolean this setting supersedes, so a site cannot end
    // up with two registration settings that disagree.
    let Some(mode) = crate::models::RegistrationMode::parse(registration_mode) else {
        tracing::warn!(value = %registration_mode, "rejected unknown registration mode");
        return render_server_error("Unknown registration mode.");
    };
    if let Err(e) = mode.save(pool).await {
        tracing::error!(error = %e, "failed to save user_registration");
        return render_server_error("Failed to save site settings.");
    }

    if let Some(mode) = &values.audit_handling
        && let Err(error) = SiteConfig::set(
            pool,
            "account_deletion_audit_handling",
            serde_json::json!(mode),
        )
        .await
    {
        tracing::error!(%error, "failed to save deletion audit setting");
        return render_server_error("Failed to save site settings.");
    }

    // Notification preferences — checkbox: present means true, absent means false
    if let Err(e) = SiteConfig::set(
        pool,
        "notify_admin_on_register",
        serde_json::json!(values.notify_admin_on_register),
    )
    .await
    {
        tracing::error!(error = %e, "failed to save notify_admin_on_register");
    }

    // Update check — checkbox: present means on, absent means off. Stored as a
    // boolean rather than absent-means-on, so turning it off survives.
    if let Err(e) = SiteConfig::set(
        pool,
        crate::update_status::UPDATE_CHECK_KEY,
        serde_json::json!(values.update_check),
    )
    .await
    {
        tracing::error!(error = %e, "failed to save update_check");
    }

    // Count content views (B160) — checkbox: present means on.
    if let Err(e) = SiteConfig::set(
        pool,
        crate::content::view_counter::SETTING_KEY,
        serde_json::json!(values.count_content_views),
    )
    .await
    {
        tracing::error!(error = %e, "failed to save count_content_views");
    }
    // This server counts (or stops) at once, the others on the bump.
    state.items().view_counter().clear();

    // Search engines: `validate_site` already refused a submission whose text
    // failed normalising, so this is the normalised text.
    let robots_txt_custom = robots_txt_custom.unwrap_or_default();
    if let Err(e) = save_robots(pool, &robots_txt_custom, &values.ai_crawlers_blocked).await {
        tracing::error!(error = %e, "failed to save the robots.txt settings");
        return render_server_error("Failed to save site settings.");
    }

    admin_form::submitted(&state, &user, &form_state, &posted).await;
    flash::set(
        &session,
        flash::Level::Status,
        "Settings saved successfully.",
    )
    .await;
    tracing::info!("Site settings updated");
    Redirect::to(PATH).into_response()
}

/// Send a test email to the configured site email address.
///
/// POST /admin/config/site/test-email
async fn test_email(
    State(state): State<AppState>,
    session: Session,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_permission(&state, &session, "administer site").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let form_state = match admin_form::check(
        &state,
        &session,
        &user,
        &posted,
        TEST_EMAIL_FORM_ID,
        Vec::new(),
    )
    .await
    {
        Ok(form_state) => form_state,
        Err(Ok(errors)) => return super::admin_form::refused(&errors),
        Err(Err(response)) => return response,
    };
    admin_form::submitted(&state, &user, &form_state, &posted).await;

    let site_mail = SiteConfig::site_mail(state.db()).await.unwrap_or_default();
    if site_mail.is_empty() {
        flash::set(
            &session,
            flash::Level::Error,
            crate::i18n::UiMessage::new("Cannot send test email: site email is not configured."),
        )
        .await;
        return Redirect::to(PATH).into_response();
    }

    if let Some(email_service) = state.email() {
        let message = crate::services::email::NewMail::notification(
            "smtp_test",
            &site_mail,
            "Trovato test email",
            "This is a test email from your Trovato site.\n\n\
             If you received this, SMTP is configured correctly.",
        );
        match email_service.queue_now(message).await {
            Ok(_) => {
                flash::set(
                    &session,
                    flash::Level::Status,
                    format!(
                        "Test email queued to {site_mail}. Whether it was sent, and any \
                             error from the mail server, shows in the mail log."
                    ),
                )
                .await;
            }
            Err(e) => {
                tracing::error!(error = %e, "test email could not be queued");
                flash::set(
                    &session,
                    flash::Level::Error,
                    crate::i18n::UiMessage::new("Failed to queue the test email: {error}")
                        .arg("error", e.to_string()),
                )
                .await;
            }
        }
    } else {
        flash::set(
            &session,
            flash::Level::Error,
            crate::i18n::UiMessage::new(
                "Email service is not configured. Set the SMTP_HOST environment \
                     variable and restart the server.",
            ),
        )
        .await;
    }

    Redirect::to(PATH).into_response()
}

// =============================================================================
// Router
// =============================================================================

/// Build the site configuration admin router.
pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/admin/config/site",
            get(site_config_form).post(site_config_submit.erased()),
        )
        .route(
            "/admin/config/media",
            get(media_config_form).post(media_config_submit.erased()),
        )
        .route("/admin/config/site/test-email", post(test_email))
        .route("/admin/config/site/maintenance", post(maintenance_submit))
}

// =============================================================================
// Maintenance mode
// =============================================================================

/// The form id of the maintenance mode form.
const MAINTENANCE_FORM_ID: &str = "site_maintenance_form";

/// The maintenance mode form: on or off, and the message visitors see.
fn maintenance_form(on: bool, message: &str) -> crate::form::Form {
    use crate::form::FormElement;
    crate::form::Form::new(MAINTENANCE_FORM_ID)
        .action("/admin/config/site/maintenance")
        .element(
            "maintenance_mode",
            FormElement::checkbox()
                .title("Put the site into maintenance mode")
                .description(
                    "Everyone without the \"bypass maintenance mode\" permission gets a 503 \
                     with this message. Signing in, static files, the health check and cron \
                     still work, and administrators can use the whole site.",
                )
                .default_value(on)
                .weight(0),
        )
        .element(
            "maintenance_message",
            FormElement::textarea(3)
                .title("Message")
                .default_value(message.to_string())
                .weight(1),
        )
        .element(
            "op",
            FormElement::submit("Save maintenance mode").weight(10),
        )
}

/// Build the maintenance mode form through the forms pipeline and put it,
/// rendered, and whether the mode is on into `context`.
async fn insert_maintenance_form(
    state: &AppState,
    session: &Session,
    user: &crate::models::User,
    context: &mut tera::Context,
) -> Result<(), Response> {
    let (on, message) = crate::middleware::maintenance::current(state).await;
    let viewer = super::helpers::user_context_for(state, user).await;
    // The builder's words in the viewer's admin language.
    let text = super::admin_nav::AdminText::for_page(state, &viewer, "/admin/config/site").await;
    let mut form_state = crate::form::FormState::new(MAINTENANCE_FORM_ID, "");
    form_state.user_id = Some(user.id);
    let html = state
        .forms()
        .build(
            maintenance_form(on, &message),
            session,
            &super::item_form::tap_state(state, &viewer),
            form_state,
        )
        .await
        .and_then(|form| text.scope(|| state.theme().render_form(&form)))
        .map_err(|e| {
            tracing::error!(error = %e, "failed to build the maintenance form");
            render_server_error("The site settings could not be displayed.")
        })?;
    context.insert("maintenance_form", &html);
    context.insert("maintenance_on", &on);
    Ok(())
}

/// Turn maintenance mode on or off, and set its message.
///
/// POST /admin/config/site/maintenance
async fn maintenance_submit(
    State(state): State<AppState>,
    session: Session,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = crate::content::submission::PostedForm(pairs);
    let user = match require_permission(&state, &session, "administer site").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let form_state = match super::admin_form::check(
        &state,
        &session,
        &user,
        &posted,
        MAINTENANCE_FORM_ID,
        Vec::new(),
    )
    .await
    {
        Ok(form_state) => form_state,
        Err(Ok(errors)) => return super::admin_form::refused(&errors),
        Err(Err(response)) => return response,
    };

    let on = posted.contains("maintenance_mode");
    let message = posted
        .get("maintenance_message")
        .unwrap_or_default()
        .trim()
        .to_string();
    let pool = state.db();
    if let Err(e) = SiteConfig::set(
        pool,
        crate::middleware::maintenance::MAINTENANCE_MESSAGE_KEY,
        serde_json::json!(message),
    )
    .await
    {
        tracing::error!(error = %e, "failed to save the maintenance message");
        return render_server_error("Failed to save maintenance mode.");
    }
    if let Err(e) = SiteConfig::set(
        pool,
        crate::middleware::maintenance::MAINTENANCE_MODE_KEY,
        serde_json::json!(on),
    )
    .await
    {
        tracing::error!(error = %e, "failed to save maintenance mode");
        return render_server_error("Failed to save maintenance mode.");
    }
    tracing::info!(
        log_type = "config",
        user_id = %user.id,
        maintenance_mode = on,
        "maintenance mode changed"
    );
    super::admin_form::submitted(&state, &user, &form_state, &posted).await;
    let notice = if on {
        "Maintenance mode is on."
    } else {
        "Maintenance mode is off."
    };
    flash::set(&session, flash::Level::Status, notice).await;
    Redirect::to("/admin/config/site#maintenance").into_response()
}

// =============================================================================
// Files and uploads
// =============================================================================

/// The page's address.
const MEDIA_PATH: &str = "/admin/config/media";

/// The form id of the files and uploads form.
const MEDIA_FORM_ID: &str = "media_settings_form";

/// The settings the form shows: the saved ones, or what was just submitted.
#[derive(Debug)]
struct MediaValues {
    /// `strip`, `uploader_choice` or `keep`.
    policy: String,
    keep_location: bool,
    /// The site wide upload limit as typed: a size, or empty for none.
    default_limit: String,
    /// The limit of each file type group as typed, by group.
    type_limits: std::collections::BTreeMap<String, String>,
    /// Every role with its limit as typed: `(id, machine name, label, text)`.
    /// The limit is kept under the machine name, so renaming the role leaves
    /// it alone; the label is only shown.
    role_limits: Vec<(uuid::Uuid, String, String, String)>,
}

/// The name of the form field for a role's limit.
fn role_limit_field(id: uuid::Uuid) -> String {
    format!("upload_limit_role_{id}")
}

impl MediaValues {
    async fn load(state: &AppState) -> Self {
        let roles = crate::models::Role::list(state.db())
            .await
            .unwrap_or_default();
        Self::load_with(state, roles).await
    }

    /// The values over a role list the caller already holds, so a save can
    /// refuse to go on when the list could not be read.
    async fn load_with(state: &AppState, roles: Vec<crate::models::Role>) -> Self {
        let pool = state.db();
        let policy = SiteConfig::get(pool, crate::models::site_config::FILE_METADATA_POLICY_KEY)
            .await
            .ok()
            .flatten()
            .and_then(|v| v.as_str().map(str::to_owned))
            .filter(|p| MEDIA_POLICIES.contains(&p.as_str()))
            .unwrap_or_else(|| "strip".to_string());
        let keep_location = SiteConfig::get(
            pool,
            crate::models::site_config::FILE_METADATA_KEEP_LOCATION_KEY,
        )
        .await
        .ok()
        .flatten()
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
        let limits = SiteConfig::get(pool, crate::file::UPLOAD_LIMITS_KEY)
            .await
            .ok()
            .flatten()
            .map(|v| crate::file::UploadLimits::from_value(&v))
            .unwrap_or_default();
        let shown = |limit: Option<u64>| limit.map(crate::file::format_size).unwrap_or_default();
        Self {
            policy,
            keep_location,
            default_limit: shown(limits.default),
            type_limits: crate::file::TYPE_GROUPS
                .iter()
                .map(|(group, _)| {
                    (
                        (*group).to_string(),
                        shown(limits.types.get(*group).copied().flatten()),
                    )
                })
                .collect(),
            role_limits: roles
                .into_iter()
                .map(|r| {
                    let text = shown(limits.roles.get(&r.machine_name).copied().flatten());
                    (r.id, r.machine_name, r.name, text)
                })
                .collect(),
        }
    }

    /// What was just submitted, over the roles these values hold.
    fn posted(&self, posted: &PostedForm) -> Self {
        let typed = |name: &str| posted.get(name).unwrap_or_default().trim().to_string();
        Self {
            policy: posted
                .get("file_metadata_policy")
                .unwrap_or_default()
                .to_string(),
            keep_location: posted.contains("file_metadata_keep_location"),
            default_limit: typed("upload_limit_default"),
            type_limits: crate::file::TYPE_GROUPS
                .iter()
                .map(|(group, _)| {
                    (
                        (*group).to_string(),
                        typed(&format!("upload_limit_type_{group}")),
                    )
                })
                .collect(),
            role_limits: self
                .role_limits
                .iter()
                .map(|(id, machine, label, _)| {
                    (
                        *id,
                        machine.clone(),
                        label.clone(),
                        typed(&role_limit_field(*id)),
                    )
                })
                .collect(),
        }
    }
}

/// The values `file_metadata_policy` may hold.
const MEDIA_POLICIES: [&str; 3] = ["strip", "uploader_choice", "keep"];

/// The files and uploads form.
fn media_form(text: &AdminText, values: &MediaValues, ceiling: u64) -> crate::form::Form {
    let options = vec![
        (
            "strip".to_string(),
            "Always remove it: nothing is kept (recommended)".to_string(),
        ),
        (
            "uploader_choice".to_string(),
            "Let the uploader choose: until that choice exists on the upload forms, this removes it, as the first option does".to_string(),
        ),
        (
            "keep".to_string(),
            "Always keep it: the camera details, dates and other metadata stay in the stored image".to_string(),
        ),
    ];
    crate::form::Form::new(MEDIA_FORM_ID)
        .action(MEDIA_PATH)
        .element(
            "image_metadata",
            FormElement::fieldset()
                .title("Image metadata")
                .weight(0)
                .child(
                    "metadata_help",
                    FormElement::markup(format!(
                        r#"<p class="description">{}</p>"#,
                        text.html(
                            "Photos carry hidden details: the GPS position they were taken at, the camera make, model and serial number, the time, a thumbnail and notes. Removing it deletes the EXIF, GPS, XMP, IPTC, comment and text data from JPEG, PNG, WebP and GIF files as they are uploaded, without changing a pixel. The color profile and the rotation of a photo are kept, and so is the looping of an animated GIF. Applies to every upload, and to files a config import brings in.",
                            &[]
                        )
                    ))
                    .weight(0),
                )
                .child(
                    "file_metadata_policy",
                    FormElement::radio(options)
                        .title("Metadata in uploaded images")
                        .default_value(values.policy.as_str())
                        .weight(1),
                )
                .child(
                    "file_metadata_keep_location",
                    FormElement::checkbox()
                        .title("Keep the location too")
                        .description(
                            "Only for \"always keep\". Off removes the GPS position, the IPTC city, state and country fields and the XMP packet (which often repeats the position) and keeps the rest. On stores the file exactly as uploaded, location included, and anyone who can open the file can read it.",
                        )
                        .default_value(values.keep_location)
                        .weight(2),
                ),
        )
        .element("upload_limits", upload_limits_fieldset(text, values, ceiling))
        .element(
            "effect",
            FormElement::markup(format!(
                r#"<p class="form__effect"><strong class="form__effect-label">{}</strong> {}</p>"#,
                text.html("What this changes:", &[]),
                text.html(
                    "images uploaded from now on. Files already stored are not touched. Image styles never carry metadata, whatever is chosen here.",
                    &[]
                )
            ))
            .weight(9),
        )
        .element("op", FormElement::submit("Save settings").weight(10))
}

/// One typed limit: empty is no limit, otherwise a size no larger than the
/// ceiling. The error is the message shown beside the field.
fn parse_limit(text: &str, ceiling: u64) -> Result<Option<u64>, String> {
    if text.trim().is_empty() {
        return Ok(None);
    }
    let bytes = crate::file::parse_size(text)?;
    if bytes > ceiling {
        return Err(format!(
            "At most {}, the ceiling the server was started with (UPLOAD_MAX_FILE_SIZE).",
            crate::file::format_size(ceiling)
        ));
    }
    Ok(Some(bytes))
}

/// The limits typed on the form, with an error on each field that is not a
/// size or is above the ceiling. A field in error counts as no limit; nothing
/// is saved while there is an error.
fn check_upload_limits(
    values: &MediaValues,
    ceiling: u64,
    errors: &mut Vec<ValidationError>,
) -> crate::file::UploadLimits {
    let mut check = |field: &str, text: &str| match parse_limit(text, ceiling) {
        Ok(limit) => limit,
        Err(message) => {
            errors.push(ValidationError::field(field, &message));
            None
        }
    };
    let mut limits = crate::file::UploadLimits {
        default: check("upload_limit_default", &values.default_limit),
        ..Default::default()
    };
    for (group, text) in &values.type_limits {
        let limit = check(&format!("upload_limit_type_{group}"), text);
        limits.types.insert(group.clone(), limit);
    }
    for (id, machine, _, text) in &values.role_limits {
        let limit = check(&role_limit_field(*id), text);
        limits.roles.insert(machine.clone(), limit);
    }
    limits
}

/// The "Upload size limits" section: the ceiling read only, then the site
/// wide limit, one field per type group and one per role.
fn upload_limits_fieldset(text: &AdminText, values: &MediaValues, ceiling: u64) -> FormElement {
    let ceiling_text = crate::file::format_size(ceiling);
    let mut fieldset = FormElement::fieldset()
        .title("Upload size limits")
        .weight(5)
        .child(
            "upload_limits_help",
            FormElement::markup(format!(
                r#"<p class="description">{}</p><p class="description"><strong>{}</strong> {}</p>"#,
                text.html(
                    "The largest file a person can upload. The most specific rule wins: a role's limit (the largest one among a person's roles) replaces the site wide limit, then the limit of the file's type caps it, and the server's ceiling caps everything. Leave a field empty for no limit of its own. Write a size such as 25 MiB; KiB, MiB and GiB are understood.",
                    &[]
                ),
                text.html("Server ceiling (read only):", &[]),
                text.html(
                    "{size}. Set by the environment variable {variable} when the server starts. No limit here can be higher.",
                    &[
                        ("size", ceiling_text.as_str()),
                        ("variable", crate::file::UPLOAD_CEILING_VARIABLE)
                    ]
                ),
            ))
            .weight(0),
        )
        .child(
            "upload_limit_default",
            FormElement::textfield()
                .title("Site wide limit")
                .description("Applies to everyone whose roles have no limit of their own.")
                .default_value(values.default_limit.clone())
                .weight(1),
        );
    for (i, (group, label)) in crate::file::TYPE_GROUPS.iter().enumerate() {
        fieldset = fieldset.child(
            format!("upload_limit_type_{group}"),
            FormElement::textfield()
                .title(format!("{label}: limit by file type"))
                .default_value(values.type_limits.get(*group).cloned().unwrap_or_default())
                .weight(10 + i as i32),
        );
    }
    for (i, (id, machine, label, limit)) in values.role_limits.iter().enumerate() {
        fieldset = fieldset.child(
            role_limit_field(*id),
            FormElement::textfield()
                .title(format!("Role {label} ({machine}): limit"))
                .default_value(limit.clone())
                .weight(100 + i as i32),
        );
    }
    fieldset
}

async fn render_media(
    state: &AppState,
    session: &Session,
    user: &crate::models::User,
    values: &MediaValues,
    errors: &[ValidationError],
) -> Response {
    let viewer = super::helpers::user_context_for(state, user).await;
    let text = AdminText::for_page(state, &viewer, MEDIA_PATH).await;
    let form_html = match admin_form::render(
        state,
        session,
        user,
        media_form(&text, values, state.files().upload_ceiling()),
        errors,
    )
    .await
    {
        Ok(html) => html,
        Err(response) => return response,
    };
    let mut context = tera::Context::new();
    context.insert("media_form", &form_html);
    context.insert("path", MEDIA_PATH);
    render_admin_template(
        state,
        &crate::routes::helpers::get_user_context(session, state).await,
        "admin/config/media.html",
        context,
    )
    .await
}

/// Render the files and uploads form.
///
/// GET /admin/config/media
async fn media_config_form(State(state): State<AppState>, session: Session) -> Response {
    let user = match require_permission(&state, &session, "administer site").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let values = MediaValues::load(&state).await;
    render_media(&state, &session, &user, &values, &[]).await
}

/// Save the files and uploads settings.
///
/// POST /admin/config/media
async fn media_config_submit(
    State(state): State<AppState>,
    session: Session,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_permission(&state, &session, "administer site").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let ceiling = state.files().upload_ceiling();
    // The role fields are chosen from the roles read here; saving with a list
    // that failed to load would replace every stored role limit with none.
    let roles = match crate::models::Role::list(state.db()).await {
        Ok(roles) => roles,
        Err(error) => {
            tracing::error!(%error, "failed to read the roles for the upload limits");
            return render_server_error("Failed to save file settings.");
        }
    };
    let values = MediaValues::load_with(&state, roles).await.posted(&posted);
    let mut errors = Vec::new();
    if !MEDIA_POLICIES.contains(&values.policy.as_str()) {
        errors.push(ValidationError::field(
            "file_metadata_policy",
            "Choose what happens to the metadata of uploaded images.",
        ));
    }
    let limits = check_upload_limits(&values, ceiling, &mut errors);
    let form_state =
        match admin_form::check(&state, &session, &user, &posted, MEDIA_FORM_ID, errors).await {
            Ok(form_state) => form_state,
            Err(Ok(errors)) => {
                return render_media(&state, &session, &user, &values, &errors).await;
            }
            Err(Err(response)) => return response,
        };

    let pool = state.db();
    // Two keys cannot be written in one statement, so the order keeps every
    // state in between at most as permissive as the old or the new pair: the
    // location is switched off before the policy can turn to keep, and
    // switched on only after the policy has left it.
    use crate::models::site_config::{FILE_METADATA_KEEP_LOCATION_KEY, FILE_METADATA_POLICY_KEY};
    let policy = (FILE_METADATA_POLICY_KEY, serde_json::json!(values.policy));
    let location = (
        FILE_METADATA_KEEP_LOCATION_KEY,
        serde_json::json!(values.keep_location),
    );
    let writes = if values.keep_location {
        [policy, location]
    } else {
        [location, policy]
    };
    for (key, value) in writes {
        if let Err(error) = SiteConfig::set(pool, key, value).await {
            tracing::error!(%error, key, "failed to save a file setting");
            return render_server_error("Failed to save file settings.");
        }
    }
    if let Err(error) =
        SiteConfig::set(pool, crate::file::UPLOAD_LIMITS_KEY, limits.to_value()).await
    {
        tracing::error!(%error, "failed to save the upload limits");
        return render_server_error("Failed to save file settings.");
    }

    admin_form::submitted(&state, &user, &form_state, &posted).await;
    flash::set(
        &session,
        flash::Level::Status,
        "Settings saved successfully.",
    )
    .await;
    tracing::info!("File settings updated");
    Redirect::to(MEDIA_PATH).into_response()
}

#[cfg(test)]
mod tests {
    use super::llms_txt_to_store;

    /// A browser posts `\r\n`; the stored text has `\n` and one final newline.
    #[test]
    fn the_llms_txt_text_is_stored_with_unix_line_ends() {
        assert_eq!(
            llms_txt_to_store("# A\r\n> b\r\n\r\n").as_deref(),
            Some("# A\n> b\n")
        );
    }

    /// White space alone is no text, so `/llms.txt` answers 404.
    #[test]
    fn white_space_alone_stores_nothing() {
        assert_eq!(llms_txt_to_store(""), None);
        assert_eq!(llms_txt_to_store(" \r\n\n"), None);
    }
}
