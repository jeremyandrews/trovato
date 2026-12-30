//! Tile items (BG15 part 13): items of the kind `tile`
//! ([`crate::content::kind::TILE_KIND`], code 6, a row of `item_kind`).
//!
//! A tile type is a network item type of kind `tile` whose
//! `settings.tile.renderer` names one of the kernel's renderers
//! ([`TileRenderer`]). `20270101110847_tile_kind.sql` seeds one type per tile
//! type [`crate::models::tile::Tile`] knows ([`TILE_TYPES`]), and a type's fields hold what
//! a tile keeps in its untyped `config`, one field per key
//! ([`CONFIG_FIELDS`]):
//!
//! | Config key | Field | Tile types |
//! |---|---|---|
//! | `title_heading` | `title_heading` (List: h2, h3, h4, none) | every one |
//! | `body`, `format` | `body` (TextLong, its text and format) | `basic` |
//! | `menu_name` | `menu` (Text) | `menu` |
//! | `display` | `display` (List) | `menu` |
//! | `query_id` | `gather` (Text) | `gather_query` |
//! | `items` | `items` (Integer, 1 to 50) | `gather_query` |
//! | `route_args` | `route_args` (Boolean) | `gather_query` |
//! | `hide_title_when_empty` | `hide_title_when_empty` (Boolean) | `gather_query` |
//! | `spread` | `spread` (Text, the JSON of a spread choice) | `gather_query` |
//! | `row` | `row` (Text, the JSON of a row choice) | `gather_query` |
//! | `offset` | `offset` (Integer, 0 or more) | `gather_query` |
//! | `languages` | `languages` (Text, one value per language code) | `language_switcher` |
//! | `label` | `search_label` (Text) | `search_form` |
//! | `placeholder` | `search_placeholder` (Text) | `search_form` |
//! | `max_level` | `max_level` (Integer, 2 or 3) | `section_menu` |
//! | `min_sections` | `min_sections` (Integer, 1 to 50) | `section_menu` |
//!
//! A tile item is drawn by building the tile row its fields stand for
//! ([`config_of`]) and handing it to the same renderers today's tiles go
//! through ([`crate::services::tile::render_tile_item_html`]), so the two
//! cannot drift. The bounds a renderer reads are field constraints, and what
//! no constraint can say (a text format that exists, a spread that parses, a
//! language code) is a field's `settings.tile_value`, judged by
//! [`check_values`] on every write path with the other field checks.
//!
//! Tile items are Live only for now: `ItemService` refuses to save one in a
//! stage ([`super::kind::LiveOnly`], as every kind but content), until tiles
//! in stages (BG15 part 26).

use serde_json::{Map, Value, json};
use trovato_sdk::types::FieldDefinition;

use crate::content::field_values::FieldValueError;

/// The kernel renderer a tile type names in `settings.tile.renderer`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TileRenderer {
    /// A text through its format (today's `custom_html`).
    Text,
    /// A menu, or one of its displays.
    Menu,
    /// The first rows of a gather (today's `gather_query`).
    Gather,
    /// Links to the page in the site's other languages.
    LanguageSwitcher,
    /// The sign in form.
    UserLogin,
    /// A search box.
    SearchForm,
    /// The sections of the page.
    SectionMenu,
    /// The visitor chat.
    Chat,
}

impl TileRenderer {
    /// Every renderer.
    pub const ALL: [TileRenderer; 8] = [
        Self::Text,
        Self::Menu,
        Self::Gather,
        Self::LanguageSwitcher,
        Self::UserLogin,
        Self::SearchForm,
        Self::SectionMenu,
        Self::Chat,
    ];

    /// Its name in `settings.tile.renderer`.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Menu => "menu",
            Self::Gather => "gather",
            Self::LanguageSwitcher => "language_switcher",
            Self::UserLogin => "user_login",
            Self::SearchForm => "search_form",
            Self::SectionMenu => "section_menu",
            Self::Chat => "chat",
        }
    }

    /// The renderer of this name.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|r| r.name() == name)
    }

    /// The `tile_type` a tile has that this renderer draws, whose CSS
    /// class and templates a tile item of a seeded type keeps.
    pub const fn tile_type(self) -> &'static str {
        match self {
            Self::Text => "custom_html",
            Self::Menu => "menu",
            Self::Gather => "gather_query",
            Self::LanguageSwitcher => "language_switcher",
            Self::UserLogin => "user_login",
            Self::SearchForm => "search_form",
            Self::SectionMenu => "section_menu",
            Self::Chat => "chat",
        }
    }

    /// The renderer that draws a tile of `tile_type`, `None` for a
    /// type no renderer draws.
    pub fn of_tile_type(tile_type: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|r| r.tile_type() == tile_type)
    }

    /// The renderer a tile type's `settings` name, `None` when they name none
    /// the kernel has.
    pub fn of_settings(settings: &Value) -> Option<Self> {
        settings
            .get("tile")
            .and_then(|t| t.get("renderer"))
            .and_then(Value::as_str)
            .and_then(Self::from_name)
    }
}

/// The tile types `20270101110847_tile_kind.sql` seeds, each with its
/// renderer: one for every `tile_type` a tile can have.
pub const TILE_TYPES: [(&str, TileRenderer); 8] = [
    ("basic", TileRenderer::Text),
    ("menu", TileRenderer::Menu),
    ("gather_query", TileRenderer::Gather),
    ("language_switcher", TileRenderer::LanguageSwitcher),
    ("user_login", TileRenderer::UserLogin),
    ("search_form", TileRenderer::SearchForm),
    ("section_menu", TileRenderer::SectionMenu),
    ("chat", TileRenderer::Chat),
];

/// The renderer of a seeded tile type, by its name.
pub fn seeded_renderer(item_type: &str) -> Option<TileRenderer> {
    TILE_TYPES
        .iter()
        .find(|(name, _)| *name == item_type)
        .map(|(_, r)| *r)
}

/// The seeded tile type a tile of `tile_type` is an item of.
pub fn seeded_type_of(tile_type: &str) -> Option<&'static str> {
    let renderer = TileRenderer::of_tile_type(tile_type)?;
    TILE_TYPES
        .iter()
        .find(|(_, r)| *r == renderer)
        .map(|(name, _)| *name)
}

/// The `tile_type` a tile item of `item_type` drawn by `renderer` is drawn
/// as, which names its CSS class and templates: a seeded type's is today's
/// (`custom_html` for `basic`), so its HTML is the same; a site's own type on
/// the text renderer is its own name (`elements/tile--{type}.html`).
pub fn drawn_type(item_type: &str, renderer: TileRenderer) -> String {
    if seeded_renderer(item_type).is_some() || renderer != TileRenderer::Text {
        renderer.tile_type().to_string()
    } else {
        item_type.to_string()
    }
}

/// How a config key is held by a field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Held {
    /// A text, as a string.
    Text,
    /// A whole number.
    Integer,
    /// True or false.
    Boolean,
    /// A list of texts.
    Texts,
    /// The JSON of an object, as text.
    Json,
}

/// Every config key a field holds: `(field, config key, how)`. The `body`
/// field of the text renderer holds two keys, `body` and `format`, and is
/// read apart ([`config_of`]).
pub const CONFIG_FIELDS: [(&str, &str); 15] = [
    ("title_heading", "title_heading"),
    ("menu", "menu_name"),
    ("display", "display"),
    ("gather", "query_id"),
    ("items", "items"),
    ("route_args", "route_args"),
    ("hide_title_when_empty", "hide_title_when_empty"),
    ("spread", "spread"),
    ("row", "row"),
    ("offset", "offset"),
    ("languages", "languages"),
    ("search_label", "label"),
    ("search_placeholder", "placeholder"),
    ("max_level", "max_level"),
    ("min_sections", "min_sections"),
];

/// How the field named `field` holds its key.
fn held(field: &str) -> Held {
    match field {
        "items" | "offset" | "max_level" | "min_sections" => Held::Integer,
        "route_args" | "hide_title_when_empty" => Held::Boolean,
        "languages" => Held::Texts,
        "spread" | "row" => Held::Json,
        _ => Held::Text,
    }
}

/// The fields each renderer reads, besides `title_heading`, which all do.
fn fields_of_renderer(renderer: TileRenderer) -> &'static [&'static str] {
    match renderer {
        TileRenderer::Text => &["body"],
        TileRenderer::Menu => &["menu", "display"],
        TileRenderer::Gather => &[
            "gather",
            "items",
            "route_args",
            "hide_title_when_empty",
            "spread",
            "row",
            "offset",
        ],
        TileRenderer::LanguageSwitcher => &["languages"],
        TileRenderer::SearchForm => &["search_label", "search_placeholder"],
        TileRenderer::SectionMenu => &["max_level", "min_sections"],
        TileRenderer::UserLogin | TileRenderer::Chat => &[],
    }
}

/// The fields a visitor reads; every other field of a renderer is a setting.
const WORDS: [&str; 3] = ["body", "search_label", "search_placeholder"];

/// Mark the settings of a tile type as the same in every language, among `fields`,
/// the definitions its `settings` hold: which menu, gather or spread a tile
/// draws is stored as a text, and a text is translated unless something says
/// otherwise ([`crate::content::translation::Part`]). A field that says what it
/// is keeps what it says, `null` too. The fields of any other type stay as they
/// are. Every reader of definitions that asks for a field's part goes through
/// here (`type_registry::definitions_of`).
pub(crate) fn share_settings(settings: &Value, fields: &mut [FieldDefinition]) {
    use crate::content::translation::SHARED_BY_KIND;
    let Some(renderer) = TileRenderer::of_settings(settings) else {
        return;
    };
    let own = fields_of_renderer(renderer);
    for field in fields {
        let name = field.field_name.as_str();
        if !own.contains(&name) || WORDS.contains(&name) {
            continue;
        }
        if !field.settings.is_object() {
            field.settings = json!({});
        }
        field.settings[SHARED_BY_KIND] = json!(true);
    }
}

/// Every config key `renderer` reads, `title_heading` among them.
pub(crate) fn config_keys(renderer: TileRenderer) -> Vec<&'static str> {
    std::iter::once("title_heading")
        .chain(fields_of_renderer(renderer).iter().copied())
        .flat_map(|field| {
            CONFIG_FIELDS
                .iter()
                .filter(move |(f, _)| *f == field)
                .map(|(_, key)| *key)
                .chain(
                    ["body", "format"]
                        .into_iter()
                        .filter(move |_| field == "body"),
                )
        })
        .collect()
}

/// The one value a field holds: unwrapped from a `{"value": …}` object, the
/// first of a list for a field of one value, `None` when empty.
fn one_value(value: &Value) -> Option<&Value> {
    let value = match value {
        Value::Array(list) => list.first()?,
        other => other,
    };
    let value = match value {
        Value::Object(map) if !map.contains_key("format") => map.get("value").unwrap_or(value),
        other => other,
    };
    match value {
        Value::Null => None,
        Value::String(s) if s.trim().is_empty() => None,
        other => Some(other),
    }
}

/// A stored integer, as a number or as the text of one.
fn integer_of(value: &Value) -> Option<i64> {
    match value {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// A stored boolean, as `true` or `false`, a number or the text of one.
fn boolean_of(value: &Value) -> Option<bool> {
    match value {
        Value::Bool(b) => Some(*b),
        Value::Number(n) => n.as_i64().map(|n| n != 0),
        Value::String(s) => match s.trim() {
            "1" | "true" | "on" => Some(true),
            "0" | "false" | "off" | "" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

/// The texts of a field of many values.
fn texts_of(value: &Value) -> Vec<String> {
    let list: Vec<&Value> = match value {
        Value::Array(list) => list.iter().collect(),
        Value::Null => Vec::new(),
        other => vec![other],
    };
    list.into_iter()
        .filter_map(|v| v.get("value").unwrap_or(v).as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// The config a tile of the same settings holds, read from a tile
/// item's `fields` for `renderer`: what today's renderers read. A field left
/// empty is a key left out, which each renderer reads as its default. A value
/// a renderer cannot read (a write that bypassed the field checks) is kept as
/// it is, so the renderer refuses it as it refuses a bad config, with its own
/// warning.
pub fn config_of(renderer: TileRenderer, fields: &Value) -> Value {
    let mut config = Map::new();
    let read = |name: &str| fields.get(name);
    let wanted: Vec<&str> = std::iter::once("title_heading")
        .chain(fields_of_renderer(renderer).iter().copied())
        .collect();
    for field in wanted {
        if field == "body" {
            // A list of one is the value it holds, as the field checks read it.
            let body = match read("body") {
                Some(Value::Array(list)) if list.len() == 1 => list.first(),
                other => other,
            };
            match body {
                Some(Value::Object(map)) => {
                    if let Some(text) = map.get("value") {
                        config.insert("body".to_string(), text.clone());
                    }
                    if let Some(format) = map.get("format").filter(|f| !f.is_null()) {
                        config.insert("format".to_string(), format.clone());
                    }
                }
                Some(Value::String(text)) => {
                    config.insert("body".to_string(), Value::String(text.clone()));
                }
                _ => {}
            }
            continue;
        }
        let Some(key) = CONFIG_FIELDS
            .iter()
            .find(|(f, _)| *f == field)
            .map(|(_, k)| *k)
        else {
            continue;
        };
        let Some(stored) = read(field) else {
            continue;
        };
        let value = match held(field) {
            Held::Texts => {
                let texts = texts_of(stored);
                if texts.is_empty() {
                    continue;
                }
                json!(texts)
            }
            how => {
                let Some(one) = one_value(stored) else {
                    continue;
                };
                match how {
                    Held::Integer => integer_of(one).map_or_else(|| one.clone(), |n| json!(n)),
                    Held::Boolean => boolean_of(one).map_or_else(|| one.clone(), Value::Bool),
                    Held::Json => match one {
                        Value::String(text) => {
                            serde_json::from_str(text).unwrap_or_else(|_| one.clone())
                        }
                        other => other.clone(),
                    },
                    Held::Text | Held::Texts => one.clone(),
                }
            }
        };
        config.insert(key.to_string(), value);
    }
    Value::Object(config)
}

/// The settings of a tile as whoever stored them wrote them (BG15 part 15):
/// [`config_of`], but a text left blank and a list left empty are there, which
/// [`fields_of_config`] stored. A renderer reads the two alike; a form, a tool
/// and a file show what was given.
pub(crate) fn stored_config_of(renderer: TileRenderer, fields: &Value) -> Value {
    let mut config = config_of(renderer, fields);
    let Some(shown) = config.as_object_mut() else {
        return config;
    };
    for field in
        std::iter::once("title_heading").chain(fields_of_renderer(renderer).iter().copied())
    {
        let Some((_, key)) = CONFIG_FIELDS.iter().find(|(f, _)| *f == field) else {
            continue;
        };
        let as_given = match (held(field), fields.get(field)) {
            (Held::Text, Some(text @ Value::String(_))) => text,
            (Held::Texts, Some(texts @ Value::Array(list)))
                if list.iter().all(Value::is_string) =>
            {
                texts
            }
            _ => continue,
        };
        shown.insert((*key).to_string(), as_given.clone());
    }
    config
}

/// Give `fields`, made from the settings of a tile drawn by `renderer`, every
/// field of `stored` those settings do not show: a site's own tile type may
/// have more.
pub(crate) fn keep_other_fields(
    fields: &mut Value,
    stored: &Value,
    renderer: Option<TileRenderer>,
) {
    let (Some(fields), Some(stored)) = (fields.as_object_mut(), stored.as_object()) else {
        return;
    };
    let shown: Vec<&str> = std::iter::once("title_heading")
        .chain(renderer.map_or(&[][..], fields_of_renderer).iter().copied())
        .collect();
    for (name, value) in stored {
        if !shown.contains(&name.as_str()) {
            fields.insert(name.clone(), value.clone());
        }
    }
}

/// The seeded tile type and the field values a tile of `tile_type` with
/// `config` is stored as: the inverse of [`config_of`], for the generator.
/// `None` for a type no renderer draws. A key no field holds is left out.
pub fn fields_of(tile_type: &str, config: &Value) -> Option<(&'static str, Value)> {
    let item_type = seeded_type_of(tile_type)?;
    let renderer = TileRenderer::of_tile_type(tile_type)?;
    let empty = Map::new();
    let config = config.as_object().unwrap_or(&empty);
    Some((item_type, fields_of_config(renderer, config)))
}

/// The field values of a tile drawn by `renderer` with `config`. A key no
/// field holds is left out; what the values are is not looked at.
pub(crate) fn fields_of_config(renderer: TileRenderer, config: &Map<String, Value>) -> Value {
    let mut fields = Map::new();
    let read = |key: &str| config.get(key).filter(|v| !v.is_null());
    for field in
        std::iter::once("title_heading").chain(fields_of_renderer(renderer).iter().copied())
    {
        if field == "body" {
            let (body, format) = (read("body"), read("format"));
            if body.is_some() || format.is_some() {
                let mut value = Map::new();
                value.insert("value".to_string(), body.cloned().unwrap_or(json!("")));
                if let Some(format) = format {
                    value.insert("format".to_string(), format.clone());
                }
                fields.insert("body".to_string(), Value::Object(value));
            }
            continue;
        }
        let Some(key) = CONFIG_FIELDS
            .iter()
            .find(|(f, _)| *f == field)
            .map(|(_, k)| *k)
        else {
            continue;
        };
        let Some(value) = read(key) else {
            continue;
        };
        let value = match held(field) {
            Held::Json => Value::String(value.to_string()),
            _ => value.clone(),
        };
        fields.insert(field.to_string(), value);
    }
    Value::Object(fields)
}

/// The settings key whose value names the check [`check_values`] runs on a
/// field.
pub const TILE_VALUE_KEY: &str = "tile_value";

/// The code of a refusal by [`check_values`].
pub const TILE_VALUE: &str = "tile_value";

/// The checks of a field's `settings.tile_value` that no field constraint
/// can make, on every write path with the other field checks
/// ([`crate::content::item_checks`]):
///
/// - `text_format`: the long text's format is one the site has.
/// - `machine_name`: lowercase letters, digits and underscores.
/// - `spread`, `row`: the JSON of a gather tile's spread or row choice.
/// - `language_code`: each value is a language code.
///
/// A field the write leaves as `previous` holds it is not judged again.
pub fn check_values(
    definitions: &[FieldDefinition],
    fields: &Value,
    previous: Option<&Value>,
) -> Vec<FieldValueError> {
    // Every write of every kind comes here: one without a tile value to judge
    // never enters the checks, nor their stack frame.
    if !definitions
        .iter()
        .any(|d| d.settings.get(TILE_VALUE_KEY).is_some())
    {
        return Vec::new();
    }
    check_tile_values(definitions, fields, previous)
}

/// [`check_values`] for a type with a field that names a tile value check.
#[inline(never)]
fn check_tile_values(
    definitions: &[FieldDefinition],
    fields: &Value,
    previous: Option<&Value>,
) -> Vec<FieldValueError> {
    let mut errors = Vec::new();
    for definition in definitions {
        let Some(check) = definition
            .settings
            .get(TILE_VALUE_KEY)
            .and_then(Value::as_str)
        else {
            continue;
        };
        let name = definition.field_name.as_str();
        let Some(value) = fields.get(name).filter(|v| !v.is_null()) else {
            continue;
        };
        if previous.and_then(|p| p.get(name)) == Some(value) {
            continue;
        }
        let label = &definition.label;
        let refuse = |message: String| FieldValueError::coded(name, TILE_VALUE, message);
        match check {
            "text_format" => {
                // Each value, so a list of one (which the cardinality check
                // admits) is judged as the value it holds.
                let unknown = crate::content::field_value::form_values(Some(value))
                    .into_iter()
                    .filter_map(|v| v.get("format").and_then(Value::as_str))
                    .find(|format| crate::content::text_format::get(format).is_none());
                if let Some(format) = unknown {
                    errors.push(refuse(format!(
                        "{label}: there is no text format named {format}."
                    )));
                }
            }
            "machine_name" => {
                if let Some(text) = one_value(value).and_then(Value::as_str)
                    && !crate::routes::helpers::is_valid_machine_name(text)
                {
                    errors.push(refuse(format!(
                        "{label} must be a machine name: lowercase letters, numbers and underscores."
                    )));
                }
            }
            "spread" | "row" => {
                let Some(one) = one_value(value) else {
                    continue;
                };
                let parsed = match one {
                    Value::String(text) => serde_json::from_str::<Value>(text).ok(),
                    other => Some(other.clone()),
                };
                let fits = parsed.is_some_and(|parsed| {
                    crate::models::tile::gather_tile_layout(&json!({ check: parsed })).is_ok()
                });
                if !fits {
                    errors.push(refuse(format!(
                        "{label} is not a {check} a gather can draw with."
                    )));
                }
            }
            "language_code" => {
                for code in texts_of(value) {
                    if crate::models::language::validate_language_id(&code).is_err() {
                        errors.push(refuse(format!("{label}: {code} is not a language code.")));
                    }
                }
            }
            _ => {}
        }
    }
    errors
}

/// Refuse a tile type whose settings name no renderer the kernel has, and a
/// seeded type ([`TILE_TYPES`]) whose settings name another renderer than its
/// own: a seeded type is drawn by its own renderer, read by name and not from
/// its settings ([`seeded_renderer`]), so the two can never disagree.
///
/// # Errors
///
/// A message naming the type.
pub fn check_type_settings(type_name: &str, settings: &Value) -> anyhow::Result<()> {
    let named = TileRenderer::of_settings(settings);
    if let (Some(own), Some(named)) = (seeded_renderer(type_name), named)
        && own != named
    {
        anyhow::bail!(
            "tile type '{type_name}': settings.tile.renderer must stay '{}', not '{}'",
            own.name(),
            named.name()
        );
    }
    if named.is_none() {
        anyhow::bail!(
            "tile type '{type_name}': settings.tile.renderer must be one of {}",
            TileRenderer::ALL
                .iter()
                .map(|r| r.name())
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    Ok(())
}

impl super::item_service::ItemService {
    /// The fact the tile rule reads about `item`
    /// ([`crate::access::tile::step_tile`]): the permission that opens the tile
    /// screens of its site where the request is
    /// ([`crate::services::tile_edit::permission_here`]), none for a tile of a
    /// site the request is not on. One statement.
    ///
    /// A tile that cannot be read leaves the facts as they are, which denies.
    pub(super) async fn tile_facts(
        &self,
        item: &crate::models::Item,
        facts: &mut crate::access::AccessFacts,
    ) {
        let tenant: Option<uuid::Uuid> = match sqlx::query_scalar(
            "SELECT tenant_id FROM item WHERE id = $1",
        )
        .bind(item.id)
        .fetch_optional(self.pool())
        .await
        {
            Ok(tenant) => tenant,
            Err(e) => {
                tracing::warn!(item_id = %item.id, error = %e, "a tile item could not be read; denying");
                None
            }
        };
        if tenant.is_some_and(crate::tenant_scope::admits) {
            facts.item.tile_permission =
                Some(crate::services::tile_edit::permission_here().to_string());
        }
    }
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn every_renderer_names_a_tile_type_and_back() {
        for renderer in TileRenderer::ALL {
            assert_eq!(TileRenderer::from_name(renderer.name()), Some(renderer));
            assert_eq!(
                TileRenderer::of_tile_type(renderer.tile_type()),
                Some(renderer)
            );
            assert!(seeded_type_of(renderer.tile_type()).is_some());
        }
        assert_eq!(seeded_type_of("custom_html"), Some("basic"));
        assert_eq!(seeded_type_of("nope"), None);
    }

    #[test]
    fn a_seeded_type_keeps_its_own_renderer() {
        let renderer = |name: &str| json!({ "tile": { "renderer": name } });
        assert!(check_type_settings("basic", &renderer("text")).is_ok());
        assert!(check_type_settings("menu", &renderer("menu")).is_ok());
        let refused = check_type_settings("basic", &renderer("search_form")).unwrap_err();
        assert!(
            refused.to_string().contains("must stay 'text'"),
            "{refused}"
        );
        assert!(check_type_settings("gather_query", &renderer("text")).is_err());
        // A site's own type names any renderer.
        assert!(check_type_settings("promo", &renderer("search_form")).is_ok());
        assert!(check_type_settings("promo", &renderer("nope")).is_err());
    }

    #[test]
    fn a_site_type_on_the_text_renderer_is_drawn_as_itself() {
        assert_eq!(drawn_type("basic", TileRenderer::Text), "custom_html");
        assert_eq!(drawn_type("promo", TileRenderer::Text), "promo");
        assert_eq!(drawn_type("menu", TileRenderer::Menu), "menu");
    }

    #[test]
    fn fields_and_config_are_one_another() {
        let configs = [
            (
                "custom_html",
                json!({ "body": "<p>Hi</p>", "format": "full_html", "title_heading": "h3" }),
            ),
            ("custom_html", json!({ "body": "plain" })),
            (
                "menu",
                json!({ "menu_name": "footer", "display": "footer_nav" }),
            ),
            (
                "gather_query",
                json!({
                    "query_id": "recent", "items": 7, "route_args": true,
                    "hide_title_when_empty": true, "offset": 2,
                    "spread": { "name": "list", "settings": {} },
                    "row": { "lens": "teaser" }, "title_heading": "none"
                }),
            ),
            ("language_switcher", json!({ "languages": ["en", "it"] })),
            (
                "search_form",
                json!({ "label": "Find", "placeholder": "Words" }),
            ),
            ("section_menu", json!({ "max_level": 3, "min_sections": 4 })),
            ("user_login", json!({ "title_heading": "h4" })),
            ("chat", json!({})),
        ];
        for (tile_type, config) in configs {
            let (item_type, fields) = fields_of(tile_type, &config).unwrap();
            let renderer = seeded_renderer(item_type).unwrap();
            assert_eq!(config_of(renderer, &fields), config, "{tile_type}");
        }
    }

    #[test]
    fn stored_shapes_read_as_the_config_keys() {
        let fields = json!({
            "gather": [{ "value": "recent" }],
            "items": "7",
            "route_args": "1",
            "hide_title_when_empty": { "value": false },
            "offset": null,
            "title_heading": "",
        });
        assert_eq!(
            config_of(TileRenderer::Gather, &fields),
            json!({ "query_id": "recent", "items": 7, "route_args": true, "hide_title_when_empty": false })
        );
    }

    #[test]
    fn a_body_in_a_list_of_one_is_read_and_judged_as_its_value() {
        let body: FieldDefinition = serde_json::from_value(json!({
            "field_name": "body",
            "field_type": "TextLong",
            "label": "Body",
            "required": false,
            "cardinality": 1,
            "settings": { "tile_value": "text_format" }
        }))
        .unwrap();
        let definitions = [body];
        for value in [
            json!({ "value": "<p>x</p>", "format": "no_such_format" }),
            json!([{ "value": "<p>x</p>", "format": "no_such_format" }]),
        ] {
            let errors = check_values(&definitions, &json!({ "body": value }), None);
            assert_eq!(errors.len(), 1, "{value}: {errors:?}");
        }
        assert!(
            check_values(&definitions, &json!({ "body": [{ "value": "x" }] }), None).is_empty()
        );
        assert_eq!(
            config_of(
                TileRenderer::Text,
                &json!({ "body": [{ "value": "<p>Hi</p>", "format": "plain_text" }] })
            ),
            json!({ "body": "<p>Hi</p>", "format": "plain_text" })
        );
    }
}
