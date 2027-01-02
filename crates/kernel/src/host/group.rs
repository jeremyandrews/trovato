//! Group host functions (B298c): membership as the acting user.
//!
//! A plugin reads and changes group membership as the user the request is
//! for. Every call is decided by the group's rules for that user: a plugin
//! never acts with more authority than the person it serves, and the kernel
//! background principal acts as itself.
//!
//! - `is-member`, `member-roles`, `has-permission`: the user's standing.
//! - `allows`: whether the groups an item is in let the user view, update or
//!   delete it, for a `tap_item_access` handler, which may not read items.
//! - `my-groups`, `group-members`: paged lists. `group-members` lists active
//!   members, and everyone else too for a user who may administer members.
//! - `add-relationship`, `remove-relationship`: `{"kind": "member" | "content",
//!   "target_id": uuid, "item_type"?, ...}`. A member relationship for the
//!   acting user is a join or a request, by the group's policy; for another
//!   user it is an invitation (policy `invite`) or an addition (any policy),
//!   made by an administrator. Removing the acting user's own is a leave.
//! - `group-directory` (BG118): the directory of the site's group types and the
//!   groups of each the user may view, with their counts, in one call.
//!
//! The caller needs the `group-api` host interface.

use anyhow::Result;
use serde::Deserialize;
use uuid::Uuid;
use wasmtime::Linker;

use super::trace::TracedLinker;
use super::{read_string_from_memory, write_string_to_memory};

/// Write `json` whole, or fail with `ERR_SDK_OUTPUT_BUFFER_EXCEEDED`: a reply cut
/// short would be read as complete, broken JSON.
fn write_whole(
    memory: &wasmtime::Memory,
    caller: &mut wasmtime::Caller<'_, PluginState>,
    out_ptr: i32,
    out_max: i32,
    json: &str,
) -> i32 {
    if json.len() > usize::try_from(out_max).unwrap_or(0) {
        return host_errors::ERR_SDK_OUTPUT_BUFFER_EXCEEDED;
    }
    write_string_to_memory(memory, caller, out_ptr, out_max, json)
        .unwrap_or(host_errors::ERR_PARAM2_OR_OUTPUT)
}
use crate::group::{ADMINISTER_MEMBERS, GroupError, GroupService, JoinPolicy, MemberState};
use crate::plugin::{PluginState, WasmtimeExt};
use crate::tap::{RequestServices, UserContext};
use trovato_sdk::host_errors;

/// The most rows one list call returns.
pub const MAX_PAGE: i64 = 100;

/// A new item to create in the group, in one transaction with its relationship.
#[derive(Debug, Deserialize)]
struct NewContent {
    item_type: String,
    title: String,
    #[serde(default)]
    fields: Option<serde_json::Value>,
    #[serde(default)]
    status: Option<i16>,
}

/// What `add-relationship` and `remove-relationship` accept.
#[derive(Debug, Deserialize)]
struct Relationship {
    kind: String,
    /// The user or item. Absent for an invitation by name or email, and for a new item.
    #[serde(default)]
    target_id: Option<Uuid>,
    /// `approve`, `reject` or `invite` for a member of another user; `roles` sets
    /// their individual roles.
    #[serde(default)]
    op: Option<String>,
    /// For `op` `invite`: a user name or an email address.
    #[serde(default)]
    name_or_email: Option<String>,
    /// For a new item in the group: `{item_type, title, fields?, status?}`.
    #[serde(default)]
    create: Option<NewContent>,
    /// For a member relationship added by an administrator.
    #[serde(default)]
    roles: Vec<String>,
}

fn parse_group(id: &str) -> Result<Uuid, i32> {
    Uuid::parse_str(id.trim()).map_err(|_| host_errors::ERR_GROUP_INVALID)
}

/// Map a service error to the code a plugin reads.
fn code_of(e: &anyhow::Error) -> i32 {
    match e.downcast_ref::<GroupError>() {
        Some(GroupError::NotAGroup(_) | GroupError::NoItem(_) | GroupError::NoUser(_)) => {
            host_errors::ERR_GROUP_NOT_FOUND
        }
        Some(GroupError::NotAllowed | GroupError::AnonymousMember) => host_errors::ERR_GROUP_DENIED,
        Some(GroupError::MemberLimit(_)) => host_errors::ERR_GROUP_LIMIT,
        Some(
            GroupError::InvalidType(_)
            | GroupError::ListedAsContent(..)
            | GroupError::ContentTypeInUse(_),
        ) => host_errors::ERR_GROUP_INVALID,
        Some(GroupError::UnknownRole(_) | GroupError::UnknownUserName(_)) => {
            host_errors::ERR_GROUP_INVALID
        }
        Some(_) => host_errors::ERR_GROUP_CONFLICT,
        None => {
            tracing::warn!(error = %e, "group host call failed");
            host_errors::ERR_SQL_FAILED
        }
    }
}

fn service(services: &RequestServices) -> Result<std::sync::Arc<GroupService>, i32> {
    services.group_service().ok_or(host_errors::ERR_NO_SERVICES)
}

/// `is-member`: whether `user` is an active member of the group.
pub async fn is_member(
    services: &RequestServices,
    user: &UserContext,
    group: &str,
) -> Result<bool, i32> {
    let groups = service(services)?;
    let id = parse_group(group)?;
    if !matches!(user.actor(), crate::tap::Actor::User(_)) {
        return Ok(false);
    }
    let state = groups
        .membership(id, user.id)
        .await
        .map_err(|e| code_of(&e))?;
    Ok(state == Some(MemberState::Active))
}

/// `member-roles`: the user's individual roles, a JSON array.
pub async fn member_roles(
    services: &RequestServices,
    user: &UserContext,
    group: &str,
) -> Result<String, i32> {
    let groups = service(services)?;
    let id = parse_group(group)?;
    let roles = if !matches!(user.actor(), crate::tap::Actor::User(_)) {
        Vec::new()
    } else {
        groups
            .individual_roles(id, user.id)
            .await
            .map_err(|e| code_of(&e))?
    };
    serde_json::to_string(&roles).map_err(|_| host_errors::ERR_SERIALIZE_FAILED)
}

/// `has-permission`: whether the user holds the group permission.
pub async fn has_permission(
    services: &RequestServices,
    user: &UserContext,
    group: &str,
    permission: &str,
) -> Result<bool, i32> {
    let groups = service(services)?;
    let id = parse_group(group)?;
    groups
        .can(id, user, permission)
        .await
        .map_err(|e| code_of(&e))
}

/// `allows`: whether group rules let the user do `operation` to the item.
/// An item that does not exist here is answered as one they may not touch.
pub async fn allows(
    services: &RequestServices,
    user: &UserContext,
    item: &str,
    operation: &str,
) -> Result<bool, i32> {
    if crate::group::normalize_operation(operation).is_none() {
        return Err(host_errors::ERR_GROUP_INVALID);
    }
    let id = parse_group(item)?;
    let items = services
        .item_service()
        .ok_or(host_errors::ERR_NO_SERVICES)?;
    let Some(item) = crate::models::Item::find_by_id(&services.db, id)
        .await
        .map_err(|e| code_of(&e))?
    else {
        return Ok(false);
    };
    items
        .groups_allow(&item, operation, user)
        .await
        .map_err(|e| code_of(&e))
}

/// `my-groups`: `{"total", "groups": [...]}` for the acting user.
pub async fn my_groups(
    services: &RequestServices,
    user: &UserContext,
    offset: i64,
    limit: i64,
) -> Result<String, i32> {
    let groups = service(services)?;
    if !matches!(user.actor(), crate::tap::Actor::User(_)) {
        return Ok(r#"{"total":0,"groups":[]}"#.to_string());
    }
    let (rows, total) = groups
        .groups_of_user(user.id, None, limit.clamp(1, MAX_PAGE), offset)
        .await
        .map_err(|e| code_of(&e))?;
    serde_json::to_string(&serde_json::json!({"total": total, "groups": rows}))
        .map_err(|_| host_errors::ERR_SERIALIZE_FAILED)
}

/// `group-members`: `{"total", "members": [...]}`. Active members for
/// anyone who may view the group; pending and invited ones too for a user
/// who may administer members.
pub async fn group_members(
    services: &RequestServices,
    user: &UserContext,
    group: &str,
    offset: i64,
    limit: i64,
) -> Result<String, i32> {
    let groups = service(services)?;
    let id = parse_group(group)?;
    if !groups.can_view(id, user).await.map_err(|e| code_of(&e))? {
        return Err(host_errors::ERR_GROUP_DENIED);
    }
    let admin = groups
        .can(id, user, ADMINISTER_MEMBERS)
        .await
        .map_err(|e| code_of(&e))?;
    let state = if admin {
        None
    } else {
        Some(MemberState::Active)
    };
    let (rows, total) = groups
        .members(id, state, limit.clamp(1, MAX_PAGE), offset)
        .await
        .map_err(|e| code_of(&e))?;
    serde_json::to_string(&serde_json::json!({"total": total, "members": rows}))
        .map_err(|_| host_errors::ERR_SERIALIZE_FAILED)
}

/// `add-relationship`: the action taken, as `{"action": "..."}`.
pub async fn add_relationship(
    services: &RequestServices,
    user: &UserContext,
    group: &str,
    request_json: &str,
) -> Result<String, i32> {
    // A background principal (a plugin running on a notification) holds the
    // kernel's authority; a plugin may change membership only as a user.
    if user.is_background() {
        return Err(host_errors::ERR_GROUP_DENIED);
    }
    let groups = service(services)?;
    let id = parse_group(group)?;
    let req: Relationship =
        serde_json::from_str(request_json).map_err(|_| host_errors::ERR_PARAM_DESERIALIZE)?;
    let out = |action: &str| Ok(serde_json::json!({"action": action}).to_string());
    match req.kind.as_str() {
        "member" => {
            // An invitation by name or email names no id yet.
            if req.op.as_deref() == Some("invite")
                && let Some(who) = req.name_or_email.as_deref()
            {
                groups
                    .invite_by_name_or_email(id, who, user)
                    .await
                    .map_err(|e| code_of(&e))?;
                return out("invite");
            }
            if req.op.as_deref() == Some("add")
                && let Some(who) = req.name_or_email.as_deref()
            {
                groups
                    .add_by_name_or_email(id, who, &req.roles, user)
                    .await
                    .map_err(|e| code_of(&e))?;
                return out("add");
            }
            let target = req.target_id.ok_or(host_errors::ERR_GROUP_INVALID)?;
            if req.op.as_deref() == Some("accept") {
                groups.accept(id, user).await.map_err(|e| code_of(&e))?;
                return out("accept");
            }
            if target == user.id {
                let policy = groups
                    .type_of_group(id)
                    .await
                    .map_err(|e| code_of(&e))?
                    .join_policy;
                return match policy {
                    JoinPolicy::Open => {
                        match groups.join(id, user).await {
                            Ok(()) => {}
                            // The creator is a member from the start (BG128),
                            // so a plugin that joins them to the group it just
                            // created for them finds its work done.
                            Err(e)
                                if matches!(
                                    e.downcast_ref::<GroupError>(),
                                    Some(GroupError::AlreadyMember)
                                ) => {}
                            Err(e) => return Err(code_of(&e)),
                        }
                        out("join")
                    }
                    JoinPolicy::Request => {
                        groups.request(id, user).await.map_err(|e| code_of(&e))?;
                        out("request")
                    }
                    // An invitation is answered, not asked for.
                    JoinPolicy::Invite => {
                        groups.accept(id, user).await.map_err(|e| code_of(&e))?;
                        out("accept")
                    }
                    JoinPolicy::Closed => Err(host_errors::ERR_GROUP_CONFLICT),
                };
            }
            match req.op.as_deref() {
                Some("approve") => {
                    groups
                        .approve(id, target, user)
                        .await
                        .map_err(|e| code_of(&e))?;
                    out("approve")
                }
                Some("reject") => {
                    groups
                        .reject(id, target, user)
                        .await
                        .map_err(|e| code_of(&e))?;
                    out("reject")
                }
                Some("invite") => {
                    groups
                        .invite(id, target, user)
                        .await
                        .map_err(|e| code_of(&e))?;
                    out("invite")
                }
                Some("roles") => {
                    groups
                        .set_roles_as(id, target, &req.roles, user)
                        .await
                        .map_err(|e| code_of(&e))?;
                    out("role_change")
                }
                None => {
                    groups
                        .add_as(id, target, &req.roles, user)
                        .await
                        .map_err(|e| code_of(&e))?;
                    out("add")
                }
                Some(_) => Err(host_errors::ERR_GROUP_INVALID),
            }
        }
        "content" => {
            if let Some(new) = req.create {
                let item = groups
                    .create_content_as(
                        id,
                        &new.item_type,
                        &new.title,
                        new.fields.unwrap_or_else(|| serde_json::json!({})),
                        new.status.unwrap_or(1),
                        user,
                    )
                    .await
                    .map_err(|e| code_of(&e))?;
                return Ok(
                    serde_json::json!({"action": "content_add", "item_id": item.id}).to_string(),
                );
            }
            let target = req.target_id.ok_or(host_errors::ERR_GROUP_INVALID)?;
            groups
                .add_content_as(id, target, user)
                .await
                .map_err(|e| code_of(&e))?;
            out("content_add")
        }
        _ => Err(host_errors::ERR_GROUP_INVALID),
    }
}

/// `remove-relationship`: whether there was one to remove.
pub async fn remove_relationship(
    services: &RequestServices,
    user: &UserContext,
    group: &str,
    request_json: &str,
) -> Result<bool, i32> {
    // A background principal (a plugin running on a notification) holds the
    // kernel's authority; a plugin may change membership only as a user.
    if user.is_background() {
        return Err(host_errors::ERR_GROUP_DENIED);
    }
    let groups = service(services)?;
    let id = parse_group(group)?;
    let req: Relationship =
        serde_json::from_str(request_json).map_err(|_| host_errors::ERR_PARAM_DESERIALIZE)?;
    let target = req.target_id.ok_or(host_errors::ERR_GROUP_INVALID)?;
    match req.kind.as_str() {
        // An answer to an invitation or a withdrawal names the state it is
        // for, so a stale form cannot end a membership that changed since.
        "member" if target == user.id && req.op.as_deref() == Some("decline") => groups
            .decline(id, user)
            .await
            .map(|()| true)
            .map_err(|e| code_of(&e)),
        "member"
            if target == user.id && matches!(req.op.as_deref(), Some("withdraw" | "leave")) =>
        {
            let state = if req.op.as_deref() == Some("withdraw") {
                MemberState::Pending
            } else {
                MemberState::Active
            };
            match groups.leave_in(id, user, Some(state)).await {
                Ok(()) => Ok(true),
                Err(e) => Err(code_of(&e)),
            }
        }
        "member" if target == user.id => match groups.leave(id, user).await {
            Ok(()) => Ok(true),
            Err(e)
                if matches!(
                    e.downcast_ref::<GroupError>(),
                    Some(GroupError::NotMember(_))
                ) =>
            {
                Ok(false)
            }
            Err(e) => Err(code_of(&e)),
        },
        "member" => groups
            .remove_as(id, target, user)
            .await
            .map_err(|e| code_of(&e)),
        "content" => groups
            .remove_content_as(id, target, user)
            .await
            .map_err(|e| code_of(&e)),
        _ => Err(host_errors::ERR_GROUP_INVALID),
    }
}

macro_rules! memory_or_bail {
    ($caller:expr) => {
        match $caller.get_export("memory") {
            Some(wasmtime::Extern::Memory(m)) => m,
            _ => return host_errors::ERR_MEMORY_MISSING,
        }
    };
}

/// Register the group host functions.
pub fn register_group_functions(linker: &mut Linker<PluginState>) -> Result<()> {
    // is-member(group) -> 1, 0 or an error code
    linker
        .func_wrap_async_traced(
            "trovato:kernel/group-api",
            "is-member",
            |mut caller: wasmtime::Caller<'_, PluginState>, (g_ptr, g_len): (i32, i32)| {
                Box::new(async move {
                    let memory = memory_or_bail!(caller);
                    let Ok(group) = read_string_from_memory(&memory, &caller, g_ptr, g_len) else {
                        return host_errors::ERR_PARAM1_READ;
                    };
                    let Some(services) = caller.data().request.services().cloned() else {
                        return host_errors::ERR_NO_SERVICES;
                    };
                    let user = caller.data().request.user.clone();
                    match is_member(&services, &user, &group).await {
                        Ok(b) => i32::from(b),
                        Err(code) => code,
                    }
                })
            },
        )
        .into_anyhow()?;

    // has-permission(group, permission) -> 1, 0 or an error code
    linker
        .func_wrap_async_traced(
            "trovato:kernel/group-api",
            "has-permission",
            |mut caller: wasmtime::Caller<'_, PluginState>,
             (g_ptr, g_len, p_ptr, p_len): (i32, i32, i32, i32)| {
                Box::new(async move {
                    let memory = memory_or_bail!(caller);
                    let Ok(group) = read_string_from_memory(&memory, &caller, g_ptr, g_len) else {
                        return host_errors::ERR_PARAM1_READ;
                    };
                    let Ok(permission) = read_string_from_memory(&memory, &caller, p_ptr, p_len)
                    else {
                        return host_errors::ERR_PARAM2_OR_OUTPUT;
                    };
                    let Some(services) = caller.data().request.services().cloned() else {
                        return host_errors::ERR_NO_SERVICES;
                    };
                    let user = caller.data().request.user.clone();
                    match has_permission(&services, &user, &group, &permission).await {
                        Ok(b) => i32::from(b),
                        Err(code) => code,
                    }
                })
            },
        )
        .into_anyhow()?;

    // allows(item, operation) -> 1, 0 or an error code
    linker
        .func_wrap_async_traced(
            "trovato:kernel/group-api",
            "allows",
            |mut caller: wasmtime::Caller<'_, PluginState>,
             (i_ptr, i_len, o_ptr, o_len): (i32, i32, i32, i32)| {
                Box::new(async move {
                    let memory = memory_or_bail!(caller);
                    let Ok(item) = read_string_from_memory(&memory, &caller, i_ptr, i_len) else {
                        return host_errors::ERR_PARAM1_READ;
                    };
                    let Ok(operation) = read_string_from_memory(&memory, &caller, o_ptr, o_len)
                    else {
                        return host_errors::ERR_PARAM2_OR_OUTPUT;
                    };
                    let Some(services) = caller.data().request.services().cloned() else {
                        return host_errors::ERR_NO_SERVICES;
                    };
                    let user = caller.data().request.user.clone();
                    match allows(&services, &user, &item, &operation).await {
                        Ok(b) => i32::from(b),
                        Err(code) => code,
                    }
                })
            },
        )
        .into_anyhow()?;

    // member-roles(group, out) -> bytes written or an error code
    linker
        .func_wrap_async_traced(
            "trovato:kernel/group-api",
            "member-roles",
            |mut caller: wasmtime::Caller<'_, PluginState>,
             (g_ptr, g_len, out_ptr, out_max): (i32, i32, i32, i32)| {
                Box::new(async move {
                    let memory = memory_or_bail!(caller);
                    let Ok(group) = read_string_from_memory(&memory, &caller, g_ptr, g_len) else {
                        return host_errors::ERR_PARAM1_READ;
                    };
                    let Some(services) = caller.data().request.services().cloned() else {
                        return host_errors::ERR_NO_SERVICES;
                    };
                    let user = caller.data().request.user.clone();
                    let json = match member_roles(&services, &user, &group).await {
                        Ok(j) => j,
                        Err(code) => return code,
                    };
                    write_whole(&memory, &mut caller, out_ptr, out_max, &json)
                })
            },
        )
        .into_anyhow()?;

    // my-groups(offset, limit, out) -> bytes written or an error code
    linker
        .func_wrap_async_traced(
            "trovato:kernel/group-api",
            "my-groups",
            |mut caller: wasmtime::Caller<'_, PluginState>,
             (offset, limit, out_ptr, out_max): (i32, i32, i32, i32)| {
                Box::new(async move {
                    let memory = memory_or_bail!(caller);
                    let Some(services) = caller.data().request.services().cloned() else {
                        return host_errors::ERR_NO_SERVICES;
                    };
                    let user = caller.data().request.user.clone();
                    let json = match my_groups(
                        &services,
                        &user,
                        i64::from(offset),
                        i64::from(limit),
                    )
                    .await
                    {
                        Ok(j) => j,
                        Err(code) => return code,
                    };
                    write_whole(&memory, &mut caller, out_ptr, out_max, &json)
                })
            },
        )
        .into_anyhow()?;

    // group-members(group, offset, limit, out) -> bytes written or an error code
    linker
        .func_wrap_async_traced(
            "trovato:kernel/group-api",
            "group-members",
            |mut caller: wasmtime::Caller<'_, PluginState>,
             (g_ptr, g_len, offset, limit, out_ptr, out_max): (i32, i32, i32, i32, i32, i32)| {
                Box::new(async move {
                    let memory = memory_or_bail!(caller);
                    let Ok(group) = read_string_from_memory(&memory, &caller, g_ptr, g_len) else {
                        return host_errors::ERR_PARAM1_READ;
                    };
                    let Some(services) = caller.data().request.services().cloned() else {
                        return host_errors::ERR_NO_SERVICES;
                    };
                    let user = caller.data().request.user.clone();
                    let json = match group_members(
                        &services,
                        &user,
                        &group,
                        i64::from(offset),
                        i64::from(limit),
                    )
                    .await
                    {
                        Ok(j) => j,
                        Err(code) => return code,
                    };
                    write_whole(&memory, &mut caller, out_ptr, out_max, &json)
                })
            },
        )
        .into_anyhow()?;

    // add-relationship(group, request, out) -> bytes written or an error code
    linker
        .func_wrap_async_traced(
            "trovato:kernel/group-api",
            "add-relationship",
            |mut caller: wasmtime::Caller<'_, PluginState>,
             (g_ptr, g_len, r_ptr, r_len, out_ptr, out_max): (i32, i32, i32, i32, i32, i32)| {
                Box::new(async move {
                    let memory = memory_or_bail!(caller);
                    let Ok(group) = read_string_from_memory(&memory, &caller, g_ptr, g_len) else {
                        return host_errors::ERR_PARAM1_READ;
                    };
                    let Ok(request) = read_string_from_memory(&memory, &caller, r_ptr, r_len)
                    else {
                        return host_errors::ERR_PARAM2_OR_OUTPUT;
                    };
                    let Some(services) = caller.data().request.services().cloned() else {
                        return host_errors::ERR_NO_SERVICES;
                    };
                    let user = caller.data().request.user.clone();
                    let json = match add_relationship(&services, &user, &group, &request).await {
                        Ok(j) => j,
                        Err(code) => return code,
                    };
                    write_whole(&memory, &mut caller, out_ptr, out_max, &json)
                })
            },
        )
        .into_anyhow()?;

    // remove-relationship(group, request) -> 1, 0 or an error code
    linker
        .func_wrap_async_traced(
            "trovato:kernel/group-api",
            "remove-relationship",
            |mut caller: wasmtime::Caller<'_, PluginState>,
             (g_ptr, g_len, r_ptr, r_len): (i32, i32, i32, i32)| {
                Box::new(async move {
                    let memory = memory_or_bail!(caller);
                    let Ok(group) = read_string_from_memory(&memory, &caller, g_ptr, g_len) else {
                        return host_errors::ERR_PARAM1_READ;
                    };
                    let Ok(request) = read_string_from_memory(&memory, &caller, r_ptr, r_len)
                    else {
                        return host_errors::ERR_PARAM2_OR_OUTPUT;
                    };
                    let Some(services) = caller.data().request.services().cloned() else {
                        return host_errors::ERR_NO_SERVICES;
                    };
                    let user = caller.data().request.user.clone();
                    match remove_relationship(&services, &user, &group, &request).await {
                        Ok(b) => i32::from(b),
                        Err(code) => code,
                    }
                })
            },
        )
        .into_anyhow()?;

    register_group_type_functions(linker)?;
    register_group_info(linker)
}

/// The permission that administers the main site's group types, on the network
/// host and on a single site.
pub const ADMINISTER_GROUP_TYPES: &str = crate::models::role::ADMINISTER_GROUP_TYPES;

/// The permission that administers group types in the current scope: on a
/// site's own host `administer site group types`, anywhere else
/// [`ADMINISTER_GROUP_TYPES`]. Each opens that site's types alone.
fn may_administer_types(user: &UserContext) -> bool {
    crate::models::role::holds_here(user, ADMINISTER_GROUP_TYPES)
}

/// `group-types`: the site's group types, a JSON array, for a user who may
/// administer them here.
pub async fn list_types(services: &RequestServices, user: &UserContext) -> Result<String, i32> {
    if !may_administer_types(user) {
        return Err(host_errors::ERR_GROUP_DENIED);
    }
    let types = service(services)?
        .list_types()
        .await
        .map_err(|e| code_of(&e))?;
    serde_json::to_string(&types).map_err(|_| host_errors::ERR_SERIALIZE_FAILED)
}

/// `save-group-type`: save one of the site's group types, for a user who may
/// administer them here. The group service validates it.
pub async fn save_type(
    services: &RequestServices,
    user: &UserContext,
    type_json: &str,
) -> Result<(), i32> {
    if !may_administer_types(user) {
        return Err(host_errors::ERR_GROUP_DENIED);
    }
    let groups = service(services)?;
    let t: crate::group::GroupType =
        serde_json::from_str(type_json).map_err(|_| host_errors::ERR_PARAM_DESERIALIZE)?;
    groups.save_type(&t).await.map_err(|e| code_of(&e))
}

/// `delete-group-type`: delete the site's group type `name`, for a user who may
/// administer group types here. Refused with `ERR_GROUP_CONFLICT` while the
/// site has an item of the type, and `ERR_GROUP_NOT_FOUND` when it has no such
/// group type.
pub async fn delete_type(
    services: &RequestServices,
    user: &UserContext,
    name: &str,
) -> Result<(), i32> {
    if !may_administer_types(user) {
        return Err(host_errors::ERR_GROUP_DENIED);
    }
    let groups = service(services)?;
    match groups.delete_unused_type(name).await {
        Ok(true) => Ok(()),
        Ok(false) => Err(host_errors::ERR_GROUP_NOT_FOUND),
        Err(e) => Err(code_of(&e)),
    }
}

/// Register the group type calls.
pub fn register_group_type_functions(linker: &mut Linker<PluginState>) -> Result<()> {
    linker
        .func_wrap_async_traced(
            "trovato:kernel/group-api",
            "group-types",
            |mut caller: wasmtime::Caller<'_, PluginState>, (out_ptr, out_max): (i32, i32)| {
                Box::new(async move {
                    let memory = memory_or_bail!(caller);
                    let Some(services) = caller.data().request.services().cloned() else {
                        return host_errors::ERR_NO_SERVICES;
                    };
                    let user = caller.data().request.user.clone();
                    let json = match list_types(&services, &user).await {
                        Ok(j) => j,
                        Err(code) => return code,
                    };
                    write_whole(&memory, &mut caller, out_ptr, out_max, &json)
                })
            },
        )
        .into_anyhow()?;
    linker
        .func_wrap_async_traced(
            "trovato:kernel/group-api",
            "save-group-type",
            |mut caller: wasmtime::Caller<'_, PluginState>, (t_ptr, t_len): (i32, i32)| {
                Box::new(async move {
                    let memory = memory_or_bail!(caller);
                    let Ok(json) = read_string_from_memory(&memory, &caller, t_ptr, t_len) else {
                        return host_errors::ERR_PARAM1_READ;
                    };
                    let Some(services) = caller.data().request.services().cloned() else {
                        return host_errors::ERR_NO_SERVICES;
                    };
                    let user = caller.data().request.user.clone();
                    match save_type(&services, &user, &json).await {
                        Ok(()) => 0,
                        Err(code) => code,
                    }
                })
            },
        )
        .into_anyhow()?;
    linker
        .func_wrap_async_traced(
            "trovato:kernel/group-api",
            "delete-group-type",
            |mut caller: wasmtime::Caller<'_, PluginState>, (n_ptr, n_len): (i32, i32)| {
                Box::new(async move {
                    let memory = memory_or_bail!(caller);
                    let Ok(name) = read_string_from_memory(&memory, &caller, n_ptr, n_len) else {
                        return host_errors::ERR_PARAM1_READ;
                    };
                    let Some(services) = caller.data().request.services().cloned() else {
                        return host_errors::ERR_NO_SERVICES;
                    };
                    let user = caller.data().request.user.clone();
                    match delete_type(&services, &user, &name).await {
                        Ok(()) => 0,
                        Err(code) => code,
                    }
                })
            },
        )
        .into_anyhow()?;
    Ok(())
}

/// `group-info`: what a group page needs about one group, as the acting
/// user: the group, its type's join policy and roles, the user's standing
/// and what they may do there. Refused (-112) for a user who may not view the
/// group.
pub async fn group_info(
    services: &RequestServices,
    user: &UserContext,
    group: &str,
) -> Result<String, i32> {
    let groups = service(services)?;
    let id = parse_group(group)?;
    if !groups.can_view(id, user).await.map_err(|e| code_of(&e))? {
        return Err(host_errors::ERR_GROUP_DENIED);
    }
    let item = crate::models::Item::find_by_id(&services.db, id)
        .await
        .map_err(|_| host_errors::ERR_SQL_FAILED)?
        .ok_or(host_errors::ERR_GROUP_NOT_FOUND)?;
    let t = groups.type_of_group(id).await.map_err(|e| code_of(&e))?;
    let standing = groups
        .standing(id, user.id)
        .await
        .map_err(|e| code_of(&e))?;
    let stats = groups.stats(id).await.map_err(|e| code_of(&e))?;
    let can = |p: &'static str| {
        let groups = groups.clone();
        async move { groups.can(id, user, p).await.map_err(|e| code_of(&e)) }
    };
    let membership = match standing.membership {
        crate::access::decide::Membership::NotMember => "none",
        crate::access::decide::Membership::Pending => "pending",
        crate::access::decide::Membership::Invited => "invited",
        crate::access::decide::Membership::Active => "active",
    };
    let policy = match t.join_policy {
        JoinPolicy::Open => "open",
        JoinPolicy::Request => "request",
        JoinPolicy::Invite => "invite",
        JoinPolicy::Closed => "closed",
    };
    let individual: Vec<_> = t
        .roles
        .iter()
        .filter(|r| r.scope == crate::group::RoleScope::Individual)
        .map(|r| serde_json::json!({"name": r.name, "label": r.label}))
        .collect();
    let json = serde_json::json!({
        "group_id": item.id,
        "title": item.title,
        "status": item.status,
        "group_type": t.machine_name,
        "type_label": t.label,
        "visibility": if t.is_private() { "private" } else { "public" },
        "join_policy": policy,
        "max_members": t.max_members,
        "invite_expiry_days": t.invite_expiry_days,
        "member_count": stats.as_ref().map_or(0, |s| s.member_count),
        "content_count": stats.as_ref().map_or(0, |s| s.content_count),
        "membership": membership,
        "roles": standing.roles,
        "content_types": t.content_types.iter().map(|c| c.item_type.clone()).collect::<Vec<_>>(),
        "individual_roles": individual,
        "can": {
            "administer_members": can("administer members").await?,
            "create_content": can("create content").await?,
            "update_group": can("update group").await?,
        },
    });
    Ok(json.to_string())
}

/// `group-directory`: the group directory as the acting user sees it in the
/// request's site scope, a JSON array of [`crate::group::DirectoryType`].
/// Every type the site sees is listed; the groups are filled for the type
/// named `type_name` alone, or for every type when it is empty. The groups
/// are the published ones on the request's read `stages` the item check lets
/// the user view; a background principal is refused, as a plugin lists
/// groups only for the person it serves.
pub async fn group_directory(
    services: &RequestServices,
    user: &UserContext,
    stages: &[Uuid],
    type_name: &str,
) -> Result<String, i32> {
    if user.is_background() {
        return Err(host_errors::ERR_GROUP_DENIED);
    }
    // A plugin asked from inside an access decision may not read items.
    if crate::content::reentry::inside_access_decision() {
        return Err(host_errors::ERR_GROUP_DENIED);
    }
    let groups = service(services)?;
    let only = (!type_name.is_empty()).then_some(type_name);
    let directory = groups
        .directory(user, stages, only)
        .await
        .map_err(|e| code_of(&e))?;
    serde_json::to_string(&directory).map_err(|_| host_errors::ERR_SERIALIZE_FAILED)
}

/// Register `group-info` and `group-directory`.
pub fn register_group_info(linker: &mut Linker<PluginState>) -> Result<()> {
    linker
        .func_wrap_async_traced(
            "trovato:kernel/group-api",
            "group-directory",
            |mut caller: wasmtime::Caller<'_, PluginState>,
             (t_ptr, t_len, out_ptr, out_max): (i32, i32, i32, i32)| {
                Box::new(async move {
                    let memory = memory_or_bail!(caller);
                    let Ok(type_name) = read_string_from_memory(&memory, &caller, t_ptr, t_len)
                    else {
                        return host_errors::ERR_PARAM1_READ;
                    };
                    let Some(services) = caller.data().request.services().cloned() else {
                        return host_errors::ERR_NO_SERVICES;
                    };
                    let user = caller.data().request.user.clone();
                    let stages = caller.data().request.read_stages().to_vec();
                    let json = match group_directory(&services, &user, &stages, &type_name).await {
                        Ok(j) => j,
                        Err(code) => return code,
                    };
                    write_whole(&memory, &mut caller, out_ptr, out_max, &json)
                })
            },
        )
        .into_anyhow()?;
    linker
        .func_wrap_async_traced(
            "trovato:kernel/group-api",
            "group-info",
            |mut caller: wasmtime::Caller<'_, PluginState>,
             (g_ptr, g_len, out_ptr, out_max): (i32, i32, i32, i32)| {
                Box::new(async move {
                    let memory = memory_or_bail!(caller);
                    let Ok(group) = read_string_from_memory(&memory, &caller, g_ptr, g_len) else {
                        return host_errors::ERR_PARAM1_READ;
                    };
                    let Some(services) = caller.data().request.services().cloned() else {
                        return host_errors::ERR_NO_SERVICES;
                    };
                    let user = caller.data().request.user.clone();
                    let json = match group_info(&services, &user, &group).await {
                        Ok(j) => j,
                        Err(code) => return code,
                    };
                    write_whole(&memory, &mut caller, out_ptr, out_max, &json)
                })
            },
        )
        .into_anyhow()?;
    Ok(())
}
