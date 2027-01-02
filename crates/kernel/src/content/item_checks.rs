//! The one judgement of an item's field values on a write: every field's
//! declared constraints ([`crate::content::constraints::check`]), then the
//! shape, cardinality, category and plugin kind checks
//! ([`crate::content::field_values::check_field_values`]), and, before both,
//! each plugin kind's `tap_field_validate`.
//!
//! Every write path calls it: `ItemService` create and update (the admin and
//! item forms, the JSON API, MCP, plugin `save-item`), `trovato import`
//! (through `ItemService::check_imported_fields`) and config import of items
//! (the pure [`check_write`], with the category map of the set it imports).
//!
//! The type's rules across fields and the title's constraints
//! ([`crate::content::rules::check`]) are judged with them, on the title and
//! field map the write stores.
//!
//! An update is judged twice. The first judgement, before the write
//! transaction, answers a form quickly and runs the plugin taps; the second,
//! [`LockedCheck::run`], runs inside the transaction once the item row is
//! locked, against the values read under the lock rather than the copy the
//! update started from (which can come from the in-process item cache and be
//! stale). Only the kernel's pure checks run there: a plugin call must not
//! hold a pooled connection. The rules run there on the write merged over the
//! locked row, so two concurrent saves, one clearing `title` and one clearing
//! `body`, cannot both pass "at least one of title, body".

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use anyhow::Result;
use serde_json::Value;
use sqlx::PgConnection;
use sqlx::pool::PoolConnection;
use sqlx::{PgPool, Postgres};
use trovato_sdk::types::FieldDefinition;
use uuid::Uuid;

use crate::content::constraints;
use crate::content::field_kinds::FieldKinds;
use crate::content::field_values::{self, FieldValueError, InvalidFieldValues};
use crate::content::rules::{self, TypeRules, Values};
use crate::tap::{RequestServices, TapDispatcher};

/// Judge one write against its type: every refusal, or none. The pure part
/// of the check, and the one every caller runs (the first judgement, the
/// locked recheck, config import of items).
///
/// Given `fields` are judged against `definitions`: constraints first, then
/// the shape, cardinality, category and plugin kind structure checks. Then
/// the type's rules across fields and its title constraints are judged on
/// what the write stores: `fields` (or, when the write gives none, the stored
/// `previous`) with `titles.input`. `previous` and `titles.stored` are the
/// item as stored on an update (a value the write leaves as it was is not
/// judged again, nor a rule whose fields it leaves alone); `tag_categories`
/// maps each tag uuid the write names to its category, as for
/// [`field_values::check_field_values`].
pub fn check_write(
    definitions: &[FieldDefinition],
    type_rules: &TypeRules,
    fields: Option<&Value>,
    previous: Option<&Value>,
    titles: Titles<'_>,
    tag_categories: &HashMap<Uuid, String>,
    kinds: &FieldKinds,
) -> Vec<FieldValueError> {
    let mut errors = match fields {
        Some(fields) => check_values(fields, definitions, previous, tag_categories, kinds),
        None => Vec::new(),
    };
    if type_rules.kinds_kept
        && let Some(fields) = fields
    {
        // One the check above refused has been told of.
        let mut of_another =
            crate::content::field_value::check_kinds(fields, definitions, previous);
        of_another.retain(|new| errors.iter().all(|told| told.field != new.field));
        errors.extend(of_another);
    }
    let empty = Value::Object(Default::default());
    errors.extend(check_rules(
        type_rules,
        definitions,
        fields.or(previous).unwrap_or(&empty),
        previous,
        titles,
    ));
    errors
}

/// The field checks of [`check_write`]: constraints, then shape,
/// cardinality, categories and plugin kind structure, then a tile type's
/// own value checks ([`crate::content::tile_kind::check_values`]).
fn check_values(
    fields: &Value,
    definitions: &[FieldDefinition],
    previous: Option<&Value>,
    tag_categories: &HashMap<Uuid, String>,
    kinds: &FieldKinds,
) -> Vec<FieldValueError> {
    let mut errors: Vec<FieldValueError> = definitions
        .iter()
        .flat_map(|d| constraints::check(d, previous, fields))
        .collect();
    errors.extend(field_values::check_field_values(
        fields,
        definitions,
        previous,
        tag_categories,
        kinds,
    ));
    // A tile type's values no constraint can judge (BG15 part 13): a text
    // format that exists, a spread that parses, a language code.
    errors.extend(crate::content::tile_kind::check_values(
        definitions,
        fields,
        previous,
    ));
    errors
}

/// The title a write stores and the title as stored (`None` on a create),
/// with the status of each, which a rule's condition on `status` reads.
#[derive(Debug, Clone, Copy)]
pub struct Titles<'a> {
    /// The title the write stores.
    pub input: &'a str,
    /// The stored title, on an update.
    pub stored: Option<&'a str>,
    /// The status the write stores (`1` published, `0` not).
    pub status: Option<i16>,
    /// The stored status, on an update; the write's own when `None`.
    pub stored_status: Option<i16>,
}

/// `fields` without `names`.
pub(crate) fn without<'a>(fields: &'a Value, names: &[String]) -> Cow<'a, Value> {
    let mut fields = Cow::Borrowed(fields);
    if !names.is_empty()
        && let Some(map) = fields.to_mut().as_object_mut()
    {
        map.retain(|name, _| !names.contains(name));
    }
    fields
}

/// The rule checks of [`check_write`] ([`rules::check`]): `fields`,
/// `titles.input` and `titles.status` are what the write stores, `previous`,
/// `titles.stored` and `titles.stored_status` the item as stored (`None` on
/// a create). A stored value of [`TypeRules::unseen`] counts as missing, and so does
/// one of [`TypeRules::kept`] in the write.
fn check_rules(
    type_rules: &TypeRules,
    definitions: &[FieldDefinition],
    fields: &Value,
    previous: Option<&Value>,
    titles: Titles<'_>,
) -> Vec<FieldValueError> {
    let given = without(fields, &type_rules.kept);
    let held = previous.map(|fields| without(fields, &type_rules.unseen));
    let stored = held.as_deref().map(|fields| Values {
        title: titles.stored.unwrap_or(titles.input),
        fields,
        status: titles.stored_status.or(titles.status),
    });
    rules::check(
        type_rules,
        definitions,
        Values {
            title: titles.input,
            fields: &given,
            status: titles.status,
        },
        stored,
    )
}

/// When the items a write's `Link` and `Media` fields name are looked up, and
/// for whom.
#[derive(Clone, Copy)]
pub(crate) enum LinkTargets<'a> {
    /// With the rest of the check: the item must be there, and a media item
    /// must be one this writer may view (`ItemService` decides that part). `None`
    /// for a comment written from a subject and a body, which name no media.
    Now(Option<&'a crate::tap::UserContext>),
    /// As `Now`, for a comment, with the fields this writer sent: a stored link they
    /// are not shown is judged as missing, and one they sent as new; and with the links
    /// their form showed ([`TypeRules::shown`]).
    Comment(
        &'a crate::tap::UserContext,
        Option<&'a serde_json::Map<String, Value>>,
        Option<&'a serde_json::Map<String, Value>>,
    ),
    /// [`Self::Now`] for a writer whose save makes media items with it, each
    /// given by its id and its type: they are not there yet, so `ItemService`
    /// judges every field that names one by that type.
    With(&'a crate::tap::UserContext, &'a HashMap<Uuid, String>),
    /// By the caller, once everything it writes is stored: an import, whose
    /// record may name an item a later one brings.
    Later,
}

/// [`check_write`] for one write, with the tags and the linked items it names
/// looked up on `conn`: the categories it read, or `Err` carrying
/// [`InvalidFieldValues`].
#[allow(clippy::too_many_arguments)] // Each is one thing the check needs; a struct would only rename them.
async fn check_values_in(
    conn: &mut PgConnection,
    definitions: &[FieldDefinition],
    type_rules: &TypeRules,
    fields: &Value,
    previous: Option<&Value>,
    titles: Titles<'_>,
    kinds: &FieldKinds,
    unseen: Option<&HashSet<Uuid>>,
    known: &HashSet<Uuid>,
) -> Result<HashMap<Uuid, String>> {
    let ids = field_values::category_tag_ids(fields, definitions, previous);
    let categories = field_values::tag_categories(conn, &ids).await?;
    let mut errors = check_write(
        definitions,
        type_rules,
        Some(fields),
        previous,
        titles,
        &categories,
        kinds,
    );
    if let Some(unseen) = unseen {
        let mut targets = field_values::link_targets(fields, definitions, previous);
        targets.retain(|t| {
            let shown = type_rules.shown.get(&t.field);
            shown.and_then(super::field_value::link_target) != Some(t.item)
        });
        errors.extend(field_values::check_link_targets(conn, &targets, known, unseen).await?);
    }
    if errors.is_empty() {
        Ok(categories)
    } else {
        Err(InvalidFieldValues(errors).into())
    }
}

/// The whole judgement of one write's `fields`, already in their canonical
/// shape: the plugin kinds' `tap_field_validate` (which may normalise the
/// values it accepts), then [`check_write`] with the tags looked up.
///
/// `conn` is the connection the caller read the definitions on: kept for the
/// tag lookup when no plugin declares a kind, let go across the plugin calls
/// otherwise (a validate tap may itself need a pooled connection, and one
/// held while waiting for it starves the pool).
///
/// `unseen` are the media items the write adds that its writer may not view
/// (`ItemService::unseen_new_media`), refused as if they were not there; `None`
/// when the caller looks up what the write names later.
/// `known` are media items the same save makes, which are not looked up.
///
/// Returns what [`LockedCheck`] needs to judge the write again under the row
/// lock.
///
/// # Errors
///
/// [`InvalidFieldValues`] for a refused value, or the lookup's failure.
#[allow(clippy::too_many_arguments)] // Each is one thing the check needs; a struct would only rename them.
pub(crate) async fn check_item(
    pool: &PgPool,
    conn: PoolConnection<Postgres>,
    dispatcher: &TapDispatcher,
    services: &RequestServices,
    kinds: &FieldKinds,
    definitions: Vec<FieldDefinition>,
    type_rules: Arc<TypeRules>,
    fields: &mut Value,
    previous: Option<&Value>,
    titles: Titles<'_>,
    unseen: Option<&HashSet<Uuid>>,
    known: &HashSet<Uuid>,
) -> Result<LockedCheck> {
    let mut conn = if kinds.is_empty() {
        conn
    } else {
        drop(conn);
        crate::content::field_kind_taps::validate(
            dispatcher,
            services,
            kinds,
            &definitions,
            fields,
            previous,
        )
        .await?;
        pool.acquire().await?
    };
    let categories = check_values_in(
        &mut conn,
        &definitions,
        &type_rules,
        fields,
        previous,
        titles,
        kinds,
        unseen,
        known,
    )
    .await?;
    Ok(LockedCheck {
        definitions,
        type_rules,
        kinds: kinds.clone(),
        categories,
    })
}

/// The judgement of a write that changes the title or the status and leaves
/// the fields as stored: the type's rules and title constraints ([`check_rules`]), with
/// what [`LockedCheck`] needs to judge it again under the row lock. `None`
/// when the type has neither, so there is nothing to judge.
///
/// # Errors
///
/// [`InvalidFieldValues`] for a refused title or rule.
pub(crate) fn check_title_change(
    definitions: Vec<FieldDefinition>,
    type_rules: Arc<TypeRules>,
    fields: &Value,
    titles: Titles<'_>,
) -> Result<Option<LockedCheck>> {
    if type_rules.is_empty() {
        return Ok(None);
    }
    let errors = check_write(
        &definitions,
        &type_rules,
        None,
        Some(fields),
        titles,
        &HashMap::new(),
        &FieldKinds::default(),
    );
    if !errors.is_empty() {
        return Err(InvalidFieldValues(errors).into());
    }
    Ok(Some(LockedCheck {
        definitions,
        type_rules,
        ..LockedCheck::default()
    }))
}

/// The kernel's pure checks of one write, to run again inside its
/// transaction against the values read under the row lock.
#[derive(Debug, Clone, Default)]
pub struct LockedCheck {
    definitions: Vec<FieldDefinition>,
    /// The type's rules and title constraints.
    type_rules: Arc<TypeRules>,
    kinds: FieldKinds,
    /// The categories of the tags the first judgement looked up.
    categories: HashMap<Uuid, String>,
}

impl LockedCheck {
    /// Bring `fields`, what the update of a comment makes of `locked`, the row as read
    /// under its lock, in line with what was judged over `judged`, when another save
    /// changed a `Link` between the two. Such a field keeps its locked value unless
    /// `given`, what was judged, has a new one of the writer's own there. Whether they
    /// may see the locked one was not asked, so the rules count it as missing.
    pub(crate) fn links_moved(
        &mut self,
        fields: &mut Value,
        given: &Value,
        judged: &Value,
        locked: &Value,
    ) {
        let Some(fields) = fields.as_object_mut() else {
            return;
        };
        for name in crate::display::link_targets::link_fields(&self.definitions) {
            if judged.get(name) == locked.get(name) {
                continue;
            }
            let rules = Arc::make_mut(&mut self.type_rules);
            rules.unseen.push(name.to_string());
            let new = given.get(name);
            if !constraints::is_empty(new) && new != judged.get(name) {
                continue;
            }
            rules.kept.push(name.to_string());
            match locked.get(name) {
                Some(value) => fields.insert(name.to_string(), value.clone()),
                None => fields.remove(name),
            };
        }
    }

    /// The field definitions the write was judged with.
    pub fn definitions(&self) -> &[FieldDefinition] {
        &self.definitions
    }

    /// Judge the write again over `locked_fields`, `locked_title` and
    /// `locked_status`, the item as read under the row lock: a field the first judgement took as
    /// unchanged can have changed under it.
    ///
    /// `fields`, `title` and `status` are what the write gives (`None` keeps
    /// the locked value). Given `fields` are judged as the first judgement judged
    /// them; the type's rules and title constraints are judged on the write
    /// merged over the locked row, whatever it gives.
    ///
    /// The items the write's links name are not looked up again: one may be
    /// deleted at any time after the write too, and its link then leads nowhere.
    ///
    /// A tag the first judgement did not look up (its field looked unchanged
    /// then) is looked up on `conn`, inside the transaction; otherwise no
    /// statement runs.
    ///
    /// # Errors
    ///
    /// [`InvalidFieldValues`] for a refused value, or the lookup's failure;
    /// the caller rolls its transaction back.
    #[allow(clippy::too_many_arguments)] // The write and the locked row, each part by name; a struct would only rename them.
    pub async fn run(
        &self,
        conn: &mut PgConnection,
        fields: Option<&Value>,
        title: Option<&str>,
        status: Option<i16>,
        locked_fields: &Value,
        locked_title: &str,
        locked_status: i16,
    ) -> Result<()> {
        if test_hooks::locked_recheck_disabled() {
            return Ok(());
        }
        let mut categories = std::borrow::Cow::Borrowed(&self.categories);
        if let Some(fields) = fields {
            let missing: Vec<Uuid> =
                field_values::category_tag_ids(fields, &self.definitions, Some(locked_fields))
                    .into_iter()
                    .filter(|id| !self.categories.contains_key(id))
                    .collect();
            if !missing.is_empty() {
                let found = field_values::tag_categories(conn, &missing).await?;
                categories.to_mut().extend(found);
            }
        }
        let errors = check_write(
            &self.definitions,
            &self.type_rules,
            fields,
            Some(locked_fields),
            Titles {
                input: title.unwrap_or(locked_title),
                stored: Some(locked_title),
                status: Some(status.unwrap_or(locked_status)),
                stored_status: Some(locked_status),
            },
            &categories,
            &self.kinds,
        );
        if errors.is_empty() {
            Ok(())
        } else {
            Err(InvalidFieldValues(errors).into())
        }
    }
}

/// Test only switches around the update path: a barrier between the first
/// judgement and the write transaction, and the locked recheck turned off,
/// for a test that two concurrent updates are judged under the row lock.
///
/// Compiled with the `test-hooks` feature, which only the kernel's dev
/// dependencies enable; without it the switches are inert.
#[cfg(feature = "test-hooks")]
pub mod test_hooks {
    use std::future::Future;
    use std::sync::Arc;

    tokio::task_local! {
        static BARRIER: Arc<tokio::sync::Barrier>;
        static PAUSE: (Arc<tokio::sync::Barrier>, Arc<tokio::sync::Barrier>);
        static NO_LOCKED_RECHECK: ();
        static NO_MENU_LOCK: Arc<tokio::sync::Barrier>;
    }

    /// Run `f` (an item update) holding it at `barrier` once it has passed
    /// its first judgement and before its write transaction begins.
    pub async fn hold_after_first_check<F: Future>(
        barrier: Arc<tokio::sync::Barrier>,
        f: F,
    ) -> F::Output {
        BARRIER.scope(barrier, f).await
    }

    /// Run `save` (an item update) with `meanwhile` run at the same place:
    /// once the save has taken its decisions, and before it writes.
    ///
    /// A save that ends before it gets there is returned as it ended, with
    /// `meanwhile` not run, so a test reads its error instead of waiting for
    /// it for ever.
    pub async fn overtaken<F: Future>(save: F, meanwhile: impl Future<Output = ()>) -> F::Output {
        let reached = Arc::new(tokio::sync::Barrier::new(2));
        let go = Arc::new(tokio::sync::Barrier::new(2));
        // Boxed: two whole saves in one future overflow a debug test stack.
        let mut save = Box::pin(PAUSE.scope((reached.clone(), go.clone()), save));
        tokio::select! {
            biased;
            ended = &mut save => return ended,
            _ = reached.wait() => {}
        }
        Box::pin(meanwhile).await;
        tokio::join!(save, go.wait()).0
    }

    /// Run `f` with the judgement under the row lock switched off.
    pub async fn without_locked_recheck<F: Future>(f: F) -> F::Output {
        NO_LOCKED_RECHECK.scope((), f).await
    }

    /// Wait at the barrier `f` was given, if any.
    pub(crate) async fn after_first_check() {
        if let Ok(barrier) = BARRIER.try_with(Arc::clone) {
            barrier.wait().await;
        }
        if let Ok((reached, go)) = PAUSE.try_with(Clone::clone) {
            reached.wait().await;
            go.wait().await;
        }
    }

    /// Whether the locked recheck is switched off.
    pub(crate) fn locked_recheck_disabled() -> bool {
        NO_LOCKED_RECHECK.try_with(|_| ()).is_ok()
    }

    /// Run `f` (a write of a menu link) with the lock on its menu switched off
    /// ([`crate::content::menu_tree::lock_menus`]), holding it at
    /// `barrier` once it has checked its menu and before it commits: two such
    /// writes then each check what the other has not written yet.
    pub async fn without_menu_lock<F: Future>(
        barrier: Arc<tokio::sync::Barrier>,
        f: F,
    ) -> F::Output {
        NO_MENU_LOCK.scope(barrier, f).await
    }

    /// Whether the menu lock is switched off.
    pub(crate) fn menu_lock_disabled() -> bool {
        NO_MENU_LOCK.try_with(|_| ()).is_ok()
    }

    /// Wait, once a menu is checked, at the barrier [`without_menu_lock`] was
    /// given, if any.
    pub(crate) async fn after_menu_check() {
        if let Ok(barrier) = NO_MENU_LOCK.try_with(Arc::clone) {
            barrier.wait().await;
        }
    }
}

/// The inert switches of a build without the `test-hooks` feature.
#[cfg(not(feature = "test-hooks"))]
pub(crate) mod test_hooks {
    /// Nothing to wait for.
    pub(crate) async fn after_first_check() {}

    /// The locked recheck always runs.
    pub(crate) fn locked_recheck_disabled() -> bool {
        false
    }

    /// The menu lock is always taken.
    pub(crate) fn menu_lock_disabled() -> bool {
        false
    }

    /// Nothing to wait for.
    pub(crate) async fn after_menu_check() {}
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;
    use trovato_sdk::types::FieldType;

    #[test]
    fn constraints_and_cardinality_refuse_together() {
        let mut code =
            FieldDefinition::new("code", FieldType::Text { max_length: None }).label("Code");
        code.settings = json!({ "constraints": { "max_length": 2 } });
        let mut many = FieldDefinition::new("many", FieldType::Integer).label("Many");
        many.cardinality = 1;
        let errors = check_values(
            &json!({ "code": "abc", "many": [1, 2] }),
            &[code, many],
            None,
            &HashMap::new(),
            &FieldKinds::default(),
        );
        let codes: Vec<(&str, &str)> = errors.iter().map(|e| (e.field.as_str(), e.code)).collect();
        assert_eq!(
            codes,
            vec![
                ("code", constraints::MAX_LENGTH),
                ("many", constraints::CARDINALITY)
            ]
        );
    }
}
