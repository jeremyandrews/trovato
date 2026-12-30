//! ItemType model and CRUD operations.
//!
//! Content types define the structure of items (fields, settings, etc.).
//!
//! Two tables hold them (hosted tenancy part 9): `item_type`, the network's
//! types, which every site sees, and `site_item_type`, the types one site owns.
//! Every function here resolves against the current request's site
//! ([`crate::tenant_scope::site_host_tenant`]): on a site's own host a read
//! answers the site's own types and the network's, a write touches the site's
//! own types only; anywhere else (the network host, a single site, a job with
//! no scope) it is the network's table alone, exactly as before.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sqlx::{AssertSqlSafe, PgPool};
use uuid::Uuid;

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

/// A type a site's host sees, with whether the site owns it.
#[derive(sqlx::FromRow)]
struct VisibleItemType {
    own: bool,
    #[sqlx(flatten)]
    item_type: ItemType,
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
    /// absent. A site's own type is content.
    #[serde(default = "default_kind")]
    pub kind: String,
}

impl ItemType {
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
    /// on a site's own type (a site's types are not in `item_type`, whose kind
    /// the database copies onto items), and a media type whose
    /// `settings.media` names no known source or source field
    /// ([`crate::content::media::check_type_settings`]).
    async fn check_kind(&self, pool: &PgPool, site: Option<Uuid>) -> Result<()> {
        use crate::content::kind::{CONTENT_KIND, kind_exists};
        if site.is_some() && self.kind != CONTENT_KIND {
            anyhow::bail!(
                "item type '{}': a site's own type is content, not {}",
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

/// The columns every network read returns.
const NETWORK_COLS: &str = "type AS type_name, label, description, has_title, title_label, plugin, COALESCE(settings, '{}'::jsonb) AS settings, kind";

/// The columns every site read and write returns. A site's own type is content.
pub(crate) const SITE_COLS: &str = "type AS type_name, label, description, has_title, title_label, plugin, COALESCE(settings, '{}'::jsonb) AS settings, 'content'::text AS kind";

/// The site's own type first, else the network's, in one statement. The
/// column lists are [`SITE_COLS`] and [`NETWORK_COLS`] written out, so the
/// statement is one literal.
const FIND_VISIBLE_SQL: &str = "SELECT * FROM (\
     SELECT TRUE AS own, type AS type_name, label, description, has_title, title_label, plugin, \
     COALESCE(settings, '{}'::jsonb) AS settings, 'content'::text AS kind \
     FROM site_item_type WHERE tenant_id = $1 AND type = $2 \
     UNION ALL SELECT FALSE AS own, type AS type_name, label, description, has_title, title_label, plugin, \
     COALESCE(settings, '{}'::jsonb) AS settings, kind \
     FROM item_type WHERE type = $2\
     ) visible ORDER BY own DESC LIMIT 1";

impl ItemType {
    /// Find a content type by machine name: the request's site's own, else the
    /// network's.
    pub async fn find_by_type<'e>(
        pool: impl sqlx::PgExecutor<'e>,
        type_name: &str,
    ) -> Result<Option<Self>> {
        Ok(Self::find_visible(pool, type_name)
            .await?
            .map(|(_owner, row)| row))
    }

    /// [`Self::find_by_type`], with the site that owns the type found (`None`
    /// for a network type).
    pub async fn find_visible<'e>(
        pool: impl sqlx::PgExecutor<'e>,
        type_name: &str,
    ) -> Result<Option<(Option<Uuid>, Self)>> {
        let Some(site) = crate::tenant_scope::site_host_tenant() else {
            return Ok(Self::find_network(pool, type_name)
                .await?
                .map(|row| (None, row)));
        };
        // One statement on a site's host as on a single site (hosted tenancy
        // part 11): the site's own type first, else the network's.
        let row = sqlx::query_as::<_, VisibleItemType>(FIND_VISIBLE_SQL)
            .bind(site)
            .bind(type_name)
            .fetch_optional(pool)
            .await
            .context("failed to fetch item type")?;
        Ok(row.map(|row| (row.own.then_some(site), row.item_type)))
    }

    /// The network type with this machine name, whatever the request's site.
    pub async fn find_network<'e>(
        pool: impl sqlx::PgExecutor<'e>,
        type_name: &str,
    ) -> Result<Option<Self>> {
        let sql = format!("SELECT {NETWORK_COLS} FROM item_type WHERE type = $1");
        sqlx::query_as::<_, ItemType>(AssertSqlSafe(sql))
            .bind(type_name)
            .fetch_optional(pool)
            .await
            .context("failed to fetch item type")
    }

    /// `site`'s own type with this machine name.
    pub async fn find_own(pool: &PgPool, site: Uuid, type_name: &str) -> Result<Option<Self>> {
        let sql =
            format!("SELECT {SITE_COLS} FROM site_item_type WHERE tenant_id = $1 AND type = $2");
        sqlx::query_as::<_, ItemType>(AssertSqlSafe(sql))
            .bind(site)
            .bind(type_name)
            .fetch_optional(pool)
            .await
            .context("failed to fetch site item type")
    }

    /// List all content types the request sees: the network's, and on a
    /// site's own host that site's own.
    ///
    /// `settings` has no `NOT NULL`, and one NULL (a hand edit) would fail the
    /// whole list, so every reload of the content type registry, which is then
    /// the only thing that drops a type deleted elsewhere (B332). The kernel
    /// never writes NULL; read one as the empty object.
    pub async fn list(pool: &PgPool) -> Result<Vec<Self>> {
        let Some(site) = crate::tenant_scope::site_host_tenant() else {
            return Self::list_network(pool).await;
        };
        let sql = format!(
            "SELECT {NETWORK_COLS} FROM item_type \
             UNION ALL SELECT {SITE_COLS} FROM site_item_type WHERE tenant_id = $1 \
             ORDER BY label"
        );
        sqlx::query_as::<_, ItemType>(AssertSqlSafe(sql))
            .bind(site)
            .fetch_all(pool)
            .await
            .context("failed to list item types")
    }

    /// The network's types alone.
    pub async fn list_network(pool: &PgPool) -> Result<Vec<Self>> {
        let sql = format!("SELECT {NETWORK_COLS} FROM item_type ORDER BY label");
        sqlx::query_as::<_, ItemType>(AssertSqlSafe(sql))
            .fetch_all(pool)
            .await
            .context("failed to list item types")
    }

    /// Every type of every site, with its owner, for the registry's reload.
    pub async fn list_site_owned(pool: &PgPool) -> Result<Vec<SiteItemType>> {
        let sql = format!("SELECT tenant_id, {SITE_COLS} FROM site_item_type");
        sqlx::query_as::<_, SiteItemType>(AssertSqlSafe(sql))
            .fetch_all(pool)
            .await
            .context("failed to list site item types")
    }

    /// List the network's content types by plugin.
    pub async fn list_by_plugin(pool: &PgPool, plugin: &str) -> Result<Vec<Self>> {
        let sql = format!("SELECT {NETWORK_COLS} FROM item_type WHERE plugin = $1 ORDER BY label");
        sqlx::query_as::<_, ItemType>(AssertSqlSafe(sql))
            .bind(plugin)
            .fetch_all(pool)
            .await
            .context("failed to list item types by plugin")
    }

    /// Create a new content type, the request's site's own on a site's host.
    pub async fn create(pool: &PgPool, input: CreateItemType) -> Result<Self> {
        input
            .check_kind(pool, crate::tenant_scope::site_host_tenant())
            .await?;
        let sql = match crate::tenant_scope::site_host_tenant() {
            Some(_) => format!(
                "INSERT INTO site_item_type (type, label, description, has_title, title_label, plugin, settings, tenant_id) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8) RETURNING {SITE_COLS}"
            ),
            None => format!(
                "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings, kind) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8) RETURNING {NETWORK_COLS}"
            ),
        };
        Self::bind_input(
            sqlx::query_as::<_, ItemType>(AssertSqlSafe(sql)),
            input,
            crate::tenant_scope::site_host_tenant(),
        )
        .fetch_one(pool)
        .await
        .context("failed to create item type")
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
        let query = query
            .bind(input.type_name)
            .bind(input.label)
            .bind(input.description)
            .bind(input.has_title.unwrap_or(true))
            .bind(input.title_label)
            .bind(input.plugin)
            .bind(input.settings.unwrap_or(serde_json::json!({})));
        // A site's own type carries no kind (it is content); a network type
        // binds its kind after the settings.
        match site {
            Some(site) => query.bind(site),
            None => query.bind(input.kind),
        }
    }

    /// Insert a content type unless a row with its machine name already exists.
    ///
    /// `None` means the name was taken and nothing was written. The database
    /// decides, not a cache, so a row another process wrote is refused too. On
    /// a site's host a name the network holds, or the site itself, is taken.
    pub async fn insert_if_absent(pool: &PgPool, input: CreateItemType) -> Result<Option<Self>> {
        let site = crate::tenant_scope::site_host_tenant();
        input.check_kind(pool, site).await?;
        let sql = match site {
            Some(_) => format!(
                "INSERT INTO site_item_type (type, label, description, has_title, title_label, plugin, settings, tenant_id) \
                 SELECT $1, $2, $3, $4, $5, $6, $7, $8 \
                 WHERE NOT EXISTS (SELECT 1 FROM item_type WHERE type = $1) \
                 ON CONFLICT (tenant_id, type) DO NOTHING RETURNING {SITE_COLS}"
            ),
            None => format!(
                "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings, kind) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8) \
                 ON CONFLICT (type) DO NOTHING RETURNING {NETWORK_COLS}"
            ),
        };
        let taken_by_site = site.is_none();
        let inserted = Self::bind_input(
            sqlx::query_as::<_, ItemType>(AssertSqlSafe(sql)),
            input,
            site,
        )
        .fetch_optional(pool)
        .await;
        match inserted {
            Ok(row) => Ok(row),
            // A network name a site already owns is taken, as a site's own
            // name is on the site (`site_item_type_no_shadow`).
            Err(sqlx::Error::Database(e))
                if taken_by_site && e.code().as_deref() == Some("23505") =>
            {
                Ok(None)
            }
            Err(e) => Err(e).context("failed to insert item type"),
        }
    }

    /// Create or update a content type (upsert).
    ///
    /// On conflict this replaces the label, description and the whole
    /// `settings` column, `fields` included. Only for callers that mean to
    /// overwrite a definition:
    /// [`ContentTypeRegistry::replace`](crate::content::ContentTypeRegistry::replace)
    /// (config import writes through [`Self::import_replace`]). Plugin
    /// registration does not: it merges into what an admin saved
    /// ([`crate::content::declared`]). On a site's host it writes the site's
    /// own type, and fails for a name the network holds.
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
        let stored = Self::find_network(pool, type_name).await?;
        Ok(stored.filter(|t| t.kind == type_name).map(|_| {
            format!(
                "item type '{type_name}' is the kernel's own, of kind '{type_name}', and cannot \
                 become one of kind '{kind}': give your type another name"
            )
        }))
    }

    async fn upsert_with(pool: &PgPool, input: CreateItemType, set_kind: bool) -> Result<Self> {
        let site = crate::tenant_scope::site_host_tenant();
        input.check_kind(pool, site).await?;
        let mut tx = pool.begin().await.context("failed to start a type write")?;
        let row = Self::upsert_in(&mut tx, input, site, set_kind).await?;
        tx.commit()
            .await
            .context("failed to commit the type write")?;
        Ok(row)
    }

    /// Config import's write of a whole type: [`Self::upsert`], in one
    /// transaction that first locks the stored row (the site's own on a
    /// site's host, the network's elsewhere), refuses a write that would
    /// drop a field holding values ([`crate::content::type_import::refuse_dropping_held`]),
    /// and keeps the stored record of what a plugin last declared
    /// ([`crate::content::declared::carry_records`]). A record the input
    /// carries is never written: it is the kernel's bookkeeping, not config.
    pub async fn import_replace(pool: &PgPool, mut input: CreateItemType) -> Result<Self> {
        let site = crate::tenant_scope::site_host_tenant();
        input.check_kind(pool, site).await?;
        let mut tx = pool.begin().await.context("failed to start a type write")?;
        let stored = Self::lock_own(&mut tx, site, &input.type_name).await?;
        let mut settings = input
            .settings
            .take()
            .unwrap_or_else(|| serde_json::json!({}));
        crate::content::declared::strip_type_settings(&mut settings);
        if let Some(stored) = &stored {
            if stored.kind == crate::content::kind::PROFILE_KIND {
                crate::content::profile_kind::refuse_changing_own_fields(
                    &stored.settings,
                    &settings,
                )?;
            }
            crate::content::type_import::refuse_dropping_held(&mut tx, site, stored, &settings)
                .await?;
            crate::content::declared::carry_records(&stored.settings, &mut settings);
        }
        input.settings = Some(settings);
        let row = Self::upsert_in(&mut tx, input, site, true).await?;
        tx.commit()
            .await
            .context("failed to commit the type write")?;
        Ok(row)
    }

    /// The type `type_name` this scope writes (the site's own on a site's
    /// host, the network's elsewhere), its row locked until `conn`'s
    /// transaction ends.
    async fn lock_own(
        conn: &mut sqlx::PgConnection,
        site: Option<Uuid>,
        type_name: &str,
    ) -> Result<Option<Self>> {
        let row = match site {
            Some(site) => {
                let sql = format!(
                    "SELECT {SITE_COLS} FROM site_item_type WHERE tenant_id = $1 AND type = $2 FOR UPDATE"
                );
                sqlx::query_as::<_, ItemType>(AssertSqlSafe(sql))
                    .bind(site)
                    .bind(type_name)
                    .fetch_optional(&mut *conn)
                    .await
            }
            None => {
                let sql =
                    format!("SELECT {NETWORK_COLS} FROM item_type WHERE type = $1 FOR UPDATE");
                sqlx::query_as::<_, ItemType>(AssertSqlSafe(sql))
                    .bind(type_name)
                    .fetch_optional(&mut *conn)
                    .await
            }
        };
        row.context("failed to lock the item type")
    }

    /// [`Self::upsert_with`]'s statement, in the caller's transaction.
    async fn upsert_in(
        conn: &mut sqlx::PgConnection,
        input: CreateItemType,
        site: Option<Uuid>,
        set_kind: bool,
    ) -> Result<Self> {
        let type_name = input.type_name.clone();
        let kind_update = if set_kind {
            ", kind = EXCLUDED.kind"
        } else {
            ""
        };
        let sql = match site {
            Some(_) => format!(
                "INSERT INTO site_item_type (type, label, description, has_title, title_label, plugin, settings, tenant_id) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8) \
                 ON CONFLICT (tenant_id, type) DO UPDATE SET \
                    label = EXCLUDED.label, description = EXCLUDED.description, \
                    has_title = EXCLUDED.has_title, title_label = EXCLUDED.title_label, \
                    settings = EXCLUDED.settings \
                 RETURNING {SITE_COLS}"
            ),
            None => format!(
                "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings, kind) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8) \
                 ON CONFLICT (type) DO UPDATE SET \
                    label = EXCLUDED.label, description = EXCLUDED.description, \
                    has_title = EXCLUDED.has_title, title_label = EXCLUDED.title_label, \
                    settings = EXCLUDED.settings{kind_update} \
                 RETURNING {NETWORK_COLS}"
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
                    "the kind of item type '{type_name}' cannot change: it has items ({})",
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
    /// A plugin's types are the network's, whatever the scope. `input.settings`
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
            RETURNING {NETWORK_COLS}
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

    /// The network type `type_name`, its row locked until `conn`'s
    /// transaction ends: what plugin registration merges a declaration into
    /// ([`crate::content::declared`]). A plugin's types are the network's,
    /// whatever the scope.
    pub(crate) async fn lock_network(
        conn: &mut sqlx::PgConnection,
        type_name: &str,
    ) -> Result<Option<Self>> {
        Self::lock_own(conn, None, type_name).await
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
             RETURNING {NETWORK_COLS}"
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

    /// Write a plugin's merged declaration into the network type
    /// `type_name`, locked by [`Self::lock_network`] in the same
    /// transaction. `plugin` and `kind` stay as the row has them.
    pub(crate) async fn write_plugin_merge(
        conn: &mut sqlx::PgConnection,
        type_name: &str,
        label: &str,
        description: Option<&str>,
        title_label: Option<&str>,
        settings: &serde_json::Value,
    ) -> Result<Self> {
        let sql = format!(
            "UPDATE item_type SET label = $2, description = $3, has_title = true, \
                title_label = COALESCE($4, item_type.title_label, 'Title'), settings = $5 \
             WHERE type = $1 AND kind = 'content' \
             RETURNING {NETWORK_COLS}"
        );
        sqlx::query_as::<_, ItemType>(AssertSqlSafe(sql))
            .bind(type_name)
            .bind(label)
            .bind(description)
            .bind(title_label)
            .bind(settings)
            .fetch_optional(&mut *conn)
            .await
            .context("failed to write a plugin's declaration")?
            .with_context(|| {
                format!(
                    "item type '{type_name}' exists with a kind other than content, so a plugin cannot declare it"
                )
            })
    }

    /// Delete a content type: the request's site's own on a site's host (never
    /// a network type), the network's elsewhere.
    ///
    /// The type's permissions leave the roles that held them in the same
    /// transaction ([`crate::models::Role::revoke_type_permissions`]), so a
    /// type made later under its name starts with no grant.
    pub async fn delete(pool: &PgPool, type_name: &str) -> Result<bool> {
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
        // The side of the lock a type's deletion takes before it touches a
        // grant: a statement deleting sites waits for this, or this for it
        // (`item_type_revoke_system_create`).
        sqlx::query("SELECT pg_advisory_xact_lock_shared(96, 1)")
            .execute(&mut *tx)
            .await
            .context("failed to lock the grants")?;
        let result = match site {
            Some(site) => {
                sqlx::query("DELETE FROM site_item_type WHERE tenant_id = $1 AND type = $2")
                    .bind(site)
                    .bind(type_name)
                    .execute(&mut *tx)
                    .await
            }
            None => {
                sqlx::query("DELETE FROM item_type WHERE type = $1")
                    .bind(type_name)
                    .execute(&mut *tx)
                    .await
            }
        }
        .context("failed to delete item type")?;
        crate::models::Role::revoke_type_permissions(&mut *tx, type_name, site).await?;
        tx.commit().await.context("failed to commit")?;

        Ok(result.rows_affected() > 0)
    }

    /// Check if a content type exists for the request: the site's own or the
    /// network's.
    pub async fn exists(pool: &PgPool, type_name: &str) -> Result<bool> {
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM item_type WHERE type = $1) \
             OR EXISTS(SELECT 1 FROM site_item_type WHERE type = $1 AND tenant_id = $2)",
        )
        .bind(type_name)
        .bind(crate::tenant_scope::site_host_tenant())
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

    /// The one-statement lookup selects exactly the columns the other reads
    /// do, from each table, so a column added to one list cannot be missed.
    #[test]
    fn the_visible_lookup_selects_the_shared_column_lists() {
        assert_eq!(
            FIND_VISIBLE_SQL,
            format!(
                "SELECT * FROM (SELECT TRUE AS own, {SITE_COLS} FROM site_item_type \
                 WHERE tenant_id = $1 AND type = $2 UNION ALL SELECT FALSE AS own, \
                 {NETWORK_COLS} FROM item_type WHERE type = $2) visible ORDER BY own DESC LIMIT 1"
            )
        );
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
