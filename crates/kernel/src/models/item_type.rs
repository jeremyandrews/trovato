//! ItemType model and CRUD operations.
//!
//! Content types define the structure of items (fields, settings, etc.).
//!
//! Two tables hold them (hosted tenancy part S5, `docs/design/hosted-tenancy.md`,
//! "What S5 built"). `item_type` holds the catalogue, the types the kernel and
//! the plugins ship, and the main site's templates, which its column
//! `template` marks. `site_item_type` holds every site's own types, the main
//! site's copies of catalogue types included.
//!
//! **A site reads its own type of a name, else the catalogue's; the main site
//! reads its templates too.** The site is the request's, and the main site
//! outside a request ([`crate::tenant_scope::write_tenant`]). In Rust that is
//! [`ItemType::find_by_type`] and [`ItemType::list`]; in SQL it is the database
//! functions `item_type_of(tenant, type)` and `item_types_of(tenant)`, which a
//! statement over items joins as
//! `JOIN LATERAL item_type_of(i.tenant_id, i.type) t ON TRUE`. No other code
//! reads the two tables: `definitions_read_by_site_test` fails when some does.
//!
//! **A write never touches the catalogue.** The first change a site makes to a
//! catalogue type gives it a copy, which is what changes
//! ([`ItemType::open_for_write`]); the main site changes a template in place.
//! [`ItemType::restore`] takes a copy away again.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sqlx::{AssertSqlSafe, PgPool};
use uuid::Uuid;

use crate::content::unique_check;

/// Content type record.
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct ItemType {
    /// Machine name (e.g., "blog", "page").
    /// Note: Database column is "type", queries must use "type as type_name" alias.
    #[serde(rename = "type")]
    pub type_name: String,

    /// Human-readable label.
    pub label: String,

    /// Description for admin UI.
    pub description: Option<String>,

    /// Whether items of this type have a title field.
    pub has_title: bool,

    /// Custom label for the title field.
    pub title_label: Option<String>,

    /// Plugin that defines this content type.
    pub plugin: String,

    /// Field definitions and other type settings.
    pub settings: serde_json::Value,

    /// What the type's items are (`content`, `comment`, `tag`, `form` or
    /// `profile`, see [`crate::content::kind`]). Set when the type
    /// is created; it cannot change once the type has items. Read as
    /// `content` when absent from a config file.
    #[serde(default = "default_kind")]
    pub kind: String,
}

/// The kind of a type that names none: `content`.
fn default_kind() -> String {
    crate::content::kind::CONTENT_KIND.to_string()
}

/// A site's own type, with its site.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct SiteItemType {
    /// The site that owns the type.
    pub tenant_id: Uuid,
    /// The type itself.
    #[sqlx(flatten)]
    pub item_type: ItemType,
}

/// A row of `item_type`, with whether it is one of the main site's templates.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct SharedItemType {
    /// Whether only the main site reads the row: a type written there, which a
    /// new site is given a copy of. A catalogue type otherwise.
    pub template: bool,
    /// The type itself.
    #[sqlx(flatten)]
    pub item_type: ItemType,
}

/// A type as a site reads it, with the row it is read from.
#[derive(sqlx::FromRow)]
pub struct VisibleItemType {
    /// Whether it is the site's own row (`site_item_type`) and not a shared one.
    pub own: bool,
    /// Whether it is a shared row that only the main site reads
    /// ([`SharedItemType::template`]).
    pub template: bool,
    /// The type itself.
    #[sqlx(flatten)]
    pub item_type: ItemType,
}

/// A type opened for a change by [`ItemType::open_for_write`], its row locked.
pub struct OpenedItemType {
    /// The site whose own row (`site_item_type`) takes the change; `None` for
    /// a template of the main site's, whose row is in `item_type`.
    pub site: Option<Uuid>,
    /// The row as it stands.
    pub row: ItemType,
    /// Whether the row is a copy made just now, in this transaction. A change
    /// that leaves it as the catalogue has it need not be kept
    /// ([`OpenedItemType::unchanged_by`]).
    pub copied: bool,
}

impl OpenedItemType {
    /// Whether `written` is a copy made just now that says what the catalogue
    /// says: the caller then rolls back, and the site goes on without a copy.
    pub fn unchanged_by(&self, written: &ItemType) -> bool {
        self.copied && self.row.same_definition(written)
    }
}

/// Input for creating a new content type.
#[derive(Debug, Clone, Deserialize)]
pub struct CreateItemType {
    pub type_name: String,
    pub label: String,
    pub description: Option<String>,
    pub has_title: Option<bool>,
    pub title_label: Option<String>,
    pub plugin: String,
    pub settings: Option<serde_json::Value>,
    /// The kind of the type's items (see [`ItemType::kind`]); `content` when
    /// absent. A type a site writes itself is content.
    #[serde(default = "default_kind")]
    pub kind: String,
}

impl ItemType {
    /// Whether `other` defines the type as this does, whatever either records
    /// of a plugin's declaration ([`crate::content::declared`]).
    pub fn same_definition(&self, other: &Self) -> bool {
        let plain = |settings: &serde_json::Value| {
            let mut settings = settings.clone();
            crate::content::declared::strip_type_settings(&mut settings);
            settings
        };
        self.label == other.label
            && self.description == other.description
            && self.has_title == other.has_title
            && self.title_label == other.title_label
            && self.kind == other.kind
            && plain(&self.settings) == plain(&other.settings)
    }

    /// Whether an item's search vector (`item_search_vector`) is the same under
    /// `other` as under this: only then may a change from one to the other
    /// leave the vectors stored as they are. A field newly limited to see is in
    /// them until they are built again. What a field's value must be (its
    /// `constraints`) is not read for them.
    pub(crate) fn indexed_as(&self, other: &Self) -> bool {
        self.kind == other.kind && Self::indexed_alike(&self.settings, &other.settings)
    }

    /// [`Self::indexed_as`] for two settings of one type.
    fn indexed_alike(one: &serde_json::Value, other: &serde_json::Value) -> bool {
        let read = |settings: &serde_json::Value| {
            let mut settings = settings.clone();
            crate::content::declared::strip_type_settings(&mut settings);
            let fields = settings
                .get_mut("fields")
                .and_then(serde_json::Value::as_array_mut);
            for field in fields.into_iter().flatten() {
                let Some(field) = field.as_object_mut() else {
                    continue;
                };
                let own = field.get_mut("settings");
                if let Some(own) = own.and_then(serde_json::Value::as_object_mut) {
                    own.remove("constraints");
                    if own.is_empty() {
                        field.remove("settings");
                    }
                }
            }
            ["fields", "search", "has_page", "media"].map(|key| settings.get(key).cloned())
        };
        read(one) == read(other)
    }

    /// The SHA-256 of the definition, without what is recorded of a plugin's
    /// declaration: what `template_origin` holds of a copied template.
    pub fn definition_sha256(&self) -> String {
        let mut settings = self.settings.clone();
        crate::content::declared::strip_type_settings(&mut settings);
        crate::canonical::sha256_hex(&serde_json::json!({
            "type": self.type_name,
            "label": self.label,
            "description": self.description,
            "has_title": self.has_title,
            "title_label": self.title_label,
            "kind": self.kind,
            "settings": settings,
        }))
    }

    /// Refuse a written row of kind media whose `settings.media` names no
    /// known source or source field
    /// ([`crate::content::media::check_type_settings`]): what a writer that
    /// merges into a stored definition (keeping its kind, patching its
    /// settings, changing its fields) checks before it commits.
    ///
    /// # Errors
    ///
    /// What is wrong with the media settings, naming the type.
    pub(crate) fn refuse_invalid_media(&self) -> Result<()> {
        if self.kind == crate::content::kind::MEDIA_KIND {
            crate::content::media::check_type_settings(&self.type_name, &self.settings)?;
        }
        if self.kind == crate::content::kind::TILE_KIND {
            crate::content::tile_kind::check_type_settings(&self.type_name, &self.settings)?;
        }
        Ok(())
    }
}

impl CreateItemType {
    /// Refuse a kind the registry does not hold, a kind other than content
    /// on a type `site` writes itself (a copy keeps the kind of what it was
    /// copied from, which the database holds it to), and a media type whose
    /// `settings.media` names no known source or source field
    /// ([`crate::content::media::check_type_settings`]).
    async fn check_kind(&self, pool: &PgPool, site: Option<Uuid>) -> Result<()> {
        use crate::content::kind::{CONTENT_KIND, kind_exists};
        if site.is_some() && self.kind != CONTENT_KIND {
            anyhow::bail!(
                "item type '{}': a type a site writes itself is content, not {}",
                self.type_name,
                self.kind
            );
        }
        if self.kind != CONTENT_KIND && !kind_exists(pool, &self.kind).await? {
            anyhow::bail!(
                "item type '{}': '{}' is not a registered item kind",
                self.type_name,
                self.kind
            );
        }
        // A media type names a known source and its source field (BG15 part 2a).
        if self.kind == crate::content::kind::MEDIA_KIND {
            let settings = self
                .settings
                .clone()
                .unwrap_or_else(|| serde_json::json!({}));
            crate::content::media::check_type_settings(&self.type_name, &settings)?;
        }
        // A tile type names a kernel renderer (BG15 part 13).
        if self.kind == crate::content::kind::TILE_KIND {
            let settings = self
                .settings
                .clone()
                .unwrap_or_else(|| serde_json::json!({}));
            crate::content::tile_kind::check_type_settings(&self.type_name, &settings)?;
        }
        Ok(())
    }
}

/// The columns every read and write of either table returns.
pub(crate) const ITEM_TYPE_COLS: &str = "type AS type_name, label, description, has_title, title_label, plugin, COALESCE(settings, '{}'::jsonb) AS settings, kind";

/// The columns a copy takes over as they stand.
const COPIED_COLS: &str =
    "type, label, description, has_title, title_label, plugin, settings, kind";

impl ItemType {
    /// Find a content type by machine name, as the request's site reads it: the
    /// site's own, else the catalogue's (or, on the main site, a template).
    pub async fn find_by_type<'e>(
        pool: impl sqlx::PgExecutor<'e>,
        type_name: &str,
    ) -> Result<Option<Self>> {
        Self::find_for(pool, crate::tenant_scope::write_tenant(), type_name).await
    }

    /// [`Self::find_by_type`] for the site `tenant`, whatever the scope: what
    /// a job over items of many sites asks.
    pub async fn find_for<'e>(
        pool: impl sqlx::PgExecutor<'e>,
        tenant: Uuid,
        type_name: &str,
    ) -> Result<Option<Self>> {
        Ok(Self::find_with_owner(pool, tenant, type_name)
            .await?
            .map(|row| row.item_type))
    }

    /// [`Self::find_for`], with the row the type is read from. One statement:
    /// a page that finds the registry's copy expired runs it.
    pub async fn find_with_owner<'e>(
        pool: impl sqlx::PgExecutor<'e>,
        tenant: Uuid,
        type_name: &str,
    ) -> Result<Option<VisibleItemType>> {
        let sql = format!(
            "SELECT own, NOT own AND EXISTS (SELECT 1 FROM item_type c \
                                             WHERE c.type = $2 AND c.template) AS template, \
                    {ITEM_TYPE_COLS} FROM item_type_of($1, $2)"
        );
        sqlx::query_as::<_, VisibleItemType>(AssertSqlSafe(sql))
            .bind(tenant)
            .bind(type_name)
            .fetch_optional(pool)
            .await
            .context("failed to fetch item type")
    }

    /// The row of `item_type` with this machine name, whatever the request's
    /// site: a catalogue type, or a template of the main site's.
    pub async fn find_shared<'e>(
        pool: impl sqlx::PgExecutor<'e>,
        type_name: &str,
    ) -> Result<Option<SharedItemType>> {
        let sql = format!("SELECT template, {ITEM_TYPE_COLS} FROM item_type WHERE type = $1");
        sqlx::query_as::<_, SharedItemType>(AssertSqlSafe(sql))
            .bind(type_name)
            .fetch_optional(pool)
            .await
            .context("failed to fetch item type")
    }

    /// `site`'s own type with this machine name: one it wrote, or its copy.
    pub async fn find_own<'e>(
        pool: impl sqlx::PgExecutor<'e>,
        site: Uuid,
        type_name: &str,
    ) -> Result<Option<Self>> {
        let sql = format!(
            "SELECT {ITEM_TYPE_COLS} FROM site_item_type WHERE tenant_id = $1 AND type = $2"
        );
        sqlx::query_as::<_, ItemType>(AssertSqlSafe(sql))
            .bind(site)
            .bind(type_name)
            .fetch_optional(pool)
            .await
            .context("failed to fetch site item type")
    }

    /// List all content types the request's site reads, each name once.
    ///
    /// `settings` has no `NOT NULL`, and one NULL (a hand edit) would fail the
    /// whole list, so every reload of the content type registry, which is then
    /// the only thing that drops a type deleted elsewhere (B332). The kernel
    /// never writes NULL; read one as the empty object.
    pub async fn list(pool: &PgPool) -> Result<Vec<Self>> {
        let sql = format!("SELECT {ITEM_TYPE_COLS} FROM item_types_of($1) ORDER BY label, type");
        sqlx::query_as::<_, ItemType>(AssertSqlSafe(sql))
            .bind(crate::tenant_scope::write_tenant())
            .fetch_all(pool)
            .await
            .context("failed to list item types")
    }

    /// Every row of `item_type`: the catalogue and the main site's templates.
    pub async fn list_shared(pool: &PgPool) -> Result<Vec<SharedItemType>> {
        let sql = format!("SELECT template, {ITEM_TYPE_COLS} FROM item_type ORDER BY label, type");
        sqlx::query_as::<_, SharedItemType>(AssertSqlSafe(sql))
            .fetch_all(pool)
            .await
            .context("failed to list item types")
    }

    /// Every type of `kind` of every site, the shared ones and each site's own,
    /// each with its owner and the settings of its row: for a listing over all the sites.
    ///
    /// # Errors
    ///
    /// The statement's failure.
    pub(crate) async fn types_of_every_site(
        pool: &PgPool,
        kind: &str,
    ) -> Result<Vec<(Option<Uuid>, String, serde_json::Value)>> {
        sqlx::query_as(
            "SELECT NULL::uuid, type, settings FROM item_type WHERE kind = $1 \
             UNION ALL SELECT tenant_id, type, settings FROM site_item_type WHERE kind = $1",
        )
        .bind(kind)
        .fetch_all(pool)
        .await
        .with_context(|| format!("failed to read every site's types of the kind '{kind}'"))
    }

    /// Every site's own types, with their owner, or only `site`'s: for the
    /// registry's reload.
    pub async fn list_site_owned(pool: &PgPool, site: Option<Uuid>) -> Result<Vec<SiteItemType>> {
        let sql = format!(
            "SELECT tenant_id, {ITEM_TYPE_COLS} FROM site_item_type \
             WHERE $1::uuid IS NULL OR tenant_id = $1"
        );
        sqlx::query_as::<_, SiteItemType>(AssertSqlSafe(sql))
            .bind(site)
            .fetch_all(pool)
            .await
            .context("failed to list site item types")
    }

    /// List the content types of `plugin` the request's site reads.
    pub async fn list_by_plugin(pool: &PgPool, plugin: &str) -> Result<Vec<Self>> {
        let sql = format!(
            "SELECT {ITEM_TYPE_COLS} FROM item_types_of($1) WHERE plugin = $2 ORDER BY label, type"
        );
        sqlx::query_as::<_, ItemType>(AssertSqlSafe(sql))
            .bind(crate::tenant_scope::write_tenant())
            .bind(plugin)
            .fetch_all(pool)
            .await
            .context("failed to list item types by plugin")
    }

    /// Create a new content type: the request's site's own on a site's host, a
    /// template on the main site. An error when the site reads a type of that
    /// name already ([`Self::insert_if_absent`] answers `None` instead).
    pub async fn create(pool: &PgPool, input: CreateItemType) -> Result<Self> {
        let name = input.type_name.clone();
        Self::insert_if_absent(pool, input)
            .await?
            .with_context(|| format!("failed to create item type: '{name}' exists already"))
    }

    /// What a write of a row of `table` adds to its `settings`, for the kind it
    /// keeps: a comment has no page, whoever writes its type and whatever they
    /// say, so its fields are in no search and it has no address.
    pub(crate) fn kept_settings_sql(table: &str) -> String {
        format!(
            "CASE WHEN {table}.kind = '{}' THEN '{{\"has_page\": false}}'::jsonb \
             ELSE '{{}}'::jsonb END",
            crate::content::kind::COMMENT_KIND
        )
    }

    fn bind_input<'q>(
        query: sqlx::query::QueryAs<
            'q,
            sqlx::Postgres,
            ItemType,
            <sqlx::Postgres as sqlx::Database>::Arguments,
        >,
        input: CreateItemType,
        site: Option<Uuid>,
    ) -> sqlx::query::QueryAs<
        'q,
        sqlx::Postgres,
        ItemType,
        <sqlx::Postgres as sqlx::Database>::Arguments,
    > {
        let mut settings = input.settings.unwrap_or(serde_json::json!({}));
        // As [`Self::kept_settings_sql`], for a new row or one given its kind.
        if input.kind == crate::content::kind::COMMENT_KIND
            && let Some(settings) = settings.as_object_mut()
        {
            settings.insert("has_page".to_string(), false.into());
        }
        let query = query
            .bind(input.type_name)
            .bind(input.label)
            .bind(input.description)
            .bind(input.has_title.unwrap_or(true))
            .bind(input.title_label)
            .bind(input.plugin)
            .bind(settings);
        let query = query.bind(input.kind);
        match site {
            Some(site) => query.bind(site),
            None => query,
        }
    }

    /// Insert a content type unless the request's site reads one of its machine
    /// name already: the site's own on a site's host, a template on the main
    /// site.
    ///
    /// `None` means the name was taken and nothing was written. The database
    /// decides, not a cache, so a row another process wrote is refused too. A
    /// name another site has, or a template of the main site's, is free on a
    /// site.
    pub async fn insert_if_absent(pool: &PgPool, input: CreateItemType) -> Result<Option<Self>> {
        let site = crate::tenant_scope::site_host_tenant();
        input.check_kind(pool, site).await?;
        let sql = match site {
            Some(_) => format!(
                "INSERT INTO site_item_type (type, label, description, has_title, title_label, plugin, settings, kind, tenant_id) \
                 SELECT $1, $2, $3, $4, $5, $6, $7, $8, $9 \
                 WHERE NOT EXISTS (SELECT 1 FROM item_type_of($9, $1)) \
                 ON CONFLICT (tenant_id, type) DO NOTHING RETURNING {ITEM_TYPE_COLS}"
            ),
            None => format!(
                "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings, kind, template) \
                 SELECT $1, $2, $3, $4, $5, $6, $7, $8, TRUE \
                 WHERE NOT EXISTS (SELECT 1 FROM item_type_of(NULL, $1)) \
                 ON CONFLICT (type) DO NOTHING RETURNING {ITEM_TYPE_COLS}"
            ),
        };
        Self::bind_input(
            sqlx::query_as::<_, ItemType>(AssertSqlSafe(sql)),
            input,
            site,
        )
        .fetch_optional(pool)
        .await
        .context("failed to insert item type")
    }

    /// Create or update a content type (upsert).
    ///
    /// On conflict this replaces the label, description and the whole
    /// `settings` column, `fields` included. Only for callers that mean to
    /// overwrite a definition: a fixture that puts a shared type into a known
    /// shape ([`ContentTypeRegistry::replace`](crate::content::ContentTypeRegistry::replace)).
    /// Config import writes through [`Self::import_replace`], and plugin
    /// registration merges into what an admin saved ([`crate::content::declared`]).
    ///
    /// It writes the row it names and makes no copy: a site's own type on a
    /// site's host, elsewhere the row of `item_type`, which every site without
    /// a type of its own then reads (a new row is a catalogue type).
    pub async fn upsert(pool: &PgPool, input: CreateItemType) -> Result<Self> {
        Self::upsert_with(pool, input, true).await
    }

    /// [`Self::upsert`] for a caller that replaces a definition but never the
    /// kind: a conflicting row keeps the kind it has (a new row takes the
    /// input's).
    pub async fn upsert_keeping_kind(pool: &PgPool, input: CreateItemType) -> Result<Self> {
        Self::upsert_with(pool, input, false).await
    }

    /// Why config may not write the type `type_name` with `kind`: the type is
    /// one of the kernel's own ([`crate::content::kind::is_kernels_own`]),
    /// which holds what the kernel puts there, and the file gives it another
    /// kind (a file that names none means `content`). `None` when it may.
    ///
    /// Asked of the stored type, not of the name alone: a network that used
    /// the name `comment` for a content type before comments were items keeps
    /// that type, and imports its own export.
    pub async fn kernels_own_problem(
        pool: &PgPool,
        type_name: &str,
        kind: &str,
    ) -> Result<Option<String>> {
        if kind == type_name || !crate::content::kind::is_kernels_own(type_name) {
            return Ok(None);
        }
        let stored = Self::find_by_type(pool, type_name).await?;
        Ok(stored.filter(|t| t.kind == type_name).map(|_| {
            format!(
                "item type '{type_name}' is the kernel's own, of kind '{type_name}', and cannot \
                 become one of kind '{kind}': give your type another name"
            )
        }))
    }

    async fn upsert_with(pool: &PgPool, input: CreateItemType, set_kind: bool) -> Result<Self> {
        let written = Self::upsert_once(pool, input, set_kind).await;
        written.map_err(unique_check::told_busy)
    }

    async fn upsert_once(pool: &PgPool, input: CreateItemType, set_kind: bool) -> Result<Self> {
        let site = crate::tenant_scope::site_host_tenant();
        input.check_kind(pool, site).await?;
        let mut tx = pool.begin().await.context("failed to start a type write")?;
        Self::wait_for_site_deletions(&mut tx).await?;
        unique_check::may_start(&mut tx, unique_check::Writer::Replace).await?;
        if input.type_name == crate::content::kind::PROFILE_TYPE {
            let shared = Self::lock_shared(&mut tx, &input.type_name).await?;
            let own = match site {
                Some(site) => Self::lock_own(&mut tx, site, &input.type_name).await?,
                None => None,
            };
            if let Some(stored) = own.or(shared.map(|shared| shared.item_type)) {
                let settings = input.settings.clone().unwrap_or_default();
                Self::refuse_links_left(&mut tx, site, &stored, &settings).await?;
            }
        }
        let row = Self::upsert_in(&mut tx, input, site, set_kind, false).await?;
        tx.commit()
            .await
            .context("failed to commit the type write")?;
        Ok(row)
    }

    /// Refuse to give `site` (the sites that read the shared row, for `None`) the
    /// settings `next` instead of those of `stored`, when that is the type of its
    /// profiles and a field would show links people entered in another
    /// ([`crate::content::profile_kind::refuse_links_left`]).
    async fn refuse_links_left(
        conn: &mut sqlx::PgConnection,
        site: Option<Uuid>,
        stored: &Self,
        next: &serde_json::Value,
    ) -> Result<()> {
        if stored.kind != crate::content::kind::PROFILE_KIND {
            return Ok(());
        }
        crate::content::profile_kind::refuse_links_left(conn, site, &stored.settings, next).await
    }

    /// Config import's write of a whole type into the request's site, in one
    /// transaction that first locks the stored row ([`Self::open_for_write`]),
    /// refuses a write that would drop a field holding values
    /// ([`crate::content::type_import::refuse_dropping_held`]),
    /// and keeps the stored record of what a plugin last declared
    /// ([`crate::content::declared::carry_records`]). A record the input
    /// carries is never written: it is the kernel's bookkeeping, not config.
    ///
    /// A file that says what the catalogue says makes no copy: a site that
    /// imports another's shipped type goes on reading it as shipped. While
    /// the shipped type has a field being checked for `unique`, the file is the
    /// site's word on it either way, and the site keeps a copy.
    ///
    /// A file that changes what a search finds of the type's items (a field it
    /// limits to see, above all) builds their search vectors again in the same
    /// transaction, so no search finds an item by words it no longer shows.
    pub async fn import_replace(pool: &PgPool, input: CreateItemType) -> Result<Self> {
        let written = Self::import_once(pool, input).await;
        written.map_err(unique_check::told_busy)
    }

    async fn import_once(pool: &PgPool, mut input: CreateItemType) -> Result<Self> {
        let mut tx = pool.begin().await.context("failed to start a type write")?;
        let mut settings = input
            .settings
            .take()
            .unwrap_or_else(|| serde_json::json!({}));
        crate::content::declared::strip_type_settings(&mut settings);
        let opened = Self::open_for_write(&mut tx, &input.type_name).await?;
        unique_check::may_start(&mut tx, unique_check::Writer::Replace).await?;
        let site = match &opened {
            Some(opened) => opened.site,
            None => crate::tenant_scope::site_host_tenant(),
        };
        if let Some(opened) = &opened {
            if opened.row.kind == crate::content::kind::PROFILE_KIND {
                crate::content::profile_kind::refuse_changing_own_fields(
                    &opened.row.settings,
                    &settings,
                )?;
            }
            Self::refuse_links_left(&mut tx, opened.site, &opened.row, &settings).await?;
            crate::content::type_import::refuse_dropping_held(
                &mut tx,
                crate::tenant_scope::write_tenant(),
                &opened.row,
                &settings,
            )
            .await?;
            crate::content::declared::carry_records(&opened.row.settings, &mut settings);
            let site = crate::tenant_scope::write_tenant();
            let kind = &opened.row.kind;
            Self::hold_reindexed(&mut tx, site, &opened.row, kind, &settings).await?;
        }
        input.settings = Some(settings);
        // What the kind of an own type may be is what it was opened as; a new
        // one a site writes is content.
        let new_on = if opened.is_some() { None } else { site };
        input.check_kind(pool, new_on).await?;
        // A name nobody opened becomes a template of the main site's.
        let row = Self::upsert_in(&mut tx, input, site, true, true).await?;
        let Some(opened) = opened else {
            // A new type has no items.
            tx.commit()
                .await
                .context("failed to commit the type write")?;
            return Ok(row);
        };
        if opened.unchanged_by(&row) && !unique_check::changed(&mut tx).await? {
            tx.rollback().await.context("failed to undo a type write")?;
            return Ok(opened.row);
        }
        let reindexed = crate::search::type_changed_in(
            &mut tx,
            crate::tenant_scope::write_tenant(),
            &opened.row,
            &row,
        )
        .await?;
        tx.commit()
            .await
            .context("failed to commit the type write")?;
        if reindexed {
            crate::search::reindexed(crate::tenant_scope::write_tenant());
        }
        Ok(row)
    }

    /// The type `type_name` of the request's site opened for a change, its row
    /// locked until `conn`'s transaction ends; `None` when the site reads no
    /// type of that name.
    ///
    /// The site's own row where it has one. For a catalogue type this first
    /// gives the site a copy, of the same kind and still the plugin's, so the
    /// catalogue's row stays as shipped and no other site sees the change (copy
    /// on write). A template of the main site's is changed in place.
    ///
    /// The row of `item_type` is locked before the site's own
    /// (`hold_shared`), after the deletions of sites under way (what remembers the
    /// names of links locks the site's row), a template on the main site for the
    /// change and any other `FOR SHARE`: a plugin's declaration waits, and no other site's item
    /// save or change does. Of two first changes on one site the second waits at
    /// the copy, for the row the first wrote.
    ///
    /// The caller writes the row named by [`OpenedItemType::site`] in the same
    /// transaction, and rolls back when that changed nothing
    /// ([`OpenedItemType::unchanged_by`]).
    pub async fn open_for_write(
        conn: &mut sqlx::PgConnection,
        type_name: &str,
    ) -> Result<Option<OpenedItemType>> {
        let tenant = crate::tenant_scope::write_tenant();
        Self::wait_for_site_deletions(conn).await?;
        unique_check::may_start(conn, unique_check::Writer::Keep).await?;
        let shared = Self::hold_for_site(conn, tenant, type_name).await?;
        if let Some(row) = Self::lock_own(conn, tenant, type_name).await? {
            return Ok(Some(OpenedItemType {
                site: Some(tenant),
                row,
                copied: false,
            }));
        }
        match shared {
            Some(shared) if !shared.template => {}
            Some(shared) if tenant == crate::models::tenant::DEFAULT_TENANT_ID => {
                return Ok(Some(OpenedItemType {
                    site: None,
                    row: shared.item_type,
                    copied: false,
                }));
            }
            _ => return Ok(None),
        }
        let copied = Self::copy_to_site_in(conn, tenant, type_name).await?;
        // `false`: another request copied it since the look above.
        let row = Self::lock_own(conn, tenant, type_name)
            .await?
            .with_context(|| format!("the copy of item type '{type_name}' went away"))?;
        Ok(Some(OpenedItemType {
            site: Some(tenant),
            row,
            copied,
        }))
    }

    /// Give `site` its own copy of the row `item_type` holds as `type_name`,
    /// as it stands, unless it has a type of that name: whether it was given
    /// one.
    pub async fn copy_to_site_in(
        conn: &mut sqlx::PgConnection,
        site: Uuid,
        type_name: &str,
    ) -> Result<bool> {
        let sql = format!(
            "INSERT INTO site_item_type (tenant_id, {COPIED_COLS}) \
             SELECT $1, {COPIED_COLS} FROM item_type WHERE type = $2 \
             ON CONFLICT (tenant_id, type) DO NOTHING"
        );
        let result = sqlx::query(AssertSqlSafe(sql))
            .bind(site)
            .bind(type_name)
            .execute(&mut *conn)
            .await
            .context("failed to copy the item type to the site")?;
        Ok(result.rows_affected() > 0)
    }

    /// Write `template` over the type of its name `site` has of its own, on
    /// `conn`. The values its items hold stay, those of a field it no longer has
    /// among them.
    ///
    /// # Errors
    ///
    /// When the site has none, or one of another kind, or the statement fails.
    pub(crate) async fn replace_own_in(
        conn: &mut sqlx::PgConnection,
        site: Uuid,
        template: &Self,
    ) -> Result<()> {
        unique_check::may_start(conn, unique_check::Writer::Replace).await?;
        let result = sqlx::query(
            "UPDATE site_item_type SET label = $3, description = $4, has_title = $5, \
                title_label = $6, plugin = $7, settings = $8 \
             WHERE tenant_id = $1 AND type = $2 AND kind = $9",
        )
        .bind(site)
        .bind(&template.type_name)
        .bind(&template.label)
        .bind(&template.description)
        .bind(template.has_title)
        .bind(&template.title_label)
        .bind(&template.plugin)
        .bind(&template.settings)
        .bind(&template.kind)
        .execute(&mut *conn)
        .await
        .context("failed to replace the site's item type")?;
        anyhow::ensure!(
            result.rows_affected() > 0,
            "the site has no item type '{}' of the kind {}",
            template.type_name,
            template.kind
        );
        Ok(())
    }

    /// Every template, by name, on `conn`: what a new site is given a copy of.
    pub(crate) async fn templates_in(conn: &mut sqlx::PgConnection) -> Result<Vec<Self>> {
        let sql = format!("SELECT {ITEM_TYPE_COLS} FROM item_type WHERE template ORDER BY type");
        sqlx::query_as::<_, ItemType>(AssertSqlSafe(sql))
            .fetch_all(&mut *conn)
            .await
            .context("failed to read the main site's templates")
    }

    /// The settings of the type `type_name` of `site` (the row of `item_type` for `None`),
    /// its row locked for a change until `conn`'s transaction ends.
    pub(crate) async fn lock_settings(
        conn: &mut sqlx::PgConnection,
        site: Option<Uuid>,
        type_name: &str,
    ) -> Result<Option<serde_json::Value>> {
        let query = match site {
            Some(site) => {
                Self::hold_shared(conn, type_name).await?;
                sqlx::query_scalar(
                    "SELECT settings FROM site_item_type WHERE type = $1 AND tenant_id = $2 \
                     FOR NO KEY UPDATE",
                )
                .bind(type_name)
                .bind(site)
            }
            None => sqlx::query_scalar(
                "SELECT settings FROM item_type WHERE type = $1 FOR NO KEY UPDATE",
            )
            .bind(type_name),
        };
        query
            .fetch_optional(&mut *conn)
            .await
            .context("failed to lock the item type")
    }

    /// Store `unique` as `check` was asked for it, on the row [`Self::lock_settings`]
    /// locked, if the check still stands and has walked every item: the row, and whether
    /// it is a template. The database compares the check with the definition, and removes it.
    pub(crate) async fn store_unique(
        conn: &mut sqlx::PgConnection,
        check: &unique_check::UniqueCheck,
    ) -> Result<Option<(Self, bool)>> {
        let (table, template, of_site) = match check.tenant_id {
            Some(_) => ("site_item_type", "FALSE AS template", "tenant_id = $2"),
            None => ("item_type", "template", "$2::uuid IS NULL"),
        };
        let of_check = |column: &str| {
            format!(
                "(SELECT c.{column} FROM item_unique_check c \
                  WHERE c.id = $1 AND c.state = 'checking' AND c.walked)"
            )
        };
        let sql = format!(
            "UPDATE {table} SET settings = item_unique_set(settings, {field}, {asked}) \
             WHERE type = {item_type} AND {of_site} RETURNING {template}, {ITEM_TYPE_COLS}",
            field = of_check("field"),
            asked = of_check("asked"),
            item_type = of_check("item_type"),
        );
        let row: Option<SharedItemType> = sqlx::query_as(AssertSqlSafe(sql))
            .bind(check.id)
            .bind(check.tenant_id)
            .fetch_optional(&mut *conn)
            .await
            .context("failed to make the field unique")?;
        Ok(row.map(|row| (row.item_type, row.template)))
    }

    /// `tenant`'s own type `type_name`, its row locked until `conn`'s
    /// transaction ends.
    async fn lock_own(
        conn: &mut sqlx::PgConnection,
        tenant: Uuid,
        type_name: &str,
    ) -> Result<Option<Self>> {
        let sql = format!(
            "SELECT {ITEM_TYPE_COLS} FROM site_item_type WHERE tenant_id = $1 AND type = $2 FOR UPDATE"
        );
        sqlx::query_as::<_, ItemType>(AssertSqlSafe(sql))
            .bind(tenant)
            .bind(type_name)
            .fetch_optional(&mut *conn)
            .await
            .context("failed to lock the item type")
    }

    /// The main site's template `type_name`, its row locked until `conn`'s
    /// transaction ends; `None` for any other name.
    async fn lock_template(
        conn: &mut sqlx::PgConnection,
        type_name: &str,
    ) -> Result<Option<SharedItemType>> {
        let sql = format!(
            "SELECT template, {ITEM_TYPE_COLS} FROM item_type \
             WHERE type = $1 AND template FOR UPDATE"
        );
        sqlx::query_as::<_, SharedItemType>(AssertSqlSafe(sql))
            .bind(type_name)
            .fetch_optional(&mut *conn)
            .await
            .context("failed to lock the item type")
    }

    /// The row of `item_type` named `type_name`, kept from any change until
    /// `conn`'s transaction ends, while others may hold it too.
    ///
    /// Whoever writes a site's own type and the row of `item_type`, or whose
    /// write a trigger checks against that row, locks the row of `item_type`
    /// first and the site's after it, as plugin registration does
    /// ([`Self::lock_shared`], then [`Self::lock_copies`]). The advisory locks
    /// (96, 2) and (96, 1) come before both, in that order.
    pub(crate) async fn hold_shared(
        conn: &mut sqlx::PgConnection,
        type_name: &str,
    ) -> Result<Option<SharedItemType>> {
        let sql =
            format!("SELECT template, {ITEM_TYPE_COLS} FROM item_type WHERE type = $1 FOR SHARE");
        sqlx::query_as::<_, SharedItemType>(AssertSqlSafe(sql))
            .bind(type_name)
            .fetch_optional(&mut *conn)
            .await
            .context("failed to hold the item type")
    }

    /// [`Self::hold_shared`] for a write by `tenant`: a template, which the main
    /// site changes in place, is locked for that at once on the main site, so
    /// that two changes there never both hold it and wait for each other.
    async fn hold_for_site(
        conn: &mut sqlx::PgConnection,
        tenant: Uuid,
        type_name: &str,
    ) -> Result<Option<SharedItemType>> {
        Self::wait_for_comments(conn, tenant, type_name).await?;
        if tenant == crate::models::tenant::DEFAULT_TENANT_ID
            && let Some(row) = Self::lock_template(conn, type_name).await?
        {
            return Ok(Some(row));
        }
        Self::hold_shared(conn, type_name).await
    }

    /// Wait for the comments of `tenant`'s type `type_name` that are being written, and
    /// hold off the next, until `conn`'s transaction ends: each writes its search entry by
    /// what the type says, and the database holds the other side of this lock for it
    /// (`comment_type_held`). Before any row of the type, which
    /// a new comment holds after this too. That row would not do: one the site is only
    /// now given holds no comment back, and a comment that is changed has its own row by
    /// the time the database could lock another.
    pub(crate) async fn wait_for_comments(
        conn: &mut sqlx::PgConnection,
        tenant: Uuid,
        type_name: &str,
    ) -> Result<()> {
        sqlx::query(
            "SELECT pg_advisory_xact_lock(hashtextextended('comment_type:' || $1 || ':' || $2, 0))",
        )
        .bind(tenant.to_string())
        .bind(type_name)
        .execute(&mut *conn)
        .await
        .context("failed to wait for the comments of a type")?;
        Ok(())
    }

    /// Take the shared side of the lock a statement deleting sites takes alone,
    /// before it locks a row (`tenant_delete_waits_for_grants`): that statement
    /// takes every type of its sites, each after the site's row, so a write that
    /// holds a type and waits for a site's row waits for the whole of it instead.
    pub(crate) async fn wait_for_site_deletions(conn: &mut sqlx::PgConnection) -> Result<()> {
        sqlx::query("SELECT pg_advisory_xact_lock_shared(96, 1)")
            .execute(&mut *conn)
            .await
            .context("failed to wait for the sites being deleted")?;
        Ok(())
    }

    /// The row of `item_type` named `type_name`, locked until `conn`'s
    /// transaction ends: what plugin registration merges a declaration into
    /// ([`crate::content::declared`]).
    pub(crate) async fn lock_shared(
        conn: &mut sqlx::PgConnection,
        type_name: &str,
    ) -> Result<Option<SharedItemType>> {
        let sql =
            format!("SELECT template, {ITEM_TYPE_COLS} FROM item_type WHERE type = $1 FOR UPDATE");
        sqlx::query_as::<_, SharedItemType>(AssertSqlSafe(sql))
            .bind(type_name)
            .fetch_optional(&mut *conn)
            .await
            .context("failed to lock the item type")
    }

    /// Make the main site's template `type_name` the catalogue's type `plugin`
    /// declares as `def`, on `conn`, and answer the catalogue's row: the main
    /// site keeps the template as its own copy, from now on the plugin's, so the
    /// declaration is merged into it as into any copy. So is a site's copy of the
    /// template the site never changed; one it changed stays the site's alone.
    /// Every site without a type of the name reads the plugin's, and its
    /// `system` role may create it.
    pub(crate) async fn template_into_catalogue_in(
        conn: &mut sqlx::PgConnection,
        type_name: &str,
        plugin: &str,
        def: &trovato_sdk::types::ContentTypeDefinition,
    ) -> Result<Self> {
        let main = crate::models::tenant::DEFAULT_TENANT_ID;
        Self::copy_to_site_in(conn, main, type_name).await?;
        let origins: std::collections::HashMap<Uuid, String> = sqlx::query_as(
            "SELECT tenant_id, template_sha256 FROM template_origin \
             WHERE kind = 'item_type' AND template_id = $1",
        )
        .bind(type_name)
        .fetch_all(&mut *conn)
        .await
        .context("failed to read where the sites' copies came from")?
        .into_iter()
        .collect();
        let sql = format!(
            "SELECT tenant_id, {ITEM_TYPE_COLS} FROM site_item_type \
             WHERE type = $1 ORDER BY tenant_id FOR UPDATE"
        );
        let own: Vec<SiteItemType> = sqlx::query_as(AssertSqlSafe(sql))
            .bind(type_name)
            .fetch_all(&mut *conn)
            .await
            .context("failed to lock the sites' own types")?;
        let keep: Vec<Uuid> = own
            .iter()
            .filter(|s| {
                s.tenant_id == main
                    || origins.get(&s.tenant_id) == Some(&s.item_type.definition_sha256())
            })
            .map(|s| s.tenant_id)
            .collect();
        sqlx::query(
            "UPDATE site_item_type SET plugin = $3 WHERE tenant_id = ANY($1) AND type = $2",
        )
        .bind(&keep)
        .bind(type_name)
        .bind(plugin)
        .execute(&mut *conn)
        .await
        .context("failed to keep the sites' copies of the type")?;
        let shipped = Self::declared_by(plugin, def);
        let row = Self::put_shipped_in(conn, &shipped).await?;
        sqlx::query("SELECT grant_system_create($1)")
            .bind(type_name)
            .execute(&mut *conn)
            .await
            .context("failed to grant the sites their new type")?;
        Ok(row)
    }

    /// The type `plugin` declares as `def`, as a first registration stores it.
    pub(crate) fn declared_by(
        plugin: &str,
        def: &trovato_sdk::types::ContentTypeDefinition,
    ) -> Self {
        Self {
            type_name: def.machine_name.clone(),
            label: def.label.clone(),
            description: Some(def.description.clone()),
            has_title: true,
            title_label: def
                .title_label
                .as_deref()
                .and_then(crate::content::normalize_label)
                .or_else(|| Some(crate::content::declared::DEFAULT_TITLE_LABEL.to_string())),
            plugin: plugin.to_string(),
            settings: crate::content::declared::new_type_settings(def),
            kind: default_kind(),
        }
    }

    /// Write `shipped` over the row `item_type` holds of its name, on `conn`: the
    /// catalogue's again, whatever it was. Its kind is not written.
    pub(crate) async fn put_shipped_in(
        conn: &mut sqlx::PgConnection,
        shipped: &Self,
    ) -> Result<Self> {
        let sql = format!(
            "UPDATE item_type SET template = FALSE, plugin = $2, label = $3, description = $4, \
                has_title = $5, title_label = $6, settings = $7 \
             WHERE type = $1 RETURNING {ITEM_TYPE_COLS}"
        );
        sqlx::query_as::<_, ItemType>(AssertSqlSafe(sql))
            .bind(&shipped.type_name)
            .bind(&shipped.plugin)
            .bind(&shipped.label)
            .bind(&shipped.description)
            .bind(shipped.has_title)
            .bind(&shipped.title_label)
            .bind(&shipped.settings)
            .fetch_one(&mut *conn)
            .await
            .context("failed to write the type as shipped")
    }

    /// Every site's copy of the type `type_name` that is still `plugin`'s, its
    /// row locked, in the order of the sites: what a plugin's declaration is
    /// merged into as it is into the catalogue's row. A type of the name a site
    /// wrote itself names no plugin and is not among them.
    pub(crate) async fn lock_copies(
        conn: &mut sqlx::PgConnection,
        type_name: &str,
        plugin: &str,
    ) -> Result<Vec<SiteItemType>> {
        let sql = format!(
            "SELECT tenant_id, {ITEM_TYPE_COLS} FROM site_item_type \
             WHERE type = $1 AND plugin = $2 ORDER BY tenant_id FOR UPDATE"
        );
        sqlx::query_as::<_, SiteItemType>(AssertSqlSafe(sql))
            .bind(type_name)
            .bind(plugin)
            .fetch_all(&mut *conn)
            .await
            .context("failed to lock the sites' copies of an item type")
    }

    /// [`Self::upsert_with`]'s statement, in the caller's transaction. A new
    /// row of `item_type` is a template of the main site's when `template`; a
    /// stored one stays what it is.
    async fn upsert_in(
        conn: &mut sqlx::PgConnection,
        input: CreateItemType,
        site: Option<Uuid>,
        set_kind: bool,
        template: bool,
    ) -> Result<Self> {
        let type_name = input.type_name.clone();
        let kind_update = if set_kind {
            ", kind = EXCLUDED.kind".to_string()
        } else {
            let table = if site.is_some() {
                "site_item_type"
            } else {
                "item_type"
            };
            format!(" || {}", Self::kept_settings_sql(table))
        };
        let sql = match site {
            Some(_) => format!(
                "INSERT INTO site_item_type (type, label, description, has_title, title_label, plugin, settings, kind, tenant_id) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) \
                 ON CONFLICT (tenant_id, type) DO UPDATE SET \
                    label = EXCLUDED.label, description = EXCLUDED.description, \
                    has_title = EXCLUDED.has_title, title_label = EXCLUDED.title_label, \
                    settings = EXCLUDED.settings{kind_update} \
                 RETURNING {ITEM_TYPE_COLS}"
            ),
            None => format!(
                "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings, kind, template) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, {template}) \
                 ON CONFLICT (type) DO UPDATE SET \
                    label = EXCLUDED.label, description = EXCLUDED.description, \
                    has_title = EXCLUDED.has_title, title_label = EXCLUDED.title_label, \
                    settings = EXCLUDED.settings{kind_update} \
                 RETURNING {ITEM_TYPE_COLS}"
            ),
        };
        // A stored media type keeps its kind through an upsert that does not
        // set it: the row written is checked, before it commits.
        let row = Self::bind_input(
            sqlx::query_as::<_, ItemType>(AssertSqlSafe(sql)),
            input,
            site,
        )
        .fetch_one(&mut *conn)
        .await
        .map_err(|e| match e {
            // The database refuses a change of kind for a type with items.
            sqlx::Error::Database(ref db)
                if db.constraint() == Some(crate::content::kind::KIND_CHANGE_CONSTRAINT) =>
            {
                anyhow::anyhow!(
                    "the kind of item type '{type_name}' cannot change ({})",
                    db.message()
                )
            }
            e => anyhow::Error::new(e).context("failed to upsert item type"),
        })?;
        row.refuse_invalid_media()?;
        Ok(row)
    }

    /// Create or update a content type a plugin declares, in one statement.
    ///
    /// A plugin's types are the catalogue's, whatever the scope. `input.settings`
    /// is bound as `$7` and must be the declaration's
    /// `{"fields": [...]}` object. A new row is written with it as given. On
    /// conflict, `merged_settings_sql` is the expression the existing row's
    /// `settings` becomes; it may read `item_type.settings` (the row as it
    /// stands) and `$7`, so the read and the write are one statement. Label and
    /// description come from the declaration; `title_label` is the declared
    /// one when the input carries it, otherwise the row's, otherwise "Title".
    /// `plugin` is left as the row has it.
    pub async fn upsert_plugin_declared(
        pool: &PgPool,
        input: CreateItemType,
        merged_settings_sql: &str,
    ) -> Result<Self> {
        let sql = format!(
            r#"
            INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings)
            VALUES ($1, $2, $3, $4, COALESCE($5, 'Title'), $6, $7::jsonb)
            ON CONFLICT (type) DO UPDATE SET
                label = EXCLUDED.label,
                description = EXCLUDED.description,
                has_title = EXCLUDED.has_title,
                title_label = COALESCE($5, item_type.title_label, 'Title'),
                settings = {merged_settings_sql}
            WHERE item_type.kind = 'content'
            RETURNING {ITEM_TYPE_COLS}
            "#
        );
        let item_type = sqlx::query_as::<_, ItemType>(AssertSqlSafe(sql))
            .bind(&input.type_name)
            .bind(&input.label)
            .bind(&input.description)
            .bind(input.has_title.unwrap_or(true))
            .bind(&input.title_label)
            .bind(&input.plugin)
            .bind(input.settings.unwrap_or(serde_json::json!({"fields": []})))
            .fetch_optional(pool)
            .await
            .context("failed to upsert plugin-declared item type")?
            // A plugin's types are content: a stored type of another kind with
            // the same name is not the plugin's to redeclare.
            .with_context(|| {
                format!(
                    "item type '{}' exists with a kind other than content, so a plugin cannot declare it",
                    input.type_name
                )
            })?;

        Ok(item_type)
    }

    /// Insert a type a plugin declares for the first time, as `input` gives
    /// it, unless a row of that name exists: `None` then, and the caller
    /// merges into the row instead.
    pub(crate) async fn insert_plugin_declared(
        conn: &mut sqlx::PgConnection,
        input: CreateItemType,
    ) -> Result<Option<Self>> {
        let sql = format!(
            "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
             VALUES ($1, $2, $3, $4, COALESCE($5, 'Title'), $6, $7::jsonb) \
             ON CONFLICT (type) DO NOTHING \
             RETURNING {ITEM_TYPE_COLS}"
        );
        sqlx::query_as::<_, ItemType>(AssertSqlSafe(sql))
            .bind(&input.type_name)
            .bind(&input.label)
            .bind(&input.description)
            .bind(input.has_title.unwrap_or(true))
            .bind(&input.title_label)
            .bind(&input.plugin)
            .bind(input.settings.unwrap_or(serde_json::json!({"fields": []})))
            .fetch_optional(&mut *conn)
            .await
            .context("failed to insert a plugin-declared item type")
    }

    /// Write a plugin's merged declaration into the type `type_name`, locked by
    /// the caller in the same transaction: `site`'s copy ([`Self::lock_copies`]),
    /// or the catalogue's row ([`Self::lock_shared`]) for `None`. `plugin` and
    /// `kind` stay as the row has them.
    pub(crate) async fn write_plugin_merge(
        conn: &mut sqlx::PgConnection,
        type_name: &str,
        site: Option<Uuid>,
        label: &str,
        description: Option<&str>,
        title_label: Option<&str>,
        settings: &serde_json::Value,
    ) -> Result<Self> {
        let (table, of_site) = match site {
            Some(_) => ("site_item_type", " AND tenant_id = $6"),
            None => ("item_type", ""),
        };
        let sql = format!(
            "UPDATE {table} SET label = $2, description = $3, has_title = true, \
                title_label = COALESCE($4, {table}.title_label, 'Title'), settings = $5 \
             WHERE type = $1 AND kind = 'content'{of_site} \
             RETURNING {ITEM_TYPE_COLS}"
        );
        let mut query = sqlx::query_as::<_, ItemType>(AssertSqlSafe(sql))
            .bind(type_name)
            .bind(label)
            .bind(description)
            .bind(title_label)
            .bind(settings);
        if let Some(site) = site {
            query = query.bind(site);
        }
        query
            .fetch_optional(&mut *conn)
            .await
            .context("failed to write a plugin's declaration")?
            .with_context(|| {
                format!(
                    "item type '{type_name}' exists with a kind other than content, so a plugin cannot declare it"
                )
            })
    }

    /// Put the catalogue type `type_name` back as shipped on the request's site:
    /// its own copy goes, and its items are of the catalogue's type again, with
    /// every value they hold kept. `None`, changing nothing, when the site has
    /// no copy, or no shipped type covers it (`Self::changed_by` lists those it
    /// may). The site's grants for the type stay: it still has the type. Those for
    /// the fields it loses, which are returned, go with them, so that a field of the
    /// name made later never inherits one (B531).
    ///
    /// # Errors
    ///
    /// When a rule of the shipped type cannot hold for the values stored (a
    /// field the copy made not unique), or a statement fails.
    pub async fn restore(pool: &PgPool, type_name: &str) -> Result<Option<Vec<String>>> {
        let restored = Self::restore_once(pool, type_name).await;
        restored.map_err(unique_check::told_busy)
    }

    async fn restore_once(pool: &PgPool, type_name: &str) -> Result<Option<Vec<String>>> {
        let site = crate::tenant_scope::site_host_tenant();
        let mut tx = pool.begin().await.context("failed to begin")?;
        // The locks of `Self::delete`, in its order and for its reasons.
        if site.is_none() {
            sqlx::query("SELECT pg_advisory_xact_lock(96, 2)")
                .execute(&mut *tx)
                .await
                .context("failed to wait for the sites being made")?;
        }
        Self::wait_for_site_deletions(&mut tx).await?;
        let tenant = crate::tenant_scope::write_tenant();
        let shared = Self::hold_for_site(&mut tx, tenant, type_name).await?;
        let before = Self::lock_own(&mut tx, tenant, type_name).await?;
        Self::hold_for_shipped(&mut tx, tenant, before.as_ref(), shared.as_ref()).await?;
        let settings: Option<(serde_json::Value, serde_json::Value)> = sqlx::query_as(
            "DELETE FROM site_item_type s USING item_type c \
             WHERE s.tenant_id = $1 AND s.type = $2 AND c.type = s.type AND c.kind = s.kind \
               AND (NOT c.template OR s.tenant_id = $3) \
             RETURNING s.settings, c.settings",
        )
        .bind(tenant)
        .bind(type_name)
        .bind(crate::models::tenant::DEFAULT_TENANT_ID)
        .fetch_optional(&mut *tx)
        .await
        .context("failed to put the item type back as shipped")?;
        let Some((own, shipped)) = settings else {
            return Ok(None);
        };
        let lost = crate::content::type_import::removed_fields(&own, &shipped);
        for field in &lost {
            crate::models::Role::revoke_field_permissions(&mut *tx, type_name, Some(field), site)
                .await?;
        }
        let reindexed = Self::words_follow(&mut tx, tenant, type_name, before).await?;
        tx.commit().await.context("failed to commit")?;
        if reindexed {
            crate::search::reindexed(tenant);
        }
        Ok(Some(lost))
    }

    /// Delete a content type: the request's site's own, which puts a catalogue
    /// type back as shipped where the site had changed one; on the main site,
    /// when it has none of its own, the row of `item_type`.
    ///
    /// The type's permissions leave the roles of the sites that have no type of
    /// that name left, in the same transaction
    /// ([`crate::models::Role::revoke_type_permissions`]), so a
    /// type made later under its name starts with no grant.
    ///
    /// # Errors
    ///
    /// On the main site, when it has no type of its own of the name and the
    /// code ships one: every site reads that row, and the next start would
    /// write a plugin's again. Or when the type has items, or a statement fails.
    pub async fn delete(pool: &PgPool, type_name: &str) -> Result<bool> {
        let deleted = Self::delete_once(pool, type_name).await;
        deleted.map_err(unique_check::told_busy)
    }

    async fn delete_once(pool: &PgPool, type_name: &str) -> Result<bool> {
        let site = crate::tenant_scope::site_host_tenant();
        let mut tx = pool.begin().await.context("failed to begin")?;
        // A site being made grants its roles each network type it finds, which
        // this cannot see until it commits. Wait for every one under way, and
        // hold off the next, so no grant outlives its type (B660). First of the
        // locks here, as it is there, so the two never deadlock.
        if site.is_none() {
            sqlx::query("SELECT pg_advisory_xact_lock(96, 2)")
                .execute(&mut *tx)
                .await
                .context("failed to wait for the sites being made")?;
        }
        // Before it touches a grant, as `item_type_revoke_system_create` does.
        Self::wait_for_site_deletions(&mut tx).await?;
        let tenant = crate::tenant_scope::write_tenant();
        let shared = Self::hold_for_site(&mut tx, tenant, type_name).await?;
        let stored = Self::find_for(&mut *tx, tenant, type_name).await?;
        let of_comments = stored
            .as_ref()
            .is_some_and(|t| t.kind == crate::content::kind::COMMENT_KIND);
        let own = Self::lock_own(&mut tx, tenant, type_name).await?;
        Self::hold_for_shipped(&mut tx, tenant, own.as_ref(), shared.as_ref()).await?;
        let own = sqlx::query("DELETE FROM site_item_type WHERE tenant_id = $1 AND type = $2")
            .bind(tenant)
            .bind(type_name)
            .execute(&mut *tx)
            .await
            .context("failed to delete item type")?;
        let mut deleted = own.rows_affected();
        if site.is_none() && deleted == 0 {
            deleted = sqlx::query("DELETE FROM item_type WHERE type = $1 AND template")
                .bind(type_name)
                .execute(&mut *tx)
                .await
                .context("failed to delete item type")?
                .rows_affected();
            if deleted == 0 && shared.is_some() {
                anyhow::bail!(
                    "item type '{type_name}' is shipped with the software and this site has not \
                     changed it, so there is nothing of the site's to delete"
                );
            }
        }
        // Of another kind, it is no comment type, whatever a type calls its own.
        if of_comments {
            Self::refuse_leaving_unnamed(&mut tx, tenant, type_name).await?;
        }
        crate::models::Role::revoke_type_permissions(&mut *tx, type_name, site).await?;
        let reindexed =
            deleted > 0 && Self::words_follow(&mut tx, tenant, type_name, stored).await?;
        tx.commit().await.context("failed to commit")?;
        if reindexed {
            crate::search::reindexed(tenant);
        }

        Ok(deleted > 0)
    }

    /// What the deletion of `own`, `tenant`'s own type, asks and holds before it, when the
    /// row of `item_type` (`shared`) then covers the type: no link people entered shows in
    /// another field, and the items whose search vectors [`Self::words_follow`] builds
    /// again are locked.
    async fn hold_for_shipped(
        conn: &mut sqlx::PgConnection,
        tenant: Uuid,
        own: Option<&Self>,
        shared: Option<&SharedItemType>,
    ) -> Result<()> {
        let covers = |shared: &&SharedItemType| {
            !shared.template || tenant == crate::models::tenant::DEFAULT_TENANT_ID
        };
        let (Some(own), Some(shared)) = (own, shared.filter(covers)) else {
            return Ok(());
        };
        let (kind, next) = (&shared.item_type.kind, &shared.item_type.settings);
        Self::refuse_links_left(conn, Some(tenant), own, next).await?;
        Self::hold_reindexed(conn, tenant, own, kind, next).await
    }

    /// Lock the items of `stored` on `site` when a write that gives the type `settings`, for
    /// items of `kind`, builds their search vectors again: before the write, which may take
    /// `item_unique:<type>` alone, while a save holds its item and waits for that.
    ///
    /// Never the items of a comment type: no write of one rewrites a comment, and whoever
    /// writes the type holds `comment_type:<site>:<type>` alone
    /// ([`Self::wait_for_comments`]), which a comment's write waits for with its row held.
    pub(crate) async fn hold_reindexed(
        conn: &mut sqlx::PgConnection,
        site: Uuid,
        stored: &Self,
        kind: &str,
        settings: &serde_json::Value,
    ) -> Result<()> {
        if stored.kind == crate::content::kind::COMMENT_KIND
            || stored.kind == kind && Self::indexed_alike(&stored.settings, settings)
        {
            return Ok(());
        }
        crate::content::type_import::lock_items(conn, site, &stored.type_name).await
    }

    /// Build the search vectors of `tenant`'s items of `type_name` again where the type
    /// that is left on `conn` reads them another way than `before`, the one that went:
    /// with it, so that no search finds an item by the words of a field that is gone.
    /// Whether any was ([`crate::search::type_changed_in`]).
    async fn words_follow(
        conn: &mut sqlx::PgConnection,
        tenant: Uuid,
        type_name: &str,
        before: Option<Self>,
    ) -> Result<bool> {
        let after = Self::find_for(&mut *conn, tenant, type_name).await?;
        match (before, after) {
            (Some(before), Some(after)) => {
                crate::search::type_changed_in(conn, tenant, &before, &after).await
            }
            // No type, no items.
            _ => Ok(false),
        }
    }

    /// Refuse to have taken `type_name` from `tenant` while a type of that site
    /// names it for its comments: nobody could comment there. On `conn`, after
    /// the deletion.
    async fn refuse_leaving_unnamed(
        conn: &mut sqlx::PgConnection,
        tenant: Uuid,
        type_name: &str,
    ) -> Result<()> {
        let named_by: Option<String> = sqlx::query_scalar(
            "SELECT t.type FROM item_types_of($1) t \
             WHERE btrim(t.settings ->> $3) = $2 \
               AND NOT EXISTS (SELECT 1 FROM item_type_of($1, $2)) \
             ORDER BY t.type LIMIT 1",
        )
        .bind(tenant)
        .bind(type_name)
        .bind(crate::content::comment_fields::COMMENT_TYPE_SETTING)
        .fetch_optional(&mut *conn)
        .await
        .context("failed to look for the types whose comments are of the type")?;
        if let Some(named_by) = named_by {
            anyhow::bail!(
                "the comments of '{named_by}' are of the comment type '{type_name}': name another \
                 in its comment settings first"
            );
        }
        Ok(())
    }

    /// Whether the request's site reads a type of this name.
    pub async fn exists(pool: &PgPool, type_name: &str) -> Result<bool> {
        let exists: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM item_type_of($1, $2))")
            .bind(crate::tenant_scope::write_tenant())
            .bind(type_name)
            .fetch_one(pool)
            .await
            .context("failed to check item type existence")?;

        Ok(exists)
    }
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// A copy that says what the catalogue says is the same definition,
    /// whatever record of a plugin's declaration either holds.
    #[test]
    fn the_record_of_a_declaration_is_no_difference() {
        let shipped = ItemType {
            type_name: "page".into(),
            label: "Page".into(),
            description: None,
            has_title: true,
            title_label: None,
            plugin: "core".into(),
            settings: serde_json::json!({ "fields": [], "declared": { "label": "Page" } }),
            kind: "content".into(),
        };
        let mut copy = shipped.clone();
        copy.settings = serde_json::json!({ "fields": [] });
        assert!(shipped.same_definition(&copy));
        copy.label = "Our page".into();
        assert!(!shipped.same_definition(&copy));
    }

    /// A media item is found by the name of the file its source field holds, so
    /// a type with another source field needs its vectors built again; one with
    /// another label does not.
    #[test]
    fn another_source_field_is_another_search_vector() {
        let of = |label: &str, source: &str| ItemType {
            type_name: "image".into(),
            label: label.into(),
            description: None,
            has_title: true,
            title_label: None,
            plugin: "core".into(),
            settings: serde_json::json!({
                "fields": [], "media": { "source": "image", "source_field": source },
            }),
            kind: "media".into(),
        };
        assert!(of("Image", "file").indexed_as(&of("Picture", "file")));
        assert!(!of("Image", "file").indexed_as(&of("Image", "scan")));
    }

    #[test]
    fn create_item_type_input() {
        let input = CreateItemType {
            kind: "content".to_string(),
            type_name: "blog".to_string(),
            label: "Blog Post".to_string(),
            description: Some("A blog article".to_string()),
            has_title: Some(true),
            title_label: Some("Title".to_string()),
            plugin: "trovato_blog".to_string(),
            settings: Some(serde_json::json!({"fields": []})),
        };

        assert_eq!(input.type_name, "blog");
        assert_eq!(input.label, "Blog Post");
    }
}
