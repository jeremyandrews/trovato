//! Direct database implementation of ConfigStorage.
//!
//! Every config entity is read and written on the live site; config is not
//! staged.

use anyhow::{Context, Result};
use async_trait::async_trait;
use chrono::Utc;
use sqlx::{AssertSqlSafe, PgPool};
use uuid::Uuid;

use std::collections::HashMap;
use std::sync::Arc;

use super::plugin_config::{self, PluginConfigSet};
use super::{
    ConfigEntity, ConfigFile, ConfigFilter, ConfigItem, ConfigItemTranslation, ConfigStorage,
    entity_types, parse_tag_id,
};
use crate::content::translation::{
    Source, TranslationChange, TranslationWrite, TranslationWritten,
};
use crate::content::translation_drafts::Asked;
use crate::content::{ItemService, TranslationRefused, moderation};
use crate::file::{FileService, FileStatus, MetadataChoice, StoreFile};
use crate::gather::types::{GatherQuery, QueryDefinition, QueryDisplay};
use crate::models::menu_link_store::{self, Checks, follows_page, links};
use crate::models::stage::LIVE_STAGE_ID;
use crate::models::tile::Tile;
use crate::models::tile_store::{self, TileRow, tiles_sql};
use crate::models::{
    Category, CreateCategory, CreateLanguage, Item, ItemType, Language, Tag, UpdateCategory,
    UpdateTag, UrlAlias,
};
use crate::search::weights;
use crate::shallow::{Shallow, shallow};

/// A menu link as its file has it.
#[derive(sqlx::FromRow)]
struct FiledLink {
    #[sqlx(flatten)]
    link: crate::models::MenuLink,
    target_id: Option<Uuid>,
}

impl FiledLink {
    /// A link that follows its page says the page, and not the address the page has
    /// today: a file read back later, or on another site, leads to the page.
    fn entity(self) -> ConfigEntity {
        let mut link = self.link;
        if link.follows_page
            && let Some(page) = self.target_id
        {
            link.path = format!("/item/{page}");
        }
        ConfigEntity::MenuLink(link)
    }
}

/// What [`DirectConfigStorage`] knows of the items an import is saving.
#[derive(Default)]
struct ComingItems {
    /// All of them. Behind an `Arc`, so each save reads them without a copy.
    ids: Arc<std::collections::HashSet<Uuid>>,
    /// The links stored so far to one of them that was not looked up, each with
    /// the item it is in.
    unchecked: Vec<(Uuid, crate::content::field_values::LinkTarget)>,
    /// What was not stored as its file said
    /// ([`ConfigStorage::take_warnings`]).
    warnings: Vec<String>,
    /// The names of the lenses it brings, which another of them may name. One set
    /// for a storage: only the command imports, one set at a time. Two imports at
    /// once on one storage would need a set each, or the first to end takes away
    /// the names the other brings too.
    lenses: std::collections::BTreeSet<String>,
}

/// Direct database implementation of ConfigStorage.
///
/// This implementation executes SQL directly against the database.
#[derive(Clone)]
pub struct DirectConfigStorage {
    pool: PgPool,
    /// Where `file` entities' bytes are stored. Without it, a `file` entity
    /// can be listed but not saved or exported with its bytes.
    files: Option<Arc<FileService>>,
    /// The plugins on disk. Without them, no plugin config table is an entity
    /// type and a newly installed plugin gets an empty version.
    plugins: Option<Arc<PluginConfigSet>>,
    /// The field kinds the loaded plugins declare, set once at startup
    /// (B314). Shared by every clone.
    field_kinds: Arc<std::sync::OnceLock<crate::content::field_kinds::FieldKinds>>,
    /// Whether the install resolves sites by host ([`ConfigStorage::host_mode`]).
    host_mode: bool,
    /// The plugins a `plugin_status` entry is enabled or disabled through,
    /// calling their lifecycle taps (`plugin::lifecycle`), and whose tag taps
    /// a tag write calls: loaded on the import's first tag or plugin status.
    /// Without it the status row is written as it is.
    lifecycle: Option<Arc<Lifecycle>>,
    /// The alternative text of the `file` entities saved, by file: it goes to
    /// the file's media item, which the item that uses the file gives it. Of one
    /// import, which forgets its own when it ends (`forget_files`). Shared by
    /// every clone.
    file_alts: Arc<std::sync::Mutex<std::collections::HashMap<Uuid, String>>>,
    /// The items the import running now brings, which their links may name before
    /// they are stored. Of one import, which forgets its own when it ends
    /// (`forget_items`). Shared by every clone.
    coming_items: Arc<std::sync::Mutex<ComingItems>>,
    /// Whether a command's process holds this, where no server has loaded what the
    /// plugins declare for the display ([`Self::for_command`]).
    command: bool,
    /// Where the themes are, for what each one offers. Without them only the
    /// stock theme's settings are checked against its options.
    themes_dirs: Vec<std::path::PathBuf>,
}

/// The plugins loaded from `config` when an import first needs their taps,
/// loaded again after the import changes a plugin's status (so a tag written
/// afterwards reaches the plugins enabled now). A load that failed is kept as
/// its reason: what needs the plugins then fails, naming it.
struct Lifecycle {
    config: crate::config::Config,
    state: tokio::sync::Mutex<Option<Result<crate::state::AppState, String>>>,
}

/// A stored item, for an `item` file to be compared with.
const STORED_ITEM_SQL: &str = "SELECT id, current_revision_id, type, title, author_id, status, \
     created, changed, promote, sticky, fields, stage_id, language, item_group_id, \
     retention_days, comment_mode, kind FROM item WHERE id = $1";

/// Whether saving `item` over `stored` changes nothing but, perhaps, the
/// fields: every other column the save writes, a date or comment mode the
/// file leaves out being one it keeps.
fn says_the_same(stored: &Item, item: &ConfigItem) -> bool {
    let mode =
        crate::content::comment_settings::CommentOverride::parse(item.comment_mode.as_deref())
            .as_stored();
    stored.title == item.title
        && stored.status == item.status
        && stored.language == item.language
        && stored.promote == i16::from(item.promote)
        && stored.sticky == i16::from(item.sticky)
        && (item.created <= 0 || stored.created == item.created)
        && (item.changed <= 0 || stored.changed == item.changed)
        && (mode.is_none() || stored.comment_mode.as_deref() == mode)
}

/// Whether saving `item` with `fields` changes the item: it is new, or what the
/// file says is not what is stored. `fields` are the ones the save writes, a
/// media item's metadata filled in.
fn item_changes(stored: Option<&Item>, item: &ConfigItem, fields: &serde_json::Value) -> bool {
    stored.is_none_or(|stored| !says_the_same(stored, item) || stored.fields != *fields)
}

/// The moderation state saving the changed `item` over `stored` leaves
/// ([`item_changes`]), `None` when the item's type is not moderated.
///
/// # Errors
///
/// When the type's workflow cannot be used, or has no transition from where
/// the item's latest revision is to the status the file gives. Config import
/// has no acting user: it holds every transition the workflow has, and gets
/// none it lacks.
async fn config_item_state(
    conn: &mut sqlx::PgConnection,
    item: &ConfigItem,
    stored: Option<&Item>,
) -> Result<Option<String>> {
    // The upsert keeps a stored item's type.
    let item_type = stored.map_or(item.item_type.as_str(), |s| s.item_type.as_str());
    let Some(workflow) = crate::content::ItemService::load_workflow(conn, item_type).await? else {
        return Ok(None);
    };
    decide_config_item(conn, item, item_type, stored, &workflow)
        .await
        .map(Some)
}

/// Who an import is on a moderated type: the operator, who holds every
/// transition a workflow has.
fn operator() -> crate::tap::UserContext {
    crate::tap::UserContext::administrator(Uuid::nil(), Vec::new())
}

/// [`config_item_state`] once the item is known to be moderated and changed.
async fn decide_config_item(
    conn: &mut sqlx::PgConnection,
    item: &ConfigItem,
    item_type: &str,
    stored: Option<&Item>,
    workflow: &moderation::ModerationWorkflow,
) -> Result<String> {
    let decided = match stored {
        None => moderation::apply_placement(workflow, item.status, &operator()),
        Some(stored) => {
            let latest = stored.latest_unless_draft_waits(conn).await?;
            let from = ItemService::moderation_state_of(workflow, stored, latest.as_ref());
            moderation::apply_record(workflow, &from, stored.status, item.status, &operator())
        }
    };
    decided.map_err(|refused| {
        anyhow::anyhow!(
            "the moderation workflow '{}' of type '{item_type}' has no transition from '{}' to \
             '{}' that leaves the item with status {}",
            workflow.id,
            refused.from,
            refused.to,
            item.status
        )
    })
}

/// Why the save of `item` would be refused by the workflow its type has once
/// the import set is stored, `None` when it would not be: what
/// [`DirectConfigStorage`] finds again, under the item's lock, when it saves.
///
/// `workflow` answers for a type name: `None` for a type that is not
/// moderated, or the problems of a workflow that cannot be used. A media
/// item whose fields alone differ is left to the save, which fills in the
/// metadata its file has.
///
/// # Errors
///
/// When the stored item cannot be read.
pub(super) async fn item_refusal(
    pool: &PgPool,
    item: &ConfigItem,
    workflow: impl FnOnce(
        &str,
    )
        -> Option<std::result::Result<moderation::ModerationWorkflow, Vec<String>>>,
) -> Result<Option<String>> {
    let mut conn = pool.acquire().await?;
    let stored: Option<Item> = sqlx::query_as(STORED_ITEM_SQL)
        .bind(item.id)
        .fetch_optional(&mut *conn)
        .await
        .context("failed to read the stored item")?;
    let item_type = stored
        .as_ref()
        .map_or(item.item_type.as_str(), |s| s.item_type.as_str());
    let Some(workflow) = workflow(item_type) else {
        return Ok(None);
    };
    if let Some(stored) = stored.as_ref().filter(|s| says_the_same(s, item))
        && (stored.fields == item.fields
            || crate::content::media::type_settings(&mut conn, item_type, item.id)
                .await?
                .is_some())
    {
        return Ok(None);
    }
    let workflow = match workflow {
        Ok(workflow) => workflow,
        Err(problems) => {
            return Ok(Some(format!(
                "content type '{item_type}' cannot use its moderation workflow: {}",
                problems.join("; ")
            )));
        }
    };
    Ok(
        decide_config_item(&mut conn, item, item_type, stored.as_ref(), &workflow)
            .await
            .err()
            .map(|e| format!("{e:#}")),
    )
}

/// A stored type as config holds it: without the record of what a plugin
/// last declared ([`crate::content::declared`]), which is the kernel's
/// bookkeeping and never leaves the database.
fn config_item_type(mut item_type: ItemType) -> ItemType {
    crate::content::declared::strip_type_settings(&mut item_type.settings);
    item_type
}

impl DirectConfigStorage {
    /// What the import running now brings.
    fn coming(&self) -> std::sync::MutexGuard<'_, ComingItems> {
        self.coming_items
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Create a new DirectConfigStorage with a database connection pool.
    pub fn new(pool: PgPool) -> Self {
        Self {
            pool,
            files: None,
            plugins: None,
            field_kinds: Arc::new(std::sync::OnceLock::new()),
            host_mode: false,
            command: false,
            lifecycle: None,
            file_alts: Arc::default(),
            coming_items: Arc::default(),
            themes_dirs: Vec::new(),
        }
    }

    /// The same storage, loading the plugins of `config` when an import first
    /// needs their taps: a `plugin_status` entry that changes a plugin's
    /// status switches it through [`crate::plugin::lifecycle`], so its
    /// `tap_enable` or `tap_disable` runs as on every other path, and a tag or
    /// stage write calls the category tag taps of the enabled plugins that
    /// implement them. An import that needs neither loads nothing.
    pub fn with_lifecycle(mut self, config: crate::config::Config) -> Self {
        self.lifecycle = Some(Arc::new(Lifecycle {
            config,
            state: tokio::sync::Mutex::new(None),
        }));
        self
    }

    /// The same storage, checking the image settings of the themes in `dirs`
    /// against what each offers.
    pub fn with_themes(mut self, dirs: Vec<std::path::PathBuf>) -> Self {
        self.themes_dirs = dirs;
        self
    }

    /// The loaded plugins, loading them on the first call: `None` for a
    /// storage without [`Self::with_lifecycle`], an error naming why they
    /// could not be loaded.
    async fn lifecycle_state(&self) -> Result<Option<crate::state::AppState>> {
        let Some(lifecycle) = self.lifecycle.as_ref() else {
            return Ok(None);
        };
        let mut held = lifecycle.state.lock().await;
        if held.is_none() {
            *held = Some(
                crate::state::AppState::for_inspection(&lifecycle.config)
                    .await
                    .map_err(|e| format!("{e:#}")),
            );
        }
        match held.as_ref() {
            Some(Ok(state)) => Ok(Some(state.clone())),
            Some(Err(why)) => Err(anyhow::anyhow!(
                "the plugins could not be loaded to call their taps: {why}"
            )),
            None => Ok(None),
        }
    }

    /// Forget the loaded plugins after a status change: the next write that
    /// needs them loads the plugins enabled now.
    async fn forget_lifecycle_state(&self) {
        if let Some(lifecycle) = self.lifecycle.as_ref() {
            *lifecycle.state.lock().await = None;
        }
    }

    /// The loaded plugins when an enabled one hears of a changed item
    /// (`tap_item_update`), loading them when they are not yet.
    async fn item_update_taps(&self) -> Result<Option<crate::state::AppState>> {
        if self.lifecycle.is_some() && self.taps_declared(&["tap_item_update"]).await? {
            self.lifecycle_state().await
        } else {
            Ok(None)
        }
    }

    /// Whether an enabled plugin on disk declares one of `taps`.
    async fn taps_declared(&self, taps: &[&str]) -> Result<bool> {
        let Some(plugins) = self.plugins.as_ref() else {
            return Ok(false);
        };
        Ok(crate::plugin::status::get_enabled_names(&self.pool)
            .await?
            .iter()
            .filter_map(|name| plugins.info(name))
            .any(|info| {
                info.taps
                    .implements
                    .iter()
                    .any(|t| taps.contains(&t.as_str()))
            }))
    }

    /// The same storage, for an install that resolves sites by host (`host`
    /// mode) when `host_mode`: config import then compares a site's own
    /// gathers' feed paths per site, as the live routes serve them.
    pub fn with_host_mode(mut self, host_mode: bool) -> Self {
        self.host_mode = host_mode;
        self
    }

    /// The same storage, for a command: an import loads the looks and layouts the
    /// enabled plugins declare before it checks a lens. A server has them. For one
    /// import at a time (see `ComingItems::lenses`).
    pub fn for_command(mut self) -> Self {
        self.command = true;
        self
    }

    /// Hold the field kinds the loaded plugins declare, so an import can
    /// check a plugin kind's values. Set once, at startup.
    pub fn set_field_kinds(&self, kinds: crate::content::field_kinds::FieldKinds) {
        let _ = self.field_kinds.set(kinds);
    }

    /// The same storage, handling the config tables the plugins in `plugins`
    /// declare.
    pub fn with_plugins(mut self, plugins: PluginConfigSet) -> Self {
        self.plugins = Some(Arc::new(plugins));
        self
    }

    /// The site a gather this storage writes for the first time belongs to:
    /// the `--site` site, `None` (shared) otherwise. A stored gather keeps
    /// its owner. Config import checks feed paths by the same owner.
    pub fn new_gather_owner() -> Option<Uuid> {
        crate::tenant_scope::site_host_tenant()
    }

    /// Whether `entity_type` is a table a plugin on disk declares.
    fn is_plugin_table(&self, entity_type: &str) -> bool {
        self.plugins
            .as_ref()
            .is_some_and(|p| p.owner(entity_type).is_some())
    }

    /// Save a plugin's status, installing it under its manifest's version
    /// when it is not installed yet.
    async fn save_plugin_status(&self, entry: &super::ConfigPluginStatus) -> Result<()> {
        let version = self
            .plugins
            .as_ref()
            .and_then(|p| p.info(&entry.name))
            .map(|info| info.version.clone())
            .unwrap_or_default();
        let on_disk = self
            .plugins
            .as_ref()
            .is_some_and(|p| p.info(&entry.name).is_some());
        if self.lifecycle.is_some() && on_disk {
            use crate::plugin::{lifecycle, status};
            if !status::is_installed(&self.pool, &entry.name).await? {
                status::auto_install_new_plugins(&self.pool, &[(&entry.name, &version, false)])
                    .await?;
            }
            let enabled = !status::is_disabled(&self.pool, &entry.name).await?;
            if enabled != entry.enabled {
                let state = self
                    .lifecycle_state()
                    .await?
                    .context("the plugins are not loaded")?;
                let (outcome, tap) = if entry.enabled {
                    (lifecycle::enable(&state, &entry.name).await?, "tap_enable")
                } else {
                    (
                        lifecycle::disable(&state, &entry.name).await?,
                        "tap_disable",
                    )
                };
                for warning in outcome.warnings {
                    tracing::warn!(plugin = %entry.name, tap, %warning, "a plugin's lifecycle tap failed in a config import");
                }
                self.forget_lifecycle_state().await;
                return Ok(());
            }
        }
        plugin_config::save_status(&self.pool, entry, &version).await
    }

    /// The same storage, able to save and export `file` entities through
    /// `files`.
    pub fn with_files(mut self, files: Arc<FileService>) -> Self {
        self.files = Some(files);
        self
    }

    fn files(&self) -> Result<&Arc<FileService>> {
        self.files
            .as_ref()
            .context("this config storage has no file storage, so it cannot handle file entities")
    }

    // ---- File helpers ----

    /// A `file` entity from its managed row, with its bytes when the storage
    /// can read them, its storage URI and its public path (S16).
    async fn file_entity(
        &self,
        info: crate::file::FileInfo,
        public_path: Option<String>,
    ) -> ConfigEntity {
        let data = match &self.files {
            Some(files) => files.storage().read(&info.uri).await.ok(),
            None => None,
        };
        let alt_text = crate::content::media::alt_of(&self.pool, info.id)
            .await
            .unwrap_or_else(|e| {
                tracing::warn!(file = %info.id, error = %format!("{e:#}"), "a file's alternative text could not be read");
                None
            });
        ConfigEntity::File(ConfigFile {
            id: info.id,
            path: format!(
                "files/{}",
                crate::file::service::sanitize_filename(&info.filename)
            ),
            filename: info.filename,
            filemime: info.filemime,
            alt_text,
            uri: Some(info.uri),
            public_path,
            data,
        })
    }

    /// The public paths of the files `ids` that have one, in one query.
    async fn public_paths(&self, ids: &[Uuid]) -> Result<HashMap<Uuid, String>> {
        let rows: Vec<(Uuid, String)> = sqlx::query_as(
            "SELECT id, public_path FROM file_managed \
             WHERE id = ANY($1) AND public_path IS NOT NULL",
        )
        .bind(ids)
        .fetch_all(&self.pool)
        .await
        .context("failed to read the files' public paths")?;
        Ok(rows.into_iter().collect())
    }

    async fn load_file(&self, id: &str) -> Result<Option<ConfigEntity>> {
        let id = id.parse::<Uuid>().context("invalid file UUID")?;
        let Some(info) = self.files()?.get(id).await? else {
            return Ok(None);
        };
        let public_path = self.public_paths(&[id]).await?.remove(&id);
        Ok(Some(self.file_entity(info, public_path).await))
    }

    /// Store a config set's file under its declared id, `Permanent`, owned by
    /// the anonymous user (config import has no acting user), through the
    /// same validation as an upload. In a site's scope (`--site`) a new file
    /// keeps the storage URI its export carried, under this site's prefix,
    /// and answers at the address its exported content names it by (S16);
    /// outside one it gets a new URI, as before.
    async fn save_file(&self, file: &ConfigFile) -> Result<()> {
        let data = file
            .data
            .as_deref()
            .with_context(|| format!("file {} has no bytes to store", file.id))?;
        // Under `--site`, the site's, its bytes under its prefix.
        let tenant_id = crate::tenant_scope::site_host_tenant();
        let in_scope = crate::tenant_scope::current().is_some();
        let kept_uri = file
            .uri
            .as_deref()
            .filter(|_| in_scope)
            .and_then(|uri| crate::file::prefix::rebase_key(uri, tenant_id));
        // The address the exported content names the file by: its public
        // path, or else the address of its exported storage key. A file this
        // site stores at another key (under its own prefix, or a new URI when
        // the kept one is taken) still answers at it; the store drops an
        // address that is its own key's.
        let address = file.public_path.clone().or_else(|| {
            file.uri
                .as_deref()
                .and_then(|uri| uri.strip_prefix("local://"))
                .map(crate::file::prefix::public_path_of)
        });
        let place = crate::file::KeptPlace {
            uri: kept_uri.as_deref(),
            public_path: address.as_deref().filter(|_| in_scope),
        };
        self.files()?
            .store_within_ceiling_at(
                StoreFile {
                    id: file.id,
                    owner_id: crate::services::system_account::account_id(
                        &self.pool,
                        crate::tenant_scope::write_tenant(),
                    )
                    .await?,
                    filename: &file.filename,
                    mime_type: &file.filemime,
                    data,
                    status: FileStatus::Permanent,
                    tenant_id,
                    metadata: MetadataChoice::SiteDefault,
                },
                place,
            )
            .await?;
        // The words are the media item's. One the file has already takes them
        // now, when it has none of its own; else the item that uses the file
        // brings one, later in the import.
        let Some(alt) = &file.alt_text else {
            self.file_alts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&file.id);
            return Ok(());
        };
        let mut tx = self
            .pool
            .begin()
            .await
            .context("failed to start a file's import")?;
        crate::content::media::give_alt(&mut tx, file.id, alt).await?;
        tx.commit()
            .await
            .context("failed to commit a file's import")?;
        self.file_alts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(file.id, alt.clone());
        Ok(())
    }

    /// Save a lens configuration, checked strictly against its item type's
    /// current fields: a type that does not exist, or a configuration the
    /// checks refuse, is an error naming every problem.
    async fn save_lens(&self, lens: &super::ConfigLens) -> Result<()> {
        let item_type = ItemType::find_by_type(&self.pool, &lens.item_type)
            .await?
            .with_context(|| lens.unknown_type())?;
        let fields = super::field_definitions(&item_type)?;
        // A file that says what the site draws already leaves a shipped lens
        // shipped: importing a site's own export changes nothing.
        let held = crate::display::store::find(&self.pool, &lens.item_type, &lens.lens).await?;
        if held.is_some_and(|held| held.config == lens.config()) {
            return Ok(());
        }
        let coming = self.coming().lenses.clone();
        match crate::display::store::save_beside(
            &self.pool,
            &lens.item_type,
            &lens.lens,
            &lens.config(),
            &fields,
            &coming,
        )
        .await?
        {
            Ok(()) => {
                let id = format!("{}.{}", lens.item_type, lens.lens);
                self.record(
                    "update",
                    crate::display::store::AUDIT_ENTITY,
                    &id,
                    serde_json::json!({}),
                )
                .await;
                Ok(())
            }
            Err(errors) => anyhow::bail!(lens.refusal(&errors)),
        }
    }

    /// Save a vote kind: normalized (defaults filled in) and checked first,
    /// every problem named.
    async fn save_vote_kind(&self, kind: &crate::votes::VoteKind) -> Result<()> {
        let kind = kind.clone().normalized().map_err(|errors| {
            anyhow::anyhow!("invalid vote_kind.{}: {}", kind.name, errors.join("; "))
        })?;
        crate::votes::kinds::save(&self.pool, &kind).await
    }

    async fn delete_file(&self, id: &str) -> Result<bool> {
        let id = id.parse::<Uuid>().context("invalid file UUID")?;
        self.files()?.delete(id).await
    }

    /// Every `Permanent` file, in one query: a temporary upload is in flight,
    /// not part of the site's configuration. A storage built without file
    /// storage lists none, since it could not export their bytes.
    async fn list_files(&self, filter: Option<&ConfigFilter>) -> Result<Vec<ConfigEntity>> {
        let Some(files) = &self.files else {
            return Ok(Vec::new());
        };
        let limit = filter
            .and_then(|f| f.limit)
            .map_or(i64::MAX, |l| i64::try_from(l).unwrap_or(i64::MAX));
        let offset = filter
            .and_then(|f| f.offset)
            .map_or(0, |o| i64::try_from(o).unwrap_or(i64::MAX));
        let infos = files
            .list_by_status(Some(FileStatus::Permanent), limit, offset)
            .await?;
        let ids: Vec<Uuid> = infos.iter().map(|info| info.id).collect();
        let mut public_paths = self.public_paths(&ids).await?;
        let mut out = Vec::with_capacity(infos.len());
        for info in infos {
            let public_path = public_paths.remove(&info.id);
            out.push(self.file_entity(info, public_path).await);
        }
        Ok(out)
    }

    // ---- ItemType helpers ----

    async fn load_item_type(&self, id: &str) -> Result<Option<ConfigEntity>> {
        let item_type = ItemType::find_by_type(&self.pool, id).await?;
        Ok(item_type.map(config_item_type).map(ConfigEntity::ItemType))
    }

    async fn save_item_type(&self, item_type: &ItemType) -> Result<()> {
        // A definition the kernel cannot hold is refused here too, as the
        // registry and the YAML import refuse it: config is written straight
        // to this storage by `trovato config import` and by tests.
        if let Some(fields) = item_type.settings.get("fields").and_then(|f| f.as_array()) {
            // A field this cannot read is left to the registry, which reads
            // the type the same way, as before.
            for raw in fields {
                let Ok(field) =
                    serde_json::from_value::<trovato_sdk::types::FieldDefinition>(raw.clone())
                else {
                    continue;
                };
                if let Some(problem) =
                    crate::content::field_values::field_definition_problem(&field)
                {
                    anyhow::bail!(
                        "item type '{}', field '{}': {problem}",
                        item_type.type_name,
                        field.field_name
                    );
                }
            }
        }
        if let Some(problem) =
            ItemType::kernels_own_problem(&self.pool, &item_type.type_name, &item_type.kind).await?
        {
            anyhow::bail!(problem);
        }
        let input = crate::models::item_type::CreateItemType {
            type_name: item_type.type_name.clone(),
            label: item_type.label.clone(),
            description: item_type.description.clone(),
            has_title: Some(item_type.has_title),
            title_label: item_type.title_label.clone(),
            plugin: item_type.plugin.clone(),
            settings: Some(item_type.settings.clone()),
            kind: item_type.kind.clone(),
        };

        ItemType::import_replace(&self.pool, input).await?;
        Ok(())
    }

    async fn delete_item_type(&self, id: &str) -> Result<bool> {
        ItemType::delete(&self.pool, id).await
    }

    async fn list_item_types(&self, filter: Option<&ConfigFilter>) -> Result<Vec<ConfigEntity>> {
        let types = if let Some(f) = filter {
            if f.field.as_deref() == Some("plugin") {
                if let Some(ref plugin) = f.value {
                    ItemType::list_by_plugin(&self.pool, plugin).await?
                } else {
                    ItemType::list(&self.pool).await?
                }
            } else {
                ItemType::list(&self.pool).await?
            }
        } else {
            ItemType::list(&self.pool).await?
        };

        // The tag, menu link and translation types are the kernel's own, seeded
        // on every site. The profile type and the comment types are the site's too:
        // it gives them fields, and says who sees those of a profile.
        let mut entities: Vec<ConfigEntity> = types
            .into_iter()
            .filter(|t| {
                use crate::content::kind::{COMMENT_KIND, PROFILE_KIND, is_kernels_own};
                [PROFILE_KIND, COMMENT_KIND].contains(&t.kind.as_str()) || !is_kernels_own(&t.kind)
            })
            .map(config_item_type)
            .map(ConfigEntity::ItemType)
            .collect();

        // Apply limit/offset if specified
        if let Some(f) = filter {
            if let Some(offset) = f.offset {
                entities = entities.into_iter().skip(offset).collect();
            }
            if let Some(limit) = f.limit {
                entities.truncate(limit);
            }
        }

        Ok(entities)
    }

    // ---- SearchFieldConfig helpers ----

    /// Record on the site's audit log what was changed there: config storage is
    /// the command line's, which has no server's trail and acts on a site from
    /// outside it, though the import runs in the site's scope.
    async fn record(&self, action: &str, entity: &str, id: &str, details: serde_json::Value) {
        let site = crate::tenant_scope::write_tenant();
        let trail = crate::services::audit::AuditTrail::offline(self.pool.clone()).await;
        let outside = crate::tenant_scope::Scope {
            tenant: crate::models::tenant::DEFAULT_TENANT_ID,
            network_host: true,
        };
        crate::tenant_scope::scope(
            outside,
            trail.record_on(site, action, entity, id, None, details),
        )
        .await;
    }

    async fn save_search_field_config(&self, config: &super::SearchFieldConfig) -> Result<()> {
        let site = crate::tenant_scope::write_tenant();
        if weights::configure(&self.pool, site, config).await? {
            let details =
                serde_json::json!({ "field": config.field_name, "weight": config.weight });
            self.record("update", weights::AUDIT_ENTITY, &config.bundle, details)
                .await;
        }
        Ok(())
    }

    /// A weight's id as its config file names it.
    fn search_config_id(id: &str) -> Result<Uuid> {
        id.parse()
            .map_err(|e| anyhow::anyhow!("invalid search field config ID '{id}': {e}"))
    }

    async fn load_search_field_config(&self, id: &str) -> Result<Option<ConfigEntity>> {
        let site = crate::tenant_scope::write_tenant();
        let mut held =
            weights::configured(&self.pool, site, None, Some(Self::search_config_id(id)?)).await?;
        Ok(held.pop().map(ConfigEntity::SearchFieldConfig))
    }

    async fn delete_search_field_config(&self, id: &str) -> Result<bool> {
        let site = crate::tenant_scope::write_tenant();
        let id = Self::search_config_id(id)?;
        let Some(removed) = weights::unconfigure(&self.pool, site, id).await? else {
            return Ok(false);
        };
        let details =
            serde_json::json!({ "field": removed.field_name, "weight": weights::REMOVED });
        self.record("update", weights::AUDIT_ENTITY, &removed.bundle, details)
            .await;
        Ok(true)
    }

    async fn list_search_field_configs(
        &self,
        filter: Option<&ConfigFilter>,
    ) -> Result<Vec<ConfigEntity>> {
        let bundle = filter
            .filter(|f| f.field.as_deref() == Some("bundle"))
            .and_then(|f| f.value.as_deref());
        let site = crate::tenant_scope::write_tenant();
        let mut entities: Vec<ConfigEntity> = weights::configured(&self.pool, site, bundle, None)
            .await?
            .into_iter()
            .map(ConfigEntity::SearchFieldConfig)
            .collect();

        // Apply limit/offset
        if let Some(f) = filter {
            if let Some(offset) = f.offset {
                entities = entities.into_iter().skip(offset).collect();
            }
            if let Some(limit) = f.limit {
                entities.truncate(limit);
            }
        }

        Ok(entities)
    }

    // ---- Category helpers ----

    async fn load_category(&self, id: &str) -> Result<Option<ConfigEntity>> {
        let category = Category::find_by_id(&self.pool, id).await?;
        Ok(category.map(ConfigEntity::Category))
    }

    async fn save_category(&self, category: &Category) -> Result<()> {
        // Check if exists
        let exists = Category::exists(&self.pool, &category.id).await?;

        if exists {
            Category::update(
                &self.pool,
                &category.id,
                UpdateCategory {
                    label: Some(category.label.clone()),
                    description: category.description.clone(),
                    hierarchy: Some(category.hierarchy),
                    weight: Some(category.weight),
                },
            )
            .await?;
        } else {
            Category::create(
                &self.pool,
                CreateCategory {
                    id: category.id.clone(),
                    label: category.label.clone(),
                    description: category.description.clone(),
                    hierarchy: Some(category.hierarchy),
                    weight: Some(category.weight),
                },
            )
            .await?;
        }
        // An owned vocabulary (B108) keeps its owner through export and
        // import; a site-wide one stays site-wide.
        Category::set_owner(&self.pool, &category.id, category.owner()).await?;

        Ok(())
    }

    async fn delete_category(&self, id: &str) -> Result<bool> {
        Category::delete(&self.pool, id).await
    }

    async fn list_categories(&self, filter: Option<&ConfigFilter>) -> Result<Vec<ConfigEntity>> {
        let categories = Category::list(&self.pool).await?;
        let mut entities: Vec<ConfigEntity> =
            categories.into_iter().map(ConfigEntity::Category).collect();

        // Apply limit/offset
        if let Some(f) = filter {
            if let Some(offset) = f.offset {
                entities = entities.into_iter().skip(offset).collect();
            }
            if let Some(limit) = f.limit {
                entities.truncate(limit);
            }
        }

        Ok(entities)
    }

    // ---- Tag helpers ----

    async fn load_tag(&self, id: &str) -> Result<Option<ConfigEntity>> {
        let uuid = parse_tag_id(id)?;
        let tag = Tag::find_by_id(&self.pool, uuid).await?;
        Ok(tag.map(ConfigEntity::Tag))
    }

    async fn save_tag(&self, tag: &Tag) -> Result<()> {
        // A workflow stage is saved as a stage, its own entity: its row in a
        // tag export is what the stage holds already.
        if tag.category_id == "stages" {
            return Ok(());
        }
        // A tag is a tag item (BG11 part 13), written as every tag write
        // writes one, with the id the file gives it, and announced to plugins.
        let exists = Tag::find_by_id(&self.pool, tag.id).await?.is_some();
        if exists {
            Tag::update(
                &self.pool,
                tag.id,
                UpdateTag {
                    label: Some(tag.label.clone()),
                    description: tag.description.clone(),
                    slug: tag.slug.clone(),
                    weight: Some(tag.weight),
                },
            )
            .await?;
        } else {
            Tag::create_kept(
                &self.pool,
                tag.id,
                crate::models::CreateTag {
                    category_id: tag.category_id.clone(),
                    label: tag.label.clone(),
                    description: tag.description.clone(),
                    slug: tag.slug.clone(),
                    weight: Some(tag.weight),
                    parent_ids: None,
                },
            )
            .await?;
        }

        Ok(())
    }

    async fn delete_tag(&self, id: &str) -> Result<bool> {
        let uuid = parse_tag_id(id)?;
        // Its taps are sent by the delete.
        Tag::delete(&self.pool, uuid).await
    }

    async fn list_tags(&self, filter: Option<&ConfigFilter>) -> Result<Vec<ConfigEntity>> {
        let tags = if let Some(f) = filter {
            if f.field.as_deref() == Some("category_id") {
                if let Some(ref category_id) = f.value {
                    Tag::list_by_category(&self.pool, category_id).await?
                } else {
                    self.fetch_all_tags().await?
                }
            } else {
                self.fetch_all_tags().await?
            }
        } else {
            self.fetch_all_tags().await?
        };

        let mut entities: Vec<ConfigEntity> = tags.into_iter().map(ConfigEntity::Tag).collect();

        // Apply limit/offset
        if let Some(f) = filter {
            if let Some(offset) = f.offset {
                entities = entities.into_iter().skip(offset).collect();
            }
            if let Some(limit) = f.limit {
                entities.truncate(limit);
            }
        }

        Ok(entities)
    }

    async fn fetch_all_tags(&self) -> Result<Vec<Tag>> {
        // Of one site, as the categories: outside a site's import or export the
        // main site's, whose tags name its categories.
        sqlx::query_as::<_, Tag>(sqlx::AssertSqlSafe(format!(
            "SELECT id, category_id, label, description, slug, weight, created, changed \
             FROM category_tag_rows WHERE TRUE{} ORDER BY category_id, weight, label, id",
            crate::tenant_scope::sql_filter_tenant_strict("tenant_id")
        )))
        .fetch_all(&self.pool)
        .await
        .context("failed to list all tags")
    }

    // ---- Variable helpers ----

    // Every query here names its tenant: the network's (the default
    // tenant), or the site's own settings under `--site` (BG43a), never the
    // network's value a site inherits. A bare `WHERE key = $1` would match
    // every tenant's row for that key.
    async fn load_variable(&self, key: &str) -> Result<Option<ConfigEntity>> {
        let value = sqlx::query_scalar::<_, serde_json::Value>(
            "SELECT value FROM site_config WHERE key = $1 AND tenant_id = $2",
        )
        .bind(key)
        .bind(crate::tenant_scope::write_tenant())
        .fetch_optional(&self.pool)
        .await
        .context("failed to fetch variable")?;

        Ok(value.map(|v| ConfigEntity::Variable {
            key: key.to_string(),
            value: v,
        }))
    }

    async fn save_variable(&self, key: &str, value: &serde_json::Value) -> Result<()> {
        // A theme's uploaded images are the site's own media, checked as on
        // every other write of theme settings.
        if crate::theme::uploads::names_images(key, value) {
            let tenant = crate::tenant_scope::write_tenant();
            let mut themes = vec![crate::theme::registry::ThemeInfo::stock()];
            themes.extend(crate::theme::registry::discover(&self.themes_dirs));
            crate::theme::uploads::import(&self.pool, &themes, tenant, key, value).await?;
            crate::models::site_config::bump_for_key(key);
            crate::models::site_config::purge_for_key(key);
            return Ok(());
        }
        if let Some(site) = crate::tenant_scope::site_host_tenant() {
            return crate::models::SiteConfig::set_for_tenant(&self.pool, key, value.clone(), site)
                .await;
        }
        if key == "ai_switch" {
            return crate::services::ai_provider::AiProviderService::from_env(self.pool.clone())?
                .import_switch(serde_json::from_value(value.clone())?)
                .await;
        }
        // The tiles a site was ever given: a set written before one was given
        // does not take it back, or the next page would think it never was.
        if key == crate::theme::default_tiles::PLACED_KEY {
            return crate::theme::default_tiles::remember(&self.pool, value).await;
        }
        sqlx::query(
            r#"
            INSERT INTO site_config (tenant_id, key, value, updated)
            VALUES ($1, $2, $3, NOW())
            ON CONFLICT (tenant_id, key) DO UPDATE SET value = $3, updated = NOW()
            "#,
        )
        .bind(crate::models::tenant::DEFAULT_TENANT_ID)
        .bind(key)
        .bind(value)
        .execute(&self.pool)
        .await
        .context("failed to save variable")?;
        if key == "ai_providers" {
            let site = crate::models::tenant::DEFAULT_TENANT_ID;
            crate::models::AiProviderKey::keep_only_used(&self.pool, site, value).await?;
        }
        // Every server drops its in-memory site config (the front page path)
        // and, for a theme key, rebuilds its theme map.
        crate::models::site_config::bump_for_key(key);

        Ok(())
    }

    async fn delete_variable(&self, key: &str) -> Result<bool> {
        if key == "ai_switch" {
            self.save_variable(key, &serde_json::json!({})).await?;
            return Ok(true);
        }
        let result = sqlx::query("DELETE FROM site_config WHERE key = $1 AND tenant_id = $2")
            .bind(key)
            .bind(crate::tenant_scope::write_tenant())
            .execute(&self.pool)
            .await
            .context("failed to delete variable")?;
        if key == "ai_providers" {
            let site = crate::tenant_scope::write_tenant();
            crate::models::AiProviderKey::keep_only_used(
                &self.pool,
                site,
                &serde_json::Value::Null,
            )
            .await?;
        }
        crate::models::site_config::bump_for_key(key);

        Ok(result.rows_affected() > 0)
    }

    // ---- Language helpers ----

    async fn load_language(&self, id: &str) -> Result<Option<ConfigEntity>> {
        let lang = Language::find_by_id(&self.pool, id).await?;
        Ok(lang.map(ConfigEntity::Language))
    }

    async fn save_language(&self, lang: &Language) -> Result<()> {
        let input = CreateLanguage {
            id: lang.id.clone(),
            label: lang.label.clone(),
            weight: Some(lang.weight),
            is_default: Some(lang.is_default),
            direction: Some(lang.direction.clone()),
        };

        Language::upsert(&self.pool, input).await?;
        Ok(())
    }

    async fn delete_language(&self, id: &str) -> Result<bool> {
        Language::delete(&self.pool, id).await
    }

    async fn list_languages(&self, filter: Option<&ConfigFilter>) -> Result<Vec<ConfigEntity>> {
        let langs = Language::list_all(&self.pool).await?;
        let mut entities: Vec<ConfigEntity> =
            langs.into_iter().map(ConfigEntity::Language).collect();

        // Apply field/value filtering (e.g., field="is_default", value="true")
        if let Some(f) = filter {
            if let (Some(field), Some(value)) = (f.field.as_deref(), f.value.as_deref()) {
                let is_known_field = matches!(field, "is_default" | "direction" | "id");
                if !is_known_field {
                    tracing::warn!(
                        field = %field,
                        value = %value,
                        "list_languages: unknown filter field, returning all results"
                    );
                }
                entities.retain(|e| {
                    if let ConfigEntity::Language(lang) = e {
                        match field {
                            "is_default" => lang.is_default.to_string() == value,
                            "direction" => lang.direction == value,
                            "id" => lang.id == value,
                            _ => true, // unknown field: don't filter (warned above)
                        }
                    } else {
                        true
                    }
                });
            }

            if let Some(offset) = f.offset {
                entities = entities.into_iter().skip(offset).collect();
            }
            if let Some(limit) = f.limit {
                entities.truncate(limit);
            }
        }

        Ok(entities)
    }

    // ---- GatherQuery helpers ----

    async fn load_gather_query(&self, id: &str) -> Result<Option<ConfigEntity>> {
        let row = sqlx::query_as::<_, GatherQueryRow>(
            "SELECT query_id, label, description, definition, display, plugin, created, changed \
             FROM gather_query WHERE query_id = $1",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await
        .context("failed to fetch gather query")?;

        row.map(|r| r.into_config_entity()).transpose()
    }

    async fn save_gather_query(&self, query: &GatherQuery) -> Result<()> {
        // An imported gather is written straight to the table, past
        // `register_query`, so it is checked here. Execution checks it again.
        let mut errors = crate::gather::GatherService::validate_definition(&query.definition);
        errors.extend(crate::gather::GatherService::ranked_provider_errors(
            &query.definition,
        ));
        // A record gather may name only the fields its record type declares,
        // read from the manifests on disk when this storage has them.
        if let Some(plugins) = &self.plugins {
            errors.extend(crate::gather::GatherService::undeclared_record_fields(
                &query.definition,
                &|name| plugins.record_type(name),
            ));
        }
        if !errors.is_empty() {
            anyhow::bail!(
                "gather query '{}' is invalid: {}",
                query.query_id,
                errors.join("; ")
            );
        }

        let now = Utc::now().timestamp();
        let definition_json =
            serde_json::to_value(&query.definition).context("failed to serialize definition")?;
        let display_json =
            serde_json::to_value(&query.display).context("failed to serialize display")?;

        // Under `--site`, a row another site or the network holds is never
        // updated here or below (the import checks first; this holds against
        // a concurrent import too). Outside a site each upsert is as it was.
        let saved = sqlx::query(
            r#"
            INSERT INTO gather_query (query_id, label, description, definition, display, plugin, created, changed, tenant_id)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
            ON CONFLICT (query_id) DO UPDATE SET
                label = EXCLUDED.label,
                description = EXCLUDED.description,
                definition = EXCLUDED.definition,
                display = EXCLUDED.display,
                plugin = EXCLUDED.plugin,
                changed = EXCLUDED.changed
            WHERE NOT $10 OR gather_query.tenant_id IS NOT DISTINCT FROM EXCLUDED.tenant_id
            "#,
        )
        .bind(&query.query_id)
        .bind(&query.label)
        .bind(&query.description)
        .bind(&definition_json)
        .bind(&display_json)
        .bind(&query.plugin)
        .bind(now)
        .bind(now)
        // A site's own gather under `--site`; shared (`NULL`) otherwise.
        .bind(Self::new_gather_owner())
        .bind(Self::new_gather_owner().is_some())
        .execute(&self.pool)
        .await
        .context("failed to save gather query")?;
        held_elsewhere(saved, "gather query", &query.query_id)
    }

    async fn delete_gather_query(&self, id: &str) -> Result<bool> {
        let result = sqlx::query("DELETE FROM gather_query WHERE query_id = $1")
            .bind(id)
            .execute(&self.pool)
            .await
            .context("failed to delete gather query")?;

        Ok(result.rows_affected() > 0)
    }

    async fn list_gather_queries(
        &self,
        filter: Option<&ConfigFilter>,
    ) -> Result<Vec<ConfigEntity>> {
        let rows = if let Some(f) = filter
            && f.field.as_deref() == Some("plugin")
            && let Some(ref plugin) = f.value
        {
            sqlx::query_as::<_, GatherQueryRow>(
                "SELECT query_id, label, description, definition, display, plugin, created, changed \
                 FROM gather_query WHERE plugin = $1 ORDER BY query_id",
            )
            .bind(plugin)
            .fetch_all(&self.pool)
            .await
            .context("failed to list gather queries by plugin")?
        } else {
            sqlx::query_as::<_, GatherQueryRow>(
                "SELECT query_id, label, description, definition, display, plugin, created, changed \
                 FROM gather_query ORDER BY query_id",
            )
            .fetch_all(&self.pool)
            .await
            .context("failed to list all gather queries")?
        };

        let mut entities: Vec<ConfigEntity> = rows
            .into_iter()
            .filter_map(|r| r.into_config_entity().ok())
            .collect();

        if let Some(f) = filter {
            if let Some(offset) = f.offset {
                entities = entities.into_iter().skip(offset).collect();
            }
            if let Some(limit) = f.limit {
                entities.truncate(limit);
            }
        }

        Ok(entities)
    }

    // ---- UrlAlias helpers ----

    async fn load_url_alias(&self, id: &str) -> Result<Option<ConfigEntity>> {
        let uuid = id
            .parse::<Uuid>()
            .map_err(|e| anyhow::anyhow!("invalid url_alias ID '{id}': {e}"))?;

        let alias = sqlx::query_as::<_, UrlAlias>(
            "SELECT id, source, alias, language, stage_id, created, changed \
             FROM url_alias WHERE id = $1",
        )
        .bind(uuid)
        .fetch_optional(&self.pool)
        .await
        .context("failed to fetch url alias")?;

        Ok(alias.map(ConfigEntity::UrlAlias))
    }

    /// Save a URL alias. The alias that already holds this path, language and
    /// stage (one a plugin migration seeded under a random id, say) takes the
    /// file's id and timestamp, so an exported alias reads back the same from
    /// another install. An alias already stored under this id stays on its
    /// own site (an export lists every site's aliases); a new one goes to the
    /// writing site.
    async fn save_url_alias(&self, alias: &UrlAlias) -> Result<()> {
        let mut tx = self
            .pool
            .begin()
            .await
            .context("failed to start saving a url alias")?;
        // The menus of the links written with the address, before its row.
        UrlAlias::hold_menus_in(&mut tx, alias.id, None, &[&alias.alias]).await?;
        sqlx::query(
            r#"
            INSERT INTO url_alias (id, source, alias, language, stage_id, created, changed, tenant_id)
            VALUES ($1, $2, $3, $4, $5, $6, $7,
                    COALESCE((SELECT tenant_id FROM url_alias WHERE id = $1), $8))
            ON CONFLICT (tenant_id, alias, language, stage_id) DO UPDATE SET
                id = EXCLUDED.id,
                source = EXCLUDED.source,
                created = EXCLUDED.created,
                changed = EXCLUDED.changed
            "#,
        )
        .bind(alias.id)
        .bind(&alias.source)
        .bind(&alias.alias)
        .bind(&alias.language)
        .bind(alias.stage_id)
        .bind(alias.created)
        .bind(alias.changed)
        .bind(crate::tenant_scope::write_tenant())
        .execute(&mut *tx)
        .await
        .context("failed to save url alias")?;
        tx.commit().await.context("failed to save url alias")?;

        Ok(())
    }

    async fn delete_url_alias(&self, id: &str) -> Result<bool> {
        let uuid = id
            .parse::<Uuid>()
            .map_err(|e| anyhow::anyhow!("invalid url_alias ID '{id}': {e}"))?;

        let mut tx = self
            .pool
            .begin()
            .await
            .context("failed to start deleting a url alias")?;
        UrlAlias::hold_menus_in(&mut tx, uuid, None, &[]).await?;
        let result = sqlx::query("DELETE FROM url_alias WHERE id = $1")
            .bind(uuid)
            .execute(&mut *tx)
            .await
            .context("failed to delete url alias")?;
        tx.commit().await.context("failed to delete url alias")?;

        Ok(result.rows_affected() > 0)
    }

    async fn list_url_aliases(&self, filter: Option<&ConfigFilter>) -> Result<Vec<ConfigEntity>> {
        let aliases = sqlx::query_as::<_, UrlAlias>(
            "SELECT id, source, alias, language, stage_id, created, changed \
             FROM url_alias WHERE stage_id = $1 ORDER BY alias",
        )
        .bind(LIVE_STAGE_ID)
        .fetch_all(&self.pool)
        .await
        .context("failed to list url aliases")?;

        let mut entities: Vec<ConfigEntity> =
            aliases.into_iter().map(ConfigEntity::UrlAlias).collect();

        if let Some(f) = filter {
            if let Some(offset) = f.offset {
                entities = entities.into_iter().skip(offset).collect();
            }
            if let Some(limit) = f.limit {
                entities.truncate(limit);
            }
        }

        Ok(entities)
    }

    async fn list_variables(&self, filter: Option<&ConfigFilter>) -> Result<Vec<ConfigEntity>> {
        let rows = sqlx::query_as::<_, VariableRow>(
            "SELECT key, value FROM site_config WHERE tenant_id = $1 ORDER BY key",
        )
        .bind(crate::tenant_scope::write_tenant())
        .fetch_all(&self.pool)
        .await
        .context("failed to list variables")?;

        let mut entities: Vec<ConfigEntity> = rows
            .into_iter()
            .map(|r| ConfigEntity::Variable {
                key: r.key,
                value: r.value,
            })
            .collect();

        // Apply limit/offset
        if let Some(f) = filter {
            if let Some(offset) = f.offset {
                entities = entities.into_iter().skip(offset).collect();
            }
            if let Some(limit) = f.limit {
                entities.truncate(limit);
            }
        }

        Ok(entities)
    }

    // ---- Item (content) helpers ----

    /// Load an item by UUID string.
    async fn load_item(&self, id: &str) -> Result<Option<ConfigEntity>> {
        let uuid = id.parse::<Uuid>().context("invalid item UUID")?;

        let row = sqlx::query_as::<_, crate::models::Item>(
            "SELECT id, current_revision_id, type, title, author_id, status, created, changed, \
             promote, sticky, fields, stage_id, language, item_group_id, retention_days, comment_mode, kind \
             FROM item WHERE id = $1",
        )
        .bind(uuid)
        .fetch_optional(&self.pool)
        .await
        .context("failed to load item")?;

        Ok(row.map(|r| {
            ConfigEntity::Item(ConfigItem {
                id: r.id,
                item_type: r.item_type,
                title: r.title,
                language: r.language,
                status: r.status,
                fields: r.fields.clone(),
                promote: r.promote != 0,
                sticky: r.sticky != 0,
                created: r.created,
                changed: r.changed,
                comment_mode: r.comment_mode,
            })
        }))
    }

    /// Split an `item_translation` config id into its two parts.
    ///
    /// The id is `<item uuid>.<language>`, so it splits on the **last** dot: a
    /// uuid contains no dot, and a BCP-47 language tag may.
    fn split_translation_id(id: &str) -> Result<(Uuid, String)> {
        let (item, language) = id
            .rsplit_once('.')
            .ok_or_else(|| anyhow::anyhow!("item_translation id must be '<uuid>.<language>'"))?;
        let item_id = item
            .parse::<Uuid>()
            .map_err(|e| anyhow::anyhow!("invalid item id in '{id}': {e}"))?;
        Ok((item_id, language.to_string()))
    }

    async fn load_item_translation(&self, id: &str) -> Result<Option<ConfigEntity>> {
        let (item_id, language) = Self::split_translation_id(id)?;
        let row: Option<TranslationRow> = sqlx::query_as(
            "SELECT t.host_id AS item_id, t.language, t.title, t.fields, t.status, \
                    o.fields AS original \
             FROM item t JOIN item o ON o.id = t.host_id \
             WHERE t.kind = 8 AND t.host_id = $1 AND t.language = $2",
        )
        .bind(item_id)
        .bind(&language)
        .fetch_optional(&self.pool)
        .await
        .context("failed to load item translation")?;

        Ok(row.map(TranslationRow::into_entity))
    }

    async fn delete_item_translation(&self, id: &str) -> Result<bool> {
        let (item_id, language) = Self::split_translation_id(id)?;
        let operator = operator();
        let write = TranslationWrite {
            item_id,
            language: &language,
            change: TranslationChange::Remove,
            asked: Asked::Record(false, &operator),
            seen: crate::content::translation_drafts::Seen::Unsaid,
            at: None,
            author: None,
            source: Source::Current,
            record: None,
        };
        Ok(self.write_item_translation(&write).await?.changed)
    }

    /// Write or remove a translation through the one function that does
    /// ([`ItemService::write_translation`]), and once it is committed tell the
    /// plugins of one that changed (`tap_item_update`), as the translate
    /// screen does. The plugins are loaded first: when they cannot be, nothing
    /// is written that they would not hear of.
    async fn write_item_translation(
        &self,
        write: &TranslationWrite<'_>,
    ) -> Result<TranslationWritten> {
        let taps = self.item_update_taps().await?;
        let mut tx = self
            .pool
            .begin()
            .await
            .context("failed to start the translation's import")?;
        let written = ItemService::write_translation(&mut tx, write, &Default::default()).await?;
        tx.commit()
            .await
            .context("failed to commit the translation's import")?;
        if written.changed
            && let Some(state) = taps
            && let Err(e) = state.items().translation_imported(write.item_id).await
        {
            // Stored: a failure here is not one of the import.
            tracing::warn!(error = %e, item_id = %write.item_id, "the plugins were not told of an imported translation");
        }
        Ok(written)
    }

    /// Every stored translation, for export: those taken off the site too, with
    /// a `status` of 0, but none of a profile, which is its account's as the
    /// profile is.
    async fn list_item_translations(
        &self,
        _filter: Option<&ConfigFilter>,
    ) -> Result<Vec<ConfigEntity>> {
        let rows: Vec<TranslationRow> = sqlx::query_as(
            "SELECT t.host_id AS item_id, t.language, t.title, t.fields, t.status, \
                    o.fields AS original \
             FROM item t JOIN item o ON o.id = t.host_id \
             WHERE t.kind = 8 AND o.kind <> 4 ORDER BY t.host_id, t.language",
        )
        .fetch_all(&self.pool)
        .await
        .context("failed to list item translations")?;

        Ok(rows.into_iter().map(TranslationRow::into_entity).collect())
    }

    /// Replace one language's words with the file's, which is the complete
    /// statement of that translation, as every config file is. A file that is
    /// what is stored writes nothing ([`super::same_words`]).
    async fn save_item_translation(&self, translation: &ConfigItemTranslation) -> Result<()> {
        let id = format!("{}.{}", translation.item_id, translation.language);
        let stored = self.load_item_translation(&id).await?;
        if super::same_words(stored.as_ref(), translation) {
            return Ok(());
        }
        let operator = operator();
        let write = TranslationWrite {
            item_id: translation.item_id,
            language: &translation.language,
            change: TranslationChange::Save {
                title: &translation.title,
                fields: &translation.fields,
                machine_draft: None,
            },
            asked: Asked::Record(translation.status == 1, &operator),
            seen: crate::content::translation_drafts::Seen::Unsaid,
            at: None,
            author: None,
            source: Source::Current,
            record: None,
        };
        match self.write_item_translation(&write).await {
            Ok(_) => Ok(()),
            Err(e) => Err(match e.downcast_ref::<TranslationRefused>() {
                Some(refused) => {
                    anyhow::anyhow!(super::translation_refusal(translation, *refused))
                }
                None => e,
            }),
        }
    }

    /// Save (upsert) an item from config.
    ///
    /// `promote`, `sticky` and `created` come from the file and are updated on
    /// re-import, like the other fields the file owns. A file that omits
    /// `created` inserts with the current time and, on re-import, keeps the
    /// stored value: an absent timestamp is not a claim that the item was
    /// created just now.
    async fn save_item(&self, item: &ConfigItem) -> Result<()> {
        let declared_created = (item.created > 0).then_some(item.created);
        let now = declared_created.unwrap_or_else(|| chrono::Utc::now().timestamp());
        let changed = if item.changed > 0 { item.changed } else { now };

        // The upsert and the item's file references commit together: an
        // imported File field is indexed and its file promoted out of
        // `Temporary` in the same transaction. Config import is operator
        // trusted and has no acting user, so the write-time check that an
        // editor may view every file they attach does not apply here.
        let author = crate::services::system_account::account_id(
            &self.pool,
            crate::tenant_scope::write_tenant(),
        )
        .await?;
        let mut tx = self
            .pool
            .begin()
            .await
            .context("failed to start item import")?;
        // An item is its own logical item (`item_group_id` is its id), so an
        // id that already names another item's group is refused: the two rows
        // would be one logical item, and a stage publish could put both on
        // Live. Items this import wrote before it used their own ids keep the
        // groups it gave them.
        let names_a_group: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM item WHERE item_group_id = $1 AND id <> $1)",
        )
        .bind(item.id)
        .fetch_one(&mut *tx)
        .await
        .context("failed to check the item id against stored groups")?;
        if names_a_group {
            anyhow::bail!(
                "item {} is the logical item (item_group_id) of another stored item; an \
                 imported item needs an id of its own",
                item.id
            );
        }
        // The row as it was, locked, for the upsert's side effects: the
        // unique values it held and may release. An id no row has yet has
        // nothing to lock, so imports of one id first take a lock of their
        // own: two that both found no row would otherwise each claim as a
        // create, and the second, an update of the first, would keep the
        // first's claims beside its own.
        sqlx::query(
            "SELECT pg_advisory_xact_lock(hashtextextended('config_item:' || $1::text, 0))",
        )
        .bind(item.id)
        .execute(&mut *tx)
        .await
        .context("failed to lock the item's id")?;
        // A stored tag's category before its row, as every tag write locks
        // them (BG11 part 12): the parents its fields name are judged under
        // the category's lock, and an edit holding it waits for no row this
        // import holds.
        crate::content::tag_kind::lock_category_first(&mut tx, item.id).await?;
        let row: Option<Item> =
            sqlx::query_as(AssertSqlSafe(format!("{STORED_ITEM_SQL} FOR UPDATE")))
                .bind(item.id)
                .fetch_optional(&mut *tx)
                .await
                .context("failed to read the stored item")?;
        let stored = row
            .as_ref()
            .map(|row| (row.item_type.clone(), row.fields.clone()));
        // A comment is placed on its host and a menu link in its menu, which a
        // config item cannot name.
        // Every rule below is of the type as the item's own site has it, which for
        // a stored item is not always the import's.
        let kind: Option<String> = sqlx::query_scalar(
            "SELECT kind FROM item_type_of( \
                 COALESCE((SELECT tenant_id FROM item WHERE id = $3), $1), $2)",
        )
        .bind(crate::tenant_scope::write_tenant())
        .bind(&item.item_type)
        .bind(item.id)
        .fetch_optional(&mut *tx)
        .await
        .context("failed to read the imported item's kind")?;
        crate::content::menu_link_kind::refuse_unplaced(kind.as_deref())?;
        // The upsert keeps the stored item's type, so an import under another
        // type must not carry a different kind's fields into it: an input of
        // the form type naming a content item's id would otherwise publish
        // its fields as content.
        if let Some((stored_type, _)) = &stored
            && *stored_type != item.item_type
        {
            let differs: bool = sqlx::query_scalar(
                "SELECT COALESCE((SELECT item_kind_code(kind) FROM item_type_of(i.tenant_id, $1)), 0) \
                 <> COALESCE((SELECT item_kind_code(kind) FROM item_type_of(i.tenant_id, $2)), 0) \
                 FROM item i WHERE i.id = $3",
            )
            .bind(stored_type)
            .bind(&item.item_type)
            .bind(item.id)
            .fetch_one(&mut *tx)
            .await
            .context("failed to compare item kinds")?;
            if differs {
                anyhow::bail!(
                    "item {} is stored as type '{}', whose kind differs from the imported type '{}'",
                    item.id,
                    stored_type,
                    item.item_type
                );
            }
        }
        // A media item's source writes its metadata (and refuses a file of a
        // type it does not take, or a local address for a remote media), as
        // every other write of one does. The upsert keeps a stored item's type.
        let media = crate::content::media::type_settings(
            &mut tx,
            stored
                .as_ref()
                .map_or(item.item_type.as_str(), |(t, _)| t.as_str()),
            item.id,
        )
        .await?;
        let mut fields = item.fields.clone();
        let written_type = stored
            .as_ref()
            .map_or(item.item_type.as_str(), |(t, _)| t.as_str());
        let (definitions, _, _, _) =
            crate::content::file_refs::load_type_checks(&mut tx, written_type, Some(item.id))
                .await?;
        let coming = Arc::clone(&self.coming().ids);
        let unchecked = crate::content::field_values::check_links(
            &mut tx,
            &mut fields,
            &definitions,
            stored.as_ref().map(|(_, f)| f),
            &coming,
            &Default::default(),
        )
        .await?;
        if let Some(media) = &media {
            crate::content::media::fill_metadata(
                &mut tx,
                self.files.as_ref().map(|files| files.storage().as_ref()),
                media,
                &mut fields,
                stored.as_ref().map(|(_, f)| f),
            )
            .await?;
        }
        // A moderated item is moved by its type's workflow, whose decision the
        // version below records, as every other write of one does. Decided on
        // the versions as they are, before one is added.
        let changes = item_changes(row.as_ref(), item, &fields);
        let state = if changes {
            config_item_state(&mut tx, item, row.as_ref()).await?
        } else {
            None
        };
        // The words about to be overwritten, when no version holds them.
        if changes && row.is_some() {
            crate::models::Item::keep_words(
                &mut tx,
                item.id,
                "These words had no version. Recorded by a config import.",
            )
            .await?;
        }
        let saved = sqlx::query(
            r#"
            INSERT INTO item (id, type, title, author_id, status, fields, created, changed,
                              promote, sticky, stage_id, language, item_group_id, comment_mode,
                              tenant_id)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $15, $16)
            ON CONFLICT (id) DO UPDATE SET
                title = EXCLUDED.title,
                fields = EXCLUDED.fields,
                status = EXCLUDED.status,
                language = EXCLUDED.language,
                promote = EXCLUDED.promote,
                sticky = EXCLUDED.sticky,
                created = COALESCE($14, item.created),
                changed = EXCLUDED.changed,
                comment_mode = COALESCE($15, item.comment_mode)
            WHERE NOT $17 OR item.tenant_id = EXCLUDED.tenant_id
            "#,
        )
        .bind(item.id)
        .bind(&item.item_type)
        .bind(&item.title)
        .bind(author) // the `system` account: config import has no acting user
        .bind(item.status)
        .bind(&fields)
        .bind(now)
        .bind(changed)
        .bind(i16::from(item.promote))
        .bind(i16::from(item.sticky))
        .bind(crate::models::stage::LIVE_STAGE_ID)
        .bind(&item.language)
        .bind(item.id) // item_group_id: its own logical item
        .bind(declared_created)
        .bind(
            crate::content::comment_settings::CommentOverride::parse(item.comment_mode.as_deref())
                .as_stored(),
        )
        .bind(crate::tenant_scope::write_tenant())
        .bind(crate::tenant_scope::site_host_tenant().is_some())
        .execute(&mut *tx)
        .await
        .context("failed to save item")?;
        held_elsewhere(saved, "item", &item.id.to_string())?;
        // A version of every item the import creates or changes, and none of
        // one it leaves as it was. By the `system` account of the item's own
        // site, which is not always the import's. A draft ahead of the current
        // version, which only an item of a type that is no longer moderated can
        // have here, stays ahead.
        if changes {
            crate::models::Item::record_words(&mut tx, item.id, "Config import", state.as_deref())
                .await?;
        }

        let refs = crate::content::file_refs::extract_file_references(&fields, &definitions);
        // The upsert keeps a stored item's type; a value another item of it
        // holds refuses the import of this one.
        let item_type = stored
            .as_ref()
            .map_or(item.item_type.as_str(), |(t, _)| t.as_str());
        // Every file the item uses gets a media item that owns it
        // (BG15 part 2a), before the row's side effects index that usage.
        crate::content::media::adopt_files(
            &mut tx,
            crate::content::item_write::ItemRow {
                id: item.id,
                item_type,
                fields: &fields,
                menu: None,
            },
            &refs.ids,
            &refs.uris,
            self.files.as_ref().map(|files| files.storage().as_ref()),
            media.as_ref(),
        )
        .await?;
        // The media items take the words the set's files came with.
        // A media item says its own, in the set or none.
        let words = if media.is_none() && !(refs.ids.is_empty() && refs.uris.is_empty()) {
            self.file_alts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone()
        } else {
            std::collections::HashMap::new()
        };
        if !words.is_empty() {
            let described: Vec<Uuid> = words.keys().copied().collect();
            // Attached, or in a text by its address.
            let used: Vec<Uuid> = sqlx::query_scalar(
                "SELECT f.id FROM file_managed f JOIN item i ON i.id = $1 AND i.tenant_id = f.tenant_id \
                 WHERE f.id = ANY($2) AND (f.id = ANY($3) OR f.uri = ANY($4)) ORDER BY f.id",
            )
            .bind(item.id)
            .bind(&described)
            .bind(&refs.ids)
            .bind(&refs.uris)
            .fetch_all(&mut *tx)
            .await
            .context("failed to read the described files the item uses")?;
            for file in used {
                crate::content::media::give_alt(&mut tx, file, &words[&file]).await?;
            }
        }
        crate::content::item_write::apply_row_effects(
            &mut tx,
            stored
                .as_ref()
                .map(|(t, f)| crate::content::item_write::ItemRow {
                    id: item.id,
                    item_type: t,
                    fields: f,
                    menu: None,
                }),
            Some(crate::content::item_write::ItemRow {
                id: item.id,
                item_type,
                fields: &fields,
                menu: None,
            }),
            crate::content::item_write::WriteStage::Row,
        )
        .await?;
        tx.commit().await.context("failed to commit item import")?;
        if !unchecked.is_empty() {
            self.coming()
                .unchecked
                .extend(unchecked.into_iter().map(|link| (item.id, link)));
        }

        // The alias the item's type pattern gives it, as every other item write
        // does. Aliases import before items, so an item the set brings an alias
        // for keeps that one: pathauto only fills in an item that has none.
        if let Some(saved) = crate::models::Item::find_by_id(&self.pool, item.id).await?
            && let Err(e) = crate::services::pathauto::auto_alias_item(&self.pool, &saved).await
        {
            tracing::warn!(error = %e, item_id = %item.id, "pathauto alias generation failed");
        }

        Ok(())
    }

    /// Delete an item by UUID string, with its aliases and menu links.
    async fn delete_item(&self, id: &str) -> Result<bool> {
        let uuid = id.parse::<Uuid>().context("invalid item UUID")?;
        crate::models::Item::delete(&self.pool, uuid).await
    }

    /// List all items (optionally filtered by type). No comment and no tag is
    /// among them: neither can be imported back without its host or its
    /// category (BG11 parts 8 and 12). A tile that is placed is not either: it
    /// has a file of its own ([`Self::list_tiles`]).
    async fn list_items(&self, filter: Option<&ConfigFilter>) -> Result<Vec<ConfigEntity>> {
        let item_type_filter = filter
            .and_then(|f| f.field.as_deref())
            .filter(|f| *f == "type")
            .and(filter.and_then(|f| f.value.as_deref()));

        // A comment is its host's, a tag its category's, and a translation has a
        // file of its own.
        let alone = crate::content::kind::standalone_predicate();
        let tag_code = crate::content::kind::TAG_CODE;
        let rows: Vec<crate::models::Item> = if let Some(item_type) = item_type_filter {
            sqlx::query_as(AssertSqlSafe(format!(
                "SELECT id, current_revision_id, type, title, author_id, status, created, changed, \
                 promote, sticky, fields, stage_id, language, item_group_id, retention_days, comment_mode, kind \
                 FROM item WHERE type = $1 AND {alone} AND kind <> {tag_code} \
                 AND NOT EXISTS (SELECT 1 FROM tile_placement p WHERE p.id = item.id) \
                 ORDER BY created",
            )))
            .bind(item_type)
            .fetch_all(&self.pool)
            .await
            .context("failed to list items")?
        } else {
            sqlx::query_as(AssertSqlSafe(format!(
                "SELECT id, current_revision_id, type, title, author_id, status, created, changed, \
                 promote, sticky, fields, stage_id, language, item_group_id, retention_days, comment_mode, kind \
                 FROM item WHERE {alone} AND kind <> {tag_code} \
                 AND NOT EXISTS (SELECT 1 FROM tile_placement p WHERE p.id = item.id) \
                 ORDER BY created",
            )))
            .fetch_all(&self.pool)
            .await
            .context("failed to list items")?
        };

        Ok(rows
            .into_iter()
            .map(|r| {
                ConfigEntity::Item(ConfigItem {
                    id: r.id,
                    item_type: r.item_type,
                    title: r.title,
                    language: r.language,
                    status: r.status,
                    fields: r.fields.clone(),
                    promote: r.promote != 0,
                    sticky: r.sticky != 0,
                    created: r.created,
                    changed: r.changed,
                    comment_mode: r.comment_mode,
                })
            })
            .collect())
    }

    // ---- Role helpers ----

    async fn load_role(&self, id: &str) -> Result<Option<ConfigEntity>> {
        let uuid = id.parse::<Uuid>().context("invalid role UUID")?;
        let row = sqlx::query_as::<_, crate::models::Role>(
            "SELECT id, machine_name, name, created, is_admin, requires_second_factor, \
             second_factor_by_default FROM roles \
             WHERE id = $1 AND tenant_id IS NULL",
        )
        .bind(uuid)
        .fetch_optional(&self.pool)
        .await
        .context("failed to load role")?;
        Ok(row.map(ConfigEntity::Role))
    }

    /// Save a role. A role's machine name is its identity and never changes:
    /// the file for a stored id must carry the machine name the row has (a
    /// file from before machine names has none, and takes the stored one),
    /// and only its label and creation time are written. A role of the same
    /// machine name under another id (one a plugin migration seeded with a
    /// random id, say) becomes this one: its grants and members move to this
    /// id and the old row goes, so an exported role arrives under the id its
    /// file names.
    ///
    /// A file that does not say whether the role requires a second factor
    /// leaves that as it is stored, under either id.
    async fn save_role(&self, role: &crate::models::Role) -> Result<()> {
        use crate::models::role::{is_valid_machine_name, machine_name_from_label};
        let mut tx = self.pool.begin().await?;
        // A role import must not leave the site with no active administrator:
        // the role that gave them every permission may come back without it.
        let guard = crate::models::role::AdminGuard::begin(&mut tx).await?;
        // A site's own role is the site's, never a config entity: an import
        // naming its id is refused before anything is written, or the move
        // below would put a network role's grants on the site's role.
        let stored: Option<(Option<Uuid>, Option<String>)> =
            sqlx::query_as("SELECT tenant_id, machine_name FROM roles WHERE id = $1 FOR UPDATE")
                .bind(role.id)
                .fetch_optional(&mut *tx)
                .await
                .context("failed to look up the role by id")?;
        if let Some((Some(_), _)) = stored {
            anyhow::bail!(
                "role {} is a site's own role and is not imported as a network role",
                role.id
            );
        }
        if role.is_admin
            && (role.id == crate::models::role::well_known::ANONYMOUS_ROLE_ID
                || role.id == crate::models::role::well_known::AUTHENTICATED_ROLE_ID)
        {
            anyhow::bail!(
                "role {} is a built-in role, which nobody is assigned, and cannot have the every permission setting",
                role.id
            );
        }
        if role.requires_factor()
            && (role.id == crate::models::role::well_known::ANONYMOUS_ROLE_ID
                || role.machine_name == crate::models::role::well_known::ANONYMOUS_MACHINE_NAME)
        {
            anyhow::bail!(
                "role {}: {}",
                role.id,
                crate::models::role::ANONYMOUS_NO_FACTOR
            );
        }
        let stored_machine = stored.and_then(|(_, machine)| machine);
        let file_names_machine = !role.machine_name.is_empty();
        let machine_name = if !role.machine_name.is_empty() {
            role.machine_name.clone()
        } else if let Some(machine) = &stored_machine {
            machine.clone()
        } else {
            machine_name_from_label(&role.name)
        };
        anyhow::ensure!(
            is_valid_machine_name(&machine_name),
            "role {}: {machine_name:?} is not a machine name (lowercase letters, digits and underscores)",
            role.id
        );
        if let Some(stored_machine) = &stored_machine {
            anyhow::ensure!(
                *stored_machine == machine_name,
                "role {} has the machine name {stored_machine:?} and a role's machine name \
                 cannot be changed (the file says {machine_name:?})",
                role.id
            );
        }
        // The two built in roles keep their fixed ids: the permission service
        // loads their grants by id, so another id under their machine name
        // would orphan every implicit grant.
        if machine_name == crate::models::role::well_known::ANONYMOUS_MACHINE_NAME
            || machine_name == crate::models::role::well_known::AUTHENTICATED_MACHINE_NAME
        {
            let canonical =
                if machine_name == crate::models::role::well_known::ANONYMOUS_MACHINE_NAME {
                    crate::models::role::well_known::ANONYMOUS_ROLE_ID
                } else {
                    crate::models::role::well_known::AUTHENTICATED_ROLE_ID
                };
            anyhow::ensure!(
                role.id == canonical,
                "role {}: {machine_name:?} is a built in role and keeps the id {canonical}",
                role.id
            );
        }
        // The label is unique among network roles.
        let label_taken: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM roles WHERE name = $1 AND id <> $2 AND machine_name <> $3 \
             AND tenant_id IS NULL",
        )
        .bind(&role.name)
        .bind(role.id)
        .bind(&machine_name)
        .fetch_optional(&mut *tx)
        .await
        .context("failed to look up the role by label")?;
        anyhow::ensure!(
            label_taken.is_none(),
            "role {}: the label {:?} belongs to another role",
            role.id,
            role.name
        );
        let old: Option<(Uuid, String, bool, bool)> = sqlx::query_as(
            "SELECT id, name, requires_second_factor, second_factor_by_default FROM roles \
             WHERE machine_name = $1 AND id <> $2 AND tenant_id IS NULL FOR UPDATE",
        )
        .bind(&machine_name)
        .bind(role.id)
        .fetch_optional(&mut *tx)
        .await
        .context("failed to look up the role by machine name")?;
        let mut moved: (Vec<String>, Vec<Uuid>) = (Vec::new(), Vec::new());
        // A file that does not say leaves the stored role as it is. A role the
        // import makes gets what any new role gets, and a requirement it is
        // made with is one by default (B676), as is one carried over unchanged
        // from the row it replaces. A file that turns it on turns it on as if
        // by hand.
        let mut requires_factor = role.requires_second_factor;
        let mut new_requires = requires_factor.unwrap_or_else(|| {
            crate::models::role::requires_factor_by_default(&machine_name, role.is_admin, false)
        });
        let mut new_by_default = new_requires;
        if let Some((old, old_label, old_requires, old_by_default)) = old {
            requires_factor = requires_factor.or(Some(old_requires));
            new_requires = requires_factor.unwrap_or(old_requires);
            new_by_default = new_requires && old_requires && old_by_default;
            // A file from before machine names derives its machine name from
            // the label; two labels can derive the same one, and the second
            // is a different role, not the first under a new id.
            anyhow::ensure!(
                file_names_machine || old_label == role.name,
                "role {}: the machine name {machine_name:?} derived from {:?} is already the \
                 role {old_label:?}; name it in the file",
                role.id,
                role.name
            );
            // The old row is locked above, so an assignment or a grant cannot
            // commit between this read and the delete. Read what it holds,
            // then free its names for the row being saved.
            moved.0 =
                sqlx::query_scalar("SELECT permission FROM role_permissions WHERE role_id = $1")
                    .bind(old)
                    .fetch_all(&mut *tx)
                    .await?;
            moved.1 = sqlx::query_scalar("SELECT user_id FROM user_roles WHERE role_id = $1")
                .bind(old)
                .fetch_all(&mut *tx)
                .await?;
            // The move is the same role arriving under its file's id, so the
            // guard that keeps the `system` role's row lets this transaction
            // remove the old row (`20261231003202_service_account_protection.sql`).
            sqlx::query("SELECT set_config('trovato.role_rekey', 'on', true)")
                .execute(&mut *tx)
                .await?;
            sqlx::query("DELETE FROM roles WHERE id = $1")
                .bind(old)
                .execute(&mut *tx)
                .await?;
        }
        sqlx::query(
            "INSERT INTO roles (id, machine_name, name, created, is_admin, requires_second_factor, \
             second_factor_by_default) VALUES ($1, $2, $3, $4, $5, $7, $8) \
             ON CONFLICT (id) DO UPDATE SET name = EXCLUDED.name, created = EXCLUDED.created, \
             is_admin = EXCLUDED.is_admin, \
             requires_second_factor = COALESCE($6, roles.requires_second_factor), \
             second_factor_by_default = roles.second_factor_by_default \
               AND COALESCE($6, roles.requires_second_factor) = roles.requires_second_factor \
             WHERE roles.tenant_id IS NULL",
        )
        .bind(role.id)
        .bind(&machine_name)
        .bind(&role.name)
        .bind(role.created)
        .bind(role.is_admin)
        .bind(requires_factor)
        .bind(new_requires)
        .bind(new_by_default)
        .execute(&mut *tx)
        .await
        .context("failed to save role")?;
        sqlx::query(
            "INSERT INTO role_permissions (role_id, permission) \
             SELECT $1, unnest($2::text[]) ON CONFLICT DO NOTHING",
        )
        .bind(role.id)
        .bind(&moved.0)
        .execute(&mut *tx)
        .await
        .context("failed to move the grants to the imported role")?;
        sqlx::query(
            "INSERT INTO user_roles (user_id, role_id) \
             SELECT unnest($1::uuid[]), $2 ON CONFLICT DO NOTHING",
        )
        .bind(&moved.1)
        .bind(role.id)
        .execute(&mut *tx)
        .await
        .context("failed to move the members to the imported role")?;
        guard.finish(&mut tx, "importing this role").await?;
        tx.commit().await?;
        Ok(())
    }

    async fn delete_role(&self, id: &str) -> Result<bool> {
        let uuid = id.parse::<Uuid>().context("invalid role UUID")?;
        // A site's own role is the site's, never a config entity.
        let mut tx = self.pool.begin().await?;
        let guard = crate::models::role::AdminGuard::begin(&mut tx).await?;
        let r = sqlx::query("DELETE FROM roles WHERE id = $1 AND tenant_id IS NULL")
            .bind(uuid)
            .execute(&mut *tx)
            .await
            .context("failed to delete role")?;
        guard.finish(&mut tx, "deleting this role").await?;
        tx.commit().await?;
        Ok(r.rows_affected() > 0)
    }

    async fn list_roles(&self, _filter: Option<&ConfigFilter>) -> Result<Vec<ConfigEntity>> {
        let rows: Vec<crate::models::Role> = sqlx::query_as(
            "SELECT id, machine_name, name, created, is_admin, requires_second_factor, \
             second_factor_by_default FROM roles \
             WHERE tenant_id IS NULL ORDER BY name",
        )
        .fetch_all(&self.pool)
        .await
        .context("failed to list roles")?;
        Ok(rows.into_iter().map(ConfigEntity::Role).collect())
    }

    // ---- Stage helpers ----

    async fn load_stage(&self, id: &str) -> Result<Option<ConfigEntity>> {
        let uuid = id.parse::<Uuid>().context("invalid stage UUID")?;
        let row = crate::models::Stage::find_by_id(&self.pool, uuid).await?;
        Ok(row.map(ConfigEntity::Stage))
    }

    /// Upsert a stage across its two tables, under the stage's own UUID.
    ///
    /// A stage lives in `category_tag` (label, description, weight) plus
    /// `stage_config` (machine_name, visibility, is_default), so an update has to
    /// touch both — updating only `stage_config` silently discarded a relabelled
    /// or reweighted stage. The create path uses the stage's declared UUID rather
    /// than a fresh one so that `config import` is idempotent and the file's `id`
    /// is the identity that actually lands.
    ///
    /// There are **three** states to handle, not two, and the middle one is what
    /// an export/import round trip produces. A stage's `category_tag` row is
    /// exported as a `tag` entity as well as inside the `stage` entity, and tags
    /// import before stages, so by the time the stage file is applied its tag row
    /// already exists while its `stage_config` row does not. Branching on
    /// "does the stage exist" alone read that as absent and took the create path,
    /// whose `category_tag` insert then collided on the primary key: exporting a
    /// site's configuration and importing it into an empty database failed on
    /// every stage the site had added.
    ///
    /// A site's own import writes a stage of that site, as its screen would.
    async fn save_stage(&self, stage: &crate::models::Stage) -> Result<()> {
        if crate::tenant_scope::write_tenant() != crate::models::tenant::DEFAULT_TENANT_ID {
            return self.save_site_stage(stage).await;
        }
        let existing_tag: Option<(String, Uuid)> =
            sqlx::query_as("SELECT category_id, tenant_id FROM category_tag_rows WHERE id = $1")
                .bind(stage.id)
                .fetch_optional(&self.pool)
                .await
                .context("failed to check for an existing stage tag")?;
        if let Some((_, holder)) = &existing_tag
            && *holder != crate::models::tenant::DEFAULT_TENANT_ID
        {
            anyhow::bail!("stage {} cannot be saved: it is another site's", stage.id);
        }
        let existing_tag_category = existing_tag.map(|(category, _)| category);

        match existing_tag_category.as_deref() {
            // Neither row exists: an ordinary create, which validates the
            // machine name and visibility on the way in.
            None => {
                let input = crate::models::CreateStage {
                    label: stage.label.clone(),
                    machine_name: stage.machine_name.clone(),
                    description: stage.description.clone(),
                    visibility: Some(stage.visibility.to_string()),
                    is_default: Some(stage.is_default),
                    weight: Some(stage.weight),
                };
                crate::models::Stage::create_with_id(&self.pool, stage.id, input).await?;
            }

            // The tag is a stage tag. Its `stage_config` row may or may not be
            // there, so both are written as upserts and the two cases collapse.
            Some("stages") => {
                let mut tx = self
                    .pool
                    .begin()
                    .await
                    .context("failed to start stage save transaction")?;

                sqlx::query(
                    "UPDATE category_tag SET label = $1, description = $2, weight = $3, \
                     changed = $4 WHERE id = $5 AND category_id = 'stages'",
                )
                .bind(&stage.label)
                .bind(&stage.description)
                .bind(stage.weight)
                .bind(chrono::Utc::now().timestamp())
                .bind(stage.id)
                .execute(&mut *tx)
                .await
                .context("failed to update stage tag")?;

                sqlx::query(
                    "INSERT INTO stage_config (tag_id, machine_name, visibility, is_default) \
                     VALUES ($1, $2, $3, $4) \
                     ON CONFLICT (tag_id) DO UPDATE SET \
                     machine_name = EXCLUDED.machine_name, \
                     visibility = EXCLUDED.visibility, \
                     is_default = EXCLUDED.is_default",
                )
                .bind(stage.id)
                .bind(&stage.machine_name)
                .bind(stage.visibility.to_string())
                .bind(stage.is_default)
                .execute(&mut *tx)
                .await
                .context("failed to save stage config")?;

                tx.commit()
                    .await
                    .context("failed to commit stage save transaction")?;
            }

            // The UUID is already a tag in some other category. Adopting it would
            // make a stage out of somebody's topic term, so refuse and say so.
            Some(other) => anyhow::bail!(
                "stage {} cannot be saved: that id already belongs to a tag in category '{other}'",
                stage.id
            ),
        }

        // The file's timestamps, as for every other config entity, so an
        // exported stage reads back the same from another install.
        sqlx::query(
            "UPDATE category_tag SET created = $1, changed = $2 \
             WHERE id = $3 AND category_id = 'stages'",
        )
        .bind(stage.created)
        .bind(stage.changed)
        .bind(stage.id)
        .execute(&self.pool)
        .await
        .context("failed to set the stage's timestamps")?;
        // A stage that was there is a tag changed (a new one was announced
        // by its create).
        if existing_tag_category.is_some() {
            crate::gather::term_taps::updated_id(&self.pool, stage.id).await;
        }

        Ok(())
    }

    /// [`Self::save_stage`] for a site other than the main one.
    async fn save_site_stage(&self, stage: &crate::models::Stage) -> Result<()> {
        let existing = crate::models::Stage::find_by_id(&self.pool, stage.id).await?;
        if let Some(existing) = existing {
            if existing.is_default && !stage.is_default {
                // New content has to land somewhere: with no stage marked, on Live.
                let live = crate::models::UpdateStage {
                    is_default: Some(true),
                    ..Default::default()
                };
                crate::models::Stage::update(&self.pool, crate::models::stage::LIVE_STAGE_ID, live)
                    .await?;
            }
            let input = crate::models::UpdateStage {
                label: Some(stage.label.clone()),
                machine_name: Some(stage.machine_name.clone()),
                description: Some(stage.description.clone()),
                visibility: Some(stage.visibility.to_string()),
                is_default: Some(stage.is_default),
                weight: Some(stage.weight),
            };
            crate::models::Stage::update(&self.pool, stage.id, input).await?;
        } else {
            let input = crate::models::CreateStage {
                label: stage.label.clone(),
                machine_name: stage.machine_name.clone(),
                description: stage.description.clone(),
                visibility: Some(stage.visibility.to_string()),
                is_default: Some(stage.is_default),
                weight: Some(stage.weight),
            };
            crate::models::Stage::create_with_id(&self.pool, stage.id, input).await?;
        }
        // The file's timestamps, as for the main site's.
        sqlx::query(
            "UPDATE category_tag SET created = $1, changed = $2 \
             WHERE id = $3 AND category_id = 'stages' AND tenant_id = $4",
        )
        .bind(stage.created)
        .bind(stage.changed)
        .bind(stage.id)
        .bind(crate::tenant_scope::write_tenant())
        .execute(&self.pool)
        .await
        .context("failed to set the stage's timestamps")?;
        Ok(())
    }

    async fn delete_stage(&self, id: &str) -> Result<bool> {
        let uuid = id.parse::<Uuid>().context("invalid stage UUID")?;
        let r = sqlx::query(
            "DELETE FROM stage_config c USING category_tag t \
             WHERE c.tag_id = $1 AND t.id = c.tag_id AND t.tenant_id = $2",
        )
        .bind(uuid)
        .bind(crate::tenant_scope::write_tenant())
        .execute(&self.pool)
        .await
        .context("failed to delete stage config")?;
        Ok(r.rows_affected() > 0)
    }

    async fn list_stages(&self, _filter: Option<&ConfigFilter>) -> Result<Vec<ConfigEntity>> {
        let rows = crate::models::Stage::list_all(&self.pool).await?;
        Ok(rows.into_iter().map(ConfigEntity::Stage).collect())
    }

    // ---- Tile helpers ----

    async fn load_tile(&self, id: &str) -> Result<Option<ConfigEntity>> {
        let uuid = id.parse::<Uuid>().context("invalid tile UUID")?;
        let row = sqlx::query_as::<_, Tile>(tiles_sql!("SELECT *", "WHERE id = $1"))
            .bind(uuid)
            .fetch_optional(&self.pool)
            .await
            .context("failed to load tile")?;
        Ok(row.map(ConfigEntity::Tile))
    }

    /// Store a tile as its file says. One that is there keeps its site, its
    /// machine name and the date it was made.
    ///
    /// A file from before tiles were items may hold what no tile holds any more
    /// (a stage, a type nothing draws, a second tile of one name): it is stored
    /// as the upgrade stored such a tile, and the import's report says so.
    async fn save_tile(&self, tile: &Tile) -> Result<()> {
        let here = crate::tenant_scope::write_tenant();
        let mut tx = self.pool.begin().await.context("failed to save tile")?;
        let stored = tile_store::lock(&mut tx, tile.id, None).await?;
        let mut tile = tile.clone();
        let (tenant, mut notes) = match &stored {
            Some((stored, tenant)) => {
                if *tenant != here && crate::tenant_scope::site_host_tenant().is_some() {
                    anyhow::bail!(
                        "tile '{}' is stored on another site or the network",
                        tile.id
                    );
                }
                tile.machine_name.clone_from(&stored.machine_name);
                tile.created = stored.created;
                (*tenant, Vec::new())
            }
            None => {
                crate::theme::default_tiles::lock_names(&mut tx, here).await?;
                let free = tile_store::free_name(&mut tx, here, &tile.machine_name).await?;
                let taken = (free != tile.machine_name)
                    .then(|| format!("its machine name is taken, so it is named {free}"));
                tile.machine_name = free;
                (here, taken.into_iter().collect())
            }
        };
        let stored = stored.map(|(stored, _)| stored);
        let (row, more) = TileRow::of(&mut tx, &tile, tenant, stored.as_ref()).await?;
        match &stored {
            Some(stored) => row.store(&mut tx, stored).await?,
            None => row.insert(&mut tx).await?,
        }
        tx.commit().await.context("failed to save tile")?;
        row.keep_patterns();
        tile_store::written(tenant);
        notes.extend(more);
        self.coming().warnings.extend(
            notes
                .iter()
                .map(|note| format!("tile {} ({}): {note}", tile.machine_name, tile.id)),
        );
        Ok(())
    }

    async fn delete_tile(&self, id: &str) -> Result<bool> {
        let uuid = id.parse::<Uuid>().context("invalid tile UUID")?;
        let mut tx = self.pool.begin().await.context("failed to delete tile")?;
        let gone = tile_store::delete(&mut tx, &[uuid], None).await?;
        tx.commit().await.context("failed to delete tile")?;
        gone.iter().copied().for_each(tile_store::written);
        Ok(!gone.is_empty())
    }

    async fn list_tiles(&self, _filter: Option<&ConfigFilter>) -> Result<Vec<ConfigEntity>> {
        let rows: Vec<Tile> = sqlx::query_as(sqlx::AssertSqlSafe(
            crate::services::site_menu::without_seeded_tiles(tiles_sql!(
                "SELECT *",
                "WHERE true /*SEEDED*/ ORDER BY region, weight, label, id"
            )),
        ))
        .fetch_all(&self.pool)
        .await
        .context("failed to list tiles")?;
        Ok(rows.into_iter().map(ConfigEntity::Tile).collect())
    }

    // ---- MenuLink helpers ----

    async fn load_menu_link(&self, id: &str) -> Result<Option<ConfigEntity>> {
        let uuid = id.parse::<Uuid>().context("invalid menu_link UUID")?;
        let row = sqlx::query_as::<_, FiledLink>(concat!(
            "SELECT *, ",
            follows_page!(),
            " FROM ",
            links!(),
            " menu_link WHERE id = $1"
        ))
        .bind(uuid)
        .fetch_optional(&self.pool)
        .await
        .context("failed to load menu link")?;
        Ok(row.map(FiledLink::entity))
    }

    /// Store one link of a set, whose menus are held. Everything its file
    /// declares is written, but for `created` of a link that is there and a
    /// parent on another site, which is no parent; `said` gets what a person is
    /// told of it. A link whose file says that it follows its page does so when the
    /// page is there, and is written with the page's id when it is not.
    async fn save_menu_link(
        conn: &mut sqlx::PgConnection,
        link: &crate::models::MenuLink,
        set: &std::collections::HashSet<Uuid>,
        said: &mut Vec<String>,
    ) -> Result<()> {
        let before =
            menu_link_store::lock(&mut *conn, link.id, None, &[link.menu_name.as_str()]).await?;
        let tenant = match &before {
            Some(before) => before.tenant_id,
            None => crate::tenant_scope::write_tenant(),
        };
        if crate::tenant_scope::site_host_tenant().is_some()
            && tenant != crate::tenant_scope::write_tenant()
        {
            return Err(menu_link_store::HeldElsewhere(link.id).into());
        }
        let mut link = link.clone();
        let mut parent_menu = None;
        if let Some(parent) = link.parent_id {
            let of: Option<(Uuid, String)> =
                sqlx::query_as("SELECT tenant_id, menu_name FROM item WHERE id = $1 AND kind = 7")
                    .bind(parent)
                    .fetch_optional(&mut *conn)
                    .await
                    .context("failed to look up a menu link's parent")?;
            match of {
                Some((site, _)) if site != tenant => {
                    said.push(format!(
                        "menu link {} \"{}\": its parent {parent} is on another site, so it is \
                         at the top of its menu",
                        link.id, link.title
                    ));
                    link.parent_id = None;
                }
                Some((_, menu)) => {
                    if menu != link.menu_name {
                        said.push(format!(
                            "menu link {} \"{}\": its parent {parent} is in the menu \"{menu}\", \
                             so it is drawn at the top of its own menu, \"{}\"",
                            link.id, link.title, link.menu_name
                        ));
                    }
                    parent_menu = Some(menu);
                }
                None => {}
            }
        }
        let checks = Checks::OfASet {
            set,
            parent_menu: parent_menu.as_deref(),
        };
        let mut leads = None;
        if link.follows_page
            && let Some(page) = menu_link_store::targets_of(&mut *conn, tenant, &[&link.path])
                .await?
                .remove(&link.path)
        {
            match &before {
                // It does so already: the address it has now is no change.
                Some(before) if before.link.follows_page && before.target() == Some(page) => {
                    link.path.clone_from(&before.link.path);
                }
                _ => {
                    leads = Some(menu_link_store::LeadsTo {
                        target: Some(page),
                        written: None,
                    });
                }
            }
        }
        let led = leads.is_some();
        match before {
            Some(before) => {
                link.created = before.link.created;
                menu_link_store::store(&mut *conn, &before, &link, leads, checks).await?;
            }
            None => menu_link_store::insert(&mut *conn, tenant, &link, leads, checks).await?,
        }
        if led {
            menu_link_store::refuse_drawn_path(conn, link.id, checks).await?;
        }
        Ok(())
    }

    /// Lock the menus the `links` of a set go to and those they are in now, site
    /// by site, and answer the menus of each site.
    async fn hold_menus_of(
        conn: &mut sqlx::PgConnection,
        links: &[&crate::models::MenuLink],
    ) -> Result<std::collections::BTreeMap<Uuid, std::collections::BTreeSet<String>>> {
        let ids: Vec<Uuid> = links.iter().map(|link| link.id).collect();
        let stored: Vec<(Uuid, Uuid, String)> = sqlx::query_as(
            "SELECT id, tenant_id, menu_name FROM item WHERE id = ANY($1) AND kind = 7",
        )
        .bind(&ids)
        .fetch_all(&mut *conn)
        .await
        .context("failed to read where the menu links are")?;
        let mut menus: std::collections::BTreeMap<_, std::collections::BTreeSet<String>> =
            Default::default();
        let mut sites = std::collections::HashMap::new();
        for (id, site, menu) in stored {
            sites.insert(id, site);
            menus.entry(site).or_default().insert(menu);
        }
        let here = crate::tenant_scope::write_tenant();
        for link in links {
            let site = sites.get(&link.id).copied().unwrap_or(here);
            menus
                .entry(site)
                .or_default()
                .insert(link.menu_name.clone());
        }
        for (site, names) in &menus {
            let names: Vec<&str> = names.iter().map(String::as_str).collect();
            menu_link_store::hold_menus(&mut *conn, *site, &names).await?;
        }
        Ok(menus)
    }

    async fn delete_menu_link(&self, id: &str) -> Result<bool> {
        let uuid = id.parse::<Uuid>().context("invalid menu_link UUID")?;
        crate::models::MenuLink::delete(&self.pool, uuid).await
    }

    async fn list_menu_links(&self, _filter: Option<&ConfigFilter>) -> Result<Vec<ConfigEntity>> {
        let rows: Vec<FiledLink> = sqlx::query_as(sqlx::AssertSqlSafe(
            crate::services::site_menu::without_seeded_links(concat!(
                "SELECT *, ",
                follows_page!(),
                " FROM ",
                links!(),
                " menu_link WHERE true /*SEEDED*/ ORDER BY menu_name, weight, title, id",
            )),
        ))
        .fetch_all(&self.pool)
        .await
        .context("failed to list menu links")?;
        Ok(rows.into_iter().map(FiledLink::entity).collect())
    }

    /// What [`ConfigStorage::load`] does.
    fn load_entity<'a>(
        &'a self,
        entity_type: &'a str,
        id: &'a str,
    ) -> Shallow<'a, Result<Option<ConfigEntity>>> {
        shallow(self.load_entity_boxed(entity_type, id))
    }

    async fn load_entity_boxed(&self, entity_type: &str, id: &str) -> Result<Option<ConfigEntity>> {
        match entity_type {
            entity_types::ITEM_TYPE => self.load_item_type(id).await,
            entity_types::SEARCH_FIELD_CONFIG => self.load_search_field_config(id).await,
            entity_types::CATEGORY => self.load_category(id).await,
            entity_types::TAG => self.load_tag(id).await,
            entity_types::VARIABLE => self.load_variable(id).await,
            entity_types::LANGUAGE => self.load_language(id).await,
            entity_types::GATHER_QUERY => self.load_gather_query(id).await,
            entity_types::URL_ALIAS => self.load_url_alias(id).await,
            entity_types::ITEM => self.load_item(id).await,
            entity_types::ITEM_TRANSLATION => self.load_item_translation(id).await,
            entity_types::ROLE => self.load_role(id).await,
            entity_types::STAGE => self.load_stage(id).await,
            entity_types::TILE => self.load_tile(id).await,
            entity_types::TEXT_FORMAT => Ok(crate::content::text_format::find(&self.pool, id)
                .await?
                .map(ConfigEntity::TextFormat)),
            entity_types::MENU => Ok(crate::models::Menu::record(&self.pool, id)
                .await?
                .map(ConfigEntity::Menu)),
            entity_types::MENU_LINK => self.load_menu_link(id).await,
            entity_types::FILE => self.load_file(id).await,
            entity_types::LENS => {
                let Some((item_type, lens)) = crate::display::store::split_id(id) else {
                    return Ok(None);
                };
                Ok(crate::display::store::find(&self.pool, item_type, lens)
                    .await?
                    .map(|l| ConfigEntity::Lens(super::ConfigLens::from_stored(l))))
            }
            entity_types::VOTE_KIND => Ok(crate::votes::kinds::find(&self.pool, id)
                .await?
                .map(ConfigEntity::VoteKind)),
            entity_types::PLUGIN_STATUS => Ok(plugin_config::load_status(&self.pool, id)
                .await?
                .map(ConfigEntity::PluginStatus)),
            other if self.is_plugin_table(other) => Ok(plugin_config::list_rows(&self.pool, other)
                .await?
                .into_iter()
                .find(|r| r.id == id)
                .map(ConfigEntity::PluginRow)),
            _ => Err(anyhow::anyhow!("unknown entity type: {entity_type}")),
        }
    }

    /// What [`ConfigStorage::save`] does.
    fn save_entity<'a>(&'a self, entity: &'a ConfigEntity) -> Shallow<'a, Result<()>> {
        shallow(self.save_entity_boxed(entity))
    }

    async fn save_entity_boxed(&self, entity: &ConfigEntity) -> Result<()> {
        // What navigation is built from: the links, what their paths stand for,
        // and the titles a localized label is read from.
        let navigation = matches!(
            entity,
            ConfigEntity::Menu(_)
                | ConfigEntity::MenuLink(_)
                | ConfigEntity::UrlAlias(_)
                | ConfigEntity::Item(_)
                | ConfigEntity::ItemTranslation(_)
        );
        let saved = match entity {
            ConfigEntity::ItemType(t) => self.save_item_type(t).await,
            ConfigEntity::SearchFieldConfig(f) => self.save_search_field_config(f).await,
            ConfigEntity::Category(c) => self.save_category(c).await,
            ConfigEntity::Tag(t) => self.save_tag(t).await,
            ConfigEntity::Variable { key, value } => self.save_variable(key, value).await,
            ConfigEntity::Language(l) => self.save_language(l).await,
            ConfigEntity::GatherQuery(q) => self.save_gather_query(q).await,
            ConfigEntity::UrlAlias(a) => self.save_url_alias(a).await,
            ConfigEntity::Item(i) => self.save_item(i).await,
            ConfigEntity::ItemTranslation(t) => self.save_item_translation(t).await,
            ConfigEntity::Role(r) => self.save_role(r).await,
            ConfigEntity::Stage(s) => self.save_stage(s).await,
            ConfigEntity::Tile(t) => self.save_tile(t).await,
            ConfigEntity::Menu(m) => m.save_imported(&self.pool).await.map(|said| {
                self.coming().warnings.extend(said);
            }),
            ConfigEntity::MenuLink(m) => match ConfigStorage::save_menu_links(self, &[m]).await {
                Ok(saved) => saved.into_iter().collect(),
                Err(e) => Err(e),
            },
            ConfigEntity::TextFormat(f) => {
                let saved = crate::content::text_format::save(&self.pool, f).await;
                if saved.is_ok() {
                    crate::content::text_format::changed(&self.pool).await;
                }
                saved
            }
            ConfigEntity::File(f) => self.save_file(f).await,
            ConfigEntity::Lens(l) => self.save_lens(l).await,
            ConfigEntity::VoteKind(k) => self.save_vote_kind(k).await,
            ConfigEntity::PluginStatus(p) => self.save_plugin_status(p).await,
            ConfigEntity::PluginRow(r) => plugin_config::save_row(&self.pool, r).await,
        };
        if matches!(entity, ConfigEntity::UrlAlias(_)) {
            crate::models::MenuLink::led();
        } else if navigation {
            crate::menu::invalidate_config_menus();
        }
        saved
    }

    /// What [`ConfigStorage::delete`] does.
    fn delete_entity<'a>(&'a self, entity_type: &'a str, id: &'a str) -> Shallow<'a, Result<bool>> {
        shallow(self.delete_entity_boxed(entity_type, id))
    }

    async fn delete_entity_boxed(&self, entity_type: &str, id: &str) -> Result<bool> {
        let navigation = matches!(
            entity_type,
            entity_types::MENU
                | entity_types::MENU_LINK
                | entity_types::URL_ALIAS
                | entity_types::ITEM
                | entity_types::ITEM_TRANSLATION
        );
        let deleted = match entity_type {
            entity_types::ITEM_TYPE => self.delete_item_type(id).await,
            entity_types::SEARCH_FIELD_CONFIG => self.delete_search_field_config(id).await,
            entity_types::CATEGORY => self.delete_category(id).await,
            entity_types::TAG => self.delete_tag(id).await,
            entity_types::VARIABLE => self.delete_variable(id).await,
            entity_types::LANGUAGE => self.delete_language(id).await,
            entity_types::GATHER_QUERY => self.delete_gather_query(id).await,
            entity_types::URL_ALIAS => self.delete_url_alias(id).await,
            entity_types::ITEM => self.delete_item(id).await,
            entity_types::ITEM_TRANSLATION => self.delete_item_translation(id).await,
            entity_types::ROLE => self.delete_role(id).await,
            entity_types::STAGE => self.delete_stage(id).await,
            entity_types::TILE => self.delete_tile(id).await,
            entity_types::TEXT_FORMAT => {
                let deleted = crate::content::text_format::delete(&self.pool, id).await;
                if matches!(deleted, Ok(true)) {
                    crate::content::text_format::changed(&self.pool).await;
                }
                deleted
            }
            entity_types::MENU => crate::models::Menu::delete_record(&self.pool, id).await,
            entity_types::MENU_LINK => self.delete_menu_link(id).await,
            entity_types::FILE => self.delete_file(id).await,
            entity_types::LENS => match crate::display::store::split_id(id) {
                Some((item_type, lens)) => {
                    let gone = crate::display::store::delete(&self.pool, item_type, lens).await?;
                    if gone {
                        let entity = crate::display::store::AUDIT_ENTITY;
                        self.record("delete", entity, id, serde_json::json!({}))
                            .await;
                    }
                    Ok(gone)
                }
                None => Ok(false),
            },
            entity_types::VOTE_KIND => crate::votes::kinds::delete(&self.pool, id).await,
            entity_types::PLUGIN_STATUS => plugin_config::delete_status(&self.pool, id).await,
            _ => Err(anyhow::anyhow!("unknown entity type: {entity_type}")),
        };
        if entity_type == entity_types::URL_ALIAS {
            crate::models::MenuLink::led();
        } else if navigation {
            crate::menu::invalidate_config_menus();
        }
        deleted
    }

    /// What `prepare_taps` does.
    fn prepare_taps_shallow<'a>(
        &'a self,
        entity_type: &'a str,
    ) -> crate::shallow::Shallow<'a, Result<()>> {
        crate::shallow::shallow(self.prepare_taps_boxed(entity_type))
    }

    async fn prepare_taps_boxed(&self, entity_type: &str) -> Result<()> {
        const OF_TAGS: [&str; 3] = [
            "tap_categories_term_insert",
            "tap_categories_term_update",
            "tap_categories_term_delete",
        ];
        match entity_type {
            entity_types::TAG | entity_types::STAGE => {
                if self.lifecycle.is_some() && self.taps_declared(&OF_TAGS).await? {
                    self.lifecycle_state().await?;
                }
            }
            entity_types::ITEM_TRANSLATION => {
                self.item_update_taps().await?;
            }
            _ => {}
        }
        Ok(())
    }
}

#[async_trait]
impl ConfigStorage for DirectConfigStorage {
    fn field_kinds(&self) -> Option<&crate::content::field_kinds::FieldKinds> {
        self.field_kinds.get()
    }

    // Not an `async fn`: see `crate::shallow`.
    fn load<'life0, 'life1, 'life2, 'async_trait>(
        &'life0 self,
        entity_type: &'life1 str,
        id: &'life2 str,
    ) -> crate::shallow::Shallow<'async_trait, Result<Option<ConfigEntity>>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        'life2: 'async_trait,
        Self: 'async_trait,
    {
        self.load_entity(entity_type, id)
    }

    // Not an `async fn`: see `crate::shallow`.
    fn save<'life0, 'life1, 'async_trait>(
        &'life0 self,
        entity: &'life1 ConfigEntity,
    ) -> crate::shallow::Shallow<'async_trait, Result<()>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        self.save_entity(entity)
    }

    async fn save_menu_links(&self, links: &[&crate::models::MenuLink]) -> Result<Vec<Result<()>>> {
        let mut tx = self
            .pool
            .begin()
            .await
            .context("failed to start saving menu links")?;
        let menus = Self::hold_menus_of(&mut tx, links).await?;
        // Those of the import's whole set too, which has left out what is stored
        // as it is.
        let mut set = self.coming().ids.as_ref().clone();
        set.extend(links.iter().map(|link| link.id));
        let mut said = Vec::new();
        let mut stored = Vec::with_capacity(links.len());
        let mut saved = Vec::with_capacity(links.len());
        for link in links {
            // A savepoint each, so a refused link leaves the others.
            let mut one = sqlx::Acquire::begin(&mut tx)
                .await
                .context("failed to start saving a menu link")?;
            let result = Self::save_menu_link(&mut one, link, &set, &mut said)
                .await
                .context("failed to save menu link");
            match result {
                Ok(()) => {
                    one.commit().await.context("failed to save a menu link")?;
                    stored.push(link.id);
                    // Once, and as soon as they are many: the rest look for theirs
                    // among them.
                    if stored.len() == menu_link_store::MANY {
                        menu_link_store::told_of(&mut tx, stored.len()).await?;
                    }
                }
                Err(_) => one
                    .rollback()
                    .await
                    .context("failed to leave a menu link")?,
            }
            saved.push(result);
        }
        menu_link_store::write_references(&mut tx, &stored).await?;
        for (site, names) in &menus {
            let names: Vec<&str> = names.iter().map(String::as_str).collect();
            said.extend(menu_link_store::settle_menus(&mut tx, *site, &names).await?);
            said.extend(menu_link_store::drawn_alike(&mut tx, *site, &names, &stored).await?);
        }
        tx.commit().await.context("failed to save the menu links")?;
        for site in menus.keys() {
            crate::models::MenuLink::written(*site);
        }
        self.coming().warnings.extend(said);
        Ok(saved)
    }

    // Not an `async fn`: see `crate::shallow`.
    fn delete<'life0, 'life1, 'life2, 'async_trait>(
        &'life0 self,
        entity_type: &'life1 str,
        id: &'life2 str,
    ) -> crate::shallow::Shallow<'async_trait, Result<bool>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        'life2: 'async_trait,
        Self: 'async_trait,
    {
        self.delete_entity(entity_type, id)
    }

    async fn list(
        &self,
        entity_type: &str,
        filter: Option<&ConfigFilter>,
    ) -> Result<Vec<ConfigEntity>> {
        match entity_type {
            entity_types::ITEM_TYPE => self.list_item_types(filter).await,
            entity_types::SEARCH_FIELD_CONFIG => self.list_search_field_configs(filter).await,
            entity_types::CATEGORY => self.list_categories(filter).await,
            entity_types::TAG => self.list_tags(filter).await,
            entity_types::VARIABLE => self.list_variables(filter).await,
            entity_types::LANGUAGE => self.list_languages(filter).await,
            entity_types::GATHER_QUERY => self.list_gather_queries(filter).await,
            entity_types::URL_ALIAS => self.list_url_aliases(filter).await,
            entity_types::ITEM => self.list_items(filter).await,
            entity_types::ITEM_TRANSLATION => self.list_item_translations(filter).await,
            entity_types::ROLE => self.list_roles(filter).await,
            entity_types::STAGE => self.list_stages(filter).await,
            entity_types::TILE => self.list_tiles(filter).await,
            entity_types::TEXT_FORMAT => Ok(crate::content::text_format::list(&self.pool)
                .await?
                .into_iter()
                .map(ConfigEntity::TextFormat)
                .collect()),
            entity_types::MENU => Ok(crate::models::Menu::records(&self.pool)
                .await?
                .into_iter()
                .map(ConfigEntity::Menu)
                .collect()),
            entity_types::MENU_LINK => self.list_menu_links(filter).await,
            entity_types::FILE => self.list_files(filter).await,
            entity_types::LENS => Ok(crate::display::store::list(&self.pool)
                .await?
                .into_iter()
                .map(|l| ConfigEntity::Lens(super::ConfigLens::from_stored(l)))
                .collect()),
            entity_types::VOTE_KIND => Ok(crate::votes::kinds::list(&self.pool)
                .await?
                .into_iter()
                .map(ConfigEntity::VoteKind)
                .collect()),
            entity_types::PLUGIN_STATUS => Ok(plugin_config::list_statuses(&self.pool)
                .await?
                .into_iter()
                .map(ConfigEntity::PluginStatus)
                .collect()),
            other if self.is_plugin_table(other) => Ok(plugin_config::list_rows(&self.pool, other)
                .await?
                .into_iter()
                .map(ConfigEntity::PluginRow)
                .collect()),
            _ => Err(anyhow::anyhow!("unknown entity type: {entity_type}")),
        }
    }

    fn plugins(&self) -> Option<&PluginConfigSet> {
        self.plugins.as_deref()
    }

    fn host_mode(&self) -> bool {
        self.host_mode
    }

    fn forget_files(&self, files: &[Uuid]) {
        self.file_alts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|id, _| !files.contains(id));
    }

    fn expect_items(&self, items: &[Uuid]) {
        Arc::make_mut(&mut self.coming().ids).extend(items);
    }

    async fn missing_links(
        &self,
        items: &[Uuid],
    ) -> Result<Vec<(Uuid, crate::content::field_values::LinkTarget)>> {
        let items: std::collections::HashSet<&Uuid> = items.iter().collect();
        let mut links: Vec<(Uuid, crate::content::field_values::LinkTarget)> = self
            .coming()
            .unchecked
            .iter()
            .filter(|(item, _)| items.contains(item))
            .cloned()
            .collect();
        if links.is_empty() {
            return Ok(links);
        }
        let targets: Vec<Uuid> = links.iter().map(|(_, link)| link.item).collect();
        let mut conn = self.pool.acquire().await?;
        let there = crate::content::field_values::named_items(&mut conn, &targets).await?;
        links.retain(|(_, link)| link.problem(there.get(&link.item)).is_some());
        Ok(links)
    }

    fn take_warnings(&self) -> Vec<String> {
        std::mem::take(&mut self.coming().warnings)
    }

    fn forget_items(&self, items: &[Uuid]) {
        let items: std::collections::HashSet<&Uuid> = items.iter().collect();
        let mut coming = self.coming();
        Arc::make_mut(&mut coming.ids).retain(|id| !items.contains(id));
        coming.unchecked.retain(|(item, _)| !items.contains(item));
    }

    async fn expect_lenses(
        &self,
        coming: &std::collections::BTreeSet<String>,
        enabled: &std::collections::BTreeMap<String, bool>,
    ) -> Result<()> {
        crate::display::store::reload(&self.pool).await?;
        if self.command
            && let Some(plugins) = &self.plugins
        {
            crate::display::plugin_defs::load_for_command(&plugins.dirs_of(enabled));
        }
        self.coming().lenses.extend(coming.iter().cloned());
        Ok(())
    }

    fn forget_lenses(&self, coming: &std::collections::BTreeSet<String>) {
        self.coming().lenses.retain(|name| !coming.contains(name));
    }

    // Not an `async fn`: see `crate::shallow`.
    fn prepare_taps<'life0, 'life1, 'async_trait>(
        &'life0 self,
        entity_type: &'life1 str,
    ) -> crate::shallow::Shallow<'async_trait, Result<()>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        self.prepare_taps_shallow(entity_type)
    }

    fn upload_ceiling(&self) -> u64 {
        self.files
            .as_ref()
            .map_or(crate::file::DEFAULT_UPLOAD_MAX_FILE_SIZE, |files| {
                files.upload_ceiling()
            })
    }
}

/// An upsert that wrote nothing: its id is held by another site or the
/// network, which a write under `--site` never updates.
fn held_elsewhere(saved: sqlx::postgres::PgQueryResult, what: &str, id: &str) -> Result<()> {
    if saved.rows_affected() == 0 {
        anyhow::bail!("{what} '{id}' is stored on another site or the network");
    }
    Ok(())
}

/// A translation with the fields of the item it translates.
#[derive(sqlx::FromRow)]
struct TranslationRow {
    item_id: Uuid,
    language: String,
    title: String,
    fields: serde_json::Value,
    status: i16,
    original: serde_json::Value,
}

impl TranslationRow {
    /// The translation as a config file has it.
    fn into_entity(self) -> ConfigEntity {
        ConfigEntity::ItemTranslation(ConfigItemTranslation {
            item_id: self.item_id,
            language: self.language,
            title: self.title,
            fields: crate::content::translation::whole_links(&self.fields, &self.original),
            status: self.status,
        })
    }
}

/// Row type for variable queries.
#[derive(sqlx::FromRow)]
struct VariableRow {
    key: String,
    value: serde_json::Value,
}

/// Row type for gather_query queries.
#[derive(sqlx::FromRow)]
struct GatherQueryRow {
    query_id: String,
    label: String,
    description: Option<String>,
    definition: serde_json::Value,
    display: serde_json::Value,
    plugin: String,
    created: i64,
    changed: i64,
}

impl GatherQueryRow {
    /// Convert a database row into a [`ConfigEntity::GatherQuery`].
    fn into_config_entity(self) -> Result<ConfigEntity> {
        let definition: QueryDefinition = serde_json::from_value(self.definition).context(
            format!("failed to parse definition for '{}'", self.query_id),
        )?;
        let display: QueryDisplay = serde_json::from_value(self.display)
            .context(format!("failed to parse display for '{}'", self.query_id))?;

        Ok(ConfigEntity::GatherQuery(Box::new(GatherQuery {
            query_id: self.query_id,
            label: self.label,
            description: self.description,
            definition,
            display,
            plugin: self.plugin,
            created: self.created,
            changed: self.changed,
        })))
    }
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn direct_config_storage_is_send_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        // This test ensures DirectConfigStorage implements Send + Sync
        // which is required for async operations
        assert_send_sync::<DirectConfigStorage>();
    }
}
