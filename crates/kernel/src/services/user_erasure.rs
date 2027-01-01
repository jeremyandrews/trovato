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
        column: "erased_account.user_id",
        action: Action::Keep,
        reason: "The erasure ledger holds the bare id of a deleted account, with the site it was of, so a restored backup can be erased again; it names nothing else and expires with ERASURE_LEDGER_RETENTION_DAYS.",
    },
    Entry {
        column: "data_export_job.user_id",
        action: Action::Cascade,
        reason: "Queue archive parts for storage erasure before the account removes its jobs.",
    },
    Entry {
        column: "gather_export_job.owner_id",
        action: Action::Nullify,
        reason: "The foreign key clears the owner when the account goes; the sweep deletes the parts of an export nobody can download.",
    },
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
        column: "audit_network_actor.user_id",
        action: Action::Nullify,
        reason: "Who acted in a row a network administrator left on a site is forgotten with the account; the row stays or goes as any other of its kind.",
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
        column: "vote.user_id",
        action: Action::DeleteRows,
        reason: "Remove the account's votes and recount every target they voted on.",
    },
    Entry {
        column: "external_identity.user_id",
        action: Action::Cascade,
        reason: "Delete the account’s provider links and any encrypted refresh tokens.",
    },
    Entry {
        column: "oauth_consent.user_id",
        action: Action::Cascade,
        reason: "End what the account let other apps do; their tokens go with it.",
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
        reason: "Remove authored items and their dependent content, the account's profile first and whatever becomes of its posts; a comment with replies keeps its place, empty and with no author.",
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
        column: "message_outbox.locked_by",
        action: Action::Keep,
        reason: "The message worker owns this lease.",
    },
    Entry {
        column: "message_outbox.recipient",
        action: Action::Keep,
        reason: "A phone number a sender gave, linked to no account; the body is cleared after seven days and the row deleted after ninety.",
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
        column: "user_tenant_role.user_id",
        action: Action::Cascade,
        reason: "A role held on a site goes with the account's membership of the site, \
                 which its foreign key owns.",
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
    Entry {
        column: "user_totp.user_id",
        action: Action::Cascade,
        reason: "The account owns this row through its foreign key.",
    },
    Entry {
        column: "user_recovery_codes.user_id",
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

/// Execute stock plugin cleanup on the caller's transaction. Plugins request
/// only their own registered action. Installed tables still need cleanup
/// when their plugin is disabled or its module is no longer on disk.
pub(crate) async fn plugin_rows(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    id: uuid::Uuid,
    requests: &[crate::tap::TapResult],
) -> anyhow::Result<()> {
    for (owner, column, table, statement) in [
        (
            crate::plugin::names::CONTENT_LOCKING,
            "editing_lock.user_id",
            "public.editing_lock",
            "DELETE FROM editing_lock WHERE user_id=$1",
        ),
        (
            crate::plugin::names::RECORD_REF,
            "record_event.author_id",
            "public.record_event",
            "DELETE FROM record_event WHERE author_id=$1",
        ),
        (
            crate::plugin::names::AUDIT_LOG,
            "audit_log.entity_id",
            "public.audit_log",
            "",
        ),
    ] {
        if let Some(result) = requests.iter().find(|r| r.plugin_name == owner) {
            let request: serde_json::Value = serde_json::from_str(&result.output)?;
            anyhow::ensure!(
                request["erase_column"] == column,
                "unexpected account cleanup from {owner}"
            );
        }
        if statement.is_empty() {
            continue;
        }
        let installed: bool = sqlx::query_scalar("SELECT to_regclass($1) IS NOT NULL")
            .bind(table)
            .fetch_one(&mut **tx)
            .await?;
        if installed {
            sqlx::query(statement).bind(id).execute(&mut **tx).await?;
        }
    }
    Ok(())
}

/// A pseudonym supports incident tracing under a site's legitimate interest
/// assessment (GDPR Article 6(1)(f) and Recital 49). Article 17(3)(e)
/// applies where records are necessary for legal claims. These records
/// remain personal data subject to the site's retention limit.
///
/// The rows of every site are handled alike, wherever the account acted, and
/// so is what `audit_network_actor` keeps of a network administrator's rows on
/// a site. The deletion's own row is written to the trail of `recorded_on`, the
/// account's site, when that site keeps one: the other statements name no
/// column that a disabled plugin's table may not have yet.
pub(crate) async fn handle_audit(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    id: uuid::Uuid,
    actor: Option<uuid::Uuid>,
    recorded_on: Option<uuid::Uuid>,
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
            let removed: i64 = sqlx::query_scalar(
                "WITH gone AS (
                   DELETE FROM audit_log WHERE user_id = $1 OR (entity_type = 'user' AND entity_id = $2)
                     OR id IN (SELECT row_id FROM audit_network_actor WHERE user_id = $1)
                   RETURNING id
                 ), forgotten AS (
                   DELETE FROM audit_network_actor WHERE row_id IN (SELECT id FROM gone)
                 ) SELECT count(*) FROM gone",
            )
            .bind(id)
            .bind(id.to_string())
            .fetch_one(&mut **tx)
            .await?;
            Ok((0, u64::try_from(removed).unwrap_or_default()))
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
            // What the operator reads of a network administrator's row on a
            // site. Where the account acted, the words the site's own row
            // kept take the place of those that name it.
            let network = sqlx::query(
                "UPDATE audit_network_actor n SET
                    entity_id = CASE WHEN a.entity_type = 'user' AND n.entity_id = $2 THEN $3
                                     WHEN n.user_id = $1 THEN a.entity_id ELSE n.entity_id END,
                    details = CASE WHEN n.user_id = $1 THEN a.details || jsonb_build_object('actor_hash',$3::text)
                                   ELSE n.details - 'name' END,
                    user_id = NULLIF(n.user_id, $1),
                    ip_address = CASE WHEN n.user_id = $1 THEN '' ELSE n.ip_address END
                 FROM audit_log a WHERE a.id = n.row_id AND n.row_id IN (
                    SELECT row_id FROM audit_network_actor WHERE user_id = $1
                    UNION SELECT id FROM audit_log WHERE entity_type = 'user' AND entity_id = $2)",
            )
            .bind(id)
            .bind(id.to_string())
            .bind(&hash)
            .execute(&mut **tx)
            .await?
            .rows_affected();
            let changed = sqlx::query(
                "UPDATE audit_log SET
                    entity_id = CASE WHEN entity_type = 'user' AND entity_id = $2 THEN $3 ELSE entity_id END,
                    details = (CASE WHEN entity_type = 'user' AND entity_id = $2 THEN details - 'name' ELSE details END)
                         || (CASE WHEN user_id = $1 THEN jsonb_build_object('actor_hash',$3::text) ELSE '{}'::jsonb END),
                    user_id = NULLIF(user_id, $1),
                    ip_address = CASE WHEN user_id = $1 THEN '' ELSE ip_address END
                 WHERE user_id = $1 OR (entity_type = 'user' AND entity_id = $2)",
            ).bind(id).bind(id.to_string()).bind(&hash).execute(&mut **tx).await?.rows_affected();
            if let Some(site) = recorded_on {
                super::audit::insert(
                    &mut **tx,
                    super::audit::NewRow {
                        site,
                        action: "delete",
                        entity_type: "user",
                        entity_id: &hash,
                        user_id: actor,
                        ip_address: "",
                        details: &serde_json::json!({}),
                    },
                )
                .await?;
            }
            Ok((changed.max(network) + u64::from(recorded_on.is_some()), 0))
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
    /// Translations the account wrote of other people's items, which stay.
    pub translations: i64,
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

/// Count across the network because accounts are shared across sites.
///
/// Which owned files another item shows is decided as a save decides it:
/// by the file's id in the item's values, or by an address in its text read
/// by the one rule for addresses ([`crate::file::address`]). SQL narrows to
/// the pairs of file and item that may match; the module decides the pairs
/// that match only by address, with one lookup per site.
pub async fn impact(conn: &mut sqlx::PgConnection, id: uuid::Uuid) -> anyhow::Result<Impact> {
    let mut impact: Impact = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT (SELECT count(*) FROM item WHERE author_id=$1 AND {alone}) AS items,
           {comments},
           (SELECT count(*) FROM item t JOIN item o ON o.id=t.host_id
            WHERE t.author_id=$1 AND t.kind=8 AND o.author_id<>$1) AS translations,
           (SELECT count(*) FROM item_revision r JOIN item i ON i.id=r.item_id
            WHERE r.author_id=$1 AND i.author_id<>$1 AND {words}) AS revisions,
           (SELECT count(*) FROM file_managed WHERE owner_id=$1) AS files,
           0::bigint AS shared_files",
        alone = crate::content::kind::standalone_predicate(),
        words = crate::content::kind::not_comment_predicate_on("i"),
        comments = crate::models::comment::erasure_impact_sql(),
    )))
    .bind(id)
    .fetch_one(&mut *conn)
    .await?;
    impact.shared_files = shared_files(conn, id).await?;
    Ok(impact)
}

/// How many files of the account `owner` an item of someone else shows
/// ([`impact`]).
async fn shared_files(conn: &mut sqlx::PgConnection, owner: uuid::Uuid) -> anyhow::Result<i64> {
    // Each pair of an owned file and another's item that may show it: by the
    // file's id (decided here), or by an address (decided below).
    let pairs: Vec<(uuid::Uuid, uuid::Uuid, uuid::Uuid, bool)> =
        sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT f.id, i.id, i.tenant_id, {by_id} AS by_id
             FROM file_managed f
             JOIN (SELECT f2.id AS file_id, f2.media_id AS id FROM file_managed f2
                   WHERE f2.owner_id=$1
                   UNION SELECT f2.id, r.source_id FROM file_managed f2
                   JOIN item_reference r ON r.target_id=f2.media_id
                   WHERE f2.owner_id=$1) u ON u.file_id=f.id
             JOIN item i ON i.id=u.id
             LEFT JOIN item o ON o.id=i.host_id AND i.kind=8
             WHERE f.owner_id=$1 AND COALESCE(o.author_id,i.author_id)<>$1 AND {names}",
            by_id = crate::access::files::names_uuid("i.fields", "f.id"),
            names = crate::content::references::names_file("i", "f"),
        )))
        .bind(owner)
        .fetch_all(&mut *conn)
        .await?;
    let mut shared: std::collections::BTreeSet<uuid::Uuid> =
        pairs.iter().filter(|p| p.3).map(|p| p.0).collect();
    let undecided: Vec<&(uuid::Uuid, uuid::Uuid, uuid::Uuid, bool)> = pairs
        .iter()
        .filter(|p| !p.3 && !shared.contains(&p.0))
        .collect();
    if undecided.is_empty() {
        return Ok(i64::try_from(shared.len()).unwrap_or(i64::MAX));
    }
    let mut items: Vec<uuid::Uuid> = undecided.iter().map(|p| p.1).collect();
    items.sort_unstable();
    items.dedup();
    let rows: Vec<(uuid::Uuid, uuid::Uuid, serde_json::Value)> =
        sqlx::query_as("SELECT id, tenant_id, fields FROM item WHERE id = ANY($1)")
            .bind(&items)
            .fetch_all(&mut *conn)
            .await?;
    // What each item's text holds, and per site every such address at once.
    let mut named_of = std::collections::HashMap::new();
    let mut by_site: std::collections::BTreeMap<uuid::Uuid, crate::file::address::Named> =
        std::collections::BTreeMap::new();
    for (item, site, fields) in rows {
        let named = crate::file::address::Named::in_value(&fields);
        by_site.entry(site).or_default().extend(named.clone());
        named_of.insert(item, named);
    }
    let mut resolved = std::collections::HashMap::new();
    for (site, named) in &by_site {
        resolved.insert(
            *site,
            crate::file::address::resolve(conn, *site, named).await?,
        );
    }
    for (file, item, site, _) in undecided {
        let (Some(named), Some(found)) = (named_of.get(item), resolved.get(site)) else {
            continue;
        };
        if named
            .places()
            .any(|place| found.get(place).is_some_and(|(id, _)| id == file))
        {
            shared.insert(*file);
        }
    }
    Ok(i64::try_from(shared.len()).unwrap_or(i64::MAX))
}

/// Take the files of `owner`, about to be deleted with their bytes, out of the
/// items of everyone else that show them, and write those items' references
/// again. Before the account's own items go: an item is found by the media item
/// it uses the file through, and most of those are the account's.
async fn remove_file_values(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    owner: uuid::Uuid,
) -> anyhow::Result<()> {
    use crate::content::file_refs;
    let mut last = None::<(bool, uuid::Uuid)>;
    loop {
        // A translation's fields are its original's.
        let rows: Vec<(uuid::Uuid, String, serde_json::Value, bool, uuid::Uuid)> = sqlx::query_as(
            "SELECT i.id,COALESCE(o.type,i.type),i.fields,i.kind=8,i.tenant_id FROM item i
             LEFT JOIN item o ON o.id=i.host_id AND i.kind=8
             WHERE ($2::uuid IS NULL OR (i.kind=8,i.id)>($3::bool,$2))
             AND i.author_id<>$1 AND i.id IN
               (SELECT f.media_id FROM file_managed f WHERE f.owner_id=$1
                UNION SELECT r.source_id FROM file_managed f
                      JOIN item_reference r ON r.target_id=f.media_id WHERE f.owner_id=$1)
             ORDER BY i.kind=8,i.id LIMIT 128 FOR UPDATE OF i",
        )
        .bind(owner)
        .bind(last.map(|(_, id)| id))
        .bind(last.map(|(translation, _)| translation))
        .fetch_all(&mut **tx)
        .await?;
        if rows.is_empty() {
            return Ok(());
        }
        last = rows.last().map(|r| (r.3, r.0));
        let ids: Vec<_> = rows.iter().map(|r| r.0).collect();
        // The owner's files each item may use; which of them its text names
        // is read below, by the one rule for addresses.
        let refs: Vec<(uuid::Uuid, uuid::Uuid)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT i.id,used.id FROM item i
             CROSS JOIN LATERAL (SELECT f.id,f.owner_id {}) used
             WHERE i.id=ANY($1) AND used.owner_id=$2",
            crate::content::references::files_of("i")
        )))
        .bind(&ids)
        .bind(owner)
        .fetch_all(&mut **tx)
        .await?;
        // By the site too: two sites may define a type of one name differently.
        let mut definitions = std::collections::HashMap::new();
        let mut updated = Vec::new();
        for (id, kind, mut fields, _, site) in rows {
            let of = (site, kind);
            if !definitions.contains_key(&of) {
                definitions.insert(
                    of.clone(),
                    file_refs::load_field_definitions_on(tx, &of.1, site).await?,
                );
            }
            let file_ids: Vec<uuid::Uuid> =
                refs.iter().filter(|r| r.0 == id).map(|r| r.1).collect();
            let named = crate::file::address::Named::in_value(&fields);
            let resolved = if file_ids.is_empty() || named.is_empty() {
                std::collections::HashMap::new()
            } else {
                crate::file::address::resolve(tx, site, &named).await?
            };
            file_refs::remove_erased_references(
                &mut fields,
                &definitions[&of],
                &file_ids,
                &resolved,
            );
            updated.push(fields);
        }
        let changed: Vec<uuid::Uuid> = sqlx::query_scalar(
            "UPDATE item i SET fields=v.fields FROM unnest($1::uuid[],$2::jsonb[]) v(id,fields)
                     WHERE i.id=v.id AND i.fields IS DISTINCT FROM v.fields
                     RETURNING i.id",
        )
        .bind(&ids)
        .bind(&updated)
        .fetch_all(&mut **tx)
        .await?;
        crate::content::references::rewrite(tx, &changed, false, false).await?;
    }
}

/// Make `deleted` the author of the translations `account` wrote: one of
/// somebody else's item is that item's text, and stays, with every version of
/// it. Those of the account's own items go with them.
///
/// The originals are locked first, and with them the account's own items that
/// have translations, which it locks later: an original before its translations
/// (`stage::hosted`), for the whole erasure.
async fn release_translations(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    account: uuid::Uuid,
    deleted: uuid::Uuid,
) -> anyhow::Result<()> {
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT 1 FROM item WHERE id IN (SELECT host_id FROM item WHERE author_id=$1 AND kind=8)
           OR (author_id=$1 AND {}
               AND EXISTS (SELECT 1 FROM item t WHERE t.host_id=item.id AND t.kind=8))
         ORDER BY id FOR UPDATE",
        crate::content::kind::standalone_predicate(),
    )))
    .bind(account)
    .execute(&mut **tx)
    .await?;
    sqlx::query("UPDATE item SET author_id=$2 WHERE author_id=$1 AND kind=8")
        .bind(account)
        .bind(deleted)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Lock the menus of the links an erasure of `account` changes, before it locks an
/// item (`menu_link_store::hold_menus_of_links_to`): those that lead to one of its
/// pages or to the person's own, those it wrote, and those that name a file of its. At
/// once for the whole erasure, which takes the pages in batches and holds each batch to
/// its end.
pub(crate) async fn hold_menus(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    account: uuid::Uuid,
) -> anyhow::Result<()> {
    let items: Vec<uuid::Uuid> = sqlx::query_scalar(
        "SELECT id FROM item WHERE author_id=$1 \
         UNION SELECT media_id FROM file_managed WHERE owner_id=$1 AND media_id IS NOT NULL",
    )
    .bind(account)
    .fetch_all(&mut **tx)
    .await?;
    crate::models::menu_link_store::hold_menus_of_links_to(
        tx,
        &items,
        &[&format!("/user/{account}")],
        &[],
    )
    .await?;
    Ok(())
}

/// One end of `account` at a time: each way it is deleted or leaves its site takes this
/// first. They hold the menus and the account in more than one order, as one of them
/// tells the plugins between the two, and nothing else asks for this lock.
///
/// An import keeps what its earlier records locked until it ends, so one that has locked
/// a menu may still be ended here, as a deadlock with another end of the same account. It
/// has then written nothing and is run again.
///
/// # Errors
///
/// A statement's failure.
pub(crate) async fn begin_end_of(
    conn: &mut sqlx::PgConnection,
    account: uuid::Uuid,
) -> anyhow::Result<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(9407, hashtext($1::text))")
        .bind(account)
        .execute(conn)
        .await?;
    Ok(())
}

/// Hold the menus of the links that go with `account`, and then all of the account. Not
/// the account first, nor a part of it: a writer of a link holds its menu and then
/// refers to the account, and whoever refers to it may still change it.
///
/// # Errors
///
/// A statement's failure.
pub(crate) async fn hold_whole(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    account: uuid::Uuid,
) -> anyhow::Result<()> {
    begin_end_of(tx, account).await?;
    hold_menus(tx, account).await?;
    sqlx::query("SELECT 1 FROM users WHERE id=$1 FOR UPDATE")
        .bind(account)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

pub(crate) async fn erase(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    id: uuid::Uuid,
    service: Option<(&crate::content::ItemService, &crate::tap::UserContext)>,
) -> anyhow::Result<Impact> {
    hold_menus(tx, id).await?;
    let impact = impact(tx, id).await?;
    super::data_export::queue_account_parts(tx, id).await?;
    let hosts = crate::content::comment_kind::hold_hosts_of_author(tx, id).await?;
    let tenant: uuid::Uuid = sqlx::query_scalar("SELECT tenant_id FROM users WHERE id=$1")
        .bind(id)
        .fetch_one(&mut **tx)
        .await?;
    let deleted = crate::models::user::User::service_account_id(
        tx,
        tenant,
        crate::models::user::ServiceKind::Deleted,
    )
    .await?;
    release_translations(tx, id, deleted).await?;
    if impact.shared_files > 0 {
        remove_file_values(tx, id).await?;
    }
    // A menu is the site's, not the person's: its links stay, by nobody.
    sqlx::query("UPDATE item SET author_id=$2 WHERE author_id=$1 AND kind=$3")
        .bind(id)
        .bind(deleted)
        .bind(crate::content::kind::MENU_LINK_CODE)
        .execute(&mut **tx)
        .await?;
    loop {
        // The account's comments are not deleted with its items: each is
        // erased below, once, or goes with the item it is on.
        let items: Vec<crate::models::Item> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT * FROM item WHERE author_id=$1 AND {} ORDER BY id LIMIT 128 FOR UPDATE",
            crate::content::kind::standalone_predicate(),
        )))
        .bind(id)
        .fetch_all(&mut **tx)
        .await?;
        if items.is_empty() {
            break;
        }
        let ids: Vec<_> = items.iter().map(|item| item.id).collect();
        if let Some((service, actor)) = service {
            service
                .notify_account_item_deletes(tx, &items, actor)
                .await?;
        }
        // The links to them go, those under one to the link it was under. By
        // site: an address is another page on another one.
        let paths: Vec<(uuid::Uuid, Vec<uuid::Uuid>, Vec<String>)> = sqlx::query_as(
            "SELECT i.tenant_id, array_agg(DISTINCT i.id), \
                    array_agg(DISTINCT '/item/' || i.id) \
                    || COALESCE(array_agg(DISTINCT a.alias::text) FILTER (WHERE a.alias IS NOT NULL), '{}') \
             FROM item i LEFT JOIN url_alias a \
                  ON a.source = '/item/' || i.id AND a.tenant_id = i.tenant_id \
             WHERE i.id = ANY($1) GROUP BY i.tenant_id ORDER BY i.tenant_id",
        )
        .bind(&ids)
        .fetch_all(&mut **tx)
        .await?;
        for (site, items, paths) in &paths {
            crate::models::MenuLink::delete_to_in(tx, items, paths, Some(*site)).await?;
        }
        sqlx::query("DELETE FROM url_alias a USING item i WHERE i.id=ANY($1) AND a.tenant_id=i.tenant_id AND a.source='/item/' || i.id")
            .bind(&ids).execute(&mut **tx).await?;
        let freed = crate::aggregate::release_everywhere(tx, &ids).await?;
        sqlx::query("DELETE FROM item WHERE id=ANY($1)")
            .bind(&ids)
            .execute(&mut **tx)
            .await?;
        crate::content::comment_kind::release_hosts(tx, &ids).await?;
        freed.recount(tx).await?;
    }
    sqlx::query("UPDATE item_revision SET author_id=$2 WHERE author_id=$1")
        .bind(id)
        .bind(deleted)
        .execute(&mut **tx)
        .await?;
    // What stage publish records keep to undo them goes the same way.
    crate::stage::undo::erase_user(tx, id, uuid::Uuid::nil()).await?;
    crate::models::Comment::erase_author(tx, id, deleted).await?;
    // Once for each item the account commented on, however many times.
    crate::content::comment_kind::recount(tx, &hosts).await?;
    sqlx::query(
        "WITH gone AS (DELETE FROM file_managed WHERE owner_id=$1 RETURNING uri)
                 INSERT INTO pending_file_erasure(uri) SELECT uri FROM gone",
    )
    .bind(id)
    .execute(&mut **tx)
    .await?;
    for statement in [
        "SELECT vote_purge_user_votes($1)",
        "UPDATE config_revision SET author_id=NULL WHERE author_id=$1",
        "UPDATE stage_deletion SET deleted_by=NULL WHERE deleted_by=$1",
        "UPDATE stage_publish SET user_id=NULL WHERE user_id=$1",
        "UPDATE tool_invocation SET user_id=NULL WHERE user_id=$1",
        // What a tool call of a network administrator's on a site was asked,
        // as the site's own row has it: without the words that name them.
        "UPDATE audit_network_actor n SET user_id=NULL, details=t.input, entity_id=t.tool, credential_id=NULL, oauth_client_id=NULL, proposal_id=NULL FROM tool_invocation t WHERE t.id=n.row_id AND n.user_id=$1",
        "UPDATE tool_proposal SET decided_by=NULL WHERE decided_by=$1",
        "UPDATE ai_proposal SET resolved_by=NULL WHERE resolved_by=$1",
        "DELETE FROM ai_proposal WHERE user_id=$1",
        "UPDATE group_relationship SET owner_id=NULL WHERE owner_id=$1",
        "DELETE FROM ai_usage_log WHERE user_id=$1",
        // The forms the account had open. What is kept of its own profile's is a digest of
        // each value, which whoever reads the table could guess at. No index serves this:
        // the table holds the forms of the last six hours. One that is locked is skipped:
        // the cleanup of old forms is deleting it, and the two could wait for each other.
        // What is missed here, such as a form drawn by a request that still runs, goes with
        // that cleanup after six hours.
        "DELETE FROM form_state_cache WHERE form_build_id IN (SELECT form_build_id FROM form_state_cache
         WHERE state->>'user_id'=$1::text FOR UPDATE SKIP LOCKED)",
        "UPDATE security_audit_log SET ip_address=NULL WHERE user_id=$1 OR actor_id=$1",
        "DELETE FROM mail_outbox m USING users u WHERE u.id=$1 AND u.mail<>'' AND lower(m.recipient)=lower(u.mail)
         AND m.status IN ('queued','sending') AND m.dedupe_key IS DISTINCT FROM 'account-deleted:' || u.id",
    ] {
        sqlx::query(statement).bind(id).execute(&mut **tx).await?;
    }
    Ok(impact)
}

/// Days the erasure ledger keeps an id when `ERASURE_LEDGER_RETENTION_DAYS`
/// is not set. Longer than a year, so it outlasts a typical backup rotation.
pub const DEFAULT_LEDGER_RETENTION_DAYS: i64 = 400;

/// Append a deleted account's id to the erasure ledger, inside the deleting
/// transaction. The ledger holds the bare id, the time and the site the
/// account was of, nothing else. An account a replay erases again takes the
/// site it was found on, which an older entry never named.
///
/// # Errors
///
/// Fails when the insert does, which rolls the deletion back with it: an
/// erasure the ledger cannot record would not survive a restore.
pub async fn record_erasure(
    conn: &mut sqlx::PgConnection,
    id: uuid::Uuid,
    site: uuid::Uuid,
) -> anyhow::Result<()> {
    sqlx::query(
        "INSERT INTO erased_account (user_id, tenant_id) VALUES ($1, $2) \
         ON CONFLICT (user_id) DO UPDATE SET erased_at = now(), tenant_id = EXCLUDED.tenant_id",
    )
    .bind(id)
    .bind(site)
    .execute(conn)
    .await?;
    Ok(())
}

/// Ledger entries one pruning statement removes at most, so a backlog is
/// worked off in small committed steps rather than one transaction.
const PRUNE_BATCH: i64 = 1000;

/// Ledger entries read at once by [`replay_erasures`].
const REPLAY_BATCH: i64 = 200;

/// Drop ledger entries erased more than `days` before `now`. Returns how many.
/// Deletes in batches, each committed, so a backlog larger than one cron
/// timeout still shrinks tick by tick. A window too long to name a date
/// (nothing is that old) prunes nothing.
///
/// # Errors
///
/// Fails when the delete does.
pub async fn prune_ledger(
    pool: &sqlx::PgPool,
    days: i64,
    now: chrono::DateTime<chrono::Utc>,
) -> anyhow::Result<u64> {
    let Some(cutoff) = chrono::Duration::try_days(days).and_then(|d| now.checked_sub_signed(d))
    else {
        return Ok(0);
    };
    let mut total = 0;
    loop {
        let result = sqlx::query(
            "DELETE FROM erased_account WHERE user_id IN \
             (SELECT user_id FROM erased_account WHERE erased_at < $1 LIMIT $2)",
        )
        .bind(cutoff)
        .bind(PRUNE_BATCH)
        .execute(pool)
        .await?;
        total += result.rows_affected();
        if (result.rows_affected() as i64) < PRUNE_BATCH {
            return Ok(total);
        }
    }
}

/// Erase again every ledger account that exists in the database, as after a
/// restore from a backup taken before the account was deleted. Each goes
/// through the ordinary account deletion. `deleted` is called with each id
/// once its deletion has committed, so a caller can report progress even when
/// a later account fails. Returns how many were deleted.
///
/// # Errors
///
/// Fails on the first account whose deletion fails; the ones before it stay
/// deleted (and were reported) and a second run continues with the rest.
pub async fn replay_erasures(
    pool: &sqlx::PgPool,
    users: &super::user::UserService,
    sessions: &super::session_registry::SessionRegistry,
    mut deleted: impl FnMut(uuid::Uuid),
) -> anyhow::Result<usize> {
    let actor = crate::services::system_account::context_or_unloaded(pool).await;
    let mut count = 0;
    let mut after: Option<uuid::Uuid> = None;
    loop {
        let ids: Vec<uuid::Uuid> = sqlx::query_scalar(
            "SELECT e.user_id FROM erased_account e JOIN users u ON u.id = e.user_id \
             WHERE ($1::uuid IS NULL OR e.user_id > $1) ORDER BY e.user_id LIMIT $2",
        )
        .bind(after)
        .bind(REPLAY_BATCH)
        .fetch_all(pool)
        .await?;
        let Some(last) = ids.last().copied() else {
            return Ok(count);
        };
        for id in ids {
            if users.delete(id, &actor, sessions).await? {
                count += 1;
                deleted(id);
            }
        }
        after = Some(last);
    }
}
