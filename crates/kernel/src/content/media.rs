//! Media are items (BG15 part 2a).
//!
//! A media object is an item of a type of kind `media`
//! ([`crate::content::kind::MEDIA_KIND`], code 5, a row of `item_kind`). Its
//! title is the media name. A media type is an item type of that kind whose
//! `settings.media` names its **source** and its **source field**:
//!
//! ```json
//! { "media": { "source": "image", "source_field": "file" } }
//! ```
//!
//! The sources are a registry, [`SOURCES`]: `image`, `file`, `video_file`,
//! `audio_file` and `oembed`, each a plain definition (an id, a label, the
//! kind of its source field, the MIME types it accepts and the metadata
//! fields it writes). A type is checked against it whenever it is saved
//! ([`check_type_settings`]): it names a known source and a field of the
//! source's kind. The `trovato_media` plugin ships the five default types.
//!
//! The metadata fields are system fields of a type (`settings.system` on the
//! field, [`is_system_field`]): never on a form, written by the source on
//! create and whenever the source field changes ([`fill_metadata`]). An image
//! records its width and height (read with the `image` crate the image styles
//! use), every file source the MIME type and size `file_managed` holds. A file
//! the reader cannot parse leaves its dimensions empty; the save goes on.
//!
//! The binary stays in `FileStorage`. A file names the media item that owns
//! it, `file_managed.media_id`: [`adopt_files`] gives every file a write
//! attaches through a `File` value, and that no media item owns yet, a new
//! unpublished media item of its own, authored by the file's uploader and
//! titled from its name, in the write's transaction. A media item's own source
//! field files are owned by the item itself. Media items are Live only (until
//! the stage work of BG15z): the media item [`adopt_files`] makes is on Live
//! whatever stage the write is in, and `ItemService` refuses a media item's
//! save in a stage.
//!
//! The usage of a media item is the item reference index: a `File` value maps
//! through `media_id` to its media item ([`crate::content::references`]).
//!
//! Who may see and change a media item is the media rule
//! ([`crate::access::media`], BG15 part 4); "the media the viewer may use" is
//! [`may_use_among`] and [`may_use_page`] over its one predicate.

use std::collections::BTreeSet;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sqlx::PgConnection;
use tokio_stream::StreamExt;
use tracing::{debug, info, warn};
use trovato_sdk::types::{FieldDefinition, FieldType};
use uuid::Uuid;

use crate::content::field_values::{FieldValueError, InvalidFieldValues};
use crate::content::file_refs::file_field_ids;
use crate::content::item_write::ItemRow;
use crate::content::kind::MEDIA_KIND;
use crate::file::{FileStatus, FileStorage};
use crate::models::stage::LIVE_STAGE_ID;

/// The kind of field a source reads its media from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceField {
    /// A `File` field: the media is a `file_managed` row.
    File,
    /// A `Link` field holding an absolute `http` or `https` address: the
    /// media lives elsewhere.
    ExternalLink,
}

/// One media source: how a media type's items get their media and what the
/// source writes about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MediaSource {
    /// The id a type's `settings.media.source` names.
    pub id: &'static str,
    /// The label shown to people.
    pub label: &'static str,
    /// The kind of the type's source field.
    pub field: SourceField,
    /// The MIME types a file source accepts: an exact type, a `type/*`
    /// family, or `*` for any. Empty for a source that is not a file.
    pub accepts: &'static [&'static str],
    /// The metadata fields the source writes, by machine name.
    pub metadata: &'static [&'static str],
    /// The default type of the source, which [`adopt_files`] prefers over
    /// other types on the same source.
    pub default_type: &'static str,
}

/// The metadata field holding an image's width in pixels.
pub const WIDTH: &str = "width";
/// The metadata field holding an image's height in pixels.
pub const HEIGHT: &str = "height";
/// The metadata field holding a file's MIME type.
pub const MIME: &str = "mime";
/// The metadata field holding a file's size in bytes.
pub const FILESIZE: &str = "filesize";
/// The metadata field holding a remote media's provider (its host).
pub const PROVIDER: &str = "provider";

/// The field setting that marks a system field: written by the kernel, never
/// shown on a form.
pub const SYSTEM_FIELD_SETTING: &str = "system";

/// The kernel's media sources. Plugin sources are a later part (BG15d).
pub const SOURCES: &[MediaSource] = &[
    MediaSource {
        id: "image",
        label: "Image",
        field: SourceField::File,
        accepts: &["image/*"],
        metadata: &[WIDTH, HEIGHT, MIME, FILESIZE],
        default_type: "image",
    },
    MediaSource {
        id: "file",
        label: "File",
        field: SourceField::File,
        accepts: &["*"],
        metadata: &[MIME, FILESIZE],
        default_type: "document",
    },
    MediaSource {
        id: "video_file",
        label: "Video file",
        field: SourceField::File,
        accepts: &["video/*"],
        metadata: &[MIME, FILESIZE],
        default_type: "video",
    },
    MediaSource {
        id: "audio_file",
        label: "Audio file",
        field: SourceField::File,
        accepts: &["audio/*"],
        metadata: &[MIME, FILESIZE],
        default_type: "audio",
    },
    MediaSource {
        id: "oembed",
        label: "Remote video (oEmbed)",
        field: SourceField::ExternalLink,
        accepts: &[],
        metadata: &[PROVIDER],
        default_type: "remote_video",
    },
];

/// The type [`adopt_files`] falls back to when no media type's source accepts
/// a file's MIME type.
pub const FALLBACK_TYPE: &str = "document";

/// The source with id `id`.
pub fn source(id: &str) -> Option<&'static MediaSource> {
    SOURCES.iter().find(|s| s.id == id)
}

impl MediaSource {
    /// How closely the source accepts `mime`: `Some(2)` for an exact type,
    /// `Some(1)` for its family (`image/*`), `Some(0)` for any (`*`), `None`
    /// when it does not.
    pub fn accepts(&self, mime: &str) -> Option<u8> {
        let mime = mime.trim().to_ascii_lowercase();
        let family = mime.split('/').next().unwrap_or_default();
        self.accepts
            .iter()
            .filter_map(|pattern| {
                if *pattern == "*" {
                    Some(0)
                } else if let Some(prefix) = pattern.strip_suffix("/*") {
                    (prefix == family).then_some(1)
                } else {
                    (*pattern == mime).then_some(2)
                }
            })
            .max()
    }

    /// Whether a field of type `field_type` can be this source's field.
    #[allow(deprecated)] // A media type names its file by a `File` field, for all of 1.x.
    fn takes(&self, field_type: &FieldType) -> bool {
        match self.field {
            SourceField::File => matches!(field_type, FieldType::File),
            SourceField::ExternalLink => matches!(field_type, FieldType::Link),
        }
    }
}

/// What a media type's `settings.media` holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaTypeSettings {
    /// The source's id ([`SOURCES`]).
    pub source: String,
    /// The machine name of the type's source field.
    pub source_field: String,
}

impl MediaTypeSettings {
    /// The `media` settings of a type's `settings`, when they parse.
    pub fn of(settings: &Value) -> Option<Self> {
        serde_json::from_value(settings.get("media")?.clone()).ok()
    }

    /// The source these settings name, when it is known.
    pub fn source(&self) -> Option<&'static MediaSource> {
        source(&self.source)
    }
}

/// Check a media type's `settings`: `settings.media` names a known source and
/// a field of `settings.fields` of the source's kind. What every save of a
/// type of kind media runs.
///
/// # Errors
///
/// What is wrong, naming the type.
pub fn check_type_settings(type_name: &str, settings: &Value) -> Result<MediaTypeSettings> {
    let Some(media) = settings.get("media") else {
        anyhow::bail!(
            "media type '{type_name}': settings.media must name a source and its source field"
        );
    };
    let parsed: MediaTypeSettings = serde_json::from_value(media.clone()).with_context(|| {
        format!("media type '{type_name}': settings.media must be {{\"source\", \"source_field\"}}")
    })?;
    let Some(source) = parsed.source() else {
        let known: Vec<&str> = SOURCES.iter().map(|s| s.id).collect();
        anyhow::bail!(
            "media type '{type_name}': '{}' is not a media source (known: {})",
            parsed.source,
            known.join(", ")
        );
    };
    let fields: Vec<FieldDefinition> = settings
        .get("fields")
        .and_then(Value::as_array)
        .map(|defs| {
            defs.iter()
                .filter_map(|d| serde_json::from_value(d.clone()).ok())
                .collect()
        })
        .unwrap_or_default();
    let Some(field) = fields.iter().find(|f| f.field_name == parsed.source_field) else {
        anyhow::bail!(
            "media type '{type_name}': its source field '{}' is not one of its fields",
            parsed.source_field
        );
    };
    if !source.takes(&field.field_type) {
        let wanted = match source.field {
            SourceField::File => "a File field",
            SourceField::ExternalLink => "a Link field",
        };
        anyhow::bail!(
            "media type '{type_name}': the {} source needs {wanted} as its source field, \
             and '{}' is not one",
            source.id,
            parsed.source_field
        );
    }
    Ok(parsed)
}

/// Whether `field` is a system field: written by the kernel (a media
/// source's metadata), never shown on a form.
pub fn is_system_field(field: &FieldDefinition) -> bool {
    field.settings.get(SYSTEM_FIELD_SETTING) == Some(&Value::Bool(true))
}

/// How much of a file [`image_dimensions`] reads: enough for the header of
/// every format the image crate reads, JPEG's after a large EXIF block too.
const DIMENSIONS_READ_LIMIT: usize = 1024 * 1024;

/// The width and height of the image stored at `uri`, from at most its
/// first [`DIMENSIONS_READ_LIMIT`] bytes; `None` when it cannot be read or
/// parsed.
async fn image_dimensions(storage: &dyn FileStorage, uri: &str) -> Option<(u32, u32)> {
    let mut stream = match storage.read_stream(uri, None).await {
        Ok(stream) => stream,
        Err(error) => {
            debug!(%uri, %error, "media: the image could not be read for its dimensions");
            return None;
        }
    };
    let mut head: Vec<u8> = Vec::new();
    while head.len() < DIMENSIONS_READ_LIMIT {
        match stream.stream.next().await {
            Some(Ok(chunk)) => head.extend_from_slice(&chunk),
            Some(Err(error)) => {
                debug!(%uri, %error, "media: the image could not be read for its dimensions");
                return None;
            }
            None => break,
        }
    }
    let reader = image::ImageReader::new(std::io::Cursor::new(head))
        .with_guessed_format()
        .ok()?;
    match reader.into_dimensions() {
        Ok(dimensions) => Some(dimensions),
        Err(error) => {
            debug!(%uri, %error, "media: the image's dimensions could not be parsed");
            None
        }
    }
}

/// One file, as [`file_metadata`] and [`adopt_files`] read it.
#[derive(Debug, Clone, sqlx::FromRow)]
struct ManagedFile {
    id: Uuid,
    owner_id: Uuid,
    filename: String,
    filemime: String,
    filesize: i64,
    uri: String,
}

/// A file an item uses, as [`adopt_files`] finds it.
#[derive(Debug, Clone, sqlx::FromRow)]
struct UsedFile {
    #[sqlx(flatten)]
    file: ManagedFile,
    /// It has a media item, and the item no reference to that one.
    lost: bool,
}

/// The metadata `source` writes for `file`.
async fn file_metadata(
    storage: Option<&dyn FileStorage>,
    source: &MediaSource,
    file: &ManagedFile,
) -> Map<String, Value> {
    let mut out = Map::new();
    if source.metadata.contains(&MIME) {
        out.insert(MIME.to_string(), Value::from(file.filemime.clone()));
    }
    if source.metadata.contains(&FILESIZE) {
        out.insert(FILESIZE.to_string(), Value::from(file.filesize));
    }
    if source.metadata.contains(&WIDTH)
        && let Some(storage) = storage
        && let Some((width, height)) = image_dimensions(storage, &file.uri).await
    {
        out.insert(WIDTH.to_string(), Value::from(width));
        out.insert(HEIGHT.to_string(), Value::from(height));
    }
    out
}

/// The host of an absolute `http` or `https` address, or `None` for any
/// other value (a local path included).
fn external_host(uri: &str) -> Option<String> {
    let parsed = url::Url::parse(uri).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    parsed.host_str().map(str::to_string)
}

/// Write the metadata of a media item's source into `fields`, before the
/// item is stored, for an item of a media type with `settings`.
///
/// On an update whose source field is unchanged (`previous` holds the same
/// value) the stored metadata is kept, whatever the write sent. Otherwise
/// each metadata field is written from the source: a file's MIME type and
/// size from `file_managed` (the file of the item's site only), an image's
/// dimensions from its stored bytes, a remote media's provider from its
/// address. What cannot be read is left empty.
///
/// # Errors
///
/// [`InvalidFieldValues`] when a file source's file is of a MIME type the
/// source does not take (a text file as an image), or an `oembed` source
/// field is not an absolute `http` or `https` address; or a statement's
/// failure.
pub async fn fill_metadata(
    conn: &mut PgConnection,
    storage: Option<&dyn FileStorage>,
    settings: &MediaTypeSettings,
    fields: &mut Value,
    previous: Option<&Value>,
) -> Result<()> {
    let Some(source) = settings.source() else {
        return Ok(());
    };
    let Some(map) = fields.as_object_mut() else {
        return Ok(());
    };
    let value = map.get(&settings.source_field).cloned();
    if let Some(previous) = previous
        && previous.get(&settings.source_field) == value.as_ref()
    {
        for name in source.metadata {
            match previous.get(*name) {
                Some(stored) => map.insert((*name).to_string(), stored.clone()),
                None => map.remove(*name),
            };
        }
        return Ok(());
    }
    for name in source.metadata {
        map.remove(*name);
    }
    match source.field {
        SourceField::File => {
            let Some(id) = file_field_ids(value.as_ref()).into_iter().next() else {
                return Ok(());
            };
            let row: Option<ManagedFileWithTenant> = sqlx::query_as(
                "SELECT id, owner_id, filename, filemime, filesize, uri, tenant_id \
                 FROM file_managed WHERE id = $1",
            )
            .bind(id)
            .fetch_optional(&mut *conn)
            .await
            .context("failed to read the media item's file")?;
            let Some(row) = row else {
                return Ok(());
            };
            if !crate::tenant_scope::admits(row.tenant_id) {
                return Ok(());
            }
            if source.accepts(&row.file.filemime).is_none() {
                return Err(InvalidFieldValues(vec![FieldValueError::coded(
                    &settings.source_field,
                    "shape",
                    format!(
                        "is a file of type {}, which the {} source does not take.",
                        row.file.filemime, source.label
                    ),
                )])
                .into());
            }
            map.extend(file_metadata(storage, source, &row.file).await);
        }
        SourceField::ExternalLink => {
            let Some(value) = value.filter(|v| !v.is_null()) else {
                return Ok(());
            };
            let uri = value.get("uri").and_then(Value::as_str).unwrap_or_default();
            let Some(host) = external_host(uri) else {
                return Err(InvalidFieldValues(vec![FieldValueError::coded(
                    &settings.source_field,
                    "shape",
                    "must be an absolute http or https address: a remote media lives on \
                     another site.",
                )])
                .into());
            };
            if source.metadata.contains(&PROVIDER) {
                map.insert(PROVIDER.to_string(), Value::from(host));
            }
        }
    }
    Ok(())
}

/// [`ManagedFile`] with the site that holds it.
#[derive(Debug, Clone, sqlx::FromRow)]
struct ManagedFileWithTenant {
    #[sqlx(flatten)]
    file: ManagedFile,
    tenant_id: Uuid,
}

/// What a writer hands an item model write so it runs [`adopt_files`] in its
/// transaction, with the files the write holds: the store the
/// files' bytes are in, and the media settings of the item's own type.
#[derive(Clone, Copy)]
pub struct Adoption<'a> {
    /// The file store, for an image's dimensions; `None` leaves them empty.
    pub storage: Option<&'a dyn FileStorage>,
    /// The `settings.media` of the item's type when it is a media type.
    pub media: Option<&'a MediaTypeSettings>,
}

impl Adoption<'_> {
    /// [`adopt_files`] for `item` with the files `refs` holds.
    ///
    /// # Errors
    ///
    /// As [`adopt_files`].
    pub(crate) async fn run(
        self,
        conn: &mut PgConnection,
        item: ItemRow<'_>,
        refs: &crate::content::file_refs::FileReferences,
    ) -> Result<Vec<Uuid>> {
        adopt_files(conn, item, &refs.ids, &refs.named, self.storage, self.media).await
    }
}

/// The `settings.media` of `item_type` when the site of the stored item `item`
/// (the request's site, when none is stored) reads it as a type of kind media;
/// `None` for any other type. One statement.
///
/// # Errors
///
/// A statement's failure.
pub async fn type_settings(
    conn: &mut PgConnection,
    item_type: &str,
    item: Uuid,
) -> Result<Option<MediaTypeSettings>> {
    let media: Option<Value> = sqlx::query_scalar(
        "SELECT COALESCE(settings -> 'media', '{}'::jsonb) \
         FROM item_type_of(COALESCE((SELECT tenant_id FROM item WHERE id = $4), $1), $2) \
         WHERE kind = $3",
    )
    .bind(crate::tenant_scope::write_tenant())
    .bind(item_type)
    .bind(MEDIA_KIND)
    .bind(item)
    .fetch_optional(&mut *conn)
    .await
    .context("failed to read the item type's media settings")?;
    Ok(media.map(settings_or_empty))
}

/// `media`, a media type's `settings.media`, parsed; settings that do not
/// parse name no source and no field, so a write of the type finds neither.
pub(crate) fn settings_or_empty(media: Value) -> MediaTypeSettings {
    serde_json::from_value(media).unwrap_or(MediaTypeSettings {
        source: String::new(),
        source_field: String::new(),
    })
}

/// A media type as [`adopt_files`] chooses among them.
struct MediaType {
    name: String,
    settings: MediaTypeSettings,
    source: &'static MediaSource,
}

/// The source of the default media type for files of `mime`: the image, video
/// or audio source for a file of that family, else the one that takes any.
fn default_source(mime: &str) -> &'static MediaSource {
    SOURCES
        .iter()
        .filter_map(|s| s.accepts(mime).map(|rank| (rank, s)))
        .max_by_key(|(rank, _)| *rank)
        .map_or(&SOURCES[0], |(_, s)| s)
}

/// The media types of the site of the stored item `item`, by name. One
/// statement.
async fn stored_types(conn: &mut PgConnection, item: Uuid) -> Result<Vec<MediaType>> {
    let rows: Vec<(String, Value)> = sqlx::query_as(
        "SELECT type, settings FROM item_types_of((SELECT tenant_id FROM item WHERE id = $1)) \
         WHERE kind = $2 ORDER BY type",
    )
    .bind(item)
    .bind(MEDIA_KIND)
    .fetch_all(conn)
    .await
    .context("failed to read the media types")?;
    Ok(rows
        .into_iter()
        .filter_map(|(name, settings)| {
            let settings = check_type_settings(&name, &settings).ok()?;
            let source = settings.source()?;
            Some(MediaType {
                name,
                settings,
                source,
            })
        })
        .collect())
}

/// The media types the `files` of `item` may be adopted into: those its site
/// has, with the default type made first for each family of file that has none.
async fn types_for(
    conn: &mut PgConnection,
    item: Uuid,
    files: &[&ManagedFile],
) -> Result<Vec<MediaType>> {
    let types = stored_types(conn, item).await?;
    let missing: BTreeSet<&'static str> = files
        .iter()
        .map(|f| default_source(&f.filemime))
        .filter(|source| !types.iter().any(|t| t.source.id == source.id))
        .map(|source| source.default_type)
        .collect();
    if missing.is_empty() {
        return Ok(types);
    }
    for family in missing {
        let made: String = sqlx::query_scalar(
            "SELECT media_type_ensure($1, (SELECT tenant_id FROM item WHERE id = $2))",
        )
        .bind(family)
        .bind(item)
        .fetch_one(&mut *conn)
        .await
        .context("failed to make a default media type")?;
        info!(media_type = %made, "media: the default media type a file needs is there");
    }
    stored_types(conn, item).await
}

/// The media type a file of `mime` is adopted into: the type whose source
/// accepts the MIME type most closely (an exact type, then its family, then
/// any), the source's default type first among equals, then by name; else
/// [`FALLBACK_TYPE`] when it is a media type.
fn type_for<'a>(types: &'a [MediaType], mime: &str) -> Option<&'a MediaType> {
    let files = types.iter().filter(|t| t.source.field == SourceField::File);
    closest(files, mime, |t| (&t.name, t.source))
        .or_else(|| types.iter().find(|t| t.name == FALLBACK_TYPE))
}

/// Which of `types`, each with its name and its source (`of`), takes a file of
/// `mime` most closely: an exact type, then its family, then any; the source's
/// default type first among equals, then by name.
pub(crate) fn closest<'a, T>(
    types: impl Iterator<Item = &'a T>,
    mime: &str,
    of: impl Fn(&T) -> (&str, &'static MediaSource),
) -> Option<&'a T> {
    types
        .filter_map(|t| of(t).1.accepts(mime).map(|rank| (rank, t)))
        .max_by(|(ra, a), (rb, b)| {
            let ((a, of_a), (b, of_b)) = (of(a), of(b));
            ra.cmp(rb)
                .then_with(|| (a == of_a.default_type).cmp(&(b == of_b.default_type)))
                .then_with(|| b.cmp(a))
        })
        .map(|(_, t)| t)
}

/// The fields that hold a media item's alternative text, in the order they are
/// read: `alt`, and what the old type `media` calls it.
pub(crate) const ALT_FIELDS: [&str; 2] = ["alt", "field_alt_text"];

/// The field that marks a media item's picture decorative: it shows nothing a
/// reader needs, so its alternative text is empty on purpose.
pub(crate) const DECORATIVE_FIELD: &str = "decorative";

/// What the media item row `alias` says its picture shows, as SQL: its words;
/// `''` when it is marked decorative; NULL when nobody has said. An empty text
/// and NULL are told apart because a screen reader must be. Constant SQL.
pub(crate) fn alt_sql(alias: &str) -> String {
    let words = ALT_FIELDS.map(|field| {
        format!(
            "NULLIF(btrim(CASE jsonb_typeof({alias}.fields -> '{field}') \
             WHEN 'object' THEN {alias}.fields -> '{field}' ->> 'value' \
             ELSE {alias}.fields ->> '{field}' END), '')"
        )
    });
    format!(
        "COALESCE({}, CASE WHEN {alias}.fields ->> 'decorative' IN ('true', '1') THEN '' END)",
        words.join(", ")
    )
}

/// What a media item with the values `fields` says its picture shows, as
/// [`alt_sql`] reads it from the row.
pub(crate) fn alt_in(fields: &Value) -> Option<String> {
    ALT_FIELDS
        .iter()
        .filter_map(|field| {
            let value = &fields[*field];
            value.get("value").unwrap_or(value).as_str()
        })
        .map(|words| words.trim_matches(' '))
        .find(|words| !words.is_empty())
        .map(str::to_string)
        .or_else(|| {
            let decorative = match &fields[DECORATIVE_FIELD] {
                Value::String(said) => matches!(said.as_str(), "true" | "1"),
                said => matches!(said.to_string().as_str(), "true" | "1"),
            };
            decorative.then(String::new)
        })
}

/// Put what `words`, a translation of a media item whose fields `definitions`
/// are, say its picture shows over `alt`, what the item itself says
/// ([`alt_sql`]). Words that say nothing leave it: a picture described in one
/// language is better described in that one than in none. Nor do any words
/// describe one that is marked decorative (`''`), which it is in every language.
pub(crate) fn overlay_alt(
    alt: &mut Option<String>,
    words: &Value,
    definitions: &[FieldDefinition],
) {
    if alt.as_deref() == Some("") {
        return;
    }
    let mut said = serde_json::json!({});
    super::translation::overlay_words(&mut said, words, definitions);
    let words = ALT_FIELDS.into_iter().find_map(|field| {
        let value = &said[field];
        let text = value.get("value").unwrap_or(value).as_str()?.trim();
        (!text.is_empty()).then(|| text.to_string())
    });
    if words.is_some() {
        *alt = words;
    }
}

/// What the media item of the file `file` says it shows ([`alt_sql`]), for a
/// config export; `None` for a file with no media item.
///
/// # Errors
///
/// The statement's failure.
pub(crate) async fn alt_of(pool: &sqlx::PgPool, file: Uuid) -> Result<Option<String>> {
    let alt: Option<Option<String>> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT {} FROM file_managed f JOIN item m ON m.id = f.media_id AND m.tenant_id = f.tenant_id \
         WHERE f.id = $1",
        alt_sql("m")
    )))
    .bind(file)
    .fetch_optional(pool)
    .await
    .context("failed to read a file's alternative text")?;
    Ok(alt.flatten())
}

/// Give the media item that owns the file `file` the alternative text `alt`,
/// in a revision of its own, when it says nothing yet: not when it has words,
/// nor when it is marked decorative. An empty `alt` marks it decorative. A file
/// with no owner, or whose media type has no field for the text, is left.
/// Returns whether it was written.
///
/// # Errors
///
/// A statement's failure.
pub(crate) async fn give_alt(conn: &mut PgConnection, file: Uuid, alt: &str) -> Result<bool> {
    let row: Option<(Uuid, Value, Value)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT m.id, m.fields, COALESCE(t.settings -> 'fields', '[]'::jsonb) \
         FROM file_managed f JOIN item m ON m.id = f.media_id AND m.tenant_id = f.tenant_id \
         JOIN LATERAL item_type_of(m.tenant_id, m.type) t ON TRUE WHERE f.id = $1 AND {} IS NULL FOR UPDATE OF m",
        alt_sql("m")
    )))
    .bind(file)
    .fetch_optional(&mut *conn)
    .await
    .context("failed to read the file's media item")?;
    let Some((media, Value::Object(mut fields), Value::Array(definitions))) = row else {
        return Ok(false);
    };
    let has = |name: &str| {
        definitions
            .iter()
            .any(|d| d.get("field_name").and_then(Value::as_str) == Some(name))
    };
    let words = alt.trim();
    let (field, value) = match ALT_FIELDS.into_iter().find(|f| has(f)) {
        Some(field) if !words.is_empty() => (field, Value::from(words)),
        Some(_) if has("decorative") => ("decorative", Value::from(true)),
        _ => return Ok(false),
    };
    fields.insert(field.to_string(), value);
    // The words it had, when no version holds them, and then the ones it has
    // now: a draft that waits beside them still waits.
    crate::models::Item::keep_words(
        conn,
        media,
        "These words had no version. Recorded before the alternative text was added.",
    )
    .await?;
    sqlx::query("UPDATE item SET fields = $2, changed = $3 WHERE id = $1")
        .bind(media)
        .bind(Value::Object(fields))
        .bind(chrono::Utc::now().timestamp())
        .execute(&mut *conn)
        .await
        .context("failed to write the media item's alternative text")?;
    crate::models::Item::keep_words(conn, media, "Alternative text of the file").await?;
    Ok(true)
}

/// The cache tags ([`crate::edge_cache::tags::file_tag`]) of the files that
/// the media item `media`, or every media item `author` wrote, owns or shows:
/// what to purge once it is unpublished or gone. Read before a delete, which
/// takes each file from its media item. One more than a purge names at most,
/// which asks for everything ([`crate::edge_cache::MAX_PENDING_TAGS`]).
pub(crate) async fn file_tags<'c>(
    db: impl sqlx::PgExecutor<'c>,
    media: Option<Uuid>,
    author: Option<Uuid>,
) -> Result<Vec<String>> {
    let uris: Vec<String> = sqlx::query_scalar(
        "WITH m AS (SELECT id FROM item WHERE kind = $4 AND (id = $1 OR author_id = $2)) \
         SELECT f.uri FROM file_managed f WHERE f.media_id IN \
         (SELECT id FROM m UNION \
          SELECT r.target_id FROM item_reference r WHERE r.source_id IN (SELECT id FROM m)) \
         LIMIT $3",
    )
    .bind(media)
    .bind(author)
    .bind(crate::edge_cache::MAX_PENDING_TAGS as i64 + 1)
    .bind(crate::content::kind::MEDIA_CODE)
    .fetch_all(db)
    .await
    .context("read the files to purge")?;
    Ok(uris
        .iter()
        .map(|uri| crate::edge_cache::tags::file_tag(uri))
        .collect())
}

/// Which of `ids` are media items of the current site `viewer` may use
/// (BG15 part 4): [`crate::access::media::may_use_sql`] over the rows, in the
/// order of their ids. The library, the browse API and the picker read the
/// media a viewer may use through this or [`may_use_page`]. The site is the
/// request's site, or the default tenant outside one
/// ([`crate::tenant_scope::write_tenant`]), so a media item of another site
/// is never among them.
pub async fn may_use_among(
    pool: &sqlx::PgPool,
    viewer: &crate::tap::UserContext,
    ids: &[Uuid],
) -> Result<Vec<Uuid>> {
    let rule = crate::access::media::may_use_sql(&crate::access::ViewerFacts::of(viewer), "$3");
    let sql = format!(
        "SELECT item.id FROM item WHERE item.tenant_id = $1 AND item.id = ANY($2) AND {rule} \
         AND $3::uuid IS NOT DISTINCT FROM $3 ORDER BY item.id"
    );
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
        .bind(crate::tenant_scope::write_tenant())
        .bind(ids)
        .bind(viewer.id)
        .fetch_all(pool)
        .await
        .context("list the media the viewer may use")
}

/// Up to `limit` of the media items of the current site `viewer` may use,
/// in the order of their ids, starting after `after` (the last id of the
/// page before, or `None` for the first page). See [`may_use_among`].
pub async fn may_use_page(
    pool: &sqlx::PgPool,
    viewer: &crate::tap::UserContext,
    after: Option<Uuid>,
    limit: i64,
) -> Result<Vec<Uuid>> {
    let rule = crate::access::media::may_use_sql(&crate::access::ViewerFacts::of(viewer), "$3");
    let sql = format!(
        "SELECT item.id FROM item WHERE item.tenant_id = $1 AND item.id > $2 AND {rule} \
         AND $3::uuid IS NOT DISTINCT FROM $3 ORDER BY item.id LIMIT $4"
    );
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
        .bind(crate::tenant_scope::write_tenant())
        .bind(after.unwrap_or_else(Uuid::nil))
        .bind(viewer.id)
        .bind(limit)
        .fetch_all(pool)
        .await
        .context("page through the media the viewer may use")
}

/// Give every file `item` uses that no media item owns a media item that owns
/// it, inside the write's transaction on `conn`, after the item's row is
/// written and before its side effects
/// ([`crate::content::item_write::apply_row_effects`]), which index the use.
///
/// `file_ids` are the `File` values of the write and `named` the file
/// addresses its texts embed (what `file_refs::extract_file_references`
/// found), each naming the longest of its candidates that is a file of the
/// item's site ([`crate::file::address`]), and `media` the `settings.media` of the item's type when it is a
/// media type. A file another site holds, or that a media item owns already, is
/// left as it is: a file is owned once. On a media item, the files of its own
/// source field become its own, and one another media item owns already refuses
/// the write, unless an earlier revision of the item holds it: two old `media`
/// items could share a file, the files move gave it to one of them, and the
/// other keeps showing it and is still saved. Any other file gets a new media
/// item: of the media type whose source accepts its MIME type most closely,
/// unpublished, on Live, authored by the file's uploader, titled from the file
/// name, in the item's site and language, with its source field and metadata
/// written, and a revision when the item has one. Where the network has no media
/// type for the file's family (the `trovato_media` plugin was never enabled,
/// say) its default type is made first (`media_type_ensure`), so a file an
/// item uses is never without an owner, who says who may read it.
///
/// An owned file is permanent: the cleanup of temporary uploads leaves it.
///
/// When a media item is made, the item's references are written again from
/// what it holds now (`references::rewrite`), so the
/// index names the new media item even when the write left the item's
/// values as they were (a file whose media item was deleted). So are those of an
/// item that has named the file before and lost its reference with that media
/// item, once another item's save has given the file a new one.
///
/// No statement runs when the write holds no file; otherwise one locks the
/// unowned files (`FOR NO KEY UPDATE`, so two writes that take one file queue
/// here: the second finds it owned, and its references name that owner), one
/// checks a media item's own files, and when any file is unowned, one reads
/// the media types and one writes each new media item with its revision and
/// the file's owner.
///
/// Returns the media items made.
///
/// # Errors
///
/// [`InvalidFieldValues`] when a media item's own source file is another
/// media item's; or a statement's failure. The caller's transaction rolls
/// back.
pub async fn adopt_files(
    conn: &mut PgConnection,
    item: ItemRow<'_>,
    file_ids: &[Uuid],
    named: &crate::file::address::Named,
    storage: Option<&dyn FileStorage>,
    media: Option<&MediaTypeSettings>,
) -> Result<Vec<Uuid>> {
    adopt(conn, item, file_ids, named, storage, media, false).await
}

/// [`adopt_files`] as a repair runs it (`trovato references rebuild`,
/// [`crate::content::references::rebuild`]): only permanent files are
/// adopted, since a temporary upload becomes permanent only when someone
/// saves the item that names it; and a media item whose own source file
/// another media item owns is left as it is, with a warning, rather than
/// refusing the run.
///
/// # Errors
///
/// A statement's failure.
pub async fn repair_files(
    conn: &mut PgConnection,
    item: ItemRow<'_>,
    file_ids: &[Uuid],
    named: &crate::file::address::Named,
    media: Option<&MediaTypeSettings>,
) -> Result<Vec<Uuid>> {
    adopt(conn, item, file_ids, named, None, media, true).await
}

/// [`adopt_files`], or with `repair` [`repair_files`].
async fn adopt(
    conn: &mut PgConnection,
    item: ItemRow<'_>,
    file_ids: &[Uuid],
    named: &crate::file::address::Named,
    storage: Option<&dyn FileStorage>,
    media: Option<&MediaTypeSettings>,
    repair: bool,
) -> Result<Vec<Uuid>> {
    if file_ids.is_empty() && named.is_empty() {
        return Ok(Vec::new());
    }
    let addresses = named.params();
    // Locked, so a concurrent write of the same file waits here and then
    // finds it owned.
    //
    // With them, unlocked, the files another item's save gave their media item
    // (before this one, or while it waited) that this item named in an earlier
    // revision and has no reference to: its reference went with the media item
    // they had then. An item without revisions is written again whenever it has
    // no reference to a file it names.
    let found: Vec<UsedFile> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "WITH used AS MATERIALIZED ( \
             SELECT array_cat($2::uuid[], ARRAY(SELECT r.file_id FROM {resolved} r)) AS ids), \
         unowned AS MATERIALIZED ( \
             SELECT f.id, f.owner_id, f.filename, f.filemime, f.filesize, f.uri \
             FROM file_managed f JOIN item i ON i.id = $1 AND f.tenant_id = i.tenant_id \
             WHERE f.id = ANY((SELECT ids FROM used)::uuid[]) AND f.media_id IS NULL \
               AND (NOT $6::bool OR f.status = 1) \
             ORDER BY f.id FOR NO KEY UPDATE OF f) \
         SELECT u.*, FALSE AS lost FROM unowned u \
         UNION ALL \
         SELECT f.id, f.owner_id, f.filename, f.filemime, f.filesize, f.uri, TRUE \
         FROM file_managed f JOIN item i ON i.id = $1 AND f.tenant_id = i.tenant_id \
         WHERE f.id = ANY((SELECT ids FROM used)::uuid[]) \
           AND f.media_id IS DISTINCT FROM i.id \
           AND NOT EXISTS (SELECT 1 FROM unowned u WHERE u.id = f.id) \
           AND NOT EXISTS (SELECT 1 FROM item_reference r \
                           WHERE r.target_id = f.media_id AND r.source_id = i.id) \
           AND (i.current_revision_id IS NULL \
                OR EXISTS (SELECT 1 FROM item_revision v WHERE v.item_id = i.id \
                           AND v.id <> i.current_revision_id AND {named})) \
         ORDER BY lost, id",
        named = crate::content::references::names_file("v", "f"),
        resolved = crate::file::address::resolved_sql(
            "(SELECT tenant_id FROM item WHERE id = $1)",
            "$3",
            "$4",
            "$5"
        ),
    )))
    .bind(item.id)
    .bind(file_ids)
    .bind(&addresses.place)
    .bind(&addresses.name)
    .bind(&addresses.nfc)
    .bind(repair)
    .fetch_all(&mut *conn)
    .await
    .context("failed to read the files the item uses")?;
    let lost = found.iter().any(|f| f.lost);
    let unowned: Vec<ManagedFile> = found
        .into_iter()
        .filter(|f| !f.lost)
        .map(|f| f.file)
        .collect();

    // A media item's own source field files are its own, and never another
    // media item's: read after the lock above, so a concurrent claim of the
    // same file has committed and is seen.
    let own: BTreeSet<Uuid> = media
        .map(|m| {
            file_field_ids(item.fields.get(&m.source_field))
                .into_iter()
                .filter(|id| file_ids.contains(id))
                .collect()
        })
        .unwrap_or_default();
    if let Some(media) = media
        && !own.is_empty()
    {
        let own_ids: Vec<Uuid> = own.iter().copied().collect();
        let taken: Option<Uuid> = sqlx::query_scalar(
            "SELECT f.id FROM file_managed f \
             WHERE f.id = ANY($1) AND f.media_id IS NOT NULL AND f.media_id <> $2 \
               AND NOT EXISTS ( \
                   SELECT 1 FROM item i JOIN item_revision r ON r.item_id = i.id \
                   WHERE i.id = $2 AND r.id <> i.current_revision_id \
                     AND (r.fields -> $3) @> to_jsonb(f.id::text)) \
             LIMIT 1",
        )
        .bind(&own_ids)
        .bind(item.id)
        .bind(&media.source_field)
        .fetch_optional(&mut *conn)
        .await
        .context("failed to read the owners of the media item's files")?;
        if let Some(file) = taken {
            warn!(item = %item.id, %file, "media: the source file is another media item's");
            // A repair leaves it with its owner and goes on with the rest.
            if !repair {
                return Err(InvalidFieldValues(vec![FieldValueError::coded(
                    &media.source_field,
                    "shape",
                    "is the file of another media item: a file belongs to one media item; \
                 use that media item, or upload the file again.",
                )])
                .into());
            }
        }
    }
    if unowned.is_empty() {
        if lost {
            crate::content::references::rewrite(conn, &[item.id], false, false).await?;
        }
        return Ok(Vec::new());
    }
    let mine: Vec<Uuid> = unowned
        .iter()
        .filter(|f| own.contains(&f.id))
        .map(|f| f.id)
        .collect();
    if !mine.is_empty() {
        sqlx::query(
            "UPDATE file_managed SET media_id = $1, status = $3 \
             WHERE id = ANY($2) AND media_id IS NULL",
        )
        .bind(item.id)
        .bind(&mine)
        .bind(FileStatus::Permanent as i16)
        .execute(&mut *conn)
        .await
        .context("failed to give the media item its files")?;
    }

    let others: Vec<&ManagedFile> = unowned.iter().filter(|f| !own.contains(&f.id)).collect();
    if others.is_empty() {
        if lost {
            crate::content::references::rewrite(conn, &[item.id], false, false).await?;
        }
        return Ok(Vec::new());
    }
    let types = types_for(conn, item.id, &others).await?;
    let mut made = Vec::new();
    for file in others {
        let media_type = type_for(&types, &file.filemime).with_context(|| {
            format!(
                "no media type takes file {} of type {}",
                file.id, file.filemime
            )
        })?;
        let mut fields = Map::new();
        fields.insert(
            media_type.settings.source_field.clone(),
            Value::from(file.id.to_string()),
        );
        fields.extend(file_metadata(storage, media_type.source, file).await);
        let id = Uuid::now_v7();
        let revision = Uuid::now_v7();
        let now = chrono::Utc::now().timestamp();
        let title: String = file.filename.chars().take(255).collect();
        // One statement: the media item on Live and the file's owner, both in
        // the item's site, with its first version, which records no address (the
        // item is new, BG15x). A file of a translation is the translated item's,
        // so it has that item's language. Its author is the uploader,
        // or the site's `system` account when the uploader is not an account
        // of the site: content names an author of its own site.
        let written = sqlx::query(
            "WITH src AS (SELECT COALESCE((SELECT o.language FROM item o \
                                           WHERE o.id = i.host_id AND i.kind = 8), i.language) \
                                    AS language, i.tenant_id, \
                                CASE WHEN $6 = '00000000-0000-0000-0000-000000000000'::uuid \
                                       OR EXISTS (SELECT 1 FROM users u \
                                                  WHERE u.id = $6 AND u.tenant_id = i.tenant_id) \
                                     THEN $6 \
                                     ELSE (SELECT s.id FROM users s WHERE s.tenant_id = i.tenant_id \
                                           AND s.service_kind = 'system') END AS author \
                         FROM item i WHERE i.id = $1), \
             made AS ( \
                 INSERT INTO item (id, current_revision_id, type, title, author_id, status, \
                                   created, changed, promote, sticky, fields, stage_id, language, \
                                   item_group_id, tenant_id, retention_days) \
                 SELECT $2, $3, $4, $5, src.author, 0, $7, $7, \
                        0, 0, $8, $9, src.language, $2, src.tenant_id, \
                        (SELECT data_retention_days FROM users WHERE id = src.author) \
                 FROM src RETURNING id, tenant_id, author_id, retention_days), \
             rev AS ( \
                 INSERT INTO item_revision (id, item_id, author_id, title, status, fields, \
                                            created, log, tenant_id, retention_days, alias) \
                 SELECT $3, made.id, made.author_id, $5, 0, $8, $7, 'Made for an attached file', \
                        made.tenant_id, made.retention_days, '' \
                 FROM made RETURNING item_id) \
             UPDATE file_managed SET media_id = $2, status = $11, changed = $7 \
             WHERE id = $10 AND media_id IS NULL AND EXISTS (SELECT 1 FROM made)",
        )
        .bind(item.id)
        .bind(id)
        .bind(revision)
        .bind(&media_type.name)
        .bind(&title)
        .bind(file.owner_id)
        .bind(now)
        .bind(Value::Object(fields))
        .bind(LIVE_STAGE_ID)
        .bind(file.id)
        .bind(FileStatus::Permanent as i16)
        .execute(&mut *conn)
        .await
        .context("failed to make the media item of an attached file")?;
        if written.rows_affected() != 1 {
            warn!(file = %file.id, item = %item.id, "media: the attached file was not adopted");
            anyhow::bail!("failed to give file {} a media item", file.id);
        }
        made.push(id);
    }
    if !made.is_empty() {
        debug!(item = %item.id, count = made.len(), "media: made media items for attached files");
        crate::content::references::rewrite(conn, &[item.id], false, false).await?;
    }
    Ok(made)
}

#[cfg(test)]
// Tests may unwrap: a failure is the report.
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fields(source_field: Value) -> Value {
        json!({ "fields": [source_field], "media": { "source": "image", "source_field": "file" } })
    }

    #[test]
    fn a_type_names_a_known_source_and_a_field_of_its_kind() {
        let file = json!({ "field_name": "file", "field_type": "File", "label": "File" });
        assert!(check_type_settings("t", &fields(file.clone())).is_ok());

        let mut unknown = fields(file.clone());
        unknown["media"]["source"] = json!("nope");
        assert!(check_type_settings("t", &unknown).is_err());

        let mut missing = fields(file);
        missing["media"]["source_field"] = json!("other");
        assert!(check_type_settings("t", &missing).is_err());

        let text = json!({ "field_name": "file", "field_type": { "Text": { "max_length": null } },
                           "label": "File" });
        assert!(check_type_settings("t", &fields(text)).is_err());
        assert!(check_type_settings("t", &json!({ "fields": [] })).is_err());

        let link = json!({ "field_name": "url", "field_type": "Link", "label": "URL" });
        let remote =
            json!({ "fields": [link], "media": { "source": "oembed", "source_field": "url" } });
        assert!(check_type_settings("t", &remote).is_ok());
    }

    #[test]
    fn sources_accept_by_mime_family_and_the_file_source_takes_any() {
        let image = source("image").unwrap();
        assert_eq!(image.accepts("image/png"), Some(1));
        assert_eq!(image.accepts("IMAGE/JPEG"), Some(1));
        assert_eq!(image.accepts("application/pdf"), None);
        assert_eq!(source("file").unwrap().accepts("application/pdf"), Some(0));
        assert_eq!(source("oembed").unwrap().accepts("video/mp4"), None);
    }

    fn media_type(name: &str, source_id: &str) -> MediaType {
        MediaType {
            name: name.to_string(),
            settings: MediaTypeSettings {
                source: source_id.to_string(),
                source_field: "file".to_string(),
            },
            source: source(source_id).unwrap(),
        }
    }

    #[test]
    fn a_file_goes_to_the_closest_source_and_its_default_type() {
        let types = vec![
            media_type("a_photo", "image"),
            media_type("document", "file"),
            media_type("image", "image"),
            media_type("video", "video_file"),
        ];
        assert_eq!(type_for(&types, "image/png").unwrap().name, "image");
        assert_eq!(type_for(&types, "video/mp4").unwrap().name, "video");
        assert_eq!(
            type_for(&types, "application/pdf").unwrap().name,
            "document"
        );
        assert_eq!(type_for(&types, "audio/mpeg").unwrap().name, "document");
        assert!(type_for(&[], "image/png").is_none());
    }

    #[test]
    fn only_an_external_address_has_a_provider() {
        assert_eq!(
            external_host("https://video.example.com/watch?v=1").as_deref(),
            Some("video.example.com")
        );
        assert_eq!(external_host("/item/123"), None);
        assert_eq!(external_host("ftp://example.com/x"), None);
    }

    #[test]
    fn a_system_field_is_marked_in_its_settings() {
        let mut field = FieldDefinition::new("width", FieldType::Integer);
        assert!(!is_system_field(&field));
        field.settings = json!({ "system": true });
        assert!(is_system_field(&field));
    }
}
