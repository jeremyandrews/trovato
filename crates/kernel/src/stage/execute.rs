//! The database side of a stage publish: load the [`PublishSnapshot`] the
//! plan is decided from, and carry out the plan's steps.
//!
//! Both run inside the publish's one transaction. The loader locks what the
//! steps will write (`FOR UPDATE`: the stage's items, aliases, menu links and
//! deletion records, the items it deletes and the Live aliases and menu links
//! those deletions remove) and holds a `FOR KEY SHARE` lock on every Live
//! item a staged alias or menu link points at, so none of them can be deleted
//! between the plan and the commit, and a `FOR SHARE` lock on every Live item
//! the stage has a pending revision of (B441), so none can be edited in that
//! time either. The stage's pending
//! revision pointers (`stage_item_revision`) are locked `FOR UPDATE`. The
//! translations of the stage's items and of the items it deletes are locked
//! after them ([`super::hosted`]), and move and go with them.
//! Conflict detection reads without locks.

use std::collections::{BTreeSet, HashMap};

use anyhow::{Context, Result, bail};
// The only text spliced into these queries is a constant lock clause
// (`for_update`, `for_key_share`), never a value.
use sqlx::{AssertSqlSafe, Postgres, Row, Transaction};
use tracing::debug;
use uuid::Uuid;

use super::PublishPhase;
use super::hosted::{self, ItemDeletion};
use super::plan::{
    Deletion, LiveAlias, LiveConfig, LiveCurrent, LiveItem, LiveMenuLink, OtherStageTouch,
    OtherTouch, ParentLink, PendingRevision, PublishSnapshot, PublishStep, StagedAlias,
    StagedConfig, StagedItem, StagedMenuLink, item_of_path, item_paths,
};
use crate::models::MenuLink;
use crate::models::menu_link_store::{Among, leading_to, links};
use crate::models::stage::LIVE_STAGE_ID;

/// ` FOR UPDATE` when `lock`, else nothing.
fn for_update(lock: bool) -> &'static str {
    if lock { " FOR UPDATE" } else { "" }
}

/// ` FOR SHARE` when `lock`, else nothing.
fn for_share(lock: bool) -> &'static str {
    if lock { " FOR SHARE" } else { "" }
}

/// `sql` with its `/*REVISION*/` marker made a condition that the settings
/// revision is the current site's (hosted tenancy part 4), or nothing
/// outside a `host` mode request, so a single site runs the same statement
/// it always ran. `revision` is how the statement reaches the revision: the
/// tenant column of a revision it already joins (`Joined("r.tenant_id")`),
/// or the id column of one it names without joining (`ById("b.target_revision_id")`).
fn revision_scoped(sql: &str, revision: Revision<'_>) -> String {
    let condition = match revision {
        Revision::Joined(tenant_column) => crate::tenant_scope::sql_filter(tenant_column),
        Revision::ById(id_column) => {
            let filter = crate::tenant_scope::sql_filter("tenant_id");
            if filter.is_empty() {
                String::new()
            } else {
                format!(" AND {id_column} IN (SELECT id FROM config_revision WHERE TRUE{filter})")
            }
        }
    };
    sql.replace("/*REVISION*/", &condition)
}

/// How a statement reaches the settings revision [`revision_scoped`] limits.
enum Revision<'a> {
    /// The tenant column of a revision the statement joins.
    Joined(&'a str),
    /// The id column of a revision the statement does not join.
    ById(&'a str),
}

/// ` FOR KEY SHARE` when `lock`, else nothing.
fn for_key_share(lock: bool) -> &'static str {
    if lock { " FOR KEY SHARE" } else { "" }
}

/// Load what publishing `source` onto `target` depends on. With `lock`, the
/// rows the publish writes or depends on are locked as the file header says.
pub(crate) async fn load_snapshot(
    tx: &mut Transaction<'_, Postgres>,
    source: Uuid,
    target: Uuid,
    lock: bool,
) -> Result<PublishSnapshot> {
    let mut snapshot = PublishSnapshot {
        stage_id: source,
        ..PublishSnapshot::default()
    };
    if lock {
        hold_menus(tx, source).await?;
    }

    // The stage's own rows. A translation is no entry of its own: it is read
    // with the item it is of, once that one is locked. A menu link is one: below.
    let rows = sqlx::query(AssertSqlSafe(format!(
        "SELECT id, item_group_id, created, title FROM item \
         WHERE stage_id = $1 AND kind NOT IN (7, 8) ORDER BY id{}",
        for_update(lock)
    )))
    .bind(source)
    .fetch_all(&mut **tx)
    .await
    .context("failed to load the stage's items")?;
    snapshot.items = rows
        .iter()
        .map(|r| StagedItem {
            id: r.get("id"),
            group: r.get("item_group_id"),
            staged_at: r.get("created"),
            title: r.get("title"),
        })
        .collect();
    let staged: Vec<Uuid> = snapshot.items.iter().map(|i| i.id).collect();
    hosted::load(tx, &mut snapshot, &staged, &[], lock).await?;

    // The stage's pending revisions of existing items (B441), the pointers
    // locked for the publish that consumes them. The items come first, as
    // every writer of a pointer that also locks its item (an import) takes
    // the item before the pointer: the same order, so neither waits on the
    // other in a cycle.
    if lock {
        sqlx::query(
            "SELECT id FROM item WHERE id IN \
             (SELECT item_id FROM stage_item_revision WHERE stage_id = $1) \
             ORDER BY kind = 8, id FOR SHARE",
        )
        .bind(source)
        .fetch_all(&mut **tx)
        .await
        .context("failed to lock the items the stage has revisions of")?;
    }
    let rows = sqlx::query(AssertSqlSafe(format!(
        "SELECT p.item_id, i.item_group_id, p.revision_id, p.base_revision_id, p.staged_at, \
         r.title FROM stage_item_revision p \
         JOIN item i ON i.id = p.item_id \
         JOIN item_revision r ON r.id = p.revision_id \
         WHERE p.stage_id = $1 ORDER BY p.item_id{}",
        if lock { " FOR UPDATE OF p" } else { "" }
    )))
    .bind(source)
    .fetch_all(&mut **tx)
    .await
    .context("failed to load the stage's pending revisions")?;
    snapshot.revisions = rows
        .iter()
        .map(|r| PendingRevision {
            item: r.get("item_id"),
            group: r.get("item_group_id"),
            revision: r.get("revision_id"),
            base: r.get("base_revision_id"),
            staged_at: r.get("staged_at"),
            title: r.get("title"),
        })
        .collect();

    let rows = sqlx::query(AssertSqlSafe(format!(
        "SELECT id, alias, language, source, tenant_id FROM url_alias WHERE stage_id = $1 ORDER BY id{}",
        for_update(lock)
    )))
    .bind(source)
    .fetch_all(&mut **tx)
    .await
    .context("failed to load the stage's aliases")?;
    snapshot.aliases = rows
        .iter()
        .map(|r| StagedAlias {
            id: r.get("id"),
            alias: r.get("alias"),
            language: r.get("language"),
            source: r.get("source"),
            tenant: Some(r.get("tenant_id")),
        })
        .collect();

    let rows = sqlx::query(AssertSqlSafe(format!(
        "SELECT id, path, parent_id, tenant_id, \
                menu_link_page(tenant_id, fields) AS page \
         FROM {} menu_link WHERE stage_id = $1 ORDER BY id{}",
        links!(),
        for_update(lock)
    )))
    .bind(source)
    .fetch_all(&mut **tx)
    .await
    .context("failed to load the stage's menu links")?;
    // An address the stage gives a page leads there on the stage, whatever it leads
    // to on Live.
    let staged_addresses: BTreeSet<(Option<Uuid>, &str)> = snapshot
        .aliases
        .iter()
        .map(|a| (a.tenant, a.alias.as_str()))
        .collect();
    snapshot.menu_links = rows
        .iter()
        .map(|r| {
            let (path, tenant): (String, Uuid) = (r.get("path"), r.get("tenant_id"));
            let staged = staged_addresses.contains(&(Some(tenant), path.as_str()));
            StagedMenuLink {
                id: r.get("id"),
                parent: r.get("parent_id"),
                tenant: Some(tenant),
                page: if staged { None } else { r.get("page") },
                path,
            }
        })
        .collect();

    // The links above those that are not on the stage, held so that none
    // leaves Live, or is hung elsewhere, under the publish.
    let rows = sqlx::query(AssertSqlSafe(format!(
        "WITH RECURSIVE above(id) AS ( \
           SELECT menu_link_above(m.fields) FROM item m \
           WHERE m.stage_id = $1 AND m.kind = 7 AND menu_link_above(m.fields) IS NOT NULL \
           UNION SELECT menu_link_above(m.fields) FROM item m JOIN above a ON m.id = a.id \
           WHERE m.kind = 7 AND menu_link_above(m.fields) IS NOT NULL) \
         SELECT m.id, menu_link_above(m.fields) AS parent_id, m.stage_id, m.title FROM item m \
         WHERE m.kind = 7 AND m.id IN (SELECT id FROM above) AND m.stage_id <> $1 ORDER BY m.id{}",
        for_share(lock)
    )))
    .bind(source)
    .fetch_all(&mut **tx)
    .await
    .context("failed to load the links above the stage's menu links")?;
    snapshot.parents = rows
        .iter()
        .map(|r| ParentLink {
            id: r.get("id"),
            parent: r.get("parent_id"),
            live: r.get::<Uuid, _>("stage_id") == target,
            title: r.get("title"),
        })
        .collect();

    let rows = sqlx::query(AssertSqlSafe(format!(
        "SELECT entity_type, entity_id, deleted_at, base_revision_id, base_version, \
                stage_entity_site(entity_type, entity_id) AS site \
         FROM stage_deletion \
         WHERE stage_id = $1 ORDER BY entity_type, entity_id{}",
        for_update(lock)
    )))
    .bind(source)
    .fetch_all(&mut **tx)
    .await
    .context("failed to load the stage's deletions")?;
    // A record of a kind the publish applies must name a row by UUID; one
    // that does not fails the publish and stays recorded, rather than being
    // discarded unapplied.
    // One that names a row of another site, which has taken the id of a row that is
    // gone, deletes nothing and shows nothing of it: the publish drops the record.
    let own = crate::tenant_scope::write_tenant();
    let mut item_deletions: Vec<ItemDeletion> = Vec::new();
    snapshot.deletions = rows
        .iter()
        .map(|r| {
            let entity_type: String = r.get("entity_type");
            let entity_id: String = r.get("entity_id");
            let deleted_at: i64 = r.get("deleted_at");
            let base: Option<Uuid> = r.get("base_revision_id");
            let version: Option<String> = r.get("base_version");
            if r.get::<Option<Uuid>, _>("site").is_some_and(|s| s != own) {
                return Ok(Deletion::Other {
                    entity_type,
                    entity_id,
                });
            }
            let id = || {
                Uuid::parse_str(&entity_id).with_context(|| {
                    format!("the stage's {entity_type} deletion record {entity_id:?} is not a UUID")
                })
            };
            Ok(match entity_type.as_str() {
                "item" => {
                    let id = id()?;
                    item_deletions.push(ItemDeletion {
                        item: id,
                        deleted_at,
                        based: base.is_some(),
                        translations: version,
                    });
                    Deletion::Item {
                        id,
                        deleted_at,
                        base,
                    }
                }
                "url_alias" => Deletion::UrlAlias {
                    id: id()?,
                    base: version,
                },
                "menu_link" => Deletion::MenuLink {
                    id: id()?,
                    base: version,
                },
                _ => Deletion::Other {
                    entity_type,
                    entity_id,
                },
            })
        })
        .collect::<Result<_>>()?;

    let rows = sqlx::query(AssertSqlSafe(revision_scoped(
        "SELECT s.entity_type, s.entity_id, r.created FROM config_stage_association s \
         LEFT JOIN config_revision r ON r.id = s.target_revision_id \
         WHERE s.stage_id = $1/*REVISION*/ ORDER BY s.entity_type, s.entity_id",
        Revision::Joined("r.tenant_id"),
    )))
    .bind(source)
    .fetch_all(&mut **tx)
    .await
    .context("failed to load the stage's config")?;
    snapshot.config = rows
        .iter()
        .map(|r| StagedConfig {
            entity_type: r.get("entity_type"),
            entity_id: r.get("entity_id"),
            staged_at: r.get("created"),
        })
        .collect();

    load_live(tx, &mut snapshot, &item_deletions, target, lock).await?;
    load_other_stages(tx, &mut snapshot, target).await?;
    Ok(snapshot)
}

/// The Live (target) rows the plan needs: the items deleted, referenced and
/// copied, the aliases and menu links the deletions remove, and the newest
/// Live revision of each staged config entity.
async fn load_live(
    tx: &mut Transaction<'_, Postgres>,
    snapshot: &mut PublishSnapshot,
    item_deletions: &[ItemDeletion],
    target: Uuid,
    lock: bool,
) -> Result<()> {
    let deleted: Vec<Uuid> = item_deletions.iter().map(|d| d.item).collect();
    let referenced: Vec<Uuid> = snapshot
        .aliases
        .iter()
        .map(|a| a.source.as_str())
        .chain(snapshot.menu_links.iter().map(|l| l.path.as_str()))
        .filter_map(item_of_path)
        .collect();

    // Deleted items are locked for the delete; on any stage, as the delete
    // is by id, but only those on the target are Live items.
    let mut rows = sqlx::query(AssertSqlSafe(format!(
        "SELECT id, item_group_id, changed, title, stage_id, current_revision_id FROM item \
         WHERE id = ANY($1) ORDER BY id{}",
        for_update(lock)
    )))
    .bind(&deleted)
    .fetch_all(&mut **tx)
    .await
    .context("failed to load the deleted items")?;
    // Now that those are locked, what goes with them.
    hosted::load(tx, snapshot, &deleted, item_deletions, lock).await?;
    // A deletion recorded against a Live revision (B432) is checked by the
    // item's current revision, read here under the delete's lock.
    let based: BTreeSet<Uuid> = snapshot
        .deletions
        .iter()
        .filter_map(|d| match d {
            Deletion::Item {
                id, base: Some(_), ..
            } => Some(*id),
            _ => None,
        })
        .collect();
    let deleted_current: Vec<LiveCurrent> = rows
        .iter()
        .filter(|r| r.get::<Uuid, _>("stage_id") == target)
        .filter(|r| based.contains(&r.get::<Uuid, _>("id")))
        .map(|r| LiveCurrent {
            item: r.get("id"),
            revision: r.get("current_revision_id"),
        })
        .collect();
    // Referenced Live items may not be deleted under the publish.
    rows.extend(
        sqlx::query(AssertSqlSafe(format!(
            "SELECT id, item_group_id, changed, title, stage_id FROM item \
             WHERE id = ANY($1) AND stage_id = $2 ORDER BY id{}",
            for_key_share(lock)
        )))
        .bind(&referenced)
        .bind(target)
        .fetch_all(&mut **tx)
        .await
        .context("failed to load the referenced items")?,
    );
    // Live items the stage has pending revisions of: their current revision
    // decides the live modified check, and they are locked against an edit
    // until the publish commits, so a Live edit cannot land between the plan
    // (and a reviewed publish's fingerprint) and the commit unseen: one in
    // flight is waited for and then read.
    let revised: Vec<Uuid> = snapshot.revisions.iter().map(|r| r.item).collect();
    let current_rows = sqlx::query(AssertSqlSafe(format!(
        "SELECT id, item_group_id, changed, title, stage_id, current_revision_id FROM item \
         WHERE id = ANY($1) AND stage_id = $2 ORDER BY id{}",
        for_share(lock)
    )))
    .bind(&revised)
    .bind(target)
    .fetch_all(&mut **tx)
    .await
    .context("failed to load the Live items of pending revisions")?;
    snapshot.live.current = current_rows
        .iter()
        .map(|r| LiveCurrent {
            item: r.get("id"),
            revision: r.get("current_revision_id"),
        })
        .collect();
    let mut have: BTreeSet<Uuid> = snapshot.live.current.iter().map(|c| c.item).collect();
    for current in deleted_current {
        if have.insert(current.item) {
            snapshot.live.current.push(current);
        }
    }
    rows.extend(current_rows);
    let mut seen = BTreeSet::new();
    snapshot.live.items = rows
        .iter()
        .filter(|r| r.get::<Uuid, _>("stage_id") == target)
        .filter(|r| seen.insert(r.get::<Uuid, _>("id")))
        .map(|r| LiveItem {
            id: r.get("id"),
            group: r.get("item_group_id"),
            changed: r.get("changed"),
            title: r.get("title"),
        })
        .collect();

    // What deleting those items removes on Live.
    // Every path form `item_of_path` reads as a deleted item.
    let sources: Vec<String> = deleted.iter().flat_map(|id| item_paths(*id)).collect();
    let rows = sqlx::query(AssertSqlSafe(format!(
        "SELECT id, alias, source, tenant_id FROM url_alias WHERE stage_id = $1 AND source = ANY($2) \
         ORDER BY id{}",
        for_update(lock)
    )))
    .bind(target)
    .bind(&sources)
    .fetch_all(&mut **tx)
    .await
    .context("failed to load the Live aliases of deleted items")?;
    snapshot.live.aliases = rows
        .iter()
        .map(|r| LiveAlias {
            id: r.get("id"),
            alias: r.get("alias"),
            source: r.get("source"),
            tenant: Some(r.get("tenant_id")),
        })
        .collect();

    let mut paths = sources.clone();
    paths.extend(snapshot.live.aliases.iter().map(|a| a.alias.clone()));
    paths.extend(
        snapshot
            .aliases
            .iter()
            .filter(|a| item_of_path(&a.source).is_some_and(|id| deleted.contains(&id)))
            .map(|a| a.alias.clone()),
    );
    let among = Among {
        stage: Some(target),
        lock,
        ..Default::default()
    };
    let deleted: Vec<Uuid> = deleted.to_vec();
    let mut links = if deleted.is_empty() {
        Vec::new()
    } else {
        leading_to(tx, &deleted, &paths, among).await?
    };
    links.sort_unstable_by_key(|link| link.id);
    snapshot.live.menu_links = links
        .into_iter()
        .map(|link| LiveMenuLink {
            id: link.id,
            path: link.path,
            tenant: Some(link.tenant_id),
            page: link.page,
        })
        .collect();

    // The Live rows of based alias and menu link deletions (B432), locked
    // for the delete: their version decides the live modified check.
    let based_rows = |entity: &str| -> Vec<Uuid> {
        snapshot
            .deletions
            .iter()
            .filter_map(|d| match d {
                Deletion::UrlAlias { id, base: Some(_) } if entity == "url_alias" => Some(*id),
                Deletion::MenuLink { id, base: Some(_) } if entity == "menu_link" => Some(*id),
                _ => None,
            })
            .collect()
    };
    snapshot.live.rows.clear();
    for (entity, sql) in [
        ("url_alias", crate::stage::undo::LIVE_ALIAS_VERSIONS),
        ("menu_link", crate::stage::undo::LIVE_LINK_VERSIONS),
    ] {
        let ids = based_rows(entity);
        if ids.is_empty() {
            continue;
        }
        if lock && entity == "menu_link" {
            sqlx::query(crate::stage::undo::LOCK_LINKS_AND_WORDS)
                .bind(&ids)
                .execute(&mut **tx)
                .await
                .context("failed to lock the links of based deletions and their words")?;
        }
        let rows = sqlx::query(AssertSqlSafe(format!(
            "{sql} ORDER BY t.id{}",
            for_update(lock)
        )))
        .bind(target)
        .bind(&ids)
        .fetch_all(&mut **tx)
        .await
        .context("failed to load the Live rows of based deletions")?;
        snapshot
            .live
            .rows
            .extend(rows.iter().map(|r| crate::stage::plan::LiveRow {
                entity_type: entity.to_string(),
                id: r.get("id"),
                version: r.get("version"),
                label: r.get("label"),
                changed: r.get("changed"),
                item: r.get("item"),
                tenant: Some(r.get("tenant_id")),
            }));
    }

    let types: Vec<String> = snapshot
        .config
        .iter()
        .map(|c| c.entity_type.clone())
        .collect();
    let ids: Vec<String> = snapshot
        .config
        .iter()
        .map(|c| c.entity_id.clone())
        .collect();
    let rows = sqlx::query(AssertSqlSafe(revision_scoped(
        "SELECT cr.entity_type, cr.entity_id, MAX(cr.created) AS changed \
         FROM config_revision cr \
         JOIN config_stage_association live ON live.target_revision_id = cr.id \
              AND live.stage_id = $1/*REVISION*/ \
         JOIN unnest($2::text[], $3::text[]) AS staged(entity_type, entity_id) \
              ON staged.entity_type = cr.entity_type AND staged.entity_id = cr.entity_id \
         GROUP BY cr.entity_type, cr.entity_id ORDER BY cr.entity_type, cr.entity_id",
        Revision::Joined("cr.tenant_id"),
    )))
    .bind(target)
    .bind(&types)
    .bind(&ids)
    .fetch_all(&mut **tx)
    .await
    .context("failed to load the Live config revisions")?;
    snapshot.live.config = rows
        .iter()
        .map(|r| LiveConfig {
            entity_type: r.get("entity_type"),
            entity_id: r.get("entity_id"),
            changed: r.get("changed"),
        })
        .collect();
    Ok(())
}

/// What the other stages (neither the source, the target nor Live) hold of
/// the entities the stage touches.
async fn load_other_stages(
    tx: &mut Transaction<'_, Postgres>,
    snapshot: &mut PublishSnapshot,
    target: Uuid,
) -> Result<()> {
    let excluded = vec![snapshot.stage_id, target, LIVE_STAGE_ID];
    let mut groups: Vec<Uuid> = snapshot.items.iter().map(|i| i.group).collect();
    groups.extend(snapshot.live.items.iter().map(|i| i.group));
    groups.extend(snapshot.revisions.iter().map(|r| r.group));
    // A deletion takes the item's translations, so another stage's revision
    // of one of them is a change to the item it deletes.
    let deleted: Vec<Uuid> = snapshot
        .deletions
        .iter()
        .filter_map(|d| match d {
            Deletion::Item { id, .. } => Some(*id),
            _ => None,
        })
        .collect();

    let rows = sqlx::query(
        "SELECT DISTINCT p.stage_id, i.item_group_id FROM stage_item_revision p \
         JOIN item i ON i.id = p.item_id \
         WHERE i.item_group_id = ANY($1) AND p.stage_id <> ALL($2) \
         UNION \
         SELECT DISTINCT sd.stage_id, i.item_group_id FROM stage_deletion sd \
         JOIN item i ON i.id::text = sd.entity_id \
         WHERE sd.entity_type = 'item' AND i.item_group_id = ANY($1) AND sd.stage_id <> ALL($2) \
         UNION \
         SELECT DISTINCT p.stage_id, o.item_group_id FROM stage_item_revision p \
         JOIN item t ON t.id = p.item_id AND t.kind = 8 \
         JOIN item o ON o.id = t.host_id \
         WHERE t.host_id = ANY($3) AND p.stage_id <> ALL($2) \
         ORDER BY 1, 2",
    )
    .bind(&groups)
    .bind(&excluded)
    .bind(&deleted)
    .fetch_all(&mut **tx)
    .await
    .context("failed to load other stages' items")?;
    let mut touches: Vec<OtherStageTouch> = rows
        .iter()
        .map(|r| OtherStageTouch {
            stage_id: r.get("stage_id"),
            touch: OtherTouch::ItemGroup {
                group: r.get("item_group_id"),
            },
        })
        .collect();

    let aliases: Vec<String> = snapshot.aliases.iter().map(|a| a.alias.clone()).collect();
    let rows = sqlx::query(
        "SELECT DISTINCT stage_id, alias, language FROM url_alias \
         WHERE alias = ANY($1) AND stage_id <> ALL($2) \
           AND tenant_id = (SELECT tenant_id FROM category_tag WHERE id = $3) ORDER BY 1, 2, 3",
    )
    .bind(&aliases)
    .bind(&excluded)
    .bind(snapshot.stage_id)
    .fetch_all(&mut **tx)
    .await
    .context("failed to load other stages' aliases")?;
    touches.extend(rows.iter().map(|r| OtherStageTouch {
        stage_id: r.get("stage_id"),
        touch: OtherTouch::Alias {
            alias: r.get("alias"),
            language: r.get("language"),
        },
    }));

    let rows = sqlx::query(AssertSqlSafe(revision_scoped(
        "SELECT DISTINCT b.stage_id, b.entity_type, b.entity_id \
         FROM config_stage_association a \
         JOIN config_stage_association b \
              ON a.entity_type = b.entity_type AND a.entity_id = b.entity_id \
         JOIN category_tag own ON own.id = a.stage_id \
         JOIN category_tag other ON other.id = b.stage_id AND other.tenant_id = own.tenant_id \
         WHERE a.stage_id = $1 AND b.stage_id <> ALL($2)/*REVISION*/ ORDER BY 1, 2, 3",
        Revision::ById("b.target_revision_id"),
    )))
    .bind(snapshot.stage_id)
    .bind(&excluded)
    .fetch_all(&mut **tx)
    .await
    .context("failed to load other stages' config")?;
    touches.extend(rows.iter().map(|r| OtherStageTouch {
        stage_id: r.get("stage_id"),
        touch: OtherTouch::Config {
            entity_type: r.get("entity_type"),
            entity_id: r.get("entity_id"),
        },
    }));

    snapshot.other_stages = touches;
    Ok(())
}

/// What a publish wrote, for its result.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct PublishCounts {
    /// Items moved.
    pub items_published: i64,
    /// Items deleted.
    pub items_deleted: i64,
    /// Aliases and menu links moved.
    pub dependents_published: i64,
}

/// The items the search index queue must hear about: those moved and those
/// whose alias moves or is deleted (upserts), and those deleted (deletes);
/// and the deleted aliases the snapshot does not hold, whose sources must be
/// read before they go. One pass over the aliases and one over the steps.
fn search_index_items(
    snapshot: &PublishSnapshot,
    steps: &[PublishStep],
) -> (Vec<Uuid>, Vec<Uuid>, Vec<Uuid>) {
    let sources: HashMap<Uuid, &str> = snapshot
        .aliases
        .iter()
        .map(|a| (a.id, a.source.as_str()))
        .chain(
            snapshot
                .live
                .aliases
                .iter()
                .map(|a| (a.id, a.source.as_str())),
        )
        .collect();
    let mut upserts = BTreeSet::new();
    let mut deletes = BTreeSet::new();
    let mut unknown = Vec::new();
    for step in steps {
        match step {
            PublishStep::MoveItem { id } | PublishStep::PublishRevision { item: id, .. } => {
                upserts.insert(*id);
            }
            PublishStep::DeleteItem { id } => {
                deletes.insert(*id);
            }
            PublishStep::MoveAlias { id } | PublishStep::DeleteAlias { id } => {
                match sources.get(id) {
                    Some(source) => upserts.extend(item_of_path(source)),
                    None => unknown.push(*id),
                }
            }
            _ => {}
        }
    }
    (
        upserts.into_iter().collect(),
        deletes.into_iter().collect(),
        unknown,
    )
}

/// Carry out `steps` in order, moving onto `target`. Consecutive steps of one
/// kind run as one statement. The first failure names its phase; the caller
/// rolls back.
pub(crate) async fn execute_steps(
    tx: &mut Transaction<'_, Postgres>,
    snapshot: &PublishSnapshot,
    source: Uuid,
    target: Uuid,
    steps: &[PublishStep],
) -> std::result::Result<PublishCounts, (PublishPhase, anyhow::Error)> {
    // A record deletion of an alias the stage does not hold is not in the
    // snapshot; read its source now, before it goes, for the search index.
    let (mut upserts, deletes, unknown) = search_index_items(snapshot, steps);
    if !unknown.is_empty() {
        let sources: Vec<String> =
            sqlx::query_scalar("SELECT source FROM url_alias WHERE id = ANY($1)")
                .bind(&unknown)
                .fetch_all(&mut **tx)
                .await
                .context("failed to read deleted aliases' sources")
                .map_err(|e| (PublishPhase::Items, e))?;
        upserts.extend(sources.iter().filter_map(|s| item_of_path(s)));
    }
    crate::search::index_queue::enqueue_stage_publish(&mut *tx, &upserts, &deletes)
        .await
        .map_err(|e| (PublishPhase::Items, e))?;

    let now = chrono::Utc::now().timestamp();
    let mut counts = PublishCounts::default();
    let mut rest = steps;
    while let Some(first) = rest.first() {
        let run = rest
            .iter()
            .take_while(|s| std::mem::discriminant(*s) == std::mem::discriminant(first))
            .count();
        let (batch, tail) = rest.split_at(run);
        rest = tail;
        execute_batch(tx, source, target, now, batch, &mut counts)
            .await
            .map_err(|e| (first.phase(), e))?;
    }
    Ok(counts)
}

/// The ids of a batch of steps that each name one UUID.
fn ids(batch: &[PublishStep]) -> Vec<Uuid> {
    batch
        .iter()
        .filter_map(|s| match s {
            PublishStep::MoveItem { id }
            | PublishStep::PublishRevision { item: id, .. }
            | PublishStep::DeleteItem { id }
            | PublishStep::DeleteAlias { id }
            | PublishStep::DeleteMenuLink { id }
            | PublishStep::MoveAlias { id }
            | PublishStep::MoveMenuLink { id } => Some(*id),
            _ => None,
        })
        .collect()
}

/// Remove the stage's deletion records of `entity_type` for `ids`, whichever
/// form of each UUID the record was written in (the loader parsed it with
/// `Uuid::parse_str`): its last 32 hex digits are the UUID.
async fn clear_records(
    tx: &mut Transaction<'_, Postgres>,
    source: Uuid,
    entity_type: &str,
    ids: &[Uuid],
) -> Result<()> {
    let ids: Vec<String> = ids.iter().map(|id| id.simple().to_string()).collect();
    sqlx::query(
        "DELETE FROM stage_deletion WHERE stage_id = $1 AND entity_type = $2 \
         AND right(regexp_replace(lower(entity_id), '[^0-9a-f]', '', 'g'), 32) = ANY($3)",
    )
    .bind(source)
    .bind(entity_type)
    .bind(&ids)
    .execute(&mut **tx)
    .await
    .with_context(|| format!("failed to clear {entity_type} deletion records"))?;
    Ok(())
}

/// Lock the menus of the links a publish of `source` moves, deletes or leads
/// somewhere else, before any item row, as every writer of links does
/// (`content::menu_tree`): those on the stage, those it deletes, those to the items
/// it deletes, and those written with an address it moves or deletes.
async fn hold_menus(tx: &mut Transaction<'_, Postgres>, source: Uuid) -> Result<()> {
    let menus: Vec<(Uuid, Vec<String>)> = sqlx::query_as(
        "WITH recorded AS MATERIALIZED ( \
             SELECT entity_type, \
                    right(regexp_replace(lower(entity_id), '[^0-9a-f]', '', 'g'), 32) AS id \
             FROM stage_deletion \
             WHERE stage_id = $1 AND entity_type IN ('item', 'menu_link', 'url_alias')), \
         gone AS MATERIALIZED ( \
             SELECT entity_type, CASE WHEN length(id) = 32 THEN id::uuid END AS id FROM recorded), \
         addresses AS ( \
             SELECT a.tenant_id, a.alias FROM url_alias a WHERE a.stage_id = $1 \
             UNION SELECT a.tenant_id, a.alias FROM url_alias a \
             WHERE a.id IN (SELECT id FROM gone WHERE entity_type = 'url_alias') \
             UNION SELECT a.tenant_id, a.alias FROM url_alias a \
             WHERE a.item_id IN (SELECT id FROM gone WHERE entity_type = 'item')), \
         links AS ( \
             SELECT id FROM item WHERE kind = 7 AND stage_id = $1 \
             UNION SELECT id FROM gone WHERE entity_type = 'menu_link' \
             UNION SELECT r.source_id FROM item_reference r \
             WHERE r.target_id IN (SELECT id FROM gone WHERE entity_type = 'item') \
               AND r.field = 'link' \
             UNION SELECT l.id FROM addresses a JOIN item l \
                 ON l.kind = 7 AND l.tenant_id = a.tenant_id \
                AND md5(COALESCE(l.fields->>'_path', l.fields->'link'->>'uri')) = md5(a.alias)) \
         SELECT l.tenant_id, array_agg(DISTINCT l.menu_name::text) FROM item l \
         WHERE l.kind = 7 AND l.id IN (SELECT id FROM links) \
         GROUP BY l.tenant_id ORDER BY l.tenant_id",
    )
    .bind(source)
    .fetch_all(&mut **tx)
    .await
    .context("failed to read the menus a publish changes")?;
    for (site, names) in &menus {
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        crate::models::menu_link_store::hold_menus(&mut *tx, *site, &names).await?;
    }
    Ok(())
}

/// Run one batch of steps of the same kind.
async fn execute_batch(
    tx: &mut Transaction<'_, Postgres>,
    source: Uuid,
    target: Uuid,
    now: i64,
    batch: &[PublishStep],
    counts: &mut PublishCounts,
) -> Result<()> {
    let Some(first) = batch.first() else {
        return Ok(());
    };
    let ids = ids(batch);
    // Live is every site's stage, so what is changed there by id names the site too.
    let site = crate::tenant_scope::write_tenant();
    match first {
        PublishStep::PublishConfig { .. } | PublishStep::PublishCategory { .. } => {
            bail!("config and categories are not stageable; the plan named {first:?}")
        }
        PublishStep::MoveItem { .. } => {
            let moved = sqlx::query(
                "UPDATE item SET stage_id = $1, changed = $2 WHERE id = ANY($3) AND stage_id = $4",
            )
            .bind(target)
            .bind(now)
            .bind(&ids)
            .bind(source)
            .execute(&mut **tx)
            .await
            .context("failed to move staged items to the target stage")?;
            debug!(rows = %moved.rows_affected(), "moved items");
            let translations = hosted::move_with(tx, &ids, source, target).await?;
            debug!(rows = %translations.len(), "moved translations");
            // Their unique claims and references, made in the stage, are the
            // target's now.
            crate::content::item_write::move_claims(tx, &ids, source, target).await?;
            crate::content::references::move_rows(tx, &ids, source, target).await?;
            // On Live now: listed under their tags, and counted.
            crate::aggregate::tag_index::refresh(tx, &ids).await?;
            counts.items_published += ids.len() as i64;
        }
        PublishStep::PublishRevision { .. } => {
            publish_revisions(tx, source, target, now, batch).await?;
            counts.items_published += ids.len() as i64;
        }
        PublishStep::DeleteItem { .. } => {
            // The same items the delete takes.
            let freed = crate::aggregate::release_of_site(tx, &ids, site).await?;
            let deleted: Vec<Uuid> = sqlx::query_scalar(
                "DELETE FROM item WHERE id = ANY($1) AND tenant_id = $2 RETURNING id",
            )
            .bind(&ids)
            .bind(site)
            .fetch_all(&mut **tx)
            .await
            .context("failed to delete staged items")?;
            crate::content::comment_kind::release_hosts(tx, &deleted).await?;
            freed.recount(tx).await?;
            debug!(rows = %deleted.len(), "deleted items");
            clear_records(tx, source, "item", &ids).await?;
            counts.items_deleted += ids.len() as i64;
        }
        PublishStep::DeleteAlias { .. } => {
            let deleted =
                sqlx::query("DELETE FROM url_alias WHERE id = ANY($1) AND tenant_id = $2")
                    .bind(&ids)
                    .bind(site)
                    .execute(&mut **tx)
                    .await
                    .context("failed to delete url aliases")?;
            debug!(rows = %deleted.rows_affected(), "deleted url_alias");
            clear_records(tx, source, "url_alias", &ids).await?;
        }
        PublishStep::DeleteMenuLink { .. } => {
            for id in &ids {
                MenuLink::delete_of_site_in(tx, *id, site).await?;
            }
            clear_records(tx, source, "menu_link", &ids).await?;
        }
        PublishStep::MoveAlias { .. } => {
            let moved = sqlx::query(
                "UPDATE url_alias SET stage_id = $1 WHERE id = ANY($2) AND stage_id = $3",
            )
            .bind(target)
            .bind(&ids)
            .bind(source)
            .execute(&mut **tx)
            .await
            .context("failed to move url aliases to the target stage")?;
            debug!(rows = %moved.rows_affected(), "moved url_alias");
            counts.dependents_published += moved.rows_affected() as i64;
        }
        PublishStep::MoveMenuLink { .. } => {
            let moved = MenuLink::move_to_stage_in(tx, &ids, target).await?;
            debug!(rows = %moved, "moved menu links");
            counts.dependents_published += moved as i64;
        }
        PublishStep::DiscardDeletion { .. } => {
            let (types, ids): (Vec<&str>, Vec<&str>) = batch
                .iter()
                .filter_map(|step| match step {
                    PublishStep::DiscardDeletion {
                        entity_type,
                        entity_id,
                    } => Some((entity_type.as_str(), entity_id.as_str())),
                    _ => None,
                })
                .unzip();
            sqlx::query(
                "DELETE FROM stage_deletion d USING unnest($2::text[], $3::text[]) \
                 AS r(entity_type, entity_id) \
                 WHERE d.stage_id = $1 AND d.entity_type = r.entity_type \
                 AND d.entity_id = r.entity_id",
            )
            .bind(source)
            .bind(&types)
            .bind(&ids)
            .execute(&mut **tx)
            .await
            .context("failed to discard deletion records")?;
        }
    }
    Ok(())
}

/// Make each pending revision in `batch` its item's current revision: the
/// item row's denormalized columns (title, status, fields) are set from the
/// revision, as an edit on Live sets them, and its file references are
/// rebuilt from those fields in the same transaction. Then the stage's
/// pointers go. The revisions themselves are not touched (they are
/// immutable); the one made current keeps its `stage_id`, the record of
/// where it was made. There is no other path that makes an existing revision
/// current (a moderation draft is published by a new revision), so this is
/// the one.
///
/// Each item's row side effects follow
/// ([`crate::content::item_write::apply_row_effects`], with the row as it
/// was, read first): the stage's unique claims become Live's, and a value
/// the published revision dropped is released unless another stage's
/// revision of the item still holds it. A publish never fails on uniqueness:
/// the stage claimed its values when it saved them. A status only a comment has
/// (2 or 3), which older revisions of other items may hold, is unpublished, as
/// it was read ([`crate::content::kind::status_of_item`]).
async fn publish_revisions(
    tx: &mut Transaction<'_, Postgres>,
    source: Uuid,
    target: Uuid,
    now: i64,
    batch: &[PublishStep],
) -> Result<()> {
    let (items, revisions): (Vec<Uuid>, Vec<Uuid>) = batch
        .iter()
        .filter_map(|s| match s {
            PublishStep::PublishRevision { item, revision } => Some((*item, *revision)),
            _ => None,
        })
        .unzip();
    // The rows as they are, for the side effects of what they become. Already
    // locked `FOR SHARE` by the snapshot; the update below takes them.
    let before: HashMap<Uuid, serde_json::Value> = sqlx::query_as::<_, (Uuid, serde_json::Value)>(
        "SELECT id, fields FROM item WHERE id = ANY($1) AND stage_id = $2",
    )
    .bind(&items)
    .bind(target)
    .fetch_all(&mut **tx)
    .await
    .context("failed to read the items the revisions replace")?
    .into_iter()
    .collect();
    let rows = sqlx::query(
        "UPDATE item i SET current_revision_id = r.id, title = r.title, \
         status = CASE WHEN i.kind <> 1 AND r.status IN (2, 3) THEN 0 ELSE r.status END, \
         fields = r.fields, changed = $1 \
         FROM unnest($2::uuid[], $3::uuid[]) AS s(item_id, revision_id) \
         JOIN item_revision r ON r.id = s.revision_id AND r.item_id = s.item_id \
         WHERE i.id = s.item_id AND i.stage_id = $4 AND i.tenant_id = $5 \
         RETURNING i.id, i.type, i.fields, i.tenant_id",
    )
    .bind(now)
    .bind(&items)
    .bind(&revisions)
    .bind(target)
    .bind(crate::tenant_scope::write_tenant())
    .fetch_all(&mut **tx)
    .await
    .context("failed to make pending revisions current")?;
    if rows.len() != items.len() {
        bail!(
            "{} of {} pending revisions found their Live item",
            rows.len(),
            items.len()
        );
    }
    // A file a published version holds has a media item, as after any save (the
    // save in the stage gave it one; an item deleted since may have been it); a
    // type's field definitions are read once for the batch, as each item's own site
    // has them.
    let mut definitions = HashMap::new();
    for row in &rows {
        let id: Uuid = row.get("id");
        let item_type: String = row.get("type");
        let fields: serde_json::Value = row.get("fields");
        let of = (row.get::<Uuid, _>("tenant_id"), item_type);
        if !definitions.contains_key(&of) {
            let loaded =
                crate::content::file_refs::load_field_definitions_on(tx, &of.1, of.0).await?;
            definitions.insert(of.clone(), loaded);
        }
        let refs = crate::content::file_refs::extract_file_references(&fields, &definitions[&of]);
        crate::content::media::adopt_files(
            tx,
            crate::content::item_write::ItemRow {
                id,
                item_type: &of.1,
                fields: &fields,
                menu: None,
            },
            &refs.ids,
            &refs.uris,
            None,
            None,
        )
        .await?;
    }
    // From now on these revisions are Live history, published now.
    sqlx::query(
        "INSERT INTO stage_published_revision (revision_id, item_id, published_at, publish_order) \
         SELECT revision_id, item_id, $2, $4 FROM unnest($1::uuid[], $3::uuid[]) AS s(item_id, revision_id) \
         ON CONFLICT (revision_id) DO NOTHING",
    )
    .bind(&items)
    .bind(now)
    .bind(&revisions)
    .bind(Uuid::now_v7())
    .execute(&mut **tx)
    .await
    .context("failed to record the published revisions")?;
    sqlx::query("DELETE FROM stage_item_revision WHERE stage_id = $1 AND item_id = ANY($2)")
        .bind(source)
        .bind(&items)
        .execute(&mut **tx)
        .await
        .context("failed to drop the published pending revisions")?;
    // The stage's references of these items are Live's now: the Live rows
    // follow the published values below.
    crate::content::references::drop_stage(tx, &items, source).await?;
    // After the pointers go: what the stage alone held, and Live no longer
    // does, is released.
    for row in &rows {
        let id: Uuid = row.get("id");
        let item_type: String = row.get("type");
        let fields: serde_json::Value = row.get("fields");
        crate::content::item_write::apply_row_effects(
            tx,
            before
                .get(&id)
                .map(|old| crate::content::item_write::ItemRow {
                    id,
                    item_type: &item_type,
                    fields: old,
                    menu: None,
                }),
            Some(crate::content::item_write::ItemRow {
                id,
                item_type: &item_type,
                fields: &fields,
                menu: None,
            }),
            crate::content::item_write::WriteStage::Row,
        )
        .await?;
    }
    debug!(rows = %rows.len(), "published pending revisions");
    Ok(())
}
