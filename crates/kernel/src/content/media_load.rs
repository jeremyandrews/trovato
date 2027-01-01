//! The media a page shows, read at once (BG15 part 10).
//!
//! A page names media items through its `Media` fields: an item page's own, and
//! those of every row of a gather page. All of them are read by one statement
//! ([`ItemService::media_for_rows`]), however many fields and rows there are:
//! each media item with its current file, the one its type's source field names
//! in the version the reader sees. The file is never looked for by
//! `file_managed.media_id`, which the earlier files of a replaced source have
//! too, so there is one row for each media item whatever its history.
//!
//! What is shown is what `/files/{path}` serves for that use
//! ([`crate::access::files`]): a viewer who sees every media item, or whose own
//! it is, sees it; anyone else sees a media item that is published, on Live and
//! in no group, on an item they may view that uses it. A media item an editor
//! unpublished is therefore on no visitor's page, even when another page has
//! its file attached, and so publicly served.

use std::collections::{HashMap, HashSet};

use anyhow::{Context, Result};
use serde_json::{Value, json};
use sqlx::AssertSqlSafe;
use trovato_sdk::types::FieldDefinition;
use uuid::Uuid;

use super::item_service::ItemService;
use super::translation;
use crate::access::ViewerFacts;
use crate::content::kind::{MEDIA_CODE, TRANSLATION_CODE};
use crate::models::stage::LIVE_STAGE_ID;
use crate::tap::UserContext;

/// The field of the video and audio types holding what is said, in words.
const TRANSCRIPT: &str = "transcript";

/// The media a page has read, and the stages it reads them from: what lets the
/// parts of one page share its one read ([`Self::read`]).
#[derive(Debug, Clone, Default)]
pub(crate) struct PageMedia {
    /// The stages the page reads, none for Live alone.
    pub stages: Vec<Uuid>,
    /// The language its media are read in, `None` for their own words.
    pub language: Option<String>,
    /// Every media item looked for so far, those the viewer may not see too: a
    /// part of the page that names one again does not look again.
    asked: HashSet<Uuid>,
}

impl PageMedia {
    /// A page reading `stages`, in `language` where translations are shown
    /// ([`crate::routes::gather::query_language`]).
    pub fn on(stages: &[Uuid], language: Option<String>) -> Self {
        Self {
            stages: stages.to_vec(),
            language,
            asked: HashSet::new(),
        }
    }

    /// Take `ids` as looked for already: a gather's row had its media read.
    pub fn mark(&mut self, ids: impl IntoIterator<Item = Uuid>) {
        self.asked.extend(ids);
    }

    /// Read those of `ids` not looked for yet that `viewer` may see on `rows`
    /// ([`ItemService::media_for_rows`]) into `files`, by media item id. A
    /// failure is logged and reads nothing, so the page is drawn without them.
    pub async fn read(
        &mut self,
        state: &crate::state::AppState,
        viewer: &UserContext,
        ids: impl IntoIterator<Item = Uuid>,
        rows: &[Uuid],
        files: &mut HashMap<Uuid, Value>,
    ) {
        let ids: Vec<Uuid> = ids
            .into_iter()
            .filter(|id| self.asked.insert(*id))
            .collect();
        if ids.is_empty() {
            return;
        }
        let storage = state.files().storage();
        match state
            .items()
            .media_for_rows(
                &ids,
                rows,
                &self.stages,
                viewer,
                self.language.as_deref(),
                |uri| storage.public_url(uri),
            )
            .await
        {
            Ok(media) => files.extend(media),
            Err(e) => tracing::warn!(error = %e, "failed to read a page's media"),
        }
    }
}

/// One media item, as [`ItemService::media_for_rows`] reads it.
#[derive(Debug, sqlx::FromRow)]
struct MediaRow {
    id: Uuid,
    title: String,
    item_type: String,
    /// The media source of its type (`content::media::SOURCES`).
    source: Option<String>,
    /// Its type's source field, by machine name.
    source_field: Option<String>,
    /// What its source field holds.
    held: Option<Value>,
    alt: Option<String>,
    transcript: Option<Value>,
    file_id: Option<Uuid>,
    uri: Option<String>,
    filename: Option<String>,
    filemime: Option<String>,
    filesize: Option<i64>,
    width: Option<i32>,
    height: Option<i32>,
    /// The title and the words of its translation into the page's language.
    #[sqlx(default)]
    words_title: Option<String>,
    #[sqlx(default)]
    words: Option<Value>,
}

impl MediaRow {
    /// Put its translation over it: its name, its alternative text and its
    /// transcript.
    fn translate(&mut self, definitions: &[FieldDefinition]) {
        if let Some(title) = self.words_title.take() {
            translation::overlay_title(&mut self.title, &title);
        }
        if let Some(words) = self.words.take() {
            crate::content::media::overlay_alt(&mut self.alt, &words, definitions);
            let mut said = json!({});
            translation::overlay_words(&mut said, &words, definitions);
            if let Some(transcript) = said.get_mut(TRANSCRIPT).filter(|t| !t.is_null()) {
                self.transcript = Some(transcript.take());
            }
        }
    }

    /// The media item as a look and a template read it, `None` when it has
    /// nothing to show: its file is gone, or it has no address.
    ///
    /// The shape of a file ([`ItemService::servable_files_by_id`]), so what
    /// draws a file draws a media item: `{id, url, path, filename, mime, size,
    /// alt, width, height}`, with `id` the media item's. Beside them `file_id`,
    /// `name` (its title), `type`, `source` and `transcript`, the stored text of
    /// one. A remote media item has its address as `url` and no file.
    fn entry(self, public_url: &impl Fn(&str) -> String) -> Option<Value> {
        let source = self.source.as_deref().unwrap_or_default();
        let (url, path) = match &self.uri {
            Some(uri) => (public_url(uri), crate::file::address::key_of(uri)),
            None => {
                let address = self.held.as_ref()?.get("uri")?.as_str()?;
                if !crate::content::field_value::is_valid_link_uri(address) {
                    return None;
                }
                (address.to_string(), None)
            }
        };
        Some(json!({
            "id": self.id,
            "file_id": self.file_id,
            "url": url,
            "path": path,
            "filename": self.filename,
            "mime": self.filemime,
            "size": self.filesize,
            "alt": self.alt,
            "width": self.width,
            "height": self.height,
            "name": self.title,
            "type": self.item_type,
            "source": source,
            "transcript": self.transcript,
        }))
    }
}

/// The media statement: `$1` the media items, `$2` the items that show them,
/// `$3` the site, `$4` whether the viewer sees every media item, `$5` the
/// viewer when they are a signed in person, `$6` whether they administer files,
/// which opens a media item that has a file and no other, as the file route
/// serves it to them. `staged` when the reader reads
/// stages, which `$7` then holds: a media item is read as its open revision
/// there, when it has one. A use counts on the stage the file waits on, else on
/// the stage of the item that has it, as the file route counts it: an item's
/// version in a stage does not open a Live file. `translated` when the page is
/// in a language with translations, the last parameter: the published words of
/// each media item in it are read beside it. Constant SQL.
fn media_sql(staged: bool, translated: bool) -> String {
    let live = LIVE_STAGE_ID;
    let (version, title, status, fields, file_stage) = if staged {
        (
            format!(
                " LEFT JOIN LATERAL (SELECT r.title, r.status, r.fields \
                 FROM stage_item_revision p JOIN item_revision r ON r.id = p.revision_id \
                 WHERE p.item_id = i.id AND p.stage_id = ANY($7) AND i.stage_id = '{live}' \
                 ORDER BY r.created DESC, r.id DESC LIMIT 1) v ON TRUE"
            ),
            "COALESCE(v.title, i.title)",
            "COALESCE(v.status, i.status)",
            "COALESCE(v.fields, i.fields)",
            " OR f.media_stage_id = ANY($7)",
        )
    } else {
        (String::new(), "i.title", "i.status", "i.fields", "")
    };
    let (words, translation) = if translated {
        let language = if staged { "$8" } else { "$7" };
        (
            ", w.title AS words_title, w.fields AS words",
            format!(
                " LEFT JOIN item_translation w ON w.item_id = m.id AND w.language = {language}"
            ),
        )
    } else {
        ("", String::new())
    };
    format!(
        "SELECT m.id, m.title, m.item_type, m.source, m.source_field, m.held, {alt} AS alt, \
         NULLIF(m.fields -> '{TRANSCRIPT}', 'null'::jsonb) AS transcript, \
         f.id AS file_id, f.uri, f.filename, f.filemime, f.filesize, f.width, f.height{words} \
         FROM (SELECT i.id, i.tenant_id, i.author_id, i.stage_id, i.type AS item_type, \
                 {title} AS title, {status} AS status, {fields} AS fields, \
                 t.settings #>> '{{media,source}}' AS source, \
                 t.settings #>> '{{media,source_field}}' AS source_field, \
                 {fields} -> (t.settings #>> '{{media,source_field}}') AS held \
               FROM item i LEFT JOIN LATERAL item_type_of(i.tenant_id, i.type) t ON TRUE{version} \
               WHERE i.id = ANY($1) AND i.kind = {MEDIA_CODE} AND i.tenant_id = $3) m \
         LEFT JOIN file_managed f ON f.id = (CASE \
               WHEN {named} ~ '^[0-9a-f]{{32}}$' THEN {named}::uuid END) \
           AND f.tenant_id = m.tenant_id AND (f.media_stage_id IS NULL{file_stage}){translation} \
         WHERE $4 OR ($6 AND f.id IS NOT NULL) OR m.author_id = $5 OR ({shown} AND EXISTS ( \
               SELECT 1 FROM item_reference r JOIN item s ON s.id = r.source_id \
               WHERE r.target_id = m.id AND (r.source_id = ANY($2) \
                 OR (s.kind = {TRANSLATION_CODE} AND s.status = 1 AND s.host_id = ANY($2) \
                     AND EXISTS (SELECT 1 FROM item o WHERE o.id = s.host_id \
                         AND translation_shows(o.type, o.tenant_id, r.field)))) \
               AND r.tenant_id = m.tenant_id AND s.tenant_id = m.tenant_id \
               AND r.stage_id = COALESCE(f.media_stage_id, s.stage_id) AND {by_value}))",
        alt = crate::content::media::alt_sql("m"),
        named = crate::access::files::uuid_text("COALESCE(m.held ->> 0, m.held #>> '{}')"),
        shown = crate::access::files::shown_to_readers("m"),
        by_value = crate::content::references::not_by_link("s", "r"),
    )
}

impl ItemService {
    /// The media items `ids` name that `viewer` may see on the items `rows`,
    /// each as `MediaRow::entry` gives it, by its id. `rows` are items the
    /// caller already decided the viewer may view; `stages` the stages the
    /// request reads, Live among them or not. With a `language`, each has the
    /// name, the alternative text and the transcript of its published
    /// translation. One statement, and none when `ids` is empty.
    ///
    /// An id that names no media item of the site, or one the viewer may not
    /// see here, is left out. Every id asked for tags the page, those left out
    /// too, so a page held by a cache is purged when one is published,
    /// unpublished or changed.
    ///
    /// # Errors
    ///
    /// The statement's failure.
    pub async fn media_for_rows(
        &self,
        ids: &[Uuid],
        rows: &[Uuid],
        stages: &[Uuid],
        viewer: &UserContext,
        language: Option<&str>,
        public_url: impl Fn(&str) -> String,
    ) -> Result<HashMap<Uuid, Value>> {
        let ids: Vec<Uuid> = {
            let mut seen = HashSet::new();
            ids.iter().copied().filter(|id| seen.insert(*id)).collect()
        };
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        for id in &ids {
            crate::edge_cache::tags::record_item(*id);
        }
        let facts = ViewerFacts::of(viewer);
        let stages: Vec<Uuid> = stages
            .iter()
            .copied()
            .filter(|stage| *stage != LIVE_STAGE_ID)
            .collect();
        // Constant SQL ([`media_sql`]): every value is bound.
        let sql = media_sql(!stages.is_empty(), language.is_some());
        let query = sqlx::query_as::<_, MediaRow>(AssertSqlSafe(sql))
            .bind(&ids)
            .bind(rows)
            .bind(crate::tenant_scope::write_tenant())
            .bind(crate::access::media::sees_all_media(&facts))
            .bind(facts.signed_in_person().then_some(viewer.id))
            .bind(crate::file::administers_files(viewer));
        let query = if stages.is_empty() {
            query
        } else {
            query.bind(stages)
        };
        let query = match language {
            Some(language) => query.bind(language),
            None => query,
        };
        let mut found = query
            .fetch_all(&self.inner.pool)
            .await
            .context("failed to read the media a page shows")?;
        for row in &mut found {
            row.translate(&self.field_definitions(&row.item_type));
        }
        self.drop_hidden_fields(&mut found, viewer).await;
        Ok(found
            .into_iter()
            .filter_map(|row| Some((row.id, row.entry(&public_url)?)))
            .collect())
    }

    /// Take from `media` what its own fields hold that `viewer` may not see: a
    /// media item whose source field is hidden is left out, and one whose
    /// alternative text or transcript is, has none.
    async fn drop_hidden_fields(&self, media: &mut Vec<MediaRow>, viewer: &UserContext) {
        use crate::content::media::ALT_FIELDS;
        let asked: Vec<(Uuid, String, Vec<String>)> = media
            .iter()
            .map(|m| {
                let alt = ALT_FIELDS.iter().filter(|_| m.alt.is_some()).copied();
                let transcript = m.transcript.is_some().then_some(TRANSCRIPT);
                let names = m.source_field.as_deref().into_iter().chain(alt);
                let names = names.chain(transcript).map(str::to_string).collect();
                (m.id, m.item_type.clone(), names)
            })
            .collect();
        if asked.is_empty() {
            return;
        }
        let decisions = self
            .field_access_decisions_page(viewer, &asked, "view", &Default::default())
            .await;
        let mut decisions = decisions.into_iter();
        media.retain_mut(|row| {
            let decided = decisions.next().unwrap_or_default();
            let hidden = |name: &str| decided.get(name) == Some(&false);
            if ALT_FIELDS.iter().any(|name| hidden(name)) {
                row.alt = None;
            }
            if hidden(TRANSCRIPT) {
                row.transcript = None;
            }
            !row.source_field.as_deref().is_some_and(hidden)
        });
    }
}

#[cfg(test)]
// Test code: an unwrap or expect that fails is the failure report.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn row(held: Value) -> MediaRow {
        MediaRow {
            id: Uuid::nil(),
            title: "Talk".into(),
            item_type: "remote_video".into(),
            source: Some("oembed".into()),
            source_field: Some("url".into()),
            held: Some(held),
            alt: None,
            transcript: None,
            file_id: None,
            uri: None,
            filename: None,
            filemime: None,
            filesize: None,
            width: None,
            height: None,
            words_title: None,
            words: None,
        }
    }

    #[test]
    fn a_media_item_with_nothing_to_show_has_no_entry() {
        let url = |uri: &str| uri.to_string();
        let remote = row(json!({ "uri": "https://example.com/v" })).entry(&url);
        assert_eq!(remote.unwrap()["url"], "https://example.com/v");
        // A file that is gone, and an address no link may have.
        assert!(row(json!(Uuid::now_v7().to_string())).entry(&url).is_none());
        assert!(
            row(json!({ "uri": "javascript:alert(1)" }))
                .entry(&url)
                .is_none()
        );
    }

    /// A reader of Live alone runs the statement that knows no stage.
    #[test]
    fn only_a_stage_reader_reads_stage_revisions() {
        assert!(!media_sql(false, false).contains("stage_item_revision"));
        assert!(!media_sql(false, false).contains("$7"));
        assert!(media_sql(true, false).contains("stage_item_revision"));
        assert!(!media_sql(true, false).contains("f.media_id"));
    }

    /// A page in the site's own language runs the statement that knows no
    /// translation.
    #[test]
    fn only_a_translated_page_reads_translations() {
        assert!(!media_sql(false, false).contains("item_translation"));
        assert!(!media_sql(true, false).contains("$8"));
        assert!(media_sql(false, true).contains("w.language = $7"));
        assert!(media_sql(true, true).contains("w.language = $8"));
    }

    /// A translation's words are over the item's, and those it lacks, or has
    /// empty, or has of a field that is the same in every language, are not.
    #[test]
    fn a_translation_is_read_over_the_media_item() {
        let field = |name: &str, settings: Value| -> FieldDefinition {
            serde_json::from_value(json!({ "field_name": name, "label": name,
                "field_type": "TextLong", "settings": settings }))
            .unwrap()
        };
        let fields = [field("alt", json!({})), field(TRANSCRIPT, json!({}))];
        let said = |words: Value, definitions: &[FieldDefinition]| {
            let mut row = MediaRow {
                alt: Some("A barn".into()),
                transcript: Some(json!("Hello")),
                words_title: Some("Il fienile".into()),
                words: Some(words),
                ..row(json!({}))
            };
            row.translate(definitions);
            (row.title, row.alt.unwrap(), row.transcript.unwrap())
        };
        assert_eq!(
            said(
                json!({ "alt": { "value": "Un fienile" }, "transcript": "Ciao" }),
                &fields
            ),
            ("Il fienile".into(), "Un fienile".into(), json!("Ciao"))
        );
        assert_eq!(
            said(json!({ "alt": " " }), &fields),
            ("Il fienile".into(), "A barn".into(), json!("Hello"))
        );
        // A decorative picture is so in every language.
        let mut decorative = Some(String::new());
        let words = json!({ "alt": "Un fienile" });
        crate::content::media::overlay_alt(&mut decorative, &words, &fields);
        assert_eq!(decorative.as_deref(), Some(""));
        let shared = [field("alt", json!({ "translatable": false }))];
        assert_eq!(said(json!({ "alt": "Un fienile" }), &shared).1, "A barn");
    }
}
