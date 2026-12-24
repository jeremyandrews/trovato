//! A site's own logo, dark mode logo, header image and favicon (themes part
//! (j), `docs/design/themes.md`, "Uploaded images (part (j))").
//!
//! Each is a media item of the site (an item of kind `media` whose type's
//! source is `image`), named by its id in `theme_settings.<machine name>`.
//! Its alternative text is the media item's own field.
//!
//! One check, `judge`, decides whether a media item may stand in a slot: it
//! is the site's, live, holds its own permanent file, is of a type and within
//! the caps of the slot, and has the alternative text the slot needs. Every
//! write path of theme settings runs it (`check_in`, [`import`],
//! [`save`]), and so does every read: the theme map holds only images that
//! pass it now (`resolve_map`), and a file is served because it is a theme
//! image only while it still passes ([`granted`]). An id that stops passing
//! reads as no image, never as an error.

use std::collections::{HashMap, HashSet};

use anyhow::Context as _;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use super::ThemeEngine;
use super::choice::{SETTINGS_PREFIX, ThemeMap, WriteError, Writer};
use super::registry::ThemeInfo;
use super::settings::{
    HEADER_IMAGE_DECORATIVE, HeaderStyle, SettingsError, ThemeOptions, ThemeSchema, ThemeSettings,
};
use crate::content::ItemService;
use crate::content::file_refs::FileReferences;
use crate::content::kind::MEDIA_KIND;
use crate::content::media::{self, Adoption, MediaTypeSettings};
use crate::content::moderation::{self, ModerationWorkflow};
use crate::file::FileStorage;
use crate::models::stage::LIVE_STAGE_ID;
use crate::models::{CreateItem, Item, UpdateItem};
use crate::tap::UserContext;

const KB: u64 = 1024;

/// The media source an uploaded image's type has.
const IMAGE_SOURCE: &str = "image";

/// The longest alternative text, the `image` type's own limit.
pub const MAX_ALT: usize = 1024;

/// The most bytes of images one form may carry: every slot at its cap.
pub const MAX_BYTES: u64 = 2 * 512 * KB + 4 * KB * KB + 256 * KB;

/// `Cache-Control` of a theme image: no shared cache keeps a replaced logo or
/// answers one site's logo under another site's host.
pub const CACHE_CONTROL: &str = "private, max-age=300";

/// One uploaded image a theme prints.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Slot {
    /// The logo, in place of the site's name in the header.
    Logo,
    /// The logo in dark mode; without one, dark mode shows the site's name.
    LogoDark,
    /// The photo under the header, in a theme with a photo header.
    HeaderImage,
    /// The icon browsers show for the site.
    Favicon,
}

impl Slot {
    /// Every slot, in the order the form shows them.
    pub const ALL: [Slot; 4] = [Slot::Logo, Slot::LogoDark, Slot::HeaderImage, Slot::Favicon];

    /// The settings key, and the form field.
    pub fn key(self) -> &'static str {
        match self {
            Slot::Logo => "logo",
            Slot::LogoDark => "logo_dark",
            Slot::HeaderImage => "header_image",
            Slot::Favicon => "favicon",
        }
    }

    /// The slot whose key is `key`.
    pub fn parse(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.key() == key)
    }

    /// What a refusal calls it, at the start of a sentence.
    pub fn label(self) -> &'static str {
        match self {
            Slot::Logo => "The logo",
            Slot::LogoDark => "The dark mode logo",
            Slot::HeaderImage => "The header image",
            Slot::Favicon => "The favicon",
        }
    }

    /// Whether a theme with `options` prints it: a header image only where
    /// the theme lists the `photo` header style, the others everywhere.
    pub fn offered(self, options: &ThemeOptions) -> bool {
        self != Slot::HeaderImage || options.header_style.contains(&HeaderStyle::Photo)
    }

    /// The refusal of a theme that does not offer it.
    pub fn not_offered(self) -> String {
        format!(
            "{} is not used by this theme. Only a theme with a photo header shows a header image.",
            self.label()
        )
    }

    /// The most bytes its file may have.
    pub fn max_bytes(self) -> u64 {
        match self {
            Slot::Logo | Slot::LogoDark => 512 * KB,
            Slot::HeaderImage => 4 * KB * KB,
            Slot::Favicon => 256 * KB,
        }
    }

    fn max_bytes_text(self) -> &'static str {
        match self {
            Slot::Logo | Slot::LogoDark => "512 KB",
            Slot::HeaderImage => "4 MB",
            Slot::Favicon => "256 KB",
        }
    }

    /// The MIME types it takes. SVG is in none, as in every upload.
    pub fn mimes(self) -> &'static [&'static str] {
        match self {
            Slot::Favicon => &["image/png"],
            _ => &["image/png", "image/jpeg", "image/gif", "image/webp"],
        }
    }

    fn check_mime(self, mime: Option<&str>) -> Result<(), String> {
        if mime.is_some_and(|m| self.mimes().contains(&m)) {
            return Ok(());
        }
        Err(match self {
            Slot::Favicon => format!("{} must be a PNG image.", self.label()),
            _ => format!("{} must be a PNG, JPEG, GIF or WebP image.", self.label()),
        })
    }

    fn check_bytes(self, bytes: u64) -> Result<(), String> {
        if bytes <= self.max_bytes() {
            return Ok(());
        }
        Err(format!(
            "{} may be at most {}; this file is {} KB.",
            self.label(),
            self.max_bytes_text(),
            bytes.div_ceil(KB)
        ))
    }

    fn check_pixels(self, size: Option<(u32, u32)>) -> Result<(u32, u32), String> {
        let label = self.label();
        let Some((width, height)) = size.filter(|(w, h)| *w > 0 && *h > 0) else {
            return Err(format!("{label} is an image whose size cannot be read."));
        };
        let (most_wide, most_high) = match self {
            Slot::Logo | Slot::LogoDark => (2000, 1000),
            Slot::HeaderImage => (4000, 2000),
            Slot::Favicon => {
                return if width != height {
                    Err(format!(
                        "{label} must be square; this one is {width} by {height} pixels."
                    ))
                } else if !(32..=512).contains(&width) {
                    Err(format!(
                        "{label} must be 32 to 512 pixels square; this one is {width}."
                    ))
                } else {
                    Ok((width, height))
                };
            }
        };
        if width > most_wide || height > most_high {
            return Err(format!(
                "{label} may be at most {most_wide} by {most_high} pixels; this one is {width} \
                 by {height}."
            ));
        }
        Ok((width, height))
    }

    /// Whether `alt` is what the slot needs: a logo has alternative text, a
    /// header image has it or is `decorative`, a favicon needs none.
    pub fn check_alt(self, alt: &str, decorative: bool) -> Result<(), String> {
        let label = self.label();
        if alt.chars().count() > MAX_ALT {
            return Err(format!(
                "{label} may have at most {MAX_ALT} characters of alternative text."
            ));
        }
        if !alt.trim().is_empty() {
            return Ok(());
        }
        match self {
            Slot::Favicon => Ok(()),
            Slot::HeaderImage if decorative => Ok(()),
            Slot::HeaderImage => Err(format!(
                "{label} needs alternative text, or the decorative box ticked."
            )),
            _ => Err(format!("{label} needs alternative text.")),
        }
    }

    /// The checks of a file about to be uploaded, before it is stored and
    /// before any pixel is decoded: its size, its type from its first bytes,
    /// and its width and height from its header.
    pub fn check_upload(self, data: &[u8]) -> Result<(), String> {
        self.check_bytes(data.len() as u64)?;
        let mime = image::guess_format(data).ok().map(|f| f.to_mime_type());
        self.check_mime(mime)?;
        self.check_pixels(crate::services::image_style::upright_dimensions(data))?;
        Ok(())
    }
}

/// An uploaded image that passes its slot's checks, as a template prints it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThemeImage {
    /// The media item.
    pub media: Uuid,
    /// Its file.
    pub file: Uuid,
    /// The file's place in the store, `local://…` whatever the store is.
    pub uri: String,
    /// The file's MIME type.
    pub mime: String,
    /// Its upright width in pixels.
    pub width: u32,
    /// Its upright height in pixels.
    pub height: u32,
    /// What its `alt` says: empty for a decorative header image.
    pub alt: String,
}

impl ThemeImage {
    /// Its address on the site's own host, whatever public address the file
    /// store has: a theme image is never linked on another origin.
    pub fn src(&self) -> String {
        let path = self.uri.strip_prefix("local://").unwrap_or(&self.uri);
        let encoded: Vec<_> = path.split('/').map(urlencoding::encode).collect();
        format!("/files/{}", encoded.join("/"))
    }

    fn printed(&self) -> Value {
        json!({
            "src": self.src(), "mime": self.mime, "width": self.width, "height": self.height,
            "alt": self.alt,
        })
    }
}

/// A site's uploaded images for the theme it wears, each `None` when it has
/// none or the stored one no longer passes its checks.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ThemeImages {
    slots: [Option<ThemeImage>; 4],
}

impl ThemeImages {
    /// The image in `slot`.
    pub fn get(&self, slot: Slot) -> Option<&ThemeImage> {
        self.slots[slot as usize].as_ref()
    }

    fn set(&mut self, slot: Slot, image: Option<ThemeImage>) {
        self.slots[slot as usize] = image;
    }

    /// What `site_images()` gives a template: each slot's `src`, `mime`,
    /// `width`, `height` and `alt`, or null; `header_image` only with the
    /// `photo` header style in `settings`.
    pub fn printed(&self, settings: &ThemeSettings) -> Value {
        let photo = settings.header_style == Some(HeaderStyle::Photo);
        let mut out = serde_json::Map::new();
        for slot in Slot::ALL {
            let shown = self
                .get(slot)
                .filter(|_| slot != Slot::HeaderImage || photo);
            out.insert(
                slot.key().to_string(),
                shown.map_or(Value::Null, ThemeImage::printed),
            );
        }
        Value::Object(out)
    }
}

/// An image media item with its own file, as [`judge`] reads it.
#[derive(Debug, Clone, sqlx::FromRow)]
struct MediaRow {
    tenant_id: Uuid,
    media: Uuid,
    author_id: Uuid,
    alt: Option<String>,
    file: Uuid,
    uri: String,
    filemime: String,
    filesize: i64,
    width: Option<i32>,
    height: Option<i32>,
}

/// The image media items `wanted` names, each looked up only on the site it
/// is wanted for: live, with its own permanent file on the same site, the
/// first its source field names. An id naming anything else gives no row.
async fn media_rows<'e, E: sqlx::PgExecutor<'e>>(
    executor: E,
    wanted: &[(Uuid, Uuid)],
) -> anyhow::Result<HashMap<(Uuid, Uuid), MediaRow>> {
    if wanted.is_empty() {
        return Ok(HashMap::new());
    }
    let (tenants, ids): (Vec<Uuid>, Vec<Uuid>) = wanted.iter().copied().unzip();
    let rows: Vec<MediaRow> = sqlx::query_as(
        "SELECT DISTINCT i.tenant_id, i.id AS media, i.author_id, i.fields ->> 'alt' AS alt, \
                f.id AS file, f.uri, f.filemime, f.filesize, f.width, f.height \
         FROM unnest($1::uuid[], $2::uuid[]) AS w(tenant_id, id) \
         JOIN item i ON i.id = w.id AND i.tenant_id = w.tenant_id AND i.stage_id = $3 \
         JOIN item_kind k ON k.code = i.kind AND k.name = $4 \
         JOIN item_type t ON t.type = i.type AND t.settings #>> '{media,source}' = $5 \
         CROSS JOIN LATERAL (SELECT i.fields -> (t.settings #>> '{media,source_field}')) AS s(v) \
         JOIN file_managed f ON f.media_id = i.id AND f.tenant_id = i.tenant_id \
              AND f.status = 1 \
              AND f.id::text = CASE jsonb_typeof(s.v) WHEN 'array' THEN s.v ->> 0 \
                                                      ELSE s.v #>> '{}' END",
    )
    .bind(&tenants)
    .bind(&ids)
    .bind(LIVE_STAGE_ID)
    .bind(MEDIA_KIND)
    .bind(IMAGE_SOURCE)
    .fetch_all(executor)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| ((row.tenant_id, row.media), row))
        .collect())
}

/// Whether the media item `row` may stand in `slot`: the one check behind
/// every write, every read and every grant.
fn judge(slot: Slot, row: Option<&MediaRow>, decorative: bool) -> Result<ThemeImage, String> {
    let Some(row) = row else {
        return Err(format!(
            "{} must be an image from this site's own media.",
            slot.label()
        ));
    };
    slot.check_mime(Some(&row.filemime))?;
    slot.check_bytes(u64::try_from(row.filesize).unwrap_or(u64::MAX))?;
    let pixels = |v: Option<i32>| v.and_then(|v| u32::try_from(v).ok());
    let (width, height) = slot.check_pixels(pixels(row.width).zip(pixels(row.height)))?;
    let alt = row.alt.as_deref().unwrap_or_default().trim();
    slot.check_alt(alt, decorative)?;
    Ok(ThemeImage {
        media: row.media,
        file: row.file,
        uri: row.uri.clone(),
        mime: row.filemime.clone(),
        width,
        height,
        alt: if slot == Slot::HeaderImage && decorative {
            String::new()
        } else {
            alt.to_string()
        },
    })
}

/// The slots `settings` fills, each with its media item.
fn filled(settings: &ThemeSettings) -> impl Iterator<Item = (Slot, Uuid)> + '_ {
    Slot::ALL
        .into_iter()
        .filter_map(|slot| Some((slot, settings.image(slot)?)))
}

fn images_from(
    tenant: Uuid,
    settings: &ThemeSettings,
    rows: &HashMap<(Uuid, Uuid), MediaRow>,
) -> ThemeImages {
    let mut images = ThemeImages::default();
    for (slot, id) in filled(settings) {
        let row = rows.get(&(tenant, id));
        images.set(
            slot,
            judge(slot, row, settings.header_image_decorative).ok(),
        );
    }
    images
}

/// The images `settings` names that pass their checks now, for `tenant`.
///
/// # Errors
///
/// A statement's failure.
pub async fn resolve(
    pool: &sqlx::PgPool,
    tenant: Uuid,
    settings: &ThemeSettings,
) -> anyhow::Result<ThemeImages> {
    let wanted: Vec<_> = filled(settings).map(|(_, id)| (tenant, id)).collect();
    Ok(images_from(
        tenant,
        settings,
        &media_rows(pool, &wanted).await?,
    ))
}

/// Give every site of `map` the images its settings name that pass their
/// checks: one query for all of them, none when no site has any.
pub(super) async fn resolve_map(pool: &sqlx::PgPool, map: &mut ThemeMap) -> anyhow::Result<()> {
    let wanted: Vec<_> = map
        .sites
        .iter()
        .flat_map(|(tenant, site)| filled(&site.settings).map(|(_, id)| (*tenant, id)))
        .collect();
    map.image_items = wanted.iter().map(|(_, id)| *id).collect();
    if wanted.is_empty() {
        return Ok(());
    }
    let rows = media_rows(pool, &wanted).await?;
    for (tenant, site) in &mut map.sites {
        if filled(&site.settings).next().is_some() {
            site.images = images_from(*tenant, &site.settings, &rows).into();
        }
    }
    Ok(())
}

/// `settings` without the images that no longer pass their checks, for a
/// screen that saves them back beside a change of its own: an image deleted
/// from the media library must not block a change of colour.
///
/// # Errors
///
/// A statement's failure.
pub async fn retain_valid(
    pool: &sqlx::PgPool,
    tenant: Uuid,
    settings: &mut ThemeSettings,
) -> anyhow::Result<()> {
    if filled(settings).next().is_none() {
        return Ok(());
    }
    let images = resolve(pool, tenant, settings).await?;
    drop_dead(settings, &images);
    Ok(())
}

/// The settings that only name `settings`' images, and the header style that
/// shows a header image; every other option is left to the theme. What putting
/// a theme's own settings back keeps.
pub fn images_only(settings: &ThemeSettings) -> Value {
    let mut out = serde_json::Map::new();
    for (slot, id) in filled(settings) {
        out.insert(slot.key().to_string(), json!(id));
    }
    if settings.header_image_decorative {
        out.insert(HEADER_IMAGE_DECORATIVE.to_string(), json!(true));
    }
    if settings.header_image.is_some() && settings.header_style == Some(HeaderStyle::Photo) {
        out.insert("header_style".to_string(), json!("photo"));
    }
    Value::Object(out)
}

fn drop_dead(settings: &mut ThemeSettings, images: &ThemeImages) {
    for slot in Slot::ALL {
        if images.get(slot).is_none() {
            settings.set_image(slot, None);
        }
    }
}

/// Whether `file` is, at this moment, an image of the theme `tenant` wears:
/// named by its settings for that theme and passing its slot's checks. The
/// theme map says whether it could be, so a request for any other file costs
/// no query. Which theme the site wears, its settings and the media item are
/// then read again, so a file stops being served with the write that takes it
/// off or that changes the theme, whatever this server's map still holds.
///
/// # Errors
///
/// A statement's failure.
pub async fn granted(
    pool: &sqlx::PgPool,
    engine: &ThemeEngine,
    tenant: Uuid,
    file: Uuid,
) -> anyhow::Result<bool> {
    let map = engine.map();
    let images = &map.site(tenant).images;
    let held: Vec<(Slot, Uuid)> = Slot::ALL
        .into_iter()
        .filter_map(|slot| Some((slot, images.get(slot)?)))
        .filter(|(_, image)| image.file == file)
        .map(|(slot, image)| (slot, image.media))
        .collect();
    if held.is_empty() {
        return Ok(false);
    }
    let stored = super::choice::worn_settings(pool, &engine.themes(), tenant).await?;
    let values = &stored["values"];
    let decorative = values[HEADER_IMAGE_DECORATIVE] == Value::Bool(true);
    let wanted: Vec<_> = held.iter().map(|(_, media)| (tenant, *media)).collect();
    let rows = media_rows(pool, &wanted).await?;
    Ok(held.into_iter().any(|(slot, media)| {
        image_id(values, slot) == Some(media)
            && judge(slot, rows.get(&(tenant, media)), decorative).is_ok_and(|now| now.file == file)
    }))
}

/// The media item a stored `values` object names for `slot`.
fn image_id(values: &Value, slot: Slot) -> Option<Uuid> {
    values.get(slot.key())?.as_str()?.parse().ok()
}

/// Why one slot was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct Refusal {
    /// The slot at fault.
    pub slot: Slot,
    /// What is wrong with it, for the person who asked.
    pub message: String,
}

impl From<Refusal> for WriteError {
    fn from(refusal: Refusal) -> Self {
        WriteError::Refused(refusal.message)
    }
}

/// Why a save of images was refused.
#[derive(Debug, thiserror::Error)]
pub enum SaveError {
    /// One slot's image or its alternative text.
    #[error(transparent)]
    Slot(#[from] Refusal),
    /// The write as a whole ([`WriteError`]).
    #[error(transparent)]
    Write(#[from] WriteError),
}

impl From<anyhow::Error> for SaveError {
    fn from(e: anyhow::Error) -> Self {
        Self::Write(WriteError::Storage(e))
    }
}

impl From<sqlx::Error> for SaveError {
    fn from(e: sqlx::Error) -> Self {
        Self::from(anyhow::Error::from(e))
    }
}

/// Check the images `settings` names for `tenant` inside the write's own
/// transaction. `kept` is the value the write replaces: a site role may keep
/// a media item it names, and otherwise may name only one `user` authored, so
/// an owner cannot publish another person's private upload by guessing its
/// id. A network administrator may name any of the site's.
///
/// # Errors
///
/// The first slot refused, or a statement's failure.
pub(super) async fn check_in(
    conn: &mut sqlx::PgConnection,
    tenant: Uuid,
    writer: Writer,
    user: Option<Uuid>,
    settings: &ThemeSettings,
    kept: Option<&Value>,
) -> Result<(), SaveError> {
    let wanted: Vec<_> = filled(settings).map(|(_, id)| (tenant, id)).collect();
    let rows = media_rows(&mut *conn, &wanted).await?;
    let kept = kept.map_or(&Value::Null, |v| &v["values"]);
    for (slot, id) in filled(settings) {
        let refusal = |message| Refusal { slot, message };
        let row = rows.get(&(tenant, id));
        judge(slot, row, settings.header_image_decorative).map_err(refusal)?;
        let kept = Slot::ALL.iter().any(|s| image_id(kept, *s) == Some(id));
        let own = row.is_some_and(|r| Some(r.author_id) == user);
        if writer == Writer::SiteRole && !kept && !own {
            return Err(refusal(format!(
                "{} is an image someone else added; upload your own copy.",
                slot.label()
            ))
            .into());
        }
    }
    Ok(())
}

/// Whether `value`, a stored `theme_settings.*` value, names an image or says
/// one is decorative: a configuration import saves it after the items it may
/// name.
pub fn names_images(key: &str, value: &Value) -> bool {
    key.starts_with(SETTINGS_PREFIX) && !image_values(value).is_empty()
}

/// The image settings of a stored `theme_settings.*` value, and no others.
fn image_values(stored: &Value) -> serde_json::Map<String, Value> {
    Slot::ALL
        .iter()
        .map(|slot| slot.key())
        .chain([HEADER_IMAGE_DECORATIVE])
        .filter_map(|key| Some((key.to_string(), stored["values"].get(key)?.clone())))
        .collect()
}

/// Store the `theme_settings.*` value a configuration import writes for
/// `tenant`, its image settings checked in the same transaction as a save by a
/// network administrator checks them. The rest of the value is read leniently,
/// as it always was, and so is whether a theme not among `themes` has a slot:
/// a set may be imported before its theme is installed.
///
/// # Errors
///
/// The first image setting refused, or a statement's failure.
pub async fn import(
    pool: &sqlx::PgPool,
    themes: &[ThemeInfo],
    tenant: Uuid,
    key: &str,
    value: &Value,
) -> anyhow::Result<()> {
    let name = key.strip_prefix(SETTINGS_PREFIX).unwrap_or_default();
    let schema = match themes.iter().find(|t| t.machine_name == name) {
        Some(theme) => theme.schema.clone(),
        None => {
            let mut any = ThemeSchema::default();
            any.options.header_style.push(HeaderStyle::Photo);
            any
        }
    };
    let settings = ThemeSettings::validate(&schema, &Value::Object(image_values(value)))
        .map_err(|e| anyhow::anyhow!(e.message))?;
    let mut tx = pool.begin().await?;
    super::site_theme::lock(&mut tx, tenant).await?;
    check_in(&mut tx, tenant, Writer::NetworkAdmin, None, &settings, None)
        .await
        .map_err(|e| match e {
            SaveError::Write(WriteError::Storage(e)) => e,
            refused => anyhow::anyhow!(refused.to_string()),
        })?;
    crate::models::SiteConfig::set_in(&mut *tx, key, value.clone(), tenant).await?;
    tx.commit().await?;
    Ok(())
}

/// What a save does to one slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// Put the uploaded file `file` in it, as a new media item.
    Upload {
        /// A temporary file the acting user uploaded.
        file: Uuid,
        /// The media item's alternative text.
        alt: String,
        /// The header image is decoration.
        decorative: bool,
    },
    /// Keep its image, with this alternative text.
    Describe {
        /// The media item's alternative text.
        alt: String,
        /// The header image is decoration.
        decorative: bool,
    },
    /// Leave it empty.
    Remove,
}

/// Who saves, for which site, into which theme's settings.
#[derive(Debug, Clone, Copy)]
pub struct Saving<'a> {
    /// The site, which must be the one writes are made to
    /// ([`crate::tenant_scope::write_tenant`]).
    pub tenant: Uuid,
    /// What the person may write.
    pub writer: Writer,
    /// The person.
    pub user: Uuid,
    /// The theme whose settings hold the images.
    pub theme: &'a ThemeInfo,
    /// The media items of other people the person may edit: only one of these,
    /// or one the person added, can be described anew.
    pub may_edit: &'a [Uuid],
    /// What decides a new description of a moderated image. Without it a save
    /// can describe none.
    pub moderation: Option<Moderation<'a>>,
}

/// The rules a moderated media item is described by.
#[derive(Debug, Clone, Copy)]
pub struct Moderation<'a> {
    /// The person, with the transitions they hold.
    pub user: &'a UserContext,
    /// The workflow of every moderated type
    /// ([`ItemService::moderation_type_workflows`]).
    pub workflows: &'a [(String, ModerationWorkflow)],
}

/// What a save left behind it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Saved {
    /// The media items written: what holds a copy of one drops it.
    pub written: Vec<Uuid>,
    /// The media items the save replaced or removed and the settings no longer
    /// name, for [`release`].
    pub replaced: Vec<Uuid>,
}

/// The image media type an upload becomes: `image` as the Media plugin ships
/// it, else the first by name with an image source; `None` with no such type,
/// which is a site whose Media plugin is off.
///
/// # Errors
///
/// A statement's failure.
pub async fn image_type<'e, E: sqlx::PgExecutor<'e>>(
    executor: E,
) -> anyhow::Result<Option<(String, MediaTypeSettings)>> {
    let row: Option<(String, Value)> = sqlx::query_as(
        "SELECT type, settings FROM item_type \
         WHERE kind = $1 AND settings #>> '{media,source}' = $2 \
         ORDER BY type <> $2, type LIMIT 1",
    )
    .bind(MEDIA_KIND)
    .bind(IMAGE_SOURCE)
    .fetch_optional(executor)
    .await?;
    Ok(row.and_then(|(name, settings)| Some((name, MediaTypeSettings::of(&settings)?))))
}

/// Save `changes` to a site's theme images: make a media item of each
/// uploaded file, write the alternative texts, check every image the settings
/// then name, and store the settings, in one transaction. Nothing is written
/// when anything is refused.
///
/// # Errors
///
/// The slot at fault, a theme the site may not choose, or a failure to store.
pub async fn save(
    pool: &sqlx::PgPool,
    engine: &ThemeEngine,
    storage: &dyn FileStorage,
    saving: Saving<'_>,
    changes: &[(Slot, Change)],
) -> Result<Saved, SaveError> {
    let Saving {
        tenant,
        writer,
        user: _,
        theme,
        may_edit: _,
        moderation: _,
    } = saving;
    if tenant != crate::tenant_scope::write_tenant() {
        return Err(
            anyhow::anyhow!("a theme image saved for a site the request is not for").into(),
        );
    }
    let name = theme.machine_name.as_str();
    super::choice::check_stored_choice(pool, &engine.themes(), tenant, name).await?;
    for (slot, _) in changes {
        if !slot.offered(&theme.schema.options) {
            return Err(Refusal {
                slot: *slot,
                message: slot.not_offered(),
            }
            .into());
        }
    }

    // Read before any lock is taken: the file store may be a slow remote one,
    // and every other theme write on this server waits for the lock below.
    let mut uploads: HashMap<Slot, NewMedia> = HashMap::new();
    for (slot, change) in changes {
        if let Change::Upload { file, .. } = change {
            uploads.insert(*slot, new_media(pool, storage, *slot, *file).await?);
        }
    }

    let mut saved = Saved::default();
    {
        let _applying = engine.lock_applying().await;
        let mut tx = pool.begin().await?;
        // Takes the site's theme lock, so the settings read below are the
        // ones the write replaces.
        super::site_theme::record(&mut tx, tenant, None).await?;
        let key = format!("{SETTINGS_PREFIX}{name}");
        let stored: Option<Value> =
            sqlx::query_scalar("SELECT value FROM site_config WHERE tenant_id = $1 AND key = $2")
                .bind(tenant)
                .bind(&key)
                .fetch_optional(&mut *tx)
                .await?;
        let mut settings = match &stored {
            Some(stored) => ThemeSettings::read(&theme.schema, stored).0,
            None => theme.schema.defaults.clone(),
        };
        // What the save takes out of the slots it changes.
        let before: Vec<Uuid> = changes
            .iter()
            .filter(|(_, change)| !matches!(change, Change::Describe { .. }))
            .filter_map(|(slot, _)| settings.image(*slot))
            .collect();
        // An image that stopped passing leaves the settings with this save: it
        // is not shown, so the person saving could not be asked about it. Its
        // media item stays, unless its own slot is one the save changes.
        let wanted: Vec<_> = filled(&settings).map(|(_, id)| (tenant, id)).collect();
        let rows = media_rows(&mut *tx, &wanted).await?;
        let usable = images_from(tenant, &settings, &rows);
        drop_dead(&mut settings, &usable);

        for (slot, change) in changes {
            apply(
                &mut tx,
                storage,
                saving,
                &mut settings,
                *slot,
                change,
                uploads.remove(slot),
                &mut saved,
            )
            .await?;
        }
        check_in(
            &mut tx,
            tenant,
            writer,
            Some(saving.user),
            &settings,
            stored.as_ref(),
        )
        .await?;
        super::choice::store_settings_in(
            &mut tx,
            tenant,
            theme,
            &settings,
            &format!("Saved the images for {name}"),
        )
        .await?;
        tx.commit().await?;
        let now: HashSet<Uuid> = filled(&settings).map(|(_, id)| id).collect();
        saved.replaced = before.into_iter().filter(|id| !now.contains(id)).collect();
        super::choice::rebuild_locked(pool, engine).await;
    }
    super::choice::announce();
    Ok(saved)
}

/// Make one `change` in `settings`, writing the media item it needs: the one
/// `upload` holds, for an upload.
#[allow(clippy::too_many_arguments)] // One change's every input; a struct would only rename them.
async fn apply(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    storage: &dyn FileStorage,
    saving: Saving<'_>,
    settings: &mut ThemeSettings,
    slot: Slot,
    change: &Change,
    upload: Option<NewMedia>,
    saved: &mut Saved,
) -> Result<(), SaveError> {
    let refusal = |message: String| Refusal { slot, message };
    let header = slot == Slot::HeaderImage;
    match change {
        Change::Remove => {
            settings.set_image(slot, None);
            if header {
                settings.header_image_decorative = false;
            }
        }
        Change::Upload {
            file,
            alt,
            decorative,
        } => {
            let alt = alt.trim();
            slot.check_alt(alt, *decorative).map_err(refusal)?;
            let upload = upload.context("an upload whose metadata was not read")?;
            let decorative_item = header && *decorative;
            let id = create_media(
                tx,
                storage,
                saving,
                slot,
                *file,
                upload,
                alt,
                decorative_item,
            )
            .await?;
            saved.written.push(id);
            settings.set_image(slot, Some(id));
            if header {
                // Only the photo header shows it, and no screen sets the style.
                settings.header_style = Some(HeaderStyle::Photo);
                settings.header_image_decorative = *decorative;
            }
        }
        Change::Describe { alt, decorative } => {
            let Some(id) = settings.image(slot) else {
                return Ok(());
            };
            let alt = alt.trim();
            slot.check_alt(alt, *decorative).map_err(refusal)?;
            if header {
                settings.header_image_decorative = *decorative;
            }
            match describe_media(tx, saving, id, alt, header.then_some(*decorative)).await? {
                Described::Written => saved.written.push(id),
                Described::Already => {}
                Described::Moderated => {
                    return Err(refusal(format!(
                        "{} is a moderated image whose text cannot be changed here; edit its \
                         media item, or upload a new copy.",
                        slot.label()
                    ))
                    .into());
                }
                Described::NotTheirs => {
                    return Err(refusal(format!(
                        "{} is an image someone else added, which you may not edit; upload your \
                         own copy.",
                        slot.label()
                    ))
                    .into());
                }
            }
        }
    }
    Ok(())
}

/// The media item an upload becomes, before it is stored: its type, and its
/// fields with what the file says of itself.
struct NewMedia {
    item_type: String,
    settings: MediaTypeSettings,
    fields: Value,
}

/// Read what the media item of the uploaded `file` will hold. The file is
/// checked to be the person's own when the item is made.
async fn new_media(
    pool: &sqlx::PgPool,
    storage: &dyn FileStorage,
    slot: Slot,
    file: Uuid,
) -> Result<NewMedia, SaveError> {
    let mut conn = pool.acquire().await?;
    let Some((item_type, settings)) = image_type(&mut *conn).await? else {
        return Err(Refusal {
            slot,
            message: "Images need the Media plugin, which is off on this site.".to_string(),
        }
        .into());
    };
    let mut fields = json!({ settings.source_field.as_str(): file.to_string() });
    media::fill_metadata(&mut conn, Some(storage), &settings, &mut fields, None).await?;
    Ok(NewMedia {
        item_type,
        settings,
        fields,
    })
}

/// Make the uploaded file `file` a media item of the site, authored by the
/// person who uploaded it, unpublished, in the caller's transaction: the file
/// becomes the item's own and permanent, as every media item's does
/// ([`media::adopt_files`]).
#[allow(clippy::too_many_arguments)] // One item's every input; a struct would only rename them.
async fn create_media(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    storage: &dyn FileStorage,
    saving: Saving<'_>,
    slot: Slot,
    file: Uuid,
    upload: NewMedia,
    alt: &str,
    decorative: bool,
) -> Result<Uuid, SaveError> {
    let NewMedia {
        item_type,
        settings: media_settings,
        mut fields,
    } = upload;
    // The person's own upload, not yet anyone's: an id guessed or replayed
    // from elsewhere names nothing here.
    let filename: Option<String> = sqlx::query_scalar(
        "SELECT filename FROM file_managed \
         WHERE id = $1 AND tenant_id = $2 AND owner_id = $3 AND media_id IS NULL FOR UPDATE",
    )
    .bind(file)
    .bind(saving.tenant)
    .bind(saving.user)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(filename) = filename else {
        return Err(Refusal {
            slot,
            message: format!("{} must be a file you just uploaded.", slot.label()),
        }
        .into());
    };
    if !alt.is_empty() {
        fields["alt"] = json!(alt);
    }
    if decorative {
        fields["decorative"] = json!(true);
    }
    let id = Uuid::now_v7();
    let input = CreateItem {
        item_type,
        title: filename.chars().take(255).collect(),
        author_id: saving.user,
        status: Some(0),
        promote: Some(0),
        sticky: Some(0),
        fields: Some(fields),
        stage_id: Some(LIVE_STAGE_ID),
        language: None,
        log: Some("Uploaded for the site's theme".to_string()),
    };
    let refs = FileReferences {
        uris: Vec::new(),
        ids: vec![file],
    };
    let adoption = Adoption {
        storage: Some(storage),
        media: Some(&media_settings),
    };
    Item::create_in(
        tx,
        id,
        input,
        Some(&refs),
        None,
        None,
        None,
        None,
        Some(adoption),
    )
    .await?;
    Ok(id)
}

/// What became of a request to describe a media item.
enum Described {
    /// It says so now.
    Written,
    /// It said so already, or is gone.
    Already,
    /// Another person's, which this one may not edit: nothing was written.
    NotTheirs,
    /// Moderated, and its workflow does not let this person change the text
    /// its site shows, or a draft of it is waiting: nothing was written.
    Moderated,
}

/// Write the media item `id`'s alternative text, and whether it is decorative
/// when given, as a revision by the person who saves.
async fn describe_media(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    saving: Saving<'_>,
    id: Uuid,
    alt: &str,
    decorative: Option<bool>,
) -> anyhow::Result<Described> {
    let Some((mut fields, author)) = sqlx::query_as::<_, (Value, Uuid)>(
        "SELECT fields, author_id FROM item WHERE id = $1 FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?
    else {
        return Ok(Described::Already);
    };
    let before = fields.clone();
    if fields["alt"].as_str().unwrap_or_default().trim() != alt {
        fields["alt"] = json!(alt);
    }
    if let Some(decorative) = decorative
        && (fields["decorative"] == Value::Bool(true)) != decorative
    {
        fields["decorative"] = json!(decorative);
    }
    // Indexing a missing key above reads null and writes nothing.
    if fields == before {
        return Ok(Described::Already);
    }
    if author != saving.user && !saving.may_edit.contains(&id) {
        return Ok(Described::NotTheirs);
    }
    let Some(rules) = saving.moderation else {
        anyhow::bail!("a theme image described without the rules of its type");
    };
    let Some(item) = Item::lock_row(tx, id).await? else {
        return Ok(Described::Already);
    };
    let workflow = rules
        .workflows
        .iter()
        .find_map(|(of, workflow)| (*of == item.item_type).then_some(workflow));
    let decided = match workflow {
        None => None,
        Some(workflow) => {
            // The save writes the row, so a draft ahead of it would stop being
            // the latest version; and one that has to wait as a draft is not
            // what the person sees this form do.
            let latest = Item::latest_revision(&mut **tx, id).await?;
            if latest.as_ref().map(|r| r.id) != item.current_revision_id {
                return Ok(Described::Moderated);
            }
            let from = ItemService::moderation_state_of(workflow, &item, latest.as_ref());
            let row = moderation::Row {
                status: item.status,
                content: (),
            };
            let request = moderation::Request::Unnamed;
            match moderation::apply_save(workflow, &from, request, rules.user, row, ()) {
                Ok(saved) if !saved.forward => Some(saved),
                _ => return Ok(Described::Moderated),
            }
        }
    };
    let state = decided.as_ref().map(|saved| saved.state.as_str());
    let input = UpdateItem {
        title: None,
        status: decided.as_ref().map(|saved| saved.row.status),
        promote: None,
        sticky: None,
        fields: Some(fields),
        log: Some("Described on the appearance page".to_string()),
        stage_id: None,
        author_id: None,
        created: None,
    };
    let written =
        Item::update_in(tx, id, saving.user, input, None, state, None, None, None).await?;
    Ok(if written {
        Described::Written
    } else {
        Described::Already
    })
}

/// The media items the settings of `theme` name on `tenant`, usable or not.
///
/// # Errors
///
/// A statement's failure.
pub async fn named(pool: &sqlx::PgPool, tenant: Uuid, theme: &str) -> anyhow::Result<Vec<Uuid>> {
    let key = format!("{SETTINGS_PREFIX}{theme}");
    let stored = crate::models::SiteConfig::get_own_for_tenant(pool, &key, tenant).await?;
    let values = stored.as_ref().map_or(&Value::Null, |v| &v["values"]);
    let mut ids: Vec<Uuid> = Slot::ALL
        .into_iter()
        .filter_map(|slot| image_id(values, slot))
        .collect();
    ids.sort();
    ids.dedup();
    Ok(ids)
}

/// Delete the replaced media items of `ids` that nothing uses any more, with
/// their files, and return those deleted. One is kept when it is published,
/// when an item references it or its file, or when the settings the site
/// saved for any theme name it. A revision of the site's theme kept as
/// history is not a use: an earlier look brought back shows no image where
/// one was deleted.
///
/// # Errors
///
/// A statement's failure. A file whose bytes cannot be removed is logged and
/// left, served to no one but its uploader.
pub async fn release(
    pool: &sqlx::PgPool,
    files: &crate::file::FileService,
    tenant: Uuid,
    ids: &[Uuid],
) -> anyhow::Result<Vec<Uuid>> {
    let mut deleted = Vec::new();
    let keys: Vec<String> = Slot::ALL.iter().map(|s| s.key().to_string()).collect();
    for id in ids {
        let mut tx = pool.begin().await?;
        // Every write of the site's theme settings holds this lock from its
        // check of the images to its commit, so one that names the item is
        // seen below, and a later one finds it gone.
        super::site_theme::lock(&mut tx, tenant).await?;
        // Locked before it is looked at, so an item that starts to reference
        // it has committed or waits.
        sqlx::query("SELECT 1 FROM item WHERE id = $1 FOR UPDATE")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        let unused: Option<Uuid> = sqlx::query_scalar(
            "SELECT i.id FROM item i JOIN item_kind k ON k.code = i.kind AND k.name = $3 \
             WHERE i.id = $1 AND i.tenant_id = $2 AND i.status = 0 \
               AND NOT EXISTS (SELECT 1 FROM item_reference r WHERE r.target_id = i.id) \
               AND NOT EXISTS (SELECT 1 FROM file_managed f \
                               JOIN file_reference r ON r.file_id = f.id \
                               WHERE f.media_id = i.id AND r.item_id <> i.id) \
               AND NOT EXISTS (SELECT 1 FROM site_config c, unnest($5::text[]) AS s(slot) \
                               WHERE c.tenant_id = i.tenant_id AND starts_with(c.key, $4) \
                                 AND c.value -> 'values' ->> s.slot = i.id::text)",
        )
        .bind(id)
        .bind(tenant)
        .bind(MEDIA_KIND)
        .bind(SETTINGS_PREFIX)
        .bind(&keys)
        .fetch_optional(&mut *tx)
        .await?;
        if unused.is_none() {
            continue;
        }
        let own: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM file_managed WHERE media_id = $1")
            .bind(id)
            .fetch_all(&mut *tx)
            .await?;
        if !Item::delete_in(&mut tx, *id).await? {
            continue;
        }
        tx.commit().await?;
        deleted.push(*id);
        for file in own {
            if let Err(error) = files.delete(file).await {
                tracing::warn!(%file, %error, "a replaced theme image's file was not removed");
            }
        }
    }
    Ok(deleted)
}

impl From<SettingsError> for SaveError {
    fn from(e: SettingsError) -> Self {
        Self::Write(WriteError::Refused(e.message))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn row() -> MediaRow {
        MediaRow {
            tenant_id: Uuid::nil(),
            media: Uuid::now_v7(),
            author_id: Uuid::nil(),
            alt: Some(" Our mark ".to_string()),
            file: Uuid::now_v7(),
            uri: "local://2026/12/a b#c.png".to_string(),
            filemime: "image/png".to_string(),
            filesize: 1000,
            width: Some(64),
            height: Some(64),
        }
    }

    #[test]
    fn an_image_is_linked_on_the_sites_own_origin_with_its_path_encoded() {
        let image = judge(Slot::Logo, Some(&row()), false).unwrap();
        assert_eq!(image.src(), "/files/2026/12/a%20b%23c.png");
        assert_eq!(image.alt, "Our mark");
    }

    #[test]
    fn an_image_whose_size_was_never_recorded_is_refused() {
        for (width, height) in [(None, None), (Some(0), Some(10)), (Some(-1), Some(10))] {
            let row = MediaRow {
                width,
                height,
                ..row()
            };
            assert!(judge(Slot::Logo, Some(&row), false).is_err());
        }
    }

    #[test]
    fn a_header_image_prints_only_with_the_photo_header() {
        let mut settings = ThemeSettings::kernel_defaults();
        let mut images = ThemeImages::default();
        for slot in Slot::ALL {
            images.set(slot, judge(slot, Some(&row()), false).ok());
        }
        assert!(images.printed(&settings)["header_image"].is_null());
        assert_eq!(images.printed(&settings)["logo"]["alt"], "Our mark");
        settings.header_style = Some(HeaderStyle::Photo);
        assert_eq!(images.printed(&settings)["header_image"]["width"], 64);
    }

    #[test]
    fn an_upload_is_checked_from_its_header() {
        let mut png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(image::RgbImage::new(40, 40))
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let png = png.into_inner();
        for slot in Slot::ALL {
            slot.check_upload(&png).unwrap();
            assert!(slot.check_upload(b"<svg/>").is_err());
        }
        // The size is known from the first chunk alone; nothing is decoded.
        let mut huge = png.clone();
        huge[16..20].copy_from_slice(&60_000u32.to_be_bytes());
        let crc = {
            let mut crc = !0u32;
            for byte in &huge[12..29] {
                crc ^= u32::from(*byte);
                for _ in 0..8 {
                    crc = (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg());
                }
            }
            !crc
        };
        huge[29..33].copy_from_slice(&crc.to_be_bytes());
        let refusal = Slot::HeaderImage.check_upload(&huge).unwrap_err();
        assert!(refusal.contains("60000 by 40"), "{refusal}");
    }
}
