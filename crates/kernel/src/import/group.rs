//! Groups: group types, memberships, open invitations and content
//! relationships, with the ids and dates the file gives (B298e).
//!
//! A group itself is an `item` record whose `item_type` is a group type, so
//! it carries fields, revisions and aliases like any item; this file only
//! writes what the group service writes around it. The rows are written as
//! `GroupService` writes them, on the import's transaction, and checked
//! against the same limits: the type's own rules (`GroupType::validate`),
//! `max_members` for active members, and each content type's cardinality. A
//! row that breaks a limit fails the import and names its line; it is never
//! dropped. `group_stats` is recounted from the relationship rows for every
//! group a record touches, so a rerun also repairs counts that drifted.
//!
//! No plugin taps and no notification mail, as for every import
//! (`docs/design/import.md`).

use std::collections::BTreeSet;

use anyhow::{Context, Result};
use uuid::Uuid;

use super::record::{GroupTypeRecord, InvitationRecord, MembershipRecord, RelationshipRecord};
use super::{Outcome, Run, require_id, require_user};
use crate::group::rules::parse_type;
use crate::group::{GroupType, GroupVisibility, RoleScope};

/// What a relationship row says, as a record wants it.
struct Wanted {
    id: Uuid,
    group_id: Uuid,
    kind: &'static str,
    target_type: &'static str,
    target_id: Uuid,
    owner_id: Option<Uuid>,
    state: &'static str,
    created: i64,
    data: serde_json::Value,
    /// Individual roles, sorted; empty for content.
    roles: Vec<String>,
    /// For content: the type's cardinality for the item's type.
    cardinality: Option<u32>,
}

#[derive(sqlx::FromRow)]
struct Stored {
    id: Uuid,
    group_id: Uuid,
    kind: String,
    target_id: Uuid,
    owner_id: Option<Uuid>,
    state: String,
    created: i64,
    data: serde_json::Value,
}

/// The keys a group type record may have: the type's own settings.
fn type_keys() -> BTreeSet<String> {
    serde_json::to_value(GroupType::new("a", "a", GroupVisibility::Public))
        .ok()
        .and_then(|v| v.as_object().map(|o| o.keys().cloned().collect()))
        .unwrap_or_default()
}

/// Import one `grouptype` record: create the type or change it to what the
/// record says. Its item type must exist already (a `trovato config import`
/// of the site's content types, or the admin screen, creates it): imported
/// into a site, one of the site's own content types or one of the
/// network's; with no site, one of the network's.
pub(crate) async fn import_group_type(run: &mut Run<'_>, r: GroupTypeRecord) -> Result<Outcome> {
    let owner = owner_of(run);
    let allowed = type_keys();
    if let Some(key) = r.0.keys().find(|k| !allowed.contains(*k)) {
        anyhow::bail!(
            "unknown key '{key}' in a grouptype record (known: {})",
            allowed.iter().cloned().collect::<Vec<_>>().join(", ")
        );
    }
    let wanted: GroupType =
        serde_json::from_value(serde_json::Value::Object(r.0)).context("not a group type")?;
    let name = wanted.machine_name.clone();

    // A type is the network's or one site's, and a name belongs to one owner.
    let clash: Option<Option<Uuid>> = sqlx::query_scalar(
        "SELECT tenant_id FROM group_type WHERE machine_name = $1 \
         AND tenant_id IS DISTINCT FROM $2 LIMIT 1",
    )
    .bind(&name)
    .bind(owner)
    .fetch_optional(&mut *run.tx)
    .await
    .context("failed to check the type's name")?;
    if let Some(holder) = clash {
        anyhow::bail!(
            "group type '{name}' is {} type of that name",
            if holder.is_none() {
                "a network"
            } else {
                "a site's"
            }
        );
    }
    // A site's type is checked against what the site sees; a network type
    // against every type.
    let others: Vec<String> = sqlx::query_scalar(
        "SELECT machine_name FROM group_type WHERE machine_name <> $1 \
         AND ($2::uuid IS NULL OR tenant_id IS NULL OR tenant_id = $2)",
    )
    .bind(&name)
    .bind(owner)
    .fetch_all(&mut *run.tx)
    .await
    .context("failed to list the group types")?;
    wanted
        .validate(&others.iter().cloned().collect())
        .map_err(|e| anyhow::anyhow!("group type '{name}': {e}"))?;
    // Into a site, its own content types (`site_item_type`) first, then the
    // network's, which every site sees; with no site, the network's alone.
    let has_item_type: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM site_item_type WHERE tenant_id = $2 AND type = $1) \
         OR EXISTS(SELECT 1 FROM item_type WHERE type = $1)",
    )
    .bind(&name)
    .bind(owner)
    .fetch_one(&mut *run.tx)
    .await
    .context("failed to look up the item type")?;
    if !has_item_type {
        anyhow::bail!(
            "group type '{name}' needs an item type of the same name, which the site does not \
             have; import the site's content types first"
        );
    }
    let lists: Option<String> = sqlx::query_scalar(
        "SELECT machine_name FROM group_type g WHERE machine_name <> $2 \
         AND ($3::uuid IS NULL OR tenant_id IS NULL OR tenant_id = $3) AND EXISTS (\n         SELECT 1 FROM jsonb_array_elements(COALESCE(g.config->'content_types', '[]'::jsonb)) c \n         WHERE c->>'item_type' = $1) LIMIT 1",
    )
    .bind(&name)
    .bind(&name)
    .bind(owner)
    .fetch_optional(&mut *run.tx)
    .await
    .context("failed to check the other group types")?;
    if let Some(other) = lists {
        anyhow::bail!(
            "'{name}' is listed as content by group type '{other}', so it cannot be a group type"
        );
    }

    let stored: Option<(String, String, serde_json::Value)> = sqlx::query_as(
        "SELECT machine_name, label, config FROM group_type \
         WHERE machine_name = $1 AND tenant_id IS NOT DISTINCT FROM $2 FOR UPDATE",
    )
    .bind(&name)
    .bind(owner)
    .fetch_optional(&mut *run.tx)
    .await
    .context("failed to look up the group type")?;
    let old = match stored {
        Some((machine_name, label, config)) => Some(parse_type(machine_name, label, config)?),
        None => None,
    };
    run.group_types.insert((name.clone(), owner));
    if old.as_ref() == Some(&wanted) {
        return Ok(Outcome::Unchanged);
    }
    if let Some(old) = &old {
        let dropped: Vec<String> = old
            .content_types
            .iter()
            .filter(|c| wanted.content_type(&c.item_type).is_none())
            .map(|c| c.item_type.clone())
            .collect();
        if !dropped.is_empty() {
            let in_use: Option<String> = sqlx::query_scalar(
                "SELECT i.type FROM group_relationship gc \
                 JOIN item g ON g.id = gc.group_id JOIN item i ON i.id = gc.target_id \
                 WHERE gc.kind = 'content' AND gc.target_type = 'item' \
                   AND g.type = $1 AND i.type = ANY($2) \
                   AND ($3::uuid IS NULL OR g.tenant_id = $3) LIMIT 1",
            )
            .bind(&name)
            .bind(&dropped)
            .bind(owner)
            .fetch_optional(&mut *run.tx)
            .await
            .context("failed to check the content types in use")?;
            if let Some(t) = in_use {
                anyhow::bail!(
                    "items of type '{t}' are still in groups of type '{name}'; the record drops \
                     that content type"
                );
            }
        }
    }

    if old.is_some() {
        // Limits the rows already stored would break are refused here, not
        // left for a later write to trip over.
        if let Some(max) = wanted.max_members {
            let over: Option<Uuid> = sqlx::query_scalar(
                "SELECT r.group_id FROM group_relationship r JOIN item g ON g.id = r.group_id \
                 WHERE g.type = $1 AND r.kind = 'member' AND r.state = 'active' \
                  AND ($3::uuid IS NULL OR g.tenant_id = $3) \
                 GROUP BY r.group_id HAVING COUNT(*) > $2 LIMIT 1",
            )
            .bind(&name)
            .bind(i64::from(max))
            .bind(owner)
            .fetch_optional(&mut *run.tx)
            .await
            .context("failed to check the member counts")?;
            if let Some(g) = over {
                anyhow::bail!(
                    "group {g} of type '{name}' has more active members than the record's \
                     max_members {max}"
                );
            }
        }
        for c in &wanted.content_types {
            let over: Option<Uuid> = sqlx::query_scalar(
                "SELECT gc.target_id FROM group_relationship gc \
                 JOIN item g ON g.id = gc.group_id JOIN item i ON i.id = gc.target_id \
                 WHERE gc.kind = 'content' AND gc.target_type = 'item' AND g.type = $1 \
                   AND i.type = $2 AND ($4::uuid IS NULL OR g.tenant_id = $4) \
                   GROUP BY gc.target_id HAVING COUNT(*) > $3 LIMIT 1",
            )
            .bind(&name)
            .bind(&c.item_type)
            .bind(i64::from(c.cardinality))
            .bind(owner)
            .fetch_optional(&mut *run.tx)
            .await
            .context("failed to check the cardinality")?;
            if let Some(item) = over {
                anyhow::bail!(
                    "item {item} is in more groups of type '{name}' than the record's cardinality \
                     {} for '{}'",
                    c.cardinality,
                    c.item_type
                );
            }
        }
    }

    let mut config = serde_json::to_value(&wanted).context("failed to serialize the group type")?;
    if let Some(obj) = config.as_object_mut() {
        obj.remove("machine_name");
        obj.remove("label");
    }
    let at = chrono::Utc::now().timestamp();
    sqlx::query(if owner.is_some() {
        "INSERT INTO group_type (machine_name, label, config, created, changed, tenant_id) \
             VALUES ($1, $2, $3, $4, $4, $5) \
             ON CONFLICT (tenant_id, machine_name) WHERE tenant_id IS NOT NULL DO UPDATE \
             SET label = EXCLUDED.label, config = EXCLUDED.config, changed = EXCLUDED.changed"
    } else {
        "INSERT INTO group_type (machine_name, label, config, created, changed, tenant_id) \
             VALUES ($1, $2, $3, $4, $4, $5) \
             ON CONFLICT (machine_name) WHERE tenant_id IS NULL DO UPDATE \
             SET label = EXCLUDED.label, config = EXCLUDED.config, changed = EXCLUDED.changed"
    })
    .bind(&name)
    .bind(&wanted.label)
    .bind(&config)
    .bind(at)
    .bind(owner)
    .execute(&mut *run.tx)
    .await
    .context("failed to write the group type")?;
    if old.is_none() {
        crate::aggregate::media_uses::close_type(&mut run.tx, &name, owner).await?;
    }
    // Items of this type already stored are groups from now on.
    sqlx::query(
        "INSERT INTO group_stats (group_id, member_count, content_count, last_activity) \
         SELECT id, 0, 0, created FROM item WHERE type = $1 \
           AND ($2::uuid IS NULL OR tenant_id = $2) ON CONFLICT DO NOTHING",
    )
    .bind(&name)
    .bind(owner)
    .execute(&mut *run.tx)
    .await
    .context("failed to start the groups' counts")?;
    Ok(if old.is_some() {
        Outcome::Updated
    } else {
        Outcome::Created
    })
}

/// The site a run is scoped to, `None` for the network's own site: the owner of
/// the group types it writes.
fn owner_of(run: &Run<'_>) -> Option<Uuid> {
    (run.tenant != crate::models::tenant::DEFAULT_TENANT_ID).then_some(run.tenant)
}

/// The type of the stored group `group_id`.
async fn group_type_of(run: &mut Run<'_>, group_id: Uuid) -> Result<GroupType> {
    require_id(group_id, "group_id")?;
    let item_type: Option<String> =
        // The group's row is held first, as the service does, so the import
        // and a concurrent service write take their locks in one order.
        sqlx::query_scalar("SELECT type FROM item WHERE id = $1 AND tenant_id = $2 FOR UPDATE")
            .bind(group_id)
            .bind(run.tenant)
            .fetch_optional(&mut *run.tx)
            .await
            .context("failed to look up the group")?;
    let item_type = item_type.ok_or_else(|| {
        anyhow::anyhow!("group {group_id} is not an item (stored, or on an earlier line)")
    })?;
    let stored: Option<(Option<Uuid>, String, String, serde_json::Value)> = sqlx::query_as(
        "SELECT tenant_id, machine_name, label, config FROM group_type \
         WHERE machine_name = $1 AND (tenant_id IS NULL OR tenant_id = $2) FOR SHARE",
    )
    .bind(&item_type)
    .bind(owner_of(run))
    .fetch_optional(&mut *run.tx)
    .await
    .context("failed to look up the group type")?;
    let (owner, machine_name, label, config) =
        stored.ok_or_else(|| anyhow::anyhow!("item {group_id} is a '{item_type}', not a group"))?;
    run.group_types.insert((machine_name.clone(), owner));
    parse_type(machine_name, label, config)
}

/// Import one `membership` record.
pub(crate) async fn import_membership(run: &mut Run<'_>, r: MembershipRecord) -> Result<Outcome> {
    require_id(r.id, "id")?;
    let state = match r.state.as_deref() {
        None | Some("active") => "active",
        Some("pending") => "pending",
        Some("invited") => {
            anyhow::bail!("state 'invited' is an invitation: write an invitation record")
        }
        Some(other) => anyhow::bail!("state must be 'active' or 'pending', not '{other}'"),
    };
    let t = group_type_of(run, r.group_id).await?;
    if r.user_id.is_nil() {
        anyhow::bail!("the anonymous user cannot be a member");
    }
    require_user(run, r.user_id, "user_id").await?;
    if let Some(owner) = r.owner_id.filter(|o| !o.is_nil()) {
        require_user(run, owner, "owner_id").await?;
    }
    let mut roles = r.roles.clone();
    roles.sort();
    roles.dedup();
    for role in &roles {
        if t.role(role)
            .is_none_or(|g| g.scope != RoleScope::Individual)
        {
            anyhow::bail!(
                "'{role}' is not an individual role of group type '{}'",
                t.machine_name
            );
        }
    }
    write_relationship(
        run,
        &t,
        Wanted {
            id: r.id,
            group_id: r.group_id,
            kind: "member",
            target_type: "user",
            target_id: r.user_id,
            owner_id: r.owner_id,
            state,
            created: r.created,
            data: serde_json::json!({}),
            roles,
            cardinality: None,
        },
    )
    .await
}

/// Import one `invitation` record.
pub(crate) async fn import_invitation(run: &mut Run<'_>, r: InvitationRecord) -> Result<Outcome> {
    require_id(r.id, "id")?;
    let t = group_type_of(run, r.group_id).await?;
    if r.user_id.is_nil() {
        anyhow::bail!("the anonymous user cannot be invited");
    }
    require_user(run, r.user_id, "user_id").await?;
    if let Some(by) = r.invited_by.filter(|o| !o.is_nil()) {
        require_user(run, by, "invited_by").await?;
    }
    let mut data = serde_json::json!({ "expires": r.expires });
    if let (Some(by), Some(obj)) = (r.invited_by, data.as_object_mut()) {
        obj.insert("invited_by".into(), serde_json::json!(by));
    }
    write_relationship(
        run,
        &t,
        Wanted {
            id: r.id,
            group_id: r.group_id,
            kind: "member",
            target_type: "user",
            target_id: r.user_id,
            owner_id: r.invited_by.filter(|o| !o.is_nil()),
            state: "invited",
            created: r.created,
            data,
            roles: Vec::new(),
            cardinality: None,
        },
    )
    .await
}

/// Import one `relationship` record: an item in a group.
pub(crate) async fn import_relationship(
    run: &mut Run<'_>,
    r: RelationshipRecord,
) -> Result<Outcome> {
    require_id(r.id, "id")?;
    let t = group_type_of(run, r.group_id).await?;
    require_id(r.item_id, "item_id")?;
    let item: Option<(String, bool)> = sqlx::query_as(
        "SELECT type, kind = 4 OR EXISTS (SELECT 1 FROM item original \
             WHERE original.id = item.host_id AND original.kind = 4) \
         FROM item WHERE id = $1 AND tenant_id = $2 FOR UPDATE",
    )
    .bind(r.item_id)
    .bind(run.tenant)
    .fetch_optional(&mut *run.tx)
    .await
    .context("failed to look up the item")?;
    let (item_type, profile) = item.ok_or_else(|| {
        anyhow::anyhow!(
            "item_id {} is not an item (stored, or on an earlier line)",
            r.item_id
        )
    })?;
    if profile {
        anyhow::bail!("{}", crate::group::GroupError::Profile);
    }
    let nested: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM group_type WHERE machine_name = $1)")
            .bind(&item_type)
            .fetch_one(&mut *run.tx)
            .await
            .context("failed to check for a nested group")?;
    if nested {
        anyhow::bail!("a group cannot hold another group");
    }
    let Some(allowed) = t.content_type(&item_type) else {
        anyhow::bail!(
            "groups of type '{}' cannot hold items of type '{item_type}'",
            t.machine_name
        );
    };
    if let Some(owner) = r.owner_id.filter(|o| !o.is_nil()) {
        require_user(run, owner, "owner_id").await?;
    }
    write_relationship(
        run,
        &t,
        Wanted {
            id: r.id,
            group_id: r.group_id,
            kind: "content",
            target_type: "item",
            target_id: r.item_id,
            owner_id: r.owner_id,
            state: "active",
            created: r.created,
            data: serde_json::json!({}),
            roles: Vec::new(),
            cardinality: Some(allowed.cardinality),
        },
    )
    .await
}

/// Check the limits, then create the relationship or change it to `w`, and
/// recount the group.
async fn write_relationship(run: &mut Run<'_>, t: &GroupType, w: Wanted) -> Result<Outcome> {
    // The group row is held for the rest of the run: its counts and limits
    // are checked against rows nobody else changes meanwhile.
    sqlx::query("SELECT 1 FROM item WHERE id = $1 FOR UPDATE")
        .bind(w.group_id)
        .fetch_optional(&mut *run.tx)
        .await
        .context("failed to lock the group")?;

    let by_id: Option<Stored> = sqlx::query_as(
        "SELECT id, group_id, kind, target_id, owner_id, state, created, data \
         FROM group_relationship WHERE id = $1 FOR UPDATE",
    )
    .bind(w.id)
    .fetch_optional(&mut *run.tx)
    .await
    .context("failed to look up the relationship")?;
    if let Some(s) = &by_id
        && (s.group_id != w.group_id || s.kind != w.kind || s.target_id != w.target_id)
    {
        anyhow::bail!(
            "id {} is already another relationship; a relationship keeps its group and its \
             target",
            w.id
        );
    }
    let holder: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM group_relationship WHERE group_id = $1 AND kind = $2 \
         AND target_type = $3 AND target_id = $4",
    )
    .bind(w.group_id)
    .bind(w.kind)
    .bind(w.target_type)
    .bind(w.target_id)
    .fetch_optional(&mut *run.tx)
    .await
    .context("failed to look up the relationship")?;
    if let Some(holder) = holder
        && holder != w.id
    {
        anyhow::bail!(
            "{} {} is already {} of group {} as relationship {holder}; the record's id is {}",
            if w.kind == "member" { "user" } else { "item" },
            w.target_id,
            if w.kind == "member" {
                "a member"
            } else {
                "in the group"
            },
            w.group_id,
            w.id
        );
    }

    let stored_roles: Vec<String> = if by_id.is_some() {
        sqlx::query_scalar(
            "SELECT role FROM group_membership_role WHERE relationship_id = $1 ORDER BY role",
        )
        .bind(w.id)
        .fetch_all(&mut *run.tx)
        .await
        .context("failed to look up the roles")?
    } else {
        Vec::new()
    };

    // Limits, checked when the row becomes (or stays) one that counts.
    if w.kind == "member"
        && w.state == "active"
        && by_id.as_ref().map(|s| s.state.as_str()) != Some("active")
        && let Some(max) = t.max_members
    {
        let active: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM group_relationship WHERE group_id = $1 AND kind = 'member' \
             AND state = 'active' AND id <> $2",
        )
        .bind(w.group_id)
        .bind(w.id)
        .fetch_one(&mut *run.tx)
        .await
        .context("failed to count the members")?;
        if active >= i64::from(max) {
            anyhow::bail!(
                "group {} has {active} active members, the limit of its type '{}' \
                 (max_members {max}); user {} would be one more",
                w.group_id,
                t.machine_name,
                w.target_id
            );
        }
    }
    if w.kind == "content"
        && by_id.is_none()
        && let Some(limit) = w.cardinality
    {
        let in_type: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM group_relationship gc JOIN item g ON g.id = gc.group_id \
             WHERE gc.kind = 'content' AND gc.target_type = 'item' AND gc.target_id = $1 \
               AND g.type = $2",
        )
        .bind(w.target_id)
        .bind(&t.machine_name)
        .fetch_one(&mut *run.tx)
        .await
        .context("failed to count the item's groups")?;
        if in_type >= i64::from(limit) {
            anyhow::bail!(
                "item {} is already in {in_type} groups of type '{}', its limit \
                 (cardinality {limit})",
                w.target_id,
                t.machine_name
            );
        }
    }

    let outcome = match &by_id {
        Some(s)
            if s.state == w.state
                && s.created == w.created
                && s.owner_id == w.owner_id
                && s.data == w.data
                && stored_roles == w.roles =>
        {
            Outcome::Unchanged
        }
        Some(_) => {
            sqlx::query(
                "UPDATE group_relationship SET owner_id = $2, state = $3, created = $4, \
                 data = $5 WHERE id = $1",
            )
            .bind(w.id)
            .bind(w.owner_id)
            .bind(w.state)
            .bind(w.created)
            .bind(&w.data)
            .execute(&mut *run.tx)
            .await
            .context("failed to update the relationship")?;
            Outcome::Updated
        }
        None => {
            sqlx::query(
                "INSERT INTO group_relationship \
                 (id, group_id, kind, target_type, target_id, owner_id, state, created, data, \
                  tenant_id) \
                 SELECT $1, $2, $3, $4, $5, $6, $7, $8, $9, g.tenant_id \
                 FROM item g WHERE g.id = $2",
            )
            .bind(w.id)
            .bind(w.group_id)
            .bind(w.kind)
            .bind(w.target_type)
            .bind(w.target_id)
            .bind(w.owner_id)
            .bind(w.state)
            .bind(w.created)
            .bind(&w.data)
            .execute(&mut *run.tx)
            .await
            .context("failed to insert the relationship")?;
            if w.kind == "content" {
                crate::aggregate::media_uses::lock_and_sync(&mut run.tx, &[w.target_id]).await?;
            }
            Outcome::Created
        }
    };
    if outcome != Outcome::Unchanged && stored_roles != w.roles {
        sqlx::query("DELETE FROM group_membership_role WHERE relationship_id = $1")
            .bind(w.id)
            .execute(&mut *run.tx)
            .await
            .context("failed to clear the roles")?;
        for role in &w.roles {
            sqlx::query(
                "INSERT INTO group_membership_role (relationship_id, role) VALUES ($1, $2)",
            )
            .bind(w.id)
            .bind(role)
            .execute(&mut *run.tx)
            .await
            .context("failed to assign a role")?;
        }
    }
    let outcome = if recount(run, w.group_id, w.created).await? && outcome == Outcome::Unchanged {
        // Only the group's counts were wrong, and they are right now.
        Outcome::Updated
    } else {
        outcome
    };
    if w.kind == "member" {
        run.group_users.insert(w.target_id);
    }
    Ok(outcome)
}

/// Make `group_stats` say what the group's relationship rows say. A count
/// already right is not written, so a rerun changes nothing.
async fn recount(run: &mut Run<'_>, group_id: Uuid, at: i64) -> Result<bool> {
    let done = sqlx::query(
        "INSERT INTO group_stats (group_id, member_count, content_count, last_activity) \
         SELECT $1, \
           (SELECT COUNT(*) FROM group_relationship \
             WHERE group_id = $1 AND kind = 'member' AND state = 'active')::int, \
           (SELECT COUNT(*) FROM group_relationship \
             WHERE group_id = $1 AND kind = 'content')::int, \
           $2 \
         ON CONFLICT (group_id) DO UPDATE SET \
           member_count = EXCLUDED.member_count, \
           content_count = EXCLUDED.content_count, \
           last_activity = GREATEST(group_stats.last_activity, EXCLUDED.last_activity) \
         WHERE group_stats.member_count IS DISTINCT FROM EXCLUDED.member_count \
            OR group_stats.content_count IS DISTINCT FROM EXCLUDED.content_count",
    )
    .bind(group_id)
    .bind(at)
    .execute(&mut *run.tx)
    .await
    .context("failed to recount the group")?;
    Ok(done.rows_affected() > 0)
}
