//! The network administrator's blog screens (hosted tenancy part 11, BG4j):
//! `/admin/network/blogs` and `/admin/network/plugins`.
//!
//! On a `host` mode network's own host, a network administrator (`administer
//! site`) lists the blogs and creates one, and on a blog's page adds, removes
//! and makes primary its domains, adds and removes its members with their
//! blog roles, disables and enables it, and assigns the catalogue plugins a
//! blog may run. The plugins page sets each catalogue plugin's blog policy and
//! shows the blogs it runs on. See `docs/design/hosted-tenancy.md`, "Creating
//! a blog", "Disabling a blog", "Roles" and "Plugins per blog".
//!
//! Every change goes through the services the CLI (`trovato blog`, `trovato
//! plugin policy`) calls: [`crate::services::tenant_service`],
//! [`crate::services::blog_roles`] and [`crate::plugin::blog_plugins`], each of
//! which bumps the generations it affects, so every server applies it at
//! once, with no restart.
//!
//! The screens exist only on the network host in `host` mode: on a single
//! site and on a blog's own host every route answers the not found page, as
//! a path nothing serves does. Every form goes through the forms pipeline,
//! which checks its token.

use axum::extract::{Path, State};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Router};
use serde::Serialize;
use tower_sessions::Session;

use crate::content::submission::PostedForm;
use crate::form::{FormElement, ValidationError};
use crate::i18n::UiMessage;
use crate::middleware::TenantResolution;
use crate::models::User;
use crate::models::tenant::{Tenant, TenantDomain};
use crate::plugin::blog_plugins::{self, BlogPolicy};
use crate::services::blog_roles;
use crate::services::tenant_service::{self, Refusal};
use crate::state::AppState;

use super::admin_form;
use super::flash;
use super::helpers::{
    render_admin_template, render_not_found, render_server_error, require_permission,
};

/// What every route here takes: the network administrator's permission.
pub const PERMISSION: &str = "administer site";

/// The blog list.
const BLOGS: &str = "/admin/network/blogs";
/// The plugin policies.
const PLUGINS: &str = "/admin/network/plugins";

const CREATE_FORM_ID: &str = "network_blog_create_form";
const DOMAIN_FORM_ID: &str = "network_blog_domain_form";
const MEMBER_FORM_ID: &str = "network_blog_member_form";
/// The form every row button of a blog's page belongs to: each names it
/// with the `form` attribute and posts to its own action with `formaction`.
const ACTIONS_FORM_ID: &str = "network_blog_actions_form";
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
        .route("/admin/network/blogs", get(list_blogs).post(create_blog))
        .route("/admin/network/blogs/{blog}", get(show_blog))
        .route("/admin/network/blogs/{blog}/domains", post(add_domain))
        .route(
            "/admin/network/blogs/{blog}/domains/primary",
            post(set_primary_domain),
        )
        .route(
            "/admin/network/blogs/{blog}/domains/remove",
            post(remove_domain),
        )
        .route("/admin/network/blogs/{blog}/members", post(add_member))
        .route(
            "/admin/network/blogs/{blog}/members/remove",
            post(remove_member),
        )
        .route("/admin/network/blogs/{blog}/status", post(set_status))
        .route(
            "/admin/network/blogs/{blog}/plugins/assign",
            post(assign_plugin),
        )
        .route(
            "/admin/network/blogs/{blog}/plugins/unassign",
            post(unassign_plugin),
        )
        .route(
            "/admin/network/plugins",
            get(list_plugins).post(save_policies),
        )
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

/// The blog `machine_name`, or the not found page when no blog has the name
/// (the default tenant is the network itself, never a blog here). A failed
/// lookup is a server error, not a missing blog.
async fn blog_or_404(state: &AppState, machine_name: &str) -> Result<Tenant, Response> {
    match Tenant::find_by_machine_name(state.db(), machine_name).await {
        Ok(Some(tenant)) if tenant.id != crate::models::DEFAULT_TENANT_ID => Ok(tenant),
        Ok(_) => Err(render_not_found()),
        Err(e) => {
            tracing::error!(error = %e, blog = %machine_name, "failed to load a blog");
            Err(render_server_error("The blog could not be loaded."))
        }
    }
}

/// The address of the blog `machine_name`'s page.
fn blog_path(machine_name: &str) -> String {
    format!("{BLOGS}/{machine_name}")
}

/// A posted field, trimmed.
fn field(posted: &PostedForm, name: &str) -> String {
    posted.get(name).unwrap_or_default().trim().to_string()
}

/// The message the screens show for `refusal`: what `trovato blog domain`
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
            "The machine name names the blog's address, so it may not contain _. Use - instead.",
        ),
        Refusal::MachineNameReserved(_) => ValidationError::field(
            "machine_name",
            "This machine name is reserved for the network.",
        ),
        Refusal::MachineNameTaken(_) => ValidationError::field(
            "machine_name",
            "A blog with this machine name already exists.",
        ),
        Refusal::NetworkHost(_) => ValidationError::field(
            "machine_name",
            "This machine name would make the blog's address the network's own host.",
        ),
        Refusal::HostnameInvalid(_) => {
            ValidationError::field(domain_field, "Enter a hostname, such as blog.example.org.")
        }
        Refusal::HostnameReserved { .. } | Refusal::CustomDomainReserved(_) => {
            ValidationError::field(
                domain_field,
                "This domain is reserved: it is the base domain or under it, the network host, or a special use name.",
            )
        }
        Refusal::HostnameTaken { .. } => {
            ValidationError::field(domain_field, "A blog already answers on this domain.")
        }
        Refusal::NotADomainOfBlog { .. } => {
            ValidationError::form("That domain is not one of this blog's domains.")
        }
        Refusal::PrimaryDomain(_) => ValidationError::form(
            "The primary domain cannot be removed. Make another domain primary first.",
        ),
        Refusal::NoSuchBlog(_) => ValidationError::form("No blog has this machine name."),
        Refusal::NoSuchUser(_) => {
            ValidationError::field("owner", "No account has this username or email address.")
        }
    }
}

/// The account `name_or_mail` names: its exact username, else its email
/// address. The network administrator may learn whether an account exists.
/// The anonymous account is never found: it is nobody.
async fn find_account(state: &AppState, name_or_mail: &str) -> anyhow::Result<Option<User>> {
    let user = match User::find_by_name(state.db(), name_or_mail).await? {
        Some(user) => Some(user),
        None => User::find_by_mail(state.db(), name_or_mail).await?,
    };
    Ok(user.filter(|user| !user.id.is_nil()))
}

/// How a policy is named on the screens.
fn policy_label(policy: BlogPolicy) -> &'static str {
    match policy {
        BlogPolicy::BlogChoice => "Each blog chooses",
        BlogPolicy::Required => "Required on every blog",
        BlogPolicy::NetworkOnly => "Network only",
        BlogPolicy::OperatorAssigned => "Assigned by the network",
    }
}

// =============================================================================
// The blog list and creating a blog
// =============================================================================

/// What the create form shows: what was posted, or nothing yet.
#[derive(Debug, Default)]
struct CreateValues {
    machine_name: String,
    name: String,
    owner: String,
    domain: String,
}

fn create_form(values: &CreateValues) -> crate::form::Form {
    crate::form::Form::new(CREATE_FORM_ID)
        .action(BLOGS)
        .element(
            "machine_name",
            FormElement::textfield()
                .title("Machine name")
                .description(
                    "Lowercase letters, digits and -. It names the blog's address under the base domain, and cannot be changed later.",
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
                .title("Owner")
                .description(
                    "The exact username or email address of the account that owns the blog. It holds the blog's owner role.",
                )
                .default_value(values.owner.clone())
                .max_length(254)
                .required()
                .weight(2),
        )
        .element(
            "domain",
            FormElement::textfield()
                .title("Custom domain")
                .description(
                    "Optional. A further domain the blog answers on, such as blog.example.org, besides its address under the base domain.",
                )
                .default_value(values.domain.clone())
                .max_length(255)
                .weight(3),
        )
        .element("op", FormElement::submit("Create blog").weight(10))
}

/// One blog as the list shows it.
#[derive(Debug, Serialize)]
struct BlogRow {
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
    let blogs = match tenant_service::list_blogs(state.db()).await {
        Ok(blogs) => blogs,
        Err(e) => {
            tracing::error!(error = %e, "failed to list the blogs");
            return render_server_error("The blogs could not be loaded.");
        }
    };
    let rows: Vec<BlogRow> = blogs
        .iter()
        .map(|blog| BlogRow {
            name: blog.name.clone(),
            machine_name: blog.machine_name.clone(),
            enabled: blog.enabled,
            primary_domain: blog.primary_domain().map(str::to_string),
            members: blog.members,
        })
        .collect();
    let form_html =
        match admin_form::render(state, session, user, create_form(values), errors).await {
            Ok(html) => html,
            Err(response) => return response,
        };
    let viewer = super::helpers::user_context_for(state, user).await;
    let mut context = tera::Context::new();
    context.insert("blogs", &rows);
    context.insert("create_form", &form_html);
    context.insert("base_domain", &state.runtime().base_domain);
    context.insert("path", BLOGS);
    render_admin_template(state, &viewer, "admin/network-blogs.html", context).await
}

/// GET /admin/network/blogs
async fn list_blogs(State(state): State<AppState>, session: Session) -> Response {
    let user = match network_admin(&state, &session).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    render_list(&state, &session, &user, &CreateValues::default(), &[]).await
}

/// POST /admin/network/blogs: create a blog.
async fn create_blog(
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
                tracing::error!(error = %e, "failed to look up a blog");
                return render_server_error("The blog could not be created.");
            }
        }
    }
    if values.name.is_empty() {
        errors.push(ValidationError::field("name", "Enter a display name."));
    }
    let mut owner = None;
    if values.owner.is_empty() {
        errors.push(ValidationError::field(
            "owner",
            "Enter the owner's username or email address.",
        ));
    } else {
        match find_account(&state, &values.owner).await {
            Ok(Some(account)) => owner = Some(account),
            Ok(None) => errors.push(refusal_error(
                &Refusal::NoSuchUser(uuid::Uuid::nil()),
                "domain",
            )),
            Err(e) => {
                tracing::error!(error = %e, "failed to look up the owner");
                return render_server_error("The blog could not be created.");
            }
        }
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
                    return render_server_error("The blog could not be created.");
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
    let Some(owner) = owner else {
        // `check` passed, so the owner was found.
        return render_server_error("The blog could not be created.");
    };
    match tenant_service::create_blog(
        state.db(),
        &values.name,
        &values.machine_name,
        owner.id,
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
                blog = %created.tenant.machine_name,
                "blog created"
            );
            state.permissions().invalidate_all();
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            flash::set(
                &session,
                flash::Level::Status,
                UiMessage::new("The blog {name} has been created.").arg("name", &values.name),
            )
            .await;
            Redirect::to(&blog_path(&created.tenant.machine_name)).into_response()
        }
        Err(e) => match e.downcast_ref::<Refusal>() {
            // Taken meanwhile by another request.
            Some(refusal) => {
                let errors = vec![refusal_error(refusal, "domain")];
                render_list(&state, &session, &user, &values, &errors).await
            }
            None => {
                tracing::error!(error = %e, "failed to create a blog");
                render_server_error("The blog could not be created.")
            }
        },
    }
}

// =============================================================================
// One blog: domains, members, state and plugins
// =============================================================================

fn domain_form(machine_name: &str, value: &str) -> crate::form::Form {
    crate::form::Form::new(DOMAIN_FORM_ID)
        .action(format!("{}/domains", blog_path(machine_name)))
        .element(
            "hostname",
            FormElement::textfield()
                .title("Domain")
                .description(
                    "A hostname the blog answers on as well, such as blog.example.org. Point its DNS at the network first.",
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
        .action(format!("{}/members", blog_path(machine_name)))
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
                .title("Roles on this blog")
                .description("The member holds each role chosen, on this blog only.")
                .default_value(serde_json::json!(values.roles))
                .data_options()
                .required()
                .weight(1),
        )
        .element("op", FormElement::submit("Add member").weight(10))
}

/// One member as the blog's page shows them.
#[derive(Debug, Serialize)]
struct MemberRow {
    user_id: String,
    name: String,
    mail: String,
    roles: Vec<String>,
}

/// One catalogue plugin a blog may be given, as the blog's page shows it.
#[derive(Debug, Serialize)]
struct BlogPluginRow {
    name: String,
    policy: &'static str,
    runs: bool,
}

/// One domain as the blog's page shows it.
#[derive(Debug, Serialize)]
struct DomainRow {
    hostname: String,
    is_primary: bool,
}

/// The errors and values of the blog page's two forms, when one is shown
/// again.
#[derive(Debug, Default)]
struct BlogForms<'a> {
    domain: &'a str,
    domain_errors: &'a [ValidationError],
    member: MemberValues,
    member_errors: &'a [ValidationError],
}

async fn render_blog(
    state: &AppState,
    session: &Session,
    user: &User,
    blog: &Tenant,
    forms: BlogForms<'_>,
) -> Response {
    let db = state.db();
    let loaded = async {
        anyhow::Ok((
            tenant_service::domains_of(db, blog.id).await?,
            blog_roles::list_members(db, blog.id).await?,
            blog_roles::list_roles(db, blog.id).await?,
        ))
    }
    .await;
    let (domains, members, mut roles) = match loaded {
        Ok(loaded) => loaded,
        Err(e) => {
            tracing::error!(error = %e, blog = %blog.machine_name, "failed to load a blog");
            return render_server_error("The blog could not be loaded.");
        }
    };
    // Everyone holds the implicit roles; nobody is assigned them.
    roles.retain(|role| !blog_roles::is_implicit(role));
    let mut plugins: Vec<BlogPluginRow> = state
        .network_enabled_plugins()
        .into_iter()
        .filter_map(|name| {
            let policy = blog_plugins::policy_of(&name);
            matches!(
                policy,
                BlogPolicy::BlogChoice | BlogPolicy::OperatorAssigned
            )
            .then(|| BlogPluginRow {
                runs: blog_plugins::active_on(blog.id, &name),
                name,
                policy: policy_label(policy),
            })
        })
        .collect();
    plugins.sort_by(|a, b| a.name.cmp(&b.name));

    let path = blog_path(&blog.machine_name);
    let domain_html = match admin_form::render(
        state,
        session,
        user,
        domain_form(&blog.machine_name, forms.domain),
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
        member_form(&blog.machine_name, &roles, &forms.member),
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
    context.insert("blog_name", &blog.name);
    context.insert("machine_name", &blog.machine_name);
    context.insert("enabled", &blog.status);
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
    context.insert("blog_path", &path);
    context.insert("path", &path);
    render_admin_template(state, &viewer, "admin/network-blog.html", context).await
}

/// GET /admin/network/blogs/{blog}
async fn show_blog(
    State(state): State<AppState>,
    session: Session,
    Path(machine_name): Path<String>,
) -> Response {
    let user = match network_admin(&state, &session).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let blog = match blog_or_404(&state, &machine_name).await {
        Ok(blog) => blog,
        Err(response) => return response,
    };
    render_blog(&state, &session, &user, &blog, BlogForms::default()).await
}

/// POST /admin/network/blogs/{blog}/domains: add a domain.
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
    let blog = match blog_or_404(&state, &machine_name).await {
        Ok(blog) => blog,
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
        let (state, session, user, blog, hostname) = (&state, &session, &user, &blog, &hostname);
        async move {
            let forms = BlogForms {
                domain: hostname,
                domain_errors: &errors,
                ..BlogForms::default()
            };
            render_blog(state, session, user, blog, forms).await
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
        &blog.machine_name,
        &hostname,
        base_domain,
        network_host,
    )
    .await
    {
        Ok(added) => {
            tracing::info!(log_type = "config", user_id = %user.id, blog = %blog.machine_name, domain = %added, "blog domain added");
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            flash::set(
                &session,
                flash::Level::Status,
                UiMessage::new("The domain {domain} has been added.").arg("domain", &added),
            )
            .await;
            Redirect::to(&blog_path(&blog.machine_name)).into_response()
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

/// Check a submission of the blog page's row buttons, for the blog named in
/// the address: the network administrator, the blog, and the form's state.
async fn row_action(
    state: &AppState,
    session: &Session,
    machine_name: &str,
    posted: &PostedForm,
) -> Result<(User, Tenant, crate::form::FormState), Response> {
    let user = network_admin(state, session).await?;
    let blog = blog_or_404(state, machine_name).await?;
    match admin_form::check(state, session, &user, posted, ACTIONS_FORM_ID, Vec::new()).await {
        Ok(form_state) => Ok((user, blog, form_state)),
        Err(Ok(errors)) => Err(admin_form::refused(&errors)),
        Err(Err(response)) => Err(response),
    }
}

/// After a row action: the outcome as a status message, back to the blog's
/// page.
async fn back_to_blog(session: &Session, machine_name: &str, message: UiMessage) -> Response {
    flash::set(session, flash::Level::Status, message).await;
    Redirect::to(&blog_path(machine_name)).into_response()
}

/// The refusal of a row action as an error message on the blog's page, or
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
            back_to_blog(session, machine_name, UiMessage::new(message).error()).await
        }
        None => {
            tracing::error!(error = %e, "{failure}");
            render_server_error(failure)
        }
    }
}

/// POST /admin/network/blogs/{blog}/domains/primary: make a domain primary.
async fn set_primary_domain(
    State(state): State<AppState>,
    session: Session,
    Path(machine_name): Path<String>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let (user, blog, form_state) = match row_action(&state, &session, &machine_name, &posted).await
    {
        Ok(checked) => checked,
        Err(response) => return response,
    };
    let hostname = field(&posted, "hostname");
    match tenant_service::set_primary_domain(state.db(), &blog.machine_name, &hostname).await {
        Ok(_) => {
            tracing::info!(log_type = "config", user_id = %user.id, blog = %blog.machine_name, domain = %hostname, "blog primary domain set");
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            back_to_blog(
                &session,
                &blog.machine_name,
                UiMessage::new("{domain} is now the blog's primary domain.")
                    .arg("domain", &hostname),
            )
            .await
        }
        Err(e) => {
            row_refused(
                &session,
                &blog.machine_name,
                &e,
                "The primary domain could not be changed.",
            )
            .await
        }
    }
}

/// POST /admin/network/blogs/{blog}/domains/remove: remove a domain.
async fn remove_domain(
    State(state): State<AppState>,
    session: Session,
    Path(machine_name): Path<String>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let (user, blog, form_state) = match row_action(&state, &session, &machine_name, &posted).await
    {
        Ok(checked) => checked,
        Err(response) => return response,
    };
    let hostname = field(&posted, "hostname");
    match tenant_service::remove_domain(state.db(), &blog.machine_name, &hostname).await {
        Ok(removed) => {
            tracing::info!(log_type = "config", user_id = %user.id, blog = %blog.machine_name, domain = %removed, "blog domain removed");
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            back_to_blog(
                &session,
                &blog.machine_name,
                UiMessage::new("The domain {domain} has been removed.").arg("domain", &removed),
            )
            .await
        }
        Err(e) => {
            row_refused(
                &session,
                &blog.machine_name,
                &e,
                "The domain could not be removed.",
            )
            .await
        }
    }
}

/// POST /admin/network/blogs/{blog}/members: add a member.
///
/// Answers the same whether or not an account has the name given
/// ([`blog_roles::add_member`]): the same status, the same message.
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
    let blog = match blog_or_404(&state, &machine_name).await {
        Ok(blog) => blog,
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
    let roles = match blog_roles::list_roles(state.db(), blog.id).await {
        Ok(mut roles) => {
            roles.retain(|role| !blog_roles::is_implicit(role));
            roles
        }
        Err(e) => {
            tracing::error!(error = %e, "failed to list a blog's roles");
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
            "Choose only roles of this blog.",
        ));
    }
    let form_state =
        match admin_form::check(&state, &session, &user, &posted, MEMBER_FORM_ID, errors).await {
            Ok(form_state) => form_state,
            Err(Ok(errors)) => {
                let forms = BlogForms {
                    member: values,
                    member_errors: &errors,
                    ..BlogForms::default()
                };
                return render_blog(&state, &session, &user, &blog, forms).await;
            }
            Err(Err(response)) => return response,
        };
    let chosen: Vec<&str> = values.roles.iter().map(String::as_str).collect();
    if let Err(e) =
        blog_roles::add_member(state.db(), &blog.machine_name, &values.account, &chosen).await
    {
        tracing::error!(error = %e, "failed to add a blog member");
        return render_server_error("The member could not be added.");
    }
    state.permissions().invalidate_all();
    tracing::info!(log_type = "config", user_id = %user.id, blog = %blog.machine_name, "blog member added");
    admin_form::submitted(&state, &user, &form_state, &posted).await;
    back_to_blog(
        &session,
        &blog.machine_name,
        UiMessage::new(
            "If an account has that username or email address, it is now a member of this blog with the roles chosen.",
        ),
    )
    .await
}

/// POST /admin/network/blogs/{blog}/members/remove: remove a member.
async fn remove_member(
    State(state): State<AppState>,
    session: Session,
    Path(machine_name): Path<String>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let (user, blog, form_state) = match row_action(&state, &session, &machine_name, &posted).await
    {
        Ok(checked) => checked,
        Err(response) => return response,
    };
    let Ok(member) = field(&posted, "user_id").parse::<uuid::Uuid>() else {
        return back_to_blog(
            &session,
            &blog.machine_name,
            UiMessage::new("That account is not a member of this blog.").error(),
        )
        .await;
    };
    match blog_roles::remove_member(state.db(), &blog.machine_name, member).await {
        Ok(removed) => {
            state.permissions().invalidate_all();
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            let message = if removed {
                tracing::info!(log_type = "config", user_id = %user.id, blog = %blog.machine_name, member = %member, "blog member removed");
                UiMessage::new("The member has been removed from this blog.")
            } else {
                UiMessage::new("That account is not a member of this blog.").error()
            };
            back_to_blog(&session, &blog.machine_name, message).await
        }
        Err(e) => {
            row_refused(
                &session,
                &blog.machine_name,
                &e,
                "The member could not be removed.",
            )
            .await
        }
    }
}

/// POST /admin/network/blogs/{blog}/status: disable (`enabled=0`) or enable
/// (`enabled=1`) the blog.
async fn set_status(
    State(state): State<AppState>,
    session: Session,
    Path(machine_name): Path<String>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let (user, blog, form_state) = match row_action(&state, &session, &machine_name, &posted).await
    {
        Ok(checked) => checked,
        Err(response) => return response,
    };
    // Only the two buttons' values: anything else changes nothing.
    let enabled = match field(&posted, "enabled").as_str() {
        "1" => true,
        "0" => false,
        _ => {
            return back_to_blog(
                &session,
                &blog.machine_name,
                UiMessage::new("Choose to enable or disable the blog.").error(),
            )
            .await;
        }
    };
    match blog_roles::set_enabled(state.db(), &blog.machine_name, enabled).await {
        Ok(_) => {
            tracing::info!(log_type = "config", user_id = %user.id, blog = %blog.machine_name, enabled, "blog state changed");
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            let message = if enabled {
                "The blog has been enabled."
            } else {
                "The blog has been disabled: it answers only its own members."
            };
            back_to_blog(&session, &blog.machine_name, UiMessage::new(message)).await
        }
        Err(e) => {
            row_refused(
                &session,
                &blog.machine_name,
                &e,
                "The blog's state could not be changed.",
            )
            .await
        }
    }
}

/// Assign (`enabled`) or unassign a catalogue plugin on a blog.
async fn switch_plugin(
    state: &AppState,
    session: &Session,
    machine_name: &str,
    posted: PostedForm,
    enabled: bool,
) -> Response {
    let (user, blog, form_state) = match row_action(state, session, machine_name, &posted).await {
        Ok(checked) => checked,
        Err(response) => return response,
    };
    let plugin = field(&posted, "plugin");
    let assignable = state.is_network_enabled(&plugin)
        && matches!(
            blog_plugins::policy_of(&plugin),
            BlogPolicy::BlogChoice | BlogPolicy::OperatorAssigned
        );
    if !assignable {
        return back_to_blog(
            session,
            &blog.machine_name,
            UiMessage::new(
                "That plugin cannot be assigned to a blog: it is not enabled on the network, or its policy is required or network only.",
            )
            .error(),
        )
        .await;
    }
    let switched = if enabled {
        let menus: Vec<_> = state.menu_registry().all().cloned().collect();
        blog_plugins::enable_for_blog(
            state.db(),
            &blog.machine_name,
            &plugin,
            &menus,
            &state.plugin_route_skips(),
        )
        .await
    } else {
        blog_plugins::set_for_blog(state.db(), &blog.machine_name, &plugin, false).await
    };
    if let Err(e) = &switched
        && let Some(taken) = e.downcast_ref::<blog_plugins::RouteShapeTaken>()
    {
        return back_to_blog(
            session,
            &blog.machine_name,
            UiMessage::new(
                "{plugin} cannot run on this blog: {other} already serves {route} here. Unassign {other} from this blog first.",
            )
            .arg("plugin", &plugin)
            .arg("other", &taken.other)
            .arg("route", &taken.route)
            .error(),
        )
        .await;
    }
    match switched {
        Ok(_) => {
            tracing::info!(log_type = "config", user_id = %user.id, blog = %blog.machine_name, plugin = %plugin, enabled, "blog plugin switched");
            admin_form::submitted(state, &user, &form_state, &posted).await;
            let message = if enabled {
                UiMessage::new("{plugin} now runs on this blog.")
            } else {
                UiMessage::new("{plugin} no longer runs on this blog.")
            };
            back_to_blog(session, &blog.machine_name, message.arg("plugin", &plugin)).await
        }
        Err(e) => {
            tracing::error!(error = %e, "failed to switch a plugin on a blog");
            render_server_error("The plugin could not be changed on this blog.")
        }
    }
}

/// POST /admin/network/blogs/{blog}/plugins/assign
async fn assign_plugin(
    State(state): State<AppState>,
    session: Session,
    Path(machine_name): Path<String>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    switch_plugin(&state, &session, &machine_name, PostedForm(pairs), true).await
}

/// POST /admin/network/blogs/{blog}/plugins/unassign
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
    /// `every`, `none`, or `listed` (then `blogs`).
    reach: &'static str,
    blogs: Vec<String>,
}

fn policy_form(plugins: &[(String, BlogPolicy)]) -> crate::form::Form {
    let options: Vec<(String, String)> = BlogPolicy::ALL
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
fn catalogue(state: &AppState) -> Vec<(String, BlogPolicy)> {
    let mut plugins: Vec<(String, BlogPolicy)> = state
        .network_enabled_plugins()
        .into_iter()
        .map(|name| {
            let policy = blog_plugins::policy_of(&name);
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
    let blogs = match tenant_service::list_blogs(state.db()).await {
        Ok(blogs) => blogs,
        Err(e) => {
            tracing::error!(error = %e, "failed to list the blogs");
            return render_server_error("The blogs could not be loaded.");
        }
    };
    let names: std::collections::HashMap<uuid::Uuid, String> =
        blogs.into_iter().map(|b| (b.id, b.machine_name)).collect();
    let rows: Vec<PolicyRow> = plugins
        .iter()
        .map(|(name, policy)| {
            let (reach, blogs) = match policy {
                BlogPolicy::Required => ("every", Vec::new()),
                BlogPolicy::NetworkOnly => ("none", Vec::new()),
                BlogPolicy::BlogChoice | BlogPolicy::OperatorAssigned => {
                    let mut blogs: Vec<String> = blog_plugins::blogs_running(name)
                        .into_iter()
                        .filter_map(|id| names.get(&id).cloned())
                        .collect();
                    blogs.sort();
                    ("listed", blogs)
                }
            };
            PolicyRow {
                name: name.clone(),
                policy: policy_label(*policy),
                reach,
                blogs,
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
            .and_then(BlogPolicy::parse)
            .unwrap_or_else(|| blog_plugins::policy_of(plugin));
        match BlogPolicy::parse(value) {
            Some(policy) if policy != was => {
                changes.push(blog_plugins::PolicyChange {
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
    match blog_plugins::set_policies(state.db(), &changes).await {
        Ok(_) => {}
        Err(e) => {
            if let Some(blog_plugins::PoliciesRefusal::Stale(plugins)) =
                e.downcast_ref::<blog_plugins::PoliciesRefusal>()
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
            tracing::error!(error = %e, "failed to set the plugins' blog policies");
            return render_server_error("The policies could not be saved. None was changed.");
        }
    }
    for change in &changes {
        tracing::info!(log_type = "config", user_id = %user.id, plugin = %change.plugin, policy = %change.policy, "plugin blog policy set");
    }
    admin_form::submitted(&state, &user, &form_state, &posted).await;
    flash::set(
        &session,
        flash::Level::Status,
        "The plugin policies have been saved.",
    )
    .await;
    Redirect::to(PLUGINS).into_response()
}

/// The one statement behind the dashboard counts: blogs, disabled blogs and
/// blog domains, none counting the network's own tenant. Built with SeaQuery,
/// which quotes the tenant id it inlines.
fn counts_sql() -> String {
    use sea_query::{Alias, Expr, Func, PostgresQueryBuilder, Query, SimpleExpr};
    let network = crate::models::DEFAULT_TENANT_ID;
    let count = |table: &str, column: &str, filter: Option<SimpleExpr>| -> SimpleExpr {
        let mut select = Query::select();
        select
            .expr(Func::count(Expr::col(Alias::new("*"))))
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

/// The Network card's lines on the network host's dashboard: how many blogs
/// there are, how many of them are disabled, how many addresses route to a
/// blog, and how many plugins are offered to blogs.
///
/// The three database counts are one statement; the plugins are counted from
/// the policies held in memory. `None` when the statement fails, which the
/// dashboard shows as a card with no lines.
pub async fn dashboard_lines(state: &AppState) -> Option<Vec<super::admin_nav::StatusLine>> {
    use super::admin_nav::StatusLine;
    let sql = counts_sql();
    let (blogs, disabled, domains): (i64, i64, i64) = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .fetch_one(state.db())
        .await
        .map_err(|e| tracing::warn!(error = %e, "failed to count the network's blogs"))
        .ok()?;
    // Offered to blogs: what a blog's own roles are shown, as
    // `blog_plugins::offered_to` lists it.
    let offered = state
        .network_enabled_plugins()
        .iter()
        .filter(|plugin| {
            matches!(
                blog_plugins::policy_of(plugin),
                BlogPolicy::BlogChoice | BlogPolicy::Required
            )
        })
        .count() as i64;
    let line = |message: UiMessage, waiting: bool| StatusLine { message, waiting };
    Some(vec![
        line(
            UiMessage::new("{count} blog").plural("{count} blogs", blogs),
            false,
        ),
        line(
            UiMessage::new("{count} blog disabled").plural("{count} blogs disabled", disabled),
            false,
        ),
        line(
            UiMessage::new("{count} domain").plural("{count} domains", domains),
            false,
        ),
        line(
            UiMessage::new("{count} plugin offered to blogs")
                .plural("{count} plugins offered to blogs", offered),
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
                    blog: "b".into(),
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
            // A fixed sentence, never the hostname or the other blog's name.
            assert!(!error.message.contains(" b "), "{refusal:?}");
        }
    }

    #[test]
    fn every_policy_has_its_own_label() {
        let labels: std::collections::HashSet<&str> =
            BlogPolicy::ALL.iter().map(|p| policy_label(*p)).collect();
        assert_eq!(labels.len(), BlogPolicy::ALL.len());
    }
}
