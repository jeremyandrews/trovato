//! The one check an item's field values pass on every write: how many values
//! each field holds against its `cardinality`, and, for a `CategoryReference`
//! field, that every value names a tag of the field's category.
//!
//! Every write path reaches it: `ItemService` create and update (the admin
//! content form, the item routes and their JSON API, and plugin `save-item`
//! all write through the service), the item form's submission builder (for
//! the count, so the form shows the error beside the field), and config
//! import's reference pass, which checks a whole set before writing any of it.
//! It validates writes only: stored data is never rewritten, and on an update a
//! field whose value the write leaves as it was is not judged again, so an
//! item saved before a field's cardinality was lowered stays editable.
//!
//! [`crate::content::item_checks`] runs it, after each field's declared
//! constraints, as the one judgement of a write.
//!
//! The check itself ([`check_field_values`]) is pure. The tag lookup it needs
//! is one query for the whole set ([`tag_categories`]); config import answers
//! it from the set it is importing plus that one query.

use std::collections::{HashMap, HashSet};

use anyhow::{Context, Result};
use serde_json::Value;
use sqlx::PgConnection;
use trovato_sdk::types::{FieldDefinition, FieldType};
use uuid::Uuid;

use crate::content::field_kinds::FieldKinds;

/// One refused field value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldValueError {
    /// The field's machine name.
    pub field: String,
    /// What kind of refusal it is, one of the codes in
    /// [`crate::content::constraints`] (`required`, `max_length`, …,
    /// `cardinality`, `shape`): the JSON API's detail code and MCP's.
    pub code: &'static str,
    /// What is wrong, in words for the person who wrote it.
    pub message: String,
    /// The form element the message belongs beside, when it is not the
    /// field's own: a part of a plugin kind (`loc_lat`, `stops[1]_lat`).
    pub element: Option<String>,
    /// The part's path in an API error (`loc.lat`, `stops[1].lat`), when the
    /// message is about one.
    pub path: Option<String>,
}

impl FieldValueError {
    /// A refusal of the shape of `field`'s value, as a whole (code `shape`).
    pub fn on_field(field: &str, message: impl Into<String>) -> Self {
        Self::coded(field, crate::content::constraints::SHAPE, message)
    }

    /// A refusal of `field` as a whole, with its code.
    pub fn coded(field: &str, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            field: field.to_string(),
            code,
            message: message.into(),
            element: None,
            path: None,
        }
    }

    /// A refusal of one value of a plugin kind field, beside `part` when
    /// it names one: `delta` is the value's position, which a single value
    /// field does not show.
    pub fn on_part(
        field: &FieldDefinition,
        delta: usize,
        part: Option<&str>,
        message: &str,
    ) -> Self {
        let many = stores_a_list(field);
        let name = &field.field_name;
        let (element, path) = match part {
            Some(part) if many => (
                Some(format!("{name}[{delta}]_{part}")),
                Some(format!("{name}[{delta}].{part}")),
            ),
            Some(part) => (
                Some(format!("{name}_{part}")),
                Some(format!("{name}.{part}")),
            ),
            None => (None, None),
        };
        Self {
            field: name.clone(),
            code: crate::content::constraints::SHAPE,
            message: format!("{}: {message}", field.label),
            element,
            path,
        }
    }
}

/// A write refused by [`check_field_values`]: every refused value at once.
///
/// Returned inside `anyhow::Error`; callers find it with `downcast_ref` and
/// answer 422 (item API), a form error (admin form), or
/// `ERR_ITEM_INVALID_FIELDS` (plugin `save-item`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidFieldValues(pub Vec<FieldValueError>);

impl std::fmt::Display for InvalidFieldValues {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let messages: Vec<&str> = self.0.iter().map(|e| e.message.as_str()).collect();
        f.write_str(&messages.join(" "))
    }
}

impl std::error::Error for InvalidFieldValues {}

/// Why the kernel cannot hold `field` as declared, or `None` when it can.
///
/// Its constraints must be usable
/// ([`crate::content::constraints::definition_problem`]: a pattern that
/// compiles and is at most 1 KB, a minimum not above its maximum, each
/// constraint on a field type it applies to). A `Link` is single valued: its form widget is one address with its own
/// title and "new tab" inputs, and the submission reads those by the field's
/// own name, so a multi value Link would render indexed inputs the
/// submission never reads, and saving any edit would drop the field. The one
/// rule every way a definition arrives is checked by: the admin field form,
/// a plugin's `tap_item_info` declaration and a config import.
pub fn field_definition_problem(field: &FieldDefinition) -> Option<String> {
    if matches!(field.field_type, FieldType::Link) && field.cardinality != 1 {
        return Some(
            "a Link field holds a single value: its number of values must be 1.".to_string(),
        );
    }
    if matches!(field.field_type, FieldType::DateTime) && field.cardinality != 1 {
        return Some(
            "a DateTime field holds a single value: its number of values must be 1.".to_string(),
        );
    }
    if let Err(problem) = crate::content::field_limits::FieldLimits::check(&field.settings) {
        return Some(problem.to_string());
    }
    if let Some(problem) = crate::content::media_field::settings_problem(field) {
        return Some(problem);
    }
    crate::content::constraints::definition_problem(field)
}

/// Whether `field` stores a list of values rather than one.
///
/// A field whose cardinality is not 1 does, and a `CategoryReference` field
/// always does: its value is the array of tag uuids gather's tag operators
/// read, whatever the cardinality. The item form renders such a field as the
/// repeating widget and posts it back as an array.
pub fn stores_a_list(field: &FieldDefinition) -> bool {
    field.cardinality != 1 || matches!(field.field_type, FieldType::CategoryReference(_))
}

/// The refusal for `count` values in `field`, or `None` when its cardinality
/// allows that many. `-1` (or any negative) allows any number.
pub fn too_many_values(field: &FieldDefinition, count: usize) -> Option<String> {
    let max = usize::try_from(field.cardinality).ok()?;
    (count > max).then(|| {
        if max == 1 {
            format!("{} allows at most 1 value.", field.label)
        } else {
            format!("{} allows at most {max} values.", field.label)
        }
    })
}

/// Field kinds whose single value is itself a structure (a section list, a
/// block array, a component tree): their JSON shape says nothing about how many
/// values the field holds, so cardinality does not apply.
fn has_structured_value(field: &FieldDefinition) -> bool {
    matches!(
        field.field_type,
        FieldType::Compound { .. } | FieldType::Blocks | FieldType::PageBuilder
    )
}

/// How many values a stored field value holds.
fn value_count(value: &Value) -> usize {
    match value {
        Value::Null => 0,
        Value::Array(values) => values.len(),
        _ => 1,
    }
}

/// Whether the write changes `name` from what `previous` stored.
fn is_written(name: &str, fields: &Value, previous: Option<&Value>) -> bool {
    previous.is_none_or(|p| p.get(name) != fields.get(name))
}

/// The tag uuids the `CategoryReference` fields of `fields` name, for one
/// lookup. Values that are not uuids are left to [`check_field_values`].
pub fn category_tag_ids(
    fields: &Value,
    definitions: &[FieldDefinition],
    previous: Option<&Value>,
) -> Vec<Uuid> {
    let mut ids: Vec<Uuid> = definitions
        .iter()
        .filter(|d| matches!(d.field_type, FieldType::CategoryReference(_)))
        .filter(|d| is_written(&d.field_name, fields, previous))
        .filter_map(|d| fields.get(&d.field_name)?.as_array())
        .flatten()
        .filter_map(|v| v.as_str()?.parse::<Uuid>().ok())
        .collect();
    ids.sort_unstable();
    ids.dedup();
    ids
}

/// Check `fields` against `definitions`: every refused value, or none.
///
/// `tag_categories` maps each tag uuid [`category_tag_ids`] returned to its
/// category; a uuid missing from it names no tag. `previous` is the stored
/// field map on an update: a field the write leaves unchanged is not checked.
pub fn check_field_values(
    fields: &Value,
    definitions: &[FieldDefinition],
    previous: Option<&Value>,
    tag_categories: &HashMap<Uuid, String>,
    kinds: &FieldKinds,
) -> Vec<FieldValueError> {
    let mut errors = Vec::new();
    for field in definitions {
        let name = &field.field_name;
        let Some(value) = fields.get(name) else {
            // A write that drops a stored value of a kind whose plugin is not
            // enabled changes it as surely as one that edits it.
            if let FieldType::Plugin { kind } = &field.field_type
                && kinds.get(kind).is_none()
                && previous
                    .and_then(|p| p.get(name))
                    .is_some_and(|v| !v.is_null())
            {
                errors.push(FieldValueError::on_field(
                    name,
                    crate::content::field_kinds::unavailable_message(kind),
                ));
            }
            continue;
        };
        if !is_written(name, fields, previous) {
            continue;
        }
        let refuse = |message: String| FieldValueError::on_field(name, message);

        if !has_structured_value(field)
            && let Some(message) = too_many_values(field, value_count(value))
        {
            errors.push(FieldValueError::coded(
                name,
                crate::content::constraints::CARDINALITY,
                message,
            ));
        }

        // A kind a plugin declares: its parts are checked structurally, and a
        // kind whose plugin is not enabled cannot be checked at all, so a
        // write that changes the field is refused.
        if let FieldType::Plugin { kind } = &field.field_type {
            match kinds.get(kind) {
                None => errors.push(refuse(crate::content::field_kinds::unavailable_message(
                    kind,
                ))),
                Some(registered) => {
                    for (delta, v) in crate::content::field_value::form_values(Some(value))
                        .into_iter()
                        .enumerate()
                    {
                        for problem in crate::content::field_kinds::check_value(&registered.kind, v)
                        {
                            errors.push(FieldValueError::on_part(
                                field,
                                delta,
                                problem.part.as_deref(),
                                &problem.message,
                            ));
                        }
                    }
                }
            }
            continue;
        }

        // Every value, whatever the kind: `check_value_shape` alone decides
        // which kinds have a shape to keep.
        for v in crate::content::field_value::form_values(Some(value)) {
            if let Some(message) = crate::content::field_value::check_value_shape(field, v) {
                errors.push(refuse(format!("{}: {message}", field.label)));
            }
        }

        let FieldType::CategoryReference(category) = &field.field_type else {
            continue;
        };
        let values = match value {
            Value::Null => continue,
            Value::Array(values) => values,
            _ => {
                errors.push(refuse(format!(
                    "{} holds a list of tag ids, not a single value.",
                    field.label
                )));
                continue;
            }
        };
        for v in values {
            let tag = v.as_str().and_then(|s| s.parse::<Uuid>().ok());
            if tag.and_then(|id| tag_categories.get(&id)) != Some(category) {
                let shown = v.as_str().map_or_else(|| v.to_string(), str::to_string);
                errors.push(refuse(format!(
                    "{}: {shown} is not a tag in the '{category}' category.",
                    field.label
                )));
            }
        }
    }
    errors
}

/// An item a `Link` or `Media` field of a write names, with the field that does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkTarget {
    /// The field's machine name.
    pub field: String,
    /// Its label.
    pub label: String,
    /// The item it names.
    pub item: Uuid,
    /// For a `Media` field, the media types it takes, none for every type;
    /// `None` for a link.
    pub media: Option<Vec<String>>,
}

/// An item of the site a write names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamedItem {
    /// Its kind's code ([`crate::content::kind`]).
    pub kind: i16,
    /// Its type's machine name.
    pub item_type: String,
}

impl LinkTarget {
    /// Why the field may not name `found`, what the site has under this id
    /// (`None`: nothing), or `None` when it may.
    ///
    /// A link leads to any item but a comment or a menu link, which have no
    /// page of their own. A media field names a media item of a type it takes.
    pub fn problem(&self, found: Option<&NamedItem>) -> Option<FieldValueError> {
        use crate::content::kind::{COMMENT_CODE, MEDIA_CODE, MENU_LINK_CODE};
        match (&self.media, found) {
            (None, Some(item)) if ![COMMENT_CODE, MENU_LINK_CODE].contains(&item.kind) => None,
            (Some(types), Some(item)) if item.kind == MEDIA_CODE => {
                self.type_problem(types, &item.item_type)
            }
            _ => Some(self.refusal()),
        }
    }

    /// The refusal of an item that the field may not name because the site has
    /// no such item, or has one the writer may not see: the two answers are
    /// the same.
    pub fn refusal(&self) -> FieldValueError {
        let what = match &self.media {
            None => "is not an item of this site that a link can lead to",
            Some(_) => "is not a media item of this site that you can use",
        };
        FieldValueError::on_field(
            &self.field,
            format!("{}: {} {what}.", self.label, self.item),
        )
    }

    /// The refusal of a media item of the type `found`, when the field takes
    /// `types` and that is none of them.
    fn type_problem(&self, types: &[String], found: &str) -> Option<FieldValueError> {
        (!types.is_empty() && !types.iter().any(|t| t == found)).then(|| {
            FieldValueError::on_field(
                &self.field,
                format!(
                    "{}: {} is a media item of the type '{found}'; this field takes: {}.",
                    self.label,
                    self.item,
                    types.join(", ")
                ),
            )
        })
    }

    /// [`Self::problem`] of an item the caller vouches for, one a config set
    /// brings, of the type `item_type`: only a media item's type is judged.
    pub fn known_problem(&self, item_type: &str) -> Option<FieldValueError> {
        self.type_problem(self.media.as_deref()?, item_type)
    }

    /// Take the item out of the values `fields` holds: a link is its field's
    /// value and goes with it, a media item leaves the others the field names.
    pub fn take_out(&self, fields: &mut serde_json::Map<String, Value>) {
        if self.media.is_some()
            && let Some(Value::Array(values)) = fields.get_mut(&self.field)
        {
            values.retain(|v| crate::content::file_refs::distinct_uuids(Some(v)) != [self.item]);
        } else {
            fields.remove(&self.field);
        }
    }
}

/// The items the `Link` fields of `fields` name (`target_item`), of the fields
/// the write changes, and the media items its `Media` fields name that the
/// field did not name before, for one lookup ([`named_items`]).
///
/// A media item the field already names is not judged again, whatever else the
/// write does to the field: a page whose picture is gone stays editable.
pub fn link_targets(
    fields: &Value,
    definitions: &[FieldDefinition],
    previous: Option<&Value>,
) -> Vec<LinkTarget> {
    let mut targets = Vec::new();
    for d in definitions {
        if !is_written(&d.field_name, fields, previous) {
            continue;
        }
        let (items, media): (Vec<Uuid>, _) = match d.field_type {
            FieldType::Link => (
                crate::content::field_value::form_values(fields.get(&d.field_name))
                    .into_iter()
                    .filter_map(crate::content::field_value::link_target)
                    .collect(),
                None,
            ),
            FieldType::Media => {
                let had: HashSet<Uuid> = previous
                    .map(|p| crate::content::file_refs::distinct_uuids(p.get(&d.field_name)))
                    .unwrap_or_default()
                    .into_iter()
                    .collect();
                (
                    crate::content::file_refs::distinct_uuids(fields.get(&d.field_name))
                        .into_iter()
                        .filter(|id| !had.contains(id))
                        .collect(),
                    Some(crate::content::media_field::allowed_types(d)),
                )
            }
            _ => continue,
        };
        targets.extend(items.into_iter().map(|item| LinkTarget {
            field: d.field_name.clone(),
            label: d.label.clone(),
            item,
            media: media.clone(),
        }));
    }
    targets
}

/// Those of `ids` that are items of the site written now, in one query.
pub async fn named_items(
    conn: &mut PgConnection,
    ids: &[Uuid],
) -> Result<HashMap<Uuid, NamedItem>> {
    if ids.is_empty() {
        return Ok(Default::default());
    }
    let rows: Vec<(Uuid, i16, String)> = sqlx::query_as("SELECT id, kind, type FROM item WHERE id = ANY($1) AND tenant_id = $2")
            .bind(ids)
            // The site a write stores its rows on, also outside a request's scope.
            .bind(crate::tenant_scope::write_tenant())
            .fetch_all(conn)
            .await
            .context("failed to look up the items a write names")?;
    Ok(rows
        .into_iter()
        .map(|(id, kind, item_type)| (id, NamedItem { kind, item_type }))
        .collect())
}

/// The refusals of the `targets` that their fields may not name, `known` being
/// items the caller vouches for (those a config set brings), and `unseen` those
/// the writer may not view, which are refused as if they were not there: the
/// answer must not say what they are. One query, and none when every target is
/// known.
pub async fn check_link_targets(
    conn: &mut PgConnection,
    targets: &[LinkTarget],
    known: &HashSet<Uuid>,
    unseen: &HashSet<Uuid>,
) -> Result<Vec<FieldValueError>> {
    let ids: Vec<Uuid> = targets
        .iter()
        .map(|t| t.item)
        .filter(|id| !known.contains(id))
        .collect();
    let mut found = named_items(conn, &ids).await?;
    found.retain(|id, _| !unseen.contains(id));
    Ok(targets
        .iter()
        .filter(|t| !known.contains(&t.item))
        .filter_map(|t| t.problem(found.get(&t.item)))
        .collect())
}

/// Put the `Link` values of `fields` that name an item, or lead nowhere at all,
/// in their stored shape and judge them, with the values of `Media` fields, for a
/// write that checks no field: an item stored on its own by a config storage, and
/// a translation. A field of
/// addresses alone is left as it is, whatever it holds, as these writes always
/// left it: it is judged when it is shown. `previous`, `known` and `unseen` are
/// as for [`check_field_values`] and [`check_link_targets`]. Returns the links that
/// passed as `known` alone, not looked up: the caller checks them once the items
/// are there.
///
/// # Errors
///
/// [`InvalidFieldValues`] naming each refused link, or the lookup's failure.
pub async fn check_links(
    conn: &mut PgConnection,
    fields: &mut Value,
    definitions: &[FieldDefinition],
    previous: Option<&Value>,
    known: &HashSet<Uuid>,
    unseen: &HashSet<Uuid>,
) -> Result<Vec<LinkTarget>> {
    let links: Vec<FieldDefinition> = definitions
        .iter()
        .filter(|d| match d.field_type {
            FieldType::Media => fields.get(&d.field_name).is_some_and(|v| !v.is_null()),
            FieldType::Link => crate::content::field_value::form_values(fields.get(&d.field_name))
                .into_iter()
                .filter_map(Value::as_object)
                .any(|link| {
                    link.get("target_item").is_some_and(|id| !id.is_null())
                        || !link.contains_key("uri")
                }),
            _ => false,
        })
        .cloned()
        .collect();
    if links.is_empty() {
        return Ok(Vec::new());
    }
    let kinds = FieldKinds::default();
    crate::content::field_value::canonicalize_field_values(fields, &links, previous, &kinds);
    let mut errors = check_field_values(fields, &links, previous, &HashMap::new(), &kinds);
    let targets = link_targets(fields, &links, previous);
    errors.extend(check_link_targets(conn, &targets, known, unseen).await?);
    if errors.is_empty() {
        Ok(targets
            .into_iter()
            .filter(|t| known.contains(&t.item))
            .collect())
    } else {
        Err(InvalidFieldValues(errors).into())
    }
}

/// The category of each tag in `ids`, in one query.
pub async fn tag_categories(
    conn: &mut PgConnection,
    ids: &[Uuid],
) -> Result<HashMap<Uuid, String>> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    // Another site's tag is no tag here (hosted tenancy part 2).
    let rows: Vec<(Uuid, String)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT id, category_id FROM category_tag WHERE id = ANY($1){}",
        crate::tenant_scope::sql_filter_tag("")
    )))
    .bind(ids)
    .fetch_all(&mut *conn)
    .await
    .context("failed to read the categories of the tags a write names")?;
    Ok(rows.into_iter().collect())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn field(name: &str, label: &str, field_type: FieldType, cardinality: i32) -> FieldDefinition {
        let mut f = FieldDefinition::new(name, field_type).label(label);
        f.cardinality = cardinality;
        f
    }

    #[test]
    fn cardinality_counts_values_and_minus_one_takes_any() {
        let defs = vec![
            field("one", "One", FieldType::Text { max_length: None }, 1),
            field("three", "Three", FieldType::Integer, 3),
            field("any", "Any", FieldType::Integer, -1),
            field("blocks", "Blocks", FieldType::Blocks, 1),
        ];
        let ok = json!({ "one": "a", "three": [1, 2, 3], "any": [1, 2, 3, 4, 5, 6, 7],
                         "blocks": [{}, {}, {}] });
        assert!(
            check_field_values(&ok, &defs, None, &HashMap::new(), &FieldKinds::default())
                .is_empty()
        );

        let bad = json!({ "one": ["a", "b"], "three": [1, 2, 3, 4] });
        let errors = check_field_values(&bad, &defs, None, &HashMap::new(), &FieldKinds::default());
        let messages: Vec<&str> = errors.iter().map(|e| e.message.as_str()).collect();
        assert_eq!(
            messages,
            vec![
                "One allows at most 1 value.",
                "Three allows at most 3 values."
            ]
        );
    }

    #[test]
    fn a_category_reference_takes_tags_of_its_category_only() {
        let topic = Uuid::now_v7();
        let venue = Uuid::now_v7();
        let unknown = Uuid::now_v7();
        let defs = vec![field(
            "topics",
            "Topics",
            FieldType::CategoryReference("topics".into()),
            -1,
        )];
        let categories: HashMap<Uuid, String> =
            [(topic, "topics".to_string()), (venue, "venues".to_string())].into();

        let fields = json!({ "topics": [topic, venue, unknown, "x"] });
        assert_eq!(
            category_tag_ids(&fields, &defs, None).len(),
            3,
            "every uuid is looked up, once"
        );
        let errors = check_field_values(&fields, &defs, None, &categories, &FieldKinds::default());
        assert_eq!(errors.len(), 3, "{errors:?}");
        assert!(errors[0].message.contains(&venue.to_string()));
        assert!(errors[1].message.contains(&unknown.to_string()));
        assert!(errors[2].message.contains("x is not a tag"));

        let bare = json!({ "topics": topic.to_string() });
        assert_eq!(
            check_field_values(&bare, &defs, None, &categories, &FieldKinds::default())[0].message,
            "Topics holds a list of tag ids, not a single value."
        );
    }

    #[test]
    fn dropping_a_stored_value_of_an_unavailable_kind_is_refused() {
        let defs = vec![field(
            "loc",
            "Location",
            FieldType::Plugin {
                kind: "gone:point".to_string(),
            },
            1,
        )];
        let stored = json!({ "loc": { "lat": 1 } });
        let none = FieldKinds::default();
        let dropped = json!({});
        let errors = check_field_values(&dropped, &defs, Some(&stored), &HashMap::new(), &none);
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].message.contains("gone:point"), "{errors:?}");
        assert!(
            check_field_values(&dropped, &defs, Some(&json!({})), &HashMap::new(), &none)
                .is_empty(),
            "nothing stored, nothing dropped"
        );
    }

    #[test]
    fn an_unchanged_field_is_not_judged_again() {
        let defs = vec![field("one", "One", FieldType::Integer, 1)];
        let stored = json!({ "one": [1, 2] });
        assert!(
            check_field_values(
                &stored,
                &defs,
                Some(&stored),
                &HashMap::new(),
                &FieldKinds::default()
            )
            .is_empty(),
            "a value saved before the limit stays saveable while untouched"
        );
        let written = json!({ "one": [1, 2, 3] });
        assert_eq!(
            check_field_values(
                &written,
                &defs,
                Some(&stored),
                &HashMap::new(),
                &FieldKinds::default()
            )
            .len(),
            1
        );
    }

    #[test]
    fn a_category_reference_is_always_a_list() {
        let tags = field("t", "T", FieldType::CategoryReference("c".into()), 1);
        assert!(stores_a_list(&tags));
        assert!(!stores_a_list(&field("x", "X", FieldType::Integer, 1)));
        assert!(stores_a_list(&field("x", "X", FieldType::Integer, 2)));
    }

    #[test]
    fn the_write_check_refuses_a_bad_link_value() {
        let link = field("l", "Link", FieldType::Link, 1);
        let ok = json!({ "l": {"uri": "https://example.org/", "title": "Site"} });
        assert!(
            check_field_values(
                &ok,
                std::slice::from_ref(&link),
                None,
                &HashMap::new(),
                &FieldKinds::default()
            )
            .is_empty()
        );

        let bad = json!({ "l": {"uri": "javascript:alert(1)"} });
        let errors =
            check_field_values(&bad, &[link], None, &HashMap::new(), &FieldKinds::default());
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].message.contains("Link"), "{:?}", errors[0]);
    }

    #[test]
    fn the_write_check_refuses_a_list_key_outside_the_allowed_values() {
        let choice = field("choice", "Choice", FieldType::List, 1)
            .allowed_values(&[("gold", "Gold"), ("silver", "Silver")]);
        let ok = json!({ "choice": "gold" });
        assert!(
            check_field_values(
                &ok,
                std::slice::from_ref(&choice),
                None,
                &HashMap::new(),
                &FieldKinds::default()
            )
            .is_empty()
        );

        let bad = json!({ "choice": "platinum" });
        let errors = check_field_values(
            &bad,
            &[choice],
            None,
            &HashMap::new(),
            &FieldKinds::default(),
        );
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].message.contains("platinum"), "{:?}", errors[0]);
    }

    #[test]
    fn the_write_check_refuses_a_telephone_with_a_mismatched_e164() {
        let tel = field("t", "Tel", FieldType::Telephone, 1);
        let ok = json!({ "t": {"value": "+39 0583 123456", "e164": "+390583123456"} });
        assert!(
            check_field_values(
                &ok,
                std::slice::from_ref(&tel),
                None,
                &HashMap::new(),
                &FieldKinds::default()
            )
            .is_empty()
        );

        let bad = json!({ "t": {"value": "+39 0583 123456", "e164": "+10000000000"} });
        let errors =
            check_field_values(&bad, &[tel], None, &HashMap::new(), &FieldKinds::default());
        assert_eq!(errors.len(), 1, "{errors:?}");
    }

    #[test]
    fn the_write_check_covers_every_value_of_a_multi_value_list() {
        let choice =
            field("choice", "Choice", FieldType::List, -1).allowed_values(&[("gold", "Gold")]);
        let bad = json!({ "choice": ["gold", "platinum"] });
        let errors = check_field_values(
            &bad,
            &[choice],
            None,
            &HashMap::new(),
            &FieldKinds::default(),
        );
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].message.contains("platinum"));
    }

    #[test]
    fn a_definition_with_unusable_constraints_is_refused() {
        let with = |field_type: FieldType, constraints: serde_json::Value| {
            let mut f = field("f", "F", field_type, 1);
            f.settings = json!({ "constraints": constraints });
            f
        };
        let text = || FieldType::Text { max_length: None };
        let refused = [
            (
                "a pattern over 1 KB",
                with(text(), json!({ "pattern": "a".repeat(1025) })),
            ),
            (
                "a pattern that does not compile",
                with(text(), json!({ "pattern": "[a-" })),
            ),
            (
                "min above max",
                with(FieldType::Integer, json!({ "min": 3, "max": 1 })),
            ),
            (
                "min_length above max_length",
                with(text(), json!({ "min_length": 3, "max_length": 1 })),
            ),
            (
                "a constraint on a type it does not apply to",
                with(FieldType::Boolean, json!({ "pattern": "x" })),
            ),
        ];
        for (case, f) in &refused {
            let problem = field_definition_problem(f);
            assert!(
                problem
                    .as_deref()
                    .is_some_and(|p| p.starts_with("constraints:")),
                "{case}: {problem:?}"
            );
        }
        assert!(
            field_definition_problem(&with(
                text(),
                json!({ "max_length": 5, "pattern": "^[a-z]+$" })
            ))
            .is_none()
        );
    }

    #[test]
    fn a_multi_value_link_definition_is_refused() {
        let single = field("l", "Link", FieldType::Link, 1);
        assert!(field_definition_problem(&single).is_none());
        let multi = field("l", "Link", FieldType::Link, -1);
        assert!(field_definition_problem(&multi).is_some());
        let list = field("c", "Choice", FieldType::List, -1);
        assert!(field_definition_problem(&list).is_none());
    }
}
