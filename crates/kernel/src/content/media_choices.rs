//! The media a form's `Media` fields offer, and which of an item's media its
//! visitors are not shown (BG15 part 10).
//!
//! A field's select lists what is chosen already, whatever its age or status,
//! then the newest [`NEWEST`] media items of the field's types the editor may
//! use ([`crate::access::media::may_use_sql`]). This is a first widget: BG15l
//! replaces it with the media picker, which can look through all of them.

use std::collections::HashMap;

use anyhow::{Context, Result};
use sqlx::AssertSqlSafe;
use trovato_sdk::types::FieldDefinition;
use uuid::Uuid;

use super::item_service::ItemService;
use crate::access::ViewerFacts;
use crate::content::kind::MEDIA_CODE;
use crate::content::media_field;
use crate::tap::UserContext;

/// How many media items a field's select offers beside those chosen.
pub const NEWEST: i64 = 50;

/// One media item a field's select lists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaChoice {
    /// The media item.
    pub id: Uuid,
    /// Its name; `None` for a chosen one the editor may not view, or that is
    /// gone: it is listed, so that a save keeps it, and named to nobody.
    pub name: Option<String>,
    /// Whether every reader of an item that uses it is shown it: published, on
    /// Live and in no group.
    pub shown: bool,
}

/// A media item with whether readers are shown it.
#[derive(sqlx::FromRow)]
struct Row {
    id: Uuid,
    title: String,
    shown: bool,
}

impl ItemService {
    /// What each `Media` field of `fields` offers `editor`, by field name: the
    /// media items `chosen` has for it, in order, then the newest [`NEWEST`]
    /// others.
    ///
    /// # Errors
    ///
    /// A statement's failure.
    pub async fn media_choices(
        &self,
        editor: &UserContext,
        fields: &[&FieldDefinition],
        chosen: &HashMap<String, Vec<Uuid>>,
    ) -> Result<HashMap<String, Vec<MediaChoice>>> {
        let mut choices = HashMap::new();
        let ids: Vec<Uuid> = chosen.values().flatten().copied().collect();
        let named = self.media_named(editor, &ids).await?;
        for field in fields {
            let ids = chosen.get(&field.field_name).cloned().unwrap_or_default();
            let newest = self
                .newest_media(editor, &media_field::allowed_types(field), &ids)
                .await?;
            let listed = ids
                .iter()
                .map(|id| {
                    named.get(id).cloned().unwrap_or(MediaChoice {
                        id: *id,
                        name: None,
                        shown: true,
                    })
                })
                .chain(newest)
                .collect();
            choices.insert(field.field_name.clone(), listed);
        }
        Ok(choices)
    }

    /// The media items among `ids` that `viewer` may view, by id.
    async fn media_named(
        &self,
        viewer: &UserContext,
        ids: &[Uuid],
    ) -> Result<HashMap<Uuid, MediaChoice>> {
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        // Constant SQL: every value is bound.
        let rows: Vec<Row> = sqlx::query_as(AssertSqlSafe(format!(
            "SELECT item.id, item.title, {shown} AS shown FROM item \
             WHERE item.id = ANY($1) AND item.kind = {MEDIA_CODE} AND item.tenant_id = $2",
            shown = crate::access::files::shown_to_readers("item"),
        )))
        .bind(ids)
        .bind(crate::tenant_scope::write_tenant())
        .fetch_all(&self.inner.pool)
        .await
        .context("failed to read the media a field holds")?;
        let items = crate::models::Item::find_by_ids(&self.inner.pool, ids).await?;
        let viewable: std::collections::HashSet<Uuid> = self
            .filter_viewable(items, viewer, "view")
            .await
            .into_iter()
            .map(|item| item.id)
            .collect();
        Ok(rows
            .into_iter()
            .filter(|row| viewable.contains(&row.id))
            .map(|row| (row.id, row.into()))
            .collect())
    }

    /// The newest [`NEWEST`] media items of `types` (every type when none) that
    /// `editor` may use, but for `chosen`.
    async fn newest_media(
        &self,
        editor: &UserContext,
        types: &[String],
        chosen: &[Uuid],
    ) -> Result<Vec<MediaChoice>> {
        // Constant SQL but for the media rule's own text; every value is bound.
        let rows: Vec<Row> = sqlx::query_as(AssertSqlSafe(format!(
            "SELECT item.id, item.title, {shown} AS shown FROM item \
             WHERE {may_use} AND item.tenant_id = $1 AND ($2::uuid IS NOT NULL) \
             AND (cardinality($3::text[]) = 0 OR item.type = ANY($3)) \
             AND item.id <> ALL($4) \
             ORDER BY item.created DESC, item.id DESC LIMIT {NEWEST}",
            shown = crate::access::files::shown_to_readers("item"),
            may_use = crate::access::media::may_use_sql(&ViewerFacts::of(editor), "$2"),
        )))
        .bind(crate::tenant_scope::write_tenant())
        .bind(editor.id)
        .bind(types)
        .bind(chosen)
        .fetch_all(&self.inner.pool)
        .await
        .context("failed to read the newest media")?;
        Ok(rows.into_iter().map(MediaChoice::from).collect())
    }

    /// The names of the media items `ids` that visitors are not shown, those
    /// `viewer` may view, in order.
    ///
    /// # Errors
    ///
    /// A statement's failure.
    pub async fn media_hidden_from_visitors(
        &self,
        viewer: &UserContext,
        ids: &[Uuid],
    ) -> Result<Vec<String>> {
        let named = self.media_named(viewer, ids).await?;
        Ok(ids
            .iter()
            .filter_map(|id| named.get(id))
            .filter(|choice| !choice.shown)
            .filter_map(|choice| choice.name.clone())
            .collect())
    }
}

impl From<Row> for MediaChoice {
    fn from(row: Row) -> Self {
        Self {
            id: row.id,
            name: Some(row.title),
            shown: row.shown,
        }
    }
}
