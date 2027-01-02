//! Items and their revisions, with the ids and dates the file gives.
//!
//! The statements here write what `Item::create_with_file_refs` and
//! `Item::update_with_file_refs` write, on the import's transaction instead
//! of one of their own, with the record's ids and dates instead of new ones.
//! The field checks are the ones `ItemService` runs on every create and
//! update, and the JSON API's (`docs/design/import.md`, "Validation").

use anyhow::{Context, Result};
use serde_json::Value;
use uuid::Uuid;

use super::record::{ItemRecord, RevisionRecord};
use super::{
    Outcome, Run, SiteTable, author_of, refuse_other_site, require_flag, require_id,
    require_language, require_order, require_user,
};
use crate::content::ItemService;
use crate::content::file_refs::{self, FileReferences};
use crate::content::item_write::{ItemRow, WriteStage, apply_row_effects};
use crate::content::media::{MediaTypeSettings, adopt_files, fill_metadata};
use crate::content::moderation::{self, ModerationWorkflow};
use crate::models::Item;
use crate::models::stage::LIVE_STAGE_ID;

const ITEM_COLUMNS: &str = "id, current_revision_id, type, title, author_id, status, created, \
     changed, promote, sticky, fields, stage_id, language, item_group_id, retention_days, \
     comment_mode, kind";

/// Check a comment mode as the item form does: `inherit` (or absent), `open`,
/// `closed` or `hidden`. `inherit` and absent both normalise to `None`, the
/// stored value that defers to the content type's own setting (B239).
fn check_comment_mode(value: Option<&str>) -> Result<Option<String>> {
    match value {
        None | Some("inherit") => Ok(None),
        Some(mode @ ("open" | "closed" | "hidden")) => Ok(Some(mode.to_string())),
        Some(other) => anyhow::bail!(
            "comment_mode must be 'inherit', 'open', 'closed' or 'hidden', not '{other}'"
        ),
    }
}

/// The stored item `id` of the run's site, locked for the rest of the
/// import. An id another site holds fails ([`refuse_other_site`]).
///
/// A translation is not found unless `translations`: whoever goes on to write one
/// holds its original first (`stage::hosted`), so it is not locked here.
async fn stored_item(run: &mut Run<'_>, id: Uuid, translations: bool) -> Result<Option<Item>> {
    let sql = format!(
        "SELECT {ITEM_COLUMNS} FROM item \
         WHERE id = $1 AND tenant_id = $2 AND ($3 OR kind <> 8) FOR UPDATE"
    );
    let stored = sqlx::query_as::<_, Item>(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .bind(run.tenant)
        .bind(translations)
        .fetch_optional(&mut *run.tx)
        .await
        .context("failed to look up the item")?;
    if stored.is_none() {
        refuse_other_site(run, SiteTable::Item, id).await?;
    }
    Ok(stored)
}

/// The kind of the run's site's item `id`, about to be deleted (`None` for no
/// such item), locking first, when it is a menu link, its menu: as every
/// writer of links does, before any item row (`content::menu_tree`). [`Item::delete_in`] locks the item's own
/// row. An id another site holds fails ([`refuse_other_site`]), its menu left
/// alone.
async fn stored_for_delete(run: &mut Run<'_>, id: Uuid) -> Result<Option<i16>> {
    let sql = format!(
        "WITH {} SELECT (SELECT kind FROM item WHERE id = $2 AND tenant_id = $1), \
         (SELECT count(*) FROM held)",
        crate::content::menu_tree::hold_menu_of_deleted_cte(Some("$1"))
    );
    let (stored, _): (Option<i16>, i64) = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(run.tenant)
        .bind(id)
        .fetch_one(&mut *run.tx)
        .await
        .context("failed to look up the item")?;
    if stored.is_none() {
        refuse_other_site(run, SiteTable::Item, id).await?;
    }
    Ok(stored)
}

/// Whether a revision `id` is stored, of any item.
async fn revision_exists(run: &mut Run<'_>, id: Uuid) -> Result<bool> {
    let found: Option<i32> = sqlx::query_scalar("SELECT 1 FROM item_revision WHERE id = $1")
        .bind(id)
        .fetch_optional(&mut *run.tx)
        .await
        .context("failed to look up a revision")?;
    Ok(found.is_some())
}

/// Check a title as the item forms do. A blank title is left to the type's
/// rules when they judge one (an `at_least_one` naming the title, or title
/// constraints), so an import refuses and allows what `ItemService` does.
async fn check_title(run: &Run<'_>, item_type: &str, title: &str) -> Result<()> {
    if title.trim().is_empty() {
        let judged = run
            .state
            .content_types()
            .rules_of(item_type)
            .await
            .is_ok_and(|rules| rules.judges_empty_title());
        if !judged {
            anyhow::bail!("title is required");
        }
    }
    if title.len() > crate::content::MAX_TITLE_LENGTH {
        anyhow::bail!(
            "title exceeds maximum length of {} characters",
            crate::content::MAX_TITLE_LENGTH
        );
    }
    Ok(())
}

/// Check `fields` against `item_type` as the forms, the JSON API and
/// `ItemService` check a write by an administrator, and return the file
/// references they hold, after putting `fields` in its canonical shape,
/// with the type's media settings when it is a media type, and the items its
/// changed `Link` fields name, checked once every record is stored
/// ([`verify_links`]).
/// `previous` is the stored fields on a change, and `titles` the title
/// written and the stored one, for the type's rules and title constraints.
async fn check_fields(
    run: &Run<'_>,
    item_type: &str,
    fields: &mut Value,
    previous: Option<&Value>,
    titles: crate::content::item_checks::Titles<'_>,
) -> Result<(
    FileReferences,
    Option<MediaTypeSettings>,
    Vec<crate::content::field_values::LinkTarget>,
)> {
    // From the database when the registry's copy has expired: an import runs
    // longer than the registry's time to live, and the cache alone answered
    // "does not exist" for a stored type from the moment its entry expired
    // until the background reload put it back (B451).
    let Some(content_type) = run.state.content_types().get_or_load(item_type).await? else {
        anyhow::bail!("content type '{item_type}' does not exist");
    };
    let Some(sent) = fields.as_object() else {
        anyhow::bail!("fields must be a JSON object");
    };
    let mut refused = crate::content::field_value::check_json_fields(
        &content_type.fields,
        sent,
        previous.and_then(Value::as_object),
        &run.formats,
    );
    refused.extend(crate::content::compound::validate_required_fields(
        sent,
        &content_type.fields,
    ));
    if !refused.is_empty() {
        anyhow::bail!("{}", refused.join(" "));
    }
    run.state
        .items()
        .check_imported_fields(item_type, fields, previous, titles)
        .await
}

/// The workflow that moderates items of `item_type`, `None` when nothing does.
/// Read on the import's own connection, once for each type.
async fn workflow_of(run: &mut Run<'_>, item_type: &str) -> Result<Option<ModerationWorkflow>> {
    if let Some(known) = run.workflows.get(item_type) {
        return Ok(known.clone());
    }
    let workflow = ItemService::load_workflow(&mut run.tx, item_type).await?;
    run.workflows
        .insert(item_type.to_string(), workflow.clone());
    Ok(workflow)
}

/// The error of a record its type's moderation workflow refuses.
fn refused(
    workflow: &ModerationWorkflow,
    item_type: &str,
    status: i16,
    refusal: &moderation::Refusal,
) -> anyhow::Error {
    anyhow::anyhow!(
        "the moderation workflow '{}' of type '{item_type}' has no transition this import may \
         use from '{}' to '{}' that leaves the item with status {status}",
        workflow.id,
        refusal.from,
        refusal.to
    )
}

/// The moderation state a record puts its item in, `None` when its type is
/// not moderated. `stored` is the item as it is now, `None` for a new one.
///
/// A stored item leaves the state it is in, and is not changed while a draft
/// waits beside its published version. A record that changes the type is
/// first a move in the workflow the item leaves.
async fn moderated_state(
    run: &mut Run<'_>,
    r: &ItemRecord,
    stored: Option<&Item>,
    status: i16,
) -> Result<Option<String>> {
    let mut left = None;
    if let Some(stored) = stored
        && let Some(workflow) = workflow_of(run, &stored.item_type).await?
    {
        let latest = stored.latest_unless_draft_waits(&mut run.tx).await?;
        let from = ItemService::moderation_state_of(&workflow, stored, latest.as_ref());
        let state = moderation::apply_record(&workflow, &from, stored.status, status, &run.mover)
            .map_err(|e| refused(&workflow, &stored.item_type, status, &e))?;
        left = Some((workflow.id, state));
    }
    if stored.is_some_and(|s| s.item_type == r.item_type) {
        return Ok(left.map(|(_, state)| state));
    }
    let Some(workflow) = workflow_of(run, &r.item_type).await? else {
        return Ok(None);
    };
    match left {
        // Another type of the same workflow: the item is where it was moved.
        Some((id, state)) if id == workflow.id => Ok(Some(state)),
        _ => moderation::apply_placement(&workflow, status, &run.mover)
            .map(Some)
            .map_err(|e| refused(&workflow, &r.item_type, status, &e)),
    }
}

/// Check that every item a record's `Link` or `Media` field names is one the
/// site has and the field takes, with
/// every record of the import stored: a record may name an item a later one
/// brings. One query for each batch of links.
///
/// # Errors
///
/// The line and field of the first link that names none.
pub(crate) async fn verify_links(
    run: &mut Run<'_>,
) -> std::result::Result<(), super::ImportFailed> {
    use crate::content::field_values::{InvalidFieldValues, named_items};

    let links = std::mem::take(&mut run.link_targets);
    for batch in links.chunks(1_000) {
        let ids: Vec<Uuid> = batch.iter().map(|(_, link)| link.item).collect();
        let failed = |line: usize, message: String| super::ImportFailed { line, message };
        let found = named_items(&mut run.tx, &ids)
            .await
            .map_err(|e| failed(batch[0].0, format!("{e:#}")))?;
        let refused = batch
            .iter()
            .find_map(|(line, link)| Some((line, link.problem(found.get(&link.item))?)));
        if let Some((line, problem)) = refused {
            let refusal = InvalidFieldValues(vec![problem]);
            return Err(failed(*line, refusal.to_string()));
        }
    }
    Ok(())
}

/// Import one `item` record: create it, change it with a new revision, or
/// find it as the record says and leave it.
pub(crate) async fn import_item(run: &mut Run<'_>, mut r: ItemRecord) -> Result<Outcome> {
    require_id(r.id, "id")?;
    check_title(run, &r.item_type, &r.title).await?;
    require_order(r.created, r.changed)?;
    let status = r.status.unwrap_or(1);
    require_flag(status, "status")?;
    let (default_promote, default_sticky) =
        run.state.items().publishing_defaults(&r.item_type).await;
    let promote = r.promote.unwrap_or(default_promote);
    let sticky = r.sticky.unwrap_or(default_sticky);
    require_flag(promote, "promote")?;
    require_flag(sticky, "sticky")?;
    r.author_id = author_of(run, r.author_id).await?;
    if let Some(author) = r.revision_author_id {
        r.revision_author_id = Some(author_of(run, author).await?);
    }
    require_user(run, r.author_id, "author_id").await?;
    let revision_author = r.revision_author_id.unwrap_or(r.author_id);
    if revision_author != r.author_id {
        require_user(run, revision_author, "revision_author_id").await?;
    }
    let language = r
        .language
        .clone()
        .unwrap_or_else(|| run.default_language.clone());
    require_language(run, &language).await?;
    let mut fields = r
        .fields
        .clone()
        .unwrap_or_else(|| Value::Object(Default::default()));
    let comment_mode = check_comment_mode(r.comment_mode.as_deref())?;

    let stored = stored_item(run, r.id, true).await?;
    // A record of another type than the stored item's changes its type. The
    // fields are the new type's: the stored ones belong to the old type, so
    // none is `previous`, and every value is judged afresh.
    let type_change = stored
        .as_ref()
        .map(|s| s.item_type.as_str())
        .filter(|from| *from != r.item_type);
    if stored
        .as_ref()
        .is_some_and(|s| s.kind == crate::content::kind::MENU_LINK_CODE)
    {
        anyhow::bail!(
            "item {} is a menu link, which an import does not change",
            r.id
        );
    }
    if stored
        .as_ref()
        .is_some_and(|s| s.kind == crate::content::kind::COMMENT_CODE)
    {
        anyhow::bail!(
            "item {} is a comment, which an import does not change",
            r.id
        );
    }
    if stored
        .as_ref()
        .is_some_and(|s| s.kind == crate::content::kind::TRANSLATION_CODE)
    {
        anyhow::bail!(
            "item {} is a translation, which a record of type 'translation' writes",
            r.id
        );
    }
    if stored
        .as_ref()
        .is_some_and(|s| s.kind == crate::content::kind::PROFILE_CODE)
    {
        anyhow::bail!(
            "item {} is an account's profile, which an import does not change",
            r.id
        );
    }
    // `check_fields` also puts the values in their canonical shape (a
    // Telephone's `e164`), as every other write path does, so the comparison
    // with the stored item below sees what would be written.
    let same_type = stored.as_ref().filter(|_| type_change.is_none());
    let (refs, media, links) = check_fields(
        run,
        &r.item_type,
        &mut fields,
        same_type.map(|s| &s.fields),
        crate::content::item_checks::Titles {
            input: &r.title,
            stored: same_type.map(|s| s.title.as_str()),
            status: Some(status),
            stored_status: same_type.map(|s| s.status),
        },
    )
    .await?;
    run.link_targets
        .extend(links.into_iter().map(|link| (run.line, link)));
    // A media item's source writes its metadata (and refuses a file of a
    // type it does not take, or a local address for a remote media), as
    // every other write of one does.
    if let Some(media) = &media {
        fill_metadata(
            &mut run.tx,
            Some(run.state.files().storage().as_ref()),
            media,
            &mut fields,
            same_type.map(|s| &s.fields),
        )
        .await?;
    }

    // A change to an existing item while a stage other than Live is the
    // default stage (the one an import puts new items on) is that stage's
    // pending revision of the item (B441), never a write to Live before the
    // stage publishes. Only a Live item has one; an item
    // of another stage is written on its own stage. A media item is Live
    // only (BG15 part 2a): it is written on Live whatever the default stage.
    // Read only for an existing item: a new one goes where the insert puts
    // it, which reads the default stage itself.
    let default_stage: Option<Uuid> = match &stored {
        Some(_) if media.is_none() => {
            sqlx::query_scalar("SELECT tag_id FROM stage_config WHERE is_default")
                .fetch_optional(&mut *run.tx)
                .await
                .context("failed to read the default stage")?
        }
        _ => None,
    };
    if let Some(stored) = &stored
        && let Some(stage) =
            default_stage.filter(|s| *s != LIVE_STAGE_ID && stored.stage_id == LIVE_STAGE_ID)
    {
        if type_change.is_some() {
            anyhow::bail!(
                "item {} would change type in stage {stage}; a stage's change to an item is a \
                 revision of it, and a revision cannot change the item's type",
                r.id
            );
        }
        return import_pending_revision(
            run,
            &r,
            stored,
            stage,
            status,
            &fields,
            revision_author,
            &refs,
        )
        .await;
    }

    if let Some(stored) = &stored
        && stored.title == r.title
        && stored.author_id == r.author_id
        && stored.status == status
        && stored.promote == promote
        && stored.sticky == sticky
        && stored.created == r.created
        && stored.changed == r.changed
        && stored.language == language
        && stored.fields == fields
        && stored.comment_mode == comment_mode
        && type_change.is_none()
    {
        return Ok(Outcome::Unchanged);
    }

    // A change is a new current revision, dated `changed`: dated before the
    // one it follows, it would not be the latest, and the revision list and
    // content moderation read the latest as the newest.
    if let Some(stored) = &stored
        && r.changed < stored.changed
    {
        anyhow::bail!(
            "item {} was last changed at {}, and the record's changed ({}) is earlier: a \
             change cannot be dated before the current revision",
            r.id,
            stored.changed,
            r.changed
        );
    }

    let state = moderated_state(run, &r, stored.as_ref(), status).await?;

    // The revision this write adds. A stored one is never rewritten
    // (revisions are immutable), so a given id must be a new one.
    let revision_id = match r.revision_id {
        Some(id) => {
            require_id(id, "revision_id")?;
            if revision_exists(run, id).await? {
                anyhow::bail!(
                    "revision {id} is already stored; a changed item needs a new \
                     revision_id, or none"
                );
            }
            id
        }
        None => Uuid::now_v7(),
    };

    if stored.is_none() {
        // A new item is its own logical item (`item_group_id` is its id), so
        // its id must not already name another item's group: the two rows
        // would be one logical item, and a stage publish could put both on
        // Live. Config import gave items groups of their own before it wrote
        // each item's id, and those groups are still stored.
        let names_a_group: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM item WHERE item_group_id = $1)")
                .bind(r.id)
                .fetch_one(&mut *run.tx)
                .await
                .context("failed to check the item id against stored groups")?;
        if names_a_group {
            anyhow::bail!(
                "item {} is the logical item (item_group_id) of another stored item; a new \
                 item needs an id of its own",
                r.id
            );
        }
        // As `Item::create_with_file_refs`: the item without a current
        // revision, its revision, then the item pointing at it. No stage
        // named: the default one, or Live if none is marked; Live for a media
        // item, which is Live only.
        sqlx::query(
            "INSERT INTO item (id, current_revision_id, type, title, author_id, status, created, \
             changed, promote, sticky, fields, stage_id, language, item_group_id, tenant_id) \
             VALUES ($1, NULL, $2, $3, $4, $5, $6, $7, $8, $9, $10, \
             CASE WHEN $14 THEN $11 \
                  ELSE COALESCE((SELECT tag_id FROM stage_config WHERE is_default), $11) END, \
             $12, $1, $13)",
        )
        .bind(r.id)
        .bind(&r.item_type)
        .bind(&r.title)
        .bind(r.author_id)
        .bind(status)
        .bind(r.created)
        .bind(r.changed)
        .bind(promote)
        .bind(sticky)
        .bind(&fields)
        .bind(LIVE_STAGE_ID)
        .bind(&language)
        .bind(run.tenant)
        .bind(media.is_some())
        .execute(&mut *run.tx)
        .await
        .context("failed to insert the item")?;
        // A group starts with counts of its own, as `GroupService` gives it.
        sqlx::query(
            "INSERT INTO group_stats (group_id, member_count, content_count, last_activity) \
             SELECT $1, 0, 0, $2 FROM group_type t \
             WHERE t.machine_name = $3 AND t.tenant_id IS NOT DISTINCT FROM $4 \
             FOR KEY SHARE OF t ON CONFLICT DO NOTHING",
        )
        .bind(r.id)
        .bind(r.created)
        .bind(&r.item_type)
        .bind(crate::group::rules::owner_of(run.tenant))
        .execute(&mut *run.tx)
        .await
        .context("failed to start the group's counts")?;
    }

    let log_default;
    sqlx::query(
        "INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, log, \
         tenant_id, moderation_state, retention_days) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, \
                 (SELECT retention_days FROM item WHERE id = $2))",
    )
    .bind(revision_id)
    .bind(r.id)
    .bind(revision_author)
    .bind(&r.title)
    .bind(status)
    .bind(&fields)
    .bind(r.changed)
    .bind(match (&r.log, type_change) {
        (Some(log), _) => Some(log.as_str()),
        (None, Some(from)) => {
            log_default = format!("Type changed from {from} to {}", r.item_type);
            Some(log_default.as_str())
        }
        (None, None) => stored.is_none().then_some("Initial revision"),
    })
    .bind(run.tenant)
    .bind(&state)
    .execute(&mut *run.tx)
    .await
    .context("failed to insert the revision")?;

    if let Some(from) = type_change {
        run.state
            .items()
            .change_type_in(&mut run.tx, r.id, from, &r.item_type)
            .await?;
    }

    sqlx::query(
        "UPDATE item SET current_revision_id = $2, title = $3, author_id = $4, status = $5, \
         promote = $6, sticky = $7, created = $8, changed = $9, language = $10, fields = $11, \
         comment_mode = $12 \
         WHERE id = $1",
    )
    .bind(r.id)
    .bind(revision_id)
    .bind(&r.title)
    .bind(r.author_id)
    .bind(status)
    .bind(promote)
    .bind(sticky)
    .bind(r.created)
    .bind(r.changed)
    .bind(&language)
    .bind(&fields)
    .bind(&comment_mode)
    .execute(&mut *run.tx)
    .await
    .context("failed to update the item")?;

    // Every file the item uses gets a media item that owns it
    // (BG15 part 2a), before the row's side effects index that usage.
    adopt_files(
        &mut run.tx,
        ItemRow {
            id: r.id,
            item_type: &r.item_type,
            fields: &fields,
            menu: None,
        },
        &refs.ids,
        &refs.uris,
        Some(run.state.files().storage().as_ref()),
        media.as_ref(),
    )
    .await?;
    // The row's side effects (its unique claims): a value another item
    // holds refuses the record, and the import rolls back. A type change
    // releases what the old type's fields claimed.
    apply_row_effects(
        &mut run.tx,
        stored.as_ref().map(|s| ItemRow {
            id: s.id,
            item_type: &s.item_type,
            fields: &s.fields,
            menu: None,
        }),
        Some(ItemRow {
            id: r.id,
            item_type: &r.item_type,
            fields: &fields,
            menu: None,
        }),
        WriteStage::Row,
    )
    .await?;

    Ok(if stored.is_none() {
        Outcome::Created
    } else {
        Outcome::Updated
    })
}

/// A record's change to `stored` as `stage`'s pending revision of it: a
/// revision made in the stage (title, status and fields, dated `changed`,
/// with the record's revision id when it gives one), and the stage's pointer
/// set to it, its base the item's current revision on the stage's first
/// change. The item row is Live's and stay as they
/// are. Unchanged when the stage's pending revision already says the same.
/// The revision's unique values are claimed for the stage, after the files
/// it uses (`refs`) get a media item each.
#[allow(clippy::too_many_arguments)] // One record's write; a struct would only rename them.
async fn import_pending_revision(
    run: &mut Run<'_>,
    r: &ItemRecord,
    stored: &Item,
    stage: Uuid,
    status: i16,
    fields: &Value,
    revision_author: Uuid,
    refs: &file_refs::FileReferences,
) -> Result<Outcome> {
    let pending: Option<(String, i16, Value, Option<String>)> = sqlx::query_as(
        "SELECT rv.title, rv.status, rv.fields, rv.moderation_state FROM stage_item_revision p \
         JOIN item_revision rv ON rv.id = p.revision_id \
         WHERE p.stage_id = $1 AND p.item_id = $2 FOR UPDATE OF p",
    )
    .bind(stage)
    .bind(stored.id)
    .fetch_optional(&mut *run.tx)
    .await
    .context("failed to read the stage's pending revision")?;
    let current = match pending {
        Some(pending) => pending,
        None => (
            stored.title.clone(),
            stored.status,
            stored.fields.clone(),
            Item::revision_state(&mut *run.tx, stored.current_revision_id).await?,
        ),
    };
    if current.0 == r.title && current.1 == status && &current.2 == fields {
        return Ok(Outcome::Unchanged);
    }
    let state = match workflow_of(run, &stored.item_type).await? {
        Some(workflow) => {
            let from = workflow.state_of(current.3.as_deref(), current.1);
            let moved = moderation::apply_record(&workflow, &from, current.1, status, &run.mover)
                .map_err(|e| refused(&workflow, &stored.item_type, status, &e))?;
            Some(moved)
        }
        None => None,
    };
    let revision_id = match r.revision_id {
        Some(id) => {
            require_id(id, "revision_id")?;
            if revision_exists(run, id).await? {
                anyhow::bail!(
                    "revision {id} is already stored; a changed item needs a new \
                     revision_id, or none"
                );
            }
            id
        }
        None => Uuid::now_v7(),
    };
    sqlx::query(
        "INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, log, \
         tenant_id, stage_id, moderation_state, retention_days) \
         SELECT $1, $2, $3, $4, $5, $6, $7, $8, tenant_id, $9, $10, retention_days \
         FROM item WHERE id = $2",
    )
    .bind(revision_id)
    .bind(stored.id)
    .bind(revision_author)
    .bind(&r.title)
    .bind(status)
    .bind(fields)
    .bind(r.changed)
    .bind(r.log.as_deref())
    .bind(stage)
    .bind(&state)
    .execute(&mut *run.tx)
    .await
    .context("failed to insert the stage's revision")?;
    Item::point_stage_at(
        &mut run.tx,
        stage,
        stored.id,
        revision_id,
        stored.current_revision_id,
        revision_author,
        r.changed,
    )
    .await?;
    adopt_files(
        &mut run.tx,
        ItemRow {
            id: stored.id,
            item_type: &stored.item_type,
            fields,
            menu: None,
        },
        &refs.ids,
        &refs.uris,
        Some(run.state.files().storage().as_ref()),
        None,
    )
    .await?;
    apply_row_effects(
        &mut run.tx,
        Some(ItemRow {
            id: stored.id,
            item_type: &stored.item_type,
            fields: &current.2,
            menu: None,
        }),
        Some(ItemRow {
            id: stored.id,
            item_type: &stored.item_type,
            fields,
            menu: None,
        }),
        WriteStage::Pending(stage),
    )
    .await?;
    Ok(Outcome::Updated)
}

/// Import one `delete` record naming an item: remove it, with its revisions,
/// comments, aliases, menu links and queued embed jobs, through
/// [`Item::delete_in`], the same path `ItemService::delete` (the admin
/// delete button) takes, inside the import's own transaction instead of its
/// own. The search entry drops the same way too: the database trigger that
/// queues it fires on the `DELETE FROM item` either path runs. An id that is
/// not a stored item is unchanged, so a rerun is idempotent.
pub(crate) async fn delete_item(run: &mut Run<'_>, id: Uuid) -> Result<Outcome> {
    require_id(id, "id")?;
    let Some(kind) = stored_for_delete(run, id).await? else {
        return Ok(Outcome::Unchanged);
    };
    // It would delete the words for good, which only a person does.
    if kind == crate::content::kind::TRANSLATION_CODE {
        anyhow::bail!(
            "item {id} is a translation: a delete of kind 'translation' takes it off the site and \
             keeps its words"
        );
    }
    if kind == crate::content::kind::PROFILE_CODE {
        anyhow::bail!("item {id} is an account's profile, which is deleted with the account");
    }
    // The outline plugin keeps no tap for a deleted item: a page in an outline
    // is taken out of it first, its children going to its parent.
    super::book::forget_item(run, id).await?;
    Item::delete_in(&mut run.tx, id).await?;
    Ok(Outcome::Deleted)
}

/// A stored revision, as a record would describe it.
#[derive(Debug, PartialEq, sqlx::FromRow)]
struct StoredRevision {
    item_id: Uuid,
    author_id: Uuid,
    title: String,
    status: i16,
    fields: Value,
    created: i64,
    log: Option<String>,
    source_revision_id: Option<Uuid>,
}

/// Import one `revision` record: a past revision of an item, or of a
/// translation ([`super::translation::import_past`]), written once and never
/// rewritten.
pub(crate) async fn import_revision(run: &mut Run<'_>, mut r: RevisionRecord) -> Result<Outcome> {
    require_id(r.id, "id")?;
    let status = r.status.unwrap_or(1);
    require_flag(status, "status")?;
    let mut fields = r
        .fields
        .clone()
        .unwrap_or_else(|| Value::Object(Default::default()));

    let wanted = StoredRevision {
        item_id: r.item_id,
        author_id: r.author_id,
        title: r.title.clone(),
        status,
        fields: fields.clone(),
        created: r.created,
        log: r.log.clone(),
        source_revision_id: r.source_revision_id,
    };
    let stored: Option<StoredRevision> = sqlx::query_as(
        "SELECT item_id, author_id, title, status, fields, created, log, source_revision_id \
         FROM item_revision WHERE id = $1 AND tenant_id = $2",
    )
    .bind(r.id)
    .bind(run.tenant)
    .fetch_optional(&mut *run.tx)
    .await
    .context("failed to look up the revision")?;
    if stored.is_none() {
        refuse_other_site(run, SiteTable::Revision, r.id).await?;
    }
    if let Some(stored) = stored {
        if stored == wanted {
            return Ok(Outcome::Unchanged);
        }
        // A translation stores less than a record may say.
        if let Some(outcome) = super::translation::import_past(run, &r).await? {
            return Ok(outcome);
        }
        anyhow::bail!(
            "revision {} is stored with other content, and revisions are never \
             rewritten; give the changed revision a new id",
            r.id
        );
    }

    let Some(item) = stored_item(run, r.item_id, false).await? else {
        if let Some(outcome) = super::translation::import_past(run, &r).await? {
            return Ok(outcome);
        }
        anyhow::bail!(
            "item {} does not exist (stored, or on an earlier line)",
            r.item_id
        );
    };
    if r.source_revision_id.is_some() {
        anyhow::bail!(
            "source_revision_id says what a translation's words were made from, and item {} is \
             no translation",
            r.item_id
        );
    }
    check_title(run, &item.item_type, &r.title).await?;
    let current: Option<i64> =
        sqlx::query_scalar("SELECT created FROM item_revision WHERE id = $1")
            .bind(item.current_revision_id)
            .fetch_optional(&mut *run.tx)
            .await
            .context("failed to look up the item's current revision")?;
    if let Some(current) = current
        && r.created > current
    {
        anyhow::bail!(
            "a past revision cannot be newer ({}) than the item's current revision ({current})",
            r.created
        );
    }
    r.author_id = author_of(run, r.author_id).await?;
    require_user(run, r.author_id, "author_id").await?;
    // A past revision's file references are not the item's: only the
    // current revision's are recorded, as a form save records them.
    check_fields(
        run,
        &item.item_type,
        &mut fields,
        None,
        crate::content::item_checks::Titles {
            input: &r.title,
            stored: None,
            // A past revision is history, not what the item shows: a rule's
            // condition on the status does not judge it.
            status: None,
            stored_status: None,
        },
    )
    .await?;

    sqlx::query(
        "INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, log, \
         tenant_id) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
    )
    .bind(r.id)
    .bind(r.item_id)
    .bind(r.author_id)
    .bind(&r.title)
    .bind(status)
    .bind(&fields)
    .bind(r.created)
    .bind(&r.log)
    .bind(run.tenant)
    .execute(&mut *run.tx)
    .await
    .context("failed to insert the revision")?;
    Ok(Outcome::Created)
}
