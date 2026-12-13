//! `trovato export groups`: the group sections of an import file (B298e).
//!
//! Writes, in the order an import needs them, every group type, every group
//! (an `item` record of a group type), every membership, every invitation
//! still open, and every content relationship, with the ids and dates the
//! database holds. Importing the file into a site that has the same users,
//! content types and content, and none of this, reproduces every group, its
//! members, their roles and the content placed in each; importing it again
//! changes nothing.
//!
//! The export reads and writes nothing else: users, content types and the
//! items placed in groups are the site's own to move (`trovato config
//! export`, or their own import records). A relationship names its item by
//! id, and an import of the file fails on the line of one that is missing.

use anyhow::{Context, Result};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use crate::group::rules::parse_type;

/// The records, one JSON value per line of the file.
pub async fn export_groups(pool: &PgPool) -> Result<Vec<Value>> {
    let tenant = crate::tenant_scope::write_tenant();
    let mut out = Vec::new();

    // One snapshot for every read, so a group and its memberships written
    // meanwhile cannot land half in the file.
    let mut tx = pool.begin().await.context("failed to start the export")?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *tx)
        .await
        .context("failed to start the export snapshot")?;
    let rows: Vec<(String, String, Value)> = sqlx::query_as(
        "SELECT machine_name, label, config FROM group_type \
             WHERE tenant_id IS NOT DISTINCT FROM $1",
    )
    .bind((tenant != crate::models::tenant::DEFAULT_TENANT_ID).then_some(tenant))
    .fetch_all(&mut *tx)
    .await
    .context("failed to read the group types")?;
    let mut types = rows
        .into_iter()
        .map(|(machine_name, label, config)| parse_type(machine_name, label, config))
        .collect::<Result<Vec<_>>>()?;
    types.sort_by(|a, b| a.machine_name.cmp(&b.machine_name));
    for t in &types {
        let mut record = serde_json::to_value(t).context("failed to serialize a group type")?;
        if let Some(obj) = record.as_object_mut() {
            obj.insert("type".into(), json!("grouptype"));
        }
        out.push(record);
    }

    type GroupRow = (
        Uuid,
        String,
        String,
        Uuid,
        i64,
        i64,
        i16,
        i16,
        i16,
        String,
        Value,
        Option<Uuid>,
        Option<String>,
    );
    let groups: Vec<GroupRow> = sqlx::query_as(
        "SELECT i.id, i.type, i.title, i.author_id, i.created, i.changed, i.status, i.promote, \
         i.sticky, i.language, i.fields, i.current_revision_id, i.comment_mode \
         FROM item i JOIN group_type gt ON gt.machine_name = i.type \
         WHERE i.tenant_id = $1 AND i.stage_id = $2 ORDER BY i.type, i.created, i.id",
    )
    .bind(tenant)
    .bind(crate::models::stage::LIVE_STAGE_ID)
    .fetch_all(&mut *tx)
    .await
    .context("failed to read the groups")?;
    for g in &groups {
        let mut record = json!({
            "type": "item", "id": g.0, "item_type": g.1, "title": g.2, "author_id": g.3,
            "created": g.4, "changed": g.5, "status": g.6, "promote": g.7, "sticky": g.8,
            "language": g.9, "fields": g.10,
        });
        if let Some(obj) = record.as_object_mut() {
            if let Some(rev) = g.11 {
                obj.insert("revision_id".into(), json!(rev));
            }
            if let Some(mode) = &g.12 {
                obj.insert("comment_mode".into(), json!(mode));
            }
        }
        out.push(record);
    }

    type Rel = (Uuid, Uuid, Uuid, Option<Uuid>, String, i64, Value);
    let members: Vec<Rel> = sqlx::query_as(
        "SELECT r.id, r.group_id, r.target_id, r.owner_id, r.state, r.created, r.data \
         FROM group_relationship r JOIN item g ON g.id = r.group_id \
         WHERE r.kind = 'member' AND g.tenant_id = $1 AND g.stage_id = $2 \
         ORDER BY r.group_id, r.created, r.id",
    )
    .bind(tenant)
    .bind(crate::models::stage::LIVE_STAGE_ID)
    .fetch_all(&mut *tx)
    .await
    .context("failed to read the memberships")?;
    let now = chrono::Utc::now().timestamp();
    for (id, group_id, user_id, owner_id, state, created, data) in members {
        match state.as_str() {
            "invited" => {
                // Only an invitation still open travels; an expired one is
                // what the next expiry run would delete.
                let expires = data.get("expires").and_then(Value::as_i64);
                if expires.is_some_and(|e| e <= now) {
                    continue;
                }
                let mut record = json!({
                    "type": "invitation", "id": id, "group_id": group_id, "user_id": user_id,
                    "created": created,
                });
                if let Some(obj) = record.as_object_mut() {
                    // An invitation with no expiry never lapses: a date far
                    // off says so in a file that requires one.
                    obj.insert("expires".into(), json!(expires.unwrap_or(i64::MAX / 4)));
                    if let Some(by) = data.get("invited_by") {
                        obj.insert("invited_by".into(), by.clone());
                    }
                }
                out.push(record);
            }
            _ => {
                let roles: Vec<String> = sqlx::query_scalar(
                    "SELECT role FROM group_membership_role WHERE relationship_id = $1 \
                     ORDER BY role",
                )
                .bind(id)
                .fetch_all(&mut *tx)
                .await
                .context("failed to read the roles")?;
                let mut record = json!({
                    "type": "membership", "id": id, "group_id": group_id, "user_id": user_id,
                    "state": state, "roles": roles, "created": created,
                });
                if let (Some(owner), Some(obj)) = (owner_id, record.as_object_mut()) {
                    obj.insert("owner_id".into(), json!(owner));
                }
                out.push(record);
            }
        }
    }

    let content: Vec<(Uuid, Uuid, Uuid, Option<Uuid>, i64)> = sqlx::query_as(
        "SELECT r.id, r.group_id, r.target_id, r.owner_id, r.created \
         FROM group_relationship r JOIN item g ON g.id = r.group_id \
         WHERE r.kind = 'content' AND g.tenant_id = $1 AND g.stage_id = $2 \
         ORDER BY r.group_id, r.created, r.id",
    )
    .bind(tenant)
    .bind(crate::models::stage::LIVE_STAGE_ID)
    .fetch_all(&mut *tx)
    .await
    .context("failed to read the content relationships")?;
    for (id, group_id, item_id, owner_id, created) in content {
        let mut record = json!({
            "type": "relationship", "id": id, "group_id": group_id, "item_id": item_id,
            "created": created,
        });
        if let (Some(owner), Some(obj)) = (owner_id, record.as_object_mut()) {
            obj.insert("owner_id".into(), json!(owner));
        }
        out.push(record);
    }
    tx.commit().await.context("failed to end the export")?;
    Ok(out)
}

/// The `user` records of the current scope's accounts, by name: the blog's
/// own accounts in a blog's scope, the network's in the default tenant's.
///
/// Carries the id, name, address, display name, status and creation date a
/// record holds, and no password, no role and no session: a person sets a
/// password with `trovato user reset-password`, and roles are granted by an
/// import file that names them. The anonymous account is never written.
pub async fn export_users(pool: &PgPool) -> Result<Vec<Value>> {
    let tenant = crate::tenant_scope::write_tenant();
    let rows: Vec<(Uuid, String, String, String, i16, i64)> = sqlx::query_as(
        "SELECT id, name, mail, display_name, status, EXTRACT(EPOCH FROM created)::bigint \
         FROM users WHERE tenant_id = $1 AND id <> $2 ORDER BY LOWER(name), id",
    )
    .bind(tenant)
    .bind(Uuid::nil())
    .fetch_all(pool)
    .await
    .context("failed to read the accounts")?;
    Ok(rows
        .into_iter()
        .map(|(id, name, mail, display_name, status, created)| {
            json!({
                "type": "user",
                "id": id,
                "name": name,
                "mail": mail,
                "display_name": display_name,
                "status": status,
                "created": created,
            })
        })
        .collect())
}
