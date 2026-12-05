//! The disposition of account identifiers during deletion.

/// How erasure treats a registered column.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Action {
    /// Delete matching records.
    DeleteRows,
    /// Delete the entity with its service side effects.
    DeleteContent,
    /// Preserve reply structure when descendants survive.
    Tombstone,
    /// Clear the identifier or replace it with the anonymous sentinel.
    Nullify,
    /// Let the database remove dependent records.
    Cascade,
    /// Delegate cleanup to the owning plugin.
    PluginTap,
    /// Retain the value for the reason recorded here.
    Keep,
}

/// The identifier, its disposition and its purpose.
pub struct Entry {
    /// Qualified database column.
    pub column: &'static str,
    /// Disposition on deletion.
    pub action: Action,
    /// Reason for this disposition.
    pub reason: &'static str,
}

/// Account identifiers covered by the live schema guard.
pub const REGISTRY: &[Entry] = &[
    Entry {
        column: "category.owner_id",
        action: Action::Keep,
        reason: "A vocabulary owner is identified inside the owning plugin's namespace.",
    },
    Entry {
        column: "tool_proposal.decided_by",
        action: Action::Nullify,
        reason: "Keep another person's proposal without naming the decision maker.",
    },
    Entry {
        column: "admin_preference.user_id",
        action: Action::Cascade,
        reason: "The account owns this row through its foreign key.",
    },
    Entry {
        column: "ai_conversation.user_id",
        action: Action::Cascade,
        reason: "The account owns this row through its foreign key.",
    },
    Entry {
        column: "ai_proposal.resolved_by",
        action: Action::Nullify,
        reason: "Preserve another account's proposal without naming the resolver.",
    },
    Entry {
        column: "ai_proposal.user_id",
        action: Action::DeleteRows,
        reason: "Remove proposals requested by the account.",
    },
    Entry {
        column: "ai_usage_log.user_id",
        action: Action::DeleteRows,
        reason: "Remove the account's usage history.",
    },
    Entry {
        column: "api_tokens.user_id",
        action: Action::Cascade,
        reason: "The account owns this row through its foreign key.",
    },
    Entry {
        column: "audit_log.entity_id",
        action: Action::PluginTap,
        reason: "Apply the configured handling to audit events about this account.",
    },
    Entry {
        column: "audit_log.user_id",
        action: Action::PluginTap,
        reason: "Apply the configured handling to audit events by this account.",
    },
    Entry {
        column: "comment.author_id",
        action: Action::Tombstone,
        reason: "Preserve the position of a comment with replies and delete leaf comments.",
    },
    Entry {
        column: "config_revision.author_id",
        action: Action::Nullify,
        reason: "Preserve configuration history without naming its author.",
    },
    Entry {
        column: "editing_lock.user_id",
        action: Action::PluginTap,
        reason: "Release the account's editing locks.",
    },
    Entry {
        column: "email_verification_tokens.user_id",
        action: Action::Cascade,
        reason: "The account owns this row through its foreign key.",
    },
    Entry {
        column: "record_event.author_id",
        action: Action::PluginTap,
        reason: "Remove records the account authored.",
    },
    Entry {
        column: "file_managed.owner_id",
        action: Action::DeleteContent,
        reason: "Remove references and queue the bytes for durable deletion.",
    },
    Entry {
        column: "group_relationship.owner_id",
        action: Action::Nullify,
        reason: "Preserve a relationship without naming its creator.",
    },
    Entry {
        column: "group_relationship.target_id",
        action: Action::Cascade,
        reason: "The user deletion trigger removes memberships and updates counts.",
    },
    Entry {
        column: "item.author_id",
        action: Action::DeleteContent,
        reason: "Remove authored items and their dependent content.",
    },
    Entry {
        column: "item_revision.author_id",
        action: Action::Nullify,
        reason: "Attribute surviving history to the anonymous sentinel.",
    },
    Entry {
        column: "mail_outbox.locked_by",
        action: Action::Keep,
        reason: "The delivery worker owns this lease.",
    },
    Entry {
        column: "mail_outbox.recipient",
        action: Action::DeleteRows,
        reason: "Remove pending mail except the deletion confirmation.",
    },
    Entry {
        column: "mail_suppression.address",
        action: Action::Keep,
        reason: "Suppression prevents further delivery to the address.",
    },
    Entry {
        column: "password_reset_tokens.user_id",
        action: Action::Cascade,
        reason: "The account owns this row through its foreign key.",
    },
    Entry {
        column: "recovery_codes.user_id",
        action: Action::Cascade,
        reason: "The account owns this row through its foreign key.",
    },
    Entry {
        column: "recovery_email_challenges.user_id",
        action: Action::Cascade,
        reason: "The account owns this row through its foreign key.",
    },
    Entry {
        column: "security_audit_log.actor_id",
        action: Action::Nullify,
        reason: "Preserve the security event without identifying the erased actor.",
    },
    Entry {
        column: "security_audit_log.user_id",
        action: Action::Nullify,
        reason: "Preserve the security event and clear the account's address.",
    },
    Entry {
        column: "stage_deletion.deleted_by",
        action: Action::Nullify,
        reason: "Preserve the pending stage operation without naming its requester.",
    },
    Entry {
        column: "stage_publish.user_id",
        action: Action::Nullify,
        reason: "Preserve publish history without identifying the publisher.",
    },
    Entry {
        column: "tool_invocation.user_id",
        action: Action::Nullify,
        reason: "Preserve the invocation outcome without identifying the caller.",
    },
    Entry {
        column: "tool_proposal.user_id",
        action: Action::Cascade,
        reason: "A proposal belongs to the account that requested it.",
    },
    Entry {
        column: "user_mail_preference.user_id",
        action: Action::Cascade,
        reason: "The account owns this row through its foreign key.",
    },
    Entry {
        column: "user_roles.user_id",
        action: Action::Cascade,
        reason: "The account owns this row through its foreign key.",
    },
    Entry {
        column: "user_subscriptions.user_id",
        action: Action::Cascade,
        reason: "The account owns this row through its foreign key.",
    },
    Entry {
        column: "user_tenant.user_id",
        action: Action::Cascade,
        reason: "The account owns this row through its foreign key.",
    },
    Entry {
        column: "users.mail",
        action: Action::DeleteRows,
        reason: "The address goes with its account.",
    },
    Entry {
        column: "webauthn_credentials.user_id",
        action: Action::Cascade,
        reason: "The account owns this row through its foreign key.",
    },
];

/// Compute the plugin audit identifier with the site's private tracing key.
pub fn audit_pseudonym(key: &[u8], id: uuid::Uuid) -> anyhow::Result<String> {
    use hmac::{Hmac, Mac};
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(key)?;
    mac.update(b"account-deletion:");
    mac.update(id.as_bytes());
    Ok(hex::encode(mac.finalize().into_bytes()))
}

pub(crate) async fn handle_audit(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    id: uuid::Uuid,
    actor: Option<uuid::Uuid>,
    record_delete: bool,
) -> anyhow::Result<(u64, u64)> {
    let present: bool = sqlx::query_scalar("SELECT to_regclass('public.audit_log') IS NOT NULL")
        .fetch_one(&mut **tx)
        .await?;
    if !present {
        return Ok((0, 0));
    }
    let mode: Option<String> = sqlx::query_scalar(
        "SELECT value #>> '{}' FROM site_config WHERE key = 'account_deletion_audit_handling' AND tenant_id = $1",
    ).bind(crate::models::tenant::DEFAULT_TENANT_ID).fetch_optional(&mut **tx).await?;
    match mode.as_deref().unwrap_or("pseudonymize") {
        "erase" => {
            let removed = sqlx::query("DELETE FROM audit_log WHERE user_id = $1 OR (entity_type = 'user' AND entity_id = $2)")
                .bind(id).bind(id.to_string()).execute(&mut **tx).await?.rows_affected();
            Ok((0, removed))
        }
        "pseudonymize" => {
            let candidate: [u8; 32] = rand::random();
            sqlx::query("INSERT INTO account_audit_key (singleton, secret) VALUES (true, $1) ON CONFLICT DO NOTHING")
                .bind(&candidate[..]).execute(&mut **tx).await?;
            let key: Vec<u8> =
                sqlx::query_scalar("SELECT secret FROM account_audit_key WHERE singleton")
                    .fetch_one(&mut **tx)
                    .await?;
            let hash = audit_pseudonym(&key, id)?;
            let changed = sqlx::query(
                "UPDATE audit_log SET
                    entity_id = CASE WHEN entity_type = 'user' AND entity_id = $2 THEN $3 ELSE entity_id END,
                    details = (CASE WHEN entity_type = 'user' AND entity_id = $2 THEN details - 'name' ELSE details END)
                         || (CASE WHEN user_id = $1 THEN jsonb_build_object('actor_hash',$3::text) ELSE '{}'::jsonb END),
                    user_id = NULLIF(user_id, $1),
                    ip_address = CASE WHEN user_id = $1 THEN '' ELSE ip_address END
                 WHERE user_id = $1 OR (entity_type = 'user' AND entity_id = $2)",
            ).bind(id).bind(id.to_string()).bind(&hash).execute(&mut **tx).await?.rows_affected();
            if record_delete {
                sqlx::query("INSERT INTO audit_log (id, action, entity_type, entity_id, user_id) VALUES ($1,'delete','user',$2,$3)")
                    .bind(uuid::Uuid::now_v7()).bind(hash).bind(actor).execute(&mut **tx).await?;
            }
            Ok((changed + u64::from(record_delete), 0))
        }
        other => anyhow::bail!("unknown account deletion audit handling {other}"),
    }
}

/// Impact shown before an account deletion begins.
#[derive(sqlx::FromRow, serde::Serialize, Default)]
pub struct Impact {
    /// Items owned by the account.
    pub items: i64,
    /// Comments written by the account, including comments on its items.
    pub comments: i64,
    /// Other people's comments on the account's items.
    pub other_comments: i64,
    /// Comments that must remain as placeholders on surviving items.
    pub tombstones: i64,
    /// Revisions retained on surviving items.
    pub revisions: i64,
    /// Files owned by the account.
    pub files: i64,
    /// Distinct owned files used on surviving items.
    pub shared_files: i64,
}

/// Read the deletion preview in a single database snapshot.
pub async fn preview(pool: &sqlx::PgPool, id: uuid::Uuid) -> anyhow::Result<Impact> {
    let mut conn = pool.acquire().await?;
    impact(&mut conn, id).await
}

/// Count across the network because accounts are shared across blogs.
pub async fn impact(conn: &mut sqlx::PgConnection, id: uuid::Uuid) -> anyhow::Result<Impact> {
    Ok(sqlx::query_as(
        "SELECT (SELECT count(*) FROM item WHERE author_id=$1) AS items,
           (SELECT count(*) FROM comment WHERE author_id=$1) AS comments,
           (SELECT count(*) FROM comment c JOIN item i ON i.id=c.item_id
            WHERE i.author_id=$1 AND c.author_id<>$1) AS other_comments,
           (SELECT count(*) FROM comment c JOIN item i ON i.id=c.item_id
            WHERE c.author_id=$1 AND i.author_id<>$1 AND EXISTS
               (SELECT 1 FROM comment reply WHERE reply.parent_id=c.id)) AS tombstones,
           (SELECT count(*) FROM item_revision r JOIN item i ON i.id=r.item_id
            WHERE r.author_id=$1 AND i.author_id<>$1) AS revisions,
           (SELECT count(*) FROM file_managed WHERE owner_id=$1) AS files,
           (SELECT count(*) FROM file_managed f WHERE f.owner_id=$1 AND EXISTS
             (SELECT 1 FROM file_reference r JOIN item i ON i.id=r.item_id
              WHERE r.file_id=f.id AND i.author_id<>$1)) AS shared_files",
    )
    .bind(id)
    .fetch_one(conn)
    .await?)
}

pub(crate) async fn erase(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    id: uuid::Uuid,
    service: Option<(&crate::content::ItemService, &crate::tap::UserContext)>,
) -> anyhow::Result<Impact> {
    anyhow::ensure!(!id.is_nil(), "cannot delete anonymous user");
    let impact = impact(tx, id).await?;
    loop {
        let items: Vec<crate::models::Item> = sqlx::query_as(
            "SELECT * FROM item WHERE author_id=$1 ORDER BY id LIMIT 128 FOR UPDATE",
        )
        .bind(id)
        .fetch_all(&mut **tx)
        .await?;
        if items.is_empty() {
            break;
        }
        let ids: Vec<_> = items.iter().map(|item| item.id).collect();
        if let Some((service, actor)) = service {
            for item in &items {
                service.notify_account_item_delete(item, actor).await?;
            }
        }
        // Promote surviving links through every deleted ancestor. The nearest
        // surviving parent is the one repeated single link deletes would leave.
        sqlx::query(
            "WITH RECURSIVE paths AS (
               SELECT tenant_id,'/item/' || id AS path FROM item WHERE id=ANY($1)
             ), gone AS (
               SELECT m.id,m.parent_id FROM menu_link m WHERE EXISTS (
                 SELECT 1 FROM paths p WHERE m.tenant_id=p.tenant_id AND (m.path=p.path OR EXISTS
                   (SELECT 1 FROM url_alias a WHERE a.source=p.path AND a.alias=m.path AND a.tenant_id=p.tenant_id)))
             ), ancestry AS (
               SELECT id,parent_id FROM gone
               UNION SELECT a.id,g.parent_id FROM ancestry a JOIN gone g ON a.parent_id=g.id
             ), promoted AS (
               UPDATE menu_link child SET parent_id=a.parent_id,changed=extract(epoch FROM now())::bigint
               FROM ancestry a WHERE child.parent_id=a.id AND NOT EXISTS
                  (SELECT 1 FROM gone WHERE id=child.id OR id=a.parent_id)
             ) DELETE FROM menu_link WHERE id IN (SELECT id FROM gone)",
        ).bind(&ids).execute(&mut **tx).await?;
        sqlx::query("DELETE FROM url_alias a USING item i WHERE i.id=ANY($1) AND a.tenant_id=i.tenant_id AND a.source='/item/' || i.id")
            .bind(&ids).execute(&mut **tx).await?;
        sqlx::query("DELETE FROM item WHERE id=ANY($1)")
            .bind(&ids)
            .execute(&mut **tx)
            .await?;
        sqlx::query(
            "DELETE FROM plugin_queue WHERE plugin_name=$1 AND payload->>'item_id'=ANY($2)",
        )
        .bind(crate::services::embed_index::KERNEL_EMBED_PLUGIN)
        .bind(ids.iter().map(ToString::to_string).collect::<Vec<_>>())
        .execute(&mut **tx)
        .await?;
    }
    sqlx::query("UPDATE item_revision SET author_id=$2 WHERE author_id=$1")
        .bind(id)
        .bind(uuid::Uuid::nil())
        .execute(&mut **tx)
        .await?;
    sqlx::query("UPDATE comment c SET subject=NULL,body='',author_id=$2,tombstone=true
                 WHERE c.author_id=$1 AND EXISTS (SELECT 1 FROM comment reply WHERE reply.parent_id=c.id)")
        .bind(id).bind(uuid::Uuid::nil()).execute(&mut **tx).await?;
    sqlx::query("DELETE FROM comment WHERE author_id=$1")
        .bind(id)
        .execute(&mut **tx)
        .await?;
    sqlx::query(
        "WITH gone AS (DELETE FROM file_managed WHERE owner_id=$1 RETURNING uri)
                 INSERT INTO pending_file_erasure(uri) SELECT uri FROM gone",
    )
    .bind(id)
    .execute(&mut **tx)
    .await?;
    for statement in [
        "UPDATE config_revision SET author_id=NULL WHERE author_id=$1",
        "UPDATE stage_deletion SET deleted_by=NULL WHERE deleted_by=$1",
        "UPDATE stage_publish SET user_id=NULL WHERE user_id=$1",
        "UPDATE tool_invocation SET user_id=NULL WHERE user_id=$1",
        "UPDATE tool_proposal SET decided_by=NULL WHERE decided_by=$1",
        "UPDATE ai_proposal SET resolved_by=NULL WHERE resolved_by=$1",
        "DELETE FROM ai_proposal WHERE user_id=$1",
        "UPDATE group_relationship SET owner_id=NULL WHERE owner_id=$1",
        "DELETE FROM ai_usage_log WHERE user_id=$1",
        "UPDATE security_audit_log SET ip_address=NULL WHERE user_id=$1 OR actor_id=$1",
        "DELETE FROM mail_outbox m USING users u WHERE u.id=$1 AND u.mail<>'' AND lower(m.recipient)=lower(u.mail)
         AND m.status IN ('queued','sending') AND m.dedupe_key IS DISTINCT FROM 'account-deleted:' || u.id",
    ] {
        sqlx::query(statement).bind(id).execute(&mut **tx).await?;
    }
    Ok(impact)
}
