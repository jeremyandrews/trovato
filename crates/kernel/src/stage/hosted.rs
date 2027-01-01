//! What a stage carries with an item: its translations (BG167).
//!
//! A translation is an item of its own (kind `translation`), on its original,
//! which its `host_id` names. It is always on its original's stage and site,
//! so whatever moves, publishes, deletes or puts back an item does it to the
//! translations in the same transaction, and nothing stages one alone here:
//! they are reviewed, published, discarded and undone inside their original's
//! entry.
//!
//! # Lock order
//!
//! An original before its translations, always, and translations by id. Whoever
//! holds an original `FOR UPDATE` may lock its translations; nobody asks for an
//! original while holding one of its translations, and a save of a translation
//! locks that row alone. Whoever locks items by a list or a condition orders
//! them `kind = 8, id`, or takes the translations in a transaction of their
//! own, as a rebuild does ([`in_lock_order`]); an order by id alone can take a
//! translation first and then wait for whoever deletes its original, who waits
//! for the translation.
//!
//! A reference locks too: writing an `item_reference` row takes its target
//! `FOR KEY SHARE`. A translation that comes to refer to its own original does
//! so while its own row is held, so a writer of translations locks the
//! original first.
//!
//! No translation of an item held so can be added either: its
//! insert takes the original `FOR SHARE` (the `item_translation_of` trigger).
//! So a second statement that reads the translations of an item already locked
//! reads all of them.

use std::collections::BTreeSet;

use anyhow::{Context, Result};
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, PgConnection, Row};
use uuid::Uuid;

use super::plan::{HostedTranslation, PublishSnapshot};
use super::undo::RestoreTarget;

/// A stage's record of the deletion of an item, as far as the item's
/// translations are concerned.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ItemDeletion {
    /// The item.
    pub item: Uuid,
    /// When it was recorded.
    pub deleted_at: i64,
    /// Whether it names the Live revision it was recorded against.
    pub based: bool,
    /// The translations the item had then ([`versions`]), when the record
    /// knows (`stage_deletion.base_version`).
    pub translations: Option<String>,
}

impl ItemDeletion {
    /// Whether the translation `id`, now at `revision` and last changed at
    /// `changed`, was added or changed after the deletion was recorded, so that
    /// deleting the item would lose what the record does not know of.
    ///
    /// By versions when the record lists them. A record that knows the item's
    /// revision and not its translations is from before translations were
    /// items: any translation counts. One that knows neither is decided by
    /// time, as the item is.
    pub(crate) fn precedes(&self, id: Uuid, revision: Option<Uuid>, changed: i64) -> bool {
        match (&self.translations, self.based) {
            (Some(known), _) => {
                let version = version(id, revision);
                !known.split(' ').any(|v| v == version)
            }
            (None, true) => true,
            (None, false) => changed >= self.deleted_at,
        }
    }
}

/// One translation's version: its id and its current revision's.
fn version(id: Uuid, revision: Option<Uuid>) -> String {
    match revision {
        Some(revision) => format!("{id}:{revision}"),
        None => format!("{id}:"),
    }
}

/// The versions of a set of translations as one text, in one order: what an
/// undo's record of an item's deletion keeps. Empty for an item with none.
pub(crate) fn versions(translations: impl IntoIterator<Item = (Uuid, Option<Uuid>)>) -> String {
    translations
        .into_iter()
        .map(|(id, revision)| version(id, revision))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Add the translations of `originals` to `snapshot`, one statement however
/// many there are, locked `FOR UPDATE` with `lock` (the originals are locked
/// already). `deletions` are the stage's deletions of any of them, which say
/// which translations changed since.
pub(crate) async fn load(
    conn: &mut PgConnection,
    snapshot: &mut PublishSnapshot,
    originals: &[Uuid],
    deletions: &[ItemDeletion],
    lock: bool,
) -> Result<()> {
    if originals.is_empty() {
        return Ok(());
    }
    // The only text spliced is a constant lock clause.
    let rows = sqlx::query(AssertSqlSafe(format!(
        "SELECT id, host_id, language, title, current_revision_id, changed FROM item \
         WHERE kind = 8 AND host_id = ANY($1) ORDER BY id{}",
        if lock { " FOR UPDATE" } else { "" }
    )))
    .bind(originals)
    .fetch_all(conn)
    .await
    .context("failed to load the items' translations")?;
    for r in &rows {
        let (id, original): (Uuid, Uuid) = (r.get("id"), r.get("host_id"));
        let (revision, changed): (Option<Uuid>, i64) =
            (r.get("current_revision_id"), r.get("changed"));
        // An item both on the stage and deleted by it is read for each.
        snapshot.translations.retain(|t| t.id != id);
        snapshot.translations.push(HostedTranslation {
            original,
            id,
            language: r.get("language"),
            title: r.get("title"),
            revision,
            changed,
            since_deletion: deletions
                .iter()
                .any(|d| d.item == original && d.precedes(id, revision, changed)),
        });
    }
    Ok(())
}

/// Move the translations of `originals` from stage `from` to stage `to`, with
/// their unique claims and references, in one statement each. The originals
/// are locked, and move in the same transaction: the database refuses the
/// commit otherwise. When the words last changed is left as it is: a move
/// changes none of them. Returns the translations moved.
pub(crate) async fn move_with(
    conn: &mut PgConnection,
    originals: &[Uuid],
    from: Uuid,
    to: Uuid,
) -> Result<Vec<Uuid>> {
    let moved: Vec<Uuid> = sqlx::query_scalar(
        "UPDATE item SET stage_id = $1 WHERE kind = 8 AND host_id = ANY($2) AND stage_id = $3 \
         RETURNING id",
    )
    .bind(to)
    .bind(originals)
    .bind(from)
    .fetch_all(&mut *conn)
    .await
    .context("failed to move the items' translations")?;
    if !moved.is_empty() {
        crate::content::item_write::move_claims(conn, &moved, from, to).await?;
        crate::content::references::move_rows(conn, &moved, from, to).await?;
    }
    Ok(moved)
}

/// A page of items, each with whether it is a translation, as the two lists a
/// rebuild writes one after the other, a transaction for each: the originals
/// and everything else, then the translations. So it never holds both, and
/// nobody waits for it in a circle, whatever they hold.
pub(crate) fn in_lock_order(page: &[(Uuid, bool)]) -> impl Iterator<Item = Vec<Uuid>> {
    let of = |translation: bool| -> Vec<Uuid> {
        page.iter()
            .filter(|(_, is)| *is == translation)
            .map(|(id, _)| *id)
            .collect()
    };
    [of(false), of(true)]
        .into_iter()
        .filter(|ids| !ids.is_empty())
}

/// Lock the originals of the translations among `ids`, before `ids` themselves
/// are locked by a caller that may come to lock more items after them.
pub(crate) async fn lock_originals_of(conn: &mut PgConnection, ids: &[Uuid]) -> Result<()> {
    sqlx::query(
        "SELECT 1 FROM item WHERE id IN \
         (SELECT host_id FROM item WHERE id = ANY($1) AND kind = 8) ORDER BY id FOR UPDATE",
    )
    .bind(ids)
    .execute(conn)
    .await
    .context("failed to lock the translations' originals")?;
    Ok(())
}

/// The translations of item `original`, each with its current version, by id;
/// locked `FOR UPDATE` with `lock`.
pub(crate) async fn of(
    conn: &mut PgConnection,
    original: Uuid,
    lock: bool,
) -> Result<Vec<(Uuid, Option<Uuid>)>> {
    // The only text spliced is a constant lock clause.
    sqlx::query_as(AssertSqlSafe(format!(
        "SELECT id, current_revision_id FROM item WHERE kind = 8 AND host_id = $1 ORDER BY id{}",
        if lock { " FOR UPDATE" } else { "" }
    )))
    .bind(original)
    .fetch_all(conn)
    .await
    .context("failed to find the item's translations")
}

/// What an undo keeps of the translations of the items `originals`, which are about
/// to be deleted: each one's whole row, every version of it and the record of
/// which of them a stage published. One statement.
pub(crate) async fn keep(conn: &mut PgConnection, originals: &[Uuid]) -> Result<Vec<Value>> {
    sqlx::query_scalar(
        "SELECT jsonb_build_object( \
             'row', to_jsonb(t), \
             'revisions', COALESCE((SELECT jsonb_agg(to_jsonb(r) ORDER BY r.created, r.id) \
                                    FROM item_revision r WHERE r.item_id = t.id), '[]'), \
             'published', COALESCE((SELECT jsonb_agg(to_jsonb(p) ORDER BY p.revision_id) \
                                    FROM stage_published_revision p WHERE p.item_id = t.id), '[]')) \
         FROM item t WHERE t.kind = 8 AND t.host_id = ANY($1) ORDER BY t.host_id, t.language",
    )
    .bind(originals)
    .fetch_all(conn)
    .await
    .context("failed to keep the deleted item's translations")
}

/// A member of a kept translation's row.
fn at<'a>(kept: &'a Value, field: &str) -> Option<&'a str> {
    kept.get("row")?.get(field)?.as_str()
}

/// A uuid of a kept translation's row.
fn uuid_at(kept: &Value, field: &str) -> Option<Uuid> {
    at(kept, field).and_then(|s| Uuid::parse_str(s).ok())
}

/// Every element of the list `field` of each of `kept`.
fn all<'a>(kept: &'a [Value], field: &'a str) -> impl Iterator<Item = (&'a Value, &'a Value)> {
    kept.iter().flat_map(move |one| {
        one.get(field)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(move |value| (one, value))
    })
}

/// The translations an undo's record of a deleted item keeps as rows, as the
/// records did before translations were items; those of a language that
/// `kept` has as an item left out.
pub(crate) fn rows_of_an_older_record(before: &Value, kept: &[Value]) -> Vec<Value> {
    let rows = before.get("translations").and_then(Value::as_array);
    rows.into_iter()
        .flatten()
        .filter(|row| {
            let language = row.get("language").and_then(Value::as_str);
            !kept.iter().any(|k| at(k, "language") == language)
        })
        .cloned()
        .collect()
}

/// Make items of `rows` ([`rows_of_an_older_record`]) beside their original
/// `item`, which is there already, by the function that moved the table's
/// (`translation_into_item`): the original's stage and site, one version, and
/// the files and references the words hold.
pub(crate) async fn restore_rows(
    conn: &mut PgConnection,
    item: Uuid,
    item_type: &str,
    rows: &[Value],
) -> Result<()> {
    if rows.is_empty() {
        return Ok(());
    }
    let definitions =
        crate::content::file_refs::load_item_field_definitions(conn, item, item_type).await?;
    let mut ids = Vec::new();
    for row in rows {
        let made: (Uuid, Value) = sqlx::query_as(
            "WITH made AS MATERIALIZED ( \
                 SELECT translation_into_item($1, r.language, r.title, r.fields, r.created, \
                        r.changed, COALESCE(r.machine_draft, FALSE), $3) AS id \
                 FROM jsonb_to_record($2) AS r(language TEXT, title TEXT, fields JSONB, \
                      created BIGINT, changed BIGINT, machine_draft BOOLEAN)) \
             SELECT id, COALESCE($2 -> 'fields', '{}') FROM made",
        )
        .bind(item)
        .bind(row)
        .bind(chrono::Utc::now().timestamp())
        .fetch_one(&mut *conn)
        .await
        .context("failed to put a deleted item's translation back")?;
        let (id, fields) = made;
        let refs = crate::content::file_refs::extract_file_references(&fields, &definitions);
        if !refs.ids.is_empty() || !refs.named.is_empty() {
            let row = crate::content::item_write::ItemRow {
                id,
                item_type,
                fields: &fields,
                menu: None,
            };
            crate::content::media::adopt_files(conn, row, &refs.ids, &refs.named, None, None)
                .await?;
        }
        ids.push(id);
    }
    crate::content::references::rewrite(conn, &ids, false, false).await
}

/// Refuse to put back `kept` when a row of one is there again, or when the site
/// no longer has the language one is written in: the words would have nowhere
/// to go, and none are left out without a word. `rows` are the translations an
/// older record keeps as rows. Nothing is written before it.
pub(crate) async fn refuse_unless_restorable(
    conn: &mut PgConnection,
    title: &str,
    kept: &[Value],
    rows: &[Value],
) -> Result<()> {
    if kept.is_empty() && rows.is_empty() {
        return Ok(());
    }
    let ids: Vec<Uuid> = kept.iter().filter_map(|k| uuid_at(k, "id")).collect();
    let taken: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM item WHERE id = ANY($1))")
        .bind(&ids)
        .fetch_one(&mut *conn)
        .await
        .context("failed to look for the deleted translations")?;
    if taken {
        return Err(super::undo::refused(format!(
            "A translation of the deleted item \u{201c}{title}\u{201d} exists again, so this \
             publish cannot be undone. Nothing was changed."
        )));
    }
    let row_language = |row| Value::get(row, "language").and_then(Value::as_str);
    let languages: Vec<&str> = kept
        .iter()
        .filter_map(|k| at(k, "language"))
        .chain(rows.iter().filter_map(row_language))
        .collect();
    let gone: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT w.id FROM unnest($1::text[]) AS w(id) \
         WHERE NOT EXISTS (SELECT 1 FROM language l WHERE l.id = w.id) ORDER BY w.id",
    )
    .bind(&languages)
    .fetch_all(&mut *conn)
    .await
    .context("failed to look for the translations' languages")?;
    if !gone.is_empty() {
        return Err(super::undo::refused(format!(
            "The deleted item \u{201c}{title}\u{201d} has a translation into a language that has \
             been removed since ({}), so this publish cannot be undone. Add the language again, \
             then undo the publish. Nothing was changed.",
            gone.join(", ")
        )));
    }
    Ok(())
}

/// Put `kept` back on `target`'s stage, beside their original, which is there
/// already: the rows, every version that is not past its keeping
/// ([`super::undo::kept_versions`]), and the record of the published ones, with their own ids. A few
/// statements, however many translations and versions there are.
///
/// `original_type` is the original's type: a translation's fields are its
/// original's, so its files and references are read by them. A translation has
/// no address and claims no unique value.
pub(crate) async fn restore(
    conn: &mut PgConnection,
    target: &RestoreTarget,
    original_type: &str,
    kept: &[Value],
) -> Result<()> {
    if kept.is_empty() {
        return Ok(());
    }
    let rows: Vec<Value> = kept
        .iter()
        .filter_map(|k| k.get("row"))
        .map(|row| {
            let mut row = row.clone();
            if let Some(object) = row.as_object_mut() {
                object.insert("stage_id".to_string(), json!(target.stage_id));
                // Its versions are not there yet.
                object.insert("current_revision_id".to_string(), Value::Null);
            }
            row
        })
        .collect();
    sqlx::query(
        "INSERT INTO item SELECT r.* FROM jsonb_array_elements($1) AS kept(row), \
         jsonb_populate_record(NULL::item, kept.row) r",
    )
    .bind(Value::Array(rows))
    .execute(&mut *conn)
    .await
    .context("failed to put a deleted item's translations back")?;

    let revisions: Vec<Value> = kept
        .iter()
        .flat_map(|one| {
            super::undo::kept_versions(one, uuid_at(one, "current_revision_id"), target.now)
        })
        .cloned()
        .collect();
    sqlx::query(
        "INSERT INTO item_revision SELECT r.* FROM jsonb_array_elements($1) AS kept(row), \
         jsonb_populate_record(NULL::item_revision, kept.row) r",
    )
    .bind(Value::Array(revisions))
    .execute(&mut *conn)
    .await
    .context("failed to put the translations' versions back")?;
    let (ids, current): (Vec<Uuid>, Vec<Uuid>) = kept
        .iter()
        .filter_map(|k| Some((uuid_at(k, "id")?, uuid_at(k, "current_revision_id")?)))
        .unzip();
    sqlx::query(
        "UPDATE item i SET current_revision_id = c.revision \
         FROM unnest($1::uuid[], $2::uuid[]) AS c(id, revision) WHERE i.id = c.id",
    )
    .bind(&ids)
    .bind(&current)
    .execute(&mut *conn)
    .await
    .context("failed to restore the translations' current versions")?;

    let published: Vec<Value> = all(kept, "published").map(|(_, p)| p.clone()).collect();
    if !published.is_empty() {
        sqlx::query(
            "INSERT INTO stage_published_revision SELECT r.* \
             FROM jsonb_array_elements($1) AS kept(row), \
             jsonb_populate_record(NULL::stage_published_revision, kept.row) r \
             ON CONFLICT DO NOTHING",
        )
        .bind(Value::Array(published))
        .execute(&mut *conn)
        .await
        .context("failed to put the translations' publish history back")?;
    }

    // Their files have their media items again, and their references are
    // written, as for the original, whose site they are of.
    let definitions = match kept.iter().find_map(|k| uuid_at(k, "id")) {
        Some(first) => {
            crate::content::file_refs::load_item_field_definitions(conn, first, original_type)
                .await?
        }
        None => return Ok(()),
    };
    let nothing = json!({});
    for one in kept {
        let Some(id) = uuid_at(one, "id") else {
            continue;
        };
        let fields = one
            .get("row")
            .and_then(|r| r.get("fields"))
            .unwrap_or(&nothing);
        let refs = crate::content::file_refs::extract_file_references(fields, &definitions);
        if refs.ids.is_empty() && refs.named.is_empty() {
            continue;
        }
        crate::content::media::adopt_files(
            conn,
            crate::content::item_write::ItemRow {
                id,
                item_type: original_type,
                fields,
                menu: None,
            },
            &refs.ids,
            &refs.named,
            None,
            None,
        )
        .await?;
    }
    let ids: Vec<Uuid> = kept.iter().filter_map(|k| uuid_at(k, "id")).collect();
    crate::content::references::rewrite(conn, &ids, false, false).await
}

/// Take account `user` out of the translations an undo keeps: `replacement` is
/// their author, of the row and of each version, where `user` was. The words
/// stay: they are of an item that is somebody else's.
pub(crate) fn scrub_user(kept: &mut Value, user: &str, replacement: Uuid) {
    let scrub = |value: &mut Value| {
        if let Some(object) = value.as_object_mut()
            && object.get("author_id").and_then(Value::as_str) == Some(user)
        {
            object.insert("author_id".to_string(), json!(replacement));
        }
    };
    for one in kept.as_array_mut().into_iter().flatten() {
        if let Some(row) = one.get_mut("row") {
            scrub(row);
        }
        for revision in one
            .get_mut("revisions")
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            scrub(revision);
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn id(n: u128) -> Uuid {
        Uuid::from_u128(n)
    }

    #[test]
    fn versions_are_one_text_in_one_order() {
        let (a, b) = ((id(1), Some(id(10))), (id(2), None));
        assert_eq!(versions([a, b]), versions([b, a]));
        assert_eq!(versions([a, b]), format!("{}:{} {}:", id(1), id(10), id(2)));
        assert_eq!(versions([]), "");
    }

    #[test]
    fn a_deletion_that_lists_the_translations_knows_which_changed() {
        let deletion = ItemDeletion {
            item: id(9),
            deleted_at: 100,
            based: true,
            translations: Some(versions([(id(1), Some(id(10))), (id(2), None)])),
        };
        // As they were, whatever the times say.
        assert!(!deletion.precedes(id(1), Some(id(10)), 500));
        assert!(!deletion.precedes(id(2), None, 500));
        // Another version, and one that was not there.
        assert!(deletion.precedes(id(1), Some(id(11)), 1));
        assert!(deletion.precedes(id(2), Some(id(12)), 1));
        assert!(deletion.precedes(id(3), Some(id(13)), 1));
        // The item had none: any is new.
        let none = ItemDeletion {
            translations: Some(String::new()),
            ..deletion
        };
        assert!(none.precedes(id(1), Some(id(10)), 1));
    }

    #[test]
    fn a_deletion_that_does_not_list_them_is_careful_or_goes_by_time() {
        let old = ItemDeletion {
            item: id(9),
            deleted_at: 100,
            based: true,
            translations: None,
        };
        assert!(old.precedes(id(1), Some(id(10)), 1));
        let by_time = ItemDeletion {
            based: false,
            ..old
        };
        assert!(!by_time.precedes(id(1), Some(id(10)), 99));
        assert!(by_time.precedes(id(1), Some(id(10)), 100));
    }

    #[test]
    fn an_erased_translator_leaves_the_words() {
        let (user, other) = (id(7), id(8));
        let mut kept = json!([{
            "row": { "author_id": user, "title": "Ciao" },
            "revisions": [{ "author_id": user, "title": "Ciao" }, { "author_id": other }],
        }]);
        scrub_user(&mut kept, &user.to_string(), Uuid::nil());
        assert!(!kept.to_string().contains(&user.to_string()), "{kept}");
        assert_eq!(kept[0]["row"]["title"], "Ciao");
        assert_eq!(kept[0]["revisions"][0]["title"], "Ciao");
        assert_eq!(kept[0]["revisions"][1]["author_id"], json!(other));
    }
}
