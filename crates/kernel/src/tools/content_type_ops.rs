//! The content types and fields domain's tools (B624a).
//!
//! The domain has not moved onto the invoker as a whole yet (the domain order
//! is in `docs/design/tools-coverage.md`). Its tools land here one action at a
//! time, as each new admin write needs one, so the domain's move later finds
//! them in one place. Today there are three:
//!
//! * `field_access_set`: who may see and who may change each field of a
//!   content type, the save of the Field access tab
//!   (`routes::admin_field_access`, B531).
//! * `content_type_restore`: a type a site changed, put back as the kernel or
//!   its plugin ships it (`routes::admin_content_type`, BG57 part S5).
//! * `search_weights_restore`: the search weights a site set for a type, given up
//!   for the shipped ones (`routes::admin_content_type`, BG57 part S11).
//!
//! This file is also the worked example of "Adding an admin write" in
//! `docs/design/tools-coverage.md`: the tool holds the rules and the write,
//! and the screen parses its form, shows the same rules' problems at their
//! boxes, and calls the tool through `routes::web_tool::run`.

use std::collections::{BTreeMap, HashSet};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::builtin::internal;
use super::definition::{Description, Effect, Tool, ToolContext};
use super::error::ToolError;
use super::registry::{Registry, RegistryError};
use super::role_ops::{as_caller, changed_here};
use crate::content::comment_fields::used_for_links;
use crate::content::field_limits::{self, FieldLimits};
use crate::content::profile_kind;
use crate::content::unique_check::{Busy, ClosedField, UniqueCheck};
use crate::models::ItemType;
use crate::search::{FieldConfig, weights};
use crate::services::people;
use crate::services::site_roles::{self, RoleRefused};
use crate::services::type_admin::{ADMINISTER_SITE, ADMINISTER_SITE_ITEM_TYPES, administered_here};
use crate::state::AppState;
use crate::tap::UserContext;

/// The name of the Field access save.
pub const FIELD_ACCESS_SET: &str = "field_access_set";

/// The name of the tool that puts a changed type back as shipped.
pub const CONTENT_TYPE_RESTORE: &str = "content_type_restore";

/// The tool that checks a field again that is to be unique.
pub const UNIQUE_CHECK_AGAIN: &str = "unique_check_again";

/// The tool that cancels the check of a field that is to be unique.
pub const UNIQUE_CHECK_CANCEL: &str = "unique_check_cancel";

/// The name of the tool that goes back to a type's shipped search weights.
pub const SEARCH_WEIGHTS_RESTORE: &str = "search_weights_restore";

/// The two operations a field limit is about.
pub const OPERATIONS: [&str; 2] = ["view", "edit"];

/// Register the content types and fields domain's tools.
pub(super) fn register(registry: &mut Registry) -> Result<(), RegistryError> {
    registry.register(field_access_set())?;
    registry.register(content_type_restore())?;
    registry.register(unique_check_again())?;
    registry.register(unique_check_cancel())?;
    registry.register(search_weights_restore())?;
    Ok(())
}

// =============================================================================
// The field access rules, shared by the tool and the screen that shows them
// =============================================================================

/// One role and the permissions it holds now.
pub struct RoleGrants {
    /// The role.
    pub id: Uuid,
    /// Its name.
    pub name: String,
    /// The permissions it holds.
    pub held: HashSet<String>,
}

/// The roles whose field access is set here, with their permissions: the
/// network's on the network host and a single site, and on a site's own host
/// that site's own. Not its `owner` role, which holds everything, nor its
/// `system` role, which is read only: neither is edited from the site.
///
/// # Errors
///
/// A role or its permissions could not be read.
pub async fn roles_with_grants(state: &AppState) -> anyhow::Result<Vec<RoleGrants>> {
    if let Some(site) = people::site() {
        let roles = site_roles::site_roles(state.db(), site, None).await?;
        return Ok(roles
            .into_iter()
            .filter(|r| {
                !site_roles::holds_everything(&r.role.machine_name)
                    && r.role.machine_name != site_roles::SYSTEM
            })
            .map(|r| RoleGrants {
                id: r.role.id,
                name: r.role.name,
                held: r.permissions.into_iter().collect(),
            })
            .collect());
    }
    let mut out = Vec::new();
    for role in state.roles().list().await? {
        let held = state
            .roles()
            .get_permissions(role.id)
            .await?
            .into_iter()
            .collect();
        out.push(RoleGrants {
            id: role.id,
            name: role.name,
            held,
        });
    }
    Ok(out)
}

/// What one (field, operation) says: open, or limited to these roles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessRule {
    /// Anyone who can see the item may: no limit.
    pub anyone: bool,
    /// The roles that may, when the operation is limited.
    pub roles: HashSet<Uuid>,
}

/// The rules of a whole type, by (field, operation).
pub type AccessRules = BTreeMap<(String, &'static str), AccessRule>;

/// The rules as stored: the limits on the fields, the grants on the roles.
pub fn stored_rules(
    type_name: &str,
    fields: &[trovato_sdk::types::FieldDefinition],
    roles: &[RoleGrants],
) -> AccessRules {
    let mut out = AccessRules::new();
    for field in fields {
        let limits = FieldLimits::from_settings(&field.settings);
        for op in OPERATIONS {
            let permission = field_limits::permission(op, type_name, &field.field_name);
            out.insert(
                (field.field_name.clone(), op),
                AccessRule {
                    anyone: !limits.limits(op),
                    roles: roles
                        .iter()
                        .filter(|r| r.held.contains(&permission))
                        .map(|r| r.id)
                        .collect(),
                },
            );
        }
    }
    out
}

/// The fields of `content_type` a limit can be set on: every one, or of a comment
/// type those it adds. A comment's own text is shown and written by the rules of
/// the comment, which no limit on a field changes.
pub fn limited_fields(
    state: &AppState,
    content_type: &trovato_sdk::types::ContentTypeDefinition,
) -> Vec<trovato_sdk::types::FieldDefinition> {
    let of_comments = state.content_types().kind_of(&content_type.machine_name)
        == crate::content::kind::COMMENT_KIND;
    content_type
        .fields
        .iter()
        .filter(|field| !of_comments || crate::content::comment_fields::is_extra(field))
        .cloned()
        .collect()
}

/// Why a set of rules cannot be saved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccessProblem {
    /// Anyone may change the field, but only some roles may see it.
    OpenChangeOfLimitedField {
        /// The field.
        field: String,
    },
    /// A role may change the field but not see it.
    ChangeWithoutSee {
        /// The field.
        field: String,
        /// The role.
        role: Uuid,
    },
    /// The caller may not choose who may do this, not holding it themselves.
    NotHeld {
        /// The field.
        field: String,
        /// `view` or `edit`.
        operation: &'static str,
    },
}

impl AccessProblem {
    /// The problem in English, for a caller that is not the screen.
    fn describe(&self, roles: &[RoleGrants]) -> String {
        match self {
            Self::OpenChangeOfLimitedField { field } => format!(
                "anyone who can see the item may change {field}, but only some roles can see it"
            ),
            Self::ChangeWithoutSee { field, role } => {
                let name = roles
                    .iter()
                    .find(|r| r.id == *role)
                    .map_or_else(|| role.to_string(), |r| r.name.clone());
                format!("{name} may change {field} but not see it")
            }
            Self::NotHeld { field, operation } => format!(
                "you cannot choose who may {operation} {field}, because you do not have that access yourself"
            ),
        }
    }
}

/// What is wrong with `rules` for a type with `fields`, asked by `editor`.
///
/// A role may not change a limited field it may not see, nor may anyone change
/// a field only some roles see. Someone who is not the network's administrator
/// may give only the access they hold themselves (a site's owner holds all of
/// it on that site), so a row they cannot grant
/// is refused, not saved with the roles ignored. Opening a limited row is
/// such a grant, to everyone who sees the item; a row left as it is stored is
/// not theirs to answer for.
pub fn access_problems(
    type_name: &str,
    fields: &[trovato_sdk::types::FieldDefinition],
    roles: &[RoleGrants],
    rules: &AccessRules,
    stored: &AccessRules,
    editor: &UserContext,
) -> Vec<AccessProblem> {
    let mut problems = Vec::new();
    for field in fields {
        let name = &field.field_name;
        let (Some(view), Some(edit)) = (
            rules.get(&(name.clone(), "view")),
            rules.get(&(name.clone(), "edit")),
        ) else {
            continue;
        };
        if edit.anyone && !view.anyone {
            problems.push(AccessProblem::OpenChangeOfLimitedField {
                field: name.clone(),
            });
            continue;
        }
        if view.anyone || edit.anyone {
            continue;
        }
        for role in roles {
            if edit.roles.contains(&role.id) && !view.roles.contains(&role.id) {
                problems.push(AccessProblem::ChangeWithoutSee {
                    field: name.clone(),
                    role: role.id,
                });
            }
        }
    }
    if !editor.is_network_admin() {
        for field in fields {
            for op in OPERATIONS {
                let key = (field.field_name.clone(), op);
                let (Some(rule), Some(was)) = (rules.get(&key), stored.get(&key)) else {
                    continue;
                };
                let permission = field_limits::permission(op, type_name, &field.field_name);
                // Opening a limited row gives the access to everyone who
                // sees the item, so it needs the permission as a grant does.
                let unchanged = if rule.anyone {
                    was.anyone
                } else {
                    !was.anyone && was.roles == rule.roles
                };
                if unchanged || editor.can(&permission) {
                    continue;
                }
                problems.push(AccessProblem::NotHeld {
                    field: field.field_name.clone(),
                    operation: op,
                });
            }
        }
    }
    problems
}

// =============================================================================
// field_access_set
// =============================================================================

/// An operation on a field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    /// Seeing the field's value.
    View,
    /// Changing the field's value.
    Edit,
}

impl Operation {
    /// The word the permission names.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::View => "view",
            Self::Edit => "edit",
        }
    }
}

/// Who may do one operation on one field.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct FieldAccessRule {
    /// The field's machine name.
    pub field: String,
    /// `view` (see it) or `edit` (change it).
    pub operation: Operation,
    /// True: anyone who can see the item may (no limit). False: only the
    /// roles in `roles`, and administrators.
    pub anyone: bool,
    /// The UUIDs of the roles that may, when `anyone` is false. Empty when
    /// `anyone` is true.
    #[serde(default)]
    pub roles: Vec<Uuid>,
}

/// The input of `field_access_set`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct FieldAccessSetInput {
    /// The content type's machine name.
    pub content_type: String,
    /// The rules to set. A (field, operation) not listed keeps what is stored.
    pub rules: Vec<FieldAccessRule>,
}

/// One field's limits after the save.
#[derive(Debug, Serialize, JsonSchema)]
struct FieldLimitOut {
    /// The field's machine name.
    field: String,
    /// Whether seeing it is limited to some roles.
    view_limited: bool,
    /// Whether changing it is limited to some roles.
    edit_limited: bool,
}

/// The output of `field_access_set`.
#[derive(Debug, Serialize, JsonSchema)]
struct FieldAccessSetOutput {
    /// The content type.
    content_type: String,
    /// Every field of the type with its limits.
    fields: Vec<FieldLimitOut>,
    /// False when the limits were saved but the search index could not be
    /// rebuilt for them. Calling again retries while a field of the type is
    /// still limited to see; a failed rebuild after the last such limit was
    /// lifted is not retried, and the index keeps leaving the opened fields
    /// out (it hides more than it should, never shows more).
    reindexed: bool,
}

/// The type's fields, its roles, the stored rules and the rules `input` asks
/// for, or why the input cannot be read.
struct Resolved {
    fields: Vec<trovato_sdk::types::FieldDefinition>,
    roles: Vec<RoleGrants>,
    stored: AccessRules,
    rules: AccessRules,
}

async fn resolve(ctx: &ToolContext, input: &FieldAccessSetInput) -> Result<Resolved, ToolError> {
    let not_found =
        || ToolError::not_found(format!("content type not found: {}", input.content_type));
    if !administered_here(&ctx.state, &input.content_type).await {
        return Err(not_found());
    }
    let content_type = ctx
        .state
        .content_types()
        .get(&input.content_type)
        .ok_or_else(not_found)?;
    let fields = limited_fields(&ctx.state, &content_type);
    let roles = roles_with_grants(&ctx.state).await.map_err(internal)?;
    let stored = stored_rules(&input.content_type, &fields, &roles);
    let mut rules = stored.clone();
    let mut seen = HashSet::new();
    for (i, rule) in input.rules.iter().enumerate() {
        let op = rule.operation.as_str();
        let key = (rule.field.clone(), op);
        if !rules.contains_key(&key) {
            return Err(ToolError::invalid(
                format!("/rules/{i}/field"),
                format!(
                    "{} has no field {}",
                    input.content_type,
                    serde_json::to_string(&rule.field).unwrap_or_default()
                ),
            ));
        }
        if !seen.insert(key.clone()) {
            return Err(ToolError::invalid(
                format!("/rules/{i}"),
                format!("{op} of {} is listed twice", rule.field),
            ));
        }
        if rule.anyone && !rule.roles.is_empty() {
            return Err(ToolError::invalid(
                format!("/rules/{i}/roles"),
                "roles must be empty when anyone is true",
            ));
        }
        if let Some(unknown) = rule
            .roles
            .iter()
            .find(|id| !roles.iter().any(|r| r.id == **id))
        {
            return Err(ToolError::invalid(
                format!("/rules/{i}/roles"),
                format!("no role {unknown}"),
            ));
        }
        let roles = if rule.anyone {
            // An open row's grants are left alone.
            stored
                .get(&key)
                .map(|r| r.roles.clone())
                .unwrap_or_default()
        } else {
            rule.roles.iter().copied().collect()
        };
        rules.insert(
            key,
            AccessRule {
                anyone: rule.anyone,
                roles,
            },
        );
    }
    Ok(Resolved {
        fields,
        roles,
        stored,
        rules,
    })
}

/// Give the network's roles the grants of every limited row of `rules`, and
/// take the others of those rows from them.
async fn write_network_grants(
    ctx: &ToolContext,
    type_name: &str,
    roles: &[RoleGrants],
    rules: &AccessRules,
) -> Result<(), ToolError> {
    let mut grants_failed = false;
    for ((field, op), rule) in rules {
        if rule.anyone {
            continue;
        }
        let permission = field_limits::permission(op, type_name, field);
        for role in roles {
            let want = rule.roles.contains(&role.id);
            let held = role.held.contains(&permission);
            let result = if want && !held {
                ctx.state.roles().add_permission(role.id, &permission).await
            } else if !want && held {
                ctx.state
                    .roles()
                    .remove_permission(role.id, &permission)
                    .await
            } else {
                Ok(())
            };
            if let Err(e) = result {
                tracing::error!(error = %e, role_id = %role.id, "failed to change a field grant");
                grants_failed = true;
            }
        }
    }
    if grants_failed {
        return Err(ToolError::internal(
            "some field grants could not be changed; no limit was changed",
        ));
    }
    Ok(())
}

/// [`write_network_grants`] for `site`'s own roles, as its Permissions page
/// writes them: all of them or none, with the same refusals and audit events.
/// Only the rows the call changes are written. A row left as it was stored is
/// not the caller's to answer for, so a grant made to it meanwhile stays.
async fn write_site_grants(
    ctx: &ToolContext,
    site: Uuid,
    type_name: &str,
    roles: &[RoleGrants],
    stored: &AccessRules,
    rules: &AccessRules,
) -> Result<(), ToolError> {
    let changed: Vec<(String, &AccessRule)> = rules
        .iter()
        .filter(|(key, rule)| !rule.anyone && stored.get(*key) != Some(*rule))
        .map(|((field, op), rule)| (field_limits::permission(op, type_name, field), rule))
        .collect();
    if changed.is_empty() {
        return Ok(());
    }
    let within: HashSet<String> = changed.iter().map(|(name, _)| name.clone()).collect();
    let desired: Vec<(Uuid, Vec<String>)> = roles
        .iter()
        .map(|role| {
            let wanted = changed
                .iter()
                .filter(|(_, rule)| rule.roles.contains(&role.id))
                .map(|(name, _)| name.clone())
                .collect();
            (role.id, wanted)
        })
        .collect();
    let state = &ctx.state;
    as_caller(
        ctx,
        site_roles::set_site_role_grants(state.db(), state.audit_trail(), site, &desired, &within),
    )
    .await
    .map_err(|e| match e.downcast_ref::<RoleRefused>() {
        // A role deleted since it was read.
        Some(refused) => ToolError::invalid("/rules", refused.to_string()),
        None => internal(e),
    })?;
    changed_here(state);
    Ok(())
}

fn field_access_set() -> Tool {
    Tool::new(
        FIELD_ACCESS_SET,
        "Set who may see and change fields",
        "Set, for fields of a content type, who may see and who may change each one: anyone who \
         can see the item, or only some roles. A limit is stored on the field and the roles get \
         the permission `view field <type> <field>` or `edit field <type> <field>`. A role may \
         not change a field it may not see. The Field access tab of a content type saves \
         through this tool.",
        Effect::Write,
        ADMINISTER_SITE,
        |ctx: ToolContext, input: FieldAccessSetInput| async move {
            let type_name = input.content_type.clone();
            let Resolved {
                fields,
                roles,
                stored,
                rules,
            } = resolve(&ctx, &input).await?;
            let problems = access_problems(&type_name, &fields, &roles, &rules, &stored, &ctx.user);
            if !problems.is_empty() {
                let message = problems
                    .iter()
                    .map(|p| p.describe(&roles))
                    .collect::<Vec<_>>()
                    .join("; ");
                return Err(ToolError::invalid("/rules", message));
            }

            // The limits, one write for the type.
            let limits: Vec<(String, FieldLimits)> = fields
                .iter()
                .map(|f| {
                    let limited = |op| {
                        rules
                            .get(&(f.field_name.clone(), op))
                            .is_some_and(|r| !r.anyone)
                    };
                    (
                        f.field_name.clone(),
                        FieldLimits {
                            view: limited("view"),
                            edit: limited("edit"),
                        },
                    )
                })
                .collect();
            if type_name == crate::content::kind::PROFILE_TYPE {
                // A field being checked is held to what a unique one is.
                let checks = UniqueCheck::of_type(ctx.state.db(), &type_name)
                    .await
                    .map_err(internal)?;
                for (field, (_, limit)) in fields.iter().zip(&limits) {
                    let held = crate::content::unique_check::asking(field, &checks);
                    let mut next = held.clone();
                    limit.store(&mut next);
                    if profile_kind::makes_closed_unique(Some(&held), &next) {
                        let why = profile_kind::UNIQUE_AND_CLOSED;
                        return Err(ToolError::invalid(
                            "/rules",
                            format!("{}: {why}", field.label),
                        ));
                    }
                }
                // What the type's write would refuse, before a role is given anything.
                let now = serde_json::json!({ "fields": fields });
                let site = Some(crate::tenant_scope::write_tenant());
                let mut conn = ctx.state.db().acquire().await.map_err(|e| internal(e.into()))?;
                if let Some(left) = profile_kind::links_left(&mut conn, site, &now, &now)
                    .await
                    .map_err(internal)?
                {
                    return Err(ToolError::invalid("/rules", format!("{left}.")));
                }
            }

            // The grants of every limited row come first: a field is limited
            // only once the roles that may pass the limit hold their grants,
            // and a failure leaves the limits as they were. An open row's
            // grants are left alone.
            match people::site() {
                Some(site) => {
                    write_site_grants(&ctx, site, &type_name, &roles, &stored, &rules).await?;
                }
                None => write_network_grants(&ctx, &type_name, &roles, &rules).await?,
            }

            ctx.state
                .content_types()
                .set_field_limits(&type_name, &limits)
                .await
                .map_err(internal)?;

            // A decision cached under the old limits goes now, on every server.
            ctx.state.items().flush_field_access_cache();
            crate::cache::generation::bump(crate::cache::generation::CacheKind::FieldAccess);

            // The search vector leaves out a field limited to see. A type with
            // any such field is rebuilt on every save, so a rebuild that failed
            // once is repaired by saving again. Once no field is limited to see,
            // nothing marks a rebuild that failed: the index then leaves out
            // more than it should, never less.
            let touches_view = limits.iter().any(|(_, l)| l.view)
                || fields
                    .iter()
                    .any(|f| FieldLimits::from_settings(&f.settings).view);
            let reindexed = if touches_view {
                match ctx.state.search().reindex_own_type(&type_name).await {
                    Ok(_) => true,
                    Err(e) => {
                        tracing::error!(error = %e, content_type = %type_name, "failed to reindex after field limits");
                        false
                    }
                }
            } else {
                true
            };
            tracing::info!(log_type = "config", user_id = %ctx.user.id, content_type = %type_name, "field access changed");
            Ok(FieldAccessSetOutput {
                content_type: type_name,
                fields: limits
                    .into_iter()
                    .map(|(field, l)| FieldLimitOut {
                        field,
                        view_limited: l.view,
                        edit_limited: l.edit,
                    })
                    .collect(),
                reindexed,
            })
        },
    )
    .on_a_site(ADMINISTER_SITE_ITEM_TYPES)
    .idempotent(true)
    .with_describe(|ctx: ToolContext, input: FieldAccessSetInput| async move {
        let Resolved { roles, rules, .. } = resolve(&ctx, &input).await?;
        let mut limited = Vec::new();
        for ((field, op), rule) in &rules {
            if rule.anyone {
                continue;
            }
            let names: Vec<&str> = roles
                .iter()
                .filter(|r| rule.roles.contains(&r.id))
                .map(|r| r.name.as_str())
                .collect();
            let verb = if *op == "view" { "see" } else { "change" };
            limited.push(format!("{verb} {field}: {}", names.join(", ")));
        }
        let summary = if limited.is_empty() {
            format!(
                "Let anyone who can see a {} item see and change every field.",
                input.content_type
            )
        } else {
            format!(
                "On {}, only these roles (and {}) may {}.",
                input.content_type,
                if people::site().is_some() {
                    "owners"
                } else {
                    "administrators"
                },
                limited.join("; ")
            )
        };
        Ok(Description {
            summary,
            details: serde_json::json!({
                "content_type": input.content_type,
                "rules": input.rules,
            }),
        })
    })
}

// =============================================================================
// content_type_restore
// =============================================================================

/// What putting a changed type back does.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct RestoreChanges {
    /// The label it has now.
    pub label: String,
    /// The label it is shipped with.
    pub shipped_label: String,
    /// The machine names of the fields it loses.
    pub fields_lost: Vec<String>,
    /// The labels of the fields it loses.
    pub fields_lost_labels: Vec<String>,
}

/// What putting `type_name` back on the request's site does; `None` when the
/// site has not changed it, or no shipped type covers it.
///
/// # Errors
///
/// When the types cannot be read.
pub async fn restore_changes(
    state: &AppState,
    type_name: &str,
) -> anyhow::Result<Option<RestoreChanges>> {
    let site = crate::tenant_scope::write_tenant();
    let Some(own) = ItemType::find_own(state.db(), site, type_name).await? else {
        return Ok(None);
    };
    let main = site == crate::models::tenant::DEFAULT_TENANT_ID;
    let Some(shipped) = ItemType::find_shared(state.db(), type_name)
        .await?
        .filter(|row| (!row.template || main) && row.item_type.kind == own.kind)
    else {
        return Ok(None);
    };
    let fields_lost =
        crate::content::type_import::removed_fields(&own.settings, &shipped.item_type.settings);
    let label_of = |name: &String| {
        own.settings
            .get("fields")
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
            .find(|f| f.get("field_name").and_then(serde_json::Value::as_str) == Some(name))
            .and_then(|f| f.get("label"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or(name)
            .to_string()
    };
    Ok(Some(RestoreChanges {
        label: own.label.clone(),
        shipped_label: shipped.item_type.label,
        fields_lost_labels: fields_lost.iter().map(label_of).collect(),
        fields_lost,
    }))
}

/// The input of `content_type_restore`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ContentTypeRestoreInput {
    /// The content type's machine name.
    pub content_type: String,
}

/// The output of `content_type_restore`.
#[derive(Debug, Serialize, JsonSchema)]
struct ContentTypeRestoreOutput {
    /// The content type.
    content_type: String,
    /// The fields the site had added, which the type no longer has. Items keep
    /// the values they hold in them.
    fields_removed: Vec<String>,
    /// False when the type was put back but the search index could not be
    /// rebuilt for its items.
    reindexed: bool,
}

/// What `input` puts back, or that there is nothing to.
async fn to_restore(
    ctx: &ToolContext,
    input: &ContentTypeRestoreInput,
) -> Result<RestoreChanges, ToolError> {
    restore_changes(&ctx.state, &input.content_type)
        .await
        .map_err(internal)?
        .ok_or_else(|| {
            ToolError::not_found(format!(
                "this site has not changed a shipped content type named {}",
                input.content_type
            ))
        })
}

fn content_type_restore() -> Tool {
    Tool::new(
        CONTENT_TYPE_RESTORE,
        "Put a content type back as shipped",
        "Put a content type this site changed back as the system or its plugin ships it: its \
         name, its settings and its fields. What the site changed in the type is lost. Items \
         stay, and keep the values they hold in a field the type no longer has. A content type \
         the site made itself cannot be put back.",
        Effect::Destructive,
        ADMINISTER_SITE,
        |ctx: ToolContext, input: ContentTypeRestoreInput| async move {
            let type_name = input.content_type.clone();
            let Some(fields_removed) = ctx
                .state
                .content_types()
                .restore(&type_name)
                .await
                .map_err(|e| match used_for_links(&e) {
                    Some(message) => ToolError::Conflict {
                        message,
                        detail: None,
                    },
                    None => busy_or_internal(e),
                })?
            else {
                return Err(ToolError::not_found(format!(
                    "this site has not changed a shipped content type named {type_name}"
                )));
            };
            if !fields_removed.is_empty() {
                ctx.state.permissions().invalidate_all();
            }
            // A decision cached under the site's limits goes now, everywhere.
            ctx.state.items().flush_field_access_cache();
            crate::cache::generation::bump(crate::cache::generation::CacheKind::FieldAccess);
            ctx.state.reconcile_field_indexes();
            let reindexed = match ctx.state.search().reindex_own_type(&type_name).await {
                Ok(_) => true,
                Err(e) => {
                    tracing::error!(error = %e, content_type = %type_name, "failed to reindex a type put back");
                    false
                }
            };
            tracing::info!(log_type = "config", user_id = %ctx.user.id, content_type = %type_name, "content type put back as shipped");
            Ok(ContentTypeRestoreOutput {
                content_type: type_name,
                fields_removed,
                reindexed,
            })
        },
    )
    .on_a_site(ADMINISTER_SITE_ITEM_TYPES)
    .with_describe(|ctx: ToolContext, input: ContentTypeRestoreInput| async move {
        let changes = to_restore(&ctx, &input).await?;
        let fields = if changes.fields_lost.is_empty() {
            String::new()
        } else {
            format!(" It loses the fields {}.", changes.fields_lost.join(", "))
        };
        Ok(Description {
            summary: format!(
                "Put the content type {} back as shipped, named {}.{fields}",
                input.content_type, changes.shipped_label
            ),
            details: serde_json::json!({
                "content_type": input.content_type,
                "fields_removed": changes.fields_lost,
            }),
        })
    })
}

// =============================================================================
// The check of a field that is to be unique
// =============================================================================

/// [`Busy`] as what the caller may do about it, and anything else as internal.
fn busy_or_internal(error: anyhow::Error) -> ToolError {
    if error.is::<Busy>() {
        return ToolError::conflict(Busy.to_string(), None);
    }
    internal(error)
}

/// What `unique_check_again` and `unique_check_cancel` take.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UniqueCheckInput {
    /// The machine name of the content type.
    pub content_type: String,
    /// The machine name of the field.
    pub field: String,
    /// On the main site, when it has changed the type: the check of the type as the sites
    /// that have not changed it read it, and not the main site's own.
    #[serde(default)]
    pub other_sites: bool,
}

/// What both answer.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct UniqueCheckOutput {
    /// The machine name of the content type.
    pub content_type: String,
    /// The machine name of the field.
    pub field: String,
}

/// The check `input` names, which the request may change.
async fn unique_check_of(
    ctx: &ToolContext,
    input: &UniqueCheckInput,
) -> Result<UniqueCheck, ToolError> {
    let pool = ctx.state.db();
    let found = match input.other_sites {
        true => UniqueCheck::of_others(pool, &input.content_type, &input.field).await,
        false => UniqueCheck::find(pool, &input.content_type, &input.field).await,
    };
    found
        .map_err(internal)?
        .filter(UniqueCheck::is_ours)
        .ok_or_else(|| no_unique_check(input))
}

fn no_unique_check(input: &UniqueCheckInput) -> ToolError {
    ToolError::not_found(format!(
        "no check of the field {} of {} is there to change",
        input.field, input.content_type
    ))
}

fn unique_check_again() -> Tool {
    Tool::new(
        UNIQUE_CHECK_AGAIN,
        "Check again whether a field can be unique",
        "Check the stored values of a field again, after a check found values that more than \
         one item holds and those were changed. When every value is held once, the field \
         becomes unique: no two items may then have the same value in it.",
        Effect::Write,
        ADMINISTER_SITE,
        |ctx: ToolContext, input: UniqueCheckInput| async move {
            let check = unique_check_of(&ctx, &input).await?;
            let again = check.again(ctx.state.db()).await.map_err(|e| {
                if e.is::<ClosedField>() {
                    return ToolError::invalid("/field", e.to_string());
                }
                busy_or_internal(e)
            })?;
            if !again {
                return Err(no_unique_check(&input));
            }
            tracing::info!(log_type = "config", user_id = %ctx.user.id, content_type = %input.content_type, field = %input.field, "a field's values are checked again");
            Ok(UniqueCheckOutput {
                content_type: input.content_type,
                field: input.field,
            })
        },
    )
    .on_a_site(ADMINISTER_SITE_ITEM_TYPES)
    .with_describe(|ctx: ToolContext, input: UniqueCheckInput| async move {
        unique_check_of(&ctx, &input).await?;
        Ok(Description {
            summary: format!(
                "Check the values of the field {} of {} again, and make it unique when no two \
                 items have the same one.",
                input.field, input.content_type
            ),
            details: serde_json::json!({
                "content_type": input.content_type,
                "field": input.field,
            }),
        })
    })
}

fn unique_check_cancel() -> Tool {
    Tool::new(
        UNIQUE_CHECK_CANCEL,
        "Cancel making a field unique",
        "Cancel the check of a field that is to be unique, or forget the values it found that \
         more than one item holds. The field stays as it is: items may have the same value.",
        Effect::Write,
        ADMINISTER_SITE,
        |ctx: ToolContext, input: UniqueCheckInput| async move {
            let check = unique_check_of(&ctx, &input).await?;
            if !check.cancel(ctx.state.db()).await.map_err(busy_or_internal)? {
                return Err(no_unique_check(&input));
            }
            tracing::info!(log_type = "config", user_id = %ctx.user.id, content_type = %input.content_type, field = %input.field, "the check of a field is cancelled");
            Ok(UniqueCheckOutput {
                content_type: input.content_type,
                field: input.field,
            })
        },
    )
    .on_a_site(ADMINISTER_SITE_ITEM_TYPES)
    .with_describe(|ctx: ToolContext, input: UniqueCheckInput| async move {
        unique_check_of(&ctx, &input).await?;
        Ok(Description {
            summary: format!(
                "Cancel making the field {} of {} unique.",
                input.field, input.content_type
            ),
            details: serde_json::json!({
                "content_type": input.content_type,
                "field": input.field,
            }),
        })
    })
}

// =============================================================================
// Going back to the shipped search weights
// =============================================================================

/// What the `search_weights_restore` tool takes.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SearchWeightsRestoreInput {
    /// The machine name of the content type.
    pub content_type: String,
}

/// What the `search_weights_restore` tool answers.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct SearchWeightsRestoreOutput {
    /// The machine name of the content type.
    pub content_type: String,
    /// The weight of each field that has one now, by field.
    pub weights: std::collections::BTreeMap<String, String>,
}

/// The weights the request's site has for `type_name` once it gives up its own:
/// the shipped ones. `None` when it has none of its own to give up.
///
/// # Errors
///
/// When a statement fails.
pub async fn weights_restored(
    state: &AppState,
    type_name: &str,
) -> anyhow::Result<Option<Vec<FieldConfig>>> {
    let site = crate::tenant_scope::write_tenant();
    if !weights::is_own(state.db(), site, type_name).await? {
        return Ok(None);
    }
    Ok(Some(weights::shipped(state.db(), type_name).await?))
}

async fn weights_to_restore(
    ctx: &ToolContext,
    input: &SearchWeightsRestoreInput,
) -> Result<Vec<FieldConfig>, ToolError> {
    let missing = || {
        ToolError::not_found(format!(
            "this site has set no search weights for a content type named {}",
            input.content_type
        ))
    };
    if !administered_here(&ctx.state, &input.content_type).await {
        return Err(missing());
    }
    weights_restored(&ctx.state, &input.content_type)
        .await
        .map_err(internal)?
        .ok_or_else(missing)
}

fn search_weights_restore() -> Tool {
    Tool::new(
        SEARCH_WEIGHTS_RESTORE,
        "Go back to the shipped search weights",
        "Give up every search weight this site set or removed for a content type, so that its \
         fields have the weights the system or a plugin ships again. The site's content of the \
         type is indexed again at the next cron run.",
        Effect::Destructive,
        ADMINISTER_SITE,
        |ctx: ToolContext, input: SearchWeightsRestoreInput| async move {
            let shipped = weights_to_restore(&ctx, &input).await?;
            let site = crate::tenant_scope::write_tenant();
            weights::restore(ctx.state.db(), site, &input.content_type)
                .await
                .map_err(internal)?;
            ctx.state
                .audit_trail()
                .record(
                    "restore",
                    weights::AUDIT_ENTITY,
                    &input.content_type,
                    Some(ctx.user.id),
                    serde_json::json!({}),
                )
                .await;
            tracing::info!(log_type = "config", user_id = %ctx.user.id, content_type = %input.content_type, "search weights put back as shipped");
            Ok(SearchWeightsRestoreOutput {
                content_type: input.content_type,
                weights: shipped
                    .into_iter()
                    .map(|w| (w.field_name, w.weight.to_string()))
                    .collect(),
            })
        },
    )
    .on_a_site(ADMINISTER_SITE_ITEM_TYPES)
    .with_describe(|ctx: ToolContext, input: SearchWeightsRestoreInput| async move {
        let shipped = weights_to_restore(&ctx, &input).await?;
        let weights: Vec<String> = shipped
            .iter()
            .map(|w| format!("{} {}", w.field_name, w.weight))
            .collect();
        let then = if weights.is_empty() {
            "no field has a weight of its own".to_string()
        } else {
            format!("the weights are {}", weights.join(", "))
        };
        Ok(Description {
            summary: format!(
                "Give up this site's own search weights of {}: {then}.",
                input.content_type
            ),
            details: serde_json::json!({
                "content_type": input.content_type,
                "weights": weights,
            }),
        })
    })
}
