//! The network administrator's site screens (hosted tenancy part 11, BG4j):
//! `/admin/network/sites`, `/admin/network/plugins` and, since BG66c, the
//! limit report at `/admin/network/limits`.
//!
//! On a `host` mode network's own host, a network administrator (`administer
//! site`) lists the sites and creates one, and on a site's page adds, removes
//! and makes primary its domains, adds and removes its members with their
//! site roles, disables and enables it, and assigns the catalogue plugins a
//! site may run. The plugins page sets each catalogue plugin's site policy and
//! shows the sites it runs on. See `docs/design/hosted-tenancy.md`, "Creating
//! a site", "Disabling a site", "Roles" and "Plugins per site".
//!
//! Every change goes through the services the CLI (`trovato site`, `trovato
//! plugin policy`) calls: [`crate::services::tenant_service`],
//! [`crate::services::site_roles`] and [`crate::plugin::site_plugins`], each of
//! which bumps the generations it affects, so every server applies it at
//! once, with no restart.
//!
//! The screens exist only on the network host in `host` mode: on a single
//! site and on a site's own host every route answers the not found page, as
//! a path nothing serves does. Every form goes through the forms pipeline,
//! which checks its token.

use crate::routes::routing::{Erase as _, get, post};
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Redirect, Response};
use axum::{Form, Router};
use serde::Serialize;
use tower_sessions::Session;

use crate::content::submission::PostedForm;
use crate::form::{FormElement, ValidationError};
use crate::i18n::UiMessage;
use crate::middleware::TenantResolution;
use crate::models::User;
use crate::models::tenant::{Tenant, TenantDomain};
use crate::plugin::site_plugins::{self, SitePolicy};
use crate::services::site_roles;
use crate::services::tenant_service::{self, Refusal};
use crate::state::AppState;

use super::admin_form;
use super::flash;
use super::helpers::{
    render_admin_template, render_not_found, render_server_error, require_permission,
};

/// What every route here takes: the network administrator's permission.
pub const PERMISSION: &str = "administer site";

/// The site list.
const SITES: &str = "/admin/network/sites";
/// The plugin policies.
const PLUGINS: &str = "/admin/network/plugins";
/// The limit report (BG66c).
const LIMITS: &str = "/admin/network/limits";

const CREATE_FORM_ID: &str = "network_site_create_form";
const DOMAIN_FORM_ID: &str = "network_site_domain_form";
const MEMBER_FORM_ID: &str = "network_site_member_form";
/// The form every row button of a site's page belongs to: each names it
/// with the `form` attribute and posts to its own action with `formaction`.
const ACTIONS_FORM_ID: &str = "network_site_actions_form";
const POLICY_FORM_ID: &str = "network_plugin_policy_form";

/// The prefix of each plugin's policy select on the plugins page.
const POLICY_FIELD: &str = "policy-";

/// The hidden field carrying the policy a plugin's select was rendered with,
/// followed by the plugin's name: a save changes only the selects the
/// administrator changed, and refuses one whose plugin someone else changed
/// since.
const WAS_FIELD: &str = "was-";

/// The routes. Every one answers the not found page off the network host.
pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/admin/network/sites",
            get(list_sites).post(create_site.erased()),
        )
        .route("/admin/network/sites/{site}", get(show_site))
        .route("/admin/network/sites/{site}/domains", post(add_domain))
        .route(
            "/admin/network/sites/{site}/domains/primary",
            post(set_primary_domain),
        )
        .route(
            "/admin/network/sites/{site}/domains/remove",
            post(remove_domain),
        )
        .route("/admin/network/sites/{site}/members", post(add_member))
        .route(
            "/admin/network/sites/{site}/members/remove",
            post(remove_member),
        )
        .route("/admin/network/sites/{site}/status", post(set_status))
        .route(
            "/admin/network/sites/{site}/plugins/assign",
            post(assign_plugin),
        )
        .route(
            "/admin/network/sites/{site}/plugins/unassign",
            post(unassign_plugin),
        )
        .route(
            "/admin/network/plugins",
            get(list_plugins).post(save_policies.erased()),
        )
        .route("/admin/network/limits", get(limit_report))
}

/// GET /admin/network/limits: the sites that met a limit in the last seven
/// days (BG66c, [`crate::services::limit_report`]). Read only: the counts
/// from Redis in one pipeline, the names and limits from memory, and this
/// server's cache fill.
async fn limit_report(State(state): State<AppState>, session: Session) -> Response {
    use crate::services::limit_report;
    let user = match network_admin(&state, &session).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let policy = crate::cache::site_share::installed().policy();
    let redirects = state.redirect_cache().map(AsRef::as_ref);
    let fill = |site| limit_report::fill_here(redirects, site, &policy);
    let inputs = limit_report::Inputs {
        directory: state.tenant_domains(),
        config: state.rate_limiter().config(),
        policy: &policy,
        fill: Some(&fill),
    };
    let rows =
        match limit_report::build(state.redis(), &inputs, chrono::Utc::now().timestamp()).await {
            Ok(rows) => rows,
            Err(e) => {
                tracing::error!(error = %e, "failed to read the limit events");
                return render_server_error("The limit events could not be read.");
            }
        };
    let viewer = super::helpers::user_context_for(&state, &user).await;
    let mut context = tera::Context::new();
    context.insert("rows", &rows);
    context.insert("always_hours", &limit_report::ALWAYS_HOURS);
    context.insert("path", LIMITS);
    render_admin_template(&state, &viewer, "admin/network-limits.html", context).await
}

/// Whether the current request is on the network's own host in `host`
/// mode: the only place these screens exist.
pub fn on_network_host(state: &AppState) -> bool {
    state.runtime().tenant_resolution == TenantResolution::Host
        && crate::tenant_scope::current().is_some_and(|scope| scope.network_host)
}

/// The network administrator, or the refusal: the not found page off the
/// network host, whoever asks, and the usual sign in or permission refusal
/// on it.
async fn network_admin(state: &AppState, session: &Session) -> Result<User, Response> {
    if !on_network_host(state) {
        return Err(render_not_found());
    }
    require_permission(state, session, PERMISSION).await
}

/// Record on `site`'s own audit trail what `user` did to it here. The site's
/// owner reads it as a network administrator's; the operator reads who.
async fn record(
    state: &AppState,
    site: uuid::Uuid,
    user: &User,
    action: &str,
    entity: (&str, &str),
    details: serde_json::Value,
) {
    let (entity_type, entity_id) = entity;
    state
        .audit_trail()
        .record_on(site, action, entity_type, entity_id, Some(user.id), details)
        .await;
}

/// The site `machine_name`, or the not found page when no site has the name
/// (the default tenant is the network itself, never a site here). A failed
/// lookup is a server error, not a missing site.
async fn site_or_404(state: &AppState, machine_name: &str) -> Result<Tenant, Response> {
    match Tenant::find_by_machine_name(state.db(), machine_name).await {
        Ok(Some(tenant)) if tenant.id != crate::models::DEFAULT_TENANT_ID => Ok(tenant),
        Ok(_) => Err(render_not_found()),
        Err(e) => {
            tracing::error!(error = %e, site = %machine_name, "failed to load a site");
            Err(render_server_error("The site could not be loaded."))
        }
    }
}

/// The address of the site `machine_name`'s page.
fn site_path(machine_name: &str) -> String {
    format!("{SITES}/{machine_name}")
}

/// A posted field, trimmed.
fn field(posted: &PostedForm, name: &str) -> String {
    posted.get(name).unwrap_or_default().trim().to_string()
}

/// The message the screens show for `refusal`: what `trovato site domain`
/// prints for one, so the CLI and the screen refuse alike.
pub fn refusal_message(refusal: &Refusal) -> String {
    refusal_error(refusal, "hostname").message
}

/// The field a refusal is about, and what the screen says of it.
fn refusal_error(refusal: &Refusal, domain_field: &str) -> ValidationError {
    match refusal {
        Refusal::MachineNameInvalid(_) => ValidationError::field(
            "machine_name",
            "The machine name may hold only lowercase letters, digits, - and _, and may not start or end with -.",
        ),
        Refusal::MachineNameUnderscore(_) => ValidationError::field(
            "machine_name",
            "The machine name names the site's address, so it may not contain _. Use - instead.",
        ),
        Refusal::MachineNameReserved(_) => ValidationError::field(
            "machine_name",
            "This machine name is reserved for the network.",
        ),
        Refusal::MachineNameTaken(_) => ValidationError::field(
            "machine_name",
            "A site with this machine name already exists.",
        ),
        Refusal::NetworkHost(_) => ValidationError::field(
            "machine_name",
            "This machine name would make the site's address the network's own host.",
        ),
        Refusal::HostnameInvalid(_) => {
            ValidationError::field(domain_field, "Enter a hostname, such as site.example.org.")
        }
        Refusal::HostnameReserved { .. } | Refusal::CustomDomainReserved(_) => {
            ValidationError::field(
                domain_field,
                "This domain is reserved: it is the base domain or under it, the main site's host name, or a special use name.",
            )
        }
        Refusal::HostnameTaken { .. } => {
            ValidationError::field(domain_field, "A site already answers on this domain.")
        }
        Refusal::NotADomainOfSite { .. } => {
            ValidationError::form("That domain is not one of this site's domains.")
        }
        Refusal::PrimaryDomain(_) => ValidationError::form(
            "The primary domain cannot be removed. Make another domain primary first.",
        ),
        Refusal::NoSuchSite(_) => ValidationError::form("No site has this machine name."),
        Refusal::NoSuchUser(_) => {
            ValidationError::field("owner", "No account has this username or email address.")
        }
        Refusal::OwnerInvalid(why) => ValidationError::field("owner", format!("The owner {why}.")),
    }
}

/// How a policy is named on the screens.
fn policy_label(policy: SitePolicy) -> &'static str {
    match policy {
        SitePolicy::SiteChoice => "Each site chooses",
        SitePolicy::Required => "Required on every site",
        SitePolicy::NetworkOnly => "Network only",
        SitePolicy::OperatorAssigned => "Assigned by the network",
    }
}

// =============================================================================
// The site list and creating a site
// =============================================================================

/// What the create form shows: what was posted, or nothing yet.
#[derive(Debug, Default)]
struct CreateValues {
    machine_name: String,
    name: String,
    owner: String,
    owner_mail: String,
    domain: String,
}

fn create_form(values: &CreateValues) -> crate::form::Form {
    crate::form::Form::new(CREATE_FORM_ID)
        .action(SITES)
        .element(
            "machine_name",
            FormElement::textfield()
                .title("Machine name")
                .description(
                    "Lowercase letters, digits and -. It names the site's address under the base domain, and cannot be changed later.",
                )
                .default_value(values.machine_name.clone())
                .max_length(63)
                .required()
                .weight(0),
        )
        .element(
            "name",
            FormElement::textfield()
                .title("Display name")
                .default_value(values.name.clone())
                .max_length(255)
                .required()
                .weight(1),
        )
        .element(
            "owner",
            FormElement::textfield()
                .title("Owner's username")
                .description(
                    "The username of the site's owner. The site gets its own account of this name, holding the site's owner role; it has no password until one is set with `trovato user reset-password --site`.",
                )
                .default_value(values.owner.clone())
                .max_length(254)
                .required()
                .weight(2),
        )
        .element(
            "owner_mail",
            FormElement::textfield()
                .title("Owner's email address")
                .description("Optional. The owner account's address on this site.")
                .default_value(values.owner_mail.clone())
                .max_length(254)
                .weight(2),
        )
        .element(
            "domain",
            FormElement::textfield()
                .title("Custom domain")
                .description(
                    "Optional. A further domain the site answers on, such as site.example.org, besides its address under the base domain.",
                )
                .default_value(values.domain.clone())
                .max_length(255)
                .weight(3),
        )
        .element("op", FormElement::submit("Create site").weight(10))
}

/// One site as the list shows it.
#[derive(Debug, Serialize)]
struct SiteRow {
    name: String,
    machine_name: String,
    enabled: bool,
    primary_domain: Option<String>,
    members: i64,
}

async fn render_list(
    state: &AppState,
    session: &Session,
    user: &User,
    values: &CreateValues,
    errors: &[ValidationError],
) -> Response {
    let sites = match tenant_service::list_sites(state.db()).await {
        Ok(sites) => sites,
        Err(e) => {
            tracing::error!(error = %e, "failed to list the sites");
            return render_server_error("The sites could not be loaded.");
        }
    };
    let rows: Vec<SiteRow> = sites
        .iter()
        .map(|site| SiteRow {
            name: site.name.clone(),
            machine_name: site.machine_name.clone(),
            enabled: site.enabled,
            primary_domain: site.primary_domain().map(str::to_string),
            members: site.members,
        })
        .collect();
    let form_html =
        match admin_form::render(state, session, user, create_form(values), errors).await {
            Ok(html) => html,
            Err(response) => return response,
        };
    let viewer = super::helpers::user_context_for(state, user).await;
    let mut context = tera::Context::new();
    context.insert("sites", &rows);
    context.insert("create_form", &form_html);
    context.insert("base_domain", &state.runtime().base_domain);
    context.insert("path", SITES);
    render_admin_template(state, &viewer, "admin/network-sites.html", context).await
}

/// GET /admin/network/sites
async fn list_sites(State(state): State<AppState>, session: Session) -> Response {
    let user = match network_admin(&state, &session).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    render_list(&state, &session, &user, &CreateValues::default(), &[]).await
}

/// POST /admin/network/sites: create a site.
async fn create_site(
    State(state): State<AppState>,
    session: Session,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let user = match network_admin(&state, &session).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let posted = PostedForm(pairs);
    let values = CreateValues {
        machine_name: field(&posted, "machine_name"),
        name: field(&posted, "name"),
        owner: field(&posted, "owner"),
        owner_mail: field(&posted, "owner_mail"),
        domain: field(&posted, "domain"),
    };
    let base_domain = state.runtime().base_domain.as_deref();
    let network_host = state.runtime().network_host.as_deref();

    let mut errors = Vec::new();
    if values.machine_name.is_empty() {
        errors.push(ValidationError::field(
            "machine_name",
            "Enter a machine name.",
        ));
    } else if let Err(refusal) =
        tenant_service::check_machine_name(&values.machine_name, base_domain)
    {
        errors.push(refusal_error(&refusal, "domain"));
    } else {
        match Tenant::find_by_machine_name(state.db(), &values.machine_name).await {
            Ok(Some(_)) => errors.push(refusal_error(
                &Refusal::MachineNameTaken(values.machine_name.clone()),
                "domain",
            )),
            Ok(None) => {}
            Err(e) => {
                tracing::error!(error = %e, "failed to look up a site");
                return render_server_error("The site could not be created.");
            }
        }
    }
    if values.name.is_empty() {
        errors.push(ValidationError::field("name", "Enter a display name."));
    }
    if values.owner.is_empty() {
        errors.push(ValidationError::field(
            "owner",
            "Enter the owner's username.",
        ));
    } else if values
        .owner
        .eq_ignore_ascii_case(crate::models::user::ANONYMOUS_DISPLAY_NAME)
    {
        errors.push(ValidationError::field(
            "owner",
            "That username is reserved. Choose another.",
        ));
    }
    let mut domain = None;
    if !values.domain.is_empty() {
        match tenant_service::check_custom_domain(&values.domain, base_domain, network_host) {
            Ok(hostname) => match TenantDomain::find_by_hostname(state.db(), &hostname).await {
                Ok(Some(_)) => errors.push(refusal_error(
                    &Refusal::HostnameTaken {
                        hostname,
                        holder: String::new(),
                    },
                    "domain",
                )),
                Ok(None) => domain = Some(hostname),
                Err(e) => {
                    tracing::error!(error = %e, "failed to look up a domain");
                    return render_server_error("The site could not be created.");
                }
            },
            Err(refusal) => errors.push(refusal_error(&refusal, "domain")),
        }
    }

    let form_state =
        match admin_form::check(&state, &session, &user, &posted, CREATE_FORM_ID, errors).await {
            Ok(form_state) => form_state,
            Err(Ok(errors)) => return render_list(&state, &session, &user, &values, &errors).await,
            Err(Err(response)) => return response,
        };
    match tenant_service::create_site_with_new_owner(
        state.db(),
        &values.name,
        &values.machine_name,
        &values.owner,
        &values.owner_mail,
        base_domain,
        network_host,
        domain.as_deref(),
    )
    .await
    {
        Ok(created) => {
            tracing::info!(
                log_type = "config",
                user_id = %user.id,
                site = %created.tenant.machine_name,
                "site created"
            );
            record(
                &state,
                created.tenant.id,
                &user,
                "create",
                ("site", &created.tenant.machine_name),
                serde_json::json!({}),
            )
            .await;
            state.permissions().invalidate_all();
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            flash::set(
                &session,
                flash::Level::Status,
                UiMessage::new("The site {name} has been created.").arg("name", &values.name),
            )
            .await;
            Redirect::to(&site_path(&created.tenant.machine_name)).into_response()
        }
        Err(e) => match e.downcast_ref::<Refusal>() {
            // Taken meanwhile by another request.
            Some(refusal) => {
                let errors = vec![refusal_error(refusal, "domain")];
                render_list(&state, &session, &user, &values, &errors).await
            }
            None => {
                tracing::error!(error = %e, "failed to create a site");
                render_server_error("The site could not be created.")
            }
        },
    }
}

// =============================================================================
// One site: domains, members, state and plugins
// =============================================================================

fn domain_form(machine_name: &str, value: &str) -> crate::form::Form {
    crate::form::Form::new(DOMAIN_FORM_ID)
        .action(format!("{}/domains", site_path(machine_name)))
        .element(
            "hostname",
            FormElement::textfield()
                .title("Domain")
                .description(
                    "A hostname the site answers on as well, such as site.example.org. Point its DNS at the network first.",
                )
                .default_value(value.to_string())
                .max_length(255)
                .required()
                .weight(0),
        )
        .element("op", FormElement::submit("Add domain").weight(10))
}

/// What the member form shows.
#[derive(Debug, Default)]
struct MemberValues {
    account: String,
    roles: Vec<String>,
}

fn member_form(machine_name: &str, roles: &[String], values: &MemberValues) -> crate::form::Form {
    crate::form::Form::new(MEMBER_FORM_ID)
        .action(format!("{}/members", site_path(machine_name)))
        .element(
            "account",
            FormElement::textfield()
                .title("Username or email address")
                .description("The exact username or email address of an existing account.")
                .default_value(values.account.clone())
                .max_length(254)
                .required()
                .weight(0),
        )
        .element(
            "roles",
            FormElement::checkboxes(roles.iter().map(|r| (r.clone(), r.clone())).collect())
                .title("Roles on this site")
                .description("The member holds each role chosen, on this site only.")
                .default_value(serde_json::json!(values.roles))
                .data_options()
                .required()
                .weight(1),
        )
        .element("op", FormElement::submit("Add member").weight(10))
}

/// One member as the site's page shows them.
#[derive(Debug, Serialize)]
struct MemberRow {
    user_id: String,
    name: String,
    mail: String,
    roles: Vec<String>,
}

/// One catalogue plugin a site may be given, as the site's page shows it.
#[derive(Debug, Serialize)]
struct SitePluginRow {
    name: String,
    policy: &'static str,
    runs: bool,
}

/// One domain as the site's page shows it.
#[derive(Debug, Serialize)]
struct DomainRow {
    hostname: String,
    is_primary: bool,
}

/// The errors and values of the site page's two forms, when one is shown
/// again.
#[derive(Debug, Default)]
struct SiteForms<'a> {
    domain: &'a str,
    domain_errors: &'a [ValidationError],
    member: MemberValues,
    member_errors: &'a [ValidationError],
}

async fn render_site(
    state: &AppState,
    session: &Session,
    user: &User,
    site: &Tenant,
    forms: SiteForms<'_>,
) -> Response {
    let db = state.db();
    let loaded = async {
        anyhow::Ok((
            tenant_service::domains_of(db, site.id).await?,
            site_roles::list_members(db, site.id).await?,
            site_roles::list_roles(db, site.id).await?,
        ))
    }
    .await;
    let (domains, members, mut roles) = match loaded {
        Ok(loaded) => loaded,
        Err(e) => {
            tracing::error!(error = %e, site = %site.machine_name, "failed to load a site");
            return render_server_error("The site could not be loaded.");
        }
    };
    // Everyone holds the implicit roles; nobody is assigned them.
    roles.retain(|role| !site_roles::is_implicit(role));
    let mut plugins: Vec<SitePluginRow> = state
        .network_enabled_plugins()
        .into_iter()
        .filter_map(|name| {
            let policy = site_plugins::policy_of(&name);
            matches!(
                policy,
                SitePolicy::SiteChoice | SitePolicy::OperatorAssigned
            )
            .then(|| SitePluginRow {
                runs: site_plugins::active_on(site.id, &name) && !state.plugin_did_not_load(&name),
                name,
                policy: policy_label(policy),
            })
        })
        .collect();
    plugins.sort_by(|a, b| a.name.cmp(&b.name));

    let path = site_path(&site.machine_name);
    let domain_html = match admin_form::render(
        state,
        session,
        user,
        domain_form(&site.machine_name, forms.domain),
        forms.domain_errors,
    )
    .await
    {
        Ok(html) => html,
        Err(response) => return response,
    };
    let member_html = match admin_form::render(
        state,
        session,
        user,
        member_form(&site.machine_name, &roles, &forms.member),
        forms.member_errors,
    )
    .await
    {
        Ok(html) => html,
        Err(response) => return response,
    };
    let actions_html = match admin_form::render(
        state,
        session,
        user,
        crate::form::Form::new(ACTIONS_FORM_ID).action(path.clone()),
        &[],
    )
    .await
    {
        Ok(html) => html,
        Err(response) => return response,
    };

    let viewer = super::helpers::user_context_for(state, user).await;
    let mut context = tera::Context::new();
    // Not `site_name`: that is the main site's name, which every admin
    // page's title ends with.
    context.insert("managed_name", &site.name);
    context.insert("machine_name", &site.machine_name);
    context.insert("enabled", &site.status);
    context.insert(
        "domains",
        &domains
            .into_iter()
            .map(|d| DomainRow {
                hostname: d.hostname,
                is_primary: d.is_primary,
            })
            .collect::<Vec<_>>(),
    );
    context.insert(
        "members",
        &members
            .into_iter()
            .map(|m| MemberRow {
                user_id: m.user_id.to_string(),
                name: m.name,
                mail: m.mail,
                roles: m.roles,
            })
            .collect::<Vec<_>>(),
    );
    context.insert("plugins", &plugins);
    context.insert("domain_form", &domain_html);
    context.insert("member_form", &member_html);
    context.insert("actions_form", &actions_html);
    context.insert("actions_form_id", ACTIONS_FORM_ID);
    context.insert("site_path", &path);
    context.insert("path", &path);
    render_admin_template(state, &viewer, "admin/network-site.html", context).await
}

/// GET /admin/network/sites/{site}
async fn show_site(
    State(state): State<AppState>,
    session: Session,
    Path(machine_name): Path<String>,
) -> Response {
    let user = match network_admin(&state, &session).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let site = match site_or_404(&state, &machine_name).await {
        Ok(site) => site,
        Err(response) => return response,
    };
    render_site(&state, &session, &user, &site, SiteForms::default()).await
}

/// POST /admin/network/sites/{site}/domains: add a domain.
async fn add_domain(
    State(state): State<AppState>,
    session: Session,
    Path(machine_name): Path<String>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let user = match network_admin(&state, &session).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let site = match site_or_404(&state, &machine_name).await {
        Ok(site) => site,
        Err(response) => return response,
    };
    let posted = PostedForm(pairs);
    let hostname = field(&posted, "hostname");
    let base_domain = state.runtime().base_domain.as_deref();
    let network_host = state.runtime().network_host.as_deref();
    let mut errors = Vec::new();
    if hostname.is_empty() {
        errors.push(ValidationError::field("hostname", "Enter a domain."));
    } else {
        match tenant_service::check_custom_domain(&hostname, base_domain, network_host) {
            Ok(normalized) => match TenantDomain::find_by_hostname(state.db(), &normalized).await {
                Ok(Some(_)) => errors.push(refusal_error(
                    &Refusal::HostnameTaken {
                        hostname: normalized,
                        holder: String::new(),
                    },
                    "hostname",
                )),
                Ok(None) => {}
                Err(e) => {
                    tracing::error!(error = %e, "failed to look up a domain");
                    return render_server_error("The domain could not be added.");
                }
            },
            Err(refusal) => errors.push(refusal_error(&refusal, "hostname")),
        }
    }
    let show_again = |errors: Vec<ValidationError>| {
        let (state, session, user, site, hostname) = (&state, &session, &user, &site, &hostname);
        async move {
            let forms = SiteForms {
                domain: hostname,
                domain_errors: &errors,
                ..SiteForms::default()
            };
            render_site(state, session, user, site, forms).await
        }
    };
    let form_state =
        match admin_form::check(&state, &session, &user, &posted, DOMAIN_FORM_ID, errors).await {
            Ok(form_state) => form_state,
            Err(Ok(errors)) => return show_again(errors).await,
            Err(Err(response)) => return response,
        };
    match tenant_service::add_domain(
        state.db(),
        &site.machine_name,
        &hostname,
        base_domain,
        network_host,
    )
    .await
    {
        Ok(added) => {
            record(
                &state,
                site.id,
                &user,
                "create",
                ("domain", &added),
                serde_json::json!({}),
            )
            .await;
            tracing::info!(log_type = "config", user_id = %user.id, site = %site.machine_name, domain = %added, "site domain added");
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            flash::set(
                &session,
                flash::Level::Status,
                UiMessage::new("The domain {domain} has been added.").arg("domain", &added),
            )
            .await;
            Redirect::to(&site_path(&site.machine_name)).into_response()
        }
        Err(e) => match e.downcast_ref::<Refusal>() {
            Some(refusal) => show_again(vec![refusal_error(refusal, "hostname")]).await,
            None => {
                tracing::error!(error = %e, "failed to add a domain");
                render_server_error("The domain could not be added.")
            }
        },
    }
}

/// Check a submission of the site page's row buttons, for the site named in
/// the address: the network administrator, the site, and the form's state.
async fn row_action(
    state: &AppState,
    session: &Session,
    machine_name: &str,
    posted: &PostedForm,
) -> Result<(User, Tenant, crate::form::FormState), Response> {
    let user = network_admin(state, session).await?;
    let site = site_or_404(state, machine_name).await?;
    match admin_form::check(state, session, &user, posted, ACTIONS_FORM_ID, Vec::new()).await {
        Ok(form_state) => Ok((user, site, form_state)),
        Err(Ok(errors)) => Err(admin_form::refused(&errors)),
        Err(Err(response)) => Err(response),
    }
}

/// After a row action: the outcome as a status message, back to the site's
/// page.
async fn back_to_site(session: &Session, machine_name: &str, message: UiMessage) -> Response {
    flash::set(session, flash::Level::Status, message).await;
    Redirect::to(&site_path(machine_name)).into_response()
}

/// The refusal of a row action as an error message on the site's page, or
/// the server error page for a failure.
async fn row_refused(
    session: &Session,
    machine_name: &str,
    e: &anyhow::Error,
    failure: &str,
) -> Response {
    match e.downcast_ref::<Refusal>() {
        Some(refusal) => {
            let message = refusal_error(refusal, "hostname").message;
            back_to_site(session, machine_name, UiMessage::new(message).error()).await
        }
        None => {
            tracing::error!(error = %e, "{failure}");
            render_server_error(failure)
        }
    }
}

/// POST /admin/network/sites/{site}/domains/primary: make a domain primary.
async fn set_primary_domain(
    State(state): State<AppState>,
    session: Session,
    Path(machine_name): Path<String>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let (user, site, form_state) = match row_action(&state, &session, &machine_name, &posted).await
    {
        Ok(checked) => checked,
        Err(response) => return response,
    };
    let hostname = field(&posted, "hostname");
    match tenant_service::set_primary_domain(state.db(), &site.machine_name, &hostname).await {
        Ok(_) => {
            record(
                &state,
                site.id,
                &user,
                "update",
                ("domain", &hostname),
                serde_json::json!({ "primary": true }),
            )
            .await;
            tracing::info!(log_type = "config", user_id = %user.id, site = %site.machine_name, domain = %hostname, "site primary domain set");
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            back_to_site(
                &session,
                &site.machine_name,
                UiMessage::new("{domain} is now the site's primary domain.")
                    .arg("domain", &hostname),
            )
            .await
        }
        Err(e) => {
            row_refused(
                &session,
                &site.machine_name,
                &e,
                "The primary domain could not be changed.",
            )
            .await
        }
    }
}

/// POST /admin/network/sites/{site}/domains/remove: remove a domain.
async fn remove_domain(
    State(state): State<AppState>,
    session: Session,
    Path(machine_name): Path<String>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let (user, site, form_state) = match row_action(&state, &session, &machine_name, &posted).await
    {
        Ok(checked) => checked,
        Err(response) => return response,
    };
    let hostname = field(&posted, "hostname");
    match tenant_service::remove_domain(state.db(), &site.machine_name, &hostname).await {
        Ok(removed) => {
            record(
                &state,
                site.id,
                &user,
                "delete",
                ("domain", &removed),
                serde_json::json!({}),
            )
            .await;
            tracing::info!(log_type = "config", user_id = %user.id, site = %site.machine_name, domain = %removed, "site domain removed");
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            back_to_site(
                &session,
                &site.machine_name,
                UiMessage::new("The domain {domain} has been removed.").arg("domain", &removed),
            )
            .await
        }
        Err(e) => {
            row_refused(
                &session,
                &site.machine_name,
                &e,
                "The domain could not be removed.",
            )
            .await
        }
    }
}

/// POST /admin/network/sites/{site}/members: add a member.
///
/// Answers the same whether or not an account has the name given
/// ([`site_roles::add_member`]): the same status, the same message.
async fn add_member(
    State(state): State<AppState>,
    session: Session,
    Path(machine_name): Path<String>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let user = match network_admin(&state, &session).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let site = match site_or_404(&state, &machine_name).await {
        Ok(site) => site,
        Err(response) => return response,
    };
    let posted = PostedForm(pairs);
    let values = MemberValues {
        account: field(&posted, "account"),
        roles: posted
            .checkbox_values("roles")
            .into_iter()
            .map(str::to_string)
            .collect(),
    };
    let roles = match site_roles::list_roles(state.db(), site.id).await {
        Ok(mut roles) => {
            roles.retain(|role| !site_roles::is_implicit(role));
            roles
        }
        Err(e) => {
            tracing::error!(error = %e, "failed to list a site's roles");
            return render_server_error("The member could not be added.");
        }
    };
    let mut errors = Vec::new();
    if values.account.is_empty() {
        errors.push(ValidationError::field(
            "account",
            "Enter a username or email address.",
        ));
    }
    if values.roles.is_empty() {
        errors.push(ValidationError::field("roles", "Choose at least one role."));
    } else if values.roles.iter().any(|r| !roles.contains(r)) {
        errors.push(ValidationError::field(
            "roles",
            "Choose only roles of this site.",
        ));
    }
    let form_state =
        match admin_form::check(&state, &session, &user, &posted, MEMBER_FORM_ID, errors).await {
            Ok(form_state) => form_state,
            Err(Ok(errors)) => {
                let forms = SiteForms {
                    member: values,
                    member_errors: &errors,
                    ..SiteForms::default()
                };
                return render_site(&state, &session, &user, &site, forms).await;
            }
            Err(Err(response)) => return response,
        };
    let chosen: Vec<&str> = values.roles.iter().map(String::as_str).collect();
    if let Err(e) =
        site_roles::add_member(state.db(), &site.machine_name, &values.account, &chosen).await
    {
        tracing::error!(error = %e, "failed to add a site member");
        return render_server_error("The member could not be added.");
    }
    state.permissions().invalidate_all();
    // Without the name typed: whether an account has it is not said here either.
    record(
        &state,
        site.id,
        &user,
        "add_member",
        ("site", &site.machine_name),
        serde_json::json!({ "roles": chosen }),
    )
    .await;
    tracing::info!(log_type = "config", user_id = %user.id, site = %site.machine_name, "site member added");
    admin_form::submitted(&state, &user, &form_state, &posted).await;
    back_to_site(
        &session,
        &site.machine_name,
        UiMessage::new(
            "If an account has that username or email address, it is now a member of this site with the roles chosen.",
        ),
    )
    .await
}

/// POST /admin/network/sites/{site}/members/remove: remove a member.
async fn remove_member(
    State(state): State<AppState>,
    session: Session,
    Path(machine_name): Path<String>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let (user, site, form_state) = match row_action(&state, &session, &machine_name, &posted).await
    {
        Ok(checked) => checked,
        Err(response) => return response,
    };
    let Ok(member) = field(&posted, "user_id").parse::<uuid::Uuid>() else {
        return back_to_site(
            &session,
            &site.machine_name,
            UiMessage::new("That account is not a member of this site.").error(),
        )
        .await;
    };
    match site_roles::remove_member(state.db(), &site.machine_name, member).await {
        Ok(removed) => {
            state.permissions().invalidate_all();
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            let message = if removed {
                record(
                    &state,
                    site.id,
                    &user,
                    "remove_member",
                    ("user", &member.to_string()),
                    serde_json::json!({}),
                )
                .await;
                tracing::info!(log_type = "config", user_id = %user.id, site = %site.machine_name, member = %member, "site member removed");
                UiMessage::new("The member has been removed from this site.")
            } else {
                UiMessage::new("That account is not a member of this site.").error()
            };
            back_to_site(&session, &site.machine_name, message).await
        }
        Err(e) => {
            row_refused(
                &session,
                &site.machine_name,
                &e,
                "The member could not be removed.",
            )
            .await
        }
    }
}

/// POST /admin/network/sites/{site}/status: disable (`enabled=0`) or enable
/// (`enabled=1`) the site.
async fn set_status(
    State(state): State<AppState>,
    session: Session,
    Path(machine_name): Path<String>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let (user, site, form_state) = match row_action(&state, &session, &machine_name, &posted).await
    {
        Ok(checked) => checked,
        Err(response) => return response,
    };
    // Only the two buttons' values: anything else changes nothing.
    let enabled = match field(&posted, "enabled").as_str() {
        "1" => true,
        "0" => false,
        _ => {
            return back_to_site(
                &session,
                &site.machine_name,
                UiMessage::new("Choose to enable or disable the site.").error(),
            )
            .await;
        }
    };
    match site_roles::set_enabled(state.db(), &site.machine_name, enabled).await {
        Ok(_) => {
            record(
                &state,
                site.id,
                &user,
                "update",
                ("site", &site.machine_name),
                serde_json::json!({ "enabled": enabled }),
            )
            .await;
            tracing::info!(log_type = "config", user_id = %user.id, site = %site.machine_name, enabled, "site state changed");
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            let message = if enabled {
                "The site has been enabled."
            } else {
                "The site has been disabled: it answers only its own members."
            };
            back_to_site(&session, &site.machine_name, UiMessage::new(message)).await
        }
        Err(e) => {
            row_refused(
                &session,
                &site.machine_name,
                &e,
                "The site's state could not be changed.",
            )
            .await
        }
    }
}

/// Assign (`enabled`) or unassign a catalogue plugin on a site.
async fn switch_plugin(
    state: &AppState,
    session: &Session,
    machine_name: &str,
    posted: PostedForm,
    enabled: bool,
) -> Response {
    let (user, site, form_state) = match row_action(state, session, machine_name, &posted).await {
        Ok(checked) => checked,
        Err(response) => return response,
    };
    let plugin = field(&posted, "plugin");
    let assignable = state.is_network_enabled(&plugin)
        && matches!(
            site_plugins::policy_of(&plugin),
            SitePolicy::SiteChoice | SitePolicy::OperatorAssigned
        );
    if !assignable {
        return back_to_site(
            session,
            &site.machine_name,
            UiMessage::new(
                "That plugin cannot be assigned to a site: it is not enabled on the network, or its policy is required or network only.",
            )
            .error(),
        )
        .await;
    }
    // The one per site switch (`plugin::lifecycle`): it stores the change
    // and calls the plugin's tap_enable or tap_disable on this site alone.
    let switched = if enabled {
        let menus: Vec<_> = state.menu_registry().all().cloned().collect();
        crate::plugin::lifecycle::enable_on_site(
            state,
            &site.machine_name,
            &plugin,
            &menus,
            &state.plugin_route_skips(),
        )
        .await
    } else {
        crate::plugin::lifecycle::disable_on_site(state, &site.machine_name, &plugin).await
    };
    if let Err(crate::plugin::lifecycle::LifecycleError::EnableFailed { reason, .. }) = &switched {
        return back_to_site(
            session,
            &site.machine_name,
            UiMessage::new(
                "{plugin} was not enabled on this site: its tap_enable failed: {reason}",
            )
            .arg("plugin", &plugin)
            .arg("reason", reason)
            .error(),
        )
        .await;
    }
    if let Err(crate::plugin::lifecycle::LifecycleError::Refused(reason)) = &switched {
        return back_to_site(
            session,
            &site.machine_name,
            UiMessage::new("{reason}").arg("reason", reason).error(),
        )
        .await;
    }
    let switched = switched.map_err(|e| match e {
        crate::plugin::lifecycle::LifecycleError::Other(e) => e,
        other => anyhow::anyhow!(other),
    });
    if let Err(e) = &switched
        && let Some(taken) = e.downcast_ref::<site_plugins::RouteShapeTaken>()
    {
        return back_to_site(
            session,
            &site.machine_name,
            UiMessage::new(
                "{plugin} cannot run on this site: {other} already serves {route} here. Unassign {other} from this site first.",
            )
            .arg("plugin", &plugin)
            .arg("other", &taken.other)
            .arg("route", &taken.route)
            .error(),
        )
        .await;
    }
    match switched {
        Ok(outcome) => {
            for warning in &outcome.warnings {
                let message = if enabled {
                    UiMessage::new("{plugin}'s tap_enable failed: {reason}")
                } else {
                    UiMessage::new("{plugin}'s tap_disable failed: {reason}")
                };
                flash::set(
                    session,
                    flash::Level::Warning,
                    message.arg("plugin", &plugin).arg("reason", warning),
                )
                .await;
            }
            let action = if enabled { "enable" } else { "disable" };
            record(
                state,
                site.id,
                &user,
                action,
                ("plugin", &plugin),
                serde_json::json!({}),
            )
            .await;
            tracing::info!(log_type = "config", user_id = %user.id, site = %site.machine_name, plugin = %plugin, enabled, "site plugin switched");
            admin_form::submitted(state, &user, &form_state, &posted).await;
            let message = if enabled {
                UiMessage::new("{plugin} now runs on this site.")
            } else {
                UiMessage::new("{plugin} no longer runs on this site.")
            };
            back_to_site(session, &site.machine_name, message.arg("plugin", &plugin)).await
        }
        Err(e) => {
            tracing::error!(error = %e, "failed to switch a plugin on a site");
            render_server_error("The plugin could not be changed on this site.")
        }
    }
}

/// POST /admin/network/sites/{site}/plugins/assign
async fn assign_plugin(
    State(state): State<AppState>,
    session: Session,
    Path(machine_name): Path<String>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    switch_plugin(&state, &session, &machine_name, PostedForm(pairs), true).await
}

/// POST /admin/network/sites/{site}/plugins/unassign
async fn unassign_plugin(
    State(state): State<AppState>,
    session: Session,
    Path(machine_name): Path<String>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    switch_plugin(&state, &session, &machine_name, PostedForm(pairs), false).await
}

// =============================================================================
// Plugin policies
// =============================================================================

/// One catalogue plugin as the plugins page shows it.
#[derive(Debug, Serialize)]
struct PolicyRow {
    name: String,
    policy: &'static str,
    /// `every`, `none`, or `listed` (then `sites`).
    reach: &'static str,
    sites: Vec<String>,
}

fn policy_form(plugins: &[(String, SitePolicy)]) -> crate::form::Form {
    let options: Vec<(String, String)> = SitePolicy::ALL
        .iter()
        .map(|p| (p.as_str().to_string(), policy_label(*p).to_string()))
        .collect();
    let mut form = crate::form::Form::new(POLICY_FORM_ID).action(PLUGINS);
    for (weight, (plugin, policy)) in (0i32..).zip(plugins) {
        form = form.element(
            format!("{POLICY_FIELD}{plugin}"),
            FormElement::select(options.clone())
                .title(plugin.clone())
                .default_value(policy.as_str())
                .required()
                .weight(weight),
        );
        form = form.element(
            format!("{WAS_FIELD}{plugin}"),
            FormElement::hidden().default_value(policy.as_str()),
        );
    }
    form.element("op", FormElement::submit("Save policies").weight(i32::MAX))
}

/// The catalogue plugins enabled network wide, by name, with their policies.
fn catalogue(state: &AppState) -> Vec<(String, SitePolicy)> {
    let mut plugins: Vec<(String, SitePolicy)> = state
        .network_enabled_plugins()
        .into_iter()
        .map(|name| {
            let policy = site_plugins::policy_of(&name);
            (name, policy)
        })
        .collect();
    plugins.sort_by(|a, b| a.0.cmp(&b.0));
    plugins
}

async fn render_plugins(
    state: &AppState,
    session: &Session,
    user: &User,
    errors: &[ValidationError],
) -> Response {
    let plugins = catalogue(state);
    let sites = match tenant_service::list_sites(state.db()).await {
        Ok(sites) => sites,
        Err(e) => {
            tracing::error!(error = %e, "failed to list the sites");
            return render_server_error("The sites could not be loaded.");
        }
    };
    let names: std::collections::HashMap<uuid::Uuid, String> =
        sites.into_iter().map(|b| (b.id, b.machine_name)).collect();
    let rows: Vec<PolicyRow> = plugins
        .iter()
        .map(|(name, policy)| {
            let (reach, sites) = match policy {
                SitePolicy::Required => ("every", Vec::new()),
                SitePolicy::NetworkOnly => ("none", Vec::new()),
                SitePolicy::SiteChoice | SitePolicy::OperatorAssigned => {
                    let mut sites: Vec<String> = site_plugins::sites_running(name)
                        .into_iter()
                        .filter_map(|id| names.get(&id).cloned())
                        .collect();
                    sites.sort();
                    ("listed", sites)
                }
            };
            PolicyRow {
                name: name.clone(),
                policy: policy_label(*policy),
                reach,
                sites,
            }
        })
        .collect();
    let form_html =
        match admin_form::render(state, session, user, policy_form(&plugins), errors).await {
            Ok(html) => html,
            Err(response) => return response,
        };
    let viewer = super::helpers::user_context_for(state, user).await;
    let mut context = tera::Context::new();
    context.insert("plugins", &rows);
    context.insert("policy_form", &form_html);
    context.insert("path", PLUGINS);
    render_admin_template(state, &viewer, "admin/network-plugins.html", context).await
}

/// GET /admin/network/plugins
async fn list_plugins(State(state): State<AppState>, session: Session) -> Response {
    let user = match network_admin(&state, &session).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    render_plugins(&state, &session, &user, &[]).await
}

/// POST /admin/network/plugins: store each posted policy the administrator
/// changed from the one the form showed, all in one transaction. A plugin not
/// posted, or posted as shown, keeps its policy whatever it is now; a plugin
/// changed by someone else since the form was shown refuses the whole save,
/// which shows the form again with the current policies.
async fn save_policies(
    State(state): State<AppState>,
    session: Session,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let user = match network_admin(&state, &session).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let posted = PostedForm(pairs);
    let mut changes = Vec::new();
    let mut errors = Vec::new();
    for (key, value) in &posted.0 {
        let Some(plugin) = key.strip_prefix(POLICY_FIELD) else {
            continue;
        };
        if !state.is_network_enabled(plugin) {
            continue;
        }
        // The policy the form showed; a form without it is compared with
        // the policy in force.
        let was = posted
            .get(&format!("{WAS_FIELD}{plugin}"))
            .and_then(SitePolicy::parse)
            .unwrap_or_else(|| site_plugins::policy_of(plugin));
        match SitePolicy::parse(value) {
            Some(policy) if policy != was => {
                changes.push(site_plugins::PolicyChange {
                    plugin: plugin.to_string(),
                    was,
                    policy,
                });
            }
            Some(_) => {}
            None => errors.push(ValidationError::field(key.clone(), "Choose a policy.")),
        }
    }
    let form_state =
        match admin_form::check(&state, &session, &user, &posted, POLICY_FORM_ID, errors).await {
            Ok(form_state) => form_state,
            Err(Ok(errors)) => return render_plugins(&state, &session, &user, &errors).await,
            Err(Err(response)) => return response,
        };
    // A policy changes which sites run a plugin: its tap_disable runs where
    // it stops and its tap_enable where it starts (`plugin::lifecycle`).
    let warnings = match crate::plugin::lifecycle::set_policies(&state, &changes).await {
        Ok((_, warnings)) => warnings,
        Err(e) => {
            if let Some(site_plugins::PoliciesRefusal::Stale(plugins)) =
                e.downcast_ref::<site_plugins::PoliciesRefusal>()
            {
                let errors: Vec<ValidationError> = plugins
                    .iter()
                    .map(|plugin| {
                        ValidationError::field(
                            format!("{POLICY_FIELD}{plugin}"),
                            "Another administrator changed this policy after this page was \
                             loaded. Nothing was saved: the policies in force are shown.",
                        )
                    })
                    .collect();
                return render_plugins(&state, &session, &user, &errors).await;
            }
            tracing::error!(error = %e, "failed to set the plugins' site policies");
            return render_server_error("The policies could not be saved. None was changed.");
        }
    };
    for change in &changes {
        tracing::info!(log_type = "config", user_id = %user.id, plugin = %change.plugin, policy = %change.policy, "plugin site policy set");
    }
    admin_form::submitted(&state, &user, &form_state, &posted).await;
    flash::set(
        &session,
        flash::Level::Status,
        "The plugin policies have been saved.",
    )
    .await;
    for warning in warnings {
        flash::set(
            &session,
            flash::Level::Warning,
            UiMessage::new("{reason}").arg("reason", warning),
        )
        .await;
    }
    Redirect::to(PLUGINS).into_response()
}

/// The one statement behind the dashboard counts: sites, disabled sites and
/// site domains, none counting the network's own tenant. Built with SeaQuery,
/// which quotes the tenant id it inlines.
fn counts_sql() -> String {
    use sea_query::{Alias, Expr, Func, PostgresQueryBuilder, Query, SimpleExpr};
    let network = crate::models::DEFAULT_TENANT_ID;
    let count = |table: &str, column: &str, filter: Option<SimpleExpr>| -> SimpleExpr {
        let mut select = Query::select();
        select
            .expr(Func::count(Expr::cust("*")))
            .from(Alias::new(table))
            .and_where(Expr::col(Alias::new(column)).ne(network));
        if let Some(filter) = filter {
            select.and_where(filter);
        }
        SimpleExpr::SubQuery(
            None,
            Box::new(sea_query::SubQueryStatement::SelectStatement(select.take())),
        )
    };
    Query::select()
        .expr(count("tenant", "id", None))
        .expr(count(
            "tenant",
            "id",
            Some(Expr::col(Alias::new("status")).eq(false)),
        ))
        .expr(count("tenant_domain", "tenant_id", None))
        .to_string(PostgresQueryBuilder)
}

/// The Network card's lines on the network host's dashboard: how many sites
/// there are, how many of them are disabled, how many addresses route to a
/// site, and how many plugins are offered to sites.
///
/// The three database counts are one statement; the plugins are counted from
/// the policies held in memory. `None` when the statement fails, which the
/// dashboard shows as a card with no lines.
pub async fn dashboard_lines(state: &AppState) -> Option<Vec<super::admin_nav::StatusLine>> {
    use super::admin_nav::StatusLine;
    let sql = counts_sql();
    let (sites, disabled, domains): (i64, i64, i64) = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .fetch_one(state.db())
        .await
        .map_err(|e| tracing::warn!(error = %e, "failed to count the network's sites"))
        .ok()?;
    // Offered to sites: what a site's own roles are shown, as
    // `site_plugins::offered_to` lists it.
    let offered = state
        .network_enabled_plugins()
        .iter()
        .filter(|plugin| {
            matches!(
                site_plugins::policy_of(plugin),
                SitePolicy::SiteChoice | SitePolicy::Required
            )
        })
        .count() as i64;
    let line = |message: UiMessage, waiting: bool| StatusLine { message, waiting };
    Some(vec![
        line(
            UiMessage::new("{count} site").plural("{count} sites", sites),
            false,
        ),
        line(
            UiMessage::new("{count} site disabled").plural("{count} sites disabled", disabled),
            false,
        ),
        line(
            UiMessage::new("{count} domain").plural("{count} domains", domains),
            false,
        ),
        line(
            UiMessage::new("{count} plugin offered to sites")
                .plural("{count} plugins offered to sites", offered),
            false,
        ),
    ])
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn every_refusal_is_said_beside_its_field() {
        let cases = [
            (
                Refusal::MachineNameInvalid("X".into()),
                Some("machine_name"),
            ),
            (Refusal::MachineNameTaken("x".into()), Some("machine_name")),
            (
                Refusal::HostnameReserved {
                    hostname: "a".into(),
                    site: "b".into(),
                },
                Some("hostname"),
            ),
            (Refusal::CustomDomainReserved("a".into()), Some("hostname")),
            (
                Refusal::HostnameTaken {
                    hostname: "a".into(),
                    holder: "b".into(),
                },
                Some("hostname"),
            ),
            (Refusal::NoSuchUser(uuid::Uuid::nil()), Some("owner")),
            (Refusal::PrimaryDomain("a".into()), None),
        ];
        for (refusal, field) in cases {
            let error = refusal_error(&refusal, "hostname");
            assert_eq!(error.field.as_deref(), field, "{refusal:?}");
            // A fixed sentence, never the hostname or the other site's name.
            assert!(!error.message.contains(" b "), "{refusal:?}");
        }
    }

    #[test]
    fn every_policy_has_its_own_label() {
        let labels: std::collections::HashSet<&str> =
            SitePolicy::ALL.iter().map(|p| policy_label(*p)).collect();
        assert_eq!(labels.len(), SitePolicy::ALL.len());
    }
}
