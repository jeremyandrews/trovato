//! Item service with tap integration.
//!
//! Provides CRUD operations for items with automatic tap invocations
//! for plugin taps (insert, update, delete, view, access).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use moka::sync::Cache;
use sqlx::{AssertSqlSafe, PgPool};
use tracing::{info, warn};
use uuid::Uuid;

use super::field_value;
use super::file_refs::{self, FileReferences};
use super::item_checks::{LinkTargets, LockedCheck, Titles};
use super::kind::{MENU_LINK_CODE, PROFILE_CODE};
use super::media_uploads::{self, MediaUpload, NewMedia, ReadyMedia};
use super::moderation::{self, ModerationWorkflow};
use super::profile_kind::AccountWrite;
use super::reentry::{self, MAX_ITEM_WRITE_DEPTH, WriteTooDeep};
use super::translation::{self, Source, TranslationChange, TranslationWrite, TranslationWritten};
use super::translation_drafts::{self, Asked};
use crate::cache::drop_entries::drop_entries;
use crate::cache::generation::{CacheKind, bump, bump_tenant};
use crate::metrics::{CacheName, Metrics};
use crate::models::item::{DecidedOn, HeldFirst, MovedSinceRead};
use crate::models::menu_link_store::{LinkWrite, OWN_KEYS, without_own_keys};
use crate::models::stage::{LIVE_STAGE_ID, Stage, StageVisibility};
use crate::models::workflow::{WORKFLOW_KEY, Workflow};
use crate::models::{CreateItem, Item, ItemRevision, SiteConfig, UpdateItem};
use crate::plugin::field_guards;
use crate::tap::{RequestServices, RequestState, TapDispatcher, TapResult, UserContext};
use trovato_sdk::types::{AccessResult, FieldAccessResult};

/// `fields`, those of an item of `kind`, as a plugin is sent them: without the keys
/// of a menu link that only the kernel reads.
fn shown_fields(kind: i16, fields: &serde_json::Value) -> std::borrow::Cow<'_, serde_json::Value> {
    if kind == MENU_LINK_CODE {
        without_own_keys(fields)
    } else {
        std::borrow::Cow::Borrowed(fields)
    }
}

/// The JSON of `item` a plugin is sent ([`shown_fields`]).
pub(crate) fn told(item: &Item) -> serde_json::Result<String> {
    match shown_fields(item.kind, &item.fields) {
        std::borrow::Cow::Borrowed(_) => serde_json::to_string(item),
        std::borrow::Cow::Owned(fields) => serde_json::to_string(&Item {
            fields,
            ..item.clone()
        }),
    }
}

/// What the save of a menu link asks for once a plugin's presave led the link
/// elsewhere than `write` does: the plugin's is stored. `None` when none did.
fn led_by_plugin(write: &LinkWrite, fields: Option<&serde_json::Value>) -> Option<LinkWrite> {
    let asked = write.leads.as_ref()?.value();
    let given = fields.and_then(|fields| fields.get(super::menu_link_kind::LINK));
    (given != Some(&asked)).then(|| LinkWrite {
        leads: None,
        ..write.clone()
    })
}

/// Decode a view tap's raw output into the HTML fragment it means.
///
/// `#[plugin_tap]` serializes a tap's return value with `serde_json::to_string`
/// (`crates/plugin-sdk-macros/src/lib.rs`), so a `String`-returning
/// `tap_item_view` arrives here as a **JSON string literal**: wrapped in quotes,
/// with every inner `"` escaped to `\"`. Appending that text to the page
/// verbatim put a stray quote at each end and a backslash inside every
/// double-quoted attribute, so no plugin could render correct markup
/// (**G-VIEW-OUTPUT-JSON-ENCODED**, Argus M3 friction log).
///
/// Four shapes are accepted, in order, which is what makes the fix additive —
/// a tap that already emitted raw HTML keeps working:
///
/// 1. a **JSON string** — decoded to its contents (the `String`-returning tap,
///    i.e. every view tap the SDK macro serializes today);
/// 2. a **JSON object with an `html` string key** — that key's value, the
///    explicit envelope a tap may adopt to carry structure alongside markup;
/// 3. **JSON `null`** or an all-whitespace output — the empty fragment;
/// 4. **anything else** — returned unchanged, so a tap emitting raw HTML (which
///    is not valid JSON) is unaffected.
///
/// A JSON object *without* an `html` key is deliberately left in shape 4 and
/// returned unchanged rather than dropped: silently swallowing a plugin's output
/// would be a worse failure than showing it.
pub fn decode_view_output(raw: &str) -> String {
    if raw.trim().is_empty() {
        return String::new();
    }

    match serde_json::from_str::<serde_json::Value>(raw) {
        Ok(serde_json::Value::String(html)) => html,
        Ok(serde_json::Value::Null) => String::new(),
        Ok(serde_json::Value::Object(ref map)) => match map.get("html").and_then(|v| v.as_str()) {
            Some(html) => html.to_string(),
            None => raw.to_string(),
        },
        _ => raw.to_string(),
    }
}

/// Maximum entries in the item cache.
const MAX_CAPACITY: u64 = 50_000;

/// What a `tap_item_access` plugin is told about the item besides its
/// metadata (B411): its status, and the stored fields each plugin picks its
/// declared ones from.
#[derive(Clone, Copy)]
struct AccessSubject<'a> {
    status: i16,
    fields: &'a serde_json::Value,
}

/// Asks the plugins about a search's plugin region for one viewer
/// ([`crate::search::PluginCheck`]).
struct SearchPluginJudge {
    items: ItemService,
    viewer: UserContext,
}

#[async_trait::async_trait]
impl crate::search::PluginJudge for SearchPluginJudge {
    // Not an `async fn`: see `crate::shallow`.
    fn judge<'life0, 'async_trait>(
        &'life0 self,
        rows: Vec<crate::search::RegionRow>,
    ) -> crate::shallow::Shallow<'async_trait, crate::search::PluginCorrection>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        self.items.search_plugin_correction(rows, &self.viewer)
    }
}

/// Every stage, and the workflow resolved against them.
///
/// What a stage move is decided against, loaded in one go (two queries) by
/// [`ItemService::stage_view`], so deciding a move, or listing the moves a form
/// may offer, costs no query per item.
#[derive(Debug)]
pub struct StageView {
    stages: Vec<Stage>,
    workflow: Workflow,
}

impl StageView {
    /// Every stage, in the order `Stage::list_all` returns them.
    pub fn stages(&self) -> &[Stage] {
        &self.stages
    }

    /// The stage with this id.
    pub fn stage(&self, id: Uuid) -> Option<&Stage> {
        self.stages.iter().find(|s| s.id == id)
    }

    /// The stage with this machine name.
    pub fn by_machine_name(&self, machine_name: &str) -> Option<&Stage> {
        self.stages.iter().find(|s| s.machine_name == machine_name)
    }

    /// The stage new content lands on: the one marked default, else Live.
    pub fn default_stage(&self) -> Uuid {
        self.stages
            .iter()
            .find(|s| s.is_default)
            .map_or(LIVE_STAGE_ID, |s| s.id)
    }

    /// The resolved workflow.
    pub fn workflow(&self) -> &Workflow {
        &self.workflow
    }
}

/// Whether a path is open to a viewer, as far as the kernel can tell without
/// making the request ([`ItemService::set_path_gate`]).
pub type PathGate = Arc<dyn Fn(&UserContext, &str) -> bool + Send + Sync>;

/// Service for item CRUD operations with tap integration.
#[derive(Clone)]
pub struct ItemService {
    pub(super) inner: Arc<ItemServiceInner>,
}

pub(super) struct ItemServiceInner {
    pub(super) pool: PgPool,
    pub(super) dispatcher: Arc<TapDispatcher>,
    /// Services template for tap dispatch — cloned per invocation.
    tap_services: RequestServices,
    /// Keyed by id alone and shared by every site, so each entry carries the
    /// site its item belongs to and every read checks it (hosted tenancy
    /// part 2).
    pub(super) cache: Cache<Uuid, (Arc<Item>, Uuid)>,
    /// Cached field access decisions keyed by "perm_hash:item_type:field_name:operation".
    /// Deny-wins aggregation result, 5-minute TTL. **Shared** (`Arc`) with the
    /// `tap_services` `RequestServices` so a plugin config write flushes the same
    /// cache these read paths consult (amendment α).
    field_access_cache: Arc<Cache<(Option<Uuid>, String), bool>>,
    /// How often `field_access_cache` was flushed: an answer read before a flush is not
    /// kept after it ([`ItemService::lists_translated_profiles`]).
    field_access_flushes: std::sync::atomic::AtomicU64,
    /// Counts hits and misses in every cache above.
    metrics: Arc<Metrics>,
    /// The page builder registry saved pages are validated against: the
    /// standard set until `AppState` sets the merged one at startup.
    page_builder_components:
        std::sync::OnceLock<Arc<crate::content::page_builder_components::ComponentRegistry>>,
    /// What item writes are audited through. Set once by `AppState`; a
    /// service built without it records nothing.
    pub(super) audit: std::sync::OnceLock<crate::services::audit::AuditTrail>,
    /// The field kinds the loaded plugins declare (B314). Set once at startup;
    /// a service built without it knows no plugin kind.
    field_kinds: std::sync::OnceLock<crate::content::field_kinds::FieldKinds>,
    /// The loaded content types, whose fields carry the limits a site builder
    /// set (B531). Set once by `AppState`; a service built without it knows no
    /// limit.
    pub(super) content_types: std::sync::OnceLock<crate::content::ContentTypeRegistry>,
    /// Whether a path is open to a viewer ([`ItemService::set_path_gate`]).
    path_gate: std::sync::OnceLock<PathGate>,
    /// The file store, which a media item's source reads an image's
    /// dimensions from ([`crate::content::media`]). Set once at startup; a
    /// service built without it leaves them empty.
    file_storage: std::sync::OnceLock<Arc<dyn crate::file::FileStorage>>,
    /// The themes in use, whose uploaded images are served to anyone
    /// ([`crate::theme::uploads`]). Set once at startup; a service built
    /// without it serves no file for a theme.
    theme: std::sync::OnceLock<Arc<crate::theme::ThemeEngine>>,
    /// The arguments each gather declares, by query id, which a page builder
    /// gather reference's `args` are checked against on save (B540). Set once
    /// by `AppState`; a service built without it checks no argument names.
    gather_arguments: std::sync::OnceLock<GatherArguments>,
    /// The item view counter (B160), with its cached on/off setting.
    view_counter: crate::content::view_counter::ViewCounter,
    /// The group access rule source (B298a), with this server's copy of the
    /// group types.
    groups: crate::group::GroupRules,
}

/// The group facts for a batch of items, fetched once for a page of rows
/// ([`ItemService::group_prefetch`]). Crate private: only the service makes
/// one, so a caller cannot hand in `Nothing` to skip group rules.
pub(crate) enum GroupPrefetch {
    /// Group rules cannot affect any item of the batch, or the viewer
    /// bypasses them.
    Nothing,
    /// The types and facts the batch is decided from.
    Facts(Arc<crate::group::GroupTypeSet>, crate::group::GroupFacts),
    /// The facts could not be read: every governed item is denied.
    Failed,
}

/// A new item that has passed its gates, presave tap and checks
/// ([`ItemService::ready_to_create`]), and what is written with it.
struct ReadyItem {
    input: CreateItem,
    alias: crate::content::item_alias::AliasWrite,
    refs: FileReferences,
    moderation_state: Option<String>,
    /// Its type's media settings, when it is a media item.
    media: Option<crate::content::media::MediaTypeSettings>,
    /// The seed of the group it is, when its type is a group type and the caller
    /// gave none.
    new_group: Option<crate::group::GroupSeed>,
    /// What a menu link's save asks for once a plugin led it elsewhere.
    plugins_link: Option<LinkWrite>,
}

/// What a batch of items is viewed through, read once for the batch: a media
/// item through the items that use it, a comment through the item it is on.
#[derive(Default)]
pub(crate) struct ViewedThrough {
    /// The media items an item the viewer may view uses; `None` when each is
    /// to be read on its own.
    media: Option<HashSet<Uuid>>,
    /// The comments on an item the viewer may view, with every comment above
    /// them there; `None` when each is to be read on its own.
    comments: Option<HashSet<Uuid>>,
    /// The active ones among the accounts the profiles are of; `None` when each
    /// is to be read on its own.
    accounts: Option<HashSet<Uuid>>,
}

/// The rows of a page that are of profiles, for the decision of their fields
/// (`ItemService::profile_rows`).
#[derive(Debug, Default)]
pub struct ProfileRows {
    /// The viewer's own profile, whose fields they are all shown.
    own: HashSet<Uuid>,
    /// The translations of a profile, and whether it is the viewer's own: of each field
    /// they are shown what the profile itself would show them, at most.
    translated: HashMap<Uuid, bool>,
    /// Those of which they are shown no field: on another site than the one whose
    /// types are read, or the words of nobody knows what.
    closed: HashSet<Uuid>,
    /// The site of each, for who administers the network and reads every site's: its own
    /// type says which fields there are.
    sites: HashMap<Uuid, Uuid>,
}

impl ProfileRows {
    /// Whether the item `id` is a translation of a profile.
    pub(crate) fn is_translated(&self, id: Uuid) -> bool {
        self.translated.contains_key(&id)
    }

    /// The site whose profile type decides the fields of the item `id`, in a read of
    /// every site by who administers the network.
    pub(crate) fn site_of(&self, id: Uuid) -> Option<Uuid> {
        self.sites.get(&id).copied()
    }
}

/// What the writer of a translation may not view, for
/// [`ItemService::write_translation`]: nothing, for a write without a writer.
#[derive(Default)]
pub(crate) struct Unseen {
    /// The media items the words come to name ([`ItemService::unseen_new_media`]).
    media: HashSet<Uuid>,
    /// The fields of the original that are translated.
    fields: HashSet<String>,
}

/// The `fields` a writer sends of a translation of an item that holds
/// `original`, with the title of each link a file or a plugin gives under
/// [`translation::WORDS`] in the link itself. A link of a field that is
/// shared, or of a field the type has not got, stays as it is sent.
fn whole_sent(
    sent: &serde_json::Value,
    original: &serde_json::Value,
    definitions: &[trovato_sdk::types::FieldDefinition],
) -> serde_json::Value {
    let mut whole = translation::whole_words(sent, original, definitions);
    if let (Some(whole), Some(sent)) = (whole.as_object_mut(), sent.as_object()) {
        for (name, value) in sent.iter().filter(|(n, _)| *n != translation::WORDS) {
            match translation::sent_value(definitions, sent, name, value) {
                Some(value) => whole.insert(name.clone(), value.into_owned()),
                None => whole.remove(name),
            };
        }
    }
    whole
}

/// A translation record for an item in a specific language.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, sqlx::FromRow)]
pub struct ItemTranslation {
    /// The item this translation belongs to.
    pub item_id: Uuid,
    /// The language code (e.g., "fr", "de").
    pub language: String,
    /// The translated title.
    pub title: String,
    /// Translated field values (JSONB overlay).
    pub fields: serde_json::Value,
    /// Unix timestamp when the translation was created.
    pub created: i64,
    /// Unix timestamp when the translation was last changed.
    pub changed: i64,
}

/// A save of an item's words in one language ([`ItemService::translate_with`]).
#[derive(Debug, Clone, Copy)]
pub struct TranslationSave<'a> {
    /// The title.
    pub title: &'a str,
    /// The fields, by name.
    pub fields: &'a serde_json::Value,
    /// Whether readers get the words: a state of the type's workflow, the
    /// published box, or nothing, which goes on as the words are.
    pub asked: moderation::Request<'a>,
    /// Whether the words started from a machine draft (B319); `None` leaves the
    /// mark as it is.
    pub machine_draft: Option<bool>,
    /// The version of the original they were written beside.
    pub source: Option<Uuid>,
    /// What the editor was shown of the translation.
    pub seen: translation_drafts::Seen,
}

/// Input for checking item access.
///
/// SYNC: An identical struct exists in `crates/plugin-sdk/src/types.rs` for
/// plugin-side deserialization. The kernel serializes this; plugins deserialize
/// it. If you change fields here, update the SDK copy to match.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ItemAccessInput {
    pub item_id: Uuid,
    pub item_type: String,
    pub author_id: Uuid,
    pub operation: String,
    pub user_id: Uuid,

    /// Whether the user is authenticated (false = anonymous).
    #[serde(default)]
    pub user_authenticated: bool,

    /// The user's granted permissions (empty for anonymous).
    #[serde(default)]
    pub user_permissions: Vec<String>,

    /// Stage UUID (None if item has no explicit stage).
    #[serde(default)]
    pub stage_id: Option<Uuid>,

    /// Stage machine name (e.g., "incoming", "curated", "live").
    #[serde(default)]
    pub stage_machine_name: Option<String>,

    /// The item's status, `1` published (B411). Always filled by the kernel.
    #[serde(default)]
    pub status: Option<i16>,

    /// The fields the receiving plugin declared for the item's type in its
    /// manifest's `[access]` table, with their stored values, and no other
    /// (B411). Each plugin gets its own map.
    #[serde(default)]
    pub fields: std::collections::BTreeMap<String, serde_json::Value>,
}

/// Viewer context carried in a [`FieldAccessBatchInput`].
///
/// SYNC: An identical struct exists in `crates/plugin-sdk/src/types.rs`
/// (`FieldAccessUser`). The kernel serializes this; plugins deserialize it. If
/// you change fields here, update the SDK copy to match.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct FieldAccessUser {
    /// The viewer's user id (nil for anonymous).
    pub user_id: Uuid,
    /// Whether the viewer is authenticated (false = anonymous).
    #[serde(default)]
    pub authenticated: bool,
    /// The viewer's granted permissions (empty for anonymous).
    #[serde(default)]
    pub permissions: Vec<String>,
}

/// Batch input for `tap_field_access` — the frozen 1.0 field-access payload.
///
/// One dispatch carries the viewer, exactly one `item_type`, one `operation`
/// (`"view"` / `"edit"`, mirroring [`ItemAccessInput::operation`]), and a batch
/// of `fields`. Both operations are live: every read path asks for `"view"`,
/// and every item write path asks for `"edit"` before it persists a field.
///
/// A decision is a pure function of the viewer, the type, the field, the
/// operation and the optional [`FieldAccessItem`] block, and of nothing else:
/// no item id and no field value is ever sent. That is the contract, and it is
/// what lets the kernel batch one dispatch per type and per distinct block, and
/// cache each answer under a key that holds the viewer, the type, the field,
/// the operation and a hash of the block (see
/// `ItemService::field_access_cache_key`). A plugin that reads the `user`
/// block's identity gets a per user answer rather than leaking one user's
/// decision to the next. See design `fr-8-field-access-and-retrieval-layer.md`
/// §2.
///
/// `item` is present when the decision is about a real item: it lists the
/// groups holding it and the viewer's roles there. It is absent for a decision
/// about a type alone (a create form outside any group, a lightweight record
/// type). The field is optional with a serde default and skipped when `None`,
/// so a plugin built before it existed still parses the input.
///
/// SYNC: An identical struct exists in `crates/plugin-sdk/src/types.rs`
/// (`FieldAccessBatchInput`). The kernel serializes this; plugins deserialize it.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct FieldAccessBatchInput {
    /// The viewer context.
    pub user: FieldAccessUser,
    /// The single item type all `fields` belong to.
    pub item_type: String,
    /// The operation being gated: `"view"` or `"edit"`.
    pub operation: String,
    /// The batch of field names to decide.
    pub fields: Vec<String>,
    /// The item's group context, when the decision is about a real item.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<FieldAccessItem>,
}

/// The groups holding an item and the viewer's roles in each, carried in a
/// [`FieldAccessBatchInput`]. The whole of what a field decision may know
/// about the item: no id, no field values.
///
/// SYNC: An identical struct exists in `crates/plugin-sdk/src/types.rs`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct FieldAccessItem {
    /// Every group the item is in, and the item itself when it is a group,
    /// ordered by group id and then relation. Empty when the item is in none, or when the
    /// group facts could not be read (a rule needing a group role then denies).
    #[serde(default)]
    pub groups: Vec<FieldAccessGroup>,
}

/// One group holding the item, with the viewer's standing there.
///
/// SYNC: An identical struct exists in `crates/plugin-sdk/src/types.rs`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct FieldAccessGroup {
    /// The group's id.
    pub group_id: Uuid,
    /// The group's type (its machine name).
    pub group_type: String,
    /// `"group"` when the item is the group itself, `"content"` when it is
    /// content in the group.
    pub relation: String,
    /// The viewer is an active member of the group.
    pub member: bool,
    /// Every role name of the group's type the viewer holds in this group,
    /// by the rule item access uses: the type's anonymous floor, the outsider
    /// roles mapped from their site roles (none in a private type), and as an
    /// active member the insider roles mapped from their site roles and the
    /// individual roles assigned to them. An administrator role is listed by
    /// name like any other.
    pub roles: Vec<String>,
}

/// Batch result for `tap_field_access` — the frozen 1.0 field-access result.
///
/// Maps each requested field name to a [`FieldAccessResult`]. A field **absent**
/// from `decisions` is treated as [`FieldAccessResult::NoOpinion`]. The kernel
/// aggregates deny-wins across the plugins that answered, and a field none of
/// them denied is visible (design §2.3). A plugin that did not answer has no
/// result: every field is then denied (B663).
///
/// SYNC: An identical struct exists in `crates/plugin-sdk/src/types.rs`
/// (`FieldAccessBatchResult`). Plugins serialize this; the kernel deserializes it.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, Default)]
pub struct FieldAccessBatchResult {
    /// Per-field decision map. Absent field ⇒ `NoOpinion`.
    pub decisions: HashMap<String, FieldAccessResult>,
}

/// The largest `tap_field_access` input sent with an item block: the limit of
/// the smallest input buffer a handler may have, so every enabled handler can
/// receive the block and none drops out of the vote.
const FIELD_ACCESS_INPUT_MAX_BYTES: usize = 65536;

/// A batch result whose votes are read one field at a time.
#[derive(serde::Deserialize)]
struct RawBatch {
    decisions: HashMap<String, serde_json::Value>,
}

/// The decision that hides each of `names`.
fn hidden_fields(names: &[String]) -> HashMap<String, bool> {
    names.iter().map(|name| (name.clone(), false)).collect()
}

/// A deny or unreadable vote hides its field. An unreadable batch hides all
/// requested fields because the kernel cannot determine which votes it contains.
fn aggregate_field_decisions(fields: &[String], results: &[TapResult]) -> HashMap<String, bool> {
    let mut visible: HashMap<_, _> = fields.iter().cloned().map(|name| (name, true)).collect();
    for result in results {
        let Ok(batch) = serde_json::from_str::<RawBatch>(&result.output) else {
            crate::access::warn_unreadable(&result.plugin_name, "tap_field_access");
            visible.values_mut().for_each(|value| *value = false);
            continue;
        };
        for (field, vote) in batch.decisions {
            let denies = match serde_json::from_value::<FieldAccessResult>(vote) {
                Ok(vote) => field_access_denies(&vote),
                Err(_) => {
                    crate::access::warn_unreadable(&result.plugin_name, "tap_field_access");
                    true
                }
            };
            if denies && let Some(value) = visible.get_mut(&field) {
                *value = false;
            }
        }
    }
    visible
}

/// Whether one plugin's `tap_field_access` vote hides the field.
///
/// Fails closed: a verdict this kernel does not map, one a newer SDK added,
/// hides the field exactly as [`FieldAccessResult::Deny`] does. Access never
/// opens by accident. `field_access_result_mapping_names_every_variant` fails
/// when the SDK gains a variant, so a new one gets a deliberate mapping here.
fn field_access_denies(vote: &FieldAccessResult) -> bool {
    match vote {
        FieldAccessResult::Allow | FieldAccessResult::NoOpinion => false,
        FieldAccessResult::Deny => true,
        _ => true,
    }
}

/// Remove from a `fields` JSON object every key whose decision is `false`
/// (denied). A key absent from `decisions` was not asked about and is kept. No-op if
/// `fields` is not a JSON object. Pure — the field-filtering primitive the seam
/// helpers share.
/// The keys of a menu link that only the kernel reads go too.
fn apply_field_decisions(fields: &mut serde_json::Value, decisions: &HashMap<String, bool>) {
    if let Some(obj) = fields.as_object_mut() {
        obj.retain(|k, _| {
            decisions.get(k).copied().unwrap_or(true) && !OWN_KEYS.contains(&k.as_str())
        });
    }
}

/// The permission that decides whether a user may set an item's published
/// state.
///
/// Site-wide rather than per type, matching `edit own
/// content` and `edit any content`. Publishing is one authority over what the
/// site shows the world; a per-type split would need a permission for every
/// type a plugin declares, with nothing in the kernel to enumerate them
/// against, and no screen asks the question per type. A site that wants it
/// narrower gives its per-type editors a role that does not hold this.
pub const PUBLISH_CONTENT: &str = "publish content";

/// The permission that lets a user set an item's author and authored on time,
/// and its publishing options whatever else they hold (B107). An editor can
/// otherwise only ever be an item's author, at the moment they created it.
pub const ADMINISTER_CONTENT: &str = "administer content";

/// The permission that lets a user who may view an item but not edit it read
/// its revision history (Drupal's `view revisions`).
pub const VIEW_REVISIONS: &str = "view revisions";

/// The permission that lets a user delete a past revision of an item they may
/// delete (Drupal's `delete revisions`).
pub const DELETE_REVISIONS: &str = "delete revisions";

/// The permission that lets a user read a stage other than Live
/// (`routes::helpers::read_stages`).
pub const USE_STAGES: &str = "use stages";

/// The permission that reviews what publishing a stage changes, publishes
/// it, and discards entries from it (`stage::review`).
pub const PUBLISH_STAGES: &str = "publish stages";

/// The permission that lets an author read their own unpublished items, as
/// Drupal's permission of the same name does. Granted by no migration; a
/// site imported from Drupal keeps it on the roles that held it there.
pub const VIEW_OWN_UNPUBLISHED: &str = crate::access::decide::VIEW_OWN_UNPUBLISHED;

/// The permission that lets a user set an item's own comment override —
/// `inherit`, `open`, `closed` or `hidden` — whatever its content type's
/// comment setting is (B239). The type's own setting is behind `administer
/// site`, which does not fit a day to day editor; this is the narrower
/// permission `trovato_comments` declares for just this. Granted by no
/// migration; an administrator holds it implicitly.
pub const SET_ITEM_COMMENT_STATUS: &str = "set item comment status";

/// The permission that lets a user set how long an item is kept: it is deleted
/// that many days after it was created. Granted by no migration; an
/// administrator holds it implicitly. A member's own default
/// (`users.data_retention_days`) needs no permission.
pub const SET_ITEM_RETENTION: &str = "set item retention";

/// The longest retention window an item may carry, in days (a hundred years).
pub const MAX_RETENTION_DAYS: i32 = 36_500;

/// The permission [`ItemService::check_access`]'s published fast-path reads:
/// without it, nothing is shown to a viewer by that path at all. Named here so
/// [`ItemService::search_visibility`] can ask for it under its own name rather
/// than a repeated string literal.
pub const ACCESS_CONTENT: &str = "access content";

/// Items and revisions one retention run deletes at most, each.
pub const RETENTION_BATCH: i64 = 200;

/// Batches of items one retention run deletes at most.
pub const RETENTION_ROUNDS: usize = 10;

/// Times a save of a moderated item is decided at most, counting the first.
/// Each repeat means another save of the same item landed in between.
const SAVE_ATTEMPTS: u32 = 5;

/// What one [`ItemService::enforce_retention`] run deleted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RetentionOutcome {
    /// Items deleted because their window passed.
    pub items: u64,
    /// Past revisions deleted because their window passed.
    pub revisions: u64,
}

/// An address an item cannot have ([`ItemService::check_address`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddressRefused {
    /// Not a path of the site: empty, too long, or with a space, `?` or `#`.
    NotAPath,
    /// One of the kernel's own paths, or another page's address.
    Taken,
}

impl std::fmt::Display for AddressRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NotAPath => "the address is not a path of the site",
            Self::Taken => "the address is taken",
        })
    }
}

impl std::error::Error for AddressRefused {}

/// A write refused by one of the two item write gates.
///
/// Returned inside `anyhow::Error` so every caller finds it the same way —
/// `anyhow::Error::downcast_ref::<WriteDenied>()` — and maps it to 403 rather
/// than to the 500 an unrecognized service error gets. It deliberately does
/// **not** say "access denied": that string is the item-level denial, which
/// [`ItemService::update`] `bail!`s and the MCP layer maps to "not found" so
/// item existence does not leak. A field or publish refusal is a different
/// answer and should read as one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteDenied {
    /// The listed field keys would have been changed by a user who may not edit
    /// them. Sorted, so the message a client sees is stable.
    Fields(Vec<String>),
    /// The write would have changed whether the item is published, and the user
    /// does not hold [`PUBLISH_CONTENT`].
    Publish,
    /// The write would add a reference to a file the user may not be served:
    /// someone else's unattached upload, or a file only items they cannot view
    /// hold. Attaching it to a published item would publish it.
    Files,
    /// The write would change whether the item is promoted to the front page
    /// or sticky at the top of lists, and the user holds neither
    /// [`PUBLISH_CONTENT`] nor [`ADMINISTER_CONTENT`].
    Promotion,
    /// The write would change the item's author or authored on time, and the
    /// user does not hold [`ADMINISTER_CONTENT`].
    Authoring,
    /// On a moderated type, the write asked for a state the user may not move
    /// the item to from the one it is in (`content::moderation`).
    Transition {
        /// The state the item is in.
        from: String,
        /// The state the write asked for.
        to: String,
    },
    /// The type's moderation workflow is not valid or is not stored, so
    /// nothing says which transitions its items may make.
    Workflow {
        /// The workflow the type names.
        id: String,
        /// Everything that keeps it from being used.
        problems: Vec<String>,
    },
    /// The write would change the item's own comment override, and the user
    /// does not hold [`SET_ITEM_COMMENT_STATUS`].
    CommentMode,
    /// The write would change the item's retention window, and the user does
    /// not hold [`SET_ITEM_RETENTION`].
    Retention,
    /// An edit in a stage would change what a revision does not hold: the
    /// item's promotion, sticky placement, author or authored on time. A
    /// stage's pending revision carries title, fields and status, so the
    /// change could never reach Live; it is made on Live instead (B441).
    LiveOnlyInStage,
    /// The write asked for a stage move together with a draft saved over a
    /// published item (a forward revision): the move has no item row to land
    /// on until the draft is published, so it is refused rather than silently
    /// dropped.
    ForwardWithMove,
}

impl std::fmt::Display for WriteDenied {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            // Field names are already public through `/api/content-types`, so
            // naming the refused ones costs nothing and is the only way a client
            // can fix its request.
            Self::Fields(keys) => write!(f, "you may not edit the field(s): {}", keys.join(", ")),
            Self::Publish => write!(
                f,
                "changing whether an item is published requires `{PUBLISH_CONTENT}`"
            ),
            Self::Files => write!(f, "you may not attach a file you cannot view"),
            Self::Promotion => write!(
                f,
                "promoting or making an item sticky requires `{PUBLISH_CONTENT}` or `{ADMINISTER_CONTENT}`"
            ),
            Self::Authoring => write!(
                f,
                "changing an item's author or authored on time requires `{ADMINISTER_CONTENT}`"
            ),
            Self::Transition { from, to } => {
                // The label is looked up against the built-in workflow: the
                // display of this error has no workflow context of its own
                // (its two fields are the raw state ids, which the existing
                // integration test constructs directly), and every shipped
                // site uses it, so the common case still reads with a
                // friendly label; a custom workflow's state falls back to its
                // raw id.
                let label = |s: &str| moderation::builtin_editorial().label(s);
                let label = |s: &str| {
                    let l = label(s);
                    if l == "Unknown" { s.to_string() } else { l }
                };
                write!(
                    f,
                    "you may not move this item from {} to {}",
                    label(from),
                    label(to)
                )
            }
            Self::Workflow { id, problems } => write!(
                f,
                "the moderation workflow '{id}' of this content type cannot be used until it is \
                 corrected: {}",
                problems.join("; ")
            ),
            Self::ForwardWithMove => write!(
                f,
                "save the stage move separately from a draft saved over a published item"
            ),
            Self::CommentMode => write!(
                f,
                "changing this item's comment status requires `{SET_ITEM_COMMENT_STATUS}`"
            ),
            Self::Retention => write!(
                f,
                "changing how long an item is kept requires `{SET_ITEM_RETENTION}`"
            ),
            Self::LiveOnlyInStage => write!(
                f,
                "an edit in a stage cannot change an item's promotion, sticky placement, author \
                 or authored on time: switch to Live to change them"
            ),
        }
    }
}

impl std::error::Error for WriteDenied {}

impl From<moderation::Refusal> for WriteDenied {
    fn from(refused: moderation::Refusal) -> Self {
        Self::Transition {
            from: refused.from,
            to: refused.to,
        }
    }
}

/// The arguments a gather declares, by its query id, for a writer: `None`
/// when no gather has that id or the writer may not run it, alike, so a
/// save tells nothing of a gather the writer may not see
/// ([`ItemService::set_gather_arguments`]).
pub type GatherArguments =
    Arc<dyn Fn(&str, &UserContext) -> Option<std::collections::BTreeSet<String>> + Send + Sync>;

/// A write refused because a page builder field holds a page the component
/// registry does not accept: an unknown component, a value outside its
/// field's type or limits, an image without alt text.
///
/// Returned inside `anyhow::Error`, found with `downcast_ref`, and answered
/// with 422 and every error, each naming the item field, the component's
/// place in the page and the component field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageBuilderInvalid(
    /// `(item field name, error)` pairs, in page order.
    pub Vec<(String, crate::content::page_builder_components::FieldError)>,
);

impl std::fmt::Display for PageBuilderInvalid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let parts: Vec<String> = self
            .0
            .iter()
            .map(|(field, error)| format!("{field}: {error}"))
            .collect();
        write!(f, "the page is not valid: {}", parts.join("; "))
    }
}

impl std::error::Error for PageBuilderInvalid {}

/// Why [`ItemService::translate`] or [`ItemService::withdraw_translation`]
/// refused, as an error a caller can map without reading a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranslationRefused {
    /// No item has that id.
    NoItem,
    /// The user may not translate the item ([`ItemService::may_translate`]).
    Denied,
    /// The item is a comment, which is in the words of whoever wrote it.
    Comment,
    /// The item is a form submission or a translation
    /// ([`crate::content::kind::translatable`]).
    Kind,
    /// A translation item written as an item of its own: its words are written
    /// through the item it is a translation of.
    OfNoItem,
    /// The language is not one of the site's.
    Language,
    /// The language is the one the item is written in.
    OwnLanguage,
    /// The words have no title.
    Title,
    /// The title is longer than an item's can be
    /// ([`crate::content::translation::TITLE_MAX`]).
    LongTitle,
    /// The fields are not an object of values by field name.
    Fields,
    /// The title holds a character the database cannot.
    UnstorableTitle,
    /// A value or a name in the fields holds one.
    UnstorableFields,
}

impl std::fmt::Display for TranslationRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NoItem => "no such item",
            Self::Denied => "access denied",
            Self::Comment => "a comment is not translated",
            Self::Kind => "a form submission or a translation is not translated",
            Self::OfNoItem => {
                "a translation is written on the item it translates, not as an item of its own"
            }
            Self::Language => "the site does not have this language",
            Self::OwnLanguage => "this is the item's own language, not one to translate it into",
            Self::Title => "a translation needs a title",
            Self::LongTitle => "a title has at most 255 characters",
            Self::Fields => "a translation gives its fields by name",
            Self::UnstorableTitle | Self::UnstorableFields => {
                "This holds a character that cannot be stored. Type it again."
            }
        })
    }
}

impl std::error::Error for TranslationRefused {}

/// The permission that lets a user translate an item they may view.
pub use crate::access::translation::TRANSLATE_CONTENT;

/// Whether a file may be streamed to a viewer: [`ItemService::file_access`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileAccess {
    /// No `file_managed` row has this URI: no ownership or reference model
    /// applies, and the path serves as before.
    Unmanaged,
    /// A managed file the viewer may fetch, with its stored, validated type.
    Allowed {
        /// `file_managed.filemime`.
        filemime: String,
        /// It is an uploaded image of the theme the request's site wears
        /// ([`crate::theme::uploads`]), which anyone may fetch and no shared
        /// cache may keep. Decided with the access, so what a response says of
        /// caching is true of the request that was let through.
        theme_image: bool,
        /// `file_managed.uri`: the storage key the bytes are read from, which
        /// differs from the request's path for a file found by its public
        /// path ([`ItemService::file_access_at`]).
        uri: String,
    },
    /// A managed file the viewer may not fetch: answer as if it were absent.
    Denied,
}

/// A managed file, its owner and whether anything uses it, as the access rule
/// needs them. Read by [`MANAGED_FILES_SQL`].
#[derive(Debug, Clone, sqlx::FromRow)]
struct ManagedFile {
    id: Uuid,
    owner_id: Uuid,
    uri: String,
    /// The `/files/...` address it is served at when that is not its storage
    /// key (hosted tenancy S16).
    public_path: Option<String>,
    filename: String,
    filemime: String,
    filesize: i64,
    /// What its media item says it shows ([`crate::content::media::alt_sql`]).
    alt: Option<String>,
    /// Its upright size in pixels, when it is an image whose size is recorded.
    width: Option<i32>,
    /// See [`Self::width`].
    height: Option<i32>,
    /// The site the file belongs to: a file of another site is never served,
    /// listed or attached, and answers as a missing file does.
    tenant_id: Uuid,
    /// The media item that owns it, `None` for an upload no item uses.
    media_id: Option<Uuid>,
    /// The stage it waits on, `None` once Live.
    media_stage_id: Option<Uuid>,
    /// Whether that stage exists, `true` for a file that waits on none.
    stage_exists: bool,
    /// The author of the media item that owns it.
    media_author: Option<Uuid>,
    /// Whether any item uses its media item.
    used: bool,
    /// Whether a page every holder of `access content` may view shows it, as the
    /// count of its media item's public uses says
    /// ([`crate::aggregate::media_uses`]). Never for a file that waits on a
    /// stage, nor for one whose media item is not on Live.
    public: bool,
    /// Whether the item being saved is the media item that owns it. `false`
    /// outside a save.
    held: bool,
    /// The type of the media item that owns it, and the words of its published
    /// translation, where the read was in a language ([`FILE_WORDS`]).
    #[sqlx(default)]
    media_type: Option<String>,
    #[sqlx(default)]
    words: Option<serde_json::Value>,
}

/// What a read of managed files in a language selects beside each, from the
/// media item `m` and its translation `w`.
const FILE_WORDS: &str = ", m.type AS media_type, w.fields AS words";

/// A managed file as [`ItemService::files_for_rows`] gives it.
#[derive(Debug, Clone)]
pub struct RowFile {
    /// The asked for items that use the file.
    pub referenced_by: Vec<Uuid>,
    /// The file as [`ItemService::servable_files_by_id`] gives it to a
    /// template: `{id, url, filename, mime, size, alt}`.
    pub entry: serde_json::Value,
}

impl ManagedFile {
    /// The file as a template reads it: `{id, url, path, filename, mime,
    /// size, alt, width, height}`, `size` in bytes, `width` and `height` its
    /// upright size in pixels (null when unknown). `path` is the file's place in the file
    /// store (its URI after `local://`), what `/files/styles/<style>/<path>`
    /// and the `image_style_url` template function name a derivative by.
    fn entry(&self, public_url: impl Fn(&str) -> String) -> serde_json::Value {
        serde_json::json!({
            "id": self.id,
            "url": public_url(&self.uri),
            "path": self.uri.strip_prefix("local://"),
            "filename": self.filename,
            "mime": self.filemime,
            "size": self.filesize,
            "alt": self.alt,
            "width": self.width,
            "height": self.height,
        })
    }
}

/// The [`ManagedFile`] of every managed file whose URI is in `$1`, whose id is
/// in `$2`, or that site `$5` serves at a public path in `$4` (hosted
/// tenancy S16); `$3` is the item being saved, or NULL.
///
/// An item that uses the file, attached or in its text, has an
/// `item_reference` row to the owner. A row to the owner does not say the item holds this file (it
/// may name the media item alone), so what a save already holds is also read
/// from the item's stored values
/// ([`ItemService::authorize_new_file_references`]).
static MANAGED_FILES_SQL: std::sync::LazyLock<String> =
    std::sync::LazyLock::new(|| managed_files_sql(false));

/// [`MANAGED_FILES_SQL`] with the alternative text of the media items in the
/// language `$6` ([`FILE_WORDS`]).
static MANAGED_FILES_TRANSLATED_SQL: std::sync::LazyLock<String> =
    std::sync::LazyLock::new(|| managed_files_sql(true));

/// The text of [`MANAGED_FILES_SQL`] and [`MANAGED_FILES_TRANSLATED_SQL`].
/// Constant SQL.
fn managed_files_sql(translated: bool) -> String {
    let (words, translation) = if translated {
        (
            FILE_WORDS,
            " LEFT JOIN item_translation w ON w.item_id = m.id AND w.language = $6",
        )
    } else {
        ("", "")
    };
    let public = crate::aggregate::media_uses::has_public_use("f.media_id");
    let live = crate::models::stage::LIVE_STAGE_ID;
    let alt = crate::content::media::alt_sql("m");
    let by_value = crate::content::references::not_by_link("s", "r");
    format!(
        "SELECT f.id, f.owner_id, f.uri, f.public_path, f.filename, f.filemime, f.filesize, {alt} AS alt, f.width, f.height, f.tenant_id, \
     f.media_id, f.media_stage_id, m.author_id AS media_author, \
     f.media_stage_id IS NULL OR EXISTS (SELECT 1 FROM stage_config sc \
         JOIN category_tag ct ON ct.id = sc.tag_id AND ct.category_id = 'stages' \
         WHERE sc.tag_id = f.media_stage_id) AS stage_exists, \
     EXISTS (SELECT 1 FROM item_reference r WHERE r.target_id = f.media_id \
         AND (SELECT {by_value} FROM item s WHERE s.id = r.source_id)) AS used, \
     COALESCE(f.media_id = $3 AND f.media_stage_id IS NULL, FALSE) AS held, \
     COALESCE(CASE WHEN f.media_stage_id IS NULL AND m.stage_id = '{live}' \
          THEN {public} END, FALSE) AS public{words} \
     FROM file_managed f LEFT JOIN item m ON m.id = f.media_id AND m.tenant_id = f.tenant_id{translation} \
     WHERE f.uri = ANY($1) OR f.id = ANY($2) \
        OR (f.public_path = ANY($4) AND f.tenant_id = $5)"
    )
}

/// A row of the statement that decides files ([`crate::access::files::decide_sql`]):
/// a file, whether it is open, and, where plugins vote, an item a plugin's
/// answer may open it through.
#[derive(Debug, sqlx::FromRow)]
struct FileDecision {
    file_id: Uuid,
    open: bool,
    #[sqlx(default)]
    id: Option<Uuid>,
    #[sqlx(default, rename = "type")]
    item_type: Option<String>,
    #[sqlx(default)]
    author_id: Option<Uuid>,
    #[sqlx(default)]
    status: Option<i16>,
    #[sqlx(default)]
    stage_id: Option<Uuid>,
    #[sqlx(default)]
    kind: Option<i16>,
    #[sqlx(default)]
    fields: Option<serde_json::Value>,
    #[sqlx(default)]
    machine_name: Option<String>,
    #[sqlx(default)]
    visibility: Option<String>,
}

impl FileDecision {
    /// The item to ask the plugins about, and its stage.
    fn undecided(self) -> Option<(crate::search::RegionRow, crate::access::StageFacts)> {
        use crate::access::StageFacts;
        let row = crate::search::RegionRow {
            id: self.id?,
            item_type: self.item_type?,
            author_id: self.author_id?,
            status: self.status?,
            stage_id: self.stage_id?,
            kind: self.kind?,
            fields: self.fields.unwrap_or_default(),
        };
        let stage = if row.stage_id == LIVE_STAGE_ID {
            StageFacts::live()
        } else {
            StageFacts::found(self.machine_name?, self.visibility?.as_str().into())
        };
        Some((row, stage))
    }
}

/// Which of an item's revisions [`ItemService::load_revisions`] loads.
#[derive(Debug, Clone, Copy)]
pub enum RevisionSelection<'a> {
    /// Every revision, newest first: the history page.
    All,
    /// These revisions of the item, in this order: a preview or a compare.
    Ids(&'a [Uuid]),
}

/// An item and the revisions of it a user asked for, each cut to the fields
/// that user may view.
#[derive(Debug, Clone)]
pub struct ItemRevisions {
    /// The item, as stored.
    pub item: Item,
    /// The revisions, in the order [`RevisionSelection`] gives.
    pub revisions: Vec<ItemRevision>,
}

/// Why [`ItemService::load_revisions`] answered nothing.
#[derive(Debug)]
pub enum RevisionAccess {
    /// No such item, an item the user may not view, or a revision id that
    /// is not one of this item's.
    NotFound,
    /// The user may view the item but not edit it.
    Forbidden,
    /// A load or an access decision failed.
    Failed(anyhow::Error),
}

/// Why [`ItemService::delete_revision`] deleted nothing.
#[derive(Debug)]
pub enum RevisionDeleted {
    /// No such item, an item the user may not view, or a revision that is not
    /// one of this item's.
    NotFound,
    /// The user may view the item but not delete its revisions.
    Forbidden,
    /// The revision is the item's current one, which is never deleted.
    Current,
    /// A load, an access decision or the delete failed.
    Failed(anyhow::Error),
}

/// The pattern of a text that starts with `prefix`, its `%` and `_` taken literally.
fn starts_with(prefix: &str) -> String {
    let literal = prefix
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_");
    format!("{literal}%")
}

impl ItemService {
    /// Create a new item service.
    ///
    pub fn new(
        pool: PgPool,
        dispatcher: Arc<TapDispatcher>,
        tap_services: RequestServices,
        ttl: Duration,
        metrics: Arc<Metrics>,
    ) -> Self {
        // Share the field-access cache with `tap_services` so the `variables::set`
        // host path can flush the very cache these read paths consult (amendment
        // α). `AppState` sets the one shared instance on the tap_services template.
        let field_access_cache = tap_services.field_access_cache.clone();
        let groups = crate::group::GroupRules::new(pool.clone());
        Self {
            inner: Arc::new(ItemServiceInner {
                groups,
                pool,
                dispatcher,
                tap_services,
                cache: Cache::builder()
                    .max_capacity(MAX_CAPACITY)
                    .time_to_live(ttl)
                    .build(),
                field_access_cache,
                field_access_flushes: std::sync::atomic::AtomicU64::new(0),
                metrics,
                page_builder_components: std::sync::OnceLock::new(),
                audit: std::sync::OnceLock::new(),
                field_kinds: std::sync::OnceLock::new(),
                content_types: std::sync::OnceLock::new(),
                path_gate: std::sync::OnceLock::new(),
                file_storage: std::sync::OnceLock::new(),
                theme: std::sync::OnceLock::new(),
                gather_arguments: std::sync::OnceLock::new(),
                view_counter: crate::content::view_counter::ViewCounter::default(),
            }),
        }
    }

    /// The item view counter (B160).
    pub fn view_counter(&self) -> &crate::content::view_counter::ViewCounter {
        &self.inner.view_counter
    }

    /// Count one view of `item_id`, returning its total, or `None` when the
    /// site does not count views (see [`crate::content::view_counter`]).
    pub async fn record_view(&self, item_id: Uuid) -> anyhow::Result<Option<i64>> {
        self.inner
            .view_counter
            .record(&self.inner.pool, item_id)
            .await
    }

    /// Set what a gather reference's `args` are checked against on save: the
    /// arguments each gather declares, `None` for a gather that does not
    /// exist.
    pub fn set_gather_arguments(&self, lookup: GatherArguments) {
        if self.inner.gather_arguments.set(lookup).is_err() {
            warn!("gather arguments were already set; keeping the first lookup");
        }
    }

    /// Validate saved pages against `components` (the standard set plus the
    /// enabled plugins') rather than the standard set. Set once, at startup;
    /// a second call is ignored.
    pub fn set_page_builder_components(
        &self,
        components: Arc<crate::content::page_builder_components::ComponentRegistry>,
    ) {
        if self.inner.page_builder_components.set(components).is_err() {
            warn!("page builder components were already set; keeping the first registry");
        }
    }

    /// Record item writes through `audit`. Set once, at startup.
    pub fn set_audit_trail(&self, audit: crate::services::audit::AuditTrail) {
        let _ = self.inner.audit.set(audit);
    }

    /// Hold the field kinds the loaded plugins declare. Set once, at startup.
    pub fn set_field_kinds(&self, kinds: crate::content::field_kinds::FieldKinds) {
        let _ = self.inner.field_kinds.set(kinds);
    }

    /// Hold the content types whose field limits the decisions apply. Set once.
    pub fn set_content_types(&self, types: crate::content::ContentTypeRegistry) {
        let _ = self.inner.content_types.set(types);
    }

    /// Read media from `storage` (an image's dimensions). Set once, at startup.
    pub fn set_file_storage(&self, storage: Arc<dyn crate::file::FileStorage>) {
        let _ = self.inner.file_storage.set(storage);
    }

    /// Ask `gate` whether a path is open to a viewer, as far as the kernel can
    /// tell ([`crate::menu::navigation::viewer_may_follow`], which reads the
    /// routes and gathers this service does not hold). Set once, at startup.
    pub fn set_path_gate(&self, gate: PathGate) {
        let _ = self.inner.path_gate.set(gate);
    }

    /// Whether `user` may follow a link to `path`; `false` until a gate is set,
    /// but for an address off the site, which is hidden from nobody.
    pub(super) fn path_is_open(&self, path: &str, user: &UserContext) -> bool {
        crate::menu::link_path::leaves_site(path)
            || self
                .inner
                .path_gate
                .get()
                .is_some_and(|gate| gate(user, path))
    }

    /// The database this service reads and writes.
    pub(super) fn pool(&self) -> &PgPool {
        &self.inner.pool
    }

    /// Serve the uploaded images of the themes `theme` draws sites with. Set
    /// once, at startup.
    pub fn set_theme(&self, theme: Arc<crate::theme::ThemeEngine>) {
        let _ = self.inner.theme.set(theme);
    }

    /// Whether `file` is an uploaded image of the theme the request's site
    /// wears now ([`crate::theme::uploads::granted`]), which any page of the site
    /// shows anyone.
    async fn is_theme_image(&self, file: &ManagedFile) -> Result<bool> {
        let Some(theme) = self.inner.theme.get() else {
            return Ok(false);
        };
        let tenant =
            crate::tenant_scope::tenant().unwrap_or(crate::models::tenant::DEFAULT_TENANT_ID);
        if file.tenant_id != tenant {
            return Ok(false);
        }
        crate::theme::uploads::granted(&self.inner.pool, theme, tenant, file.id).await
    }

    /// The file store, when one was set.
    fn file_storage(&self) -> Option<&dyn crate::file::FileStorage> {
        self.inner.file_storage.get().map(|s| s.as_ref())
    }

    /// What a model write needs to give the files its `File` values attach a
    /// media item each ([`crate::content::media::adopt_files`]), for an item
    /// whose type's media settings are `media`.
    fn adoption<'a>(
        &'a self,
        media: Option<&'a crate::content::media::MediaTypeSettings>,
    ) -> crate::content::media::Adoption<'a> {
        crate::content::media::Adoption {
            storage: self.file_storage(),
            media,
        }
    }

    /// Whether `user` may create an item of `item_type`, as the routes, the
    /// tools and the item host API ask before calling [`Self::create`]: for a
    /// media type, the media rule's create
    /// ([`crate::access::media::may_create_media`]), which no content grant
    /// reaches; for a tile type, the tile rule's create
    /// ([`crate::access::tile::manages_tiles_here`]); for any other type, `create
    /// {item_type} content` and nothing else (B656). One statement.
    ///
    /// # Errors
    ///
    /// The type's kind could not be read.
    pub async fn may_create_type(&self, item_type: &str, user: &UserContext) -> Result<bool> {
        match &*crate::content::kind::name_of_type(&self.inner.pool, item_type)
            .await
            .context("failed to read the item type's kind")?
        {
            crate::content::kind::MEDIA_KIND => {
                return Ok(crate::access::media::may_create_media(
                    &crate::access::ViewerFacts::of(user),
                ));
            }
            crate::content::kind::TILE_KIND => {
                return Ok(crate::access::tile::manages_tiles_here(
                    &crate::access::ViewerFacts::of(user),
                ));
            }
            // Made with the account, by the kernel alone.
            crate::content::kind::PROFILE_KIND => return Ok(false),
            _ => {}
        }
        Ok(user.can(&format!("create {item_type} content")))
    }

    /// The field kinds this service checks plugin kind fields against.
    pub(crate) fn field_kinds(&self) -> crate::content::field_kinds::FieldKinds {
        self.inner.field_kinds.get().cloned().unwrap_or_default()
    }

    /// What the plugins' render taps answer for the plugin kind values in
    /// `fields`, sanitised, by `(field, delta)`: one call per involved
    /// plugin. A value with no entry takes the default display.
    pub async fn render_plugin_fields(
        &self,
        fields: &serde_json::Value,
        definitions: &[trovato_sdk::types::FieldDefinition],
    ) -> std::collections::HashMap<(String, usize), String> {
        let kinds = self.field_kinds();
        if kinds.is_empty() {
            return Default::default();
        }
        crate::content::field_kind_taps::render(
            &self.inner.dispatcher,
            &self.inner.tap_services,
            &kinds,
            definitions,
            fields,
        )
        .await
    }

    /// Record one item write in the audit log.
    pub(super) async fn audit(
        &self,
        action: &str,
        id: Uuid,
        user: Option<&UserContext>,
        details: serde_json::Value,
    ) {
        if let Some(audit) = self.inner.audit.get() {
            let actor = user.and_then(|u| u.actor().account_id());
            // The log has always named a menu link as one.
            let entity = match details["type"].as_str() {
                Some(super::menu_link_kind::MENU_LINK_TYPE) => {
                    super::menu_link_kind::MENU_LINK_TYPE
                }
                _ => "item",
            };
            audit.record(action, entity, id, actor, details).await;
        }
    }

    /// What an item's audit row says about it.
    fn audit_details(item: &Item) -> serde_json::Value {
        let mut details = serde_json::json!({
            "type": item.item_type,
            "status": item.status,
        });
        Self::audit_title(&mut details, item.kind, &item.title);
        details
    }

    /// Say the title of an item of `kind` in its audit row. A profile's is the
    /// person's own words, which not everyone who reads the row may see.
    fn audit_title(details: &mut serde_json::Value, kind: i16, title: &str) {
        if kind != PROFILE_CODE {
            details["title"] = title.into();
        }
    }

    /// The registry saved pages are validated against.
    fn page_builder_components(
        &self,
    ) -> Arc<crate::content::page_builder_components::ComponentRegistry> {
        self.inner
            .page_builder_components
            .get_or_init(|| Arc::new(Default::default()))
            .clone()
    }

    /// Refuse a write whose page builder fields hold a page the registry does
    /// not accept, or change a layout the writer may not edit, with every
    /// error at once.
    ///
    /// Only a value the write changes is checked: a page stored before a
    /// rule existed does not make an unrelated edit to its item unsaveable,
    /// and the next edit of the page itself is checked in full. A value equal
    /// to the one in `existing` is unchanged, and so, where `existing` holds
    /// none, is one equal to the value in `source`: what a translation that
    /// has no layout of its own yet starts from.
    ///
    /// For a writer without `use page builder`
    /// ([`super::page_builder::may_edit_layout`]) a layout the submission
    /// leaves out is copied back from `existing`, as a denied field is in
    /// [`Self::gate_field_writes`], so a partial `fields` object keeps the
    /// stored layout rather than erasing it; any other change is refused.
    async fn validate_page_builder_fields(
        &self,
        item_type: &str,
        fields: Option<&mut serde_json::Value>,
        existing: Option<&serde_json::Value>,
        source: Option<&serde_json::Value>,
        user: &UserContext,
    ) -> Result<()> {
        let Some(fields) = fields else {
            return Ok(());
        };
        let mut conn = self.inner.pool.acquire().await?;
        let definitions = file_refs::load_field_definitions(&mut conn, item_type).await?;
        drop(conn);
        let may_edit = super::page_builder::may_edit_layout(user);
        let registry = self.page_builder_components();
        let mut refused = Vec::new();
        let mut changed = Vec::new();
        for def in definitions
            .iter()
            .filter(|d| matches!(d.field_type, trovato_sdk::types::FieldType::PageBuilder))
        {
            let name = &def.field_name;
            let previous = existing.and_then(|stored| stored.get(name));
            if !may_edit
                && let Some(previous) = previous
                && let Some(submitted) = fields.as_object_mut()
                && !submitted.contains_key(name)
            {
                submitted.insert(name.clone(), previous.clone());
            }
            let value = fields.get(name);
            if value == previous
                || (previous.is_none()
                    && value.is_some()
                    && value == source.and_then(|from| from.get(name)))
            {
                continue;
            }
            if !may_edit {
                refused.push((
                    name.clone(),
                    super::page_builder_components::FieldError {
                        location: String::new(),
                        component: String::new(),
                        field: String::new(),
                        message: "You do not have permission to edit this layout.".into(),
                    },
                ));
                continue;
            }
            let Some(value) = value.filter(|value| !value.is_null()) else {
                continue;
            };
            let errors = registry.validate_page(value);
            let valid = errors.is_empty();
            for error in errors {
                refused.push((name.clone(), error));
            }
            changed.push(name.as_str());
            // A valid page's gather arguments, against the gathers the
            // writer may run and this type's fields.
            if valid && let Some(declared) = self.inner.gather_arguments.get() {
                let item_fields: Vec<&str> =
                    definitions.iter().map(|d| d.field_name.as_str()).collect();
                let declared = |id: &str| declared(id, user);
                for error in super::page_builder::gather_argument_errors(
                    value,
                    &registry,
                    &declared,
                    &item_fields,
                ) {
                    refused.push((name.clone(), error));
                }
            }
        }
        // One page shows all of them.
        let pages = definitions
            .iter()
            .filter(|d| matches!(d.field_type, trovato_sdk::types::FieldType::PageBuilder))
            .filter_map(|d| {
                let name = d.field_name.as_str();
                Some((name, fields.get(name)?, changed.contains(&name)))
            });
        if let Some((name, error)) = registry.live_limit_across(pages) {
            refused.push((name.to_string(), error));
        }
        if refused.is_empty() {
            Ok(())
        } else {
            Err(PageBuilderInvalid(refused).into())
        }
    }

    /// Refuse a write whose reference fields limited to the item's owner's
    /// vocabularies (`settings.vocabulary_owner`, B108) hold a term from any
    /// other vocabulary. See `content::owned_vocabulary::check_item_terms`.
    async fn validate_owned_terms(
        &self,
        item_type: &str,
        fields: Option<&serde_json::Value>,
        existing: Option<&serde_json::Value>,
    ) -> Result<()> {
        if fields.is_none() {
            return Ok(());
        }
        let mut conn = self.inner.pool.acquire().await?;
        let definitions = file_refs::load_field_definitions(&mut conn, item_type).await?;
        drop(conn);
        crate::content::owned_vocabulary::check_item_terms(
            &self.inner.pool,
            &definitions,
            fields,
            existing,
        )
        .await
    }

    /// Build a `RequestState` for tap dispatch with the user context and services.
    pub(super) fn tap_state(&self, user: &UserContext) -> RequestState {
        RequestState::new(user.clone(), self.inner.tap_services.clone())
    }

    /// Refuse a write nested [`MAX_ITEM_WRITE_DEPTH`] write taps deep, before
    /// anything is decided or written. See [`reentry`].
    pub(super) fn refuse_if_too_deep() -> Result<()> {
        if reentry::write_depth() >= MAX_ITEM_WRITE_DEPTH {
            return Err(WriteTooDeep.into());
        }
        Ok(())
    }

    /// Dispatch one of the item write taps (`tap_item_presave`, `insert`,
    /// `update`, `update_index`, `delete`) under the re-entrancy rule.
    ///
    /// Each handler runs with its plugin on the write stack, and a plugin whose
    /// write tap is already running around this call is skipped: a write a
    /// plugin makes from its own tap does not fire back into that plugin. Weight
    /// order and the log-and-skip handling of a failed handler are the
    /// dispatcher's, unchanged.
    ///
    /// `input` is the item or comment written, whose id says which site the
    /// handlers work for ([`Self::dispatch_write_tap_for`]).
    pub(super) async fn dispatch_write_tap(
        &self,
        tap: &str,
        input: &str,
        user: &UserContext,
    ) -> Vec<TapResult> {
        self.dispatch_write_tap_for(
            Self::written(input),
            tap,
            &|_| Some(std::borrow::Cow::Borrowed(input)),
            user,
        )
        .await
    }

    /// The id of the item or comment `input` says was written. Only asked where
    /// it is needed: a request already says its site.
    fn written(input: &str) -> Option<Uuid> {
        #[derive(serde::Deserialize)]
        struct Written {
            #[serde(default)]
            id: Option<Uuid>,
        }
        if crate::tenant_scope::current().is_some() {
            return None;
        }
        serde_json::from_str::<Written>(input)
            .ok()
            .and_then(|w| w.id)
    }

    /// Dispatch an item write tap about an item of kind `kind` to the plugins
    /// that hear of that kind, each with its own payload
    /// ([`super::item_taps`]).
    pub(super) async fn dispatch_item_tap(
        &self,
        tap: &str,
        kind: i16,
        json: &str,
        user: &UserContext,
    ) -> Vec<TapResult> {
        self.dispatch_item_tap_for(Self::written(json), tap, kind, json, user)
            .await
    }

    /// [`Self::dispatch_item_tap`] for a write to the stored item `written`,
    /// where the payload does not name it.
    async fn dispatch_item_tap_for(
        &self,
        written: Option<Uuid>,
        tap: &str,
        kind: i16,
        json: &str,
        user: &UserContext,
    ) -> Vec<TapResult> {
        let Some(kind) = self.kind_heard(tap, kind).await else {
            return Vec::new();
        };
        self.dispatch_write_tap_for(
            written,
            tap,
            &|plugin| super::item_taps::payload_for(plugin, &kind, json),
            user,
        )
        .await
    }

    /// The name of the kind `kind` when a plugin hears `tap` about an item of
    /// it, `None` when none does. A kind the kernel knows by name needs no
    /// statement; another's name is read only when a plugin with the tap names
    /// a kind at all.
    pub(super) async fn kind_heard(
        &self,
        tap: &str,
        kind: i16,
    ) -> Option<std::borrow::Cow<'static, str>> {
        let handlers = self.inner.dispatcher.registry().get_handlers(tap);
        if kind == crate::content::kind::CONTENT_CODE {
            return (!handlers.is_empty()).then_some(crate::content::kind::CONTENT_KIND.into());
        }
        if handlers
            .iter()
            .all(|h| h.plugin.info.item_tap_kinds.is_empty())
        {
            return None;
        }
        let name = match crate::content::kind::name_of(&self.inner.pool, kind).await {
            Ok(name) => name?,
            Err(e) => {
                warn!(tap, kind, error = %e, "the item's kind was not read; no plugin hears the tap");
                return None;
            }
        };
        handlers
            .iter()
            .any(|h| super::item_taps::hears(&h.plugin.info, &name))
            .then_some(name)
    }

    /// [`Self::dispatch_write_tap`] for a write to the stored item `written`,
    /// each plugin with its own input; a plugin whose input is `None` is not
    /// called.
    ///
    /// Work that runs in no site's scope (a network wide job, a command run
    /// without `--site`) may write a hosted site's item. Its handlers run in
    /// that item's own site, as they do for a save made there: what they
    /// queue, store and ask of AI is the site's and never the network's.
    async fn dispatch_write_tap_for<'a>(
        &self,
        written: Option<Uuid>,
        tap: &str,
        input_for: &(
             dyn Fn(&crate::plugin::PluginInfo) -> Option<std::borrow::Cow<'a, str>> + Send + Sync
         ),
        user: &UserContext,
    ) -> Vec<TapResult> {
        crate::shallow::shallow(self.dispatch_write_tap_for_boxed(written, tap, input_for, user))
            .await
    }

    /// `dispatch_write_tap_for`'s body, boxed by it (`crate::shallow`).
    async fn dispatch_write_tap_for_boxed<'a>(
        &self,
        written: Option<Uuid>,
        tap: &str,
        input_for: &(
             dyn Fn(&crate::plugin::PluginInfo) -> Option<std::borrow::Cow<'a, str>> + Send + Sync
         ),
        user: &UserContext,
    ) -> Vec<TapResult> {
        let dispatcher = &self.inner.dispatcher;
        if dispatcher.registry().get_handlers(tap).is_empty() {
            return Vec::new();
        }
        let site = match written {
            Some(id) if crate::tenant_scope::current().is_none() => {
                match Self::site_of_item(&self.inner.pool, id).await {
                    Ok(site) => site,
                    // Not knowing whose item it is, no plugin is asked: one
                    // that calls AI would spend the network's.
                    Err(e) => {
                        warn!(item_id = %id, tap, error = %e, "plugins not told of a write: its site was not read");
                        return Vec::new();
                    }
                }
            }
            _ => None,
        };
        // Boxed: every item write waits on this, and a scope around the handlers
        // held inline makes each of those futures too large for a worker's stack.
        crate::tenant_scope::for_job(site, Box::pin(self.run_write_tap(tap, input_for, user))).await
    }

    /// The hosted site item `id` belongs to; `None` for the network's own and
    /// for one that is not stored.
    async fn site_of_item(pool: &PgPool, id: Uuid) -> Result<Option<Uuid>> {
        let tenant: Option<Uuid> = sqlx::query_scalar("SELECT tenant_id FROM item WHERE id = $1")
            .bind(id)
            .fetch_optional(pool)
            .await
            .context("failed to read an item's site")?;
        Ok(tenant.filter(|tenant| *tenant != crate::models::tenant::DEFAULT_TENANT_ID))
    }

    /// Run every handler of a write tap in the current scope.
    async fn run_write_tap<'a>(
        &self,
        tap: &str,
        input_for: &(
             dyn Fn(&crate::plugin::PluginInfo) -> Option<std::borrow::Cow<'a, str>> + Send + Sync
         ),
        user: &UserContext,
    ) -> Vec<TapResult> {
        let dispatcher = &self.inner.dispatcher;
        let mut results = Vec::new();
        for handler in dispatcher.registry().get_handlers(tap).iter() {
            let plugin = handler.plugin.info.name.as_str();
            if reentry::is_handling_write(plugin) {
                continue;
            }
            let Some(input) = input_for(&handler.plugin.info) else {
                continue;
            };
            let call = dispatcher.dispatch_to_plugin(tap, &input, plugin, self.tap_state(user));
            if let Some(result) = reentry::handling_write(plugin, call).await {
                results.push(result);
            }
        }
        results
    }

    /// Create a new item with tap_item_presave and tap_item_insert invocations.
    ///
    /// The presave tap fires before the item is persisted, allowing plugins
    /// to modify fields (e.g., AI content enrichment). The insert tap fires
    /// after persistence for post-save side effects.
    pub async fn create(&self, input: CreateItem, user: &UserContext) -> Result<Item> {
        self.create_authored(input, None, user).await
    }

    /// [`Self::create`], with an authored on time other than now: `created`,
    /// a Unix timestamp. Setting it, or an `author_id` other than the user's
    /// own, is decided by [`Self::gate_authoring`]; `promote` and `sticky` by
    /// [`Self::gate_promotion`].
    pub async fn create_authored(
        &self,
        input: CreateItem,
        created: Option<i64>,
        user: &UserContext,
    ) -> Result<Item> {
        self.create_moderated(input, created, None, user).await
    }

    /// [`Self::create_authored`], asking for a content moderation state.
    ///
    /// On a moderated type ([`moderation`]) a new item leaves Draft by a
    /// transition the user must hold: `moderation_state`, or Draft when it is
    /// `None` (Published when the input asks for `status: 1`). The state decides
    /// the published status, so the transition permission is the publish
    /// permission there. On any other type the state is ignored.
    pub async fn create_moderated(
        &self,
        input: CreateItem,
        created: Option<i64>,
        moderation_state: Option<&str>,
        user: &UserContext,
    ) -> Result<Item> {
        self.create_inner(
            input,
            created,
            moderation_state,
            user,
            None,
            None,
            crate::content::item_alias::AliasWrite::Keep,
            None,
            Vec::new(),
        )
        .await
    }

    /// [`Self::create`] with a seed the caller made: a new group's
    /// ([`crate::group::GroupService::create_group`]) or a new item's in a
    /// group. The seed is written in the item's own transaction.
    pub(crate) async fn create_seeded(
        &self,
        input: CreateItem,
        user: &UserContext,
        group: &crate::group::GroupSeed,
    ) -> Result<Item> {
        self.create_inner(
            input,
            None,
            None,
            user,
            Some(group),
            None,
            crate::content::item_alias::AliasWrite::Keep,
            None,
            Vec::new(),
        )
        .await
    }

    /// Create the menu link `input` in `menu`
    /// ([`Self::create_menu_link`], which decides who may).
    pub(super) async fn create_in_menu(
        &self,
        input: CreateItem,
        user: &UserContext,
        menu: &str,
        write: &LinkWrite,
    ) -> Result<Item> {
        self.create_inner(
            input,
            None,
            None,
            user,
            None,
            None,
            crate::content::item_alias::AliasWrite::Keep,
            Some((menu, write)),
            Vec::new(),
        )
        .await
    }

    /// The one create every route ends in. An item whose type is a group type
    /// this site sees is a new group: when the caller passed no `group` seed,
    /// it gets the seed of one `user` creates, so whoever creates a group by
    /// any route becomes its first member (BG128).
    ///
    /// `menu` is the menu a menu link is made in, with what its save asks for that
    /// its fields cannot say, whose caller has decided that
    /// `user` may change the site's menus: that alone is what putting it on Live
    /// and enabling it ask for, so the stage move and publish gates, which are
    /// content's, and a moderation workflow do not apply to it.
    ///
    /// `uploads` are the media items made with it, in its transaction.
    #[allow(clippy::too_many_arguments)] // One write's every input; a struct would only rename them.
    async fn create_inner(
        &self,
        input: CreateItem,
        created: Option<i64>,
        moderation_state: Option<&str>,
        user: &UserContext,
        group: Option<&crate::group::GroupSeed>,
        retention_days: Option<i32>,
        alias: crate::content::item_alias::AliasWrite,
        menu: Option<(&str, &LinkWrite)>,
        uploads: Vec<MediaUpload>,
    ) -> Result<Item> {
        let uploads = self
            .ready_uploads(uploads, &input.item_type, input.fields.as_ref(), user)
            .await?;
        let ready = Box::pin(self.ready_to_create(
            input,
            created,
            moderation_state,
            user,
            group,
            retention_days,
            alias,
            menu,
            &uploads.types(),
        ))
        .await?;
        let group = group.or(ready.new_group.as_ref());

        // Create the item in the database
        let item = Item::create_with_file_refs(
            &self.inner.pool,
            ready.input,
            &ready.alias,
            Some(&ready.refs),
            created,
            ready.moderation_state.as_deref(),
            group,
            retention_days,
            Some(self.adoption(ready.media.as_ref())),
            menu.map(|(menu, write)| {
                let write = ready.plugins_link.as_ref().unwrap_or(write);
                crate::models::item::Place::Menu(menu, write)
            }),
            &uploads,
        )
        .await?;
        self.announce_uploads(&uploads, user).await;
        self.announce_created(&item, &ready.alias, group, user)
            .await;
        Ok(item)
    }

    /// A new item's gates, presave tap and checks: everything a create does
    /// before it writes. `known` are the media items the same save makes, which
    /// its fields may name though they are not there yet.
    #[allow(clippy::too_many_arguments)] // One write's every input; a struct would only rename them.
    async fn ready_to_create(
        &self,
        mut input: CreateItem,
        created: Option<i64>,
        moderation_state: Option<&str>,
        user: &UserContext,
        group: Option<&crate::group::GroupSeed>,
        retention_days: Option<i32>,
        alias: crate::content::item_alias::AliasWrite,
        menu: Option<(&str, &LinkWrite)>,
        known: &HashMap<Uuid, String>,
    ) -> Result<ReadyItem> {
        Self::refuse_if_too_deep()?;
        Self::gate_retention(user, retention_days, None)?;
        // An item that names no language is in the site's default language,
        // not a hard-coded one: its alias and its translations are keyed on it.
        if input.language.is_none() {
            input.language = crate::models::Language::get_default(&self.inner.pool)
                .await?
                .map(|l| l.id);
        }
        // A create that names a stage other than the default is a move from the
        // default stage, and is decided as one. Naming none lands on the
        // default, which `Item::create` resolves in its one INSERT.
        if let Some(stage_id) = input.stage_id.filter(|_| menu.is_none()) {
            let view = self.stage_view().await?;
            let from = view.default_stage();
            if stage_id != from && !Self::may_move(&view, from, stage_id, user) {
                warn!(user_id = %user.id, stage = %stage_id, "create refused: no transition to this stage");
                anyhow::bail!("access denied");
            }
        }
        // The two write gates, on the client's own submission and before the
        // presave tap: a plugin's presave edits are trusted code, not user
        // input. Both return `WriteDenied`, which every caller maps to 403.
        let moderated_state = if menu.is_some() {
            None
        } else if let Some(workflow) = self.workflow_for_write(&input.item_type).await? {
            let request = Self::moderation_request(moderation_state, input.status);
            let saved = moderation::apply_create(&workflow, request, user, ())
                .map_err(WriteDenied::from)?;
            input.status = Some(saved.row.status);
            Some(saved.state)
        } else {
            input.status = Self::gate_publish(user, input.status, None)?;
            None
        };
        Self::gate_promotion(user, input.promote, input.sticky, None)?;
        // A new item's author is its creator unless they hold the authority to
        // say otherwise, as is its authored on time.
        let new_author = (input.author_id != user.id).then_some(input.author_id);
        Self::gate_authoring(user, new_author, created, None)?;
        // An item created in a group is gated on the viewer's roles there;
        // any other new item has no item context yet (type level).
        let block = match group.and_then(|g| g.content_group()) {
            Some(group_id) => self.field_access_block_of_new_content(group_id, user).await,
            None => None,
        };
        let gated_fields = self
            .gate_field_writes_for(
                user,
                &input.item_type,
                input.fields.as_ref(),
                None,
                block.as_ref(),
            )
            .await?;
        input.fields = gated_fields;
        // A create that says nothing about promote or sticky takes the type's
        // defaults, whoever makes it: the default is the site's decision, not
        // the user's, so the promotion gate above does not apply to it.
        if input.promote.is_none() || input.sticky.is_none() {
            let (promote, sticky) = self.publishing_defaults(&input.item_type).await;
            input.promote.get_or_insert(promote);
            input.sticky.get_or_insert(sticky);
        }

        // Invoke tap_item_presave — plugins can modify fields before save.
        // Serialize the input as a JSON object so plugins can read/modify fields.
        let presave_json = serde_json::json!({
            "item_type": input.item_type,
            "title": input.title,
            "fields": input.fields.as_ref().map(|fields| match menu {
                Some(_) => without_own_keys(fields),
                None => std::borrow::Cow::Borrowed(fields),
            }),
            "status": input.status,
        });
        let presave_input = serde_json::to_string(&presave_json).context("serialize presave")?;
        // The item is not there yet, so its kind is its type's.
        let presave_results = if self.inner.dispatcher.registry().has_tap("tap_item_presave") {
            let kind =
                crate::content::kind::name_of_type(&self.inner.pool, &input.item_type).await?;
            self.dispatch_write_tap_for(
                None,
                "tap_item_presave",
                &|plugin| super::item_taps::payload_for(plugin, &kind, &presave_input),
                user,
            )
            .await
        } else {
            Vec::new()
        };

        // Apply presave modifications — if any plugin returned modified fields,
        // merge them into the input. Last plugin wins for each field.
        for result in presave_results {
            if let Ok(modified) = serde_json::from_str::<serde_json::Value>(&result.output)
                && let Some(fields) = modified.get("fields")
                && let Some(obj) = fields.as_object()
            {
                let input_fields = input
                    .fields
                    .get_or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
                if let Some(input_obj) = input_fields.as_object_mut() {
                    for (k, v) in obj {
                        input_obj.insert(k.clone(), v.clone());
                    }
                }
            }
        }

        let plugins_link = menu.and_then(|(_, write)| led_by_plugin(write, input.fields.as_ref()));

        // Pages are checked after presave, so what is stored is what passed.
        self.validate_page_builder_fields(
            &input.item_type,
            input.fields.as_mut(),
            None,
            None,
            user,
        )
        .await?;
        self.validate_owned_terms(&input.item_type, input.fields.as_ref(), None)
            .await?;

        // The field values are put in their canonical shape and pass the one
        // check every write runs, then the files the item will reference: any
        // it may not attach refuse the write, and the rest are indexed and
        // promoted in the item's own transaction.
        //
        // An item created without `fields` is stored with none, so it is
        // judged as an empty map: a required field refuses it.
        let fields = input.fields.get_or_insert_with(|| serde_json::json!({}));
        let (refs, _, media, kind) = self
            .checked_file_references(
                &input.item_type,
                None,
                Some(fields),
                None,
                Titles {
                    input: &input.title,
                    stored: None,
                    // What `Item::create` stores when the write names none.
                    status: Some(input.status.unwrap_or(1)),
                    stored_status: None,
                },
                LinkTargets::With(user, known),
            )
            .await?;
        // A comment is placed on its host, a menu link in its menu and a
        // translation on its original, which this input cannot name.
        match menu {
            None => super::menu_link_kind::refuse_unplaced(kind.as_deref())?,
            Some((menu, _)) => {
                if kind.as_deref() != Some(crate::content::kind::MENU_LINK_KIND) {
                    return Err(super::menu_link_kind::MenuLinkRefused::NoMenuLinkType.into());
                }
                self.check_menu_link(
                    super::menu_link_kind::LinkIn::New(menu),
                    &input.title,
                    input.fields.as_ref(),
                    None,
                )
                .await?;
                // Its parent read, and its menu not yet locked.
                crate::content::item_checks::test_hooks::after_first_check().await;
            }
        }
        Self::gate_status(input.status)?;
        self.authorize_new_file_references(None, &refs, user)
            .await?;
        // A tile item is made by the tile rule's create alone (BG15 part 13),
        // whatever the route checked before; on Live only, as every kind but
        // content below.
        if kind.as_deref() == Some(crate::content::kind::TILE_KIND)
            && !crate::access::tile::manages_tiles_here(&crate::access::ViewerFacts::of(user))
        {
            warn!(user_id = %user.id, item_type = %input.item_type, "create refused: no tile permission");
            anyhow::bail!("access denied");
        }
        // A media item is created by the media rule's create alone, whatever
        // the route checked before: no content grant (`create content`,
        // `create {type} content`) makes one.
        if media.is_some()
            && !crate::access::media::may_create_media(&crate::access::ViewerFacts::of(user))
        {
            warn!(user_id = %user.id, item_type = %input.item_type, "create refused: no media create permission");
            anyhow::bail!("access denied");
        }
        // An item of any kind but content is made on Live.
        if let Some(kind) = kind
            .clone()
            .filter(|k| k != crate::content::kind::CONTENT_KIND)
        {
            match input.stage_id {
                Some(stage) if stage != LIVE_STAGE_ID => {
                    warn!(user_id = %user.id, stage = %stage, %kind, "create refused: items of this kind are Live only");
                    return Err(crate::content::kind::LiveOnly { kind }.into());
                }
                Some(_) => {}
                // Naming no stage puts the item on Live, not on the default
                // stage: a move from the default, decided as an explicit one
                // is above.
                None => {
                    let view = self.stage_view().await?;
                    let from = view.default_stage();
                    if from != LIVE_STAGE_ID && !Self::may_move(&view, from, LIVE_STAGE_ID, user) {
                        warn!(user_id = %user.id, %kind, "create refused: no transition to Live for an item of this kind");
                        anyhow::bail!("access denied");
                    }
                    input.stage_id = Some(LIVE_STAGE_ID);
                }
            }
        }
        // A tag is made in its category, which this input cannot name: past
        // the stage, so a tag asked for in a stage hears it is Live only.
        if kind.as_deref() == Some(crate::content::kind::TAG_KIND) {
            return Err(crate::content::tag_kind::TagRefused::NoCategory.into());
        }
        // A media item's source writes its metadata.
        if let Some(media) = &media
            && let Some(fields) = input.fields.as_mut()
        {
            let mut conn = self.inner.pool.acquire().await?;
            crate::content::media::fill_metadata(
                &mut conn,
                self.file_storage(),
                media,
                fields,
                None,
            )
            .await?;
        }

        // The types are this server's copy, so an ordinary item asks the
        // database nothing here.
        let new_group = match group {
            Some(_) => None,
            None => match self.inner.groups.types().await?.get(&input.item_type) {
                Some(t) => {
                    Some(crate::group::GroupSeed::for_new_group(&self.inner.pool, t, user).await?)
                }
                None => None,
            },
        };

        // The address: the one asked for, or the type's automatic one. A menu
        // link takes no automatic address.
        let alias = if menu.is_some() {
            alias
        } else {
            self.address_of_new(&input, created, alias).await?
        };

        Ok(ReadyItem {
            input,
            alias,
            refs,
            moderation_state: moderated_state,
            media,
            new_group,
            plugins_link,
        })
    }

    /// What follows a create that is committed: the caches and pages it makes
    /// old, the taps that hear of it and the audit log.
    async fn announce_created(
        &self,
        item: &Item,
        alias: &crate::content::item_alias::AliasWrite,
        group: Option<&crate::group::GroupSeed>,
        user: &UserContext,
    ) {
        // The address it was written at: menus and the alias lookups read it.
        if *alias != crate::content::item_alias::AliasWrite::Keep {
            crate::menu::invalidate_config_menus();
        }

        // Before any tap below reads the new group as its creator.
        if let Some(group) = group {
            group.forget_creator(&self.inner.groups).await;
        }

        // The CDN purge: a new item is a page a visitor had never asked for,
        // but it can appear on every listing page that already is one.
        crate::edge_cache::purge([
            crate::edge_cache::tags::item_tag(item.id),
            crate::edge_cache::tags::ITEMS.to_string(),
        ]);

        // tap_item_insert is a notification: the row exists, and what a handler
        // returns is not read (BL-88). Failures are logged by the dispatcher.
        match told(item) {
            Ok(item_json) => {
                self.dispatch_item_tap("tap_item_insert", item.kind, &item_json, user)
                    .await;
            }
            Err(e) => warn!(item_id = %item.id, error = %e, "failed to serialize a new item"),
        }

        // Fire tap_item_update_index so plugins can index the new item.
        self.index_item(item, user).await;

        info!(item_id = %item.id, item_type = %item.item_type, "item created");
        self.audit("create", item.id, Some(user), Self::audit_details(item))
            .await;
        // After `tap_item_insert`, so a plugin hears of the group before it
        // hears of its member.
        if let Some(group) = group {
            group.announce(self, item).await;
        }
    }

    /// The media items `uploads` asks for, each through the create of any media
    /// item, for a write of an item of `item_type` whose values are `fields`.
    /// The files are stored already; nothing is written here.
    ///
    /// Its status is the media rule's and its type's to decide: published for
    /// who may publish, whatever the item's own. A refusal is told beside the
    /// field's upload ([`media_uploads::beside_the_upload`]).
    ///
    /// # Errors
    ///
    /// A refusal of one of them, or a statement's failure.
    async fn ready_uploads(
        &self,
        uploads: Vec<MediaUpload>,
        item_type: &str,
        fields: Option<&serde_json::Value>,
        user: &UserContext,
    ) -> Result<NewMedia<'_>> {
        let mut ready = NewMedia {
            storage: self.file_storage(),
            items: Vec::with_capacity(uploads.len()),
        };
        if uploads.is_empty() {
            return Ok(ready);
        }
        let definitions = self.field_definitions(item_type);
        for upload in uploads {
            let refused = |message: &str| {
                super::InvalidFieldValues(vec![super::field_values::FieldValueError::on_field(
                    &media_uploads::upload_element(&upload.field),
                    message,
                )])
            };
            // The field names it, and takes its type.
            let takes = definitions
                .iter()
                .find(|d| d.field_name == upload.field)
                .filter(|d| super::media_field::is_media_field(d))
                .is_some_and(|d| {
                    let types = super::media_field::allowed_types(d);
                    types.is_empty() || types.contains(&upload.media_type)
                });
            let named = file_refs::distinct_uuids(fields.and_then(|f| f.get(&upload.field)))
                .contains(&upload.id);
            if !takes || !named {
                return Err(refused("This field does not take the uploaded file.").into());
            }
            let mut conn = self.inner.pool.acquire().await?;
            let (own, _, settings, _) =
                file_refs::load_type_checks(&mut conn, &upload.media_type, None).await?;
            drop(conn);
            let Some(settings) = settings.filter(|s| !s.source_field.is_empty()) else {
                return Err(refused("This field does not take the uploaded file.").into());
            };
            let has = |name: &str| own.iter().any(|d| d.field_name == name);
            let mut values = serde_json::Map::new();
            values.insert(
                settings.source_field.clone(),
                serde_json::Value::from(upload.file.to_string()),
            );
            let words = upload.alt.as_deref().map(str::trim).unwrap_or_default();
            if let Some(alt) = super::media::ALT_FIELDS.into_iter().find(|f| has(f))
                && !words.is_empty()
            {
                values.insert(alt.to_string(), serde_json::Value::from(words));
            }
            if upload.decorative && has(super::media::DECORATIVE_FIELD) {
                values.insert(
                    super::media::DECORATIVE_FIELD.to_string(),
                    serde_json::Value::Bool(true),
                );
            }
            let input = CreateItem {
                item_type: upload.media_type.clone(),
                title: upload.name.clone(),
                author_id: user.id,
                status: None,
                promote: None,
                sticky: None,
                fields: Some(serde_json::Value::Object(values)),
                stage_id: None,
                language: None,
                log: None,
            };
            let created = Box::pin(self.ready_to_create(
                input,
                None,
                None,
                user,
                None,
                None,
                crate::content::item_alias::AliasWrite::Keep,
                None,
                &HashMap::new(),
            ))
            .await
            .map_err(|e| media_uploads::beside_the_upload(e, &upload.field))?;
            ready.items.push(ReadyMedia {
                id: upload.id,
                input: created.input,
                alias: created.alias,
                refs: created.refs,
                moderation_state: created.moderation_state,
                settings: created.media,
            });
        }
        Ok(ready)
    }

    /// [`Self::announce_created`] for each media item a save made, once it is
    /// committed.
    async fn announce_uploads(&self, uploads: &NewMedia<'_>, user: &UserContext) {
        for media in &uploads.items {
            match Item::find_by_id(&self.inner.pool, media.id).await {
                Ok(Some(item)) => {
                    self.announce_created(&item, &media.alias, None, user).await;
                    if media.alias != crate::content::item_alias::AliasWrite::Keep {
                        crate::models::MenuLink::led();
                    }
                }
                Ok(None) => {}
                Err(e) => {
                    warn!(item_id = %media.id, error = %e, "a new media item could not be read");
                }
            }
        }
    }

    /// Clone an item into a new, unpublished draft (B306).
    ///
    /// The copy's fields (the whole `fields` JSON, compound values, blocks and
    /// page builder JSON included) and file references are exactly the
    /// source's: both items point at the same `file_managed` rows, and no
    /// file is copied. No URL alias is copied; pathauto may give the draft
    /// its own, as any new item. Title is `"Copy of {title}"`, in the
    /// source's language. Author is the acting user, created now, unpublished
    /// (Draft on a moderated type), same stage and language; promote and
    /// sticky take the type's defaults. Every write gate [`Self::create_moderated`]
    /// runs applies to the copy exactly as to any other create.
    ///
    /// Refused, with nothing written, when `user` may not view the source, or
    /// when a write gate refuses the copy.
    pub async fn clone_item(
        &self,
        source_id: Uuid,
        user: &UserContext,
        with_translations: bool,
    ) -> Result<Item> {
        self.clone_item_localized(source_id, user, with_translations, None)
            .await
    }

    /// [`Self::clone_item`] with the site's locale service, so the
    /// `"Copy of {title}"` prefix reads in the language of the item (and of
    /// each translation) when the site has translated it.
    ///
    /// Also refused, with `access denied`, unless `user` holds
    /// `clone {type} content` ([`Self::may_clone`]). When copying
    /// translations fails part way (a field gate refuses one, or `user` may
    /// not translate the copy), the new draft is removed again, so a failed
    /// clone leaves no draft, reference, translation or audit row behind.
    pub async fn clone_item_localized(
        &self,
        source_id: Uuid,
        user: &UserContext,
        with_translations: bool,
        locale: Option<&crate::services::locale::LocaleService>,
    ) -> Result<Item> {
        let source = self
            .load_ordinary(source_id)
            .await?
            .context("the item to clone does not exist")?;
        if source.kind == PROFILE_CODE {
            return Err(super::profile_kind::ProfileRefused::MadeWithAccount.into());
        }
        if !Self::may_clone(user, &source.item_type)
            || !self.check_access(&source, "view", user).await?
        {
            anyhow::bail!("access denied");
        }

        let title = Self::copy_title(locale, &source.title, &source.language).await;
        let input = CreateItem {
            item_type: source.item_type.clone(),
            title,
            author_id: user.id,
            // Explicitly unpublished: on a non-moderated type `Some(0)` is
            // always accepted on a create regardless of permission
            // (`gate_publish`); on a moderated type `moderation_state` below
            // decides instead, and this is ignored.
            status: Some(0),
            promote: None,
            sticky: None,
            fields: Some(source.fields.clone()),
            stage_id: Some(source.stage_id),
            language: Some(source.language.clone()),
            log: Some(format!("Cloned from {source_id}")),
        };
        let new_item = self.create_moderated(input, None, None, user).await?;

        if with_translations
            && let Err(e) = self
                .copy_translations(&source, &new_item, user, locale)
                .await
        {
            self.discard_clone(&new_item).await;
            return Err(e);
        }

        self.audit(
            "clone",
            new_item.id,
            Some(user),
            serde_json::json!({ "source_id": source_id }),
        )
        .await;
        Ok(new_item)
    }

    /// Whether `user` may clone an item of `item_type`: `clone {type} content`,
    /// held implicitly by an administrator and by [`ADMINISTER_CONTENT`].
    pub fn may_clone(user: &UserContext, item_type: &str) -> bool {
        user.can(&format!("clone {item_type} content")) || user.can(ADMINISTER_CONTENT)
    }

    /// Save every translation of `source` onto its fresh copy `copy`, each
    /// title prefixed in its own language. The copy's translations are an
    /// edit of the copy, so `user` must be able to translate it.
    async fn copy_translations(
        &self,
        source: &Item,
        copy: &Item,
        user: &UserContext,
        locale: Option<&crate::services::locale::LocaleService>,
    ) -> Result<()> {
        let translations = sqlx::query_as::<_, (String, String, serde_json::Value)>(
            "SELECT language, title, fields FROM item \
             WHERE kind = 8 AND host_id = $1 AND status = 1 ORDER BY language",
        )
        .bind(source.id)
        .fetch_all(&self.inner.pool)
        .await
        .context("failed to load the source item's translations")?;
        if translations.is_empty() {
            return Ok(());
        }
        if !self.may_translate(copy, user).await {
            return Err(TranslationRefused::Denied.into());
        }
        for (language, translation_title, fields) in translations {
            let mut title = Self::copy_title(locale, &translation_title, &language).await;
            if title.chars().count() > translation::TITLE_MAX {
                title = title.chars().take(translation::TITLE_MAX).collect();
            }
            let write = TranslationWrite {
                item_id: copy.id,
                language: &language,
                change: TranslationChange::Save {
                    title: &title,
                    fields: &fields,
                    machine_draft: None,
                },
                asked: Asked::Copy,
                seen: translation_drafts::Seen::Unsaid,
                at: None,
                author: Some(user.id),
                source: Source::Current,
                record: None,
            };
            self.store_translation(write, user).await?;
        }
        // A copied translation is otherwise invisible to the cache drop
        // and `tap_item_update` dispatch every other translation write
        // gets (`Self::translate`): a plugin that reindexes on item
        // update would never hear about it.
        self.translation_written(copy, user).await
    }

    /// Remove a clone that could not be finished: the item row (its file
    /// references and translations go with it by cascade) and the alias
    /// pathauto gave it.
    async fn discard_clone(&self, copy: &Item) {
        if let Err(e) = Item::delete(&self.inner.pool, copy.id).await {
            warn!(item_id = %copy.id, error = %e, "failed to remove an unfinished clone");
        }
        if let Err(e) = crate::models::UrlAlias::delete_by_source(
            &self.inner.pool,
            &format!("/item/{}", copy.id),
        )
        .await
        {
            warn!(item_id = %copy.id, error = %e, "failed to remove an unfinished clone's alias");
        }
        self.invalidate(copy.id);
        self.forget_deleted_group(&copy.item_type).await;
    }

    /// Drop the grants computed with the group type `item_type` (B298b), after
    /// an item of that type is deleted: a group item takes its memberships
    /// with it (the delete trigger).
    ///
    /// Whatever site the delete runs on (the CLI, the network host): every
    /// owner's type of that name, read from this server's copy. Nothing for
    /// a type that is not a group type.
    async fn forget_deleted_group(&self, item_type: &str) {
        if let Ok(owners) = self.inner.groups.owners_of(item_type).await {
            for owner in owners {
                self.inner.groups.forget_type(item_type, owner).await;
            }
        }
    }

    /// `"Copy of {title}"`, in `lang`, through the kernel's translation
    /// function: the site's own translation of the prefix when `locale` has
    /// one for `lang`, the English source otherwise.
    async fn copy_title(
        locale: Option<&crate::services::locale::LocaleService>,
        title: &str,
        lang: &str,
    ) -> String {
        if let Some(locale) = locale {
            locale.ensure_loaded(lang).await;
        }
        crate::i18n::strip_markers(&crate::i18n::translate(
            locale,
            lang,
            &crate::i18n::Message::new("Copy of {title}"),
            &[("title".to_string(), title.to_string())],
        ))
    }

    /// The checks every create and update above runs on an item's field
    /// values once its writer has been decided, in the same order: page
    /// builder pages, owned category references, then field cardinality and
    /// category references with the file references the fields hold, which
    /// are returned for the write to record.
    ///
    /// For `trovato import` (`crate::import`), which writes an item with the
    /// id and dates its file gives, inside its own transaction, and so cannot
    /// go through [`Self::create`]. `previous` is the stored fields on a
    /// change, as on an update: a value the write leaves as it was is not
    /// judged again. `titles` are the title written and the stored one, for
    /// the type's rules and title constraints. With the references, the
    /// type's media settings when it is a media type, and the items the changed
    /// `Link` fields name, which are not looked up here: a later record may
    /// bring one, so the import checks them once all are stored.
    pub(crate) async fn check_imported_fields(
        &self,
        item_type: &str,
        fields: &mut serde_json::Value,
        previous: Option<&serde_json::Value>,
        titles: Titles<'_>,
    ) -> Result<(
        FileReferences,
        Option<crate::content::media::MediaTypeSettings>,
        Vec<super::field_values::LinkTarget>,
    )> {
        self.validate_page_builder_fields(
            item_type,
            Some(fields),
            previous,
            None,
            &crate::services::system_account::context_or_unloaded(&self.inner.pool).await,
        )
        .await?;
        self.validate_owned_terms(item_type, Some(fields), previous)
            .await?;
        let (refs, locked, media, kind) = self
            .checked_file_references(
                item_type,
                None,
                Some(fields),
                previous,
                titles,
                LinkTargets::Later,
            )
            .await?;
        // An import names no host and no menu, so it writes no comment and no
        // menu link.
        super::menu_link_kind::refuse_unplaced(kind.as_deref())?;
        let targets = super::field_values::link_targets(fields, locked.definitions(), previous);
        Ok((refs, media, targets))
    }

    /// The checks of [`Self::check_imported_fields`] on `words`, the fields a
    /// record gives of a translation of an item of `item_type`, and their
    /// canonical shape: each value is judged as that of the original's field, in
    /// one of `formats`. `over` are the original's fields and the words that are
    /// stored, whose values are not judged again; `None` for an old version,
    /// which is judged by itself.
    ///
    /// What the item is judged by as a whole is left out: a required value, which
    /// the original has, its title and the rules of its type. So are the items a
    /// link names, which the write returns ([`TranslationWritten::links`]).
    ///
    /// # Errors
    ///
    /// Everything that is refused, or a failed read.
    pub(crate) async fn check_imported_words(
        &self,
        item_type: &str,
        definitions: &[trovato_sdk::types::FieldDefinition],
        words: &mut serde_json::Value,
        over: Option<(&serde_json::Value, Option<&serde_json::Value>)>,
        formats: &[String],
    ) -> Result<()> {
        use trovato_sdk::types::FieldType;

        let Some(sent) = words.as_object_mut() else {
            anyhow::bail!("fields must be a JSON object");
        };
        let stored = over.and_then(|(_, stored)| stored);
        if over.is_some()
            && let Some(name) = sent.keys().find(|name| {
                !definitions.iter().any(|d| d.field_name == **name)
                    && stored.and_then(|s| s.get(name.as_str())) != sent.get(name.as_str())
            })
        {
            anyhow::bail!("'{name}' is no field of the type '{item_type}'");
        }
        let judged: Vec<_> = definitions
            .iter()
            .filter(|d| over.is_some() || translation::Part::of(d) != translation::Part::Shared)
            .cloned()
            .collect();
        // No value of a field that has none of its own here says nothing.
        if over.is_some() {
            sent.retain(|name, value| {
                !value.is_null()
                    || definitions.iter().all(|d| {
                        d.field_name != *name
                            || translation::Part::of(d) != translation::Part::Shared
                    })
            });
        }
        // The item as it reads in this language, and as it did before.
        let (mut whole, before) = match over {
            Some((original, stored)) => {
                let mut before = original.clone();
                let held = stored.map(|s| translation::whole_words(s, original, definitions));
                if let (Some(before), Some(held)) = (before.as_object_mut(), held) {
                    for name in sent.keys() {
                        if let Some(value) = held.get(name) {
                            before.insert(name.clone(), value.clone());
                        }
                    }
                }
                (original.clone(), Some(before))
            }
            None => (serde_json::json!({}), None),
        };
        // An empty value says that the field is not translated.
        let given = |value: &serde_json::Value| !value.is_null();
        if let Some(whole) = whole.as_object_mut() {
            for (name, value) in sent.iter().filter(|(_, value)| given(value)) {
                whole.insert(name.clone(), value.clone());
            }
        }
        let refused = field_value::check_json_fields(
            &judged,
            sent,
            before.as_ref().and_then(serde_json::Value::as_object),
            formats,
        );
        if !refused.is_empty() {
            anyhow::bail!("{}", refused.join(" "));
        }
        let kinds = self.field_kinds();
        field_value::canonicalize_field_values(&mut whole, &judged, before.as_ref(), &kinds);
        for (name, value) in sent.iter_mut().filter(|(_, value)| given(value)) {
            if let Some(canonical) = whole.get(name) {
                value.clone_from(canonical);
            }
        }

        // A value that is the same in every language is the original's, or the
        // write refuses it by name.
        let judged: Vec<_> = judged
            .into_iter()
            .filter(|d| translation::Part::of(d) != translation::Part::Shared)
            .collect();
        let has = |of: fn(&FieldType) -> bool| judged.iter().any(|d| of(&d.field_type));
        if has(|t| matches!(t, FieldType::PageBuilder)) {
            let user = crate::services::system_account::context_or_unloaded(&self.inner.pool).await;
            self.validate_page_builder_fields(
                item_type,
                Some(&mut whole),
                before.as_ref(),
                None,
                &user,
            )
            .await?;
        }
        if has(|t| matches!(t, FieldType::CategoryReference(_))) {
            self.validate_owned_terms(item_type, Some(&whole), before.as_ref())
                .await?;
        }
        let checked = crate::content::item_checks::check_item(
            &self.inner.pool,
            self.inner.pool.acquire().await?,
            &self.inner.dispatcher,
            &self.inner.tap_services,
            &kinds,
            judged,
            Default::default(),
            &mut whole,
            before.as_ref(),
            Titles {
                input: "",
                stored: None,
                status: None,
                stored_status: None,
            },
            None,
            &HashSet::new(),
        )
        .await;
        if let Err(e) = checked {
            let mut refused = e.downcast::<super::InvalidFieldValues>()?;
            refused.0.retain(|e| e.code != super::constraints::REQUIRED);
            if !refused.0.is_empty() {
                return Err(refused.into());
            }
        }
        // A plugin's kind may have put its value in order.
        for (name, value) in sent.iter_mut().filter(|(_, value)| given(value)) {
            if let Some(checked) = whole.get(name) {
                value.clone_from(checked);
            }
        }
        Ok(())
    }

    /// Change a stored item from type `from` to type `to` inside the
    /// caller's transaction: the one place an item's type is written after
    /// it is created.
    ///
    /// The caller writes the new revision (with the new type's fields, which
    /// it has checked with no `previous`, the stored ones being the old
    /// type's) in the same transaction, and clears the item caches once it
    /// commits, as for any update (an import clears every cache). The `type`
    /// column is written here, and the database trigger that queues the item
    /// for search indexing fires on that update, so the search entry follows
    /// the new type.
    ///
    /// What a type owns needs nothing else: URL aliases and redirects belong
    /// to the item, not its type, and are left alone so old URLs keep
    /// working (a path pattern applies when an alias is generated, never to
    /// stored ones); comments, translations and revisions hang off the item
    /// id; the comment and publishing defaults, tile visibility rules and
    /// gather filters read the type at request time.
    ///
    /// Refused when `to` is not a content type, or the item is no longer
    /// stored as `from`, or when either type is a group type or the item is
    /// content of a group (groups key on the type; left for a follow up).
    pub(crate) async fn change_type_in(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        id: Uuid,
        from: &str,
        to: &str,
    ) -> Result<()> {
        // On the transaction's own connection: the item row is locked, and a
        // second connection from the pool could wait on a saturated one.
        let known: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM item_type_of($1, $2))")
            .bind(crate::tenant_scope::write_tenant())
            .bind(to)
            .fetch_one(&mut **tx)
            .await
            .context("failed to check item type existence")?;
        if !known {
            anyhow::bail!("content type '{to}' does not exist");
        }
        // Groups key on the type: a group is an item of a group type, and a
        // group allows only certain content types. Nothing here reconciles
        // that, so refuse rather than leave a group's rows pointing at an
        // item the group's rules do not allow.
        let grouped: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM group_type WHERE machine_name IN ($2, $3)) \
             OR EXISTS(SELECT 1 FROM group_relationship \
                       WHERE kind = 'content' AND target_type = 'item' AND target_id = $1)",
        )
        .bind(id)
        .bind(from)
        .bind(to)
        .fetch_one(&mut **tx)
        .await
        .context("failed to check the item's groups")?;
        if grouped {
            anyhow::bail!(
                "item {id} cannot change type from '{from}' to '{to}': a group type is \
                 involved, or the item is content of a group"
            );
        }
        let result = sqlx::query("UPDATE item SET type = $3 WHERE id = $1 AND type = $2")
            .bind(id)
            .bind(from)
            .bind(to)
            .execute(&mut **tx)
            .await
            .context("failed to change the item's type")?;
        if result.rows_affected() != 1 {
            anyhow::bail!("item {id} is no longer stored as a '{from}'");
        }
        Ok(())
    }

    /// Whether items of `item_type` are moderated: its `moderation` setting
    /// ([`moderation::is_moderated`]). Asked on the write path and by the
    /// forms, never on a read; a type that cannot be read is not moderated.
    pub async fn is_moderated(&self, item_type: &str) -> bool {
        match crate::models::ItemType::find_by_type(&self.inner.pool, item_type).await {
            Ok(Some(row)) => moderation::is_moderated(item_type, &row.settings),
            Ok(None) => false,
            Err(e) => {
                warn!(error = %e, item_type, "reading whether the type is moderated failed");
                false
            }
        }
    }

    /// The workflow `item_type` moderates its items with, `None` when the
    /// type is not moderated or cannot be read: what a page shows, with the
    /// built-in workflow for one that cannot be used ([`moderation::resolve`]).
    /// A write asks `load_workflow`, which refuses there.
    pub async fn moderation_workflow(&self, item_type: &str) -> Option<ModerationWorkflow> {
        let read = async {
            let mut conn = self.inner.pool.acquire().await?;
            Self::read_workflow(&mut conn, item_type).await
        };
        match read.await {
            Ok(found) => found.map(|(id, value)| moderation::resolve(value.as_ref(), &id)),
            Err(e) => {
                warn!(error = %e, item_type, "reading the type's moderation workflow failed");
                None
            }
        }
    }

    /// The workflow `item_type` moderates its items with, `None` when the
    /// type is not moderated or does not exist. What every write asks, on
    /// the connection of its transaction when it has one: a second one from
    /// the pool could wait on writes that wait on this one's locks.
    ///
    /// # Errors
    ///
    /// [`WriteDenied::Workflow`] when the workflow is not valid or not
    /// stored, and when it cannot be read. The write fails then: taken for a
    /// type that is not moderated, or for one of another workflow, it would
    /// go past the one it has.
    pub(crate) async fn load_workflow(
        conn: &mut sqlx::PgConnection,
        item_type: &str,
    ) -> Result<Option<ModerationWorkflow>> {
        let Some((id, value)) = Self::read_workflow(conn, item_type).await? else {
            return Ok(None);
        };
        moderation::find_stored(value.as_ref(), &id)
            .map(Some)
            .map_err(|problems| WriteDenied::Workflow { id, problems }.into())
    }

    /// The workflow id a moderated `item_type` names and the stored
    /// [`moderation::WORKFLOWS_KEY`] value; `None` for any other type.
    ///
    /// Read each time, like [`Self::stage_view`] reads the stage workflow: a
    /// change to either is seen at once by every server.
    async fn read_workflow(
        conn: &mut sqlx::PgConnection,
        item_type: &str,
    ) -> Result<Option<(String, Option<serde_json::Value>)>> {
        let row = crate::models::ItemType::find_by_type(&mut *conn, item_type).await?;
        let Some(row) = row.filter(|row| moderation::is_moderated(item_type, &row.settings)) else {
            return Ok(None);
        };
        let value = SiteConfig::get(conn, moderation::WORKFLOWS_KEY).await?;
        Ok(Some((moderation::workflow_of(&row.settings), value)))
    }

    /// `load_workflow` for a save that has no transaction yet.
    async fn workflow_for_write(&self, item_type: &str) -> Result<Option<ModerationWorkflow>> {
        let mut conn = self.inner.pool.acquire().await?;
        Self::load_workflow(&mut conn, item_type).await
    }

    /// What keeps content of a type from being moderated by the workflow
    /// named `workflow_id` ([`moderation::stored_problems`]); empty when it
    /// may be.
    pub async fn moderation_workflow_problems(&self, workflow_id: &str) -> Result<Vec<String>> {
        let value = SiteConfig::get(&self.inner.pool, moderation::WORKFLOWS_KEY).await?;
        Ok(moderation::stored_problems(value.as_ref(), workflow_id))
    }

    /// Every workflow stored in `moderation.workflows`, for the content type
    /// form's workflow select ([`moderation::all_stored`]).
    pub async fn list_moderation_workflows(&self) -> Result<Vec<ModerationWorkflow>> {
        let value = SiteConfig::get(&self.inner.pool, moderation::WORKFLOWS_KEY).await?;
        Ok(moderation::all_stored(value.as_ref()))
    }

    /// The resolved workflow of every moderated type, as `(type, workflow)`
    /// pairs: one read of the types and one of the variable, each workflow
    /// parsed once however many types share it. What the moderated list and
    /// the dashboard build from, so a request never reads per result type.
    pub async fn moderation_type_workflows(&self) -> Result<Vec<(String, ModerationWorkflow)>> {
        let types = crate::models::ItemType::list(&self.inner.pool).await?;
        let value = SiteConfig::get(&self.inner.pool, moderation::WORKFLOWS_KEY).await?;
        let mut by_id: std::collections::HashMap<String, ModerationWorkflow> =
            std::collections::HashMap::new();
        let mut pairs = Vec::new();
        for t in types
            .iter()
            .filter(|t| moderation::is_moderated(&t.type_name, &t.settings))
        {
            let id = moderation::workflow_of(&t.settings);
            let workflow = by_id
                .entry(id.clone())
                .or_insert_with(|| moderation::resolve(value.as_ref(), &id))
                .clone();
            pairs.push((t.type_name.clone(), workflow));
        }
        Ok(pairs)
    }

    /// The distinct workflows [`Self::moderation_type_workflows`] finds, by
    /// workflow id: what the moderated content list's filter and the
    /// dashboard's review panel draw their states from, so a site with more
    /// than one workflow in use sees every one of its non-published states.
    pub async fn moderation_workflows_in_use(&self) -> Result<Vec<ModerationWorkflow>> {
        let mut by_id: std::collections::BTreeMap<String, ModerationWorkflow> =
            std::collections::BTreeMap::new();
        for (_, workflow) in self.moderation_type_workflows().await? {
            by_id.entry(workflow.id.clone()).or_insert(workflow);
        }
        Ok(by_id.into_values().collect())
    }

    /// The moderation state of `item`: the state of its latest revision
    /// (`latest`, which may be ahead of the current one), read from its
    /// status when the revision has none.
    pub fn moderation_state_of(
        workflow: &ModerationWorkflow,
        item: &Item,
        latest: Option<&ItemRevision>,
    ) -> String {
        match latest {
            Some(r) if Some(r.id) != item.current_revision_id => {
                workflow.state_of(r.moderation_state.as_deref(), r.status)
            }
            Some(r) => workflow.state_of(r.moderation_state.as_deref(), item.status),
            None => workflow.state_of(None, item.status),
        }
    }

    /// The item's moderation state and the item as an editor works on it: the
    /// title and fields of a draft ahead of the published revision, over the
    /// item row. `None` for an item whose type is not moderated. One query
    /// more than a load, on the edit form only.
    /// In a stage (`stage`, for an item that is not the stage's own) the
    /// editor works on the stage's pending revision, not on a draft on Live.
    pub async fn load_for_moderation(
        &self,
        item: &Item,
        stage: Option<Uuid>,
    ) -> Result<Option<(String, Item)>> {
        Ok(self
            .load_for_moderation_with_workflow(item, stage)
            .await?
            .map(|(state, working, _)| (state, working)))
    }

    /// [`Self::load_for_moderation`] together with the workflow that read the
    /// state, so a form labels and offers targets from the same snapshot.
    pub async fn load_for_moderation_with_workflow(
        &self,
        item: &Item,
        stage: Option<Uuid>,
    ) -> Result<Option<(String, Item, ModerationWorkflow)>> {
        let Some(workflow) = self.moderation_workflow(&item.item_type).await else {
            return Ok(None);
        };
        let latest = match Self::revision_stage(item, stage, false) {
            Some(stage) => Item::pending_revision(&self.inner.pool, stage, item.id).await?,
            None => Item::latest_revision(&self.inner.pool, item.id).await?,
        };
        let state = match &latest {
            Some(_) => Self::moderation_state_of(&workflow, item, latest.as_ref()),
            // A stage that has not edited the item yet starts from the item
            // as it is, in the state its current revision records.
            None => {
                let recorded =
                    Item::revision_state(&self.inner.pool, item.current_revision_id).await?;
                workflow.state_of(recorded.as_deref(), item.status)
            }
        };
        let mut working = item.clone();
        if let Some(latest) = latest.filter(|r| Some(r.id) != item.current_revision_id) {
            working.title = latest.title;
            working.fields = latest.fields;
        }
        Ok(Some((state, working, workflow)))
    }

    /// The latest revision of `item` when it is a draft ahead of the published
    /// one, for a user who may view the item and holds edit access, `view
    /// latest version` or `view revisions`. `Ok(None)` when there is no such
    /// revision or the user may not read it.
    pub async fn latest_version(
        &self,
        item: &Item,
        user: &UserContext,
    ) -> Result<Option<ItemRevision>> {
        if !self.check_access(item, "view", user).await? {
            return Ok(None);
        }
        if !(user.can(moderation::VIEW_LATEST_VERSION)
            || self.may_read_revisions(item, user).await?)
        {
            return Ok(None);
        }
        Ok(Item::latest_revision(&self.inner.pool, item.id)
            .await?
            .filter(|r| Some(r.id) != item.current_revision_id))
    }

    /// What a save asks a workflow for: the state it names, else its status.
    fn moderation_request(state: Option<&str>, status: Option<i16>) -> moderation::Request<'_> {
        match (state, status) {
            (Some(state), _) => moderation::Request::State(state),
            (None, Some(status)) => moderation::Request::Status(status),
            (None, None) => moderation::Request::Unnamed,
        }
    }

    /// A content type's promote and sticky defaults for a new item, from its
    /// `promote_default` and `sticky_default` settings: off when unset, or
    /// when the type cannot be read.
    pub async fn publishing_defaults(&self, item_type: &str) -> (i16, i16) {
        let settings =
            match crate::models::ItemType::find_by_type(&self.inner.pool, item_type).await {
                Ok(Some(row)) => row.settings,
                Ok(None) => return (0, 0),
                Err(e) => {
                    warn!(error = %e, item_type, "reading the type's publishing defaults failed");
                    return (0, 0);
                }
            };
        let flag = |key: &str| {
            i16::from(
                settings
                    .get(key)
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false),
            )
        };
        (flag("promote_default"), flag("sticky_default"))
    }

    /// Refuse an address that is a kernel path (`/user/login` and the like,
    /// [`crate::services::reserved_path`]) before anything is written: the
    /// `invalid` refusal of `url_alias`.
    async fn refuse_reserved_address(
        &self,
        alias: &crate::content::item_alias::AliasWrite,
    ) -> Result<()> {
        let crate::content::item_alias::AliasWrite::Set(path) = alias else {
            return Ok(());
        };
        if crate::services::reserved_path::is_reserved_alias(&self.inner.pool, path).await? {
            return Err(crate::content::InvalidFieldValues(vec![
                crate::content::field_values::FieldValueError::coded(
                    crate::content::item_alias::FIELD,
                    "invalid",
                    format!("{path} is a kernel path and cannot be an address."),
                ),
            ])
            .into());
        }
        Ok(())
    }

    /// The address a new item is written at: the one asked for, or, when the
    /// create asks for none (or for none on the add form, which leaves the
    /// automatic one), its type's pathauto pattern expanded, which takes the
    /// next free suffix rather than refuse.
    async fn address_of_new(
        &self,
        input: &CreateItem,
        created: Option<i64>,
        alias: crate::content::item_alias::AliasWrite,
    ) -> Result<crate::content::item_alias::AliasWrite> {
        use crate::content::item_alias::AliasWrite;
        match alias {
            AliasWrite::Set(_) => {
                self.refuse_reserved_address(&alias).await?;
                Ok(alias)
            }
            AliasWrite::Auto(_) => Ok(alias),
            AliasWrite::Keep | AliasWrite::Retain | AliasWrite::Clear => {
                let Some(pattern) =
                    crate::services::pathauto::get_pattern(&self.inner.pool, &input.item_type)
                        .await?
                else {
                    return Ok(AliasWrite::Keep);
                };
                let created = created.unwrap_or_else(|| chrono::Utc::now().timestamp());
                Ok(crate::services::pathauto::base_alias_for(
                    &pattern,
                    &input.title,
                    &input.item_type,
                    created,
                )
                .map_or(AliasWrite::Keep, AliasWrite::Auto))
            }
        }
    }

    /// The address a Live update of `existing` with `input` is written at:
    /// `alias`, or, when it keeps the address and the item's type has a
    /// pathauto pattern that no address of the item follows yet (the base
    /// or a suffixed form, on any stage), the pattern expanded over the
    /// updated title and date, which takes the next free suffix rather than
    /// refuse. Decided before the save so the update writes it in its own
    /// transaction and its revision records it.
    async fn address_of_update(
        &self,
        existing: &Item,
        input: &UpdateItem,
        alias: &crate::content::item_alias::AliasWrite,
    ) -> Result<crate::content::item_alias::AliasWrite> {
        use crate::content::item_alias::AliasWrite;
        if *alias != AliasWrite::Keep {
            return Ok(alias.clone());
        }
        // A menu link has no page, so an address of its own would lead nowhere,
        // and a profile's page is its account's.
        if matches!(existing.kind, MENU_LINK_CODE | PROFILE_CODE) {
            return Ok(AliasWrite::Keep);
        }
        let Some(pattern) =
            crate::services::pathauto::get_pattern(&self.inner.pool, &existing.item_type).await?
        else {
            return Ok(AliasWrite::Keep);
        };
        let title = input.title.as_deref().unwrap_or(&existing.title);
        let created = input.created.unwrap_or(existing.created);
        let Some(base) = crate::services::pathauto::base_alias_for(
            &pattern,
            title,
            &existing.item_type,
            created,
        ) else {
            return Ok(AliasWrite::Keep);
        };
        let source = format!("/item/{}", existing.id);
        let suffixed = format!("{base}-");
        let follows = crate::models::UrlAlias::find_all_by_source(&self.inner.pool, &source)
            .await?
            .iter()
            .any(|a| a.alias == base || a.alias.starts_with(&suffixed));
        Ok(if follows {
            AliasWrite::Keep
        } else {
            AliasWrite::Auto(base)
        })
    }

    /// The cached copy of item `id`, counted as an item cache hit or miss.
    ///
    /// The cache is keyed by id alone and shared by every site, so a cached
    /// item of another site than the request's is no item at all here, as
    /// [`Item::find_by_id`] has it (hosted tenancy part 2).
    ///
    /// `None` is a miss; `Some(None)` is a hit on another site's item, which
    /// is settled here without a database read, so asking again and again
    /// for a known foreign id costs no more than a hit.
    fn cached_item(&self, id: Uuid) -> Option<Option<Item>> {
        self.inner
            .metrics
            .cache_lookup(CacheName::Item, self.inner.cache.get(&id))
            .map(|(item, tenant)| crate::tenant_scope::admits(tenant).then(|| (*item).clone()))
    }

    /// Load an item by ID.
    pub async fn load(&self, id: Uuid) -> Result<Option<Item>> {
        // Check cache first
        if let Some(cached) = self.cached_item(id) {
            if cached.is_some() {
                crate::edge_cache::tags::record_item(id);
            }
            return Ok(cached);
        }

        // Load from database, with its site, which the cache keeps.
        let Some((item, tenant)) = Item::find_by_id_with_tenant(&self.inner.pool, id).await? else {
            return Ok(None);
        };
        self.inner
            .cache
            .insert(id, (Arc::new(item.clone()), tenant));
        if !crate::tenant_scope::admits(tenant) {
            // Another site's item does not exist in this request's site.
            return Ok(None);
        }
        crate::edge_cache::tags::record_item(id);

        Ok(Some(item))
    }

    /// Load every item `ids` names, in the order of `ids`, a repeated id
    /// once: [`Self::load`] for a batch. The ones in the item cache cost no
    /// query and the rest load in one, which fills the cache, so a page
    /// pointing at many items pays one statement cold and none warm, however
    /// many it points at. An id naming no item, or another site's item, is
    /// left out. Access is the caller's to decide.
    pub async fn load_many(&self, ids: &[Uuid]) -> Result<Vec<Item>> {
        let mut seen: std::collections::HashSet<Uuid> = std::collections::HashSet::new();
        let unique: Vec<Uuid> = ids.iter().copied().filter(|id| seen.insert(*id)).collect();
        let mut found: HashMap<Uuid, Item> = HashMap::new();
        let mut missing = Vec::new();
        for id in &unique {
            match self.cached_item(*id) {
                Some(Some(item)) => {
                    found.insert(*id, item);
                }
                Some(None) => {}
                None => missing.push(*id),
            }
        }
        for (item, tenant) in Item::find_by_ids_with_tenant(&self.inner.pool, &missing).await? {
            self.inner
                .cache
                .insert(item.id, (Arc::new(item.clone()), tenant));
            if crate::tenant_scope::admits(tenant) {
                found.insert(item.id, item);
            }
        }
        Ok(unique
            .into_iter()
            .filter_map(|id| found.remove(&id))
            .inspect(|item| crate::edge_cache::tags::record_item(item.id))
            .collect())
    }

    /// Put `stage`'s pending revision of `item` (B441) over it: its title,
    /// fields and status, and when it was made as `changed`. The item keeps
    /// its id, its stage and its current revision id. One query, by the
    /// pointer's primary key; nothing when the stage has no pending
    /// revision of it.
    pub async fn overlay_pending(&self, item: &mut Item, stage: Uuid) -> Result<bool> {
        let row: Option<(String, i16, serde_json::Value, i64)> = sqlx::query_as(
            "SELECT r.title, r.status, r.fields, r.created FROM stage_item_revision p \
             JOIN item_revision r ON r.id = p.revision_id \
             WHERE p.stage_id = $1 AND p.item_id = $2",
        )
        .bind(stage)
        .bind(item.id)
        .fetch_optional(&self.inner.pool)
        .await
        .context("failed to read the stage's pending revision")?;
        let Some((title, status, fields, created)) = row else {
            return Ok(false);
        };
        item.title = title;
        item.status = status;
        item.fields = fields;
        item.changed = created;
        Ok(true)
    }

    /// Put each stage's pending revision over the items of `items` it has
    /// one of: the title, fields and status, as [`Self::overlay_pending`]
    /// does for one, in one query for the page.
    pub async fn overlay_pending_page(&self, items: &mut [Item], stage: Uuid) -> Result<()> {
        if stage == LIVE_STAGE_ID || items.is_empty() {
            return Ok(());
        }
        let ids: Vec<Uuid> = items.iter().map(|i| i.id).collect();
        let rows: Vec<(Uuid, String, i16, serde_json::Value, i64)> = sqlx::query_as(
            "SELECT p.item_id, r.title, r.status, r.fields, r.created FROM stage_item_revision p \
             JOIN item_revision r ON r.id = p.revision_id \
             WHERE p.stage_id = $1 AND p.item_id = ANY($2)",
        )
        .bind(stage)
        .bind(&ids)
        .fetch_all(&self.inner.pool)
        .await
        .context("failed to read the stage's pending revisions")?;
        let mut by_id: HashMap<Uuid, (String, i16, serde_json::Value, i64)> = rows
            .into_iter()
            .map(|(id, title, status, fields, created)| (id, (title, status, fields, created)))
            .collect();
        for item in items.iter_mut() {
            if let Some((title, status, fields, created)) = by_id.remove(&item.id) {
                item.title = title;
                item.status = status;
                item.fields = fields;
                item.changed = created;
            }
        }
        Ok(())
    }

    /// Load an item as it reads in `stage`: [`Self::load`], then the
    /// stage's pending revision of it over it (B441). `None`, Live, or the
    /// item's own stage is [`Self::load`] alone, with no query more: a Live
    /// read never pays for stages.
    ///
    /// A menu link item is not found here: it has no page and no screen of
    /// its own ([`Self::load_shown`]).
    pub async fn load_in_stage(&self, id: Uuid, stage: Option<Uuid>) -> Result<Option<Item>> {
        match self.load_shown(id).await? {
            Some(item) => self.as_in_stage(item, stage).await.map(Some),
            None => Ok(None),
        }
    }

    /// [`Self::load_in_stage`] for something that only shows the item, or says
    /// where it is shown: a profile is found too, which no screen of items
    /// changes.
    pub async fn load_to_view(&self, id: Uuid, stage: Option<Uuid>) -> Result<Option<Item>> {
        let item = self.load(id).await?;
        let shown = item.filter(|i| {
            !matches!(
                i.kind,
                MENU_LINK_CODE | crate::content::kind::TRANSLATION_CODE
            )
        });
        match shown {
            Some(item) => self.as_in_stage(item, stage).await.map(Some),
            None => Ok(None),
        }
    }

    /// `item` with `stage`'s pending revision of it over it, when there is one.
    async fn as_in_stage(&self, mut item: Item, stage: Option<Uuid>) -> Result<Item> {
        if let Some(stage) = Self::revision_stage(&item, stage, false) {
            self.overlay_pending(&mut item, stage).await?;
        }
        Ok(item)
    }

    /// Load an item for a write that changes any item it is given the id of, but
    /// a translation: that is written as one, with its original held
    /// ([`Self::translate`], [`Self::withdraw_translation`]), so here it is not
    /// found, for an administrator and a plugin too.
    async fn load_ordinary(&self, id: Uuid) -> Result<Option<Item>> {
        let item = self.load(id).await?;
        Ok(item.filter(|i| i.kind != crate::content::kind::TRANSLATION_CODE))
    }

    /// The item and the language translation `id` is of, for `user` who may view
    /// both; `None` for anything else, whatever it is.
    ///
    /// # Errors
    ///
    /// A failed read or access check.
    pub async fn translation_shown_at(
        &self,
        id: Uuid,
        user: &UserContext,
    ) -> Result<Option<(Item, String)>> {
        let translation = self.load(id).await?;
        let Some(translation) =
            translation.filter(|i| i.kind == crate::content::kind::TRANSLATION_CODE)
        else {
            return Ok(None);
        };
        let Some(original) = self.original_of(id).await? else {
            return Ok(None);
        };
        let shown = self.check_access(&translation, "view", user).await?
            && self.check_access(&original, "view", user).await?;
        Ok(shown.then_some((original, translation.language)))
    }

    /// Load an item for something that shows or changes any item it is given
    /// the id of: a page, the item form, the content screens, a tool.
    ///
    /// None of them knows what a menu link is, and none may offer one to an
    /// editor before the checks named in [`super::menu_link_kind`] exist, so a
    /// link item is not found here, for an administrator too. Nor is a
    /// translation, whose words are shown and changed with its original, nor a
    /// profile, which is shown at `/user/{id}` and changed with the account.
    pub async fn load_shown(&self, id: Uuid) -> Result<Option<Item>> {
        let item = self.load(id).await?;
        Ok(item.filter(|item| crate::content::kind::shown_alone(item.kind)))
    }

    /// Load the item a form of `user`'s is of: any [`Self::load_shown`] finds, and their
    /// own profile, which `/user/profile` holds. Whether they may edit it is the
    /// caller's to ask.
    pub(crate) async fn load_on_a_form(
        &self,
        id: Uuid,
        user: &UserContext,
    ) -> Result<Option<Item>> {
        let item = self.load(id).await?;
        Ok(item.filter(|item| {
            crate::content::kind::shown_alone(item.kind) || super::profile_kind::is_own(item, user)
        }))
    }

    /// Load an item for something that shows or changes its translations: any
    /// item of a kind that is translated.
    ///
    /// A menu link is found here, unlike in [`Self::load_shown`]: a translation
    /// holds its words and never its place, so it needs none of the checks named
    /// in [`super::menu_link_kind`].
    pub async fn load_original(&self, id: Uuid) -> Result<Option<Item>> {
        let item = self.load(id).await?;
        Ok(item.filter(|item| crate::content::kind::translatable(item.kind)))
    }

    /// Load an item by ID with stage hierarchy overlay.
    ///
    /// Tries to find the item in the nearest stage in the ancestry chain.
    /// For example, with `stage_ids = ["review", "draft", "live"]`, returns
    /// the first match found when checking stage_id = review, then draft, then live.
    ///
    /// Falls back to `load()` if the item exists but isn't in any of the given stages
    /// (e.g., it was loaded by a direct UUID link).
    ///
    /// The first stage's pending revision of the item, when it has one, is
    /// put over a Live item (B441, [`Self::overlay_pending`]): an item has
    /// one row whatever stage edits it, and a stage's version of a Live item
    /// is a revision of it. The cache holds the item row only.
    pub async fn load_with_overlay(&self, id: Uuid, stage_ids: &[Uuid]) -> Result<Option<Item>> {
        let mut item = self.load_with_overlay_row(id, stage_ids).await?;
        if let (Some(item), Some(stage)) = (item.as_mut(), stage_ids.first())
            && Self::revision_stage(item, Some(*stage), false).is_some()
        {
            self.overlay_pending(item, *stage).await?;
        }
        Ok(item)
    }

    /// The item row [`Self::load_with_overlay`] starts from.
    async fn load_with_overlay_row(&self, id: Uuid, stage_ids: &[Uuid]) -> Result<Option<Item>> {
        // Check cache first (cache is stage-agnostic — items have single stage_id)
        match self.cached_item(id) {
            // Another site's item: nothing to read.
            Some(None) => return Ok(None),
            // Verify the item's stage is in our overlay list
            Some(Some(item)) if stage_ids.contains(&item.stage_id) => {
                crate::edge_cache::tags::record_item(id);
                return Ok(Some(item));
            }
            _ => {}
        }

        // Load from database — the item has a single stage_id
        let Some((item, tenant)) = Item::find_by_id_with_tenant(&self.inner.pool, id).await? else {
            return Ok(None);
        };

        // Only return if the item is in one of the visible stages, and of
        // this request's site.
        if stage_ids.contains(&item.stage_id) {
            self.inner
                .cache
                .insert(id, (Arc::new(item.clone()), tenant));
            if crate::tenant_scope::admits(tenant) {
                crate::edge_cache::tags::record_item(id);
                return Ok(Some(item));
            }
        }

        Ok(None)
    }

    /// Load a translation for an item in a specific language.
    ///
    /// Returns `None` if no translation exists for the given language.
    pub async fn load_translation(
        &self,
        item_id: Uuid,
        language: &str,
    ) -> Result<Option<ItemTranslation>> {
        sqlx::query_as::<_, ItemTranslation>(
            "SELECT host_id AS item_id, language, title, fields, created, changed FROM item \
             WHERE host_id = $1 AND language = $2 AND kind = 8 AND status = 1",
        )
        .bind(item_id)
        .bind(language)
        .fetch_optional(&self.inner.pool)
        .await
        .context("failed to load item translation")
    }

    /// The definition of `item_type`, loaded when it is not yet: `None` for no
    /// such type, or from a service built without the registry.
    ///
    /// # Errors
    ///
    /// The statement's failure.
    pub(super) async fn definition_of(
        &self,
        item_type: &str,
    ) -> Result<Option<trovato_sdk::types::ContentTypeDefinition>> {
        match self.inner.content_types.get() {
            Some(types) => types.get_or_load(item_type).await,
            None => Ok(None),
        }
    }

    /// The fields of `item_type`, from the loaded types: what a translation of
    /// one of its items is laid over it by. None from a service built without
    /// the registry.
    pub(crate) fn field_definitions(
        &self,
        item_type: &str,
    ) -> Vec<trovato_sdk::types::FieldDefinition> {
        self.inner
            .content_types
            .get()
            .map(|types| types.cached_fields(item_type))
            .unwrap_or_default()
    }

    /// The one place a translation is written or taken away, on the caller's
    /// connection, so that it can be part of a transaction: every screen, host
    /// function, import, copy and generator ends here, and
    /// `translation_guard_test` refuses a second writer.
    ///
    /// Refused, as a [`TranslationRefused`] error, is what nobody may store,
    /// whoever asks ([`translation::refusal`]); of words that are copied from a
    /// stored translation, only the item they are for is asked about. Who may
    /// write, and which fields, is decided before this
    /// ([`Self::store_translation`]). The links of the words are judged here as
    /// an item's are, but for one the stored translation has, or the item
    /// itself, and for copied words.
    /// `unseen` is what the writer may not view: a media item is refused as an id
    /// that names nothing, and when a field of the original changed since the
    /// words were made, they are still made from the version they were, so that
    /// whoever may view it is still told.
    ///
    /// The words are an item of kind `translation` on the item, on its stage and
    /// site, one for each language, and each write that changes them makes a
    /// version of it, by `write.author`, that says which version of the item the
    /// words were made from. What is stored of the fields is
    /// [`translation::compose`]'s to say: replaced rather than merged, since a
    /// save that merged would leave a field behind at whatever a previous one
    /// set it to, with nothing on the form to say so. A write of what is there
    /// already makes no version, but for a translator's who saw that the original
    /// changed ([`Source::Shown`]). A removal makes one that is not published.
    ///
    /// `conn` is in a transaction. The item is held first (a profile after its
    /// account), so that writes of its translations wait for each other, whichever
    /// comes first, and it is not deleted or moved meanwhile; its translation after
    /// it (`stage::hosted`).
    ///
    /// Whether readers get the words is decided here, under the locks, by
    /// [`translation_drafts::decide`]: on a moderated type by the workflow of the
    /// item's type. A save goes on from the latest version, so from a draft that
    /// waits. A draft beside published words is a version and nothing else: the
    /// row, the references, the search index and the plugins keep to what
    /// readers have. A write that says what is on the site, a removal or an
    /// import, leaves a draft waiting on top of it, by writing it again.
    ///
    /// Tells nobody: once the write is committed, the caller drops the menus
    /// and fires `tap_item_update` ([`Self::translation_written`],
    /// [`Self::translation_imported`]).
    pub(crate) async fn write_translation(
        conn: &mut sqlx::PgConnection,
        write: &TranslationWrite<'_>,
        unseen: &Unseen,
    ) -> Result<TranslationWritten> {
        /// The item, as far as its translations need it.
        #[derive(sqlx::FromRow)]
        struct Held {
            #[sqlx(flatten)]
            original: translation::Original,
            #[sqlx(rename = "type")]
            item_type: String,
            title: String,
            fields: serde_json::Value,
            current_revision_id: Option<Uuid>,
        }
        let hold = |profiles: bool| {
            sqlx::query_as::<_, Held>(
                "SELECT language, kind, type, title, fields, current_revision_id FROM item \
                 WHERE id = $1 AND (kind <> 4 OR $2) FOR NO KEY UPDATE",
            )
            .bind(write.item_id)
            .bind(profiles)
        };
        let mut held = hold(false)
            .fetch_optional(&mut *conn)
            .await
            .context("failed to hold the translated item")?;
        if held.is_none() {
            // Of a profile, its account and the writer's first, as a save of one does.
            let account: Option<Uuid> =
                sqlx::query_scalar("SELECT author_id FROM item WHERE id = $1 AND kind = 4")
                    .bind(write.item_id)
                    .fetch_optional(&mut *conn)
                    .await
                    .context("failed to read whose profile is translated")?;
            if let Some(account) = account {
                super::profile_kind::hold_accounts(
                    conn,
                    &[account, write.author.unwrap_or(account)],
                )
                .await?;
                held = hold(true)
                    .fetch_optional(&mut *conn)
                    .await
                    .context("failed to hold the translated profile")?;
            }
        }
        let stored =
            translation_drafts::read_in_work(conn, write.item_id, write.language, true).await?;
        let nothing = TranslationWritten {
            made: false,
            translation: None,
            changed: false,
            draft: false,
            links: Vec::new(),
            left_out: Vec::new(),
        };
        let mut past = None;
        let mut left_out = Vec::new();
        let (title, sent, machine_draft) = match write.change {
            TranslationChange::Save {
                title,
                fields,
                machine_draft,
            } => (title, fields, machine_draft),
            TranslationChange::Past {
                title,
                fields,
                status,
            } => {
                past = Some(status);
                (title, fields, Some(false))
            }
            TranslationChange::Remove => match &stored {
                Some(s) if s.is_published() => (s.row.title.as_str(), &s.row.fields, None),
                _ => return Ok(nothing),
            },
        };
        let removes = matches!(write.change, TranslationChange::Remove);
        Self::refuse_translation(conn, write, held.as_ref().map(|h| &h.original)).await?;
        let Some(held) = held else {
            return Ok(nothing);
        };
        if let (Some(record), Some(stored)) = (write.record, &stored)
            && stored.id != record.id
        {
            anyhow::bail!(
                "item {} already has a translation into '{}', with the id {}: an item has one in \
                 each language, so a record of it names that id",
                write.item_id,
                write.language,
                stored.id
            );
        }
        let definitions =
            file_refs::load_item_field_definitions(conn, write.item_id, &held.item_type).await?;
        // A menu link has no state, as in its own saves, and neither has an old
        // version from another site: it is read by its status.
        let workflow = if held.original.kind == MENU_LINK_CODE || past.is_some() {
            None
        } else {
            Self::load_workflow(conn, &held.item_type).await?
        };
        let waiting = stored.as_ref().and_then(|s| s.waiting.as_ref());
        // What says what is on the site is about the row; a save goes on from
        // the latest words.
        let of_the_row = past.is_none() && (removes || matches!(write.asked, Asked::Record(..)));
        let before = stored
            .as_ref()
            .map(|s| if of_the_row { &s.row } else { s.latest() });
        write.seen.check(stored.as_ref(), workflow.as_ref())?;
        let composed = (!removes).then(|| {
            // An old version is what it was: it takes nothing over.
            let from = before.filter(|_| past.is_none()).map(|b| &b.fields);
            translation::compose(&definitions, &held.fields, from, sent)
        });
        // As a config import of an item: on a moderated type the draft's own
        // state may have no way to what the record says.
        if of_the_row
            && matches!(write.asked, Asked::Record(..))
            && let (Some(workflow), Some(draft)) = (&workflow, waiting)
        {
            anyhow::bail!(
                "the {} translation of item {} has a draft waiting beside its published words, in \
                 the state '{}': publish it, or save the published words again, before changing \
                 the translation here",
                write.language,
                write.item_id,
                translation_drafts::state_of(workflow, draft)
            );
        }
        let decided = match past {
            // A version beside the row, as a draft is.
            Some(status) => translation_drafts::Decided {
                status,
                state: None,
                forward: true,
            },
            None => {
                translation_drafts::decide(workflow.as_ref(), stored.as_ref(), write.asked, removes)
                    .map_err(WriteDenied::from)?
            }
        };
        let mut fields = if let Some(composed) = composed {
            if past.is_some() {
                left_out = composed.left_out;
            } else if !composed.left_out.is_empty() {
                if write.record.is_some() {
                    return Err(translation::not_translated(
                        &definitions,
                        &composed.left_out,
                    ));
                }
                info!(
                    item_id = %write.item_id, language = write.language, fields = ?composed.left_out,
                    "a translation was saved without the values of fields that are the same in every language"
                );
            }
            composed.fields
        } else {
            sent.clone()
        };
        let mut links = Vec::new();
        if !removes && !write.is_copy() {
            // A first translation starts from the item's own values.
            let was = before.map_or(&held.fields, |b| &b.fields);
            // A tile item's translated values are drawn as its own are, so they
            // are held to the same constraints and tile value checks (BG15 part
            // 13): a gather count past its bound, a text format that is not
            // there. What was sent is judged, not only what is stored of it: a
            // bad value of a field that is the same in every language is refused.
            if held.original.kind == crate::content::kind::TILE_CODE {
                let mut errors: Vec<_> = definitions
                    .iter()
                    .flat_map(|d| super::constraints::check(d, Some(was), sent))
                    .collect();
                errors.extend(crate::content::tile_kind::check_values(
                    &definitions,
                    sent,
                    Some(was),
                ));
                if !errors.is_empty() {
                    return Err(super::InvalidFieldValues(errors).into());
                }
            }
            // What a record names is looked up once every record is stored.
            let later: HashSet<Uuid> = if write.record.is_some() {
                super::field_values::link_targets(&fields, &definitions, Some(was))
                    .into_iter()
                    .map(|target| target.item)
                    .collect()
            } else {
                HashSet::new()
            };
            links = super::field_values::check_links(
                conn,
                &mut fields,
                &definitions,
                Some(was),
                &later,
                &unseen.media,
            )
            .await?;
            let refused = translation::refused_values(&definitions, was, &fields);
            if !refused.is_empty() {
                return Err(super::InvalidFieldValues(refused).into());
            }
        }
        // Copied words too: the type may have changed since they were stored.
        if !removes && held.original.kind == PROFILE_CODE {
            let was = before.map_or(&held.fields, |b| &b.fields);
            super::profile_kind::refuse_a_link_elsewhere(&definitions, Some(was), &fields)?;
        }
        let now = write.at.unwrap_or_else(|| chrono::Utc::now().timestamp());
        let row = |created, changed| ItemTranslation {
            item_id: write.item_id,
            language: write.language.to_string(),
            title: title.to_string(),
            fields: fields.clone(),
            created,
            changed,
        };
        let same_words = before.is_some_and(|b| b.title == title && b.fields == fields);
        // Other words from a record are not the ones a machine drafted.
        let ai_generated = machine_draft.unwrap_or_else(|| {
            before.is_some_and(|b| b.ai_generated) && (write.record.is_none() || same_words)
        });
        // A record that got here says something else than what is there, if only a
        // date, and says it in a version.
        let words_stay = same_words
            && write.record.is_none()
            && before.is_some_and(|b| decided.is_state_of(b, workflow.as_ref()));
        let shown = match write.source {
            Source::Shown(shown) => Some(shown),
            Source::Current | Source::Version { .. } => None,
        };
        // A change its writer may not view is one they say nothing of.
        let untold = match before {
            Some(b) if !removes && !matches!(write.source, Source::Version { .. }) => {
                Self::changed_unseen(
                    conn,
                    write.item_id,
                    (b.source, shown),
                    &held.fields,
                    &definitions,
                    &unseen.fields,
                )
                .await?
            }
            _ => false,
        };
        let still_fits = match (before, write.source) {
            // The one on the screen is still the current one: what the words are
            // said to fit is what they are over.
            (Some(b), Source::Shown(shown))
                if words_stay
                    && !untold
                    && b.ai_generated == ai_generated
                    && held.current_revision_id == Some(shown) =>
            {
                b.source != Some(shown)
                    && Self::original_changed(
                        conn,
                        write.item_id,
                        b.source,
                        (&held.title, &held.fields),
                        &definitions,
                    )
                    .await?
            }
            _ => false,
        };
        if let (Some(stored), Some(b)) = (&stored, before)
            && words_stay
            && b.ai_generated == ai_generated
            && !still_fits
        {
            return Ok(TranslationWritten {
                made: false,
                translation: Some(row(stored.created, stored.changed)),
                changed: false,
                draft: decided.status != 1,
                links,
                left_out,
            });
        }
        // Words that still fit are as old as they were.
        let now = match &stored {
            Some(stored) if still_fits => stored.changed,
            _ => now,
        };

        let id = stored.as_ref().map_or_else(Uuid::now_v7, |s| s.id);
        if let (Some(_), None, Some(stored)) = (write.record, past, &stored)
            && now < stored.changed
        {
            anyhow::bail!(
                "translation {id} was last changed at {}, and the record's changed ({now}) is \
                 earlier: a change cannot be dated before the current version",
                stored.changed
            );
        }
        let id = write.record.map_or(id, |r| r.id);
        let created = match write.record {
            Some(record) => record.created,
            None => stored.as_ref().map_or(now, |s| s.created),
        };
        let said = write.record.and_then(|r| r.log);
        let log = match write.source {
            _ if past.is_some() || said.is_some() => said.map(str::to_string),
            _ if removes => Some("Removed from the site".to_string()),
            Source::Version { version, .. } => Some(format!("Reverted to revision {version}")),
            _ if still_fits => Some("Checked against the original".to_string()),
            _ if before.is_some() => Some("Saved".to_string()),
            _ => Some("First saved".to_string()),
        };
        // What the version says it was made from, and whether that is taken as it
        // is: words that are taken off the site are the words they were.
        let (source, exactly) = match write.source {
            _ if removes || untold => (before.and_then(|b| b.source), true),
            // Not said of an old version is not known.
            Source::Current if past.is_some() => (None, true),
            // A record of other dates does not say that the words still fit.
            Source::Current if write.record.is_some() && same_words => {
                (before.and_then(|b| b.source), true)
            }
            Source::Current => (None, false),
            Source::Shown(shown) => (Some(shown), false),
            Source::Version { source, .. } => (source, true),
        };
        let given = write.record.and_then(|r| r.version);
        let version = given.unwrap_or_else(Uuid::now_v7);
        let at = match (write.record, &stored) {
            _ if past.is_some() => {
                translation_drafts::refuse_past(stored.as_ref(), version, now)?;
                now
            }
            (Some(_), Some(stored)) => stored.date_after(version, now),
            (Some(_), None) => now,
            (None, stored) => {
                let at = chrono::Utc::now().timestamp();
                stored.as_ref().map_or(at, |s| s.date_after(version, at))
            }
        };
        if given.is_some() && Self::has_version(conn, version).await? {
            anyhow::bail!(
                "revision {version} is already stored; a changed translation needs a new \
                 revision_id, or none"
            );
        }
        // One statement: the item names its version, and the version its item.
        // `$1` is there already, or is made; its place is its original's, read
        // while that is held.
        let written = sqlx::query(
            "WITH original AS ( \
                 SELECT o.*, COALESCE($10, (SELECT u.id FROM users u WHERE u.tenant_id = o.tenant_id \
                                            AND u.service_kind = 'system'), o.author_id) AS writer \
                 FROM item o WHERE o.id = $3), \
             made AS ( \
                 INSERT INTO item (id, current_revision_id, type, title, author_id, status, created, \
                                   changed, promote, sticky, fields, stage_id, language, \
                                   item_group_id, tenant_id, host_id) \
                 SELECT $1, $2, $11, $5, COALESCE($19, o.writer), $7, $20, $8, 0, 0, $6, \
                        o.stage_id, $4, $1, o.tenant_id, o.id \
                 FROM original o WHERE NOT $9), \
             saved AS ( \
                 UPDATE item SET current_revision_id = $2, title = $5, fields = $6, status = $7, \
                        changed = $8, created = $20, author_id = COALESCE($19, author_id) \
                 WHERE $9 AND NOT $18 AND id = $1) \
             INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, log, \
                                        tenant_id, retention_days, ai_generated, source_revision_id, \
                                        moderation_state) \
             SELECT $2, $1, o.writer, $5, $7, $6, $12, $13, o.tenant_id, \
                    CASE WHEN $21 THEN NULL ELSE o.retention_days END, $14, \
                    CASE WHEN $16 THEN $15 \
                         ELSE COALESCE((SELECT v.id FROM item_revision v \
                                        WHERE v.id = $15 AND v.item_id = o.id), \
                                       o.current_revision_id) END, $17 \
             FROM original o",
        )
        .bind(id)
        .bind(version)
        .bind(write.item_id)
        .bind(write.language)
        .bind(title)
        .bind(&fields)
        .bind(decided.status)
        .bind(now)
        .bind(before.is_some())
        .bind(write.author)
        .bind(crate::content::kind::TRANSLATION_KIND)
        .bind(at)
        .bind(log)
        .bind(ai_generated)
        .bind(source)
        .bind(exactly)
        .bind(&decided.state)
        .bind(decided.forward)
        .bind(write.record.map(|r| r.owner))
        .bind(created)
        .bind(past.is_some())
        .execute(&mut *conn)
        .await
        .context("failed to save item translation")?;
        if written.rows_affected() != 1 {
            anyhow::bail!("the translation of item {} was not stored", write.item_id);
        }

        if past.is_some() {
            // The files and items it names are not the translation's, as an item's
            // past version's are not the item's.
            return Ok(TranslationWritten {
                made: true,
                left_out,
                ..nothing
            });
        }

        if of_the_row && let Some(draft) = waiting.and_then(|w| w.version) {
            // An id that a file gives can sort after any made here.
            let at = at + i64::from(given.is_some());
            Item::keep_waiting(conn, draft, at).await?;
        }
        // The files and items the words name, by the original's fields.
        let named = |fields| super::references::Held::of(fields, &definitions);
        let adopts = !named(&fields).is_empty();
        if adopts {
            // Those of a draft beside published words too, or the cleanup of unused
            // uploads takes them. The media item made for a file opens it to
            // nobody: a reference does, and those are the row's.
            let refs = file_refs::extract_file_references(&fields, &definitions);
            let row = super::item_write::ItemRow {
                id,
                item_type: &held.item_type,
                fields: &fields,
                menu: None,
            };
            super::media::adopt_files(conn, row, &refs.ids, &refs.uris, None, None).await?;
        }
        if decided.forward {
            return Ok(TranslationWritten {
                made: true,
                translation: Some(row(created, now)),
                changed: false,
                draft: true,
                links,
                left_out,
            });
        }

        if adopts
            || stored
                .as_ref()
                .is_some_and(|s| !named(&s.row.fields).is_empty())
        {
            super::references::rewrite(conn, &[id], false).await?;
        }
        Self::queue_translated_page(conn, write.item_id).await?;

        // Words nobody read, and nobody reads now, changed nothing on the site.
        let changed = match &stored {
            Some(s) if s.is_published() => {
                decided.status != 1 || s.row.title != title || s.row.fields != fields
            }
            _ => decided.status == 1,
        };
        Ok(TranslationWritten {
            made: true,
            changed,
            draft: !changed && decided.status != 1,
            translation: (!removes).then(|| row(created, now)),
            links,
            left_out,
        })
    }

    /// Whether the version `id` is stored, of any item.
    async fn has_version(conn: &mut sqlx::PgConnection, id: Uuid) -> Result<bool> {
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM item_revision WHERE id = $1)")
            .bind(id)
            .fetch_one(conn)
            .await
            .context("failed to look up a version")
    }

    /// Queue the page of item `id` for the static search index: it holds the words
    /// of every language, and is the original's.
    pub(super) async fn queue_translated_page(
        conn: &mut sqlx::PgConnection,
        id: Uuid,
    ) -> Result<()> {
        sqlx::query(
            "SELECT search_index_queue_put(id, language, 1::smallint, 'item') FROM item \
             WHERE id = $1 AND kind = 0 AND status = 1 AND stage_id = $2",
        )
        .bind(id)
        .bind(LIVE_STAGE_ID)
        .execute(conn)
        .await
        .context("failed to queue the translated item for the search index")?;
        Ok(())
    }

    /// Whether what a translator translates of item `id` differs between `source`,
    /// the version of it a translation says it was made from, and the item `now`,
    /// its title and fields. Words that do not say what they were made from, or
    /// whose version is gone, have not been compared with any.
    pub(crate) async fn original_changed(
        conn: &mut sqlx::PgConnection,
        id: Uuid,
        source: Option<Uuid>,
        now: (&str, &serde_json::Value),
        definitions: &[trovato_sdk::types::FieldDefinition],
    ) -> Result<bool> {
        let then: Option<(String, serde_json::Value)> = sqlx::query_as(
            "SELECT title, fields FROM item_revision WHERE id = $1 AND item_id = $2",
        )
        .bind(source)
        .bind(id)
        .fetch_optional(conn)
        .await
        .context("failed to read what the translation was made from")?;
        Ok(then.is_none_or(|(title, fields)| {
            title != now.0 || !translation::changed_words(definitions, &fields, now.1).is_empty()
        }))
    }

    /// Whether a translated field of item `id` that is one of `unseen` differs
    /// between `source`, the version a translation was made from, and the one
    /// its writer was `shown`, or else the item's fields `now`. What the words
    /// were made from can be unknown or gone, and then so is this.
    async fn changed_unseen(
        conn: &mut sqlx::PgConnection,
        id: Uuid,
        (source, shown): (Option<Uuid>, Option<Uuid>),
        now: &serde_json::Value,
        definitions: &[trovato_sdk::types::FieldDefinition],
        unseen: &HashSet<String>,
    ) -> Result<bool> {
        let Some(source) = source.filter(|s| !unseen.is_empty() && Some(*s) != shown) else {
            return Ok(false);
        };
        let ids: Vec<Uuid> = [Some(source), shown].into_iter().flatten().collect();
        let mut versions: HashMap<Uuid, serde_json::Value> = sqlx::query_as(
            "SELECT id, fields FROM item_revision WHERE id = ANY($1) AND item_id = $2",
        )
        .bind(ids)
        .bind(id)
        .fetch_all(conn)
        .await
        .context("failed to read what the translation was made from")?
        .into_iter()
        .collect();
        let Some(then) = versions.remove(&source) else {
            return Ok(false);
        };
        let shown = shown.and_then(|shown| versions.remove(&shown));
        let changed = translation::changed_words(definitions, &then, shown.as_ref().unwrap_or(now));
        Ok(changed.iter().any(|name| unseen.contains(name)))
    }

    /// Refuse a save of `write` that nobody may make ([`translation::refusal`]);
    /// `original` is the item, as the caller read it.
    async fn refuse_translation(
        conn: &mut sqlx::PgConnection,
        write: &TranslationWrite<'_>,
        original: Option<&translation::Original>,
    ) -> Result<()> {
        let (TranslationChange::Save { title, fields, .. }
        | TranslationChange::Past { title, fields, .. }) = write.change
        else {
            return Ok(());
        };
        let known: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM language WHERE id = $1)")
                .bind(write.language)
                .fetch_one(conn)
                .await
                .context("failed to look up the translation's language")?;
        match translation::refusal(original, known, write.language, title, fields) {
            // What a clone copies is stored, so only the database's own rules
            // are left to break: an empty title is one it takes.
            Some(TranslationRefused::Title | TranslationRefused::Fields) if write.is_copy() => {
                Ok(())
            }
            Some(refused) => Err(refused.into()),
            None => Ok(()),
        }
    }

    /// Write a translation as `user` ([`Self::write_translation`]): the fields
    /// this user may not edit and the page builder layouts are decided first.
    /// Whether `user` may translate the item at all is the caller's to decide.
    /// The words as they are stored now, and what was made of them.
    pub(super) async fn store_translation(
        &self,
        write: TranslationWrite<'_>,
        user: &UserContext,
    ) -> Result<(ItemTranslation, TranslationWritten)> {
        // Before a tap is asked about the fields.
        let mut conn = self.inner.pool.acquire().await?;
        let original: Option<translation::Original> =
            sqlx::query_as("SELECT language, kind FROM item WHERE id = $1")
                .bind(write.item_id)
                .fetch_optional(&mut *conn)
                .await
                .context("failed to read the translated item")?;
        Self::refuse_translation(&mut conn, &write, original.as_ref()).await?;
        drop(conn);

        // A translation writes field values, so field-level edit access applies
        // to it like to any other write ([`Self::gate_field_writes`] has the
        // rules), keyed on the item's type.
        let mut gated = None;
        let mut unseen = Unseen::default();
        if let TranslationChange::Save { fields, .. } = write.change {
            let Some(item) = self.load(write.item_id).await? else {
                return Err(TranslationRefused::NoItem.into());
            };
            // Another site's menu or tile, or a caller that did not ask first.
            if (item.kind == MENU_LINK_CODE || item.kind == crate::content::kind::TILE_CODE)
                && !self.check_access(&item, "edit", user).await?
            {
                return Err(TranslationRefused::Denied.into());
            }
            let mut conn = self.inner.pool.acquire().await?;
            let definitions =
                file_refs::load_item_field_definitions(&mut conn, item.id, &item.item_type).await?;
            // A draft's words and removed ones too: a field this user may not
            // edit keeps its own.
            let stored =
                translation_drafts::read_in_work(&mut conn, item.id, write.language, false)
                    .await?
                    .map(|words| words.latest().fields.clone());
            drop(conn);
            if stored.is_some() {
                unseen.fields = self.unseen_words(&item, &definitions, user).await;
            }
            // Links whole on both sides, so that a field is one name.
            let whole = |words| translation::whole_words(words, &item.fields, &definitions);
            let (words, kept) = (fields, stored);
            let stored = kept.as_ref().map(whole);
            let fields = &whole_sent(words, &item.fields, &definitions);
            let block = self.field_access_block(item.id, user).await;
            gated = self
                .gate_field_writes_for(
                    user,
                    &item.item_type,
                    Some(fields),
                    stored.as_ref(),
                    block.as_ref(),
                )
                .await?;
            if let (Source::Version { .. }, Some(kept), Some(gated)) =
                (write.source, &kept, gated.as_mut())
            {
                let names: Vec<String> = definitions.iter().map(|d| d.field_name.clone()).collect();
                let may: HashSet<String> = self
                    .accessible_fields_of(user, &item, &names, "edit")
                    .await
                    .into_iter()
                    .collect();
                let refused = translation::bring_back_titles(
                    &definitions,
                    &item.fields,
                    (words, kept),
                    |name| may.contains(name),
                    gated,
                );
                if !refused.is_empty() {
                    return Err(WriteDenied::Fields(refused).into());
                }
            }
            // A first translation starts from the item's own layout, so
            // carrying it over unchanged is not a change to it.
            self.validate_page_builder_fields(
                &item.item_type,
                gated.as_mut(),
                stored.as_ref(),
                Some(&item.fields),
                user,
            )
            .await?;
            if !write.is_copy() {
                let saved = gated.as_ref().unwrap_or(fields);
                unseen.media = self
                    .unseen_new_media(
                        saved,
                        &definitions,
                        stored.as_ref().or(Some(&item.fields)),
                        user,
                    )
                    .await?;
                // What the words come to name is asked as of an item's: a file
                // the item or the translation names already is not.
                let named = |fields| file_refs::extract_file_references(fields, &definitions);
                let mut had = named(&item.fields);
                if let Some(stored) = &stored {
                    let own = named(stored);
                    had.ids.extend(own.ids);
                    had.uris.extend(own.uris);
                }
                self.authorize_new_file_references(Some((item.id, &had)), &named(saved), user)
                    .await?;
            }
        }
        let mut write = write;
        if let (TranslationChange::Save { fields, .. }, Some(gated)) = (&mut write.change, &gated) {
            *fields = gated;
        }

        let mut tx = self.inner.pool.begin().await?;
        let written = Self::write_translation(&mut tx, &write, &unseen).await?;
        tx.commit()
            .await
            .context("failed to save item translation")?;
        // A translated title is what a localized menu label is read from.
        crate::menu::invalidate_config_menus();
        let row = written
            .translation
            .clone()
            .context("the saved translation was not stored")?;
        let mut details = serde_json::json!({ "language": row.language });
        let kind = original.map_or(PROFILE_CODE, |original| original.kind);
        if kind == PROFILE_CODE {
            self.profile_translated();
        }
        Self::audit_title(&mut details, kind, &row.title);
        self.audit("translate", row.item_id, Some(user), details)
            .await;
        Ok((row, written))
    }

    /// Create or replace an item's translation in one language, deciding the
    /// fields `user` may edit but not whether `user` may translate the item,
    /// and firing no tap: [`Self::translate`] is the whole write.
    pub async fn save_translation(
        &self,
        item_id: Uuid,
        language: &str,
        title: &str,
        fields: &serde_json::Value,
        user: &UserContext,
    ) -> Result<ItemTranslation> {
        let write = TranslationWrite {
            item_id,
            language,
            change: TranslationChange::Save {
                title,
                fields,
                machine_draft: None,
            },
            asked: Asked::Save(moderation::Request::Unnamed, user),
            seen: translation_drafts::Seen::Unsaid,
            at: None,
            author: Some(user.id),
            source: Source::Current,
            record: None,
        };
        Ok(self.store_translation(write, user).await?.0)
    }

    /// Whether the `language` translation of `item_id` started from a machine
    /// draft: the mark of its current version. `false` for no translation.
    pub async fn is_machine_draft(&self, item_id: Uuid, language: &str) -> bool {
        sqlx::query_scalar::<_, bool>(
            "SELECT COALESCE(r.ai_generated, FALSE) FROM item t \
             JOIN item_revision r ON r.id = t.current_revision_id \
             WHERE t.host_id = $1 AND t.language = $2 AND t.kind = 8 AND t.status = 1",
        )
        .bind(item_id)
        .bind(language)
        .fetch_optional(&self.inner.pool)
        .await
        .ok()
        .flatten()
        .unwrap_or(false)
    }

    /// Take an item's translation in one language off the site, deciding nothing
    /// and firing no tap: [`Self::withdraw_translation`] is the whole write. The
    /// words stay, in the versions of the translation.
    ///
    /// Returns whether one was there to remove.
    pub async fn delete_translation(&self, item_id: Uuid, language: &str) -> Result<bool> {
        let operator = UserContext::administrator(Uuid::nil(), Vec::new());
        self.remove_translation(item_id, language, None, &operator)
            .await
    }

    /// [`Self::delete_translation`] by the account `author`, as `user` may do it
    /// on a moderated type.
    async fn remove_translation(
        &self,
        item_id: Uuid,
        language: &str,
        author: Option<Uuid>,
        user: &UserContext,
    ) -> Result<bool> {
        let write = TranslationWrite {
            item_id,
            language,
            change: TranslationChange::Remove,
            asked: Asked::Save(moderation::Request::Status(0), user),
            seen: translation_drafts::Seen::Unsaid,
            at: None,
            author,
            source: Source::Current,
            record: None,
        };
        let mut tx = self.inner.pool.begin().await?;
        let removed = Self::write_translation(&mut tx, &write, &Unseen::default())
            .await?
            .changed;
        tx.commit()
            .await
            .context("failed to remove the translation")?;
        crate::menu::invalidate_config_menus();
        if removed {
            self.audit(
                "delete_translation",
                item_id,
                None,
                serde_json::json!({ "language": language }),
            )
            .await;
        }

        Ok(removed)
    }

    /// List all translations that exist for an item, ordered by language.
    ///
    /// Returns `(language, title)` pairs for use in admin translation listing.
    pub async fn list_translations(&self, item_id: Uuid) -> Result<Vec<(String, String)>> {
        let rows = sqlx::query_as::<_, (String, String)>(
            "SELECT language, title FROM item \
             WHERE host_id = $1 AND kind = 8 AND status = 1 ORDER BY language",
        )
        .bind(item_id)
        .fetch_all(&self.inner.pool)
        .await
        .context("failed to list translations")?;
        Ok(rows)
    }

    /// The translations of every item in `item_ids`, `(item_id, language,
    /// title)` by item and language: one query for a page of the admin content
    /// list, which shows a row per translation.
    pub async fn translations_of(&self, item_ids: &[Uuid]) -> Result<Vec<(Uuid, String, String)>> {
        sqlx::query_as::<_, (Uuid, String, String)>(
            "SELECT host_id, language, title FROM item \
             WHERE host_id = ANY($1) AND kind = 8 AND status = 1 ORDER BY host_id, language",
        )
        .bind(item_ids)
        .fetch_all(&self.inner.pool)
        .await
        .context("failed to list the page's translations")
    }

    /// Whether `user` may write a translation of `item`: `edit` access on it,
    /// or [`TRANSLATE_CONTENT`] and `view` access, the rule the admin
    /// translation screens apply. The background principal is decided the same
    /// way, from its role's grants. A media item's translation is an edit of
    /// it and nothing else: `translate content` is a content grant, which the
    /// media rule never lets reach a media item (BG15 part 4). A comment is not
    /// translated: it is in the words of whoever wrote it, and a translation
    /// would be text no comment tap heard of; nor is a form submission, nor a
    /// translation. The access rule of a translation item says the same
    /// ([`crate::access::translation::translation_write`]).
    pub async fn may_translate(&self, item: &Item, user: &UserContext) -> bool {
        if !crate::content::kind::translatable(item.kind) {
            return false;
        }
        if self.check_access(item, "edit", user).await.unwrap_or(false) {
            return true;
        }
        item.kind == crate::content::kind::CONTENT_CODE
            && user.can(TRANSLATE_CONTENT)
            && self.check_access(item, "view", user).await.unwrap_or(false)
    }

    /// Load the item a translation write is for and decide it, or refuse.
    pub(super) async fn translatable(
        &self,
        item_id: Uuid,
        user: &UserContext,
    ) -> Result<Item, anyhow::Error> {
        Self::refuse_if_too_deep()?;
        let Some(item) = self.load(item_id).await? else {
            return Err(TranslationRefused::NoItem.into());
        };
        if !self.may_translate(&item, user).await {
            return Err(TranslationRefused::Denied.into());
        }
        Ok(item)
    }

    /// A translation write is an edit of the item: the cache drops it and
    /// `tap_item_update` fires with it, so a plugin that indexes or mirrors
    /// items hears about it as it hears about any other edit. No item tap hears
    /// of a tag: `tap_categories_term_update` fires for one, as for its own edit
    /// ([`Self::update_tag`]), with the tag as it is stored.
    pub(super) async fn translation_written(&self, item: &Item, user: &UserContext) -> Result<()> {
        self.invalidate(item.id);
        if item.kind == super::kind::TAG_CODE {
            crate::gather::term_taps::item_updated(&self.inner.pool, item.id).await;
            return Ok(());
        }
        self.profile_saved(item, user).await;
        let item_json = told(item).context("serialize item")?;
        self.dispatch_item_tap("tap_item_update", item.kind, &item_json, user)
            .await;
        Ok(())
    }

    /// Tell the plugins of a saved profile as `/user/profile` tells them of its
    /// account: `tap_user_update`, once, with the account's id. Nothing for any
    /// other item. An item tap hears of a profile only in a plugin that names the
    /// kind (`item_tap_kinds`).
    async fn profile_saved(&self, item: &Item, user: &UserContext) {
        if item.kind != PROFILE_CODE {
            return;
        }
        let account = serde_json::json!({ "user_id": item.author_id.to_string() });
        let state = self.tap_state(user);
        self.inner
            .dispatcher
            .dispatch("tap_user_update", &account.to_string(), state)
            .await;
    }

    /// A config import wrote or removed a translation of `item_id` and has
    /// committed it: what [`Self::translation_written`] does, as the background
    /// principal, since an import has no acting user. The item is read from the
    /// database: the import may have written it a moment ago, past this
    /// process's cache.
    pub(crate) async fn translation_imported(&self, item_id: Uuid) -> Result<()> {
        let Some(item) = Item::find_by_id(&self.inner.pool, item_id).await? else {
            return Ok(());
        };
        if item.kind == PROFILE_CODE {
            self.profile_translated();
        }
        let user = crate::services::system_account::context_or_unloaded(&self.inner.pool).await;
        self.translation_written(&item, &user).await
    }

    /// Write `item_id`'s translation into `language` as `user`: decided as an
    /// edit ([`Self::may_translate`]), field-gated by `store_translation`,
    /// then the item cache is dropped and `tap_item_update` fires.
    ///
    /// Refuses, as a [`TranslationRefused`] error, a user who may not translate
    /// the item, and what nobody may store ([`translation::refusal`]): an item
    /// that is not there, a language that is not one of the site's or is the
    /// item's own, words without a title.
    pub async fn translate(
        &self,
        item_id: Uuid,
        language: &str,
        title: &str,
        fields: &serde_json::Value,
        user: &UserContext,
    ) -> Result<ItemTranslation> {
        let save = TranslationSave {
            title,
            fields,
            asked: moderation::Request::Unnamed,
            machine_draft: None,
            source: None,
            seen: translation_drafts::Seen::Unsaid,
        };
        Ok(self.translate_with(item_id, language, save, user).await?.0)
    }

    /// [`Self::translate`], saying what an editor's screen or a tool says besides
    /// the words. Returns the words as stored and whether they are a draft.
    ///
    /// # Errors
    ///
    /// As [`Self::translate`], a move the workflow of a moderated type does not
    /// give `user` ([`WriteDenied::Transition`]), and a draft they were not shown
    /// ([`translation_drafts::DraftUnseen`]).
    pub async fn translate_with(
        &self,
        item_id: Uuid,
        language: &str,
        save: TranslationSave<'_>,
        user: &UserContext,
    ) -> Result<(ItemTranslation, bool)> {
        let item = self.translatable(item_id, user).await?;
        let write = TranslationWrite {
            item_id,
            language,
            change: TranslationChange::Save {
                title: save.title,
                fields: save.fields,
                machine_draft: save.machine_draft,
            },
            asked: Asked::Save(save.asked, user),
            seen: save.seen,
            at: None,
            author: Some(user.id),
            source: save.source.map_or(Source::Current, Source::Shown),
            record: None,
        };
        let (row, written) = self.store_translation(write, user).await?;
        // Of a draft no plugin is told: nothing readers have is different.
        if !written.draft {
            self.translation_written(&item, user).await?;
        }
        Ok((row, written.draft))
    }

    /// Take `item_id`'s translation in `language` off the site as `user`, decided
    /// as [`Self::translate`] is: a version of it that is not published. Returns
    /// whether one was there; only a removal fires `tap_item_update`.
    pub async fn withdraw_translation(
        &self,
        item_id: Uuid,
        language: &str,
        user: &UserContext,
    ) -> Result<bool> {
        let item = self.translatable(item_id, user).await?;
        let removed = self
            .remove_translation(item_id, language, Some(user.id), user)
            .await?;
        if removed {
            self.translation_written(&item, user).await?;
        }
        Ok(removed)
    }

    /// The translations of `item_ids` that `user` may view, by item in the
    /// order asked and then by language, with the field tier applied to each
    /// translation's `fields` as it is to an item's.
    ///
    /// Three queries and one field decision per distinct (type, group context), whatever the
    /// number of items: the items, their translations, and the decisions.
    pub async fn translations_for_view(
        &self,
        item_ids: &[Uuid],
        user: &UserContext,
    ) -> Result<Vec<ItemTranslation>> {
        let items = Item::find_by_ids(&self.inner.pool, item_ids).await?;
        let count = items.len();
        let visible = self.filter_page_for_view(items, user, "view", count).await;
        let originals: HashMap<Uuid, Item> =
            visible.into_iter().map(|item| (item.id, item)).collect();
        let ids: Vec<Uuid> = originals.keys().copied().collect();
        // On Live, as the view plugins read has them.
        let mut rows = sqlx::query_as::<_, ItemTranslation>(
            "SELECT host_id AS item_id, language, title, fields, created, changed FROM item \
             WHERE host_id = ANY($1) AND kind = 8 AND status = 1 AND stage_id = $2",
        )
        .bind(&ids)
        .bind(LIVE_STAGE_ID)
        .fetch_all(&self.inner.pool)
        .await
        .context("failed to list item translations")?;

        // Links whole, so that a field is decided, and given, as an item's is.
        let mut definitions: HashMap<&str, Vec<trovato_sdk::types::FieldDefinition>> =
            HashMap::new();
        for row in &mut rows {
            let original = &originals[&row.item_id];
            let definitions = definitions
                .entry(&original.item_type)
                .or_insert_with(|| self.field_definitions(&original.item_type));
            row.fields = translation::whole_words(&row.fields, &original.fields, definitions);
        }

        // One decision per distinct (type, group context), each row decided as
        // its own item. The background principal too: it reads the fields its
        // role grants, like anyone.
        {
            let asked: Vec<(Uuid, String, Vec<String>)> = rows
                .iter()
                .map(|row| {
                    let names = row
                        .fields
                        .as_object()
                        .map(|o| o.keys().cloned().collect())
                        .unwrap_or_default();
                    (
                        row.item_id,
                        originals[&row.item_id].item_type.clone(),
                        names,
                    )
                })
                .collect();
            let rows_of = originals
                .values()
                .map(|item| (item.id, item.item_type.as_str(), item.author_id));
            let profiles = Self::profile_rows(&self.inner.pool, rows_of, user, false).await;
            let decisions = self
                .field_access_decisions_page(user, &asked, "view", &profiles)
                .await;
            for (row, decisions) in rows.iter_mut().zip(&decisions) {
                apply_field_decisions(&mut row.fields, decisions);
            }
        }

        let rank: HashMap<Uuid, usize> = item_ids
            .iter()
            .enumerate()
            .map(|(i, id)| (*id, i))
            .collect();
        rows.sort_by(|a, b| {
            rank[&a.item_id]
                .cmp(&rank[&b.item_id])
                .then_with(|| a.language.cmp(&b.language))
        });
        Ok(rows)
    }

    /// List the languages an item has a translation in, ordered.
    ///
    /// Existence only: the caller wants to know which languages to offer, not
    /// what they say.
    pub async fn translated_languages(&self, item_id: Uuid) -> Result<Vec<String>> {
        let rows: Vec<(String,)> = sqlx::query_as(
            "SELECT language FROM item WHERE host_id = $1 AND kind = 8 AND status = 1 \
             ORDER BY language",
        )
        .bind(item_id)
        .fetch_all(&self.inner.pool)
        .await
        .context("failed to list translated languages")?;
        Ok(rows.into_iter().map(|(lang,)| lang).collect())
    }

    /// Titles for many items at once: the translated one, and the default-language
    /// one it replaces.
    ///
    /// Both halves in one query because both are needed together. A menu label is
    /// only worth translating when it currently mirrors the target's own title,
    /// and answering "does it?" needs the default title beside the translated one.
    /// Menus render on every page, so this is one query for a whole menu rather
    /// than two per link.
    ///
    /// Holds only the items of the request's site that have a translation in
    /// `language`: an id may come from a path somebody typed.
    pub async fn translated_titles_for(
        &self,
        item_ids: &[Uuid],
        language: &str,
    ) -> Result<HashMap<Uuid, (String, String)>> {
        if item_ids.is_empty() {
            return Ok(HashMap::new());
        }

        let rows: Vec<(Uuid, String, String)> = sqlx::query_as(AssertSqlSafe(format!(
            "SELECT i.id, t.title, i.title \
             FROM item t \
             JOIN item i ON i.id = t.host_id \
             WHERE t.host_id = ANY($1) AND t.language = $2 AND t.kind = 8 AND t.status = 1{}",
            crate::tenant_scope::sql_filter("i.tenant_id")
        )))
        .bind(item_ids)
        .bind(language)
        .fetch_all(&self.inner.pool)
        .await
        .context("failed to load translated titles")?;

        Ok(rows
            .into_iter()
            .map(|(id, translated, original)| (id, (translated, original)))
            .collect())
    }

    /// The type of each of `item_ids` that exists, and its translated fields
    /// where it has a translation in `language`.
    pub async fn types_and_translated_fields(
        &self,
        item_ids: &[Uuid],
        language: Option<&str>,
    ) -> Result<Vec<(Uuid, String, Option<serde_json::Value>)>> {
        if item_ids.is_empty() {
            return Ok(Vec::new());
        }
        sqlx::query_as(
            "SELECT i.id, i.type, t.fields FROM item i \
             LEFT JOIN item t ON t.host_id = i.id AND t.language = $2 AND t.kind = 8 \
                  AND t.status = 1 \
             WHERE i.id = ANY($1)",
        )
        .bind(item_ids)
        .bind(language)
        .fetch_all(&self.inner.pool)
        .await
        .context("failed to load item types and translated fields")
    }

    /// Load an item and invoke tap_item_view for rendering.
    ///
    /// Enforces item-level access, then **drops the fields this viewer may not
    /// see** (FR-8 Story 3.6) before the item reaches `tap_item_view` or the SSR
    /// render tree — so restricted fields never render and are never handed to a
    /// view-transform plugin.
    pub async fn load_for_view(
        &self,
        id: Uuid,
        user: &UserContext,
    ) -> Result<Option<(Item, Vec<String>)>> {
        self.load_for_view_in(id, user, None).await
    }

    /// [`Self::load_for_view`] as the item reads in `stage`
    /// ([`Self::load_to_view`]).
    pub async fn load_for_view_in(
        &self,
        id: Uuid,
        user: &UserContext,
        stage: Option<Uuid>,
    ) -> Result<Option<(Item, Vec<String>)>> {
        match self.load_to_view(id, stage).await? {
            Some(item) => self.view_loaded(item, user).await,
            None => Ok(None),
        }
    }

    /// The rest of [`Self::load_for_view_in`] for an item the caller has just
    /// read: the access check, the field filter and `tap_item_view`. `None`
    /// when `user` may not see it.
    pub(crate) async fn view_loaded(
        &self,
        mut item: Item,
        user: &UserContext,
    ) -> Result<Option<(Item, Vec<String>)>> {
        // Check access
        if !self.check_access(&item, "view", user).await? {
            return Ok(None); // Return None for access denied (shows as 404)
        }

        // Field-level access: drop non-accessible fields before render/tap.
        self.filter_item_fields(&mut item, user, "view").await;

        // Invoke tap_item_view for rendering transformations
        let item_json = told(&item).context("serialize item")?;
        let results = match self.kind_heard("tap_item_view", item.kind).await {
            Some(kind) => {
                self.inner
                    .dispatcher
                    .dispatch_each(
                        "tap_item_view",
                        |plugin| super::item_taps::payload_for(plugin, &kind, &item_json),
                        self.tap_state(user),
                    )
                    .await
            }
            None => Vec::new(),
        };

        // Collect render outputs, decoding the tap-macro's JSON envelope
        // (G-VIEW-OUTPUT-JSON-ENCODED — see `decode_view_output`).
        let render_outputs: Vec<String> = results
            .into_iter()
            .filter_map(crate::tap::HandlerOutcome::ok)
            .map(|r| decode_view_output(&r.output))
            .filter(|html| !html.is_empty())
            .collect();

        Ok(Some((item, render_outputs)))
    }

    /// Update an item with tap_item_update invocation.
    pub async fn update(
        &self,
        id: Uuid,
        input: UpdateItem,
        user: &UserContext,
    ) -> Result<Option<Item>> {
        self.update_moderated(id, input, None, user).await
    }

    /// [`Self::update`], asking for a content moderation state.
    ///
    /// On a moderated type ([`moderation`]) the save is a transition from the
    /// state of the item's latest revision to `moderation_state`; with `None`,
    /// to the state a changed `status` implies, or else to the current state if
    /// the user may stay there and the first state they may reach if not. The
    /// state decides the published status. A Draft saved over a published item
    /// is a forward revision: recorded, and the item row (what visitors see)
    /// left as it is. Any other save starts from the latest revision, so a
    /// transition that names no title or fields publishes or archives the
    /// draft ahead of the published one, not the published one again.
    pub async fn update_moderated(
        &self,
        id: Uuid,
        input: UpdateItem,
        moderation_state: Option<&str>,
        user: &UserContext,
    ) -> Result<Option<Item>> {
        self.update_moderated_in(id, input, moderation_state, None, user)
            .await
    }

    /// [`Self::update`] made with the session in `stage` (B441).
    pub async fn update_in_stage(
        &self,
        id: Uuid,
        input: UpdateItem,
        stage: Uuid,
        user: &UserContext,
    ) -> Result<Option<Item>> {
        self.update_moderated_in(id, input, None, Some(stage), user)
            .await
    }

    /// Whether `input` changes what an item revision does not hold: the
    /// promotion, sticky placement, author or authored on time of `existing`.
    /// Asking for the value already stored is no change; the authored on
    /// time is compared to the minute, the precision the edit form posts it
    /// in, so a form saved as it was rendered changes nothing.
    fn changes_live_only(input: &UpdateItem, existing: &Item) -> bool {
        input.promote.is_some_and(|v| v != existing.promote)
            || input.sticky.is_some_and(|v| v != existing.sticky)
            || input.author_id.is_some_and(|v| v != existing.author_id)
            || input
                .created
                .is_some_and(|v| v.div_euclid(60) != existing.created.div_euclid(60))
    }

    /// The stage an edit of `item` in `stage` is a pending revision in: the
    /// stage, when it is not Live, the item is a Live item, and the edit does
    /// not move it (`moves`, the explicit workflow move, which stays a move).
    /// A publish makes a pending revision current on a Live item only, so an
    /// item of another stage is never given one: it saves on its own stage,
    /// as an item of that stage always has.
    pub fn revision_stage(item: &Item, stage: Option<Uuid>, moves: bool) -> Option<Uuid> {
        stage.filter(|s| *s != LIVE_STAGE_ID && item.stage_id == LIVE_STAGE_ID && !moves)
    }

    /// [`Self::update_moderated`] made with the session in `stage`.
    ///
    /// An edit of an item that is not the stage's own (a Live item) is a
    /// revision of that same item made in the stage (B441): the revision is
    /// written with its `stage_id`, and the stage's pending revision pointer
    /// (`stage_item_revision`) is set to it, its base being the item's
    /// current revision on the stage's first edit. The item row, its current
    /// revision, its file references, its search entry and the Live caches
    /// are not touched: Live is what it was until the stage publishes. The
    /// edit starts from the stage's own version (its pending revision, if
    /// any). Access, the field and publish gates, moderation and the presave
    /// tap run as for any save; `tap_item_update` hears of it with the item's
    /// `stage_id` set to the stage, and the indexing taps do
    /// not run, as nothing Live changed. Returned is the stage's version.
    ///
    /// On a moderated type the whole save is decided again, up to
    /// `SAVE_ATTEMPTS` times, when another one moves the item between the
    /// read its decisions were taken on and its own write: what the first
    /// read allowed says nothing about the state the item is in now. The
    /// presave tap runs again only when what it is given has changed.
    pub async fn update_moderated_in(
        &self,
        id: Uuid,
        input: UpdateItem,
        moderation_state: Option<&str>,
        stage: Option<Uuid>,
        user: &UserContext,
    ) -> Result<Option<Item>> {
        self.update_checked(
            id,
            input,
            moderation_state,
            stage,
            None,
            crate::content::item_alias::AliasWrite::Keep,
            None,
            &LinkWrite::default(),
            user,
            Vec::new(),
        )
        .await
    }

    /// Save the profile `id` and what `account` writes of the account it is of, as one:
    /// both or neither. The fields of `input` are those the person changed, null for one
    /// that is taken away; the others stay as they are when the save is written, whoever
    /// saved them meanwhile, so two saves of different fields keep both. Plugins hear of it
    /// as of any change of an account, once.
    /// `None` when there is no such profile.
    ///
    /// # Errors
    ///
    /// As [`Self::update`], and what the account's own update is refused by, with
    /// nothing written in either half.
    pub async fn update_with_account(
        &self,
        id: Uuid,
        input: UpdateItem,
        account: &AccountWrite<'_>,
    ) -> Result<Option<crate::models::User>> {
        let saved = self
            .update_checked(
                id,
                input,
                None,
                None,
                None,
                crate::content::item_alias::AliasWrite::Keep,
                Some(account),
                &LinkWrite::default(),
                account.actor,
                Vec::new(),
            )
            .await?;
        match (saved, account.written()) {
            (Some(_), Some(written)) => {
                account.users.updated(&written, account.actor).await;
                Ok(Some(written.user))
            }
            _ => Ok(None),
        }
    }

    /// What a save of the changes `fields` of the profile `id` would refuse of them
    /// ([`Self::update_with_account`]), for a form that has something else to refuse and
    /// says it all at once; `None` when nothing.
    /// The save decides again.
    ///
    /// # Errors
    ///
    /// A failed statement.
    pub(crate) async fn profile_problems(
        &self,
        id: Uuid,
        fields: serde_json::Value,
        user: &UserContext,
    ) -> Result<Option<super::InvalidFieldValues>> {
        let stored = self.load(id).await?;
        let Some(stored) = stored.filter(|i| i.kind == PROFILE_CODE) else {
            return Ok(None);
        };
        let mut fields = super::profile_kind::lay_over(&stored.fields, Some(fields));
        let checked = self
            .checked_file_references(
                &stored.item_type,
                Some(id),
                Some(&mut fields),
                Some(&stored.fields),
                Titles {
                    input: &stored.title,
                    stored: Some(&stored.title),
                    status: Some(stored.status),
                    stored_status: Some(stored.status),
                },
                LinkTargets::Now(Some(user)),
            )
            .await;
        match checked {
            Ok(_) => Ok(None),
            Err(e) => e.downcast::<super::InvalidFieldValues>().map(Some),
        }
    }

    /// [`Self::update_moderated_in`] at the address `alias` asks for, written in
    /// the save's own transaction ([`crate::content::item_alias`]): on the
    /// item's own stage for a save of its row, on the stage only for a
    /// revision pending there.
    ///
    /// # Errors
    ///
    /// As [`Self::update_moderated_in`], and the `unique` refusal of
    /// `url_alias` when another item holds the address on Live or in an open
    /// stage.
    pub async fn update_addressed(
        &self,
        id: Uuid,
        input: UpdateItem,
        moderation_state: Option<&str>,
        stage: Option<Uuid>,
        alias: crate::content::item_alias::AliasWrite,
        user: &UserContext,
    ) -> Result<Option<Item>> {
        self.update_with_media(id, input, moderation_state, stage, alias, Vec::new(), user)
            .await
    }

    /// Every save of a menu link with what a person asks for besides its fields
    /// ([`Self::update_link`]).
    pub(super) async fn update_as_link(
        &self,
        id: Uuid,
        input: UpdateItem,
        write: &LinkWrite,
        expected: Option<Uuid>,
        user: &UserContext,
    ) -> Result<Option<Item>> {
        let keep = crate::content::item_alias::AliasWrite::Keep;
        self.update_checked(
            id,
            input,
            None,
            None,
            expected,
            keep,
            None,
            write,
            user,
            Vec::new(),
        )
        .await
    }

    /// [`Self::update_addressed`], making the media items `uploads` in the save's
    /// own transaction ([`crate::content::media_uploads`]). `input.fields` names
    /// each by the id its upload gives it. Nothing is made when the save is
    /// refused.
    ///
    /// # Errors
    ///
    /// As [`Self::update_addressed`], and the refusal of a media item, told beside
    /// its field's upload.
    #[allow(clippy::too_many_arguments)] // One update's every input; a struct would only rename them.
    pub async fn update_with_media(
        &self,
        id: Uuid,
        input: UpdateItem,
        moderation_state: Option<&str>,
        stage: Option<Uuid>,
        alias: crate::content::item_alias::AliasWrite,
        uploads: Vec<MediaUpload>,
        user: &UserContext,
    ) -> Result<Option<Item>> {
        self.update_checked(
            id,
            input,
            moderation_state,
            stage,
            None,
            alias,
            None,
            &LinkWrite::default(),
            user,
            uploads,
        )
        .await
    }

    /// [`Self::update`], only while the item is at revision `expected`: its
    /// current revision, with no draft ahead of it. For a save decided on what
    /// the item said some time ago, such as a classifier's verdict: the
    /// comparison is made under the lock of the item's row, so nothing is
    /// written between it and the save.
    ///
    /// # Errors
    ///
    /// [`crate::models::item::RevisionChanged`], with nothing written, when
    /// another save came first; else as [`Self::update`].
    pub async fn update_expecting(
        &self,
        id: Uuid,
        input: UpdateItem,
        expected: Uuid,
        user: &UserContext,
    ) -> Result<Option<Item>> {
        self.update_checked(
            id,
            input,
            None,
            None,
            Some(expected),
            crate::content::item_alias::AliasWrite::Keep,
            None,
            &LinkWrite::default(),
            user,
            Vec::new(),
        )
        .await
    }

    /// Refuse a save of `item` in `stage`, or a move to `to`, when it is not
    /// content: an item of any other kind is Live only, neither saved in a
    /// stage nor moved to one.
    pub(super) async fn refuse_stage(
        &self,
        item: &Item,
        stage: Option<Uuid>,
        to: Option<Uuid>,
    ) -> Result<()> {
        let to = to.filter(|to| *to != item.stage_id);
        if item.kind == crate::content::kind::CONTENT_CODE
            || (Self::revision_stage(item, stage, to.is_some()).is_none()
                && to.is_none_or(|to| to == LIVE_STAGE_ID))
        {
            return Ok(());
        }
        let kind = crate::content::kind::name_of(&self.inner.pool, item.kind)
            .await?
            .context("the item's kind is not registered")?
            .into_owned();
        warn!(item_id = %item.id, %kind, "save refused: items of this kind are Live only");
        Err(crate::content::kind::LiveOnly { kind }.into())
    }

    /// [`Self::refuse_stage`] for a caller that writes something of its own
    /// before the save: decided first, so a refused save leaves nothing
    /// behind. The edit access comes before it, as in the save, so the refusal
    /// never tells of an item the user may not edit.
    pub(crate) async fn refuse_stage_before(
        &self,
        item: &Item,
        stage: Option<Uuid>,
        to: Option<Uuid>,
        user: &UserContext,
    ) -> Result<()> {
        if item.kind == crate::content::kind::CONTENT_CODE {
            return Ok(());
        }
        if !self.check_access(item, "edit", user).await? {
            anyhow::bail!("access denied");
        }
        self.refuse_stage(item, stage, to).await
    }

    /// Every update: [`Self::update_moderated_in`], [`Self::update_addressed`]
    /// and [`Self::update_expecting`].
    #[allow(clippy::too_many_arguments)] // One update's every input; a struct would only rename them.
    async fn update_checked(
        &self,
        id: Uuid,
        input: UpdateItem,
        moderation_state: Option<&str>,
        stage: Option<Uuid>,
        expected: Option<Uuid>,
        alias: crate::content::item_alias::AliasWrite,
        account: Option<&AccountWrite<'_>>,
        write: &LinkWrite,
        user: &UserContext,
        uploads: Vec<MediaUpload>,
    ) -> Result<Option<Item>> {
        self.refuse_reserved_address(&alias).await?;
        // A comment is saved by its own rule, with its own taps, and so is a
        // tag.
        let stored = self.load_ordinary(id).await?;
        match stored.as_ref().map(|item| item.kind) {
            Some(crate::content::kind::COMMENT_CODE | crate::content::kind::TAG_CODE)
                if !uploads.is_empty() =>
            {
                anyhow::bail!("a comment and a tag are saved without uploads");
            }
            Some(crate::content::kind::COMMENT_CODE) => {
                return Box::pin(self.update_comment_item(id, input, stage, expected, user)).await;
            }
            Some(crate::content::kind::TAG_CODE) => {
                return Box::pin(self.update_tag_item(id, input, stage, expected, user)).await;
            }
            _ => {}
        }
        Self::gate_status(input.status)?;
        let uploads = match &stored {
            Some(item) => {
                self.ready_uploads(uploads, &item.item_type, input.fields.as_ref(), user)
                    .await?
            }
            None => return Ok(None),
        };
        let mut attempt = 1;
        let mut presaved = None;
        loop {
            let saved = Box::pin(self.update_once(
                id,
                input.clone(),
                moderation_state,
                stage,
                expected,
                &alias,
                account,
                write,
                user,
                &mut presaved,
                &uploads,
            ))
            .await;
            match saved {
                Err(e) if attempt < SAVE_ATTEMPTS && e.is::<MovedSinceRead>() => {
                    attempt += 1;
                    // The copy it was decided on, which may be the cache's.
                    self.inner.cache.invalidate(&id);
                }
                Ok(Some(item)) => {
                    self.announce_uploads(&uploads, user).await;
                    return Ok(Some(item));
                }
                saved => return saved,
            }
        }
    }

    /// One attempt of [`Self::update_moderated_in`]. `presaved` is what the
    /// presave tap was given and answered in the attempt before, if any: a
    /// plugin's presave may call a paid service, so the same question is not
    /// asked twice for one save.
    ///
    /// # Errors
    ///
    /// Besides a refusal, [`MovedSinceRead`], with nothing written, when the
    /// item was moved after this attempt read it.
    #[allow(clippy::too_many_arguments)] // One attempt's every input; a struct would only rename them.
    async fn update_once(
        &self,
        id: Uuid,
        mut input: UpdateItem,
        moderation_state: Option<&str>,
        stage: Option<Uuid>,
        expected: Option<Uuid>,
        alias: &crate::content::item_alias::AliasWrite,
        account: Option<&AccountWrite<'_>>,
        write: &LinkWrite,
        user: &UserContext,
        presaved: &mut Option<(String, Vec<TapResult>)>,
        uploads: &NewMedia<'_>,
    ) -> Result<Option<Item>> {
        Self::refuse_if_too_deep()?;
        // Load existing item
        let Some(mut existing) = self.load_ordinary(id).await? else {
            return Ok(None);
        };
        // The loaded copy may be the cache's, and older than the revision the
        // caller read: the save, and what presave taps are given, is built
        // from this copy, so it must be the expected revision itself.
        let is_expected =
            |item: &Item| expected.is_none_or(|e| item.current_revision_id == Some(e));
        if !is_expected(&existing) {
            self.inner.cache.invalidate(&id);
            match self.load(id).await? {
                Some(item) => existing = item,
                None => return Ok(None),
            }
        }

        // Check access
        if !self.check_access(&existing, "edit", user).await? {
            anyhow::bail!("access denied");
        }
        // Refused here before any presave tap runs, which may call a paid
        // service; one that comes later is refused under the row's lock.
        if !is_expected(&existing) {
            return Err(crate::models::item::RevisionChanged.into());
        }

        // A stage change is a move, decided by the workflow (the edit access
        // just checked is the other half of the rule). Asking for the stage the
        // item is already on is no move at all, so it is cleared before the
        // save is placed: naming the item's own stage never turns a stage save
        // into a Live one.
        if input.stage_id == Some(existing.stage_id) {
            input.stage_id = None;
        }
        // The current revision the edit is built from, as read: a stage's
        // first edit records it as the base, so a Live save after this read
        // is a `live_modified` conflict rather than taken for the base.
        let base = existing.current_revision_id;
        let row_status = existing.status;
        let in_stage = Self::revision_stage(&existing, stage, input.stage_id.is_some());
        self.refuse_stage(&existing, stage, input.stage_id).await?;
        let link = existing.kind == MENU_LINK_CODE;
        let held_first = match existing.kind {
            MENU_LINK_CODE => HeldFirst::Menu,
            PROFILE_CODE => HeldFirst::Account(existing.author_id, account),
            _ => HeldFirst::Nothing,
        };
        // Only a profile's save writes the account it is of.
        if account.is_some_and(|a| existing.kind != PROFILE_CODE || a.id != existing.author_id) {
            anyhow::bail!("item {id} is no profile of the account the save is of");
        }
        if let Some(stage) = in_stage {
            self.overlay_pending(&mut existing, stage).await?;
        }
        // A form of a person's own page says what they changed: it is laid over the fields
        // this attempt read, and all of that is checked and written.
        let mut emptied: Vec<String> = Vec::new();
        if account.is_some() && input.fields.is_some() {
            let changes = input.fields.iter().filter_map(|f| f.as_object()).flatten();
            let taken = changes
                .filter(|(name, to)| to.is_null() && existing.fields.get(name.as_str()).is_some());
            emptied.extend(taken.map(|(name, _)| name.clone()));
            input.fields = Some(super::profile_kind::lay_over(
                &existing.fields,
                input.fields.take(),
            ));
        }
        if let Some(to) = input.stage_id {
            let view = self.stage_view().await?;
            if !Self::may_move(&view, existing.stage_id, to, user) {
                warn!(user_id = %user.id, item_id = %id, stage = %to, "move refused: no transition");
                anyhow::bail!("access denied");
            }
        }

        // Field-level and publish gates, after item-level access and before the
        // presave tap. A denied field the submission left out is copied back
        // here, so a partial `fields` object cannot erase it.
        let mut draft_fields = None;
        // The title of that latest revision, when the save continues it.
        let mut prior_title: Option<String> = None;
        // What the fill below took from the latest revision, as read before
        // the save's transaction: a stage or forward save that still carries
        // it unchanged builds on the revision read under the row lock instead.
        let mut filled_title = None;
        let mut filled_fields = None;
        let mut moderated_state = None;
        // What a moderated save's decision was taken on, checked under the row
        // lock.
        let mut decided_on = None;
        let mut forward = false;
        if link {
            // Whoever may change the menus enables and disables their links: the
            // edit access just checked is that right, and content's publish gate
            // and moderation have no part in it.
        } else if let Some(workflow) = self.workflow_for_write(&existing.item_type).await? {
            // In a stage the edit continues the stage's own revision (none
            // yet: the Live item as it is), never a draft on Live.
            let latest = match in_stage {
                Some(stage) => Item::pending_revision(&self.inner.pool, stage, id).await?,
                None => Item::latest_revision(&self.inner.pool, id).await?,
            };
            let base_state = match (in_stage, &latest) {
                (Some(_), None) => Item::revision_state(&self.inner.pool, base).await?,
                _ => None,
            };
            let from = match &latest {
                Some(_) => Self::moderation_state_of(&workflow, &existing, latest.as_ref()),
                None => workflow.state_of(base_state.as_deref(), existing.status),
            };
            decided_on = Some(DecidedOn {
                status: row_status,
                current: base,
                stage: in_stage,
                latest: latest.as_ref().map(|r| r.id),
                base_state,
            });
            let saved = moderation::apply_save(
                &workflow,
                &from,
                Self::moderation_request(moderation_state, input.status),
                user,
                moderation::Row {
                    status: existing.status,
                    content: (),
                },
                (),
            )
            .map_err(WriteDenied::from)?;
            // A save starts from the latest revision: a draft ahead of the
            // published one is what the user is working on.
            if let Some(latest) = latest
                .as_ref()
                .filter(|r| Some(r.id) != existing.current_revision_id)
            {
                if input.title.is_none() {
                    input.title = Some(latest.title.clone());
                    filled_title = Some(latest.title.clone());
                }
                if input.fields.is_none() {
                    input.fields = Some(latest.fields.clone());
                    filled_fields = Some(latest.fields.clone());
                }
                draft_fields = Some(latest.fields.clone());
                prior_title = Some(latest.title.clone());
            }
            forward = saved.forward;
            if forward && input.stage_id.is_some() {
                return Err(WriteDenied::ForwardWithMove.into());
            }
            input.status = Some(saved.row.status);
            // In a stage, a draft over a published item is the stage's
            // revision, kept published as it is: the stage holds it until
            // it publishes, which is what a forward revision is for.
            if in_stage.is_some() {
                forward = false;
            }
            moderated_state = Some(saved.state);
        } else {
            input.status = Self::gate_publish(user, input.status, Some(existing.status))?;
        }
        Self::gate_promotion(
            user,
            input.promote,
            input.sticky,
            Some((existing.promote, existing.sticky)),
        )?;
        Self::gate_authoring(
            user,
            input.author_id,
            input.created,
            Some((existing.author_id, existing.created)),
        )?;
        // A stage's revision holds title, fields and status only: anything
        // else the edit would change is refused, never accepted and dropped.
        if in_stage.is_some() && Self::changes_live_only(&input, &existing) {
            return Err(WriteDenied::LiveOnlyInStage.into());
        }
        let prior_fields = draft_fields.as_ref().unwrap_or(&existing.fields);
        let block = self.field_access_block(existing.id, user).await;
        let gated_fields = self
            .gate_draft_writes(
                user,
                &existing.item_type,
                input.fields.as_ref(),
                Some(&existing.fields),
                draft_fields.as_ref(),
                block.as_ref(),
            )
            .await?;
        input.fields = gated_fields;
        // One that was emptied is no longer there, so the gate put back what the person may
        // not change: refused as any other change of it is.
        emptied.retain(|name| input.fields.as_ref().is_some_and(|f| f.get(name).is_some()));
        if !emptied.is_empty() {
            return Err(WriteDenied::Fields(emptied).into());
        }

        // Invoke tap_item_presave — plugins can modify fields before save.
        let presave_json = serde_json::json!({
            "item_type": existing.item_type,
            "title": input.title.as_deref().unwrap_or(&existing.title),
            "fields": shown_fields(
                existing.kind,
                input.fields.as_ref().unwrap_or(&existing.fields),
            ),
            "status": input.status.unwrap_or(existing.status),
        });
        let presave_input = serde_json::to_string(&presave_json).context("serialize presave")?;
        let first = presaved.is_none();
        let presave_results = match presaved.take() {
            Some((given, results)) if given == presave_input => results,
            _ => {
                self.dispatch_item_tap_for(
                    Some(existing.id),
                    "tap_item_presave",
                    existing.kind,
                    &presave_input,
                    user,
                )
                .await
            }
        };

        // Apply presave modifications — merge plugin-returned fields into input.
        for result in &presave_results {
            if let Ok(modified) = serde_json::from_str::<serde_json::Value>(&result.output)
                && let Some(fields) = modified.get("fields")
                && let Some(obj) = fields.as_object()
            {
                let input_fields = input.fields.get_or_insert_with(|| existing.fields.clone());
                if let Some(input_obj) = input_fields.as_object_mut() {
                    for (k, v) in obj {
                        input_obj.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        *presaved = Some((presave_input, presave_results));
        let plugins_link = led_by_plugin(write, input.fields.as_ref());
        let write = plugins_link.as_ref().unwrap_or(write);

        self.validate_page_builder_fields(
            &existing.item_type,
            input.fields.as_mut(),
            Some(prior_fields),
            None,
            user,
        )
        .await?;
        self.validate_owned_terms(
            &existing.item_type,
            input.fields.as_ref(),
            Some(&existing.fields),
        )
        .await?;

        // A write that replaces `fields` has its changed values checked and
        // replaces the item's file references, in the same transaction; one
        // that leaves `fields` alone leaves them.
        //
        // Each save below locks the item row first and judges the fields
        // again against what it reads there (`locked`): the copy `existing`
        // came from can be stale.
        //
        // A forward save continues the draft ahead of the published revision,
        // so a field it leaves as the draft has it is the one not judged again.
        //
        // The type's rules and title constraints are judged on the title and
        // fields the save stores, so a save that changes the title alone is
        // judged too.
        let (stored, stored_title) = if forward {
            (
                prior_fields,
                prior_title.as_deref().unwrap_or(&existing.title),
            )
        } else {
            (&existing.fields, existing.title.as_str())
        };
        // The status a rule's condition reads: what the save stores, against
        // the item's (a forward save keeps the item's, so a rule naming the
        // status judges the draft as the item is published).
        let titles = Titles {
            input: input.title.as_deref().unwrap_or(stored_title),
            stored: Some(stored_title),
            status: Some(input.status.unwrap_or(existing.status)),
            stored_status: Some(existing.status),
        };
        if link {
            self.check_menu_link(
                super::menu_link_kind::LinkIn::Stored(id),
                titles.input,
                input.fields.as_ref(),
                Some(stored),
            )
            .await?;
        }
        let (refs, locked, media) = match input.fields.as_mut() {
            Some(fields) => {
                let (refs, locked, media, _) = self
                    .checked_file_references(
                        &existing.item_type,
                        Some(id),
                        Some(fields),
                        Some(stored),
                        titles,
                        LinkTargets::With(user, &uploads.types()),
                    )
                    .await?;
                let had = file_refs::extract_file_references(stored, locked.definitions());
                self.authorize_new_file_references(Some((id, &had)), &refs, user)
                    .await?;
                // A media item's source writes its metadata when its source
                // field changes, and keeps the stored metadata otherwise.
                if let Some(media) = &media {
                    let mut conn = self.inner.pool.acquire().await?;
                    crate::content::media::fill_metadata(
                        &mut conn,
                        self.file_storage(),
                        media,
                        fields,
                        Some(stored),
                    )
                    .await?;
                }
                (Some(refs), Some(locked), media)
            }
            // A save that gives a title writes it, even one equal to the
            // title it read: judged again under the row lock, it cannot put
            // back a title a concurrent save changed and break a rule. A
            // save that gives a status is judged the same way, even one equal
            // to the status it read: a concurrent unpublish may have cleared
            // what a published item needs.
            None if input.title.is_some() || input.status.is_some() => {
                let mut conn = self.inner.pool.acquire().await?;
                let (definitions, type_rules, _, _) =
                    file_refs::load_type_checks(&mut conn, &existing.item_type, Some(existing.id))
                        .await?;
                drop(conn);
                let locked = crate::content::item_checks::check_title_change(
                    definitions,
                    std::sync::Arc::new(type_rules),
                    stored,
                    titles,
                )?;
                (None, locked, None)
            }
            None => (None, None, None),
        };
        if first {
            crate::content::item_checks::test_hooks::after_first_check().await;
        }

        // A stage or forward save given back only what the fill read leaves
        // those to the revision it reads under the row lock, which may be newer.
        if in_stage.is_some() || forward {
            if input.title.is_some() && input.title == filled_title {
                input.title = None;
            }
            if input.fields.is_some() && input.fields == filled_fields {
                input.fields = None;
            }
        }

        if let Some(stage) = in_stage {
            let status = input.status.unwrap_or(existing.status);
            let (revision_id, title, fields) = Item::insert_stage_revision_checked(
                &self.inner.pool,
                id,
                stage,
                user.id,
                input.title.as_deref(),
                status,
                input.fields,
                input.log.as_deref(),
                moderated_state.as_deref(),
                base,
                decided_on.as_ref(),
                locked.as_ref(),
                refs.as_ref()
                    .map(|refs| (self.adoption(media.as_ref()), refs)),
                alias,
                uploads,
            )
            .await?;
            if *alias != crate::content::item_alias::AliasWrite::Keep {
                crate::menu::invalidate_config_menus();
            }
            let mut staged = existing;
            staged.title = title;
            staged.fields = fields;
            staged.status = status;
            staged.stage_id = stage;
            info!(item_id = %id, revision_id = %revision_id, stage = %stage, "revision saved in a stage");
            let item_json = told(&staged).context("serialize item")?;
            self.dispatch_item_tap("tap_item_update", staged.kind, &item_json, user)
                .await;
            let mut details = Self::audit_details(&staged);
            details["revision_id"] = serde_json::Value::from(revision_id.to_string());
            details["stage_id"] = serde_json::Value::from(stage.to_string());
            self.audit("update", id, Some(user), details).await;
            return Ok(Some(staged));
        }

        // A draft over a published item: a revision, and nothing else of the
        // item's. The item row, its file references and the search index keep
        // the published revision, and the taps that announce a change to the
        // item do not fire. An address given with the draft is the exception:
        // it is written on the item's row in the draft's own transaction, after
        // the draft's checks, and answers at once, as before addresses were
        // revision values; a refusal of either saves neither, and the draft
        // records it.
        if forward {
            // `forward` is only set inside the moderated branch above, which
            // always assigns `moderated_state` before setting it.
            let state = moderated_state.clone().unwrap_or_default();
            let revision_id = Item::insert_forward_revision_checked(
                &self.inner.pool,
                id,
                user.id,
                input.title.as_deref(),
                input.fields,
                input.log.as_deref(),
                &state,
                decided_on.as_ref(),
                locked.as_ref(),
                expected,
                alias,
                held_first,
                uploads,
            )
            .await?;
            if *alias != crate::content::item_alias::AliasWrite::Keep {
                crate::models::MenuLink::led();
            }
            info!(item_id = %id, revision_id = %revision_id, "a forward revision was saved ahead of the published revision");
            let mut details = Self::audit_details(&existing);
            details["moderation_state"] = serde_json::Value::from(state);
            details["revision_id"] = serde_json::Value::from(revision_id.to_string());
            self.audit("update", id, Some(user), details).await;
            return Ok(Some(existing));
        }

        // Update the item, at the address its type's pattern gives when the
        // save keeps the address.
        let alias = &self.address_of_update(&existing, &input, alias).await?;
        let moves = input.stage_id.is_some();
        // Changes laid over the fields as read are written over no others. What a
        // moderated save was decided on says that already.
        let laid_over = (account.is_some() && decided_on.is_none())
            .then_some(base)
            .flatten();
        let item = Item::update_with_file_refs(
            &self.inner.pool,
            id,
            user.id,
            input,
            alias,
            refs.as_ref(),
            moderated_state.as_deref(),
            decided_on.as_ref(),
            locked.as_ref(),
            Some(self.adoption(media.as_ref())),
            expected.or(laid_over),
            held_first,
            uploads,
            link.then_some(write),
        )
        .await
        .map_err(|e| {
            match laid_over.is_some() && e.is::<crate::models::item::RevisionChanged>() {
                true => MovedSinceRead.into(),
                false => e,
            }
        })?;

        if let Some(ref i) = item {
            if i.kind == crate::content::kind::MEDIA_CODE && row_status == 1 && i.status != 1 {
                match super::media::file_tags(&self.inner.pool, Some(id), None).await {
                    Ok(tags) => crate::edge_cache::purge(tags),
                    // The write is committed, so its files are purged anyway.
                    Err(e) => {
                        warn!(item_id = %id, error = %e, "files to purge not read; purging everything");
                        crate::edge_cache::purge_everything();
                    }
                }
            }
            // The pages that show a media item show what it is now (BG15 part 9).
            if i.kind == crate::content::kind::MEDIA_CODE
                && let Err(e) = self.purge_media_users(id).await
            {
                warn!(item_id = %id, error = %e, "users of a media item not read; purging everything");
                crate::edge_cache::purge_everything();
            }
            // A save of the account too is told of by `update_with_account`.
            if account.is_none() {
                self.profile_saved(i, user).await;
            }
            // tap_item_update is a notification, as tap_item_insert is.
            let item_json = told(i).context("serialize item")?;
            self.dispatch_item_tap("tap_item_update", i.kind, &item_json, user)
                .await;

            // Fire tap_item_update_index so
            // the updated item's searchable vector reflects the new content.
            self.index_item(i, user).await;

            // Invalidate cache
            self.invalidate(id);
            if moves {
                match Item::translation_ids(&self.inner.pool, id).await {
                    Ok(translations) => self.forget_translations(&translations),
                    // The move is committed: forget everything instead.
                    Err(e) => {
                        warn!(item_id = %id, error = %e, "translations not read; clearing the item cache");
                        self.clear_local();
                    }
                }
            }

            info!(item_id = %id, "item updated");
            self.audit("update", id, Some(user), Self::audit_details(i))
                .await;
        }

        Ok(item)
    }

    /// Dispatch `tap_item_update_index` for `item`.
    ///
    /// **OQ-5 / FR-8 Story 3.7 forward-compat:** this dispatch is the extension
    /// point for post-1.0 per-user/per-tier index *scoping* (Cairn) — a plugin
    /// can partition or field-restrict the indexed document per tier here
    /// without a new tap and without an index rebuild. The 1.0 search-result
    /// field enforcement (snippet redaction) rides the read path in
    /// [`Self::filter_search_results`]; this write-path hook is left as the seam
    /// for the ranked-index partitioning that closes the inference channel.
    ///
    async fn index_item(&self, item: &Item, user: &UserContext) {
        // A menu link is in no search and no report of content, nor is a
        // profile, nor a translation, whose original is.
        if matches!(
            item.kind,
            MENU_LINK_CODE | PROFILE_CODE | crate::content::kind::TRANSLATION_CODE
        ) {
            return;
        }
        // Fire the indexing tap (plugins may react to reindex).
        let item_json = match serde_json::to_string(item) {
            Ok(j) => j,
            Err(e) => {
                warn!(item_id = %item.id, error = %e, "failed to serialize item for index tap");
                return;
            }
        };
        self.dispatch_item_tap("tap_item_update_index", item.kind, &item_json, user)
            .await;

        self.update_accessibility_scan(item).await;
    }

    /// Stores how many images in `item`'s rich text have no text alternative
    /// (B251), so the accessibility report reads a count instead of parsing
    /// HTML on every page load. Best-effort, like the search-index
    /// steps around it: a failed write here is logged, not propagated, since
    /// it changes nothing the viewer already saved.
    async fn update_accessibility_scan(&self, item: &Item) {
        let count = super::accessibility_scan::count_missing_alt(&item.fields);
        if let Err(e) = sqlx::query(
            "INSERT INTO item_accessibility (item_id, images_missing_alt) VALUES ($1, $2) \
             ON CONFLICT (item_id) DO UPDATE SET images_missing_alt = EXCLUDED.images_missing_alt",
        )
        .bind(item.id)
        .bind(count)
        .execute(&self.inner.pool)
        .await
        {
            warn!(item_id = %item.id, error = %e, "failed to update the accessibility scan");
        }
    }

    pub(crate) async fn clear_erased_account_caches(&self, user: Uuid, item_types: &[String]) {
        self.clear_cache();
        // The account's media items may have been a site's logo.
        if self.theme_prints(|items| !items.is_empty()) {
            crate::theme::choice::announce();
        }
        self.inner.groups.forget_user(user).await;
        for kind in item_types {
            self.inner.groups.forget_type_everywhere(kind).await;
        }
    }

    pub(crate) async fn notify_account_item_deletes(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        items: &[Item],
        actor: &UserContext,
    ) -> Result<()> {
        let handlers = self
            .inner
            .dispatcher
            .registry()
            .get_handlers("tap_item_delete");
        if handlers.is_empty() {
            return Ok(());
        }
        let mut owners = Vec::new();
        let mut names = Vec::new();
        for item in items {
            // No item tap hears of a tag: its writers send the term taps.
            if item.kind == crate::content::kind::TAG_CODE {
                continue;
            }
            let mut input: serde_json::Value = serde_json::from_str(&told(item)?)?;
            input["account_erasure"] = serde_json::Value::Bool(true);
            for result in self
                .dispatch_item_tap("tap_item_delete", item.kind, &input.to_string(), actor)
                .await
            {
                let authorized = handlers.iter().any(|handler| {
                    let info = &handler.plugin.info;
                    info.name == result.plugin_name
                        && info.capabilities.as_ref().is_some_and(|caps| {
                            caps.host_interfaces
                                .iter()
                                .any(|interface| interface == "timer")
                        })
                });
                if authorized
                    && let Ok(output) = serde_json::from_str::<serde_json::Value>(&result.output)
                    && let Some(timers) = output["cancel_timers"].as_array()
                {
                    for name in timers.iter().filter_map(|value| value.as_str()) {
                        owners.push(result.plugin_name.clone());
                        names.push(name.to_owned());
                    }
                }
            }
        }
        if !names.is_empty() {
            sqlx::query("WITH gone AS (DELETE FROM scheduled_timer t USING unnest($1::text[],$2::text[]) r(owner,name)
                WHERE t.owner=r.owner AND t.name=r.name RETURNING t.run_at)
                SELECT pg_notify($3,(extract(epoch FROM min(run_at))*1000)::bigint::text) FROM gone HAVING count(*)>0")
                .bind(&owners).bind(&names).bind(crate::timer::NOTIFY_CHANNEL).execute(&mut **tx).await?;
        }
        Ok(())
    }

    /// Delete an item with tap_item_delete invocation. A media item goes
    /// whatever uses it, as the kernel's own deletes need (retention, the
    /// command line, a test's cleanup); the deletes a user or a plugin asks
    /// for go through [`Self::delete_unless_used`].
    pub async fn delete(&self, id: Uuid, user: &UserContext) -> Result<bool> {
        self.delete_with(id, user, true).await
    }

    /// [`Self::delete`], refusing a media item a published Live item or an
    /// open stage revision uses with [`super::media_usage::MediaInUse`]: the
    /// generic item delete, its tool and a plugin's `delete-item`. Only the
    /// media library forces it (`media_usage::delete`).
    ///
    /// # Errors
    ///
    /// As [`Self::delete`], and [`super::media_usage::MediaInUse`].
    pub async fn delete_unless_used(&self, id: Uuid, user: &UserContext) -> Result<bool> {
        self.delete_with(id, user, false).await
    }

    /// [`Self::delete`], with `used_media` saying whether a used media item
    /// goes anyway.
    async fn delete_with(&self, id: Uuid, user: &UserContext, used_media: bool) -> Result<bool> {
        Self::refuse_if_too_deep()?;
        // Load item
        let Some(item) = self.load_ordinary(id).await? else {
            return Ok(false);
        };
        // A comment goes with its replies, by its own rule and taps.
        if item.kind == crate::content::kind::COMMENT_CODE {
            return self.delete_comment(id, user).await;
        }
        // A tag leaves its children and its holders by its own rule and taps.
        if item.kind == crate::content::kind::TAG_CODE {
            return self.delete_tag(id, user).await;
        }

        // Check access
        if !self.check_access(&item, "delete", user).await? {
            anyhow::bail!("access denied");
        }
        // Allowed to whoever may delete the account, and done with it alone.
        if item.kind == PROFILE_CODE {
            return Err(super::profile_kind::ProfileRefused::GoesWithAccount.into());
        }
        // A media item checks its uses under its row lock; its files stay.
        if item.kind == crate::content::kind::MEDIA_CODE {
            use super::media_usage::{MediaDelete, MediaInUse};
            return match self.delete_media(&item, user, used_media, false).await? {
                MediaDelete::Deleted(_) => Ok(true),
                MediaDelete::Gone => Ok(false),
                MediaDelete::Used(uses) => Err(MediaInUse(uses).into()),
            };
        }

        // tap_item_delete is a notification: it cannot abort the delete, and
        // what a handler returns is not read (BL-88).
        let item_json = told(&item).context("serialize item")?;
        self.dispatch_item_tap("tap_item_delete", item.kind, &item_json, user)
            .await;

        // Delete from database
        let translations = Item::delete_with_translations(&self.inner.pool, id).await?;
        let deleted = translations.is_some();

        if let Some(translations) = translations {
            // Invalidate cache
            self.invalidate(id);
            self.forget_translations(&translations);
            self.forget_deleted_group(&item.item_type).await;
            info!(item_id = %id, "item deleted");
            self.audit("delete", id, Some(user), Self::audit_details(&item))
                .await;
        }
        // The item's `item_reference` rows are removed by the FK cascade
        // (`ON DELETE CASCADE` on `item_id`) when the item row is deleted above.

        Ok(deleted)
    }

    /// Queue the purge of the pages of the items that use the media item
    /// `media` ([`super::media_usage::purge_users`]).
    async fn purge_media_users(&self, media: Uuid) -> Result<()> {
        let mut conn = self.inner.pool.acquire().await?;
        super::media_usage::purge_users(&mut conn, media).await
    }

    /// Delete the media item `item`, whose delete access the caller decided,
    /// as `user` (BG15 part 9): refused while a published Live item or an open
    /// stage revision uses it unless `force` (the caller decided that the user
    /// may force it). The uses are read once before `tap_item_delete`, so a
    /// refused delete tells no plugin, and again in the delete's transaction
    /// once it holds the media item's row: a reference added meanwhile holds
    /// the row's key, so it has committed, and is seen, or waits and then
    /// fails on the missing target. With `with_files` (the media library's
    /// delete), the rows of its files go in the same transaction, read under
    /// their lock, so a file given to it meanwhile goes too and no other item
    /// can take one; their addresses are queued in `pending_file_erasure`,
    /// which keeps them from being served until their bytes are gone, and
    /// answered for the caller to erase now. Without it (the kernel's own
    /// delete), its files stay, with no media item, for their uploader and
    /// the next item that names them.
    ///
    /// # Errors
    ///
    /// A statement's failure.
    pub async fn delete_media(
        &self,
        item: &Item,
        user: &UserContext,
        force: bool,
        with_files: bool,
    ) -> Result<super::media_usage::MediaDelete> {
        use super::media_usage::{self, MediaDelete};
        let id = item.id;
        if !force {
            let uses = media_usage::uses(&self.inner.pool, id).await?;
            if uses.blocks() {
                return Ok(MediaDelete::Used(uses));
            }
        }
        // tap_item_delete is a notification, as for any item.
        let item_json = told(item).context("serialize item")?;
        self.dispatch_item_tap("tap_item_delete", item.kind, &item_json, user)
            .await;
        let files = super::media::file_tags(&self.inner.pool, Some(id), None).await?;

        let mut tx = self
            .inner
            .pool
            .begin()
            .await
            .context("failed to start media delete")?;
        let held: Option<Uuid> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT id FROM item WHERE id = $1 AND kind = $2{} FOR UPDATE",
            crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(id)
        .bind(crate::content::kind::MEDIA_CODE)
        .fetch_optional(&mut *tx)
        .await
        .context("failed to lock the media item to delete")?;
        if held.is_none() {
            tx.rollback().await?;
            return Ok(MediaDelete::Gone);
        }
        let uses = media_usage::uses_in(&mut tx, id).await?;
        if uses.blocks() && !force {
            tx.rollback().await?;
            return Ok(MediaDelete::Used(uses));
        }
        let users = if uses.any() {
            media_usage::user_tags(&mut tx, id).await?
        } else {
            HashSet::new()
        };
        let owned: Vec<Uuid> = if with_files {
            sqlx::query_scalar(
                "SELECT id FROM file_managed WHERE media_id = $1 ORDER BY id FOR UPDATE",
            )
            .bind(id)
            .fetch_all(&mut *tx)
            .await
            .context("failed to lock the media item's files")?
        } else {
            Vec::new()
        };
        let Some(translations) = Item::delete_taking_in(&mut tx, id).await? else {
            tx.rollback().await?;
            return Ok(MediaDelete::Gone);
        };
        let uris: Vec<String> = if owned.is_empty() {
            Vec::new()
        } else {
            sqlx::query_scalar(
                "WITH gone AS (DELETE FROM file_managed WHERE id = ANY($1) RETURNING uri), \
             queued AS (INSERT INTO pending_file_erasure (uri) SELECT uri FROM gone \
                        ON CONFLICT DO NOTHING) \
             SELECT uri FROM gone ORDER BY uri",
            )
            .bind(&owned)
            .fetch_all(&mut *tx)
            .await
            .context("failed to queue the media item's files for erasure")?
        };
        tx.commit().await.context("failed to commit media delete")?;
        crate::menu::invalidate_config_menus();

        crate::edge_cache::purge(files);
        crate::edge_cache::purge(users);
        self.invalidate(id);
        self.forget_translations(&translations);
        self.forget_deleted_group(&item.item_type).await;
        info!(item_id = %id, "media item deleted");
        self.audit("delete", id, Some(user), Self::audit_details(item))
            .await;
        Ok(MediaDelete::Deleted(uris))
    }

    /// The files `fields` references, for an item of `item_type`, after its
    /// values are put in their canonical shape (`item`: the stored item the write
    /// changes, whose site's type judges it;
    /// [`field_value::canonicalize_field_values`]: a Telephone's `e164`, a
    /// Link without its empty members) and pass the one judgement of a write
    /// ([`crate::content::item_checks::check_item`]: constraints, shape,
    /// cardinality, categories, plugin kinds): `Err` carrying
    /// [`super::InvalidFieldValues`] when they do not. Returned with
    /// them is the check an update runs again under its row lock. `titles`
    /// are the title the write stores and the stored one, which the type's
    /// rules and title constraints judge. `previous` is the stored field map on an update or
    /// revert; a field the write leaves as it was is not judged again. One
    /// read of the type's field definitions serves all three, and the tags the
    /// write names are looked up in one query. See [`file_refs`]. The same
    /// read gives the type's media settings when it is a media type.
    /// ([`crate::content::media`]), returned third, and the name of its kind,
    /// fourth (`None` for a type that is not there, or a write of no fields).
    /// `links` says whether the items its `Link` and `Media` fields name are
    /// looked up now, and who writes: a media item the write adds to a `Media`
    /// field must be one that writer may view ([`Self::unseen_new_media`]).
    pub(super) async fn checked_file_references(
        &self,
        item_type: &str,
        item: Option<Uuid>,
        fields: Option<&mut serde_json::Value>,
        previous: Option<&serde_json::Value>,
        titles: Titles<'_>,
        links: LinkTargets<'_>,
    ) -> Result<(
        FileReferences,
        LockedCheck,
        Option<crate::content::media::MediaTypeSettings>,
        Option<String>,
    )> {
        let Some(fields) = fields else {
            return Ok((
                FileReferences::default(),
                LockedCheck::default(),
                None,
                None,
            ));
        };
        let mut conn = self.inner.pool.acquire().await?;
        let (mut definitions, mut type_rules, media, kind) =
            file_refs::load_type_checks(&mut conn, item_type, item).await?;
        let mut seen = previous.map(std::borrow::Cow::Borrowed);
        if let (LinkTargets::Comment(writer, sent, shown), Some(stored)) = (links, previous) {
            type_rules.shown = shown.cloned().unwrap_or_default();
            // Not held while the decision takes one of its own.
            drop(conn);
            let hidden =
                crate::display::link_targets::hidden_in(self, writer, &definitions, stored).await;
            // A list is kept whatever is sent.
            let (new, kept) = hidden.iter().cloned().partition::<Vec<_>, _>(|name| {
                !stored[name].is_array()
                    && !super::constraints::is_empty(sent.and_then(|sent| sent.get(name)))
            });
            seen = Some(crate::content::item_checks::without(stored, &new));
            (type_rules.unseen, type_rules.kept) = (hidden, kept);
            conn = self.inner.pool.acquire().await?;
        }
        if let LinkTargets::Now(Some(writer)) | LinkTargets::With(writer, _) = links
            && kind.as_deref() == Some(crate::content::kind::MENU_LINK_KIND)
        {
            // Not held while the decision takes one of its own.
            drop(conn);
            self.ask_only_what_is_shown(item_type, item, writer, &mut definitions, &mut type_rules)
                .await;
            conn = self.inner.pool.acquire().await?;
        }
        let previous = seen.as_deref();
        let kinds = self.field_kinds();
        field_value::canonicalize_field_values(fields, &definitions, previous, &kinds);
        // Decided before the check, which then answers for them as for ids that
        // name nothing, with whatever else it refuses.
        let known = match links {
            LinkTargets::With(_, made) => {
                // Whatever field names one, whether it was uploaded for it or not.
                let refused: Vec<_> =
                    super::field_values::link_targets(fields, &definitions, previous)
                        .iter()
                        .filter_map(|target| {
                            let named = super::field_values::NamedItem {
                                kind: super::kind::MEDIA_CODE,
                                item_type: made.get(&target.item)?.clone(),
                            };
                            target.problem(Some(&named))
                        })
                        .collect();
                if !refused.is_empty() {
                    return Err(super::InvalidFieldValues(refused).into());
                }
                made.keys().copied().collect()
            }
            _ => HashSet::new(),
        };
        let (conn, unseen) = match links {
            LinkTargets::Now(Some(writer))
            | LinkTargets::With(writer, _)
            | LinkTargets::Comment(writer, ..)
                if crate::content::media_field::ids_in(fields, &definitions)
                    .next()
                    .is_some() =>
            {
                // Not held while the decision takes one of its own.
                drop(conn);
                let unseen = self
                    .unseen_new_media(fields, &definitions, previous, writer)
                    .await?;
                (self.inner.pool.acquire().await?, Some(unseen))
            }
            LinkTargets::Now(_) | LinkTargets::With(..) | LinkTargets::Comment(..) => {
                (conn, Some(HashSet::new()))
            }
            LinkTargets::Later => (conn, None),
        };
        let locked = crate::content::item_checks::check_item(
            &self.inner.pool,
            conn,
            &self.inner.dispatcher,
            &self.inner.tap_services,
            &kinds,
            definitions,
            std::sync::Arc::new(type_rules),
            fields,
            previous,
            titles,
            unseen.as_ref(),
            &known,
        )
        .await?;
        // Leading to a file's address is not having the file: a menu link says
        // where it leads, and the file stays as public as it was.
        let refs = match fields.as_object() {
            Some(all) if kind.as_deref() == Some(crate::content::kind::MENU_LINK_KIND) => {
                let mut held = all.clone();
                held.remove(super::menu_link_kind::LINK);
                file_refs::extract_file_references(&held.into(), locked.definitions())
            }
            _ => file_refs::extract_file_references(fields, locked.definitions()),
        };
        Ok((refs, locked, media, kind))
    }

    /// Take out of the checks of a menu link that it has a value `writer` cannot give on
    /// its form: that of a field with the name of a control of it, and of one a limit
    /// keeps from them ([`super::menu_link_kind::added_fields`]). A field of a link is
    /// asked for where a person can see that it is.
    async fn ask_only_what_is_shown(
        &self,
        item_type: &str,
        item: Option<Uuid>,
        writer: &UserContext,
        definitions: &mut [trovato_sdk::types::FieldDefinition],
        rules: &mut super::rules::TypeRules,
    ) {
        use super::menu_link_kind::{KERNEL_FIELDS, takes_name};
        use super::rules::TypeRule;
        // A rule that names the title means the link's own, which is on the form. A field
        // of that name is not.
        for field in definitions.iter_mut() {
            field.required &= !takes_name(item_type, &field.field_name);
        }
        let asked: Vec<String> = definitions
            .iter()
            .filter(|field| field.required)
            .map(|field| field.field_name.clone())
            .chain(rules.rules.iter().flat_map(|rule| match rule {
                TypeRule::AtLeastOne(names) => names.clone(),
                TypeRule::RequiredWhen(rule) => vec![rule.field.clone()],
                TypeRule::Compare(_) => Vec::new(),
            }))
            .filter(|name| !KERNEL_FIELDS.contains(&name.as_str()))
            .collect();
        let (mut not_shown, limited): (Vec<String>, Vec<String>) = asked
            .into_iter()
            .partition(|name| takes_name(item_type, name) && name != super::rules::TITLE);
        if !limited.is_empty() {
            let block = match item {
                Some(id) => self.field_access_block(id, writer).await,
                None => None,
            };
            for operation in ["view", "edit"] {
                let allowed = self
                    .field_access_decisions_for(
                        writer,
                        item_type,
                        &limited,
                        operation,
                        block.as_ref(),
                    )
                    .await;
                not_shown.extend(
                    allowed
                        .into_iter()
                        .filter_map(|(name, allowed)| (!allowed).then_some(name)),
                );
            }
        }
        for field in definitions.iter_mut() {
            field.required &= !not_shown.contains(&field.field_name);
        }
        rules.rules.retain(|rule| match rule {
            TypeRule::AtLeastOne(names) => !names.iter().all(|name| not_shown.contains(name)),
            TypeRule::RequiredWhen(rule) => !not_shown.contains(&rule.field),
            TypeRule::Compare(_) => true,
        });
    }

    /// The items a write adds to its `Media` fields that `writer` may not view.
    /// The check refuses them as ids that name nothing: whether one exists, and
    /// what it is, is not theirs to learn. One the field names already in
    /// `previous` is not decided again ([`super::field_values::link_targets`]):
    /// losing sight of a picture does not make its page unsaveable.
    ///
    /// No statement for a write that adds none, or for a writer who sees every
    /// media item of the site; else one for the items and those
    /// [`Self::access_batch`] decides them with.
    ///
    /// # Errors
    ///
    /// The lookup's failure.
    async fn unseen_new_media(
        &self,
        fields: &serde_json::Value,
        definitions: &[trovato_sdk::types::FieldDefinition],
        previous: Option<&serde_json::Value>,
        writer: &UserContext,
    ) -> Result<HashSet<Uuid>> {
        let added: Vec<Uuid> = super::field_values::link_targets(fields, definitions, previous)
            .into_iter()
            .filter(|target| target.media.is_some())
            .map(|target| target.item)
            .collect();
        if added.is_empty()
            || writer.is_admin()
            || crate::access::media::sees_all_media(&crate::access::ViewerFacts::of(writer))
        {
            return Ok(HashSet::new());
        }
        let items = Item::find_by_ids(&self.inner.pool, &added).await?;
        let allowed = self.access_batch(&items, "view", writer).await;
        let unseen: HashSet<Uuid> = items
            .iter()
            .zip(allowed)
            .filter_map(|(item, allowed)| (!allowed).then_some(item.id))
            .collect();
        if !unseen.is_empty() {
            warn!(user_id = %writer.id, "write refused: it names media the user may not view");
        }
        Ok(unseen)
    }

    /// Refuse a write that adds a reference to a file `user` may not be served
    /// ([`Self::can_serve_file`]'s rule). A file the version the save continues
    /// already names (`stored`, with the item's id, on an update) is not
    /// re-decided: losing access to a file does not make an item unsaveable.
    /// Naming the file's media item is not naming the file, and neither is
    /// another stage's version naming it.
    ///
    /// One query for the whole set of files the write names, and one for the
    /// items that already reference them. Administrators pass, as they do every
    /// other write gate; the background principal is decided like anyone, from
    /// its role's grants. Config import does not come through here: it writes
    /// as the `system` account (see `config_storage::direct`).
    pub(super) async fn authorize_new_file_references(
        &self,
        stored: Option<(Uuid, &FileReferences)>,
        refs: &FileReferences,
        user: &UserContext,
    ) -> Result<()> {
        if user.is_admin() || (refs.uris.is_empty() && refs.ids.is_empty()) {
            return Ok(());
        }
        // A file of another site is a file that does not exist here: it is
        // neither refused nor attached (`media::adopt_files` skips it),
        // so a write answers the same whichever site owns the file.
        // A text names a site's file by its public path as well as by its
        // storage key, as `sync_item_file_references` reads it, so a file
        // named either way is decided here.
        let addresses = file_refs::public_addresses(&refs.uris);
        let stored_addresses = stored.map(|(_, refs)| file_refs::public_addresses(&refs.uris));
        let has = |f: &ManagedFile| {
            f.held
                || stored
                    .is_some_and(|(_, refs)| refs.ids.contains(&f.id) || refs.uris.contains(&f.uri))
                || f.public_path
                    .as_ref()
                    .is_some_and(|p| stored_addresses.as_ref().is_some_and(|a| a.contains(p)))
        };
        let new: Vec<ManagedFile> = self
            .managed_files(
                &refs.uris,
                &refs.ids,
                &addresses,
                stored.map(|(id, _)| id),
                None,
            )
            .await?
            .into_iter()
            .filter(|f| crate::tenant_scope::admits(f.tenant_id) && !has(f))
            .collect();
        if new.is_empty() {
            return Ok(());
        }
        let servable = self.servable_files(&new, user).await?;
        if new.iter().any(|f| !servable.contains(&f.id)) {
            warn!(user_id = %user.id, "write refused: it attaches a file the user may not view");
            return Err(WriteDenied::Files.into());
        }
        Ok(())
    }

    /// The managed files named by `uris` or `ids`, or that the request's site
    /// serves at one of `addresses` (`/files/...` public paths), each with its
    /// owner and what `saving`, the item being saved, already has, in one
    /// query.
    async fn managed_files(
        &self,
        uris: &[String],
        ids: &[Uuid],
        addresses: &[String],
        saving: Option<Uuid>,
        language: Option<&str>,
    ) -> Result<Vec<ManagedFile>> {
        let sql = match language {
            Some(_) => &MANAGED_FILES_TRANSLATED_SQL,
            None => &MANAGED_FILES_SQL,
        };
        let query = sqlx::query_as(AssertSqlSafe(sql.as_str()))
            .bind(uris)
            .bind(ids)
            .bind(saving)
            .bind(addresses)
            .bind(crate::tenant_scope::tenant());
        let query = match language {
            Some(language) => query.bind(language),
            None => query,
        };
        let mut files: Vec<ManagedFile> = query.fetch_all(&self.inner.pool).await?;
        for file in &mut files {
            self.translate_alt(file);
        }
        Ok(files)
    }

    /// Put the alternative text of the translation read beside `file` over the
    /// media item's own.
    fn translate_alt(&self, file: &mut ManagedFile) {
        if let (Some(words), Some(item_type)) = (file.words.take(), file.media_type.take()) {
            let definitions = self.field_definitions(&item_type);
            crate::content::media::overlay_alt(&mut file.alt, &words, &definitions);
        }
    }

    /// Which of `files` may be streamed to `viewer`: the view rule of the
    /// media items that hold each file ([`crate::access::files`]).
    ///
    /// First the stage: a file that waits on one is served only while the stage
    /// exists, and only to a holder of `use stages`, by that stage's uses.
    ///
    /// Then whether a page every reader of the site may view shows it, which
    /// the statement that read the file already says
    /// ([`crate::aggregate::media_uses`]).
    ///
    /// The viewer administers files ([`crate::file::administers_files`]); or
    /// sees every media item of the site; or is the author of the file's
    /// media item; or may view an item that uses it; or uploaded it, when no
    /// content uses it. A file with no owner is an upload no item uses.
    ///
    /// At most one statement for the whole set, however many items use the
    /// files: a file whose own row decides needs none. Where plugins vote on
    /// item access, the same statement gives the items they are to be asked
    /// about, one at a time until one opens the file. A theme's image is
    /// not decided here: being a site's logo lets anyone fetch a file's bytes
    /// ([`Self::file_access`]), not attach it to an item or see it in one.
    async fn servable_files(
        &self,
        files: &[ManagedFile],
        viewer: &UserContext,
    ) -> Result<HashSet<Uuid>> {
        use crate::access::files::Reading;

        let facts = crate::access::ViewerFacts::of(viewer);
        let mut reading = Reading::Live;
        let administers = crate::file::administers_files(viewer);
        let sees_all = crate::access::media::sees_all_media(&facts);
        // Everyone this is true of may view every item the count counts.
        let reads_public =
            crate::access::decide::has_permission(&facts, crate::access::decide::ACCESS_CONTENT);
        let mut servable = HashSet::new();
        let mut undecided = Vec::new();
        for file in files {
            // A file of another site is never servable, to anyone.
            if !crate::tenant_scope::admits(file.tenant_id) {
                continue;
            }
            // A file that waits on a stage is that stage's readers' alone,
            // whatever else they hold, and nobody's once the stage is gone.
            if file.media_stage_id.is_some() && !(file.stage_exists && viewer.can(USE_STAGES)) {
                continue;
            }
            let theirs = || file.media_author.is_some_and(|a| viewer.is_author(a));
            if administers
                || (file.public && reads_public)
                || (file.media_id.is_some() && sees_all)
                || theirs()
                || (!file.used && viewer.is_author(file.owner_id))
            {
                servable.insert(file.id);
            } else if file.used {
                undecided.push(file.id);
                if file.media_stage_id.is_some() {
                    reading = Reading::Stage;
                }
            }
        }
        if undecided.is_empty() {
            return Ok(servable);
        }

        let group = self.source_group_predicate(viewer).await;
        let plugins_vote = self.plugins_vote_on_access();
        let declared = self.access_fields_sql("item.type", "item.fields");
        // Built from the viewer's grants and the group rules, whose names the
        // query builder escaped, and constants: no raw input.
        let decided: Vec<FileDecision> =
            sqlx::query_as(AssertSqlSafe(crate::access::files::decide_sql(
                &facts,
                group.as_ref(),
                plugins_vote,
                declared.as_deref(),
                reading,
            )))
            .bind(&undecided)
            .bind(viewer.id)
            .bind(facts.signed_in_person())
            .fetch_all(&self.inner.pool)
            .await
            .context("failed to decide who may be served a file")?;
        // An item may use several of the files, or one in several fields.
        let mut asked: HashMap<Uuid, bool> = HashMap::new();
        for row in decided {
            let file = row.file_id;
            if row.open {
                servable.insert(file);
            }
            if servable.contains(&file) {
                continue;
            }
            let Some((source, stage)) = row.undecided() else {
                continue;
            };
            let allowed = match asked.get(&source.id) {
                Some(allowed) => *allowed,
                None => {
                    let id = source.id;
                    // A source that cannot be decided opens nothing.
                    let allowed = match self.region_decision(source, stage, &facts, viewer).await {
                        Ok(decision) => decision.is_some_and(|(_, with)| with),
                        Err(e) => {
                            warn!(item_id = %id, error = %e, "access check failed, denying");
                            false
                        }
                    };
                    asked.insert(id, allowed);
                    allowed
                }
            };
            if allowed {
                servable.insert(file);
            }
        }
        Ok(servable)
    }

    /// The group rules over any item for `viewer` viewing, with no statement:
    /// the viewer's standing in each group is read by the statement the
    /// predicate goes into. As [`Self::listing_group_predicate`], a predicate
    /// that admits nothing when the group types cannot be read.
    async fn source_group_predicate(
        &self,
        viewer: &UserContext,
    ) -> Option<crate::group::GroupPredicate> {
        match self.inner.groups.predicate_in_sql("view", viewer).await {
            // `$2` of the statement that decides files is the viewer's id.
            Ok(predicate) => predicate.map(|p| p.reading_viewer_at("$2")),
            Err(e) => {
                warn!(error = %e, "group rules could not be read; files are served by none");
                Some(crate::group::GroupPredicate::nothing())
            }
        }
    }

    /// FR-8 Story 3.5 — decide whether the file at `uri` may be streamed to
    /// `viewer`, and with which stored type: an uploaded image of the theme the
    /// request's site wears to anyone, unless it waits on a stage, and any
    /// other file as `servable_files` decides. See [`FileAccess`].
    pub async fn file_access(&self, uri: &str, viewer: &UserContext) -> Result<FileAccess> {
        let managed = self
            .managed_files(&[uri.to_string()], &[], &[], None, None)
            .await?;
        self.access_to(managed.into_iter().next(), viewer).await
    }

    /// [`Self::file_access`] for the file a `/files/{path}` request names: the
    /// file stored at `local://{path}`, or the request's site's file served at
    /// `/files/{path}` (`file_managed.public_path`, hosted tenancy S16), the
    /// second first. One statement either way, so a request costs what it
    /// did. [`FileAccess::Allowed`] carries the storage key to read.
    pub async fn file_access_at(&self, path: &str, viewer: &UserContext) -> Result<FileAccess> {
        let address = crate::file::prefix::public_path_of(path);
        let mut files = self
            .managed_files(
                &[format!("local://{path}")],
                &[],
                std::slice::from_ref(&address),
                None,
                None,
            )
            .await?;
        // The site's own file at that address answers before any file whose
        // storage key it is.
        let at = files
            .iter()
            .position(|f| f.public_path.as_deref() == Some(address.as_str()))
            .unwrap_or(0);
        let file = (at < files.len()).then(|| files.swap_remove(at));
        self.access_to(file, viewer).await
    }

    /// Whether `viewer` may be streamed `file`: see [`FileAccess`].
    async fn access_to(
        &self,
        file: Option<ManagedFile>,
        viewer: &UserContext,
    ) -> Result<FileAccess> {
        let Some(file) = file else {
            // Not a managed file — no ownership/reference model to enforce.
            return Ok(FileAccess::Unmanaged);
        };
        // The stage is asked first: a file that waits on one is its readers'.
        let theme_image = file.media_stage_id.is_none() && self.is_theme_image(&file).await?;
        let allowed = theme_image
            || self
                .servable_files(std::slice::from_ref(&file), viewer)
                .await?
                .contains(&file.id);
        Ok(if allowed {
            FileAccess::Allowed {
                filemime: file.filemime,
                theme_image,
                uri: file.uri,
            }
        } else {
            FileAccess::Denied
        })
    }

    /// FR-8 Story 3.5 — whether the file at `uri` may be streamed to `viewer`
    /// ([`Self::file_access`] without the type). An **unmanaged** path (no
    /// `file_managed` row) is not access-controlled here and serves as before.
    /// `false` maps to the surface's not-found posture (404), leaking no
    /// existence.
    pub async fn can_serve_file(&self, uri: &str, viewer: &UserContext) -> Result<bool> {
        Ok(!matches!(
            self.file_access(uri, viewer).await?,
            FileAccess::Denied
        ))
    }

    /// The managed files `ids` name that `viewer` may be served, keyed by
    /// file id, each `{id, url, filename, mime, size, alt}` as a template reads
    /// it. One query for the files and one for the items using them (the
    /// access rule of [`Self::can_serve_file`]); none at all when `ids` is
    /// empty. A uuid naming no file, or a file the viewer may not fetch, is
    /// left out. The item page resolves every File field it shows through
    /// this, once, and both its `referenced_files` and its rendered fields
    /// read the result. With a `language`, `alt` is what the published
    /// translation of the file's media item says.
    pub async fn servable_files_by_id(
        &self,
        ids: &[Uuid],
        public_url: impl Fn(&str) -> String,
        viewer: &UserContext,
        language: Option<&str>,
    ) -> Result<HashMap<Uuid, serde_json::Value>> {
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        let files = self.managed_files(&[], ids, &[], None, language).await?;
        let servable = self.servable_files(&files, viewer).await?;
        Ok(files
            .iter()
            .filter(|f| servable.contains(&f.id))
            // The page shows what the media item of the file says of it.
            .inspect(|f| f.media_id.into_iter().for_each(crate::edge_cache::tags::record_item))
            .map(|f| (f.id, f.entry(&public_url)))
            .collect())
    }

    /// The managed files `ids` name, for a gather's rows, keyed by file id,
    /// each with those of the items `rows` that use it, themselves or in a
    /// published translation. One query, however many
    /// rows and files. Which rows may show which file is the caller's to
    /// decide, from the items each row already passed access for. A file that
    /// waits on a stage is left out: a row shows what is Live. With a
    /// `language`, `alt` is what the published translation of the file's media
    /// item says.
    pub async fn files_for_rows(
        &self,
        ids: &[Uuid],
        rows: &[Uuid],
        language: Option<&str>,
        public_url: impl Fn(&str) -> String,
    ) -> Result<HashMap<Uuid, RowFile>> {
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        #[derive(sqlx::FromRow)]
        struct Row {
            #[sqlx(flatten)]
            file: ManagedFile,
            referenced_by: Vec<Uuid>,
        }
        let (words, translation) = match language {
            Some(_) => (
                FILE_WORDS,
                "LEFT JOIN item_translation w ON w.item_id = m.id AND w.language = $3 ",
            ),
            None => ("", ""),
        };
        let query = sqlx::query_as(AssertSqlSafe(format!(
            // The rows' references are read once and matched to the files, not
            // looked for again under each file.
            "SELECT f.id, f.owner_id, f.uri, f.public_path, f.filename, f.filemime, f.filesize, \
             {alt} AS alt, f.width, f.height, f.tenant_id, f.media_id, f.media_stage_id, \
             NULL::uuid AS media_author, TRUE AS stage_exists, FALSE AS used, FALSE AS public, \
             FALSE AS held, \
             COALESCE(o.items, '{{}}') AS referenced_by{words} \
             FROM file_managed f \
             LEFT JOIN item m ON m.id = f.media_id AND m.tenant_id = f.tenant_id {translation}\
             LEFT JOIN (SELECT u.media_id, array_agg(DISTINCT u.item_id) AS items FROM ( \
                     SELECT r.target_id AS media_id, r.source_id AS item_id \
                     FROM item_reference r JOIN item s ON s.id = r.source_id \
                      AND s.stage_id = r.stage_id WHERE r.source_id = ANY($2) \
                     UNION ALL SELECT r.target_id, s.host_id \
                     FROM item s JOIN item_reference r ON r.source_id = s.id \
                      AND s.stage_id = r.stage_id \
                     JOIN item o ON o.id = s.host_id \
                     WHERE s.host_id = ANY($2) AND s.kind = 8 AND s.status = 1 \
                      AND translation_shows(o.type, o.tenant_id, r.field) \
                     UNION ALL SELECT w.id, w.id FROM unnest($2) AS w(id)) u \
                 GROUP BY u.media_id) o ON o.media_id = f.media_id \
             WHERE f.id = ANY($1)",
            alt = crate::content::media::alt_sql("m"),
        )))
        .bind(ids)
        .bind(rows);
        let query = match language {
            Some(language) => query.bind(language),
            None => query,
        };
        let mut found: Vec<Row> = query.fetch_all(&self.inner.pool).await?;
        for row in &mut found {
            self.translate_alt(&mut row.file);
        }
        Ok(found
            .into_iter()
            .filter(|r| crate::tenant_scope::admits(r.file.tenant_id))
            .filter(|r| r.file.media_stage_id.is_none())
            .map(|r| {
                let entry = r.file.entry(&public_url);
                (
                    r.file.id,
                    RowFile {
                        referenced_by: r.referenced_by,
                        entry,
                    },
                )
            })
            .collect())
    }

    /// The `CategoryReference` field values of `item`, resolved to their tags,
    /// keyed by field name: `{id, label, slug, url, ancestors}` each, in the
    /// field's order, `ancestors` root first as `{id, label, slug, url}`. One
    /// query for every tag the item names and one recursive query for all
    /// their ancestors, however many tags and levels there are. `url` is
    /// `tag_url(category, slug)` ([`crate::gather::GatherService::tag_url`] on
    /// the item route), null for a tag without a slug or a category no route
    /// lists. A uuid naming no tag is left out, and so is a tag whose category
    /// `visible_category` refuses: the item route passes the category read
    /// rule (`owned_vocabulary::visible_category`), so an owner's category the
    /// viewer may not read shows nothing. Ancestors share their tag's category.
    pub async fn referenced_tags(
        &self,
        item: &Item,
        definitions: &[trovato_sdk::types::FieldDefinition],
        visible_category: impl Fn(&str) -> bool,
        tag_url: impl Fn(&str, &str) -> Option<String>,
    ) -> Result<HashMap<String, Vec<serde_json::Value>>> {
        let tag_fields: Vec<(&str, Vec<Uuid>)> = definitions
            .iter()
            .filter(|d| {
                matches!(
                    d.field_type,
                    trovato_sdk::types::FieldType::CategoryReference(_)
                )
            })
            .map(|d| {
                let mut ids: Vec<Uuid> = Vec::new();
                for id in item
                    .fields
                    .get(&d.field_name)
                    .and_then(serde_json::Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|v| v.as_str()?.trim().parse::<Uuid>().ok())
                {
                    if !ids.contains(&id) {
                        ids.push(id);
                    }
                }
                (d.field_name.as_str(), ids)
            })
            .filter(|(_, ids)| !ids.is_empty())
            .collect();
        let ids: Vec<Uuid> = tag_fields
            .iter()
            .flat_map(|(_, ids)| ids.iter().copied())
            .collect();
        if ids.is_empty() {
            return Ok(HashMap::new());
        }

        let tags: HashMap<Uuid, crate::models::Tag> =
            crate::models::Tag::find_by_ids(&self.inner.pool, &ids)
                .await?
                .into_iter()
                .filter(|t| visible_category(&t.category_id))
                .map(|t| (t.id, t))
                .collect();
        let found: Vec<Uuid> = tags.keys().copied().collect();
        let ancestors = crate::models::Tag::get_ancestors_of(&self.inner.pool, &found).await?;

        let entry = |tag: &crate::models::Tag| {
            serde_json::json!({
                "id": tag.id,
                "label": tag.label,
                "slug": tag.slug,
                "url": tag.slug.as_deref().and_then(|slug| tag_url(&tag.category_id, slug)),
            })
        };
        Ok(tag_fields
            .into_iter()
            .filter_map(|(name, ids)| {
                let entries: Vec<serde_json::Value> = ids
                    .iter()
                    .filter_map(|id| tags.get(id))
                    .map(|tag| {
                        let mut value = entry(tag);
                        value["ancestors"] = ancestors
                            .get(&tag.id)
                            .map(|list| list.iter().map(|a| entry(&a.tag)).collect())
                            .unwrap_or_else(|| serde_json::Value::Array(Vec::new()));
                        value
                    })
                    .collect();
                (!entries.is_empty()).then(|| (name.to_string(), entries))
            })
            .collect())
    }

    /// What `viewer` is shown of `found`, a search made with `visibility` and
    /// `filter`: [`Self::filter_search_results`] of it. When a plugin that guards
    /// fields does not answer for them, a result may be there for a word in a
    /// field that is hidden, so the search is made again on titles alone.
    ///
    /// # Errors
    ///
    /// When the second search fails.
    pub async fn shown_search_results(
        &self,
        search: &crate::search::SearchService,
        mut found: crate::search::SearchResults,
        visibility: &crate::search::SearchVisibility,
        filter: &crate::search::SearchFilter,
        viewer: &UserContext,
    ) -> Result<crate::search::SearchResults> {
        let results = std::mem::take(&mut found.results);
        let (shown, unanswered) =
            field_guards::noting_failures(self.filter_search_results(results, viewer)).await;
        found.results = shown;
        if !unanswered || visibility.titles_only || viewer.is_admin() {
            return Ok(found);
        }
        let titles = crate::search::SearchVisibility {
            titles_only: true,
            ..visibility.clone()
        };
        // The same search, so not counted a second time.
        let mut found = search.search_again(&found, &titles, filter).await?;
        found.results = self.filter_search_results(found.results, viewer).await;
        Ok(found)
    }

    /// FR-8 Story 3.7 — route search results through the shared access seam.
    ///
    /// Search's SQL decides which rows a viewer may see from
    /// [`Self::search_visibility`] and builds `ts_headline` snippets from the
    /// raw long text field, with no field-level access. This runs each result
    /// row through the same seam REST/SSR/gather use: (1) drop any result the
    /// viewer cannot see at the item level (`check_access("view")`), as
    /// defence in depth: a drop means the predicate and `check_access` have
    /// drifted, and is logged; (2) **redact the snippet** (the
    /// `ts_headline` source) for any result whose type denies the viewer that
    /// field under either of its two names, so a restricted field cannot leak
    /// through the highlight.
    /// The field decision is **batched per distinct (type, group context)**
    /// (N+1-free): results of one type in groups where the viewer holds the same
    /// roles share a dispatch; the per-result cost is one `check_access`,
    /// bounded to the page.
    ///
    /// A caller whose results come from a search uses
    /// [`Self::shown_search_results`].
    ///
    /// Per-viewer/per-tier index *scoping* (OQ-5 / Cairn — excluding a
    /// restricted field from the ranked `search_vector` itself, not just the
    /// snippet) is a post-1.0 partitioning concern whose extension point is the
    /// already-dispatched `tap_item_update_index` (in the private `index_item`);
    /// it needs no new dispatch. This method closes the 1.0 leak (visible snippet);
    /// the ranking-inference channel is left for that per-tier index.
    pub async fn filter_search_results(
        &self,
        results: Vec<crate::search::SearchResult>,
        viewer: &UserContext,
    ) -> Vec<crate::search::SearchResult> {
        // Tier 1 — item-level access over each result (bounded to the page).
        // Since B248 the SQL predicate (`search_visibility`) is built to agree
        // with `check_access` by construction, so this loop should never drop
        // a row in ordinary operation; a drop it logs below, because that
        // means the two have drifted apart (or the caller handed in a
        // `SearchVisibility` resolved for a different viewer).
        let mut visible: Vec<crate::search::SearchResult> = Vec::with_capacity(results.len());
        for r in results {
            match self.load(r.id).await {
                Ok(Some(item)) => {
                    if self
                        .check_access(&item, "view", viewer)
                        .await
                        .unwrap_or(false)
                    {
                        visible.push(r);
                    } else {
                        warn!(
                            item_id = %r.id,
                            item_type = %r.item_type,
                            reason = "check_access denied view",
                            "search predicate drift: the search SQL returned a row \
                             check_access denies this viewer; dropping it from the page"
                        );
                    }
                }
                Ok(None) => {} // deleted between the query and this load — not a drift
                Err(e) => {
                    warn!(
                        item_id = %r.id,
                        reason = "load failed",
                        error = %e,
                        "search result could not be loaded for its access check; dropping it"
                    );
                }
            }
        }

        // Tier 2 — redact the snippet where the long text field is denied, one
        // field decision per distinct (type, group context). The snippet is built from that field
        // under either of its two names (BL-21), so a deny on either name has to
        // redact, or the name this type happens to use leaks past a deny on the
        // other.
        let body_names: Vec<String> = crate::content::body_field::BODY_FIELD_NAMES
            .iter()
            .map(|n| (*n).to_string())
            .collect();
        // One decision per distinct (type, group context) of the page (B485b).
        // A comment's text has the one name: the other is no field of it, which
        // is a name nobody is shown and says nothing of the text.
        let mut names_of: HashMap<String, Vec<String>> = HashMap::new();
        for r in &visible {
            if !names_of.contains_key(&r.item_type) {
                let gone = self.undeclared_on(&r.item_type, &body_names).await;
                let mut names = body_names.clone();
                names.retain(|name| !gone.contains(name));
                names_of.insert(r.item_type.clone(), names);
            }
        }
        let rows: Vec<(Uuid, String, Vec<String>)> = visible
            .iter()
            .map(|r| {
                let names = names_of.get(&r.item_type).unwrap_or(&body_names);
                (r.id, r.item_type.clone(), names.clone())
            })
            .collect();
        let decisions = self
            .field_access_decisions_page(viewer, &rows, "view", &ProfileRows::default())
            .await;
        // By the names asked for that row: one that was not asked denies nothing.
        let redact: HashSet<Uuid> = rows
            .iter()
            .zip(&decisions)
            .filter(|((_, _, asked), decisions)| {
                asked
                    .iter()
                    .any(|name| !decisions.get(name.as_str()).copied().unwrap_or(false))
            })
            .map(|((id, ..), _)| *id)
            .collect();
        for r in &mut visible {
            if redact.contains(&r.id) {
                r.snippet = None;
            }
        }

        visible
    }

    /// What `viewer` may be shown by search (B248) — the single statement the
    /// count query and the page query are both built from, so a total can
    /// never count a row the page does not show. `requested_stage_ids` is
    /// [`crate::routes::helpers::read_stages`]'s answer for the request.
    ///
    /// Admits exactly what [`Self::check_access`] allows `viewer` to view on
    /// those stages (B401). When a plugin answers `tap_item_access`, the
    /// search asks the plugins about the matching rows they may decide
    /// ([`crate::search::PluginCheck`]) and both statements take their
    /// answers in, up to [`crate::search::PLUGIN_REGION_LIMIT`] rows; past
    /// that the per page check in [`Self::filter_search_results`] decides
    /// those rows (and logs each one it drops).
    ///
    /// - An administrator bypasses every rule, as the check's first step
    ///   does: every status, on every requested stage. The background principal
    ///   is not an administrator and gets the site rule below.
    /// - Anyone else gets the site rule, [`crate::access::sql::site_rule_sql`],
    ///   built from the same table of role grants the check reads: a
    ///   published item on a stage that is not Internal with `access
    ///   content`, and whatever their role permissions grant on any stage,
    ///   Internal ones included for a signed in viewer. Before B401 an
    ///   Internal stage was dropped for every viewer but an administrator,
    ///   even one `read_stages` had granted it to.
    /// - Group rules (B298b) decide a governed row alone, as in the check.
    pub async fn search_visibility(
        &self,
        viewer: &UserContext,
        requested_stage_ids: &[Uuid],
    ) -> crate::search::SearchVisibility {
        // The viewer's id is bound as `$3`, never written into the text, so
        // every viewer holding the same grants runs the same statement.
        let mut visibility = self
            .item_visibility(viewer, requested_stage_ids, "$3", None)
            .await;
        if !visibility.titles_only {
            visibility.comments = self.comments_read(viewer, false).await;
            // A plugin that did not answer for the comments does not for the items.
            visibility.titles_only = self.hides_every_field(viewer);
        }
        visibility
    }

    /// What of the comments a search reads for `viewer`, of the request's site or of
    /// every site (`every_site`): their entries, which hold no field the site limits to
    /// a role, without the fields a plugin hides. Nothing when that cannot be known: a
    /// comment type cannot be read, or another site's are not this request's to ask
    /// about.
    pub(crate) async fn comments_read(
        &self,
        viewer: &UserContext,
        every_site: bool,
    ) -> crate::search::CommentsRead {
        use crate::search::CommentsRead;
        let sees_all = if every_site {
            viewer.is_network_admin()
        } else {
            viewer.is_admin()
        };
        if sees_all || !(self.field_guard_missing() || self.field_access_is_decided()) {
            return CommentsRead::default();
        }
        let types = match self.inner.content_types.get() {
            Some(types) if !every_site => types.comment_types().await,
            _ => return CommentsRead::Nothing,
        };
        let types = match types {
            Ok(types) => types,
            Err(e) => {
                warn!(error = %e, "comment types could not be read; a search reads no comment");
                return CommentsRead::Nothing;
            }
        };
        let mut hidden = std::collections::BTreeMap::new();
        for comment_type in types {
            let name = comment_type.machine_name;
            let Some(limited) = self.limits_of(&name, "view").await else {
                return CommentsRead::Nothing;
            };
            let mut asked: Vec<String> = comment_type
                .fields
                .into_iter()
                .map(|f| f.field_name)
                .chain(["body".to_string()])
                .filter(|field| !limited.contains(field))
                .collect();
            asked.sort();
            asked.dedup();
            let fields: Vec<String> = self
                .field_access_decisions(viewer, &name, &asked, "view")
                .await
                .into_iter()
                .filter(|(_, seen)| !seen)
                .map(|(field, _)| field)
                .collect();
            if !fields.is_empty() {
                hidden.insert(name, fields);
            }
        }
        CommentsRead::Without(hidden)
    }

    /// What `viewer` may see of the media library (B437): their own
    /// uploads, and the files of the media items they may view, on the
    /// stages [`crate::routes::helpers::read_stages`] gave the request.
    ///
    /// The item part is search's rule ([`Self::search_visibility`]): the
    /// same stage list, site rule and group predicate, built once here and
    /// carried by [`crate::file::MediaScope::VisibleTo`]. When a plugin
    /// answers `tap_item_access`, the plugins are asked once about the rows
    /// they may decide among items that use a media item, as
    /// search asks them (`SearchVisibility::item_rule_with_plugins`).
    pub async fn media_viewer(
        &self,
        viewer: &UserContext,
        requested_stage_ids: &[Uuid],
    ) -> crate::file::MediaViewer {
        // The media statements bind the viewer's id at `$1` and the stage
        // list at `$2`.
        let visibility = self
            .item_visibility(viewer, requested_stage_ids, "$1", None)
            .await;
        let item_rule = visibility
            .item_rule_with_plugins(
                &self.inner.pool,
                &format!(
                    "EXISTS (SELECT 1 FROM item_reference r JOIN item m ON m.id = r.target_id \
                  AND m.kind = {} WHERE r.source_id = item.id)",
                    crate::content::kind::MEDIA_CODE
                ),
            )
            .await;
        let facts = crate::access::ViewerFacts::of(viewer);
        crate::file::MediaViewer::new(&facts, visibility.stage_ids, &item_rule)
    }

    /// [`Self::search_visibility`] with the viewer's id bound at
    /// `author_param` in the site rule, for a listing of `item_types`
    /// (`None` meaning every type): no group predicate when no group type
    /// governs any of them.
    pub(crate) async fn item_visibility(
        &self,
        viewer: &UserContext,
        requested_stage_ids: &[Uuid],
        author_param: &str,
        item_types: Option<&[String]>,
    ) -> crate::search::SearchVisibility {
        use crate::search::SearchVisibility;

        if viewer.is_admin() {
            return SearchVisibility {
                admin_bypass: true,
                stage_ids: requested_stage_ids.to_vec(),
                own_unpublished_author: None,
                group: None,
                site_rule: None,
                plugins: None,
                titles_only: false,
                comments: Default::default(),
            };
        }

        // LIVE_STAGE_ID is always Public (`Stage::update` refuses to change
        // it), so a request for Live alone never needs the lookup. The
        // anonymous visitor is refused every Internal stage, so those are
        // left out of their query altogether.
        let (stage_ids, internal) = if requested_stage_ids.iter().all(|id| *id == LIVE_STAGE_ID) {
            (requested_stage_ids.to_vec(), Vec::new())
        } else {
            match self.stage_view().await {
                Ok(view) => {
                    let known: Vec<&Stage> = requested_stage_ids
                        .iter()
                        .filter_map(|id| view.stage(*id))
                        .collect();
                    let internal: Vec<Uuid> = known
                        .iter()
                        .filter(|s| s.visibility == StageVisibility::Internal)
                        .map(|s| s.id)
                        .collect();
                    let stage_ids: Vec<Uuid> = known
                        .iter()
                        .filter(|s| viewer.authenticated || !internal.contains(&s.id))
                        .map(|s| s.id)
                        .collect();
                    (stage_ids, internal)
                }
                Err(e) => {
                    warn!(error = %e, "stage lookup failed for search, restricting to Live");
                    (vec![LIVE_STAGE_ID], Vec::new())
                }
            }
        };

        let facts = crate::access::ViewerFacts::of(viewer);
        let site_rule = crate::access::sql::site_rule_sql(&facts, "view", &internal, author_param);
        // Search's rows are content alone (the media kind is not searchable),
        // so only the content rule's own author read counts here.
        let own_unpublished_author = site_rule.content_reads_author().then_some(viewer.id);

        // Group rules (B298b) inside both statements, so a grouped item the
        // viewer may not see is neither shown nor counted, and one a group
        // grants them is found.
        let group = self.listing_group_predicate(viewer, item_types).await;

        // Plugins answer per row; search asks them about the rows they may
        // decide, once per search, when one answers at all.
        let plugins = self
            .inner
            .dispatcher
            .registry()
            .has_tap("tap_item_access")
            .then(|| crate::search::PluginCheck {
                region: crate::access::sql::plugin_region_sql(&facts, "view", &internal),
                fields_sql: crate::access::sql::declared_fields_sql(
                    "item.type",
                    "item.fields",
                    &self.access_field_declarations(),
                ),
                judge: std::sync::Arc::new(SearchPluginJudge {
                    items: self.clone(),
                    viewer: viewer.clone(),
                }),
            });

        SearchVisibility {
            admin_bypass: false,
            stage_ids,
            own_unpublished_author,
            group,
            site_rule: Some(site_rule),
            plugins,
            titles_only: self.hides_every_field(viewer),
            comments: Default::default(),
        }
    }

    /// Check if a user has access to perform an operation on an item.
    ///
    /// The rule is [`crate::access::decide_item_access`], a pure function
    /// (B401); this gathers its facts ([`Self::access_facts`]) and returns
    /// its answer. Its steps, in order:
    /// 1. Admin bypass (always allowed); the background principal is decided
    ///    by the steps below, from its role's grants. Right after it, the
    ///    Kind step: an item of any kind but content is decided by its kind's
    ///    rule alone (for now, denied) and never reaches steps 2 to 6, which
    ///    apply to content items only
    /// 2. Stage visibility — anonymous users are denied on internal stages
    /// 3. Group rules — an item a group type governs is decided by them alone
    /// 4. Published fast-path — a content item, public-stage + published +
    ///    "access content"
    /// 5. Plugin `tap_item_access` — Deny wins, then a grant that reaches the
    ///    item's status (a plain Grant only a published item, the explicit
    ///    unpublished grant any)
    /// 6. Role-based fallback — generic and type-specific permission patterns
    ///
    /// **Design note:** The published-view fast-path (step 4) runs before plugin
    /// dispatch. This means plugins cannot Deny published items on public stages
    /// via `tap_item_access` for "view" operations. This is intentional — it
    /// optimizes the overwhelmingly common case (anonymous/authenticated users
    /// viewing Live content) and matches the CMS convention that "published =
    /// publicly visible." If a plugin needs to restrict specific Live items,
    /// it should use item status (unpublish) rather than access denial. B411
    /// measured asking the plugins for a Deny there: with the stock plugins a
    /// 1,000 item listing went from p50 5.38 ms to 46.68 ms, so it was left
    /// out (see [`crate::access::decide::step_published`]).
    ///
    /// Each plugin's input carries the item's status and the fields it
    /// declared in its manifest's `[access]` table, taken from `item` as
    /// loaded: no extra query (B411).
    pub async fn check_access(
        &self,
        item: &Item,
        operation: &str,
        user: &UserContext,
    ) -> Result<bool> {
        let facts = self
            .gather_access_facts(item, operation, user, None, None, None)
            .await?;
        Ok(crate::access::decide_item_access(&facts).allowed)
    }

    /// Whether group rules let `user` do `operation` to `item`: false where
    /// they deny it or cannot be read, true where they allow it or do not
    /// govern it. No other step of the access rule is asked, so the answer
    /// asks no plugin and may be had while one decides access. Of a translation
    /// it is the answer of its original, which the groups hold, and false when
    /// that one is gone.
    ///
    /// # Errors
    ///
    /// A failed read of the group types.
    pub async fn groups_allow(
        &self,
        item: &Item,
        operation: &str,
        user: &UserContext,
    ) -> Result<bool> {
        use crate::access::{AccessFacts, ItemFacts, StageFacts, ViewerFacts, decide};
        // A translation is in no group: its original is.
        let original;
        let item = if item.kind == crate::content::kind::TRANSLATION_CODE {
            match self.original_of(item.id).await? {
                Some(found) => {
                    original = found;
                    &original
                }
                None => return Ok(false),
            }
        } else {
            item
        };
        let facts = AccessFacts {
            operation: operation.to_string(),
            viewer: ViewerFacts::of(user),
            item: ItemFacts::of(item),
            stage: StageFacts::live(),
            groups: self
                .inner
                .groups
                .access_facts(item, operation, user)
                .await?,
            plugins: Vec::new(),
        };
        Ok(decide::step_bypass(&facts)
            .or_else(|| decide::step_groups(&facts))
            .is_none_or(|d| d.allowed))
    }

    /// The group access rule source (B298a) this service checks with.
    pub fn group_rules(&self) -> &crate::group::GroupRules {
        &self.inner.groups
    }

    /// The group predicate for `user` viewing a listing of `item_types`
    /// (`None` meaning every type), for a listing that runs plain SQL over
    /// the `item` table (B298b): `None` when group rules cannot affect it
    /// (no group types, none governing those types, or the viewer bypasses
    /// them), so that listing's SQL is what it was. When the rules cannot be
    /// read the answer is a predicate that admits nothing grouped or not:
    /// a listing fails closed, as the item check does.
    pub async fn listing_group_predicate(
        &self,
        user: &UserContext,
        item_types: Option<&[String]>,
    ) -> Option<crate::group::GroupPredicate> {
        match self
            .inner
            .groups
            .predicate_expr("view", user, item_types)
            .await
        {
            Ok(p) => p,
            Err(e) => {
                warn!(error = %e, "group rules could not be read; the listing shows nothing");
                Some(crate::group::GroupPredicate::nothing())
            }
        }
    }

    /// Whether group rules can affect any check `user` makes on this site
    /// right now: `false` when they bypass them or the site has no group
    /// types, so a batch caller can skip collecting its rows for
    /// [`Self::group_prefetch`]. An error reading the types answers `true`:
    /// the prefetch then denies what it must.
    pub(crate) async fn groups_may_apply(&self, user: &UserContext) -> bool {
        if crate::group::skips_group_facts(user) {
            return false;
        }
        self.inner
            .groups
            .types()
            .await
            .map_or(true, |set| !set.is_empty())
    }

    /// The group facts for a batch of items about to be checked for
    /// `operation`, in at most one query read through `conn`: none when
    /// group rules cannot affect any of them. `None` entries (rows that
    /// could not be read as items) are skipped.
    pub(crate) async fn group_prefetch(
        &self,
        conn: &mut sqlx::PgConnection,
        items: &[Option<Item>],
        operation: &str,
        user: &UserContext,
    ) -> GroupPrefetch {
        let refs: Vec<&Item> = items.iter().flatten().collect();
        self.group_prefetch_of(conn, &refs, operation, user).await
    }

    /// [`Self::group_prefetch`] over borrowed items.
    async fn group_prefetch_of(
        &self,
        conn: &mut sqlx::PgConnection,
        refs: &[&Item],
        operation: &str,
        user: &UserContext,
    ) -> GroupPrefetch {
        if crate::group::skips_group_facts(user) {
            return GroupPrefetch::Nothing;
        }
        let set = match self.inner.groups.types().await {
            Ok(set) => set,
            Err(e) => {
                warn!(error = %e, "group types could not be loaded; denying grouped items");
                return GroupPrefetch::Failed;
            }
        };
        if set.is_empty() {
            return GroupPrefetch::Nothing;
        }
        match self
            .inner
            .groups
            .facts(conn, &set, refs, operation, user)
            .await
        {
            Ok(facts) => GroupPrefetch::Facts(set, facts),
            Err(e) => {
                warn!(error = %e, "group facts could not be loaded; denying grouped items");
                GroupPrefetch::Failed
            }
        }
    }

    /// The media rule's fact "used by an item the viewer may view"
    /// ([`crate::access::ItemFacts::used_by_viewable`], BG15 part 4), for each
    /// of the media items `media`: those of them that a content item of their
    /// own site, whose own row's values use them (an `item_reference` row on the
    /// source's stage), shows `user`, by the item check. A `Link` to a media
    /// item is no use of it ([`crate::content::references::not_by_link`]).
    ///
    /// Read in pages of sources, each page for every media item not decided
    /// yet, so the statements do not grow with `media`. Each page is one
    /// statement that reads the reference rows and the source rows together, so
    /// a source is decided as it was when it used the media item, and one batch
    /// of item checks ([`Self::access_batch`]: the group facts and stages read
    /// once for the page). A page that cannot be read counts as no visible
    /// source.
    async fn media_used_by_viewable(&self, media: &[Uuid], user: &UserContext) -> HashSet<Uuid> {
        // Sources read of one media item at a time, and of all of them, about.
        const PAGE: usize = 100;
        const ROWS: usize = 1_000;
        const LEAST: usize = 4;
        #[derive(sqlx::FromRow)]
        struct Use {
            used: Uuid,
            #[sqlx(flatten)]
            source: Item,
        }
        let mut found = HashSet::new();
        // Each media item not decided yet, and the last source read of it.
        let mut left: Vec<(Uuid, Uuid)> = media.iter().map(|id| (*id, Uuid::nil())).collect();
        while !left.is_empty() {
            let page = (ROWS / left.len()).clamp(LEAST, PAGE);
            let (ids, after): (Vec<Uuid>, Vec<Uuid>) = left.iter().copied().unzip();
            let uses: Vec<Use> = match sqlx::query_as(AssertSqlSafe(format!(
                "SELECT m.used, s.* FROM unnest($1::uuid[], $2::uuid[]) AS m(used, after) \
                 JOIN item t ON t.id = m.used \
                 CROSS JOIN LATERAL ( \
                 SELECT DISTINCT ON (s.id) s.id, s.current_revision_id, s.type, s.title, \
                 s.author_id, s.status, s.created, s.changed, s.promote, s.sticky, s.fields, \
                 s.stage_id, s.language, s.item_group_id, s.retention_days, s.comment_mode, \
                 s.kind \
                 FROM item_reference r \
                 JOIN item s ON s.id = r.source_id AND s.stage_id = r.stage_id \
                 WHERE r.target_id = m.used AND r.tenant_id = t.tenant_id \
                   AND s.tenant_id = t.tenant_id AND s.kind = 0 AND r.source_id > m.after \
                   AND {} \
                 ORDER BY s.id LIMIT $3) s",
                crate::content::references::not_by_link("s", "r")
            )))
            .bind(&ids)
            .bind(&after)
            .bind(i64::try_from(page).unwrap_or(i64::MAX))
            .fetch_all(&self.inner.pool)
            .await
            {
                Ok(uses) => uses,
                Err(e) => {
                    warn!(error = %e, "media usage could not be read; denying");
                    return found;
                }
            };
            let mut read: HashMap<Uuid, (usize, Uuid)> = HashMap::new();
            let mut of_source: HashMap<Uuid, Vec<Uuid>> = HashMap::new();
            let mut sources: Vec<Item> = Vec::new();
            for Use { used, source } in uses {
                let (rows, last) = read.entry(used).or_insert((0, Uuid::nil()));
                *rows += 1;
                *last = source.id.max(*last);
                let uses = of_source.entry(source.id).or_default();
                if uses.is_empty() {
                    sources.push(source);
                }
                uses.push(used);
            }
            // A source is content, so these checks never come back here.
            let allowed = self.access_batch(&sources, "view", user).await;
            for (source, allowed) in sources.iter().zip(allowed) {
                if allowed && let Some(uses) = of_source.get(&source.id) {
                    found.extend(uses);
                }
            }
            left = read
                .into_iter()
                .filter(|(id, (rows, _))| *rows == page && !found.contains(id))
                .map(|(id, (_, last))| (id, last))
                .collect();
        }
        found
    }

    /// [`Self::media_used_by_viewable`] for the media items of a batch whose
    /// view turns on it. `None` when no more than one's does, which its own
    /// check then reads.
    async fn media_used_prefetch(
        &self,
        items: &[Item],
        operation: &str,
        user: &UserContext,
    ) -> Option<HashSet<Uuid>> {
        use crate::access::{
            AccessFacts, GroupAccessFacts, ItemFacts, StageFacts, ViewerFacts, decide,
        };
        if operation != "view" {
            return None;
        }
        let mut facts: Option<AccessFacts> = None;
        let mut media = Vec::new();
        for item in items {
            if item.kind != crate::content::kind::MEDIA_CODE {
                continue;
            }
            let facts = facts.get_or_insert_with(|| AccessFacts {
                operation: operation.to_string(),
                viewer: ViewerFacts::of(user),
                item: ItemFacts::of(item),
                stage: StageFacts::live(),
                groups: GroupAccessFacts::none(),
                plugins: Vec::new(),
            });
            facts.item = ItemFacts::of(item);
            if decide::step_bypass(facts).is_none()
                && !crate::access::media::step_media(facts).allowed
            {
                media.push(item.id);
            }
        }
        media.sort_unstable();
        media.dedup();
        if media.len() < 2 {
            return None;
        }
        Some(self.media_used_by_viewable(&media, user).await)
    }

    /// The active accounts among those the profiles of `items` are of, for a
    /// batch that views, by a viewer whose answer depends on it. `None` when
    /// there is at most one, or when they could not be read: each is then read
    /// on its own.
    async fn active_accounts_prefetch(
        &self,
        items: &[&Item],
        operation: &str,
        user: &UserContext,
    ) -> Option<HashSet<Uuid>> {
        if operation != "view" || !items.iter().any(|i| i.kind == PROFILE_CODE) {
            return None;
        }
        let reads = user.can(crate::access::profile::ACCESS_USER_PROFILES)
            && !user.can(crate::access::profile::ADMINISTER_USERS);
        let accounts: Vec<Uuid> = items
            .iter()
            .filter(|i| i.kind == PROFILE_CODE)
            .map(|i| i.author_id)
            .collect();
        if user.is_admin() || !reads || accounts.len() < 2 {
            return None;
        }
        match self.active_accounts(&accounts).await {
            Ok(active) => Some(active),
            Err(e) => {
                warn!(error = %e, "the accounts of a batch of profiles could not be read");
                None
            }
        }
    }

    /// Those of `accounts` that are active, on the request's site.
    async fn active_accounts(&self, accounts: &[Uuid]) -> Result<HashSet<Uuid>> {
        let active: Vec<Uuid> =
            sqlx::query_scalar(sqlx::AssertSqlSafe(crate::tenant_scope::scoped_sql(
                "SELECT id FROM users WHERE id = ANY($1) AND status = 1 /*TENANT*/",
            )))
            .bind(accounts)
            .fetch_all(&self.inner.pool)
            .await
            .context("failed to read the accounts of profiles")?;
        Ok(active.into_iter().collect())
    }

    /// What the media items, the comments and the profiles of `items` are
    /// viewed through.
    async fn viewed_through(
        &self,
        items: &[Item],
        operation: &str,
        user: &UserContext,
    ) -> ViewedThrough {
        let refs: Vec<&Item> = items.iter().collect();
        ViewedThrough {
            media: self.media_used_prefetch(items, operation, user).await,
            comments: self.comments_prefetch(&refs, operation, user).await,
            accounts: self.active_accounts_prefetch(&refs, operation, user).await,
        }
    }

    /// What the comments among a gather's candidates are viewed through, the
    /// items they are on, and the accounts its profiles are of: read and decided
    /// once for the batch.
    pub(crate) async fn comments_viewed_through(
        &self,
        items: &[Option<Item>],
        user: &UserContext,
    ) -> ViewedThrough {
        let refs: Vec<&Item> = items.iter().flatten().collect();
        ViewedThrough {
            media: None,
            comments: self.comments_prefetch(&refs, "view", user).await,
            accounts: self.active_accounts_prefetch(&refs, "view", user).await,
        }
    }

    /// The comments among `items` that `user` may view as far as the item each
    /// is on and the comments above it say, for a batch that views. `None` when
    /// there is at most one, when the viewer sees them all, or when it could not
    /// be read: each is then read on its own.
    ///
    /// Boxed: the items they are on are a batch of their own, and no comment.
    fn comments_prefetch<'a>(
        &'a self,
        items: &[&Item],
        operation: &str,
        user: &'a UserContext,
    ) -> std::pin::Pin<Box<dyn Future<Output = Option<HashSet<Uuid>>> + Send + 'a>> {
        let ids: Vec<Uuid> = items
            .iter()
            .filter(|i| i.kind == crate::content::kind::COMMENT_CODE)
            .map(|i| i.id)
            .collect();
        if operation != "view" || user.is_admin() || ids.len() < 2 {
            return Box::pin(std::future::ready(None));
        }
        Box::pin(async move {
            match self.comments_on_viewable(&ids, user).await {
                Ok(seen) => Some(seen),
                Err(e) => {
                    warn!(error = %e, "the items of a batch of comments could not be read");
                    None
                }
            }
        })
    }

    /// [`Self::check_access`] with the group facts of the batch `item` came
    /// in already fetched by [`Self::group_prefetch`], and what its comments
    /// are viewed through by [`Self::comments_viewed_through`].
    pub(crate) async fn check_access_prefetched(
        &self,
        item: &Item,
        operation: &str,
        user: &UserContext,
        groups: &GroupPrefetch,
        through: Option<&ViewedThrough>,
    ) -> Result<bool> {
        let facts = self
            .gather_access_facts(item, operation, user, Some(groups), None, through)
            .await?;
        Ok(crate::access::decide_item_access(&facts).allowed)
    }

    /// [`Self::check_access`] with what the comments of the batch `item` came in
    /// are viewed through already read.
    pub(crate) async fn check_access_through(
        &self,
        item: &Item,
        operation: &str,
        user: &UserContext,
        through: &ViewedThrough,
    ) -> Result<bool> {
        let facts = self
            .gather_access_facts(item, operation, user, None, None, Some(through))
            .await?;
        Ok(crate::access::decide_item_access(&facts).allowed)
    }

    /// The facts [`crate::access::decide_item_access`] decides `operation`
    /// on `item` for `user` from, as [`Self::check_access`] gathers them
    /// (B401).
    ///
    /// Each fact that costs a read is read only when the steps before the
    /// one that reads it have not decided, so a check costs what it did
    /// before the rule was pure: an administrator reads nothing, the stage
    /// row is read off Live only, group facts past the stage step, and
    /// plugins are asked only past the published fast path. A fact left
    /// unread keeps a placeholder no step that runs ever reads.
    pub async fn access_facts(
        &self,
        item: &Item,
        operation: &str,
        user: &UserContext,
    ) -> Result<crate::access::AccessFacts> {
        self.gather_access_facts(item, operation, user, None, None, None)
            .await
    }

    /// [`Self::access_facts`] for each of `items`, read as a batch: one group
    /// facts query and one read of the stages for the whole batch, rather
    /// than one of each per item. The same facts, so the same decisions.
    pub async fn access_facts_batch(
        &self,
        items: &[Item],
        operation: &str,
        user: &UserContext,
    ) -> Result<Vec<crate::access::AccessFacts>> {
        crate::shallow::shallow(self.access_facts_batch_boxed(items, operation, user)).await
    }

    /// `access_facts_batch`'s body, boxed by it (`crate::shallow`): once for the
    /// batch, and no item boxes again.
    async fn access_facts_batch_boxed(
        &self,
        items: &[Item],
        operation: &str,
        user: &UserContext,
    ) -> Result<Vec<crate::access::AccessFacts>> {
        let stages = self.stage_view().await?;
        let refs: Vec<&Item> = items.iter().collect();
        let mut conn = self.inner.pool.acquire().await?;
        let groups = self
            .group_prefetch_of(&mut conn, &refs, operation, user)
            .await;
        drop(conn);
        let through = self.viewed_through(items, operation, user).await;
        let mut all = Vec::with_capacity(items.len());
        for item in items {
            all.push(
                self.gather_access_facts_boxed(
                    item,
                    operation,
                    user,
                    Some(&groups),
                    Some(&stages),
                    Some(&through),
                )
                .await?,
            );
        }
        Ok(all)
    }

    /// The item that translation `id` is of, `None` when either is gone.
    async fn original_of(&self, id: Uuid) -> Result<Option<Item>> {
        let original: Option<Uuid> = sqlx::query_scalar("SELECT host_id FROM item WHERE id = $1")
            .bind(id)
            .fetch_optional(&self.inner.pool)
            .await
            .context("failed to read a translation's original")?
            .flatten();
        match original {
            Some(id) => self.load(id).await,
            None => Ok(None),
        }
    }

    /// What the translation rule reads of translation `item` beyond the item
    /// itself: what `user` may do with its original, by the item check. Only what
    /// the operation needs is asked; nothing is read for an original that is gone
    /// or of a kind that is not translated.
    async fn translation_facts(
        &self,
        item: &Item,
        user: &UserContext,
        facts: &mut crate::access::AccessFacts,
    ) -> Result<()> {
        let original = self.original_of(item.id).await?;
        let Some(original) = original.filter(|o| crate::content::kind::translatable(o.kind)) else {
            return Ok(());
        };
        let may = async |operation| Box::pin(self.check_access(&original, operation, user)).await;
        let mut found = crate::access::OriginalFacts {
            content: original.kind == crate::content::kind::CONTENT_CODE,
            ..Default::default()
        };
        match facts.operation.as_str() {
            "view" => {
                found.viewable = may("view").await?;
                if !(found.viewable && facts.item.published) {
                    found.editable = may("edit").await?;
                }
            }
            "delete" => found.deletable = may("delete").await?,
            write if crate::access::translation::TRANSLATION_WRITES.contains(&write) => {
                found.editable = may("edit").await?;
                if !found.editable && found.content && user.can(TRANSLATE_CONTENT) {
                    found.viewable = may("view").await?;
                }
            }
            _ => {}
        }
        facts.item.original = Some(found);
        Ok(())
    }

    fn gather_access_facts<'a>(
        &'a self,
        item: &'a Item,
        operation: &'a str,
        user: &'a UserContext,
        groups: Option<&'a GroupPrefetch>,
        stages: Option<&'a StageView>,
        through: Option<&'a ViewedThrough>,
    ) -> crate::shallow::Shallow<'a, Result<crate::access::AccessFacts>> {
        crate::shallow::shallow(
            self.gather_access_facts_boxed(item, operation, user, groups, stages, through),
        )
    }

    /// `gather_access_facts`'s body, boxed by it (`crate::shallow`).
    async fn gather_access_facts_boxed(
        &self,
        item: &Item,
        operation: &str,
        user: &UserContext,
        groups: Option<&GroupPrefetch>,
        stages: Option<&StageView>,
        through: Option<&ViewedThrough>,
    ) -> Result<crate::access::AccessFacts> {
        use crate::access::{
            AccessFacts, GroupAccessFacts, ItemFacts, StageFacts, ViewerFacts, decide,
        };

        let mut facts = AccessFacts {
            operation: operation.to_string(),
            viewer: ViewerFacts::of(user),
            item: ItemFacts::of(item),
            stage: StageFacts::live(),
            groups: GroupAccessFacts::none(),
            plugins: Vec::new(),
        };

        // Step 1 (bypass) reads the viewer alone.
        if decide::step_bypass(&facts).is_some() {
            return Ok(facts);
        }

        // The Kind step reads the item's kind alone: an item of any kind but
        // content is decided there, and nothing below is read for it (no
        // plugin is asked about it). The media rule reads one fact more, and
        // only when its other branches deny a view: whether an item the
        // viewer may view uses the media item (BG15 part 4).
        // A media item reads its stage first, below, as content does.
        let media = item.kind == crate::content::kind::MEDIA_CODE;
        // A comment item reads its stage first too, and then what the comment
        // rule reads: its host's own answer, or the comment plugins'.
        let comment = item.kind == crate::content::kind::COMMENT_CODE;
        // A tag item reads its stage too, and then its category's owner facts.
        let tag = item.kind == crate::content::kind::TAG_CODE;
        // And a menu link item, then its site and where it leads.
        let link = item.kind == MENU_LINK_CODE;
        // And a translation item, then what the viewer may do with its original.
        let translation = item.kind == crate::content::kind::TRANSLATION_CODE;
        // And a profile item, then whether its account is active.
        let profile = item.kind == PROFILE_CODE;
        // A tile item reads the permission that opens its site's tile screens
        // here, before the Kind step decides it.
        if item.kind == crate::content::kind::TILE_CODE {
            // Boxed: this future is part of every access check's, and so of
            // every write's and page's, whatever the kind.
            Box::pin(self.tile_facts(item, &mut facts)).await;
        }
        if !media
            && !comment
            && !tag
            && !link
            && !translation
            && !profile
            && decide::step_kind(&facts).is_some()
        {
            return Ok(facts);
        }

        // Step 2 reads the stage, from Postgres: a stage change on any
        // server must hold on every server at once. Live is always Public
        // and needs no read. A stage that cannot be found or read must not
        // make an item public: it is Missing, which denies.
        if item.stage_id != LIVE_STAGE_ID {
            let found = match stages {
                Some(view) => Ok(view.stage(item.stage_id).cloned()),
                None => Stage::find_by_id(&self.inner.pool, item.stage_id).await,
            };
            facts.stage = match found {
                Ok(Some(stage)) => StageFacts::of(&stage),
                Ok(None) => {
                    warn!(
                        stage_id = %item.stage_id,
                        item_id = %item.id,
                        "stage not found for item, denying access"
                    );
                    StageFacts::Missing
                }
                Err(e) => {
                    warn!(
                        stage_id = %item.stage_id,
                        item_id = %item.id,
                        error = %e,
                        "failed to resolve stage visibility, denying access"
                    );
                    StageFacts::Missing
                }
            };
        }
        if media {
            if operation == "view" && !crate::access::media::step_media(&facts).allowed {
                facts.item.used_by_viewable = match through.and_then(|t| t.media.as_ref()) {
                    Some(used) => used.contains(&item.id),
                    None => {
                        let used = self.media_used_by_viewable(&[item.id], user).await;
                        used.contains(&item.id)
                    }
                };
            }
            return Ok(facts);
        }
        if link {
            if decide::step_stage(&facts).is_none() {
                self.menu_link_facts(item, user, &mut facts).await;
            }
            return Ok(facts);
        }
        if translation {
            if decide::step_stage(&facts).is_none() {
                self.translation_facts(item, user, &mut facts).await?;
            }
            return Ok(facts);
        }
        if profile {
            // Read only where nothing else opens the profile to a viewer who may
            // open other people's.
            if operation == "view"
                && decide::step_stage(&facts).is_none()
                && user.can(crate::access::profile::ACCESS_USER_PROFILES)
                && !crate::access::profile::step_profile(&facts).allowed
            {
                facts.item.account_active = match through.and_then(|t| t.accounts.as_ref()) {
                    Some(active) => active.contains(&item.author_id),
                    None => match self.active_accounts(&[item.author_id]).await {
                        Ok(active) => active.contains(&item.author_id),
                        Err(e) => {
                            warn!(item_id = %item.id, error = %e, "a profile's account could not be read, denying");
                            false
                        }
                    },
                };
            }
            return Ok(facts);
        }
        if comment {
            // The stage alone may close it, before anything else is asked.
            if decide::step_stage(&facts).is_none() {
                match through.and_then(|t| t.comments.as_ref()) {
                    Some(seen) if operation == "view" => {
                        facts.item.host_viewable = seen.contains(&item.id);
                    }
                    _ => self.comment_access_facts(item, user, &mut facts).await?,
                }
            }
            return Ok(facts);
        }
        if tag {
            if decide::step_stage(&facts).is_none() {
                self.tag_access_facts(item, user, &mut facts, None).await?;
            }
            return Ok(facts);
        }
        if decide::step_stage(&facts).is_some() {
            return Ok(facts);
        }

        // Step 3 reads the group facts (B298a): one query for this item, or
        // the batch's prefetched facts.
        facts.groups = match groups {
            None => match self.inner.groups.access_facts(item, operation, user).await {
                Ok(g) => g,
                Err(e) => {
                    warn!(item_id = %item.id, error = %e, "group access check failed, denying");
                    GroupAccessFacts::Unreadable
                }
            },
            Some(GroupPrefetch::Nothing) => GroupAccessFacts::none(),
            Some(GroupPrefetch::Facts(set, prefetched)) => {
                prefetched.access_facts(set, item, operation, user)
            }
            Some(GroupPrefetch::Failed) => match self.inner.groups.types().await {
                Ok(set)
                    if crate::group::normalize_operation(operation)
                        .is_none_or(|op| !set.may_govern(&item.item_type, op)) =>
                {
                    GroupAccessFacts::none()
                }
                _ => GroupAccessFacts::Unreadable,
            },
        };
        if decide::step_groups(&facts).is_some() || decide::step_published(&facts).is_some() {
            return Ok(facts);
        }

        // Step 5 reads the plugins' `tap_item_access` answers. With no
        // plugin answering the tap there is nothing to ask.
        if !self.plugins_vote_on_access() {
            return Ok(facts);
        }
        facts.plugins = self
            .plugin_verdicts(
                item.stage_id,
                &facts,
                AccessSubject {
                    status: item.status,
                    fields: &item.fields,
                },
                operation,
                user,
            )
            .await?;
        Ok(facts)
    }

    /// Whether a plugin active in the current scope implements
    /// `tap_item_access`, read from the tap registry in memory.
    pub(crate) fn plugins_vote_on_access(&self) -> bool {
        self.inner.dispatcher.registry().has_tap("tap_item_access")
    }

    /// What of the fields at `fields_expr` a statement reads for the access rule
    /// to decide the row of type `type_expr`: what the plugins that decide access
    /// declared ([`crate::access::sql::declared_fields_sql`]), `None` when none
    /// does.
    pub(crate) fn access_fields_sql(&self, type_expr: &str, fields_expr: &str) -> Option<String> {
        self.plugins_vote_on_access()
            .then(|| {
                crate::access::sql::declared_fields_sql(
                    type_expr,
                    fields_expr,
                    &self.access_field_declarations(),
                )
            })
            .flatten()
    }

    /// The item fields the `tap_item_access` plugins declared in their
    /// manifests' `[access]` tables (B411), per item type, every plugin's
    /// together; empty when none declared any. A listing that rebuilds its
    /// rows without their fields selects these
    /// ([`crate::access::sql::declared_fields_sql`]); each plugin is still
    /// sent only its own ([`declared_input_fields`]).
    pub(crate) fn access_field_declarations(
        &self,
    ) -> std::collections::BTreeMap<String, std::collections::BTreeSet<String>> {
        let mut declared: std::collections::BTreeMap<String, std::collections::BTreeSet<String>> =
            std::collections::BTreeMap::new();
        for handler in self
            .inner
            .dispatcher
            .registry()
            .get_handlers("tap_item_access")
            .iter()
        {
            for (item_type, fields) in &handler.plugin.info.access.fields {
                if !fields.is_empty() {
                    declared
                        .entry(item_type.clone())
                        .or_default()
                        .extend(fields.iter().cloned());
                }
            }
        }
        declared
    }

    /// The plugins' `tap_item_access` answers about the item `facts`
    /// describe, on stage `stage_id`. Each plugin is sent the item's status
    /// and the fields of `subject` it declared for the item's type, and no
    /// other field (B411).
    async fn plugin_verdicts(
        &self,
        stage_id: Uuid,
        facts: &crate::access::AccessFacts,
        subject: AccessSubject<'_>,
        operation: &str,
        user: &UserContext,
    ) -> Result<Vec<crate::access::PluginVerdict>> {
        // stage_id and stage_machine_name are Option in the SDK for forward
        // compatibility; the kernel always fills them, since every item has
        // a stage.
        let input = ItemAccessInput {
            item_id: facts.item.id,
            item_type: facts.item.item_type.clone(),
            author_id: facts.item.author_id,
            operation: operation.to_string(),
            user_id: user.id,
            user_authenticated: user.authenticated,
            user_permissions: user.permissions.clone(),
            stage_id: Some(stage_id),
            stage_machine_name: facts.stage.machine_name().map(str::to_string),
            status: Some(subject.status),
            fields: std::collections::BTreeMap::new(),
        };
        let input_json = serde_json::to_string(&input).context("serialize access input")?;
        let state = self.tap_state(user);

        // A plugin that declared no field for the type gets the shared
        // input; one that did gets its own, with those fields alone.
        let item_type = facts.item.item_type.as_str();
        let input_for = |info: &crate::plugin::PluginInfo| {
            use std::borrow::Cow;
            // Only content reaches the plugins: every other kind is decided
            // by its own rule before them, whatever the manifest names.
            let kind = crate::content::kind::CONTENT_KIND;
            if info.access.fields_for(item_type).is_empty() {
                return super::item_taps::payload_for(info, kind, &input_json);
            }
            let mut own = input.clone();
            own.fields = declared_input_fields(&info.access, item_type, subject.fields);
            // A map of strings to JSON values always serializes; were it
            // not to, the plugin gets no field rather than another's.
            let own = serde_json::to_string(&own).unwrap_or_else(|_| input_json.clone());
            super::item_taps::payload_for(info, kind, &own).map(|j| Cow::Owned(j.into_owned()))
        };

        // Invoke tap_item_access, with the re-entrancy marker set: a handler
        // calling item-api would ask for another decision (see `reentry`).
        let outcomes = reentry::deciding_access(self.inner.dispatcher.dispatch_each(
            "tap_item_access",
            input_for,
            state,
        ))
        .await;
        // A plugin that declared fields for this type decides from them; if
        // its call fails (a declared value too large for its input, a trap)
        // it cannot have said no, so it counts as a Deny. A plugin that reads
        // no field keeps the rule every tap has: a failed call is no answer.
        let handlers = self
            .inner
            .dispatcher
            .registry()
            .get_handlers("tap_item_access");
        let declaring: std::collections::HashSet<&str> = handlers
            .iter()
            .filter(|h| !h.plugin.info.access.fields_for(item_type).is_empty())
            .map(|h| h.plugin.info.name.as_str())
            .collect();
        let mut failed_closed = Vec::new();
        let results: Vec<crate::tap::TapResult> = outcomes
            .into_iter()
            .filter_map(|o| {
                if o.output.is_none() && declaring.contains(o.plugin_name.as_str()) {
                    warn!(
                        plugin = %o.plugin_name,
                        item_id = %facts.item.id,
                        "tap_item_access failed for a plugin that reads declared fields; denying"
                    );
                    failed_closed.push(crate::access::PluginVerdict::Deny);
                }
                o.ok()
            })
            .collect();
        let grant_counts = crate::access::decide::plugin_grant_counts(facts);
        Ok(failed_closed
            .into_iter()
            .chain(
                results
                    .iter()
                    .map(|r| plugin_verdict(r, grant_counts, operation)),
            )
            .collect())
    }

    /// Where the plugins change the item check's answer to `viewer` viewing
    /// `rows`, rows no group governs and the published fast path leaves
    /// open: [`crate::access::decide_item_access`] over each row's facts,
    /// once with the plugins' answers and once without (B401). A row that
    /// cannot be decided counts as denied: a list of filter options drawn
    /// from these rows (B436) has no later check of its own.
    fn search_plugin_correction<'a>(
        &'a self,
        rows: Vec<crate::search::RegionRow>,
        viewer: &'a UserContext,
    ) -> crate::shallow::Shallow<'a, crate::search::PluginCorrection> {
        crate::shallow::shallow(self.search_plugin_correction_boxed(rows, viewer))
    }

    /// `search_plugin_correction`'s body, boxed by it (`crate::shallow`).
    async fn search_plugin_correction_boxed(
        &self,
        rows: Vec<crate::search::RegionRow>,
        viewer: &UserContext,
    ) -> crate::search::PluginCorrection {
        use crate::access::{StageFacts, ViewerFacts};

        let mut correction = crate::search::PluginCorrection::default();
        let stages = match self.stage_view().await {
            Ok(v) => v,
            Err(e) => {
                warn!(error = %e, "stage lookup failed; the rows plugins may decide are left out");
                correction.denied = rows.into_iter().map(|row| row.id).collect();
                return correction;
            }
        };
        let viewer_facts = ViewerFacts::of(viewer);
        for row in rows {
            let stage = if row.stage_id == LIVE_STAGE_ID {
                StageFacts::live()
            } else {
                match stages.stage(row.stage_id) {
                    Some(stage) => StageFacts::of(stage),
                    None => {
                        correction.denied.push(row.id);
                        continue;
                    }
                }
            };
            let id = row.id;
            match self
                .region_decision(row, stage, &viewer_facts, viewer)
                .await
            {
                Ok(Some((false, true))) => correction.granted.push(id),
                Ok(Some((true, false))) => correction.denied.push(id),
                Ok(_) => {}
                Err(e) => {
                    warn!(item_id = %id, error = %e, "plugin access answers could not be asked");
                    correction.denied.push(id);
                }
            }
        }
        correction
    }

    /// Whether `viewer` may view `row`, an item no group governs and the
    /// published fast path leaves open, without the plugins' answers and with
    /// them. `None` for a row of a kind but content, which the Kind step has
    /// decided and no plugin is asked about.
    async fn region_decision(
        &self,
        row: crate::search::RegionRow,
        stage: crate::access::StageFacts,
        viewer_facts: &crate::access::ViewerFacts,
        viewer: &UserContext,
    ) -> Result<Option<(bool, bool)>> {
        use crate::access::{AccessFacts, GroupAccessFacts, ItemFacts, decide_item_access};

        let mut facts = AccessFacts {
            operation: "view".to_string(),
            viewer: viewer_facts.clone(),
            item: ItemFacts {
                id: row.id,
                item_type: row.item_type,
                author_id: row.author_id,
                published: row.status == 1,
                kind: row.kind,
                used_by_viewable: false,
                host_viewable: false,
                tag_owned: false,
                owner_permission: false,
                menu_permission: None,
                target_viewable: false,
                original: None,
                tile_permission: None,
                account_active: false,
            },
            stage,
            groups: GroupAccessFacts::none(),
            plugins: Vec::new(),
        };
        if crate::access::decide::step_kind(&facts).is_some() {
            return Ok(None);
        }
        let without = decide_item_access(&facts).allowed;
        facts.plugins = self
            .plugin_verdicts(
                row.stage_id,
                &facts,
                AccessSubject {
                    status: row.status,
                    fields: &row.fields,
                },
                "view",
                viewer,
            )
            .await?;
        Ok(Some((without, decide_item_access(&facts).allowed)))
    }

    /// Hash a user's permission set into the compact `perm_hash` used in the
    /// field-access cache key. Sorting first makes the hash order-independent so
    /// two users with the same permissions (in any order) share cache entries;
    /// a permission change yields a different hash ⇒ an immediate cache miss.
    fn perm_hash(user: &UserContext) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut perms = user.permissions.clone();
        perms.sort_unstable();
        let mut hasher = std::hash::DefaultHasher::new();
        perms.hash(&mut hasher);
        hasher.finish()
    }

    /// The field-access cache key for one decision.
    ///
    /// Keyed on the **viewer**, not only on their permission set: the payload a
    /// plugin receives ([`FieldAccessUser`]) carries `user_id` and
    /// `authenticated` as well as `permissions`, and nothing stops a plugin
    /// reading them. The documented contract asks a plugin to decide from
    /// the viewer, the type, the field, the operation and the item block alone,
    /// and the in-tree reference plugin does, but a contract is not an
    /// enforcement. With the key on the permission hash alone, one plugin
    /// author taking the payload at face value meant one user's answer was
    /// served to every other user holding the same permissions for up to five
    /// minutes, an anonymous visitor and a logged-in user with the same
    /// effective set included.
    ///
    /// Every anonymous viewer carries the nil id and `authenticated = false`,
    /// so they still share entries with each other, which is where the cache
    /// does most of its work.
    ///
    /// The item block is part of the key (B485b), by a digest of its
    /// content (`-` when the decision is about no item), so two items whose
    /// groups or whose viewer roles differ never share an entry, while two
    /// items in the same groups do. This changes every key: entries made by an
    /// earlier release are not read, and the cache is in memory, so nothing is
    /// migrated.
    fn field_access_cache_key(
        user: &UserContext,
        item_type: &str,
        field: &str,
        operation: &str,
        item: Option<&FieldAccessItem>,
    ) -> (Option<Uuid>, String) {
        Self::field_access_cache_key_with(
            user,
            item_type,
            field,
            operation,
            &Self::block_digest(item),
        )
    }

    /// A digest of an item block, wide enough that two blocks never share a
    /// key by chance; `-` when the decision is about no item. Taken once per
    /// batch and reused for every field's key.
    fn block_digest(item: Option<&FieldAccessItem>) -> String {
        use sha2::{Digest, Sha256};
        use std::fmt::Write as _;
        let Some(item) = item else {
            return "-".to_string();
        };
        let json = serde_json::to_string(item).unwrap_or_default();
        let digest = Sha256::digest(json.as_bytes());
        let mut out = String::with_capacity(32);
        for b in digest.iter().take(16) {
            let _ = write!(out, "{b:02x}");
        }
        out
    }

    /// [`Self::field_access_cache_key`] with the block digest already taken.
    fn field_access_cache_key_with(
        user: &UserContext,
        item_type: &str,
        field: &str,
        operation: &str,
        block: &str,
    ) -> (Option<Uuid>, String) {
        let perm_hash = Self::perm_hash(user);
        let authenticated = u8::from(user.authenticated);
        // Per site: a plugin's field rules may read its per site variables
        // (hosted tenancy part 4).
        (
            crate::tenant_scope::tenant(),
            format!(
                "{perm_hash:x}:{}:{authenticated}:{item_type}:{field}:{operation}:{block}",
                user.id
            ),
        )
    }

    /// Decide access for a **batch** of fields about a type alone, with no
    /// item at hand: [`Self::field_access_decisions_for`] with no item block.
    ///
    /// For a decision about a real item use [`Self::field_access_decisions_of`]
    /// or one of its siblings, which send the item's group context.
    pub async fn field_access_decisions(
        &self,
        user: &UserContext,
        item_type: &str,
        field_names: &[String],
        operation: &str,
    ) -> HashMap<String, bool> {
        self.field_access_decisions_for(user, item_type, field_names, operation, None)
            .await
    }

    /// The fields of `item_type` whose `operation` is limited; `None` when the
    /// type could not be read, which the caller treats as every field limited.
    async fn limits_of(&self, item_type: &str, operation: &str) -> Option<Vec<String>> {
        let Some(types) = self.inner.content_types.get() else {
            return Some(Vec::new());
        };
        match types.limited_fields(item_type, operation).await {
            Ok(fields) => Some(fields),
            Err(e) => {
                warn!(error = %e, item_type, "content type unreadable; limited fields denied");
                None
            }
        }
    }

    /// The fields of the site's profiles whose visibility opens them to `user` in
    /// somebody else's: none when the type cannot be read.
    async fn open_profile_fields(&self, user: &UserContext) -> HashSet<String> {
        let Some(types) = self.inner.content_types.get() else {
            return HashSet::new();
        };
        match types.open_profile_fields(user).await {
            Ok(fields) => fields,
            Err(e) => {
                warn!(error = %e, "the profile type is unreadable; no field of a profile is shown");
                HashSet::new()
            }
        }
    }

    /// The fields `user` is shown in somebody else's profile, on the request's site,
    /// for a read that chooses among profiles by a field or decides whether to read one
    /// at all; `None` when they are shown every field. No statement when no visibility
    /// opens a field to them.
    pub async fn shown_profile_fields(&self, user: &UserContext) -> Option<HashSet<String>> {
        use crate::content::kind::PROFILE_TYPE;
        if super::profile_kind::shows_fields_to(PROFILE_TYPE, user, false) {
            return None;
        }
        let open: Vec<String> = self.open_profile_fields(user).await.into_iter().collect();
        let decided = self
            .field_access_decisions(user, PROFILE_TYPE, &open, "view")
            .await;
        let shown = decided.into_iter().filter(|(_, shown)| *shown);
        Some(shown.map(|(name, _)| name).collect())
    }

    /// The fields of a profile that a limit or a plugin keeps from `user` in every profile,
    /// their own too, whatever its visibility opens: of `among`, or of all there are. No
    /// gather is steered by one for them, as no row shows it. `None` is every field: a
    /// plugin that guards fields does not answer, or the type cannot be read.
    ///
    /// A name the type has no field for is not among them: it reads as empty.
    pub(crate) async fn refused_profile_fields(
        &self,
        user: &UserContext,
        among: Option<&HashSet<String>>,
    ) -> Option<HashSet<String>> {
        if user.is_admin() {
            return Some(HashSet::new());
        }
        if self.hides_every_field(user) {
            return None;
        }
        let of = crate::content::kind::PROFILE_TYPE;
        let read = match self.inner.content_types.get() {
            Some(types) => types.get_or_load(of).await,
            None => Ok(None),
        };
        let fields = match read {
            Ok(Some(profile)) => profile.fields,
            Ok(None) if !self.fields_may_be_hidden(user) => return Some(HashSet::new()),
            Ok(None) => return None,
            Err(e) => {
                warn!(error = %e, "the type of the site's profiles could not be read");
                return None;
            }
        };
        let names: Vec<String> = fields
            .into_iter()
            .map(|f| f.field_name)
            .filter(|name| among.is_none_or(|among| among.contains(name)))
            .collect();
        if names.is_empty() {
            return Some(HashSet::new());
        }
        // As of their own, so the visibility is not asked.
        let decided = self
            .answered_field_decisions(user, of, &names, "view", None, true)
            .await?;
        let refused = decided.into_iter().filter(|(_, shown)| !shown);
        Some(refused.map(|(name, _)| name).collect())
    }

    /// Whether a list of translations, on this site or (`everywhere`) on any, may have one
    /// of a profile, so that who sees a profile's fields matters to it. Read only when a
    /// plugin may hide a field from `user`; without one nobody is asked anything.
    ///
    /// Remembered with the answers about fields, and dropped with them when somebody
    /// translates a profile ([`Self::profile_translated`]): no index tells the
    /// translations of profiles from those of everything else, so the read looks at all.
    pub(crate) async fn lists_translated_profiles(
        &self,
        user: &UserContext,
        everywhere: bool,
    ) -> bool {
        if !self.fields_may_be_hidden(user) {
            return true;
        }
        let site = (!everywhere).then(crate::tenant_scope::write_tenant);
        // No answer about a field has this key: theirs say of which type and field.
        let key = (site, "any translated profile".to_string());
        if let Some(known) = self.inner.field_access_cache.get(&key) {
            return known;
        }
        let flushes = || {
            let count = &self.inner.field_access_flushes;
            count.load(std::sync::atomic::Ordering::SeqCst)
        };
        let before = flushes();
        match super::profile_kind::any_translated(&self.inner.pool, site).await {
            Ok(any) => {
                self.inner.field_access_cache.insert(key.clone(), any);
                if flushes() != before {
                    self.inner.field_access_cache.invalidate(&key);
                }
                any
            }
            Err(e) => {
                warn!(error = %e, "the translations of profiles could not be read");
                true
            }
        }
    }

    /// A translation of a profile was written and committed: what was remembered of there
    /// being none is dropped, here and on every other server.
    fn profile_translated(&self) {
        self.flush_field_access_cache();
        bump(CacheKind::FieldAccess);
    }

    /// Whether `user` may change nothing of their profile `profile` now: a plugin that
    /// guards fields did not load, or does not answer about `names`. For the form that
    /// must save the account all the same. In memory when the answers are kept or no
    /// plugin guards fields.
    pub(crate) async fn withholds_profile_fields(
        &self,
        user: &UserContext,
        names: &[String],
        profile: Uuid,
    ) -> bool {
        if !self.fields_may_be_hidden(user) {
            return false;
        }
        if self.hides_every_field(user) {
            return true;
        }
        let block = self.field_access_block(profile, user).await;
        let of = crate::content::kind::PROFILE_TYPE;
        self.answered_field_decisions(user, of, names, "edit", block.as_ref(), true)
            .await
            .is_none()
    }

    /// Those of `names` that a limit of the type `item_type` keeps `user` from, whatever
    /// a plugin says: every one they hold no grant for when the type cannot be read.
    pub(crate) async fn limited_from(
        &self,
        user: &UserContext,
        item_type: &str,
        names: &[String],
        operation: &str,
    ) -> Vec<String> {
        if user.is_admin() || user.is_background() {
            return Vec::new();
        }
        let limits = self.limits_of(item_type, operation).await;
        let granted = |name: &str| {
            let grant = crate::content::field_limits::permission(operation, item_type, name);
            user.has_permission(&grant)
        };
        names
            .iter()
            .filter(|name| limits.as_ref().is_none_or(|limited| limited.contains(name)))
            .filter(|name| !granted(name))
            .cloned()
            .collect()
    }

    /// Those of `names` that are no field of `item_type`, the type of a comment or a
    /// profile, whose values nobody is shown ([`ContentTypeRegistry::undeclared_on`]):
    /// none for an item of another kind.
    ///
    /// [`ContentTypeRegistry::undeclared_on`]: super::type_registry::ContentTypeRegistry::undeclared_on
    pub(super) async fn undeclared_on(&self, item_type: &str, names: &[String]) -> Vec<String> {
        match self.inner.content_types.get() {
            Some(types) => types.undeclared_on(item_type, names).await,
            None => Vec::new(),
        }
    }

    /// Whether any plugin answers `tap_field_access`. Without one every field
    /// is allowed, so no item context is worth reading.
    pub(crate) fn field_access_is_decided(&self) -> bool {
        self.inner.dispatcher.registry().has_tap("tap_field_access")
    }

    /// Whether an enabled plugin that guards fields did not load and runs here
    /// ([`crate::plugin::field_guards`]).
    pub fn field_guard_missing(&self) -> bool {
        self.inner.dispatcher.runtime().guard_missing_here()
    }

    /// Whether every field of every type is hidden from `user`: a plugin that
    /// guards fields is missing, or did not answer earlier in this request.
    /// What reads fields without asking about each one asks this. In memory.
    pub fn hides_every_field(&self, user: &UserContext) -> bool {
        !user.is_admin() && (self.field_guard_missing() || field_guards::failed_in_this_request())
    }

    /// Whether a plugin may hide a field from `user`, one that did not load
    /// included. In memory.
    pub(crate) fn fields_may_be_hidden(&self, user: &UserContext) -> bool {
        !user.is_admin() && (self.field_guard_missing() || self.field_access_is_decided())
    }

    /// The field access blocks of the items `ids` for `user` (B485b): the
    /// groups holding each item and the viewer's roles there, read in one
    /// query. Empty when the decision cannot depend on them (an administrator,
    /// who bypasses field access, or no plugin answering the tap), so a caller
    /// reads a missing id as "no block needed".
    ///
    /// Unreadable group facts give every item a block with no groups: a rule
    /// that needs a group role then denies, as item access denies governed
    /// items when its facts fail.
    pub async fn field_access_blocks(
        &self,
        ids: &[Uuid],
        user: &UserContext,
    ) -> HashMap<Uuid, FieldAccessItem> {
        self.field_access_blocks_on(&self.inner.pool, ids, user)
            .await
    }

    /// [`Self::field_access_blocks`] on the caller's own connection, for a
    /// caller holding a transaction: a second connection from the pool while the
    /// first is held could wait on itself.
    pub async fn field_access_blocks_on<'e, E>(
        &self,
        db: E,
        ids: &[Uuid],
        user: &UserContext,
    ) -> HashMap<Uuid, FieldAccessItem>
    where
        E: sqlx::PgExecutor<'e>,
    {
        if ids.is_empty() || user.is_admin() || !self.field_access_is_decided() {
            return HashMap::new();
        }
        match self.inner.groups.field_blocks(db, ids, user).await {
            Ok(blocks) => blocks,
            Err(e) => {
                warn!(error = %e, "group facts for field access could not be read; no group roles");
                ids.iter()
                    .map(|id| (*id, FieldAccessItem { groups: Vec::new() }))
                    .collect()
            }
        }
    }

    /// [`Self::field_access_blocks`] for one item.
    pub async fn field_access_block(
        &self,
        item_id: Uuid,
        user: &UserContext,
    ) -> Option<FieldAccessItem> {
        self.field_access_blocks(&[item_id], user)
            .await
            .remove(&item_id)
    }

    /// The block of a new item that will be content of `group_id`, for the
    /// create gate. `None` when no block is needed ([`Self::field_access_blocks`]).
    pub(crate) async fn field_access_block_of_new_content(
        &self,
        group_id: Uuid,
        user: &UserContext,
    ) -> Option<FieldAccessItem> {
        if user.is_admin() || !self.field_access_is_decided() {
            return None;
        }
        match self
            .inner
            .groups
            .field_block_of_new_content(&self.inner.pool, group_id, user)
            .await
        {
            Ok(block) => Some(block),
            Err(e) => {
                warn!(error = %e, "group facts for field access could not be read; no group roles");
                Some(FieldAccessItem { groups: Vec::new() })
            }
        }
    }

    /// [`Self::field_access_decisions`] about the item `item`: its group
    /// context is read and sent.
    pub async fn field_access_decisions_of(
        &self,
        user: &UserContext,
        item: &Item,
        field_names: &[String],
        operation: &str,
    ) -> HashMap<String, bool> {
        // The words of a profile are a translation's too.
        if operation == "view" && item.kind == crate::content::kind::TRANSLATION_CODE {
            let row = (item.id, item.item_type.as_str(), item.author_id);
            let rows = Self::profile_rows(&self.inner.pool, [row], user, false).await;
            if !rows.closed.is_empty() || !rows.translated.is_empty() {
                let asked = [(item.id, item.item_type.clone(), field_names.to_vec())];
                let decided = self
                    .field_access_decisions_page(user, &asked, operation, &rows)
                    .await;
                return decided.into_iter().next().unwrap_or_default();
            }
        }
        let block = self.field_access_block(item.id, user).await;
        self.field_access_decisions_on(
            user,
            &item.item_type,
            field_names,
            operation,
            block.as_ref(),
            super::profile_kind::is_own(item, user),
        )
        .await
    }

    /// [`Self::field_access_decisions_of`] about `item` for the form that edits it:
    /// the fields its editor may view, and those they may edit. One read of the group
    /// facts serves both, so they agree on one membership snapshot.
    pub(crate) async fn field_access_to_edit(
        &self,
        user: &UserContext,
        item: &Item,
        names: &[String],
    ) -> (HashMap<String, bool>, HashMap<String, bool>) {
        let block = self.field_access_block(item.id, user).await;
        let own = super::profile_kind::is_own(item, user);
        let (item_type, block) = (item.item_type.as_str(), block.as_ref());
        (
            self.field_access_decisions_on(user, item_type, names, "view", block, own)
                .await,
            self.field_access_decisions_on(user, item_type, names, "edit", block, own)
                .await,
        )
    }

    /// What of a page's `rows`, each an item's id, type and author, is a profile
    /// or in the words of one: for [`Self::field_access_decisions_page`]. Asks
    /// the database, on `db`, only about translations, for every viewer: a deleted
    /// field, a limit and a plugin keep the words of a profile from who administers
    /// accounts as well. About profiles too when the rows are of every site
    /// (`crosses_sites`), as the types that are read are of one.
    pub(crate) async fn profile_rows<'e>(
        db: impl sqlx::PgExecutor<'e>,
        rows: impl IntoIterator<Item = (Uuid, &str, Uuid)>,
        user: &UserContext,
        crosses_sites: bool,
    ) -> ProfileRows {
        use crate::content::kind::{PROFILE_TYPE, TRANSLATION_KIND};
        let mut found = ProfileRows::default();
        let sees_all = super::profile_kind::shows_every_profile_to(user, crosses_sites);
        let mut asked = Vec::new();
        for (id, item_type, author) in rows {
            let own = user.authenticated && author == user.id;
            if item_type == PROFILE_TYPE && own && !sees_all {
                found.own.insert(id);
            } else if item_type == TRANSLATION_KIND || (crosses_sites && item_type == PROFILE_TYPE)
            {
                asked.push(id);
            }
        }
        if asked.is_empty() {
            return found;
        }
        let of_profiles: sqlx::Result<Vec<(Uuid, bool, Uuid, Uuid)>> = sqlx::query_as(
            "SELECT t.id, t.kind = 8, t.tenant_id, COALESCE(o.author_id, t.author_id) \
             FROM item t LEFT JOIN item o ON o.id = t.host_id AND t.kind = 8 \
             WHERE t.id = ANY($1) AND (t.kind = 4 OR o.kind = 4)",
        )
        .bind(&asked)
        .fetch_all(db)
        .await;
        match of_profiles {
            Ok(rows) => {
                // The site whose types are read.
                let here = crate::tenant_scope::write_tenant();
                for (id, translation, site, person) in rows {
                    let own = user.authenticated && person == user.id;
                    if translation {
                        found.translated.insert(id, own);
                    }
                    if crosses_sites && sees_all {
                        found.sites.insert(id, site);
                    } else if site != here && !own {
                        found.closed.insert(id);
                    }
                }
            }
            Err(e) => {
                warn!(error = %e, "what rows are of could not be read; no field of them is shown");
                found.closed.extend(asked);
            }
        }
        found
    }

    /// The decisions for a page of items: for each row `(item id, item type,
    /// field names)`, the decision of every one of its names, in row order.
    ///
    /// The group facts of every row are read once, and the tap is dispatched
    /// once per distinct `(item type, block)`, never once per row when rows
    /// share a context: rows in the same groups with the same viewer roles
    /// share a dispatch, and each dispatch decides the union of their names. When
    /// one is not answered, every field of the page is hidden.
    ///
    /// `profiles` says which rows are of profiles (`Self::profile_rows`); a
    /// caller that shows none gives the default, and no profile is then the
    /// viewer's own.
    pub async fn field_access_decisions_page(
        &self,
        user: &UserContext,
        rows: &[(Uuid, String, Vec<String>)],
        operation: &str,
        profiles: &ProfileRows,
    ) -> Vec<HashMap<String, bool>> {
        self.field_access_decisions_page_on(&self.inner.pool, user, rows, operation, profiles)
            .await
    }

    /// [`Self::field_access_decisions_page`] reading the group facts on the
    /// caller's own connection ([`Self::field_access_blocks_on`]).
    pub async fn field_access_decisions_page_on<'e, E>(
        &self,
        db: E,
        user: &UserContext,
        rows: &[(Uuid, String, Vec<String>)],
        operation: &str,
        profiles: &ProfileRows,
    ) -> Vec<HashMap<String, bool>>
    where
        E: sqlx::PgExecutor<'e>,
    {
        let ids: Vec<Uuid> = rows.iter().map(|(id, _, _)| *id).collect();
        let blocks = self.field_access_blocks_on(db, &ids, user).await;
        // The distinct (type, block) pairs, each with the union of its names, the
        // viewer's own profile apart from everybody else's.
        let mut contexts: Vec<(&str, Option<&FieldAccessItem>, bool, Vec<String>)> = Vec::new();
        let mut context_of_row: Vec<usize> = Vec::with_capacity(rows.len());
        for (id, item_type, names) in rows {
            let block = blocks.get(id);
            let own = profiles.own.contains(id);
            let at = contexts
                .iter()
                .position(|(t, b, o, _)| *t == item_type.as_str() && *b == block && *o == own)
                .unwrap_or_else(|| {
                    contexts.push((item_type.as_str(), block, own, Vec::new()));
                    contexts.len() - 1
                });
            for name in names {
                if !contexts[at].3.contains(name) {
                    contexts[at].3.push(name.clone());
                }
            }
            context_of_row.push(at);
        }
        // The words of a profile are decided as the profile's fields are, and then as
        // any translation's: somebody else's first, and then the viewer's own.
        let mut of_profile = [HashMap::new(), HashMap::new()];
        for (own, decided) in [false, true].into_iter().zip(&mut of_profile) {
            let mut names: Vec<String> = rows
                .iter()
                .filter(|(id, _, _)| profiles.translated.get(id) == Some(&own))
                .flat_map(|(_, _, names)| names.iter().cloned())
                .collect();
            if operation != "view" || names.is_empty() {
                continue;
            }
            names.sort_unstable();
            names.dedup();
            let profile = crate::content::kind::PROFILE_TYPE;
            *decided = self
                .field_access_decisions_on(user, profile, &names, operation, None, own)
                .await;
        }
        let mut decided: Vec<HashMap<String, bool>> = Vec::with_capacity(contexts.len());
        for (item_type, block, own, names) in &contexts {
            let answered = self
                .answered_field_decisions(user, item_type, names, operation, *block, *own)
                .await;
            let Some(decisions) = answered else {
                return rows
                    .iter()
                    .map(|(_, _, names)| hidden_fields(names))
                    .collect();
            };
            decided.push(decisions);
        }
        context_of_row
            .into_iter()
            .zip(rows)
            .map(|(at, (id, _, names))| {
                if operation == "view" && profiles.closed.contains(id) {
                    names.iter().map(|name| (name.clone(), false)).collect()
                } else if operation == "view"
                    && let Some(own) = profiles.translated.get(id)
                {
                    let of_profile = &of_profile[usize::from(*own)];
                    let also = |name: &str| of_profile.get(name).copied().unwrap_or(false);
                    names
                        .iter()
                        .map(|name| {
                            let own = decided[at].get(name).copied().unwrap_or(false);
                            (name.clone(), own && also(name))
                        })
                        .collect()
                } else {
                    decided[at].clone()
                }
            })
            .collect()
    }

    /// Decide access for a **batch** of fields in one `tap_field_access`
    /// dispatch: deny wins, and a field no plugin that answered denies is allowed.
    /// A plugin that guards fields and did not load or did not answer denies
    /// them all, uncached (B663). `item` is the group context of the item
    /// the decision is about, `None` for a decision about a type alone.
    ///
    /// Admin bypasses entirely, but for what a comment or a profile holds under a name
    /// its type has no field of, which nobody may view. Cache-hit fields are served from the cache;
    /// the remaining (missed) fields are decided by a **single** batched
    /// dispatch whose result deny-wins-aggregates (see `aggregate_field_decisions`)
    /// and allows the rest, and **every** missed field's decision is written
    /// back to the cache in that one pass. Returns a decision for every field in
    /// `field_names`.
    ///
    /// This is the one entry point the seam (Story 3.2) and every surface route
    /// through; per-field [`Self::check_field_access`] is a one-element shim over it.
    pub async fn field_access_decisions_for(
        &self,
        user: &UserContext,
        item_type: &str,
        field_names: &[String],
        operation: &str,
        item: Option<&FieldAccessItem>,
    ) -> HashMap<String, bool> {
        self.field_access_decisions_on(user, item_type, field_names, operation, item, false)
            .await
    }

    /// [`Self::field_access_decisions_for`], where `own` says the item is the
    /// viewer's own profile. Of anybody else's they are shown the fields whose
    /// visibility opens them ([`crate::content::profile_kind::Visibility`]), decided
    /// before any limit, cache or plugin, each of which may still deny one and none
    /// of which can open one.
    async fn field_access_decisions_on(
        &self,
        user: &UserContext,
        item_type: &str,
        field_names: &[String],
        operation: &str,
        item: Option<&FieldAccessItem>,
        own: bool,
    ) -> HashMap<String, bool> {
        self.answered_field_decisions(user, item_type, field_names, operation, item, own)
            .await
            .unwrap_or_else(|| hidden_fields(field_names))
    }

    /// [`Self::field_access_decisions_on`], or `None` when a plugin that guards
    /// fields did not load, or did not answer now or earlier in this request:
    /// nobody but an administrator may then view or edit any of them.
    pub(super) async fn answered_field_decisions(
        &self,
        user: &UserContext,
        item_type: &str,
        field_names: &[String],
        operation: &str,
        item: Option<&FieldAccessItem>,
        own: bool,
    ) -> Option<HashMap<String, bool>> {
        let mut decisions = HashMap::with_capacity(field_names.len());

        let open: Vec<String>;
        let field_names =
            if operation == "view" && !super::profile_kind::shows_fields_to(item_type, user, own) {
                let opened = self.open_profile_fields(user).await;
                let shut = |name: &&String| !opened.contains(*name);
                decisions.extend(field_names.iter().filter(shut).map(|n| (n.clone(), false)));
                open = field_names
                    .iter()
                    .filter(|name| opened.contains(*name))
                    .cloned()
                    .collect();
                open.as_slice()
            } else {
                field_names
            };
        // Nothing of the profile is open to them, so nobody is asked.
        if field_names.is_empty() && !decisions.is_empty() {
            return Some(decisions);
        }
        // What a comment or a profile holds under a name its type has no field of is
        // shown to nobody, an administrator included.
        if operation == "view" {
            let gone = self.undeclared_on(item_type, field_names).await;
            decisions.extend(gone.into_iter().map(|name| (name, false)));
        }

        // Admin bypass — every field is visible, no dispatch, no cache traffic.
        if user.is_admin() {
            for name in field_names {
                decisions.entry(name.clone()).or_insert(true);
            }
            return Some(decisions);
        }

        // The background principal is no administrator here: a plugin decides
        // for it too, so a missing one hides from it (what it reads feeds the
        // search indexes). Before the cache, which holds what plugins said
        // when all of them answered.
        if self.hides_every_field(user) {
            return None;
        }

        // The limits a site builder set (B531), decided in memory before any
        // cache or plugin: a limited field the viewer holds no grant for is
        // denied whatever a plugin would say, and a plugin may still deny the
        // rest.
        let limited = self
            .limited_from(user, item_type, field_names, operation)
            .await;

        // Split into cache hits (resolved now) and misses (need a dispatch).
        // Read before the dispatch, the epoch of the plugins each site runs
        // (`plugin::site_plugins`, hosted tenancy part 10) leads the block
        // part of every key: a decision made by the plugins a site ran before
        // a switch is never read after it, even one cached while the switch
        // was being applied.
        let block_digest = format!(
            "{}:{}",
            crate::plugin::site_plugins::epoch(),
            Self::block_digest(item)
        );
        let mut missing: Vec<String> = Vec::new();
        for name in field_names {
            if decisions.contains_key(name) {
                continue;
            }
            if limited.contains(name) {
                decisions.insert(name.clone(), false);
                continue;
            }
            let cache_key =
                Self::field_access_cache_key_with(user, item_type, name, operation, &block_digest);
            if let Some(allowed) = self.inner.metrics.cache_lookup(
                CacheName::FieldAccess,
                self.inner.field_access_cache.get(&cache_key),
            ) {
                decisions.insert(name.clone(), allowed);
            } else if !missing.contains(name) {
                missing.push(name.clone());
            }
        }

        if missing.is_empty() {
            return Some(decisions);
        }

        // One batched dispatch for all missed fields.
        let input = FieldAccessBatchInput {
            user: FieldAccessUser {
                user_id: user.id,
                authenticated: user.authenticated,
                permissions: user.permissions.clone(),
            },
            item_type: item_type.to_string(),
            operation: operation.to_string(),
            fields: missing.clone(),
            item: item.cloned(),
        };

        // `None`: a plugin that was asked did not answer, or could not be asked.
        let mut silent: Vec<String> = Vec::new();
        let resolved = match serde_json::to_string(&input) {
            Ok(input_json) if item.is_some() && input_json.len() > FIELD_ACCESS_INPUT_MAX_BYTES => {
                // The block made the input too large for a handler built
                // before B181 to receive, and a handler that cannot receive
                // its input casts no vote, which would read as an allow.
                // Fail closed.
                warn!(
                    bytes = input_json.len(),
                    "field-access input with its item block is too large; denying the fields"
                );
                Some(missing.iter().map(|f| (f.clone(), false)).collect())
            }
            Ok(input_json) => {
                let state = self.tap_state(user);
                let outcomes = reentry::deciding_access(self.inner.dispatcher.dispatch_each(
                    "tap_field_access",
                    |_| Some(std::borrow::Cow::Borrowed(input_json.as_str())),
                    state,
                ))
                .await;
                // A plugin that trapped, ran out of time or said something that
                // cannot be read cast no vote, and only it knows which fields it
                // would have hidden.
                silent.extend(
                    outcomes
                        .iter()
                        .filter(|outcome| {
                            let answer = outcome.output.as_deref();
                            answer.is_none_or(|a| serde_json::from_str::<RawBatch>(a).is_err())
                        })
                        .map(|outcome| outcome.plugin_name.clone()),
                );
                let results: Vec<TapResult> = outcomes
                    .into_iter()
                    .filter_map(crate::tap::HandlerOutcome::ok)
                    .collect();
                let decided = aggregate_field_decisions(&missing, &results);
                silent.is_empty().then_some(decided)
            }
            Err(e) => {
                // It cannot fail for these plain types; if it ever did, no
                // plugin was asked.
                warn!(error = %e, "failed to serialize field-access input; denying the fields");
                None
            }
        };

        // Every field of this request, those a cache answered included, and
        // nothing kept: the next request asks again.
        let Some(resolved) = resolved else {
            self.inner.dispatcher.runtime().note_unanswered(&silent);
            return None;
        };

        // Batch-fill the cache for every missed field and merge into the result.
        for name in &missing {
            let allowed = resolved.get(name).copied().unwrap_or(false);
            let cache_key =
                Self::field_access_cache_key_with(user, item_type, name, operation, &block_digest);
            self.inner.field_access_cache.insert(cache_key, allowed);
            decisions.insert(name.clone(), allowed);
        }

        Some(decisions)
    }

    /// Check if a user can access a specific field (view or edit).
    ///
    /// A one-element shim over [`Self::field_access_decisions`]: dispatches
    /// `tap_field_access`, deny wins, admin bypasses, and
    /// the decision is cached per `(perm_hash, item_type, field_name, operation)`
    /// for 5 minutes.
    pub async fn check_field_access(
        &self,
        user: &UserContext,
        item_type: &str,
        field_name: &str,
        operation: &str,
    ) -> bool {
        let fields = [field_name.to_string()];
        self.field_access_decisions(user, item_type, &fields, operation)
            .await
            .get(field_name)
            .copied()
            .unwrap_or(false)
    }

    /// Filter a set of field names to only those the user can access.
    ///
    /// **Batched** (Story 3.2 AC-1): one `tap_field_access` dispatch per
    /// `(item_type, operation, missing fields)` via
    /// [`Self::field_access_decisions`], not one dispatch per field. Preserves
    /// input order and drops denied fields. This is the batch field seam every
    /// surface routes through.
    pub async fn accessible_fields(
        &self,
        user: &UserContext,
        item_type: &str,
        field_names: &[String],
        operation: &str,
    ) -> Vec<String> {
        let decisions = self
            .field_access_decisions(user, item_type, field_names, operation)
            .await;
        field_names
            .iter()
            .filter(|name| decisions.get(*name).copied().unwrap_or(false))
            .cloned()
            .collect()
    }

    /// [`Self::accessible_fields`] about the item `item`: its group context is
    /// sent with the decision.
    pub async fn accessible_fields_of(
        &self,
        user: &UserContext,
        item: &Item,
        field_names: &[String],
        operation: &str,
    ) -> Vec<String> {
        let decisions = self
            .field_access_decisions_of(user, item, field_names, operation)
            .await;
        field_names
            .iter()
            .filter(|name| decisions.get(*name).copied().unwrap_or(false))
            .cloned()
            .collect()
    }

    /// [`Self::gate_field_writes_for`] for a write with no item context: a
    /// decision about the type alone.
    pub async fn gate_field_writes(
        &self,
        user: &UserContext,
        item_type: &str,
        submitted: Option<&serde_json::Value>,
        stored: Option<&serde_json::Value>,
    ) -> Result<Option<serde_json::Value>, WriteDenied> {
        self.gate_field_writes_for(user, item_type, submitted, stored, None)
            .await
    }

    /// Refuse a write that would change a field this user may not edit, and
    /// copy back the ones they may not touch but did not submit.
    ///
    /// The field-access decision has always taken an `operation` and the design
    /// has always named two, `"view"` and `"edit"` — but every caller asked for
    /// `"view"` and no write path asked at all. A user who could edit an item
    /// could therefore overwrite a field they were not even allowed to see.
    /// This is the one place `"edit"` is consulted: [`Self::create`],
    /// [`Self::update`], [`Self::revert_to_revision`] and
    /// [`Self::save_translation`] all run it on the **client-supplied** fields,
    /// before `tap_item_presave`, because a plugin's presave edits are trusted
    /// code rather than user input.
    ///
    /// `submitted` is the incoming `fields` object; `None` means the caller is
    /// not changing fields at all, and nothing is decided. `stored` is the
    /// item's current `fields`, `None` on a create. The return value is the
    /// object to persist.
    ///
    /// `item` is the group context of the item written (B485b): the stored
    /// item's on an update, revert or translation, so the decision is about the
    /// groups it is in now, never the ones a submission names; the target
    /// group's on a create in a group; `None` for any other create.
    ///
    /// Per key the user may not edit:
    ///
    /// - submitted with a value that differs from the stored one ⇒ **refused**;
    /// - submitted with the identical value ⇒ accepted, so a form that
    ///   round-tripped a value is not an error;
    /// - **absent** ⇒ copied back from `stored`, because a JSON update replaces
    ///   the whole object and leaving a field out would otherwise erase it. The
    ///   same, whoever writes, for what a comment or a profile holds under a name
    ///   its type has no field of;
    /// - submitted as `null` where the stored value is not ⇒ a different value
    ///   like any other, so refused: an explicit removal is still a change.
    ///
    /// **Refused, not silently dropped.** A client whose field is quietly
    /// discarded is told its save succeeded when part of it was thrown away. On
    /// the HTML forms a field the user may not edit is never rendered as an
    /// input at all ([`crate::content::FieldMode`]), so a refusal here means
    /// the request was built by hand.
    ///
    /// The administrator bypass is the one in [`Self::field_access_decisions`],
    /// so it is the same bypass the read paths get, spelled once.
    pub async fn gate_field_writes_for(
        &self,
        user: &UserContext,
        item_type: &str,
        submitted: Option<&serde_json::Value>,
        stored: Option<&serde_json::Value>,
        item: Option<&FieldAccessItem>,
    ) -> Result<Option<serde_json::Value>, WriteDenied> {
        self.gate_draft_writes(user, item_type, submitted, stored, None, item)
            .await
    }

    /// [`Self::gate_field_writes_for`] of a save that continues a draft, whose
    /// fields are `draft`. While a plugin that guards fields is missing or does
    /// not answer, every field is one the user cannot see, so the draft's own
    /// values are what the save keeps, not the published ones.
    async fn gate_draft_writes(
        &self,
        user: &UserContext,
        item_type: &str,
        submitted: Option<&serde_json::Value>,
        stored: Option<&serde_json::Value>,
        draft: Option<&serde_json::Value>,
        item: Option<&FieldAccessItem>,
    ) -> Result<Option<serde_json::Value>, WriteDenied> {
        let Some(submitted) = submitted else {
            return Ok(None);
        };
        let Some(submitted_obj) = submitted.as_object() else {
            // Not a JSON object, so it has no field keys to decide. The model
            // layer stores it as it always did.
            return Ok(Some(submitted.clone()));
        };
        let mut stored_obj = stored.and_then(|v| v.as_object());
        let draft_obj = draft.and_then(|v| v.as_object());

        // The union of both key sets. A key only in the *stored* item has to be
        // decided too: its absence from the submission is what has to be copied
        // back rather than erased.
        let mut names: Vec<String> = submitted_obj.keys().cloned().collect();
        for key in stored_obj.iter().flat_map(|o| o.keys()) {
            if !names.contains(key) {
                names.push(key.clone());
            }
        }
        // The right to change the menus is the right to change what every link
        // has. A limit is about the fields a site added.
        let limited = |name: &String| {
            item_type != super::menu_link_kind::MENU_LINK_TYPE
                || !(super::menu_link_kind::KERNEL_FIELDS.contains(&name.as_str())
                    || OWN_KEYS.contains(&name.as_str()))
        };
        names.retain(limited);
        // With none, only a draft's own values may be at stake.
        if names.is_empty()
            && !(draft_obj.is_some_and(|draft| !draft.is_empty()) && self.hides_every_field(user))
        {
            return Ok(Some(submitted.clone()));
        }

        let decisions = match self
            .answered_field_decisions(user, item_type, &names, "edit", item, false)
            .await
        {
            Some(decisions) => decisions,
            None => {
                if let Some(draft) = draft_obj {
                    stored_obj = Some(draft);
                    names = submitted_obj.keys().chain(draft.keys()).cloned().collect();
                    names.sort_unstable();
                    names.dedup();
                    names.retain(limited);
                }
                HashMap::new()
            }
        };

        let mut out = submitted_obj.clone();
        let mut refused: Vec<String> = Vec::new();
        // What a comment or a profile holds under a name its type has no field of was
        // not shown to whoever wrote this, so that they do not send it says nothing.
        let unsent: Vec<String> = names
            .iter()
            .filter(|name| !submitted_obj.contains_key(*name))
            .cloned()
            .collect();
        let unshown = self.undeclared_on(item_type, &unsent).await;
        for name in &names {
            // Every name has a decision when the plugins answered; one without is
            // not editable.
            if decisions.get(name).copied().unwrap_or(false) && !unshown.contains(name) {
                continue;
            }
            match (
                submitted_obj.get(name),
                stored_obj.and_then(|o| o.get(name)),
            ) {
                // Submitted unchanged: nothing is being written.
                (Some(new), Some(old)) if new == old => {}
                // Submitted as anything else: a change to a denied field.
                (Some(_), _) => refused.push(name.clone()),
                // Not submitted: keep what is stored.
                (None, Some(old)) => {
                    out.insert(name.clone(), old.clone());
                }
                (None, None) => {}
            }
        }

        if !refused.is_empty() {
            refused.sort();
            return Err(WriteDenied::Fields(refused));
        }
        Ok(Some(serde_json::Value::Object(out)))
    }

    /// The `Link` fields of the comment type `item_type` in which `user` is shown
    /// nothing: `stored` has no value there, or a link to an item they may not open or
    /// that is gone. An empty value they send for one says nothing.
    ///
    /// # Errors
    ///
    /// When the type cannot be read.
    pub(super) async fn unshown_links(
        &self,
        user: &UserContext,
        item_type: &str,
        stored: &serde_json::Value,
    ) -> Result<Vec<String>> {
        use crate::display::link_targets::{hidden_in, link_fields};
        let Some(types) = self.inner.content_types.get() else {
            return Ok(Vec::new());
        };
        let Some(definition) = types.get_or_load(item_type).await? else {
            return Ok(Vec::new());
        };
        let mut unshown = hidden_in(self, user, &definition.fields, stored).await;
        unshown.extend(
            link_fields(&definition.fields)
                .filter(|name| stored.get(name).is_none())
                .map(str::to_string),
        );
        Ok(unshown)
    }

    /// Decide the `status` an item write may store, refusing a published state
    /// this user may not set.
    ///
    /// Whether an item is published came straight from the client — a `status`
    /// key in a JSON body, a checkbox in a form — and no permission stood
    /// behind it, so anyone who could create content could put it on the live
    /// site. [`PUBLISH_CONTENT`] is that permission, and this is the one place
    /// it is checked; author, promote, sticky and stage were already server
    /// controlled on these paths, and status was the last client-controlled one.
    ///
    /// `submitted` is the status the caller asked for (`None` = said nothing);
    /// `stored` is the item's current status, `None` on a create. The return
    /// value is the status to store, where `None` means "leave it".
    ///
    /// Without the permission:
    ///
    /// - on a create, an explicit published state is **refused**, and saying
    ///   nothing stores `0` — because [`crate::models::Item::create`] defaults a
    ///   missing status to published, so silence has to be answered explicitly
    ///   or the default publishes for a user who may not;
    /// - on an update or a revert, **any** change is refused, in either
    ///   direction (unpublishing someone else's live page is a change too), and
    ///   an unchanged status is accepted so an ordinary edit still saves.
    ///
    /// Pure and `&self`-free: the answer cannot differ between the paths that
    /// ask it, and it needs no dispatch.
    pub fn gate_publish(
        user: &UserContext,
        submitted: Option<i16>,
        stored: Option<i16>,
    ) -> Result<Option<i16>, WriteDenied> {
        // `can` is the administrator bypass plus the role grant, spelled once.
        // The background principal publishes through the `system` role's
        // `publish content`, like anyone else.
        if user.can(PUBLISH_CONTENT) {
            return Ok(submitted);
        }
        match stored {
            None => match submitted {
                None | Some(0) => Ok(Some(0)),
                Some(_) => Err(WriteDenied::Publish),
            },
            Some(current) => match submitted {
                None => Ok(None),
                Some(new) if new == current => Ok(Some(new)),
                Some(_) => Err(WriteDenied::Publish),
            },
        }
    }

    /// Refuse a status only a comment has (pending and spam), which the
    /// database keeps out of every other item.
    fn gate_status(status: Option<i16>) -> Result<()> {
        if !matches!(status, Some(2 | 3)) {
            return Ok(());
        }
        Err(super::InvalidFieldValues(vec![super::FieldValueError {
            field: "status".to_string(),
            code: crate::content::constraints::ALLOWED_VALUES,
            message: "Status must be 0 or 1.".to_string(),
            element: None,
            path: None,
        }])
        .into())
    }

    /// Decide whether a write may set `promote` and `sticky`.
    ///
    /// `submitted` values are what the caller asked for (`None` = leave it);
    /// `stored` is the item's current pair, `None` on a create. A holder of
    /// [`PUBLISH_CONTENT`] or [`ADMINISTER_CONTENT`] may set either; anyone
    /// else is refused any change, and on a create anything but off.
    pub fn gate_promotion(
        user: &UserContext,
        promote: Option<i16>,
        sticky: Option<i16>,
        stored: Option<(i16, i16)>,
    ) -> Result<(), WriteDenied> {
        if user.can(PUBLISH_CONTENT) || user.can(ADMINISTER_CONTENT) {
            return Ok(());
        }
        let (was_promote, was_sticky) = stored.unwrap_or((0, 0));
        let changes =
            promote.is_some_and(|p| p != was_promote) || sticky.is_some_and(|s| s != was_sticky);
        if changes {
            Err(WriteDenied::Promotion)
        } else {
            Ok(())
        }
    }

    /// Decide whether a write may set an item's author and authored on time.
    ///
    /// `author_id` and `created` are what the caller asked for (`None` = leave
    /// it); `stored` is the item's current pair, `None` on a create, where any
    /// value at all is a change: the create path passes an author only when
    /// it is not the creator. Only a holder of [`ADMINISTER_CONTENT`] may change either; asking for the value already
    /// stored is no change.
    pub fn gate_authoring(
        user: &UserContext,
        author_id: Option<Uuid>,
        created: Option<i64>,
        stored: Option<(Uuid, i64)>,
    ) -> Result<(), WriteDenied> {
        if user.can(ADMINISTER_CONTENT) {
            return Ok(());
        }
        let changes = match stored {
            None => author_id.is_some() || created.is_some(),
            Some((was_author, was_created)) => {
                author_id.is_some_and(|a| a != was_author)
                    || created.is_some_and(|c| c != was_created)
            }
        };
        if changes {
            Err(WriteDenied::Authoring)
        } else {
            Ok(())
        }
    }

    /// Decide whether a write may set an item's retention window: `requested`
    /// is what the caller asks for, `stored` the item's current window
    /// (`None` on a create, where nothing is stored). Asking for what is
    /// already stored is no change. A holder of [`SET_ITEM_RETENTION`] may set it; anyone else is refused any change.
    /// A window outside `1..=`[`MAX_RETENTION_DAYS`] is refused for all.
    pub fn gate_retention(
        user: &UserContext,
        requested: Option<i32>,
        stored: Option<i32>,
    ) -> Result<(), anyhow::Error> {
        let Some(days) = requested else {
            return Ok(());
        };
        anyhow::ensure!(
            (1..=MAX_RETENTION_DAYS).contains(&days),
            "retention must be between 1 and {MAX_RETENTION_DAYS} days"
        );
        if Some(days) == stored || user.can(SET_ITEM_RETENTION) {
            Ok(())
        } else {
            Err(WriteDenied::Retention.into())
        }
    }

    /// [`Self::create_moderated`], with an item retention window: the item is
    /// deleted `retention_days` after it was created. `None` takes the
    /// author's own default (`users.data_retention_days`), if they set one.
    /// Asking for a window is decided by [`Self::gate_retention`].
    pub async fn create_retained(
        &self,
        input: CreateItem,
        created: Option<i64>,
        moderation_state: Option<&str>,
        retention_days: Option<i32>,
        user: &UserContext,
    ) -> Result<Item> {
        self.create_inner(
            input,
            created,
            moderation_state,
            user,
            None,
            retention_days,
            crate::content::item_alias::AliasWrite::Keep,
            None,
            Vec::new(),
        )
        .await
    }

    /// [`Self::create_retained`] at the address `alias` asks for, written in
    /// the item's own transaction ([`crate::content::item_alias`]). Keeping or
    /// clearing it gives a type with a pathauto pattern its automatic address.
    ///
    /// # Errors
    ///
    /// As [`Self::create_retained`], and the `unique` refusal of `url_alias`
    /// when another item holds the address on Live or in an open stage.
    pub async fn create_addressed(
        &self,
        input: CreateItem,
        created: Option<i64>,
        moderation_state: Option<&str>,
        retention_days: Option<i32>,
        alias: crate::content::item_alias::AliasWrite,
        user: &UserContext,
    ) -> Result<Item> {
        self.create_inner(
            input,
            created,
            moderation_state,
            user,
            None,
            retention_days,
            alias,
            None,
            Vec::new(),
        )
        .await
    }

    /// [`Self::create_addressed`], making the media items `uploads` in the item's
    /// own transaction ([`crate::content::media_uploads`]). `input.fields` names
    /// each by the id its upload gives it. Nothing is made when the create is
    /// refused.
    ///
    /// # Errors
    ///
    /// As [`Self::create_addressed`], and the refusal of a media item, told beside
    /// its field's upload.
    #[allow(clippy::too_many_arguments)] // One create's every input; a struct would only rename them.
    pub async fn create_with_media(
        &self,
        input: CreateItem,
        created: Option<i64>,
        moderation_state: Option<&str>,
        retention_days: Option<i32>,
        alias: crate::content::item_alias::AliasWrite,
        uploads: Vec<MediaUpload>,
        user: &UserContext,
    ) -> Result<Item> {
        self.create_inner(
            input,
            created,
            moderation_state,
            user,
            None,
            retention_days,
            alias,
            None,
            uploads,
        )
        .await
    }

    /// Set `id`'s retention window (`None` keeps it indefinitely), as
    /// [`Self::set_comment_mode`] sets its override: after the edit access
    /// check, gated by [`Self::gate_retention`], not a revision of its own.
    /// Revisions made afterwards copy the window; one already made keeps what
    /// it was written with, as revisions are immutable. `Ok(None)` when no
    /// item answers `id`. A save that also changes the item should call this
    /// first, so its new revision carries the new window.
    pub async fn set_retention(
        &self,
        id: Uuid,
        retention_days: Option<i32>,
        user: &UserContext,
    ) -> Result<Option<Item>> {
        let Some(existing) = self.load_ordinary(id).await? else {
            return Ok(None);
        };
        if !self.check_access(&existing, "edit", user).await? {
            anyhow::bail!("access denied");
        }
        if retention_days == existing.retention_days {
            return Ok(Some(existing));
        }
        // A profile is kept as long as its account.
        if existing.kind == PROFILE_CODE {
            return Err(super::profile_kind::ProfileRefused::GoesWithAccount.into());
        }
        match retention_days {
            Some(_) => Self::gate_retention(user, retention_days, existing.retention_days)?,
            None if user.can(SET_ITEM_RETENTION) => {}
            None => return Err(WriteDenied::Retention.into()),
        }
        Item::set_retention(&self.inner.pool, id, retention_days).await?;
        self.invalidate(id);
        self.audit(
            "update",
            id,
            Some(user),
            serde_json::json!({ "retention_days": retention_days }),
        )
        .await;
        self.load(id).await
    }

    /// Delete what has outlived its retention window at `now` (a Unix
    /// timestamp): expired items, each through [`Self::delete`] as its site's
    /// `system` account so taps, aliases, the search index and caches behave as
    /// for a manual delete, then expired past revisions, each only when that
    /// account may delete it ([`Self::may_delete_revisions`]). What the role
    /// does not grant stays, and is tried again next run. An item's current
    /// revision is never deleted by this. At most
    /// `RETENTION_ROUNDS` batches of `RETENTION_BATCH` items and as many batches of
    /// revisions per call; the cron task runs again.
    ///
    /// # Errors
    ///
    /// Fails when the expiry cannot be read. An item that cannot be deleted is
    /// logged and left for the next run.
    pub async fn enforce_retention(&self, now: i64) -> Result<RetentionOutcome> {
        let mut outcome = RetentionOutcome::default();
        // Each site's `system` account, holding its own role's grants, built
        // once for the run: the run touches as many sites as it touches, not
        // as many items.
        let mut systems: HashMap<Uuid, UserContext> = HashMap::new();
        // A few batches a run. What could not be deleted is left out of the
        // next batch, so an item that cannot be deleted does not hold the
        // rest back.
        let mut failed: Vec<Uuid> = Vec::new();
        for _ in 0..RETENTION_ROUNDS {
            let batch = Item::expired_ids(&self.inner.pool, now, RETENTION_BATCH, &failed).await?;
            if batch.is_empty() {
                break;
            }
            for (id, tenant) in batch {
                // Read the expiry again: an edit since the batch was chosen
                // may have cleared or extended the window.
                match Item::is_expired(&self.inner.pool, id, now).await {
                    Ok(true) => {}
                    Ok(false) => {
                        failed.push(id);
                        continue;
                    }
                    Err(error) => {
                        warn!(item_id = %id, %error, "retention: item not rechecked");
                        failed.push(id);
                        continue;
                    }
                }
                // In the item's own site, so what the delete takes with it
                // (menu links by path) stays that site's, and as that site's
                // `system` account.
                let site = Some(tenant).filter(|t| *t != crate::models::tenant::DEFAULT_TENANT_ID);
                let system = self.retention_principal(&mut systems, tenant).await;
                let deleted = crate::tenant_scope::for_job(site, self.delete(id, &system)).await;
                match deleted {
                    Ok(true) => outcome.items += 1,
                    Ok(false) => failed.push(id),
                    Err(error) => {
                        warn!(item_id = %id, %error, "retention: item not deleted");
                        failed.push(id);
                    }
                }
            }
        }
        let mut failed_revisions: Vec<Uuid> = Vec::new();
        for _ in 0..RETENTION_ROUNDS {
            let batch =
                Item::expired_revisions(&self.inner.pool, now, RETENTION_BATCH, &failed_revisions)
                    .await?;
            if batch.is_empty() {
                break;
            }
            for (item_id, revision_id, tenant) in batch {
                // Decided like any revision delete: the site's `system` role
                // must hold `delete revisions` and delete access on the item.
                let site = Some(tenant).filter(|t| *t != crate::models::tenant::DEFAULT_TENANT_ID);
                let system = self.retention_principal(&mut systems, tenant).await;
                let allowed = crate::tenant_scope::for_job(site, async {
                    match self.load(item_id).await? {
                        Some(item) => self.may_delete_revisions(&item, &system).await,
                        None => Ok(false),
                    }
                })
                .await;
                match allowed {
                    Ok(true) => {}
                    Ok(false) => {
                        failed_revisions.push(revision_id);
                        continue;
                    }
                    Err(error) => {
                        warn!(%item_id, %revision_id, %error, "retention: revision access not decided");
                        failed_revisions.push(revision_id);
                        continue;
                    }
                }
                match Item::delete_revision(&self.inner.pool, item_id, revision_id).await {
                    Ok(true) => {
                        outcome.revisions += 1;
                        self.invalidate(item_id);
                        let row = self.audit(
                            "delete_revision",
                            item_id,
                            Some(&system),
                            serde_json::json!({ "revision_id": revision_id, "reason": "retention" }),
                        );
                        crate::tenant_scope::for_job(site, row).await;
                    }
                    Ok(false) => failed_revisions.push(revision_id),
                    Err(error) => {
                        warn!(%item_id, %revision_id, %error, "retention: revision not deleted");
                        failed_revisions.push(revision_id);
                    }
                }
            }
        }
        Ok(outcome)
    }

    /// The `system` principal of `tenant` for a retention run, built in that
    /// site's scope the first time the run meets the site.
    async fn retention_principal(
        &self,
        systems: &mut HashMap<Uuid, UserContext>,
        tenant: Uuid,
    ) -> UserContext {
        if let Some(system) = systems.get(&tenant) {
            return system.clone();
        }
        let site = Some(tenant).filter(|t| *t != crate::models::tenant::DEFAULT_TENANT_ID);
        let system = crate::tenant_scope::for_job(
            site,
            crate::services::system_account::context_or_unloaded(&self.inner.pool),
        )
        .await;
        systems.insert(tenant, system.clone());
        system
    }

    /// Decide whether a write may set an item's own comment override
    /// (B239). Only a holder of [`SET_ITEM_COMMENT_STATUS`] may; unlike [`Self::gate_promotion`] this asks
    /// nothing about what changed, because [`Self::set_comment_mode`] is
    /// only ever called when the caller is asking to change it.
    pub fn gate_comment_mode(user: &UserContext) -> Result<(), WriteDenied> {
        if user.can(SET_ITEM_COMMENT_STATUS) {
            Ok(())
        } else {
            Err(WriteDenied::CommentMode)
        }
    }

    /// `requested` as the address `id` (or an item about to be made) could
    /// have on `stage`, checked before the write it goes with: refused when it
    /// is no path, a kernel path, or another page's address there.
    ///
    /// Who may ask is who may write the item: the item form's own address
    /// field asks nothing more.
    pub async fn check_address(
        &self,
        id: Option<Uuid>,
        stage: Uuid,
        requested: &str,
    ) -> Result<String> {
        use crate::models::UrlAlias;
        use crate::services::{reserved_path, url_alias};

        let address = url_alias::normalize_path(requested);
        if address == "/"
            || address.chars().count() > 255
            || address
                .chars()
                .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '?' | '#' | '\\'))
        {
            return Err(AddressRefused::NotAPath.into());
        }
        let pool = &self.inner.pool;
        let source = id.map(|id| format!("/item/{id}"));
        if reserved_path::is_reserved_alias(pool, &address).await?
            || UrlAlias::taken_by_another(pool, &address, stage, source.as_deref()).await?
        {
            return Err(AddressRefused::Taken.into());
        }
        Ok(address)
    }

    /// Make `address`, which [`Self::check_address`] answered, the address of
    /// `item`, a write already decided and made. Another request may have taken
    /// it since the check: then the item is saved and has no new address.
    pub async fn set_address(&self, item: &Item, address: &str) -> Result<()> {
        let audit = self.inner.audit.get().cloned().unwrap_or_default();
        crate::services::url_alias::UrlAliasService::new(self.inner.pool.clone(), audit)
            .set_for_item(item, address)
            .await
            .map_err(|e| {
                let taken = e.chain().any(|c| {
                    c.downcast_ref::<sqlx::Error>()
                        .and_then(sqlx::Error::as_database_error)
                        .is_some_and(|d| d.is_unique_violation())
                });
                if taken {
                    AddressRefused::Taken.into()
                } else {
                    e
                }
            })?;
        Ok(())
    }

    /// Set `id`'s own comment override: `"open"`, `"closed"`, `"hidden"`, or
    /// anything else (including `"inherit"`) to clear it back to the type's
    /// own setting (B239). `Ok(None)` when no item answers `id`; the write
    /// gate is [`Self::gate_comment_mode`], checked after the ordinary edit
    /// access gate every other item write checks first.
    ///
    /// Not a revisioned write, as `promote` and `sticky` are not: it does not
    /// fire `tap_item_presave` or `tap_item_update`, and it is not recorded as
    /// a new revision.
    pub async fn set_comment_mode(
        &self,
        id: Uuid,
        requested: &str,
        user: &UserContext,
    ) -> Result<Option<Item>> {
        let Some(existing) = self.load_ordinary(id).await? else {
            return Ok(None);
        };
        if !self.check_access(&existing, "edit", user).await? {
            anyhow::bail!("access denied");
        }
        Self::gate_comment_mode(user)?;
        let normalized = match requested {
            "open" => Some("open"),
            "closed" => Some("closed"),
            "hidden" => Some("hidden"),
            _ => None,
        };
        Item::set_comment_mode(&self.inner.pool, id, normalized).await?;
        self.invalidate(id);
        self.audit(
            "update",
            id,
            Some(user),
            serde_json::json!({ "comment_mode": normalized }),
        )
        .await;
        self.load(id).await
    }

    /// Flush this server's field-access decision cache (design amendment α).
    ///
    /// What another server's `FieldAccess` bump does here. The writing server
    /// flushes the same shared (`Arc`) cache from the `variables::set` host path
    /// and bumps. Blunt whole-cache invalidation is acceptable: config writes
    /// are rare admin actions and moka coalesces the refill.
    pub fn flush_field_access_cache(&self) {
        let count = &self.inner.field_access_flushes;
        count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.inner.field_access_cache.invalidate_all();
    }

    /// Drop from `item.fields` every field the viewer may not access for
    /// `operation`, using one batched [`Self::field_access_decisions`] call for
    /// the item's type. Item-level access is the caller's responsibility (the
    /// seams below enforce it first).
    pub async fn filter_item_fields(&self, item: &mut Item, user: &UserContext, operation: &str) {
        let field_names: Vec<String> = match item.fields.as_object() {
            Some(obj) if !obj.is_empty() => obj.keys().cloned().collect(),
            _ => return,
        };
        let decisions = self
            .field_access_decisions_of(user, item, &field_names, operation)
            .await;
        apply_field_decisions(&mut item.fields, &decisions);
    }

    /// Hydrated-item seam (Story 3.2 AC-2): load an item, enforce **item-level**
    /// `check_access`, then drop the fields the viewer may not see, returning the
    /// filtered item. `None` when the item is missing or item-level access is
    /// denied (404 semantics). This is the single destination the REST
    /// `get_item`, MCP `get_item`, and SSR `view_item` paths route through
    /// (Stories 3.3 / 3.6). One item ⇒ one item-access decision + one per-type
    /// field decision; N+1-free.
    pub async fn load_for_view_filtered(
        &self,
        id: Uuid,
        user: &UserContext,
        operation: &str,
    ) -> Result<Option<Item>> {
        self.load_for_view_filtered_in(id, user, operation, None)
            .await
    }

    /// [`Self::load_for_view_filtered`] as the item reads in `stage`
    /// ([`Self::load_in_stage`]).
    pub async fn load_for_view_filtered_in(
        &self,
        id: Uuid,
        user: &UserContext,
        operation: &str,
        stage: Option<Uuid>,
    ) -> Result<Option<Item>> {
        match self.load_in_stage(id, stage).await? {
            Some(item) => self.filter_loaded(item, user, operation).await,
            None => Ok(None),
        }
    }

    /// The rest of [`Self::load_for_view_filtered_in`] for an item the caller
    /// has just read: the access check and the field filter.
    pub(crate) async fn filter_loaded(
        &self,
        mut item: Item,
        user: &UserContext,
        operation: &str,
    ) -> Result<Option<Item>> {
        if !self.check_access(&item, operation, user).await? {
            return Ok(None);
        }
        self.filter_item_fields(&mut item, user, operation).await;
        Ok(Some(item))
    }

    /// Id-stream seam (Story 3.2 AC-3): given rank-ordered candidate items,
    /// return the page the viewer may see.
    ///
    /// Two tiers: (1) per-item `check_access` over the candidates, bounded to the
    /// candidate set (not the corpus), collecting up to `page_size` visible items
    /// in **rank order**; (2) the field layer — **one** `field_access_decisions`
    /// dispatch per **distinct type** (the union of that type's field names),
    /// applied to every item of that type. N+1-free at the field layer
    /// (O(distinct types)).
    ///
    /// The SQL item-access predicate (first tier) and the over-fetch/backfill
    /// loop that feeds more candidates when the page underfills are **Story 3.4**
    /// (§4); this seam is what 3.4 wraps that loop around.
    pub async fn filter_page_for_view(
        &self,
        candidates: Vec<Item>,
        user: &UserContext,
        operation: &str,
        page_size: usize,
    ) -> Vec<Item> {
        // Tier 1 — per-item access, rank order preserved, bounded to page_size.
        let mut visible: Vec<Item> = Vec::with_capacity(page_size.min(candidates.len()));
        for item in candidates {
            if visible.len() >= page_size {
                break;
            }
            // A DB/stage error denies (matches check_access's conservative posture).
            if self
                .check_access(&item, operation, user)
                .await
                .unwrap_or(false)
            {
                visible.push(item);
            }
        }

        self.filter_visible_fields(&mut visible, user, operation)
            .await;
        visible
    }

    /// The items of `candidates` that `user` may `operation`, in their order,
    /// each cut to the fields `user` may `operation`: the rule of
    /// [`Self::filter_page_for_view`], decided for the whole batch in a fixed
    /// number of statements however many candidates there are
    /// ([`Self::access_batch`]). For a page resolving the items its fields
    /// point at.
    pub async fn filter_viewable(
        &self,
        candidates: Vec<Item>,
        user: &UserContext,
        operation: &str,
    ) -> Vec<Item> {
        let allowed = self.access_batch(&candidates, operation, user).await;
        let mut visible: Vec<Item> = candidates
            .into_iter()
            .zip(allowed)
            .filter_map(|(item, allowed)| allowed.then_some(item))
            .collect();
        self.filter_visible_fields(&mut visible, user, operation)
            .await;
        visible
    }

    /// Whether `user` may `operation` each of `items`, in their order: the
    /// decision [`Self::check_access`] makes, with the facts that cost reads
    /// read once for the batch. The stages are read once when more than one
    /// item is off Live (one item off Live reads its own stage, as a single
    /// check does), the group facts of every item in at most one query,
    /// and which media items are used by an item `user` may view a page of uses
    /// at a time for all of them.
    /// A decision that cannot be made denies, as `check_access`'s callers do.
    pub fn access_batch<'a>(
        &'a self,
        items: &'a [Item],
        operation: &'a str,
        user: &'a UserContext,
    ) -> crate::shallow::Shallow<'a, Vec<bool>> {
        crate::shallow::shallow(self.access_batch_boxed(items, operation, user))
    }

    /// `access_batch`'s body, boxed by it (`crate::shallow`): once for the batch,
    /// and no item boxes again.
    async fn access_batch_boxed(
        &self,
        items: &[Item],
        operation: &str,
        user: &UserContext,
    ) -> Vec<bool> {
        if items.is_empty() {
            return Vec::new();
        }
        let off_live = items
            .iter()
            .filter(|item| item.stage_id != LIVE_STAGE_ID)
            .count();
        let stages = if off_live > 1 && !user.is_admin() {
            match self.stage_view().await {
                Ok(view) => Some(view),
                Err(e) => {
                    // Each check then reads its own stage, as a single one does.
                    warn!(error = %e, "stages could not be read for a batch");
                    None
                }
            }
        } else {
            None
        };
        let refs: Vec<&Item> = items.iter().collect();
        let groups = match self.inner.pool.acquire().await {
            Ok(mut conn) => {
                self.group_prefetch_of(&mut conn, &refs, operation, user)
                    .await
            }
            Err(e) => {
                warn!(error = %e, "no connection for group facts; denying grouped items");
                GroupPrefetch::Failed
            }
        };
        let through = self.viewed_through(items, operation, user).await;
        let mut allowed = Vec::with_capacity(items.len());
        for item in items {
            let decision = self
                .gather_access_facts_boxed(
                    item,
                    operation,
                    user,
                    Some(&groups),
                    stages.as_deref(),
                    Some(&through),
                )
                .await
                .map(|facts| crate::access::decide_item_access(&facts).allowed);
            allowed.push(decision.unwrap_or_else(|e| {
                warn!(item_id = %item.id, error = %e, "access check failed, denying");
                false
            }));
        }
        allowed
    }

    /// Check a retrieval batch before using its contents for a provider request.
    /// An unreadable access decision aborts the whole batch.
    pub(crate) async fn visible_context_items(
        &self,
        candidates: Vec<Item>,
        user: &UserContext,
    ) -> Result<Vec<Item>> {
        if candidates.is_empty() {
            return Ok(candidates);
        }
        let facts = self.access_facts_batch(&candidates, "view", user).await?;
        let mut visible = Vec::new();
        for (item, facts) in candidates.into_iter().zip(facts) {
            anyhow::ensure!(
                !matches!(facts.groups, crate::access::GroupAccessFacts::Unreadable),
                "could not read group access facts"
            );
            if crate::access::decide_item_access(&facts).allowed {
                visible.push(item);
            }
        }
        self.filter_visible_fields(&mut visible, user, "view").await;
        Ok(visible)
    }

    /// Whether an item of `item_type` may be a group or in one, and so take a
    /// statement to decide what `user` sees of it.
    pub(crate) async fn may_be_in_a_group(&self, user: &UserContext, item_type: &str) -> bool {
        if crate::group::skips_group_facts(user) {
            return false;
        }
        let types = self.inner.groups.types().await;
        types.map_or(true, |set| set.may_hold(item_type))
    }

    /// Drop from `item`, which is in no group ([`Self::may_be_in_a_group`]),
    /// the fields `user` may not view, with no statement.
    pub(crate) async fn filter_fields_outside_groups(&self, item: &mut Item, user: &UserContext) {
        let Some(fields) = item.fields.as_object() else {
            return;
        };
        let names: Vec<String> = fields.keys().cloned().collect();
        let no_groups = FieldAccessItem { groups: Vec::new() };
        let decisions = self
            .field_access_decisions_on(
                user,
                &item.item_type,
                &names,
                "view",
                Some(&no_groups),
                super::profile_kind::is_own(item, user),
            )
            .await;
        apply_field_decisions(&mut item.fields, &decisions);
    }

    async fn filter_visible_fields(
        &self,
        visible: &mut [Item],
        user: &UserContext,
        operation: &str,
    ) {
        // Tier 2 — field layer: one decision per distinct (type, group
        // context), over the union of that context's fields (B485b).
        let rows: Vec<(Uuid, String, Vec<String>)> = visible
            .iter()
            .filter_map(|item| {
                let obj = item.fields.as_object()?;
                Some((
                    item.id,
                    item.item_type.clone(),
                    obj.keys().cloned().collect(),
                ))
            })
            .collect();
        let rows_of = visible
            .iter()
            .map(|item| (item.id, item.item_type.as_str(), item.author_id));
        let profiles = Self::profile_rows(&self.inner.pool, rows_of, user, false).await;
        let decisions = self
            .field_access_decisions_page(user, &rows, operation, &profiles)
            .await;
        let by_id: HashMap<Uuid, &HashMap<String, bool>> = rows
            .iter()
            .map(|(id, _, _)| *id)
            .zip(decisions.iter())
            .collect();
        for item in visible {
            if let Some(decisions) = by_id.get(&item.id) {
                apply_field_decisions(&mut item.fields, decisions);
            }
        }
    }

    /// List items by type.
    pub async fn list_by_type(&self, item_type: &str) -> Result<Vec<Item>> {
        Item::list_by_type(&self.inner.pool, item_type).await
    }

    /// List published items.
    pub async fn list_published(&self, limit: i64, offset: i64) -> Result<Vec<Item>> {
        Item::list_published(&self.inner.pool, limit, offset).await
    }

    /// The recent published Live items `viewer` may see, newest first: what
    /// the MCP `trovato://recent-items` resource lists (B401). Before B401 it
    /// listed every published Live item, a private group's included.
    ///
    /// Group rules are in the query. For a viewer holding `access content`
    /// (the resource's own gate) that makes the query exact: a published
    /// Live item no group governs is allowed by the item check's published
    /// fast path, which no plugin can deny, and a governed one by the group
    /// predicate alone. Anyone else's rows go through the item check. One of
    /// the item listings the access agreement test checks against
    /// [`crate::access::decide_item_access`].
    pub async fn recent_published_for(
        &self,
        viewer: &UserContext,
        limit: i64,
    ) -> Result<Vec<Item>> {
        let group = self.listing_group_predicate(viewer, None).await;
        let items =
            Item::list_published_in_groups(&self.inner.pool, group.as_ref(), limit, 0).await?;
        if viewer.can("access content") {
            return Ok(items);
        }
        let page_len = items.len();
        Ok(self
            .filter_page_for_view(items, viewer, "view", page_len)
            .await)
    }

    /// List published items promoted to the front page, each with its
    /// comment count.
    pub async fn list_promoted(
        &self,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<crate::models::item::Promoted>> {
        Item::list_promoted_counted(&self.inner.pool, limit, offset).await
    }

    /// One page of the admin content listing and how many items match; see
    /// [`Item::admin_page`]. `order_by` comes from the listing's allowed
    /// columns.
    #[allow(clippy::too_many_arguments)]
    pub async fn admin_page(
        &self,
        item_type: Option<&str>,
        status: Option<i16>,
        title_like: Option<&str>,
        language: Option<&str>,
        translations: bool,
        changed_in: Option<Uuid>,
        order_by: &str,
        limit: i64,
        offset: i64,
    ) -> Result<(Vec<Item>, i64)> {
        Item::admin_page(
            &self.inner.pool,
            item_type,
            status,
            title_like,
            language,
            translations,
            changed_in,
            order_by,
            limit,
            offset,
        )
        .await
    }

    /// List items with filtering and return total count for pagination.
    pub async fn list_filtered(
        &self,
        item_type: Option<&str>,
        status: Option<i16>,
        author_id: Option<Uuid>,
        group: Option<&crate::group::GroupPredicate>,
        limit: i64,
        offset: i64,
    ) -> Result<(Vec<Item>, i64)> {
        let items = Item::list_filtered(
            &self.inner.pool,
            item_type,
            status,
            author_id,
            group,
            limit,
            offset,
        )
        .await?;
        let total =
            Item::count_filtered(&self.inner.pool, item_type, status, author_id, group).await?;
        Ok((items, total))
    }

    /// The items of `item_type`, restricted by `group` (see
    /// [`Self::listing_group_predicate`]): the REST list of one type, before
    /// the caller narrows statuses and checks access.
    pub async fn list_of_type(
        &self,
        item_type: &str,
        group: Option<&crate::group::GroupPredicate>,
    ) -> Result<Vec<Item>> {
        Item::list_of_type(&self.inner.pool, item_type, group).await
    }

    /// Published items of `item_type` whose title starts with `prefix`
    /// (case-insensitive, `%` and `_` taken literally), by title, at most
    /// `limit`, restricted by `group` (see [`Self::listing_group_predicate`]): the
    /// candidates an autocomplete shows, before the caller's access decides
    /// which of them it may (see [`Self::filter_page_for_view`]). Content
    /// alone: a type of another kind has none.
    pub async fn title_prefix_candidates(
        &self,
        item_type: &str,
        prefix: &str,
        group: Option<&crate::group::GroupPredicate>,
        limit: i64,
    ) -> Result<Vec<Item>> {
        self.title_prefix_rows(item_type, prefix, group, limit, true)
            .await
    }

    /// Published content on Live whose title starts with `prefix`, whatever its
    /// type, in title order, at most `limit`: the candidates a menu link's form
    /// offers, before the caller's access decides which of them it may
    /// ([`Self::filter_viewable`]). `prefix` and `group` are as in
    /// [`Self::title_prefix_candidates`].
    ///
    /// The bounds on the title are what the title index answers; the pattern is what
    /// decides. The upper one is the prefix with the character that sorts after
    /// every other. A prefix that ends in a digit has none: titles are sorted by the
    /// number, so "Item 10" is not next to "Item 1".
    pub(crate) async fn pages_titled(
        &self,
        prefix: &str,
        group: Option<&crate::group::GroupPredicate>,
        limit: i64,
    ) -> Result<Vec<Item>> {
        const SORTED: &str = "lower(title) COLLATE trovato_natural";
        let pattern = starts_with(prefix);
        let group = group
            .map(|g| format!(" AND {}", g.to_sql()))
            .unwrap_or_default();
        let below = if prefix.chars().next_back().is_some_and(char::is_numeric) {
            ""
        } else {
            " AND lower(title) COLLATE trovato_natural < lower($1 || U&'\\FFFF') COLLATE trovato_natural"
        };
        sqlx::query_as::<_, Item>(sqlx::AssertSqlSafe(format!(
            "SELECT id, current_revision_id, type, title, author_id, status, created, changed, \
             promote, sticky, fields, stage_id, language, item_group_id, retention_days, comment_mode, kind \
             FROM item WHERE {SORTED} >= lower($1) COLLATE trovato_natural{below} \
             AND title ILIKE $2 AND status = 1 AND stage_id = $3 AND {kind}{tenant}{group} \
             ORDER BY {SORTED}, id LIMIT $4",
            kind = crate::content::kind::listable_predicate(),
            tenant = crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(prefix)
        .bind(&pattern)
        .bind(crate::models::stage::LIVE_STAGE_ID)
        .bind(limit)
        .fetch_all(&self.inner.pool)
        .await
        .context("failed to find pages by title")
    }

    /// [`Self::title_prefix_candidates`] for a reference field that declares
    /// `item_type` its target, whatever that type's kind: the caller has
    /// checked the declaration, and cuts the rows of another kind to what the
    /// viewer may browse ([`Self::browsable`]).
    pub(crate) async fn reference_candidates(
        &self,
        item_type: &str,
        prefix: &str,
        group: Option<&crate::group::GroupPredicate>,
        limit: i64,
    ) -> Result<Vec<Item>> {
        self.title_prefix_rows(item_type, prefix, group, limit, false)
            .await
    }

    /// Those of `items` that `user` may browse: every content item (its access
    /// is the caller's to check), and the media the library and the picker
    /// would offer them ([`crate::content::media::may_use_among`]), not one
    /// they only see where content uses it. Any other kind is left to the item
    /// check. Reads nothing when no item is media.
    pub(crate) async fn browsable(
        &self,
        mut items: Vec<Item>,
        user: &UserContext,
    ) -> Result<Vec<Item>> {
        let is_media = |i: &Item| i.kind == crate::content::kind::MEDIA_CODE;
        let media: Vec<Uuid> = items.iter().filter(|i| is_media(i)).map(|i| i.id).collect();
        if !media.is_empty() {
            let usable =
                crate::content::media::may_use_among(&self.inner.pool, user, &media).await?;
            items.retain(|i| !is_media(i) || usable.contains(&i.id));
        }
        Ok(items)
    }

    async fn title_prefix_rows(
        &self,
        item_type: &str,
        prefix: &str,
        group: Option<&crate::group::GroupPredicate>,
        limit: i64,
        content_only: bool,
    ) -> Result<Vec<Item>> {
        let kind = if content_only {
            format!(" AND {}", crate::content::kind::listable_predicate())
        } else {
            format!(" AND {}", crate::content::kind::referable_predicate())
        };
        let pattern = starts_with(prefix);
        let group = group
            .map(|g| format!(" AND {}", g.to_sql()))
            .unwrap_or_default();
        sqlx::query_as::<_, Item>(sqlx::AssertSqlSafe(format!(
            "SELECT id, current_revision_id, type, title, author_id, status, created, changed, \
             promote, sticky, fields, stage_id, language, item_group_id, retention_days, comment_mode, kind \
             FROM item WHERE type = $1 AND title ILIKE $2 AND status = 1{kind}{tenant}{group} \
             ORDER BY title LIMIT $3",
            tenant = crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(item_type)
        .bind(&pattern)
        .bind(limit)
        .fetch_all(&self.inner.pool)
        .await
        .context("autocomplete candidates")
    }

    /// Find items that reference `target_id` in the `field_name` RecordReference
    /// field, via GIN-indexed JSONB containment (P11g / D-57).
    ///
    /// Superset-correct reverse-reference resolution — every referring item, no
    /// silent cap — replacing the former `LIMIT 50` per-type scan. `item_type`
    /// optionally scopes to one content type. See [`Item::find_referencing`].
    pub async fn find_referencing(
        &self,
        item_type: Option<&str>,
        field_name: &str,
        target_id: Uuid,
    ) -> Result<Vec<Item>> {
        Item::find_referencing(&self.inner.pool, item_type, field_name, target_id).await
    }

    /// Load an item and some or all of its revisions, for this user.
    ///
    /// The one access path every revision read takes: the history page, the
    /// preview and the compare. A revision is an editor's view of the item, so
    /// the item answers to `view` first (a refusal is [`RevisionAccess::NotFound`],
    /// as for a missing item) and then to `edit` ([`RevisionAccess::Forbidden`]).
    ///
    /// [`RevisionSelection::Ids`] loads the named revisions with one query scoped
    /// to the item, so a revision id is never trusted on its own: one that
    /// belongs to another item, or to none, is not found. They come back in the
    /// order asked for.
    ///
    /// Every revision's `fields` is cut to what `accessible_fields(.., "view")`
    /// allows, in one batched decision over the names all of them carry. A field
    /// the user may not see is therefore absent from every snapshot, and a
    /// comparison of two snapshots cannot report it even as removed. Nor can it a
    /// comment's link to an item the user may not open.
    pub async fn load_revisions(
        &self,
        item_id: Uuid,
        which: RevisionSelection<'_>,
        user: &UserContext,
    ) -> std::result::Result<ItemRevisions, RevisionAccess> {
        let item = self
            .load(item_id)
            .await
            .map_err(RevisionAccess::Failed)?
            // A translation's history is its original's to open
            // (`Self::load_translation_history`).
            // And a profile has no screen of items.
            .filter(|item| {
                !matches!(
                    item.kind,
                    PROFILE_CODE | crate::content::kind::TRANSLATION_CODE
                )
            })
            .ok_or(RevisionAccess::NotFound)?;
        if !self
            .check_access(&item, "view", user)
            .await
            .map_err(RevisionAccess::Failed)?
        {
            return Err(RevisionAccess::NotFound);
        }
        if !self
            .may_read_revisions(&item, user)
            .await
            .map_err(RevisionAccess::Failed)?
        {
            return Err(RevisionAccess::Forbidden);
        }

        let mut revisions = self.selected_revisions(item_id, which).await?;

        let mut names: Vec<String> = revisions
            .iter()
            .filter_map(|r| r.fields.as_object())
            .flat_map(|o| o.keys().cloned())
            .collect();
        names.sort();
        names.dedup();
        if !names.is_empty() {
            let visible: std::collections::HashSet<String> = self
                .accessible_fields_of(user, &item, &names, "view")
                .await
                .into_iter()
                .collect();
            for revision in &mut revisions {
                if let Some(fields) = revision.fields.as_object_mut() {
                    fields.retain(|name, _| visible.contains(name));
                }
            }
        }
        if item.kind == crate::content::kind::COMMENT_CODE {
            self.drop_hidden_links(&item.item_type, &mut revisions, user)
                .await
                .map_err(RevisionAccess::Failed)?;
        }

        Ok(ItemRevisions { item, revisions })
    }

    /// Take out of `revisions`, of a comment of the type `item_type`, every link to an
    /// item `user` may not open, or to none, asking once about the items of all of them.
    async fn drop_hidden_links(
        &self,
        item_type: &str,
        revisions: &mut [ItemRevision],
        user: &UserContext,
    ) -> Result<()> {
        use crate::display::link_targets::{drop_hidden, named, viewable};
        let types = self.inner.content_types.get().context("no content types")?;
        let Some(definition) = types.get_or_load(item_type).await? else {
            return Ok(());
        };
        let mut ids = std::collections::BTreeSet::new();
        for revision in &*revisions {
            named(&revision.fields, &definition.fields, &mut ids);
        }
        if ids.is_empty() {
            return Ok(());
        }
        let shown = viewable(self, user, &ids).await;
        for revision in revisions {
            drop_hidden(&mut revision.fields, &definition.fields, &shown);
        }
        Ok(())
    }

    /// The Live history of item `item_id`, or the versions of it that are asked
    /// for, in that order: one that is not its own is not found.
    pub(super) async fn selected_revisions(
        &self,
        item_id: Uuid,
        which: RevisionSelection<'_>,
    ) -> std::result::Result<Vec<ItemRevision>, RevisionAccess> {
        let RevisionSelection::Ids(ids) = which else {
            return Item::get_revisions(&self.inner.pool, item_id)
                .await
                .map_err(RevisionAccess::Failed);
        };
        let found = Item::get_revisions_by_ids(&self.inner.pool, item_id, ids)
            .await
            .map_err(RevisionAccess::Failed)?;
        ids.iter()
            .map(|id| found.iter().find(|r| r.id == *id).cloned())
            .collect::<Option<Vec<_>>>()
            .ok_or(RevisionAccess::NotFound)
    }

    /// Whether `user`, who may view `item`, may read its revision history: an
    /// editor of the item through their edit access, anyone else through
    /// [`VIEW_REVISIONS`]. The view check is the caller's, asked first, so an
    /// item the user may not see stays a 404.
    pub async fn may_read_revisions(&self, item: &Item, user: &UserContext) -> Result<bool> {
        if user.can(VIEW_REVISIONS) {
            return Ok(true);
        }
        self.check_access(item, "edit", user).await
    }

    /// Whether `user` may delete past revisions of `item`: [`DELETE_REVISIONS`]
    /// and delete access to the item itself, as Drupal asks.
    pub async fn may_delete_revisions(&self, item: &Item, user: &UserContext) -> Result<bool> {
        if !user.can(DELETE_REVISIONS) {
            return Ok(false);
        }
        self.check_access(item, "delete", user).await
    }

    /// Delete one past revision of an item.
    ///
    /// The item's current revision is never deleted: it is what the item row
    /// holds, and the row points at it. Access is [`Self::may_delete_revisions`]
    /// after the item is visible to the user at all; a revision id that is not
    /// one of this item's is not found.
    pub async fn delete_revision(
        &self,
        item_id: Uuid,
        revision_id: Uuid,
        user: &UserContext,
    ) -> std::result::Result<(), RevisionDeleted> {
        let item = self
            .load(item_id)
            .await
            .map_err(RevisionDeleted::Failed)?
            .ok_or(RevisionDeleted::NotFound)?;
        if !self
            .check_access(&item, "view", user)
            .await
            .map_err(RevisionDeleted::Failed)?
        {
            return Err(RevisionDeleted::NotFound);
        }
        if !self
            .may_delete_revisions(&item, user)
            .await
            .map_err(RevisionDeleted::Failed)?
        {
            return Err(RevisionDeleted::Forbidden);
        }
        if item.current_revision_id == Some(revision_id) {
            return Err(RevisionDeleted::Current);
        }
        let deleted = Item::delete_revision(&self.inner.pool, item_id, revision_id)
            .await
            .map_err(RevisionDeleted::Failed)?;
        if !deleted {
            return Err(RevisionDeleted::NotFound);
        }
        // The item row itself did not change, but `item_revision` is part of
        // what `CacheKind::Items` covers (`cache::generation::CacheKind::for_table`),
        // so every server bumps its generation here too, the same as any other
        // write that touches this item.
        self.invalidate(item_id);
        info!(item_id = %item_id, revision_id = %revision_id, "revision deleted");
        // A translation's words are of the kind its original is. With no original to be
        // found, by now gone or not read, the row says less.
        let kind = if item.kind == super::kind::TRANSLATION_CODE {
            sqlx::query_scalar(
                "SELECT o.kind FROM item i JOIN item o ON o.id = i.host_id WHERE i.id = $1",
            )
            .bind(item_id)
            .fetch_optional(&self.inner.pool)
            .await
            .ok()
            .flatten()
            .unwrap_or(PROFILE_CODE)
        } else {
            item.kind
        };
        let mut details = serde_json::json!({ "revision_id": revision_id });
        Self::audit_title(&mut details, kind, &item.title);
        self.audit("delete_revision", item_id, Some(user), details)
            .await;
        Ok(())
    }

    /// Revert an item to a previous revision.
    pub async fn revert_to_revision(
        &self,
        item_id: Uuid,
        revision_id: Uuid,
        user: &UserContext,
    ) -> Result<Item> {
        // Load item to check access
        let item = self
            .load_ordinary(item_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("item not found"))?;

        if !self.check_access(&item, "edit", user).await? {
            anyhow::bail!("access denied");
        }

        let revision = Item::get_revision(&self.inner.pool, revision_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("revision not found"))?;
        if revision.item_id != item_id {
            anyhow::bail!("revision does not belong to this item");
        }
        // The address the revision recorded, when it recorded one (BG15x): a
        // revision saved before addresses were recorded keeps the current one,
        // which its type's pattern does not rewrite either.
        let recorded: Option<Option<String>> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT alias FROM item_revision WHERE id = $1 AND item_id = $2{}",
            crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(revision_id)
        .bind(item_id)
        .fetch_optional(&self.inner.pool)
        .await
        .context("failed to read the revision's address")?;
        let alias = match recorded.flatten() {
            None => crate::content::item_alias::AliasWrite::Retain,
            Some(alias) if alias.is_empty() => crate::content::item_alias::AliasWrite::Clear,
            Some(alias) => crate::content::item_alias::AliasWrite::Set(alias),
        };

        // A menu link leads where its address leads now, not where it did then.
        let mut fields = revision.fields;
        if item.kind == crate::content::kind::MENU_LINK_CODE {
            let mut conn = self.inner.pool.acquire().await?;
            let tenant: Uuid = sqlx::query_scalar("SELECT tenant_id FROM item WHERE id = $1")
                .bind(item_id)
                .fetch_one(&mut *conn)
                .await
                .context("failed to read the link's site")?;
            crate::models::menu_link_store::lead_as_written(&mut conn, tenant, &mut fields).await?;
        }

        // A revert is an update whose values are the revision's, so it is one:
        // the same gates (a published state that differs needs `publish
        // content`, a field the user may not edit is copied back from the item
        // rather than reverted), the same presave tap, file references, alias,
        // index and taps as any other edit.
        let updated = self
            .update_addressed(
                item_id,
                UpdateItem {
                    author_id: None,
                    created: None,
                    stage_id: None,
                    title: Some(revision.title),
                    status: Some(crate::content::kind::status_of_item(
                        item.kind,
                        revision.status,
                    )),
                    promote: None,
                    sticky: None,
                    fields: Some(fields),
                    log: Some(format!("Reverted to revision {revision_id}")),
                },
                None,
                None,
                alias,
                user,
            )
            .await?
            .ok_or_else(|| anyhow::anyhow!("failed to revert item"))?;

        info!(item_id = %item_id, revision_id = %revision_id, "item reverted");
        Ok(updated)
    }

    /// An item joined or left a group (B298a). The item is not re-saved:
    /// its cached copy and cache tags are invalidated, `event_json` goes to
    /// `tap_group_relationship`, and `tap_item_update_index` lets search
    /// indexers refresh its entry.
    pub(crate) async fn grouping_changed(&self, item_id: Uuid, event_json: &str) {
        self.invalidate(item_id);
        // The menus hold which groups a page is in, for who may read its title.
        crate::menu::invalidate_config_menus();
        self.group_event(event_json).await;
        let background =
            crate::services::system_account::context_or_unloaded(&self.inner.pool).await;
        match self.load(item_id).await {
            Ok(Some(item)) => match told(&item) {
                Ok(json) => {
                    self.dispatch_item_tap("tap_item_update_index", item.kind, &json, &background)
                        .await;
                }
                Err(e) => warn!(item_id = %item_id, error = %e, "serialize item for index tap"),
            },
            Ok(None) => {}
            Err(e) => warn!(item_id = %item_id, error = %e, "load grouped item for index tap"),
        }
    }

    /// Dispatch `tap_group_relationship` (B298a) with `event_json`: a
    /// notification, its answers unread.
    pub(crate) async fn group_event(&self, event_json: &str) {
        let system = crate::services::system_account::context_or_unloaded(&self.inner.pool).await;
        let state = self.tap_state(&system);
        self.inner
            .dispatcher
            .dispatch("tap_group_relationship", event_json, state)
            .await;
    }

    /// Invalidate a cached item, here and on every other server (which clear
    /// that site's items, or every site's when the site is not known). Call it
    /// after the write commits.
    pub fn invalidate(&self, id: Uuid) {
        // The site the item belongs to: the cached entry's, else the site the
        // write ran in. Outside a site's request (a command, a job with no
        // site) on a server that does not hold the item it cannot be told,
        // and every site's entries go, as before.
        let tenant = self
            .inner
            .cache
            .get(&id)
            .map(|(_, tenant)| tenant)
            .or_else(crate::tenant_scope::tenant);
        self.inner.cache.invalidate(&id);
        match tenant {
            Some(tenant) => bump_tenant(CacheKind::Items, tenant),
            None => bump(CacheKind::Items),
        }
        crate::edge_cache::purge([
            crate::edge_cache::tags::item_tag(id),
            crate::edge_cache::tags::ITEMS.to_string(),
        ]);
        // A media item a site's theme prints: its header changed with it.
        if self.theme_prints(|items| items.contains(&id)) {
            crate::theme::choice::announce();
        }
    }

    /// Drop the translations `ids` from this server's cache, after the item
    /// they are of was deleted or moved: they went with it. [`Self::invalidate`]
    /// of that item tells the other servers.
    pub(super) fn forget_translations(&self, ids: &[Uuid]) {
        for id in ids {
            self.inner.cache.invalidate(id);
        }
    }

    /// Whether `used` holds of the media items the sites' themes print.
    fn theme_prints(&self, used: impl Fn(&std::collections::HashSet<Uuid>) -> bool) -> bool {
        self.inner
            .theme
            .get()
            .is_some_and(|theme| used(&theme.map().image_items))
    }

    /// Clear all cached items, here and on every other server.
    pub fn clear_cache(&self) {
        self.clear_local();
        bump(CacheKind::Items);
    }

    /// Clear this server's item cache only: what another server's bump does
    /// here.
    pub fn clear_local(&self) {
        self.inner.cache.invalidate_all();
    }

    /// Clear this server's cached items of one site, and no other site's:
    /// what another server's [`bump_tenant`] does here.
    pub fn clear_local_tenant(&self, tenant: Uuid) {
        drop_entries(&self.inner.cache, |_, (_, entry_tenant)| {
            *entry_tenant == tenant
        });
    }

    /// Every stage and the resolved workflow, read from Postgres.
    ///
    /// Two queries (`Stage::list_all` and the [`WORKFLOW_KEY`] variable), not
    /// cached: stages are few, and a stage change made on one server must hold
    /// on every server at once.
    pub async fn stage_view(&self) -> Result<Arc<StageView>> {
        let stages = Stage::list_all(&self.inner.pool).await?;
        let value = SiteConfig::get(&self.inner.pool, WORKFLOW_KEY).await?;
        let workflow = Workflow::resolve(value.as_ref(), &stages);
        Ok(Arc::new(StageView { stages, workflow }))
    }

    /// Whether `user` may move an item from stage `from` to stage `to`: the one
    /// rule `create`, `update` and [`Self::move_targets`] apply
    /// (`docs/design/stage-workflow.md`).
    ///
    /// The workflow half: a transition from `from` to `to` whose permission the
    /// user holds. The other half, that the user may edit the item (a plugin's
    /// Deny included), is the caller's, decided before this is asked. An
    /// administrator may move any item to any stage that exists. A stage that
    /// does not exist is never a target.
    fn may_move(view: &StageView, from: Uuid, to: Uuid, user: &UserContext) -> bool {
        if view.stage(to).is_none() {
            return false;
        }
        if user.is_admin() {
            return true;
        }
        view.workflow().allows(from, to, user)
    }

    /// The stages `user` may move `item` to, in stage order, excluding the one
    /// it is on. Empty when they may move it nowhere. What a stage selector
    /// offers, decided by the same rule [`Self::update`] applies.
    pub async fn move_targets(&self, item: &Item, user: &UserContext) -> Result<Vec<Stage>> {
        if !self.check_access(item, "edit", user).await? {
            return Ok(Vec::new());
        }
        let view = self.stage_view().await?;
        Ok(view
            .stages()
            .iter()
            .filter(|s| s.id != item.stage_id)
            .filter(|s| Self::may_move(&view, item.stage_id, s.id, user))
            .cloned()
            .collect())
    }

    /// The stages `user` could move some item to, in stage order: every stage
    /// `to` for which `may_move` holds from at least one other stage that
    /// exists. Empty when they may move nothing anywhere.
    ///
    /// What a bulk move offers before any item is chosen; each item's move is
    /// still decided by [`Self::update`] when it runs. Pure over `view`: no
    /// query beyond the [`Self::stage_view`] the caller already read.
    ///
    /// Only the pairs that can pass are asked: any two stages for an
    /// administrator, else the workflow's transitions (`may_move` allows a
    /// non-administrator nothing else), so the cost follows the transitions
    /// rather than every pair of stages.
    pub fn stages_movable_to(view: &StageView, user: &UserContext) -> Vec<Stage> {
        let targets: HashSet<Uuid> = if user.is_admin() {
            match view.stages() {
                [first, second, ..] => view
                    .stages()
                    .iter()
                    .filter(|to| {
                        let from = if to.id == first.id {
                            second.id
                        } else {
                            first.id
                        };
                        Self::may_move(view, from, to.id, user)
                    })
                    .map(|s| s.id)
                    .collect(),
                _ => HashSet::new(),
            }
        } else {
            view.workflow()
                .transitions()
                .iter()
                .filter(|t| t.from != t.to && view.stage(t.from).is_some())
                .filter(|t| Self::may_move(view, t.from, t.to, user))
                .map(|t| t.to)
                .collect()
        };
        view.stages()
            .iter()
            .filter(|s| targets.contains(&s.id))
            .cloned()
            .collect()
    }

    /// Get cache size.
    pub fn cache_size(&self) -> usize {
        self.inner.cache.entry_count() as usize
    }
}

/// The plugin and operation pairs whose ignored write grant to a visitor who
/// is not signed in has been logged (B378). A repeat costs one uncontended
/// lock and two borrowed lookups, with no allocation.
#[derive(Default)]
struct IgnoredGrants {
    seen: std::sync::Mutex<HashMap<String, std::collections::HashSet<String>>>,
}

impl IgnoredGrants {
    /// Record `plugin` granting `operation`; `true` the first time only.
    fn first(&self, plugin: &str, operation: &str) -> bool {
        let Ok(mut seen) = self.seen.lock() else {
            return false;
        };
        if seen.get(plugin).is_some_and(|ops| ops.contains(operation)) {
            return false;
        }
        seen.entry(plugin.to_string())
            .or_default()
            .insert(operation.to_string())
    }
}

/// The verdict one plugin's `tap_item_access` answer counts as, logging
/// a grant the kernel ignores ([`warn_ignored_grant`]).
fn plugin_verdict(
    r: &crate::tap::TapResult,
    grant_counts: bool,
    operation: &str,
) -> crate::access::PluginVerdict {
    let Ok(a) = serde_json::from_str::<AccessResult>(&r.output) else {
        crate::access::warn_unreadable(&r.plugin_name, "tap_item_access");
        return crate::access::PluginVerdict::Deny;
    };
    let verdict = access_result_verdict(&a);
    if matches!(
        verdict,
        crate::access::PluginVerdict::Grant | crate::access::PluginVerdict::GrantUnpublished
    ) && !grant_counts
    {
        let _ = warn_ignored_grant(&r.plugin_name, operation);
    }
    verdict
}

/// The kernel verdict a plugin's [`AccessResult`] maps to.
///
/// Fails closed: a verdict this kernel does not map, one a newer SDK added,
/// is [`crate::access::PluginVerdict::Deny`], never a grant. Access never opens
/// by accident. `access_result_mapping_names_every_variant` fails when the SDK
/// gains a variant, so a new one gets a deliberate mapping here.
fn access_result_verdict(a: &AccessResult) -> crate::access::PluginVerdict {
    match a {
        AccessResult::Grant => crate::access::PluginVerdict::Grant,
        AccessResult::GrantUnpublished => crate::access::PluginVerdict::GrantUnpublished,
        AccessResult::Deny => crate::access::PluginVerdict::Deny,
        AccessResult::Neutral => crate::access::PluginVerdict::Neutral,
        other => {
            tracing::warn!(
                verdict = ?other,
                "tap_item_access returned a verdict this kernel does not map; denying"
            );
            crate::access::PluginVerdict::Deny
        }
    }
}

/// The fields of `fields` (an item's stored field document) a plugin whose
/// manifest declares `access` is sent about an item of `item_type`: those it
/// declared for that type that the item has, and no other (B411).
pub(crate) fn declared_input_fields(
    access: &crate::plugin::AccessDecl,
    item_type: &str,
    fields: &serde_json::Value,
) -> std::collections::BTreeMap<String, serde_json::Value> {
    access
        .fields_for(item_type)
        .iter()
        .filter_map(|name| fields.get(name).map(|value| (name.clone(), value.clone())))
        .collect()
}

/// Log, once per plugin and operation in this process, that `plugin`
/// granted `operation` to a visitor who is not signed in and that the Grant
/// was ignored (B378): [`crate::access::decide::step_plugins`] counts it as
/// Neutral. Returns whether it logged.
fn warn_ignored_grant(plugin: &str, operation: &str) -> bool {
    static WARNED: std::sync::LazyLock<IgnoredGrants> =
        std::sync::LazyLock::new(IgnoredGrants::default);
    log_ignored_grant(&WARNED, plugin, operation)
}

/// [`warn_ignored_grant`] against the record `seen`.
fn log_ignored_grant(seen: &IgnoredGrants, plugin: &str, operation: &str) -> bool {
    let first = seen.first(plugin, operation);
    if first {
        warn!(
            plugin,
            operation,
            "tap_item_access granted an operation other than view to a visitor who is not \
             signed in; the Grant is ignored"
        );
    }
    first
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// When the stages cannot be read, every row the plugins were to decide
    /// is denied: a filter's options (B436) have no later check.
    #[tokio::test]
    async fn rows_whose_stages_cannot_be_read_are_denied() {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .acquire_timeout(Duration::from_millis(200))
            .connect_lazy("postgres://nobody@127.0.0.1:1/none")
            .unwrap();
        let runtime = Arc::new(
            crate::plugin::PluginRuntime::new(&crate::plugin::PluginConfig::default()).unwrap(),
        );
        let registry = Arc::new(crate::tap::TapRegistry::from_plugins(&runtime));
        let items = ItemService::new(
            pool.clone(),
            Arc::new(TapDispatcher::new(runtime, registry)),
            RequestServices::for_background(pool, None, None, reqwest::Client::new()),
            Duration::from_secs(60),
            Default::default(),
        );
        let row = crate::search::RegionRow {
            id: Uuid::now_v7(),
            item_type: "page".to_string(),
            author_id: Uuid::now_v7(),
            status: 0,
            stage_id: LIVE_STAGE_ID,
            kind: 0,
            fields: serde_json::Value::Null,
        };
        let id = row.id;
        let viewer = UserContext::authenticated(Uuid::now_v7(), vec!["view any content".into()]);
        let correction = items.search_plugin_correction(vec![row], &viewer).await;
        assert_eq!(correction.denied, [id]);
        assert!(correction.granted.is_empty());
    }

    /// The variant names, sorted, of `pub enum {name}` in the SDK's `types.rs`, read
    /// from its source so a variant added there without a mapping update here
    /// fails the mapping tests below.
    fn sdk_enum_variants(name: &str) -> Vec<String> {
        let source = include_str!("../../../plugin-sdk/src/types.rs");
        let start = source
            .find(&format!("pub enum {name} {{"))
            .unwrap_or_else(|| panic!("pub enum {name} in the SDK"));
        let body = &source[start..];
        let body = &body[body.find('{').unwrap() + 1..body.find("\n}").unwrap()];
        enum_variant_names(body)
    }

    /// The variant names in an enum body: the identifier that opens each
    /// line at nesting depth zero, skipping comments and attributes, so the
    /// fields of a struct or tuple variant written over several lines are
    /// not taken for variants. Sorted.
    fn enum_variant_names(body: &str) -> Vec<String> {
        let mut depth = 0usize;
        let mut names = std::collections::BTreeSet::new();
        for line in body.lines().map(str::trim) {
            let code = line.split("//").next().unwrap_or("");
            if depth == 0 && !code.is_empty() && !code.starts_with('#') {
                let name: String = code
                    .chars()
                    .take_while(|c| c.is_alphanumeric() || *c == '_')
                    .collect();
                if !name.is_empty() {
                    names.insert(name);
                }
            }
            for c in code.chars() {
                match c {
                    '{' | '(' | '[' => depth += 1,
                    '}' | ')' | ']' => depth = depth.saturating_sub(1),
                    _ => {}
                }
            }
        }
        names.into_iter().collect()
    }

    /// The variant parser takes each variant once, whatever shape it has.
    #[test]
    fn enum_variant_names_skip_the_fields_of_multiline_variants() {
        let body = r#"
    /// A unit variant.
    Grant,
    #[serde(rename = "x")]
    Deny(String),
    Detailed {
        /// Why.
        reason: String,
        codes: Vec<(u8, u8)>,
    },
    Tuple(
        String,
        u32,
    ),
    Neutral, // trailing comment
"#;
        assert_eq!(
            enum_variant_names(body),
            ["Deny", "Detailed", "Grant", "Neutral", "Tuple"]
        );
    }

    /// Every current `AccessResult` variant, named, with the verdict it maps
    /// to; and the list is the SDK's whole list, so a new variant fails here
    /// until it is mapped on purpose rather than silently denying.
    #[test]
    fn access_result_mapping_names_every_variant() {
        use crate::access::PluginVerdict;
        let mapping = [
            ("Grant", AccessResult::Grant, PluginVerdict::Grant),
            (
                "GrantUnpublished",
                AccessResult::GrantUnpublished,
                PluginVerdict::GrantUnpublished,
            ),
            ("Deny", AccessResult::Deny, PluginVerdict::Deny),
            ("Neutral", AccessResult::Neutral, PluginVerdict::Neutral),
        ];
        assert_eq!(
            sdk_enum_variants("AccessResult"),
            mapping
                .iter()
                .map(|(n, ..)| n.to_string())
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>(),
            "AccessResult gained or lost a variant: map it in access_result_verdict"
        );
        for (name, result, verdict) in mapping {
            assert_eq!(
                serde_json::to_string(&result).unwrap(),
                format!("\"{name}\"")
            );
            assert_eq!(access_result_verdict(&result), verdict, "{name}");
        }
    }

    /// Every current `FieldAccessResult` variant, named, with whether it
    /// hides the field; and the list is the SDK's whole list.
    #[test]
    fn field_access_result_mapping_names_every_variant() {
        let mapping = [
            ("Allow", FieldAccessResult::Allow, false),
            ("Deny", FieldAccessResult::Deny, true),
            ("NoOpinion", FieldAccessResult::NoOpinion, false),
        ];
        assert_eq!(
            sdk_enum_variants("FieldAccessResult"),
            mapping
                .iter()
                .map(|(n, ..)| n.to_string())
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>(),
            "FieldAccessResult gained or lost a variant: map it in field_access_denies"
        );
        for (name, result, hides) in mapping {
            assert_eq!(
                serde_json::to_string(&result).unwrap(),
                format!("\"{name}\"")
            );
            assert_eq!(field_access_denies(&result), hides, "{name}");
        }
    }

    /// Each plugin is sent the fields it declared for the item's type and no
    /// other: two plugins declaring different fields of one type get two
    /// different maps, and a type a plugin declared nothing for gets none.
    #[test]
    fn each_plugin_gets_only_its_own_declared_fields() {
        let doc = serde_json::json!({
            "field_audience": "members",
            "field_venue": "hall",
            "field_secret": "s3cret"
        });
        let one = crate::plugin::AccessDecl {
            fields: [("trip".to_string(), vec!["field_audience".to_string()])].into(),
        };
        let two = crate::plugin::AccessDecl {
            fields: [(
                "trip".to_string(),
                vec!["field_venue".to_string(), "field_missing".to_string()],
            )]
            .into(),
        };
        let first = declared_input_fields(&one, "trip", &doc);
        let second = declared_input_fields(&two, "trip", &doc);
        assert_eq!(
            first.keys().collect::<Vec<_>>(),
            ["field_audience"],
            "{first:?}"
        );
        assert_eq!(first["field_audience"], "members");
        assert_eq!(
            second.keys().collect::<Vec<_>>(),
            ["field_venue"],
            "{second:?}"
        );
        assert!(declared_input_fields(&one, "event", &doc).is_empty());
        assert!(declared_input_fields(&one, "trip", &serde_json::Value::Null).is_empty());
    }

    /// An ignored write grant is logged once per plugin and operation: a
    /// repeat is silent, and another operation or another plugin logs again.
    #[test]
    fn an_ignored_grant_is_logged_once_per_plugin_and_operation() {
        let seen = IgnoredGrants::default();
        assert!(log_ignored_grant(&seen, "blog", "edit"));
        assert!(!log_ignored_grant(&seen, "blog", "edit"));
        assert!(log_ignored_grant(&seen, "blog", "delete"));
        assert!(log_ignored_grant(&seen, "media", "edit"));
        assert!(!log_ignored_grant(&seen, "media", "edit"));
        assert!(!log_ignored_grant(&seen, "blog", "delete"));
    }

    // =======================================================================
    // G-VIEW-OUTPUT-JSON-ENCODED (Argus M3): view-tap output decoding
    // =======================================================================

    #[test]
    fn a_json_string_view_output_is_unwrapped_to_its_markup() {
        // Exactly what `#[plugin_tap]` produces for a `String`-returning
        // `tap_item_view`: the fragment, serde-serialized.
        let fragment = r#"<div class="series-nav"><a href="/item/1">Prev</a></div>"#;
        let raw = serde_json::to_string(fragment).unwrap();

        // The defect, stated: the wire form is not the markup.
        assert_ne!(raw, fragment);
        assert!(raw.starts_with('"') && raw.contains("\\\""));

        // The fix: the page gets the markup back, byte for byte.
        assert_eq!(decode_view_output(&raw), fragment);
    }

    #[test]
    fn an_html_enveloped_view_output_reads_the_html_key() {
        let raw = serde_json::json!({"html": "<p>hi</p>", "weight": 5}).to_string();
        assert_eq!(decode_view_output(&raw), "<p>hi</p>");
    }

    #[test]
    fn a_raw_html_view_output_passes_through_unchanged() {
        // Not valid JSON, so it is not a tap-macro envelope: leave it alone.
        let raw = "<section class='x'>plain</section>";
        assert_eq!(decode_view_output(raw), raw);
    }

    #[test]
    fn an_empty_or_null_view_output_contributes_nothing() {
        assert_eq!(decode_view_output(""), "");
        assert_eq!(decode_view_output("   "), "");
        assert_eq!(decode_view_output("null"), "");
        // A tap returning `String::new()` — by far the common "not my item"
        // answer — serializes to a two-character JSON empty string.
        assert_eq!(decode_view_output(r#""""#), "");
    }

    #[test]
    fn a_json_object_without_an_html_key_is_shown_not_swallowed() {
        let raw = r#"{"series_title":"Rust","total":3}"#;
        assert_eq!(decode_view_output(raw), raw);
    }

    #[test]
    fn decoding_survives_a_fragment_full_of_serde_escapes() {
        // The case the Argus single-quote mitigation was written to dodge: a
        // fragment with double-quoted attributes, backslashes and newlines.
        let fragment = "<a href=\"/x?a=1&b=2\" title=\"He said \\\"hi\\\"\">\n\tlink</a>";
        let raw = serde_json::to_string(fragment).unwrap();
        assert_eq!(decode_view_output(&raw), fragment);
    }

    #[test]
    fn item_access_input_serialization() {
        let input = ItemAccessInput {
            item_id: Uuid::nil(),
            item_type: "blog".to_string(),
            author_id: Uuid::nil(),
            operation: "view".to_string(),
            user_id: Uuid::nil(),
            user_authenticated: false,
            user_permissions: vec![],
            stage_id: None,
            stage_machine_name: None,
            status: Some(1),
            fields: std::collections::BTreeMap::new(),
        };

        let json = serde_json::to_string(&input).unwrap();
        assert!(json.contains("\"operation\":\"view\""));
        assert!(json.contains("\"status\":1"));
    }

    fn sample_item(title: &str, fields: serde_json::Value) -> Item {
        Item {
            id: Uuid::nil(),
            current_revision_id: None,
            item_type: "blog".to_string(),
            title: title.to_string(),
            author_id: Uuid::nil(),
            status: 1,
            created: 0,
            changed: 0,
            promote: 0,
            sticky: 0,
            fields,
            stage_id: Uuid::nil(),
            language: "en".to_string(),
            item_group_id: Uuid::nil(),
            retention_days: None,
            comment_mode: None,
            kind: 0,
        }
    }

    #[test]
    fn item_access_input_deserialization() {
        // Old-format JSON (without new fields) should deserialize via #[serde(default)]
        let json = r#"{"item_id":"00000000-0000-0000-0000-000000000000","item_type":"page","author_id":"00000000-0000-0000-0000-000000000000","operation":"edit","user_id":"00000000-0000-0000-0000-000000000000"}"#;
        let input: ItemAccessInput = serde_json::from_str(json).unwrap();
        assert_eq!(input.item_type, "page");
        assert_eq!(input.operation, "edit");
        assert!(!input.user_authenticated);
        assert!(input.user_permissions.is_empty());
        assert!(input.stage_id.is_none());
        assert!(input.stage_machine_name.is_none());
    }

    #[test]
    fn item_access_input_roundtrip() {
        let id1 = Uuid::now_v7();
        let id2 = Uuid::now_v7();
        let id3 = Uuid::now_v7();
        let stage = Uuid::now_v7();

        let input = ItemAccessInput {
            item_id: id1,
            item_type: "article".to_string(),
            author_id: id2,
            operation: "delete".to_string(),
            user_id: id3,
            user_authenticated: true,
            user_permissions: vec!["edit any content".to_string()],
            stage_id: Some(stage),
            stage_machine_name: Some("curated".to_string()),
            status: Some(0),
            fields: std::collections::BTreeMap::from([(
                "field_audience".to_string(),
                serde_json::json!("members"),
            )]),
        };

        let json = serde_json::to_string(&input).unwrap();
        let parsed: ItemAccessInput = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.status, Some(0));
        assert_eq!(parsed.fields["field_audience"], "members");

        assert_eq!(parsed.item_id, id1);
        assert_eq!(parsed.author_id, id2);
        assert_eq!(parsed.user_id, id3);
        assert_eq!(parsed.operation, "delete");
        assert!(parsed.user_authenticated);
        assert_eq!(parsed.user_permissions, vec!["edit any content"]);
        assert_eq!(parsed.stage_id, Some(stage));
        assert_eq!(parsed.stage_machine_name.as_deref(), Some("curated"));
    }

    // ---- Field-access batch contract + deny-wins aggregation (Story 3.1) ----

    /// Build a `TapResult` whose output is a serialized `FieldAccessBatchResult`
    /// from a list of `(field, decision)` pairs.
    /// A vote this kernel cannot read, such as a verdict a newer SDK added,
    /// hides that field and leaves the batch's other votes standing: a Deny
    /// beside it still hides its own field.
    #[test]
    fn an_unreadable_field_vote_hides_its_field_and_keeps_the_other_votes() {
        let fields = vec!["ssn".to_string(), "salary".to_string(), "title".to_string()];
        let newer = TapResult {
            plugin_name: "newer".to_string(),
            output: r#"{"decisions":{"ssn":"Deny","salary":"Redact","title":"Allow"}}"#.to_string(),
        };
        let decisions = aggregate_field_decisions(&fields, &[newer]);
        assert!(!decisions["ssn"], "the Deny beside the unknown vote counts");
        assert!(!decisions["salary"], "the unknown vote hides its field");
        assert!(decisions["title"], "an Allow beside it is unchanged");
    }

    fn field_result(plugin: &str, votes: &[(&str, FieldAccessResult)]) -> TapResult {
        let decisions = votes
            .iter()
            .map(|(f, d)| ((*f).to_string(), d.clone()))
            .collect();
        let batch = FieldAccessBatchResult { decisions };
        TapResult {
            plugin_name: plugin.to_string(),
            output: serde_json::to_string(&batch).unwrap(),
        }
    }

    #[test]
    fn field_access_batch_input_kernel_serialization() {
        let input = FieldAccessBatchInput {
            user: FieldAccessUser {
                user_id: Uuid::nil(),
                authenticated: true,
                permissions: vec!["access content".to_string()],
            },
            item_type: "article".to_string(),
            operation: "view".to_string(),
            fields: vec!["ssn".to_string()],
            item: None,
        };
        let json = serde_json::to_string(&input).unwrap();
        assert!(json.contains(r#""item_type":"article""#), "{json}");
        assert!(json.contains(r#""operation":"view""#), "{json}");
        assert!(json.contains(r#""fields":["ssn"]"#), "{json}");
        // Round-trips through the SDK-side type (dual-definition parity).
        let sdk: trovato_sdk::types::FieldAccessBatchInput = serde_json::from_str(&json).unwrap();
        assert_eq!(sdk.item_type, "article");
        assert_eq!(sdk.user.permissions, vec!["access content".to_string()]);
    }

    #[test]
    fn aggregate_no_implementer_defaults_allow() {
        // No plugin implements the tap ⇒ empty results ⇒ every field visible.
        let fields = vec!["ssn".to_string(), "salary".to_string()];
        let decisions = aggregate_field_decisions(&fields, &[]);
        assert_eq!(decisions.get("ssn"), Some(&true));
        assert_eq!(decisions.get("salary"), Some(&true));
    }

    #[test]
    fn aggregate_deny_hides_only_that_field() {
        let fields = vec!["ssn".to_string(), "salary".to_string(), "notes".to_string()];
        let results = vec![field_result(
            "p1",
            &[
                ("ssn", FieldAccessResult::Deny),
                ("salary", FieldAccessResult::Allow),
                // notes: absent ⇒ NoOpinion ⇒ default allow
            ],
        )];
        let d = aggregate_field_decisions(&fields, &results);
        assert_eq!(d.get("ssn"), Some(&false), "denied field hidden");
        assert_eq!(d.get("salary"), Some(&true), "allowed field visible");
        assert_eq!(d.get("notes"), Some(&true), "absent field defaults allow");
    }

    #[test]
    fn aggregate_noopinion_plus_allow_is_allow() {
        let fields = vec!["salary".to_string()];
        let results = vec![
            field_result("p1", &[("salary", FieldAccessResult::NoOpinion)]),
            field_result("p2", &[("salary", FieldAccessResult::Allow)]),
        ];
        let d = aggregate_field_decisions(&fields, &results);
        assert_eq!(d.get("salary"), Some(&true));
    }

    #[test]
    fn aggregate_deny_wins_over_allow() {
        // Two plugins disagree on the same field — deny wins regardless of order.
        let fields = vec!["salary".to_string()];
        let allow_then_deny = vec![
            field_result("p1", &[("salary", FieldAccessResult::Allow)]),
            field_result("p2", &[("salary", FieldAccessResult::Deny)]),
        ];
        assert_eq!(
            aggregate_field_decisions(&fields, &allow_then_deny).get("salary"),
            Some(&false)
        );
        let deny_then_allow = vec![
            field_result("p1", &[("salary", FieldAccessResult::Deny)]),
            field_result("p2", &[("salary", FieldAccessResult::Allow)]),
        ];
        assert_eq!(
            aggregate_field_decisions(&fields, &deny_then_allow).get("salary"),
            Some(&false)
        );
    }

    #[test]
    fn aggregate_unreadable_batch_hides_every_requested_field() {
        let fields = vec!["ssn".to_string(), "salary".to_string()];
        for output in ["not json", r#"{"decisions":[]}"#] {
            for others in [
                vec![],
                vec![field_result(
                    "p2",
                    &[
                        ("ssn", FieldAccessResult::Deny),
                        ("salary", FieldAccessResult::Allow),
                    ],
                )],
            ] {
                let broken = TapResult {
                    plugin_name: "broken".into(),
                    output: output.into(),
                };
                let results = std::iter::once(broken).chain(others).collect::<Vec<_>>();
                let decisions = aggregate_field_decisions(&fields, &results);
                for field in &fields {
                    assert_eq!(decisions.get(field), Some(&false));
                }
            }
        }
    }

    #[test]
    fn unreadable_item_vote_beats_a_grant() {
        use crate::access::*;
        for output in [r#""FutureVote""#, "not json"] {
            let mut facts = AccessFacts {
                operation: "view".into(),
                viewer: ViewerFacts {
                    id: Uuid::nil(),
                    authenticated: false,
                    admin: false,
                    background: false,
                    permissions: vec![],
                    site_roles: vec![],
                },
                item: ItemFacts {
                    id: Uuid::from_u128(1),
                    item_type: "page".into(),
                    author_id: Uuid::from_u128(2),
                    published: true,
                    kind: 0,
                    used_by_viewable: false,
                    host_viewable: false,
                    tag_owned: false,
                    owner_permission: false,
                    menu_permission: None,
                    target_viewable: false,
                    original: None,
                    tile_permission: None,
                    account_active: false,
                },
                stage: StageFacts::live(),
                groups: GroupAccessFacts::none(),
                plugins: vec![],
            };
            for (name, answer) in [("granter", r#""Grant""#), ("broken", output)] {
                facts.plugins.push(plugin_verdict(
                    &TapResult {
                        plugin_name: name.into(),
                        output: answer.into(),
                    },
                    true,
                    "view",
                ));
                assert_eq!(decide_item_access(&facts).allowed, name == "granter");
            }
        }
    }

    // ---- Field-filtering primitive for the seams (Story 3.2) ----

    #[test]
    fn apply_field_decisions_drops_only_denied_keys() {
        let mut fields = serde_json::json!({
            "ssn": { "value": "123-45-6789" },
            "salary": { "value": "100000" },
            "notes": "public note",
        });
        let mut decisions = HashMap::new();
        decisions.insert("ssn".to_string(), false); // denied
        decisions.insert("salary".to_string(), true); // allowed
        // "notes" absent from decisions ⇒ kept: it was not asked about.
        apply_field_decisions(&mut fields, &decisions);
        let obj = fields.as_object().unwrap();
        assert!(!obj.contains_key("ssn"), "denied field must be dropped");
        assert!(obj.contains_key("salary"), "allowed field must remain");
        assert!(obj.contains_key("notes"), "absent decision ⇒ kept");
    }

    #[test]
    fn apply_field_decisions_noop_on_non_object() {
        let mut fields = serde_json::json!("not an object");
        let decisions = HashMap::new();
        apply_field_decisions(&mut fields, &decisions);
        assert_eq!(fields, serde_json::json!("not an object"));
    }

    #[test]
    fn shared_field_access_cache_flush_empties_it() {
        // Amendment α: a config write flushes the whole field-access cache.
        let cache = crate::tap::new_field_access_cache();
        let k1 = (None, "k1".to_string());
        let k2 = (Some(Uuid::now_v7()), "k2".to_string());
        cache.insert(k1.clone(), true);
        cache.insert(k2.clone(), false);
        cache.run_pending_tasks();
        assert_eq!(cache.get(&k1), Some(true));
        cache.invalidate_all();
        cache.run_pending_tasks();
        assert!(cache.get(&k1).is_none(), "flush must empty the cache");
        assert!(cache.get(&k2).is_none());
    }
    // =======================================================================
    // S4 — the decision cache is keyed on the viewer, not only on their
    // permission set.
    //
    // The key was `{perm_hash}:{type}:{field}:{operation}` and the payload a
    // plugin receives carries `user_id` and `authenticated` as well. The
    // documented contract asks a plugin to ignore those; nothing enforced it,
    // so one plugin author reading the payload literally meant one user's
    // decision was served to every other user with the same permissions for
    // up to five minutes.
    // =======================================================================

    fn key(user: &UserContext, field: &str) -> (Option<Uuid>, String) {
        ItemService::field_access_cache_key(user, "person", field, "view", None)
    }

    #[test]
    fn two_users_with_the_same_permissions_get_different_cache_keys() {
        let perms = vec!["view pii".to_string()];
        let a = UserContext::authenticated(Uuid::now_v7(), perms.clone());
        let b = UserContext::authenticated(Uuid::now_v7(), perms);
        assert_ne!(
            key(&a, "ssn"),
            key(&b, "ssn"),
            "one user's decision must not be served to another"
        );
    }

    #[test]
    fn an_anonymous_and_an_authenticated_viewer_do_not_share_a_cache_key() {
        // The sharpest case: the same (nil) id and the same empty permission
        // set, differing only in being logged in.
        let anon = UserContext::anonymous();
        let authed = UserContext::authenticated(Uuid::nil(), Vec::new());
        assert_ne!(key(&anon, "ssn"), key(&authed, "ssn"));
    }

    #[test]
    fn two_anonymous_viewers_still_share_a_cache_key() {
        // What keeps the cache worth having: every anonymous visitor carries
        // the nil id and the same flag, so they share entries with each other.
        assert_eq!(
            key(&UserContext::anonymous(), "ssn"),
            key(&UserContext::anonymous(), "ssn")
        );
    }

    #[test]
    fn the_key_still_separates_type_field_and_operation() {
        let user = UserContext::authenticated(Uuid::now_v7(), vec!["view pii".to_string()]);
        let view = ItemService::field_access_cache_key(&user, "person", "ssn", "view", None);
        let edit = ItemService::field_access_cache_key(&user, "person", "ssn", "edit", None);
        let other_field =
            ItemService::field_access_cache_key(&user, "person", "salary", "view", None);
        let other_type = ItemService::field_access_cache_key(&user, "record", "ssn", "view", None);
        assert_ne!(view, edit, "view and edit are different questions");
        assert_ne!(view, other_field);
        assert_ne!(view, other_type);
    }

    #[test]
    fn the_key_separates_item_blocks_and_no_item() {
        let user = UserContext::authenticated(Uuid::now_v7(), vec![]);
        let group = |id: u128, roles: &[&str]| FieldAccessItem {
            groups: vec![FieldAccessGroup {
                group_id: Uuid::from_u128(id),
                group_type: "trip".to_string(),
                relation: "content".to_string(),
                member: true,
                roles: roles.iter().map(|r| r.to_string()).collect(),
            }],
        };
        let key = |item: Option<&FieldAccessItem>| {
            ItemService::field_access_cache_key(&user, "trip_day", "private_note", "view", item)
        };
        let (a, a_again) = (group(1, &["crew"]), group(1, &["crew"]));
        assert_eq!(key(Some(&a)), key(Some(&a_again)), "equal blocks share");
        assert_ne!(
            key(Some(&a)),
            key(Some(&group(2, &["crew"]))),
            "another group"
        );
        assert_ne!(
            key(Some(&a)),
            key(Some(&group(1, &["family"]))),
            "other roles"
        );
        assert_ne!(key(Some(&a)), key(None), "no item is its own context");
        assert_ne!(
            key(Some(&FieldAccessItem { groups: vec![] })),
            key(None),
            "an item in no group is not no item"
        );
    }

    #[test]
    fn a_permission_change_still_changes_the_key() {
        let id = Uuid::now_v7();
        let before = UserContext::authenticated(id, Vec::new());
        let after = UserContext::authenticated(id, vec!["view pii".to_string()]);
        assert_ne!(key(&before, "ssn"), key(&after, "ssn"));
    }

    // =======================================================================
    // S4 — the publish gate. Whether an item is published came from the client
    // with no permission behind it, so anyone who could create content could
    // put it on the live site.
    // =======================================================================

    fn creator() -> UserContext {
        UserContext::authenticated(Uuid::now_v7(), vec!["create content".to_string()])
    }

    fn publisher() -> UserContext {
        UserContext::authenticated(
            Uuid::now_v7(),
            vec!["create content".to_string(), PUBLISH_CONTENT.to_string()],
        )
    }

    #[test]
    fn a_create_that_says_nothing_is_stored_unpublished_without_the_permission() {
        // `Item::create` defaults a missing status to published, so silence has
        // to be answered with an explicit 0 or the default publishes for a user
        // who may not.
        assert_eq!(
            ItemService::gate_publish(&creator(), None, None),
            Ok(Some(0))
        );
    }

    #[test]
    fn a_create_asking_to_publish_is_refused_without_the_permission() {
        assert_eq!(
            ItemService::gate_publish(&creator(), Some(1), None),
            Err(WriteDenied::Publish)
        );
    }

    #[test]
    fn a_create_asking_for_a_draft_is_allowed_without_the_permission() {
        assert_eq!(
            ItemService::gate_publish(&creator(), Some(0), None),
            Ok(Some(0))
        );
    }

    #[test]
    fn an_update_leaving_the_status_alone_is_allowed_without_the_permission() {
        // The ordinary case: editing a published page without touching whether
        // it is published has to keep working.
        assert_eq!(
            ItemService::gate_publish(&creator(), None, Some(1)),
            Ok(None)
        );
        assert_eq!(
            ItemService::gate_publish(&creator(), Some(1), Some(1)),
            Ok(Some(1))
        );
    }

    #[test]
    fn an_update_changing_the_status_either_way_is_refused_without_the_permission() {
        assert_eq!(
            ItemService::gate_publish(&creator(), Some(1), Some(0)),
            Err(WriteDenied::Publish),
            "publishing a draft needs the permission"
        );
        assert_eq!(
            ItemService::gate_publish(&creator(), Some(0), Some(1)),
            Err(WriteDenied::Publish),
            "unpublishing a live item is a change too"
        );
    }

    #[test]
    fn the_permission_holder_gets_the_status_they_asked_for() {
        assert_eq!(
            ItemService::gate_publish(&publisher(), Some(1), None),
            Ok(Some(1))
        );
        assert_eq!(
            ItemService::gate_publish(&publisher(), Some(0), Some(1)),
            Ok(Some(0))
        );
        // And saying nothing still means "leave it", not "unpublish".
        assert_eq!(
            ItemService::gate_publish(&publisher(), None, Some(1)),
            Ok(None)
        );
    }

    #[test]
    fn the_administrator_bypass_applies_to_the_publish_gate() {
        let admin = UserContext::administrator(Uuid::now_v7(), vec!["administer site".to_string()]);
        assert_eq!(
            ItemService::gate_publish(&admin, Some(1), None),
            Ok(Some(1))
        );
    }

    #[test]
    fn the_background_principal_publishes_only_when_its_role_grants_it() {
        // Cron and the queue worker act as the `system` account. Being
        // background bypasses nothing: a scheduled job publishes what it was
        // scheduled to publish because the `system` role holds `publish
        // content`, and an operator who removes the grant stops it.
        let account = Uuid::now_v7();
        let bare = UserContext::system(account, Vec::new());
        assert!(bare.is_background());
        assert_eq!(
            ItemService::gate_publish(&bare, Some(1), None),
            Err(WriteDenied::Publish)
        );
        let granted = UserContext::system(account, vec![PUBLISH_CONTENT.to_string()]);
        assert_eq!(
            ItemService::gate_publish(&granted, Some(1), None),
            Ok(Some(1))
        );
        assert_eq!(
            ItemService::gate_publish(&granted, Some(0), Some(1)),
            Ok(Some(0))
        );
    }

    /// A stage for [`stages_movable_to_is_the_targets_may_move_allows`].
    fn movable_stage(name: &str, weight: i16) -> Stage {
        Stage {
            id: Uuid::now_v7(),
            label: name.to_string(),
            description: None,
            machine_name: name.to_string(),
            visibility: StageVisibility::Internal,
            is_default: false,
            weight,
            created: 0,
            changed: 0,
        }
    }

    /// The stages offered to a bulk move are exactly the targets `may_move`
    /// allows from some other stage: every stage for an administrator, a held
    /// transition's target and nothing else, and nothing for a user who
    /// holds no transition.
    #[test]
    fn stages_movable_to_is_the_targets_may_move_allows() {
        let stages = vec![
            movable_stage("draft", 0),
            movable_stage("review", 1),
            movable_stage("archive", 2),
        ];
        let workflow = Workflow::resolve(
            Some(&serde_json::json!({ "transitions": [
                { "from": "draft", "to": "review", "permission": "submit for review" },
                { "from": "review", "to": "archive", "permission": "archive content" },
            ]})),
            &stages,
        );
        let view = StageView {
            stages: stages.clone(),
            workflow,
        };
        let ids = |user: &UserContext| -> Vec<Uuid> {
            ItemService::stages_movable_to(&view, user)
                .iter()
                .map(|s| s.id)
                .collect()
        };
        // What the function must agree with: `may_move`, asked pair by pair.
        let by_may_move = |user: &UserContext| -> Vec<Uuid> {
            stages
                .iter()
                .filter(|to| {
                    stages.iter().any(|from| {
                        from.id != to.id && ItemService::may_move(&view, from.id, to.id, user)
                    })
                })
                .map(|s| s.id)
                .collect()
        };

        let admin = UserContext::administrator(Uuid::now_v7(), Vec::new());
        assert_eq!(
            ids(&admin),
            stages.iter().map(|s| s.id).collect::<Vec<_>>(),
            "an administrator may move to every stage, in stage order"
        );
        assert_eq!(ids(&admin), by_may_move(&admin));

        let reviewer = UserContext::authenticated(
            Uuid::now_v7(),
            vec![
                "edit any content".to_string(),
                "submit for review".to_string(),
            ],
        );
        assert_eq!(
            ids(&reviewer),
            vec![stages[1].id],
            "one held transition offers its target only"
        );
        assert_eq!(ids(&reviewer), by_may_move(&reviewer));

        let editor =
            UserContext::authenticated(Uuid::now_v7(), vec!["edit any content".to_string()]);
        assert!(
            ids(&editor).is_empty(),
            "no transition permission, no stage"
        );
        assert_eq!(ids(&editor), by_may_move(&editor));
        // A transition held from a stage the view no longer has offers
        // nothing, as `may_move` from an existing stage never allows it.
        let partial = StageView {
            stages: stages[1..].to_vec(),
            workflow: view.workflow.clone(),
        };
        let reviewer_targets: Vec<Uuid> = ItemService::stages_movable_to(&partial, &reviewer)
            .iter()
            .map(|s| s.id)
            .collect();
        assert!(
            reviewer_targets.is_empty(),
            "a transition from a missing stage is no target"
        );

        // An administrator on a site with one stage has nowhere to move to.
        let alone = StageView {
            stages: stages[..1].to_vec(),
            workflow: Workflow::default(),
        };
        assert!(ItemService::stages_movable_to(&alone, &admin).is_empty());
    }
}
