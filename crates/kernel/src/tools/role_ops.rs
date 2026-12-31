//! The role tools (BG145): list, add, rename and delete a role, and set what
//! it holds.
//!
//! Each acts on the roles of where it is called. On the network host and on a
//! single site those are the network's, for a holder of `administer users`;
//! on a site's own host they are that site's own, for a holder of `administer
//! site members`. A role of anywhere else is no role at all, whatever its id.
//!
//! Who may change what is decided here and nowhere else, by the one rule of
//! [`Authority`]: the role screens (`routes::admin_user`) call these tools, so
//! a form and an MCP client meet the same refusals. What no caller may do to a
//! site's role is refused under them, by [`site_roles`], where the command
//! line meets it too.

use std::collections::HashSet;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::builtin::internal;
use super::definition::{Description, Effect, Tool, ToolContext};
use super::error::ToolError;
use super::principal::{Channel, Credential};
use super::registry::{Registry, RegistryError};
use crate::i18n::UiMessage;
use crate::models::Role;
use crate::models::role::well_known::{
    ANONYMOUS_MACHINE_NAME, ANONYMOUS_ROLE_ID, AUTHENTICATED_ROLE_ID,
};
use crate::models::role::{
    ANONYMOUS_NO_FACTOR, LastAdministrator, RetiredPermission, machine_name_from_label,
    refuse_retired, site_role_may_hold,
};
use crate::services::audit::AuditActor;
use crate::services::people::{ADMINISTER_SITE_MEMBERS, ADMINISTER_USERS, Authority, site};
use crate::services::permission_grid::grid_permissions;
use crate::services::site_roles::{self, RoleRefused, english};
use crate::state::AppState;

/// The name of the list.
pub const ROLE_LIST: &str = "role_list";
/// The name of the add.
pub const ROLE_CREATE: &str = "role_create";
/// The name of the change of a label.
pub const ROLE_UPDATE: &str = "role_update";
/// The name of the permission grid's save.
pub const ROLE_PERMISSIONS_SET: &str = "role_permissions_set";
/// The name of the delete.
pub const ROLE_DELETE: &str = "role_delete";

/// The refusal of a deletion for what the role carries.
pub const DELETE_NOT_COVERED: &str =
    "You may not delete a role carrying permissions you do not hold.";
/// The refusal of a new label for what the role carries.
pub const RENAME_NOT_COVERED: &str =
    "You may not rename a role carrying permissions you do not hold.";

/// Why the second factor setting is not somebody's to change.
pub const FACTOR_NOT_COVERED: &str =
    "Only an administrator may change whether a role requires a second factor.";

/// Why a role that requires a second factor is not somebody's to delete.
pub const DELETE_REQUIRES_FACTOR: &str =
    "Only an administrator may delete a role that requires a second factor.";

/// Why it cannot be turned on where nobody could set a factor up.
pub const NO_FACTOR_POSSIBLE: &str = "Nobody could set up a second factor here, so whoever holds \
     the role would be locked out: this server has no ENCRYPTION_KEY, and passkeys do not work \
     at this address.";

/// The every permission setting: the network's alone.
const NETWORK_ONLY_PROPERTIES: &[&str] = &["is_admin"];

/// Register the role tools.
pub(super) fn register(registry: &mut Registry) -> Result<(), RegistryError> {
    registry.register(role_list())?;
    registry.register(role_create())?;
    registry.register(role_update())?;
    registry.register(role_permissions_set())?;
    registry.register(role_delete())?;
    Ok(())
}

fn no_role() -> ToolError {
    ToolError::not_found("no such role")
}

/// A service's refusal as the tool's, or the failure it is.
fn service_error(e: anyhow::Error) -> ToolError {
    if let Some(refused) = e.downcast_ref::<RoleRefused>() {
        let message = refused.to_string();
        return match refused {
            RoleRefused::NotFound => no_role(),
            RoleRefused::Label(_) => ToolError::invalid("/label", message),
            RoleRefused::MachineName(_) => ToolError::invalid("/machine_name", message),
            RoleRefused::Permission(_) => ToolError::invalid("/roles", message),
            RoleRefused::Kept(_) => ToolError::invalid("/id", message),
        };
    }
    if let Some(retired) = e.downcast_ref::<RetiredPermission>() {
        return ToolError::invalid("/roles", retired.to_string());
    }
    if let Some(last) = e.downcast_ref::<LastAdministrator>() {
        return ToolError::forbidden(last.to_string());
    }
    internal(e)
}

/// Run a service's write with the caller as the account its events name,
/// whatever task the call runs on.
pub(super) async fn as_caller<F: Future>(ctx: &ToolContext, write: F) -> F::Output {
    AuditActor {
        user_id: Some(ctx.user.id),
        ..AuditActor::current()
    }
    .scope(write)
    .await
}

/// Drop what this server cached of the site's permissions, after a committed
/// write to its roles. The write told every other server; this one answers the
/// next request with the change. The network's role service does its own.
pub(super) fn changed_here(state: &AppState) {
    if let Some(site) = site() {
        state.permissions().clear_local_tenant(site);
    }
}

/// A role the caller may name here, with what it holds.
struct Found {
    role: Role,
    permissions: Vec<String>,
}

/// The role `id` of here: this site's own, or the network's.
async fn find(state: &AppState, id: Uuid) -> Result<Found, ToolError> {
    let found = match site() {
        Some(site) => site_roles::site_roles(state.db(), site, Some(id))
            .await
            .map_err(internal)?
            .pop()
            .map(|r| Found {
                role: r.role,
                permissions: r.permissions,
            }),
        None => match state.roles().find_by_id(id).await.map_err(internal)? {
            Some(role) => Some(Found {
                role,
                permissions: state.roles().get_permissions(id).await.map_err(internal)?,
            }),
            None => None,
        },
    };
    found.ok_or_else(no_role)
}

// =============================================================================
// List
// =============================================================================

#[derive(Debug, Deserialize, JsonSchema)]
struct ListInput {}

/// One role.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct RoleOutput {
    /// The role's id.
    pub id: Uuid,
    /// The name everything refers to it by; it never changes.
    pub machine_name: String,
    /// The name people read.
    pub label: String,
    /// How many accounts are assigned it. Nobody is assigned the anonymous
    /// and authenticated roles: everyone they name holds them.
    pub members: i64,
    /// The permissions it holds.
    pub permissions: Vec<String>,
    /// Whether it has every permission, whatever it lists.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_admin: Option<bool>,
    /// Whether whoever holds it must have a second factor to sign in.
    pub requires_second_factor: bool,
    /// Whether somebody ticked that on by hand, rather than the role having
    /// it by default (B676): only then does deleting it take a person.
    #[serde(skip)]
    pub requires_factor_by_hand: bool,
}

#[derive(Debug, Serialize, JsonSchema)]
struct ListOutput {
    /// The roles, by label.
    roles: Vec<RoleOutput>,
}

/// The roles of here, by label.
///
/// # Errors
///
/// When they cannot be read.
pub async fn list(state: &AppState) -> anyhow::Result<Vec<RoleOutput>> {
    let mut out = Vec::new();
    if let Some(site) = site() {
        // What the owner role holds is every permission there is here, not
        // what it lists.
        let mut every: Vec<String> = grid_permissions(state)
            .await
            .into_iter()
            .map(|p| p.name)
            .collect();
        every.sort_unstable();
        every.dedup();
        for mut found in site_roles::site_roles(state.db(), site, None).await? {
            if site_roles::holds_everything(&found.role.machine_name) {
                found.permissions.clone_from(&every);
            }
            out.push(RoleOutput {
                requires_second_factor: found.role.requires_factor(),
                requires_factor_by_hand: found.role.requires_factor_by_hand(),
                id: found.role.id,
                machine_name: found.role.machine_name,
                label: found.role.name,
                members: found.members,
                permissions: found.permissions,
                is_admin: None,
            });
        }
        return Ok(out);
    }
    for role in state.roles().list().await? {
        out.push(RoleOutput {
            requires_second_factor: role.requires_factor(),
            requires_factor_by_hand: role.requires_factor_by_hand(),
            id: role.id,
            members: state.roles().member_count(role.id).await?,
            permissions: state.roles().get_permissions(role.id).await?,
            machine_name: role.machine_name,
            label: role.name,
            is_admin: Some(role.is_admin),
        });
    }
    Ok(out)
}

fn role_list() -> Tool {
    Tool::new(
        ROLE_LIST,
        "List the roles",
        "Every role of this site, each with its label, its machine name, how many accounts are \
         assigned it and the permissions it holds.",
        Effect::Read,
        ADMINISTER_USERS,
        |ctx: ToolContext, _input: ListInput| async move {
            Ok(ListOutput {
                roles: list(&ctx.state).await.map_err(internal)?,
            })
        },
    )
    .on_a_site(ADMINISTER_SITE_MEMBERS)
    .without_on_a_site(NETWORK_ONLY_PROPERTIES)
}

// =============================================================================
// Add and rename
// =============================================================================

/// What a role write answers with.
#[derive(Debug, Serialize, JsonSchema)]
struct RoleWritten {
    /// The role's id.
    id: Uuid,
    /// Its machine name.
    machine_name: String,
    /// Its label.
    label: String,
}

impl From<Role> for RoleWritten {
    fn from(role: Role) -> Self {
        Self {
            id: role.id,
            machine_name: role.machine_name,
            label: role.name,
        }
    }
}

/// The machine name of a new role: the one given, or, given none, the one its
/// label makes.
pub fn new_machine_name(typed: Option<&str>, label: &str) -> String {
    match typed.map(str::trim).filter(|typed| !typed.is_empty()) {
        Some(typed) => typed.to_string(),
        None => machine_name_from_label(label),
    }
}

/// Everything wrong with adding a role `machine_name` labelled `label` here,
/// each as the input property it is about and what to tell the person: the
/// role form shows them all, and the tool refuses for the first.
///
/// # Errors
///
/// When the roles cannot be read.
pub async fn create_problems(
    state: &AppState,
    label: &str,
    machine_name: &str,
) -> anyhow::Result<Vec<(&'static str, UiMessage)>> {
    let mut problems = Vec::new();
    let labelled = !label.trim().is_empty();
    if let Some(site) = site() {
        if let Some(problem) =
            site_roles::label_problem(state.db(), site, None, label.trim()).await?
        {
            problems.push(("label", problem));
        }
        // With neither, the label alone is what is missing.
        if (labelled || !machine_name.is_empty())
            && let Some(problem) =
                site_roles::machine_name_problem(state.db(), site, machine_name).await?
        {
            problems.push(("machine_name", problem));
        }
        return Ok(problems);
    }
    if !labelled {
        problems.push(("label", UiMessage::new("Role name is required.")));
    }
    if labelled && !crate::models::role::is_valid_machine_name(machine_name) {
        problems.push((
            "machine_name",
            UiMessage::new("A machine name is lowercase letters, digits and underscores."),
        ));
    } else if state
        .roles()
        .find_by_machine_name(machine_name)
        .await?
        .is_some()
    {
        problems.push((
            "machine_name",
            UiMessage::new("A role with the machine name '{name}' already exists.")
                .arg("name", machine_name),
        ));
    }
    if state.roles().find_by_name(label).await?.is_some() {
        problems.push((
            "label",
            UiMessage::new("A role named '{name}' already exists.").arg("name", label),
        ));
    }
    Ok(problems)
}

/// What is wrong with a role requiring a second factor from now on, if
/// anything: that nobody signs in as it (`role`, none for a new one), or that
/// nobody could set a factor up here.
pub fn factor_problem(state: &AppState, role: Option<&Role>) -> Option<(&'static str, UiMessage)> {
    let problem = if role.is_some_and(is_anonymous) {
        ANONYMOUS_NO_FACTOR
    } else if FactorSetup::here(state) == FactorSetup::Impossible {
        NO_FACTOR_POSSIBLE
    } else {
        return None;
    };
    Some(("requires_second_factor", UiMessage::new(problem)))
}

/// Whether `role` is the role of visitors who are not signed in, the network's
/// or a site's own.
pub fn is_anonymous(role: &Role) -> bool {
    role.id == ANONYMOUS_ROLE_ID || role.machine_name == ANONYMOUS_MACHINE_NAME
}

/// Which second factors can be set up where the request is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FactorSetup {
    /// An authenticator app, and whatever else there is.
    App,
    /// Passkeys alone: the server has no `ENCRYPTION_KEY`.
    PasskeysOnly,
    /// None.
    Impossible,
}

impl FactorSetup {
    /// What there is here.
    pub fn here(state: &AppState) -> Self {
        if state.secret_box().is_some() {
            Self::App
        } else if state.factors_here().rp_id.is_some() {
            Self::PasskeysOnly
        } else {
            Self::Impossible
        }
    }
}

/// Everything wrong with labelling the role `role` of here `label`, and with
/// its every permission setting becoming `is_admin` and its second factor
/// setting `requires_second_factor`, as [`create_problems`] says it.
///
/// # Errors
///
/// When the roles cannot be read.
pub async fn update_problems(
    state: &AppState,
    role: &Role,
    label: &str,
    is_admin: Option<bool>,
    requires_second_factor: Option<bool>,
) -> anyhow::Result<Vec<(&'static str, UiMessage)>> {
    let mut problems = Vec::new();
    if requires_second_factor == Some(true) && !role.requires_factor() {
        problems.extend(factor_problem(state, Some(role)));
    }
    if let Some(site) = site() {
        // The label it has is kept, whatever else has it too.
        if label.trim() != role.name
            && let Some(problem) =
                site_roles::label_problem(state.db(), site, Some(role.id), label.trim()).await?
        {
            problems.push(("label", problem));
        }
        return Ok(problems);
    }
    if is_admin == Some(true) && (role.id == ANONYMOUS_ROLE_ID || role.id == AUTHENTICATED_ROLE_ID)
    {
        problems.push((
            "is_admin",
            UiMessage::new(
                "A built-in role is held by nobody's assignment and cannot have the every permission setting.",
            ),
        ));
    }
    if label.trim().is_empty() {
        problems.push(("label", UiMessage::new("Role name is required.")));
    }
    if label != role.name && state.roles().find_by_name(label).await?.is_some() {
        problems.push((
            "label",
            UiMessage::new("A role named '{name}' already exists.").arg("name", label),
        ));
    }
    Ok(problems)
}

/// The first of `problems` as the tool's refusal.
fn refuse(problems: &[(&'static str, UiMessage)]) -> Result<(), ToolError> {
    match problems.first() {
        Some((property, problem)) => {
            Err(ToolError::invalid(format!("/{property}"), english(problem)))
        }
        None => Ok(()),
    }
}

/// Only an administrator may give a role every permission, or take that from
/// one: otherwise `administer users` would be a way to become one.
fn require_administrator(ctx: &ToolContext, is_admin: Option<bool>) -> Result<(), ToolError> {
    if is_admin.is_some() && !matches!(Authority::of_context(&ctx.user), Authority::Unrestricted) {
        return Err(ToolError::forbidden(
            "Only an administrator may change whether a role has every permission.",
        ));
    }
    Ok(())
}

/// Only a person at a browser, from the role's form, says whether a role
/// requires a second factor, on or off: never a token, an MCP client or an
/// assistant, and not as a proposal either. Any of those could otherwise take
/// off the protection that is there for a stolen credential, or hold people
/// back whom nobody meant to.
///
/// Deleting a role whose requirement somebody ticked by hand takes it off too,
/// so that is a person's as well. A role that has it by default (B676) is
/// deleted as any role was before the default existed.
fn require_person(ctx: &ToolContext, changes_it: bool) -> Result<(), ToolError> {
    if changes_it
        && (ctx.principal.credential != Credential::Session
            || ctx.channel != Channel::Form
            || ctx.proposal_id.is_some())
    {
        return Err(ToolError::forbidden(
            "Only a person at the role's page in a browser may change whether a role requires a \
             second factor, or delete a role that does.",
        ));
    }
    Ok(())
}

/// Whether `authority` may change if a role requires a second factor: an
/// administrator, of the network or of the site. The permissions a role lists
/// do not say who holds it: one with none may be there only to make the
/// administrators have a factor, and `authenticated` holds everybody.
pub fn may_set_factor(authority: &Authority) -> bool {
    matches!(authority, Authority::Unrestricted)
}

/// A role to add.
#[derive(Debug, Deserialize, JsonSchema)]
struct CreateInput {
    /// The name people read. It can be changed later, and no other role may
    /// have it.
    label: String,
    /// The name everything refers to the role by: lowercase letters, digits
    /// and underscores. It cannot be changed. Left out, it is made from the
    /// label.
    #[serde(default)]
    machine_name: Option<String>,
    /// Whether the role has every permission. Only an administrator may say.
    #[serde(default)]
    is_admin: Option<bool>,
    /// Whether whoever holds the role must have a second factor to sign in.
    /// Left out, it does, as every new role does by default. Only a person at
    /// the role's page in a browser may say.
    #[serde(default)]
    requires_second_factor: Option<bool>,
}

async fn check_create(ctx: &ToolContext, input: &CreateInput) -> Result<String, ToolError> {
    require_administrator(ctx, input.is_admin)?;
    require_person(ctx, input.requires_second_factor.is_some())?;
    if input.requires_second_factor == Some(true) {
        if !may_set_factor(&Authority::of_context(&ctx.user)) {
            return Err(ToolError::forbidden(FACTOR_NOT_COVERED));
        }
        refuse(factor_problem(&ctx.state, None).as_slice())?;
    }
    let machine_name = new_machine_name(input.machine_name.as_deref(), &input.label);
    let problems = create_problems(&ctx.state, &input.label, &machine_name)
        .await
        .map_err(internal)?;
    refuse(&problems)?;
    Ok(machine_name)
}

fn role_create() -> Tool {
    Tool::new(
        ROLE_CREATE,
        "Add a role",
        "Add a role to this site. It holds no permission until role_permissions_set gives it \
         some.",
        Effect::Write,
        ADMINISTER_USERS,
        |ctx: ToolContext, input: CreateInput| async move {
            let machine_name = check_create(&ctx, &input).await?;
            let state = &ctx.state;
            let created = as_caller(&ctx, async {
                match site() {
                    Some(site) => {
                        site_roles::create_site_role_requiring(
                            state.db(),
                            state.audit_trail(),
                            site,
                            &machine_name,
                            &input.label,
                            input.requires_second_factor,
                        )
                        .await
                    }
                    None => {
                        state
                            .roles()
                            .create_role_requiring(
                                Some(&machine_name),
                                &input.label,
                                input.is_admin.unwrap_or(false),
                                input.requires_second_factor,
                            )
                            .await
                    }
                }
            })
            .await
            .map_err(service_error)?;
            Ok(RoleWritten::from(created))
        },
    )
    .on_a_site(ADMINISTER_SITE_MEMBERS)
    .without_on_a_site(NETWORK_ONLY_PROPERTIES)
    .with_describe(|ctx: ToolContext, input: CreateInput| async move {
        let machine_name = check_create(&ctx, &input).await?;
        let every = if input.is_admin == Some(true) {
            ", with every permission"
        } else {
            ""
        };
        Ok(Description {
            summary: format!("Add the role \"{}\"{every}.", input.label.trim()),
            details: serde_json::json!({ "label": input.label.trim(), "machine_name": machine_name }),
        })
    })
}

/// A role to rename.
#[derive(Debug, Deserialize, JsonSchema)]
struct UpdateInput {
    /// The id of the role.
    id: Uuid,
    /// Its new label.
    label: String,
    /// Whether the role has every permission; left out, it stays as it is.
    /// Only an administrator may say.
    #[serde(default)]
    is_admin: Option<bool>,
    /// Whether whoever holds the role must have a second factor to sign in;
    /// left out, it stays as it is. Only a person at the role's page in a
    /// browser may say.
    #[serde(default)]
    requires_second_factor: Option<bool>,
}

/// The role `id` of here, when `authority` may change its label. On a site's
/// own host that is a role whose permissions it covers, and never `system`;
/// the network's roles are any of them, as they always were.
///
/// # Errors
///
/// The refusal: [`ToolError::NotFound`], [`ToolError::InvalidInput`] for a
/// role that is read only, or [`ToolError::Forbidden`] with the reason.
pub async fn renamable(
    state: &AppState,
    authority: &Authority,
    id: Uuid,
) -> Result<Role, ToolError> {
    let Found { role, permissions } = find(state, id).await?;
    if site().is_some() {
        site_roles::refuse_read_only(&role.machine_name).map_err(service_error)?;
        if !authority.covers_role(&role, &permissions) {
            return Err(ToolError::forbidden(RENAME_NOT_COVERED));
        }
    }
    Ok(role)
}

async fn check_update(ctx: &ToolContext, input: &UpdateInput) -> Result<Role, ToolError> {
    let authority = Authority::of_context(&ctx.user);
    let role = renamable(&ctx.state, &authority, input.id).await?;
    require_administrator(ctx, input.is_admin)?;
    require_person(ctx, input.requires_second_factor.is_some())?;
    if input.requires_second_factor.is_some() && !may_set_factor(&authority) {
        return Err(ToolError::forbidden(FACTOR_NOT_COVERED));
    }
    let problems = update_problems(
        &ctx.state,
        &role,
        &input.label,
        input.is_admin,
        input.requires_second_factor,
    )
    .await
    .map_err(internal)?;
    refuse(&problems)?;
    Ok(role)
}

fn role_update() -> Tool {
    Tool::new(
        ROLE_UPDATE,
        "Rename a role",
        "Change the label people read for a role. Its machine name, its permissions and its \
         members stay.",
        Effect::Write,
        ADMINISTER_USERS,
        |ctx: ToolContext, input: UpdateInput| async move {
            check_update(&ctx, &input).await?;
            let state = &ctx.state;
            let renamed = as_caller(&ctx, async {
                match site() {
                    Some(site) => site_roles::update_site_role(
                        state.db(),
                        state.audit_trail(),
                        site,
                        input.id,
                        &input.label,
                        input.requires_second_factor,
                    )
                    .await
                    .map(Some),
                    None => {
                        state
                            .roles()
                            .update_requiring(
                                input.id,
                                &input.label,
                                input.is_admin,
                                input.requires_second_factor,
                            )
                            .await
                    }
                }
            })
            .await
            .map_err(service_error)?
            .ok_or_else(no_role)?;
            changed_here(state);
            Ok(RoleWritten::from(renamed))
        },
    )
    .on_a_site(ADMINISTER_SITE_MEMBERS)
    .without_on_a_site(NETWORK_ONLY_PROPERTIES)
    .idempotent(true)
    .with_describe(|ctx: ToolContext, input: UpdateInput| async move {
        let role = check_update(&ctx, &input).await?;
        let every = match input.is_admin {
            Some(is_admin) if is_admin != role.is_admin && is_admin => {
                " and give it every permission"
            }
            Some(is_admin) if is_admin != role.is_admin => " and take every permission from it",
            _ => "",
        };
        Ok(Description {
            summary: format!(
                "Rename the role \"{}\" to \"{}\"{every}.",
                role.name,
                input.label.trim()
            ),
            details: serde_json::json!({ "id": role.id, "machine_name": role.machine_name }),
        })
    })
}

// =============================================================================
// Permissions
// =============================================================================

/// What one role should hold.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
struct RoleGrantsInput {
    /// The id of the role.
    id: Uuid,
    /// The permissions of `within` the role should hold; the others of
    /// `within` are taken from it.
    permissions: Vec<String>,
}

/// A save of the permission grid: one role, or several at once.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
struct PermissionsInput {
    /// The roles to change.
    roles: Vec<RoleGrantsInput>,
    /// Every permission this call decides. One that is not here stays as it
    /// is on every role.
    within: Vec<String>,
}

/// The changes a save makes, once every check has passed.
struct GrantPlan {
    desired: Vec<(Uuid, Vec<String>)>,
    within: HashSet<String>,
    /// Each role that changes: its label, what it gains and what it loses.
    changes: Vec<(String, Vec<String>, Vec<String>)>,
}

async fn plan_grants(ctx: &ToolContext, input: PermissionsInput) -> Result<GrantPlan, ToolError> {
    let site = site();
    let offered: HashSet<String> = grid_permissions(&ctx.state)
        .await
        .into_iter()
        .map(|p| p.name)
        .collect();
    let mut found = Vec::with_capacity(input.roles.len());
    let mut seen = HashSet::new();
    for (i, wanted) in input.roles.iter().enumerate() {
        if !seen.insert(wanted.id) {
            return Err(ToolError::invalid(
                format!("/roles/{i}/id"),
                "a role is named twice",
            ));
        }
        found.push(find(&ctx.state, wanted.id).await?);
    }
    for (i, name) in input.within.iter().enumerate() {
        refuse_retired(name)
            .map_err(|e| ToolError::invalid(format!("/within/{i}"), e.to_string()))?;
        if let Some(site) = site
            && !site_role_may_hold(site, name)
        {
            return Err(ToolError::invalid(
                format!("/within/{i}"),
                format!("{name:?} is a network permission and no site role may hold it"),
            ));
        }
        if !offered.contains(name) {
            return Err(ToolError::invalid(
                format!("/within/{i}"),
                format!("there is no permission {name:?} here"),
            ));
        }
    }
    let mut within: HashSet<String> = input.within.into_iter().collect();
    let authority = Authority::of_context(&ctx.user);
    let mut desired = Vec::with_capacity(found.len());
    let mut changes = Vec::new();
    for (i, (wanted, Found { role, permissions })) in input.roles.into_iter().zip(found).enumerate()
    {
        if let Some(j) = wanted.permissions.iter().position(|p| !within.contains(p)) {
            return Err(ToolError::invalid(
                format!("/roles/{i}/permissions/{j}"),
                "a permission to give must also be in \"within\"",
            ));
        }
        let (add, remove) = site_roles::grants_within(&permissions, &wanted.permissions, &within);
        if let Some(site) = site {
            site_roles::refuse_read_only(&role.machine_name).map_err(service_error)?;
            site_roles::refuse_owner_grants(&role.machine_name).map_err(service_error)?;
            let add: Vec<&str> = add.iter().map(String::as_str).collect();
            let remove: Vec<&str> = remove.iter().map(String::as_str).collect();
            site_roles::refuse_grants(site, &role.machine_name, &add, &remove)
                .map_err(service_error)?;
        }
        if let Some(lacked) = add
            .iter()
            .chain(&remove)
            .find(|p| !authority.covers(std::iter::once(*p)))
        {
            return Err(ToolError::forbidden(format!(
                "You may not give or take {lacked:?}, which you do not hold."
            )));
        }
        desired.push((role.id, wanted.permissions));
        if !add.is_empty() || !remove.is_empty() {
            changes.push((role.name, add, remove));
        }
    }
    // What the caller does not hold is unchanged above, and is left out of the
    // write, which reads each role again: a grant made in between is not
    // theirs to undo.
    within.retain(|p| authority.covers(std::iter::once(p)));
    for (_, wanted) in &mut desired {
        wanted.retain(|p| within.contains(p));
    }
    Ok(GrantPlan {
        desired,
        within,
        changes,
    })
}

#[derive(Debug, Serialize, JsonSchema)]
struct PermissionsOutput {
    /// How many roles the call changed.
    changed: usize,
}

fn role_permissions_set() -> Tool {
    Tool::new(
        ROLE_PERMISSIONS_SET,
        "Set what roles may do",
        "Give permissions to roles and take them away. For each role, of the permissions in \
         \"within\" it then holds exactly the ones listed for it; every other permission stays \
         as it is. Only permissions you hold yourself can be given or taken. All the changes \
         are made, or none.",
        Effect::Write,
        ADMINISTER_USERS,
        |ctx: ToolContext, input: PermissionsInput| async move {
            let plan = plan_grants(&ctx, input).await?;
            let state = &ctx.state;
            as_caller(&ctx, async {
                match site() {
                    Some(site) => {
                        site_roles::set_site_role_grants(
                            state.db(),
                            state.audit_trail(),
                            site,
                            &plan.desired,
                            &plan.within,
                        )
                        .await
                    }
                    None => state.roles().save_grid(&plan.desired, &plan.within).await,
                }
            })
            .await
            .map_err(service_error)?;
            changed_here(state);
            Ok(PermissionsOutput {
                changed: plan.changes.len(),
            })
        },
    )
    .on_a_site(ADMINISTER_SITE_MEMBERS)
    .idempotent(true)
    .with_describe(|ctx: ToolContext, input: PermissionsInput| async move {
        let plan = plan_grants(&ctx, input).await?;
        let mut said = Vec::new();
        let mut details = Vec::new();
        for (label, granted, revoked) in &plan.changes {
            if !granted.is_empty() {
                said.push(format!("give \"{label}\" {}", granted.join(", ")));
            }
            if !revoked.is_empty() {
                said.push(format!("take {} from \"{label}\"", revoked.join(", ")));
            }
            details.push(serde_json::json!({
                "role": label, "granted": granted, "revoked": revoked,
            }));
        }
        let summary = if said.is_empty() {
            "Change no permission: the roles hold these already.".to_string()
        } else {
            format!("Change permissions: {}.", said.join("; "))
        };
        Ok(Description {
            summary,
            details: serde_json::json!({ "changes": details }),
        })
    })
}

// =============================================================================
// Delete
// =============================================================================

/// A role to delete.
#[derive(Debug, Deserialize, JsonSchema)]
struct DeleteInput {
    /// The id of the role.
    id: Uuid,
}

/// The role `id` of here, when the caller may delete it: not one the site
/// keeps, and, since deleting a role takes its permissions from every member,
/// only one whose permissions the caller holds.
///
/// # Errors
///
/// The refusal: [`ToolError::NotFound`], [`ToolError::InvalidInput`] for a
/// role that is kept, or [`ToolError::Forbidden`] with the reason.
pub async fn deletable(
    state: &AppState,
    authority: &Authority,
    id: Uuid,
) -> Result<Role, ToolError> {
    // Said before the role is looked for, as it always was on the network.
    if site().is_none() && (id == ANONYMOUS_ROLE_ID || id == AUTHENTICATED_ROLE_ID) {
        return Err(ToolError::invalid("/id", "Cannot delete built-in roles."));
    }
    let Found { role, permissions } = find(state, id).await?;
    if site().is_some()
        && let Some(why) = site_roles::kept_role(&role.machine_name)
    {
        return Err(ToolError::invalid(
            "/id",
            site_roles::kept_words(&role.name, why),
        ));
    }
    if !authority.covers_role(&role, &permissions) {
        return Err(ToolError::forbidden(DELETE_NOT_COVERED));
    }
    if role.requires_factor_by_hand() && !may_set_factor(authority) {
        return Err(ToolError::forbidden(DELETE_REQUIRES_FACTOR));
    }
    Ok(role)
}

/// How many accounts are assigned `role`, a role of here.
///
/// # Errors
///
/// When the assignments cannot be read.
pub async fn members(state: &AppState, role: Uuid) -> anyhow::Result<i64> {
    match site() {
        Some(site) => Ok(site_roles::site_roles(state.db(), site, Some(role))
            .await?
            .first()
            .map_or(0, |r| r.members)),
        None => state.roles().member_count(role).await,
    }
}

#[derive(Debug, Serialize, JsonSchema)]
struct DeleteOutput {
    /// The role that was deleted.
    id: Uuid,
    /// How many accounts were assigned it.
    members: i64,
}

fn role_delete() -> Tool {
    Tool::new(
        ROLE_DELETE,
        "Delete a role",
        "Delete a role of this site. Whoever is assigned it loses it and what it allowed; their \
         accounts and their other roles stay. A role the site depends on cannot be deleted.",
        Effect::Destructive,
        ADMINISTER_USERS,
        |ctx: ToolContext, input: DeleteInput| async move {
            let state = &ctx.state;
            let authority = Authority::of_context(&ctx.user);
            let role = deletable(state, &authority, input.id).await?;
            require_person(&ctx, role.requires_factor_by_hand())?;
            // Counted before the delete, which takes the assignments with it.
            let members = members(state, role.id).await.map_err(internal)?;
            let deleted = as_caller(&ctx, async {
                match site() {
                    Some(site) => {
                        site_roles::delete_site_role(state.db(), state.audit_trail(), site, role.id)
                            .await
                            .map(|()| true)
                    }
                    None => state.roles().delete(role.id).await,
                }
            })
            .await
            .map_err(service_error)?;
            if !deleted {
                return Err(no_role());
            }
            changed_here(state);
            tracing::info!(
                role_id = %role.id,
                members_unassigned = members,
                "role deleted; its assignments went with it"
            );
            Ok(DeleteOutput {
                id: role.id,
                members,
            })
        },
    )
    .on_a_site(ADMINISTER_SITE_MEMBERS)
    .with_describe(|ctx: ToolContext, input: DeleteInput| async move {
        let authority = Authority::of_context(&ctx.user);
        let role = deletable(&ctx.state, &authority, input.id).await?;
        require_person(&ctx, role.requires_factor_by_hand())?;
        let members = members(&ctx.state, role.id).await.map_err(internal)?;
        Ok(Description {
            summary: format!(
                "Delete the role \"{}\", which {members} account(s) hold.",
                role.name
            ),
            details: serde_json::json!({ "id": role.id, "members": members }),
        })
    })
}
