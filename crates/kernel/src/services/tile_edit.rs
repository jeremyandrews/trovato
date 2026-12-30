//! Adding, changing and deleting a tile, checked in one place (BG151).
//!
//! The tile screens (`routes::tile_admin`) and the tile tools
//! (`tools::tile_ops`) both come here, so a form and an MCP client meet the
//! same refusals. Everything acts on the tiles of where the request is: a
//! hosted site's own on its own host, for a holder of
//! [`ADMINISTER_SITE_TILES`], and the network's or the single site's for a
//! holder of `administer site`. A tile of anywhere else is no tile at all.
//!
//! A change names only what it changes ([`TileFields`]). A value equal to the
//! stored one is never refused and never rewritten, so a tile keeps a region,
//! a gather or a setting this site no longer offers until somebody chooses
//! another, and keeps every config key and visibility rule there is no field
//! for (`spread`, `row`, `offset`, `paths`, `paths_exclude`, `roles`). A tile
//! that changes its type starts its config afresh.
//!
//! What may be chosen is stricter on a site's own host than on the network's.
//! There a text format must be one the person may use, and a gather, a menu
//! and a content type one the site has. The network's administrator may still
//! name one that is not there yet, as they always could.

use anyhow::Result;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::content::text_format;
use crate::i18n::UiMessage;
use crate::middleware::language::NO_LANGUAGE;
use crate::models::language::validate_language_id;
use crate::models::tile::{
    CreateTile, GATHER_TILE_DEFAULT_ITEMS, SECTION_MENU_LEVEL_ERROR, Tile, UpdateTile,
    gather_tile_hides_title, gather_tile_items, gather_tile_route_args, section_menu_settings,
    switcher_languages, tile_title_heading,
};
use crate::models::tile_placement::MAX_PER_THEME;
use crate::routes::helpers::is_valid_machine_name;
use crate::services::ai_switch::AiFeature;
use crate::services::audit::AuditActor;
use crate::services::people::site;
use crate::services::tile::DOCS_DISPLAYS;
use crate::state::AppState;
use crate::tap::UserContext;

/// The permission that manages a hosted site's own tiles, on its own host.
/// Every site's `owner` role is seeded with it.
pub const ADMINISTER_SITE_TILES: &str = "administer site tiles";

/// The permission that opens the tile screens here: the network's on the
/// network host and a single site, the site's own on a site's own host.
pub fn permission_here() -> &'static str {
    if site().is_some() {
        ADMINISTER_SITE_TILES
    } else {
        "administer site"
    }
}

/// The tile types the kernel draws, with their English labels.
pub const TILE_TYPES: [(&str, &str); 8] = [
    (CUSTOM_HTML, "Custom HTML"),
    ("menu", "Menu"),
    ("gather_query", "Gather query"),
    (CHAT, "Chat"),
    ("language_switcher", "Language switcher"),
    ("user_login", "User login"),
    ("search_form", "Search form"),
    ("section_menu", "Section menu"),
];

const CUSTOM_HTML: &str = "custom_html";
const CHAT: &str = "chat";

/// The text format of a `custom_html` tile that names none.
pub const DEFAULT_FORMAT: &str = "filtered_html";
/// The menu of a `menu` tile that names none.
pub const DEFAULT_MENU: &str = "main";

/// The `audience` values a tile may have, besides none for everyone.
pub const AUDIENCE_VALUES: [&str; 2] = ["anonymous", "authenticated"];

/// The longest machine name and label a tile may have.
const MACHINE_NAME_MAX: usize = 128;
const LABEL_MAX: usize = 255;

const AUDIENCE_ERROR: &str =
    "Show to must be Everyone, Anonymous visitors only, or Signed-in users only.";
const ITEM_TYPES_ERROR: &str = "Content types must be a comma-separated list of machine names (lowercase letters, numbers, and underscores).";
const LANGUAGES_ERROR: &str = "Choose languages from the ones offered.";
const FORMAT_KEPT_ERROR: &str = "This tile's text format is one you may not use, so its body, its format and its type stay as they are.";

/// What a tile is to become. A field left out stays as it is, or takes its
/// default on a new tile or one whose type changes.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct TileFields {
    /// The name people see: the tile's title where its type shows one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// The machine name of a region the site's theme declares, such as
    /// sidebar.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    /// The heading the label is drawn as: h2, h3, h4, or none to show no
    /// title. h2 when never set. It looks the same at every level.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_heading: Option<String>,
    /// custom_html, menu, gather_query, chat, language_switcher, user_login,
    /// search_form or section_menu. Changing it starts the type's own
    /// settings afresh.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tile_type: Option<String>,
    /// custom_html: the text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    /// custom_html: the text format the body is filtered with, one the caller
    /// may use. filtered_html when never set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    /// menu: the machine name of the menu. main when never set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub menu_name: Option<String>,
    /// menu: "" for the menu itself, or docs_tree, docs_pager or
    /// page_contents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub menu_display: Option<String>,
    /// gather_query: the id of a gather this site can run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query_id: Option<String>,
    /// gather_query: how many rows to list, 1 to 50. 5 when never set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub items: Option<u32>,
    /// gather_query: whether to run the gather with the arguments of the
    /// gather page the tile is shown on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route_args: Option<bool>,
    /// gather_query: whether to leave the title out while the gather has no
    /// rows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hide_title_when_empty: Option<bool>,
    /// search_form: the visible label. "Search" when blank.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search_label: Option<String>,
    /// search_form: the text inside the empty box.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search_placeholder: Option<String>,
    /// language_switcher: the language codes to link to. Empty for every one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub languages: Option<Vec<String>>,
    /// section_menu: the deepest heading level listed, 2 or 3.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section_levels: Option<u32>,
    /// section_menu: the fewest sections a page needs for the menu to show, 1
    /// to 50.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section_min: Option<u32>,
    /// The place in the region: a lower weight comes first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weight: Option<i32>,
    /// Whether the tile is shown. false hides it and keeps it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active: Option<bool>,
    /// "" for everyone, anonymous for signed out visitors only, or
    /// authenticated for signed in users only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audience: Option<String>,
    /// Show only on a page of an item of one of these content types, by
    /// machine name. Empty for every page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_types: Option<Vec<String>>,
}

impl TileFields {
    /// The type settings given, each with the type it belongs to.
    fn type_settings(&self) -> impl Iterator<Item = (&'static str, &'static str)> {
        [
            ("body", CUSTOM_HTML, self.body.is_some()),
            ("format", CUSTOM_HTML, self.format.is_some()),
            ("menu_name", "menu", self.menu_name.is_some()),
            ("menu_display", "menu", self.menu_display.is_some()),
            ("query_id", "gather_query", self.query_id.is_some()),
            ("items", "gather_query", self.items.is_some()),
            ("route_args", "gather_query", self.route_args.is_some()),
            (
                "hide_title_when_empty",
                "gather_query",
                self.hide_title_when_empty.is_some(),
            ),
            ("search_label", "search_form", self.search_label.is_some()),
            (
                "search_placeholder",
                "search_form",
                self.search_placeholder.is_some(),
            ),
            ("languages", "language_switcher", self.languages.is_some()),
            (
                "section_levels",
                "section_menu",
                self.section_levels.is_some(),
            ),
            ("section_min", "section_menu", self.section_min.is_some()),
        ]
        .into_iter()
        .filter(|(_, _, given)| *given)
        .map(|(field, tile_type, _)| (field, tile_type))
    }
}

/// Something wrong with a change: the field it is about, and what to tell the
/// person.
#[derive(Debug, Clone)]
pub struct Problem {
    /// The field's name, in [`TileFields`] and on the form.
    pub field: &'static str,
    /// What is wrong with it.
    pub message: UiMessage,
}

/// Why a tile was not saved.
#[derive(Debug)]
pub enum SaveError {
    /// Values were refused; nothing is stored.
    Invalid(Vec<Problem>),
    /// There is no such tile here.
    NotFound,
    /// Somebody else kept changing the tile.
    Busy,
    /// The database failed.
    Failed(anyhow::Error),
}

impl From<anyhow::Error> for SaveError {
    fn from(error: anyhow::Error) -> Self {
        Self::Failed(error)
    }
}

// ---------------------------------------------------------------------------
// What is on offer
// ---------------------------------------------------------------------------

/// Whether `user` may put a tile's text in `format` here. Off a site's own
/// host whoever may change a tile may use every format there is.
fn may_use_format(user: &UserContext, format: &str) -> bool {
    text_format::get(format).is_some()
        && (site().is_none()
            || text_format::permission_for(format).is_none_or(|permission| user.can(&permission)))
}

/// Whether `tile` is one whose text format `user` may not use here: its body,
/// format and type are then not theirs to change.
pub fn text_is_kept(user: &UserContext, tile: &Tile) -> bool {
    site().is_some()
        && tile.tile_type == CUSTOM_HTML
        && !may_use_format(user, text(&tile.config, "format", DEFAULT_FORMAT))
}

/// The text formats `user` may choose here, by machine name and label.
pub fn formats(user: &UserContext) -> Vec<(String, String)> {
    text_format::all()
        .iter()
        .filter(|format| may_use_format(user, &format.format))
        .map(|format| (format.format.clone(), format.name.clone()))
        .collect()
}

/// The gathers that can run here, by id and label, in label order.
pub fn gathers(state: &AppState) -> Vec<(String, String)> {
    let mut gathers: Vec<(String, String)> = state
        .gather()
        .list_queries()
        .into_iter()
        .map(|query| (query.query_id, query.label))
        .collect();
    gathers.sort_by(|a, b| (a.1.to_lowercase(), &a.0).cmp(&(b.1.to_lowercase(), &b.0)));
    gathers
}

/// The menus there are here, by name.
///
/// # Errors
///
/// When they cannot be read.
pub async fn menus(state: &AppState) -> Result<Vec<String>> {
    let mut menus: Vec<String> = crate::models::Menu::list(state.db())
        .await?
        .into_iter()
        .map(|menu| menu.name)
        .collect();
    menus.sort();
    Ok(menus)
}

/// The content types there are here, by machine name and label.
pub fn content_types(state: &AppState) -> Vec<(String, String)> {
    let mut types: Vec<(String, String)> = state
        .content_types()
        .list()
        .into_iter()
        .map(|def| (def.machine_name, def.label))
        .collect();
    types.sort_by(|a, b| (a.1.to_lowercase(), &a.0).cmp(&(b.1.to_lowercase(), &b.0)));
    types
}

/// The tile types that can be chosen here, by name and English label: chat
/// only while visitor chat is allowed and, on a hosted site, has a provider.
pub async fn tile_types(state: &AppState) -> Vec<(&'static str, &'static str)> {
    let chat = state
        .ai_providers()
        .ai_offered(AiFeature::VisitorChat)
        .await;
    TILE_TYPES
        .into_iter()
        .filter(|(name, _)| chat || *name != CHAT)
        .collect()
}

/// The tenant whose theme and tiles a request here is about.
pub fn tenant_here() -> Uuid {
    crate::tenant_scope::write_tenant()
}

// ---------------------------------------------------------------------------
// The check
// ---------------------------------------------------------------------------

/// The string `key` of `config`, or `default`.
fn text<'a>(config: &'a Value, key: &str, default: &'a str) -> &'a str {
    config.get(key).and_then(Value::as_str).unwrap_or(default)
}

/// `body` with the line ends a browser may change, and the one line break it
/// drops at the start of a text area, made alike.
fn line_ends(body: &str) -> String {
    body.replace("\r\n", "\n").replace('\r', "\n")
}

fn same_body(a: &str, b: &str) -> bool {
    let plain = |body: &str| {
        let body = line_ends(body);
        body.strip_prefix('\n').map(str::to_string).unwrap_or(body)
    };
    plain(a) == plain(b)
}

/// The `item_types` rule of `visibility`, as a list.
pub fn item_types_of(visibility: &Value) -> Vec<String> {
    visibility
        .get("item_types")
        .and_then(Value::as_array)
        .map(|types| {
            types
                .iter()
                .filter_map(|name| name.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// Whether two lists of ticked boxes choose the same: a form sends them in the
/// order it shows them, which is not the order they were stored in.
fn same_choice(a: &[String], b: &[String]) -> bool {
    a.iter().all(|one| b.contains(one)) && b.iter().all(|one| a.contains(one))
}

/// A checked change: each part that differs from what is stored.
struct Checked {
    label: Option<String>,
    region: Option<String>,
    tile_type: Option<String>,
    config: Option<Value>,
    visibility: Option<Value>,
}

/// The problems found so far, and what they are found in.
struct Check<'a> {
    state: &'a AppState,
    user: &'a UserContext,
    before: Option<&'a Tile>,
    problems: Vec<Problem>,
}

impl Check<'_> {
    fn refuse(&mut self, field: &'static str, message: impl Into<UiMessage>) {
        self.problems.push(Problem {
            field,
            message: message.into(),
        });
    }

    /// The label, region and type.
    async fn placement(&mut self, fields: &TileFields) -> Checked {
        let before = self.before;
        let changed = |given: &Option<String>, stored: fn(&Tile) -> &str| {
            given
                .clone()
                .filter(|given| before.is_none_or(|tile| stored(tile) != given))
        };
        let label =
            changed(&fields.label, |tile| &tile.label).map(|label| label.trim().to_string());
        if label.as_deref().map_or(before.is_none(), str::is_empty) {
            self.refuse("label", UiMessage::new("Label is required."));
        } else if label
            .as_ref()
            .is_some_and(|l| l.chars().count() > LABEL_MAX)
        {
            self.refuse(
                "label",
                UiMessage::new("A label is at most {max} characters.")
                    .arg("max", LABEL_MAX.to_string()),
            );
        }
        let region = changed(&fields.region, |tile| &tile.region);
        if region.is_some() || before.is_none() {
            let wanted = region.as_deref().unwrap_or_default();
            let regions = self.state.theme().front_regions(tenant_here());
            if !regions.iter().any(|region| region.name == wanted) {
                self.refuse(
                    "region",
                    UiMessage::new("Choose one of the regions offered."),
                );
            }
        }
        let tile_type = changed(&fields.tile_type, |tile| &tile.tile_type);
        if tile_type.is_some() || before.is_none() {
            let wanted = tile_type.as_deref().unwrap_or_default();
            if !tile_types(self.state)
                .await
                .iter()
                .any(|(t, _)| *t == wanted)
            {
                self.refuse(
                    "tile_type",
                    UiMessage::new("Choose one of the types offered."),
                );
            }
        }
        Checked {
            label,
            region,
            tile_type,
            config: None,
            visibility: None,
        }
    }

    /// The settings of a tile of type `kind`: what is stored with the change
    /// laid over it, or, `fresh`, a config of its own.
    async fn config(&mut self, fields: &TileFields, kind: &str, fresh: bool) -> Result<Value> {
        for (field, belongs_to) in fields.type_settings() {
            if belongs_to != kind {
                self.refuse(
                    field,
                    UiMessage::new("Only a tile of the type {type} has this setting.")
                        .arg("type", belongs_to),
                );
            }
        }
        let stored = match self.before {
            Some(tile) if !fresh => tile.config.clone(),
            _ => json!({}),
        };
        let mut config: Map<String, Value> = stored.as_object().cloned().unwrap_or_default();
        match kind {
            CUSTOM_HTML => self.custom_html(fields, &stored, &mut config, fresh),
            "menu" => self.menu(fields, &stored, &mut config, fresh).await?,
            "gather_query" => self.gather_query(fields, &stored, &mut config, fresh),
            "search_form" => {
                for (key, given) in [
                    ("label", &fields.search_label),
                    ("placeholder", &fields.search_placeholder),
                ] {
                    let wanted = given.as_deref().unwrap_or(text(&stored, key, ""));
                    if fresh || wanted != text(&stored, key, "") {
                        config.insert(key.to_string(), json!(wanted));
                    }
                }
            }
            "section_menu" => self.section_menu(fields, &stored, &mut config, fresh),
            "language_switcher" => self.language_switcher(fields, &stored, &mut config, fresh),
            _ => {}
        }
        self.title_heading(fields, &mut config);
        Ok(Value::Object(config))
    }

    /// The level of the title's heading. It is no type's own setting, so a
    /// tile that changes its type keeps it. Written only when it is not the
    /// default, so a tile saved without it keeps the config it always had.
    fn title_heading(&mut self, fields: &TileFields, config: &mut Map<String, Value>) {
        const KEY: &str = "title_heading";
        let stored = self.before.and_then(|tile| tile.config.get(KEY));
        let level = |value: &str| tile_title_heading(&json!({ KEY: value }));
        let unchanged = |wanted: &str| {
            stored.map_or(level(wanted) == level(""), |stored| {
                stored.as_str() == Some(wanted)
            })
        };
        match fields.title_heading.as_deref() {
            Some(wanted) if !unchanged(wanted) => {
                if let Err(message) = level(wanted) {
                    self.refuse("title_heading", UiMessage::new(message));
                }
                if level(wanted) == level("") {
                    config.remove(KEY);
                } else {
                    config.insert(KEY.to_string(), json!(wanted));
                }
            }
            _ => {
                if let Some(stored) = stored {
                    config.insert(KEY.to_string(), stored.clone());
                }
            }
        }
    }

    fn custom_html(
        &mut self,
        fields: &TileFields,
        stored: &Value,
        config: &mut Map<String, Value>,
        fresh: bool,
    ) {
        let kept = !fresh
            && self
                .before
                .is_some_and(|tile| text_is_kept(self.user, tile));
        let body = text(stored, "body", "");
        let wanted = fields.body.as_deref().unwrap_or(body);
        if fresh || !same_body(wanted, body) {
            if kept {
                self.refuse("body", UiMessage::new(FORMAT_KEPT_ERROR));
            }
            config.insert("body".to_string(), json!(line_ends(wanted)));
        }
        let format = text(stored, "format", DEFAULT_FORMAT);
        let wanted = fields.format.as_deref().unwrap_or(format);
        if fresh || wanted != format {
            if kept {
                self.refuse("format", UiMessage::new(FORMAT_KEPT_ERROR));
            } else if !may_use_format(self.user, wanted) {
                self.refuse(
                    "format",
                    UiMessage::new("Choose one of the text formats offered."),
                );
            }
            config.insert("format".to_string(), json!(wanted));
        }
    }

    async fn menu(
        &mut self,
        fields: &TileFields,
        stored: &Value,
        config: &mut Map<String, Value>,
        fresh: bool,
    ) -> Result<()> {
        let menu = text(stored, "menu_name", DEFAULT_MENU);
        let wanted = fields.menu_name.as_deref().unwrap_or(menu);
        if fresh || wanted != menu {
            if site().is_some() && !menus(self.state).await?.iter().any(|menu| menu == wanted) {
                self.refuse(
                    "menu_name",
                    UiMessage::new("Choose one of the menus offered."),
                );
            }
            config.insert("menu_name".to_string(), json!(wanted));
        }
        let display = text(stored, "display", "");
        let wanted = fields.menu_display.as_deref().unwrap_or(display);
        if wanted != display {
            if wanted.is_empty() {
                config.remove("display");
            } else {
                if !DOCS_DISPLAYS.contains(&wanted)
                    && !crate::services::standard_menus::is_display(wanted)
                {
                    self.refuse(
                        "menu_display",
                        UiMessage::new("Choose one of the displays offered."),
                    );
                }
                config.insert("display".to_string(), json!(wanted));
            }
        }
        Ok(())
    }

    fn gather_query(
        &mut self,
        fields: &TileFields,
        stored: &Value,
        config: &mut Map<String, Value>,
        fresh: bool,
    ) {
        let query_id = text(stored, "query_id", "");
        let wanted = fields.query_id.as_deref().unwrap_or(query_id);
        if fresh || wanted != query_id {
            if wanted.is_empty()
                || (site().is_some() && self.state.gather().get_query(wanted).is_none())
            {
                self.refuse(
                    "query_id",
                    UiMessage::new("Choose one of the gathers offered."),
                );
            }
            config.insert("query_id".to_string(), json!(wanted));
        }
        let items = gather_tile_items(stored).unwrap_or(GATHER_TILE_DEFAULT_ITEMS);
        let wanted = fields.items.unwrap_or(items);
        if fresh || wanted != items {
            config.insert("items".to_string(), json!(wanted));
            if let Err(message) = gather_tile_items(&json!({ "items": wanted })) {
                self.refuse("items", UiMessage::new(message));
            }
        }
        // Written only when set, so a tile saved without them keeps the
        // config it always had.
        for (key, wanted, stored) in [
            (
                "route_args",
                fields.route_args,
                gather_tile_route_args(stored),
            ),
            (
                "hide_title_when_empty",
                fields.hide_title_when_empty,
                gather_tile_hides_title(stored),
            ),
        ] {
            match wanted {
                Some(true) if !stored => {
                    config.insert(key.to_string(), json!(true));
                }
                Some(false) if stored => {
                    config.remove(key);
                }
                _ => {}
            }
        }
    }

    fn section_menu(
        &mut self,
        fields: &TileFields,
        stored: &Value,
        config: &mut Map<String, Value>,
        fresh: bool,
    ) {
        let settings = section_menu_settings(stored).unwrap_or_default();
        let level = u32::from(settings.max_level);
        let wanted = fields.section_levels.unwrap_or(level);
        if fresh || wanted != level {
            if !matches!(wanted, 2 | 3) {
                self.refuse("section_levels", UiMessage::new(SECTION_MENU_LEVEL_ERROR));
            }
            config.insert("max_level".to_string(), json!(wanted));
        }
        let wanted = fields.section_min.unwrap_or(settings.min_sections);
        if fresh || wanted != settings.min_sections {
            if let Err(message) = section_menu_settings(&json!({ "min_sections": wanted })) {
                self.refuse("section_min", UiMessage::new(message));
            }
            config.insert("min_sections".to_string(), json!(wanted));
        }
    }

    fn language_switcher(
        &mut self,
        fields: &TileFields,
        stored: &Value,
        config: &mut Map<String, Value>,
        fresh: bool,
    ) {
        let chosen = switcher_languages(stored).unwrap_or_default();
        let wanted = fields.languages.as_ref().unwrap_or(&chosen);
        // Written even when none is chosen: every language is a choice too,
        // which a config that sets a site's languages for its owner
        // (trovato.rs's setup.sh) then leaves alone.
        if !fresh
            && same_choice(wanted, &chosen)
            && (fields.languages.is_none() || !chosen.is_empty())
        {
            return;
        }
        let known = self.state.known_languages();
        let offered = |code: &String| {
            chosen.contains(code)
                || (code != NO_LANGUAGE
                    && validate_language_id(code).is_ok()
                    && known.iter().any(|known| known == code))
        };
        if !wanted.iter().all(offered) {
            self.refuse("languages", UiMessage::new(LANGUAGES_ERROR));
        }
        config.insert("languages".to_string(), json!(wanted));
    }

    /// The visibility rules: `stored` with the audience and content types of
    /// the change.
    fn visibility(&mut self, fields: &TileFields, stored: &Value) -> Value {
        let mut rules = stored.as_object().cloned().unwrap_or_default();
        let audience = text(stored, "audience", "");
        let wanted = fields.audience.as_deref().unwrap_or(audience);
        if wanted != audience {
            if wanted.is_empty() {
                rules.remove("audience");
            } else {
                if !AUDIENCE_VALUES.contains(&wanted) {
                    self.refuse("audience", UiMessage::new(AUDIENCE_ERROR));
                }
                rules.insert("audience".to_string(), json!(wanted));
            }
        }
        let types = item_types_of(stored);
        let wanted = fields.item_types.as_ref().unwrap_or(&types);
        if !same_choice(wanted, &types) {
            let new = || wanted.iter().filter(|name| !types.contains(name));
            if !new().all(|name| is_valid_machine_name(name)) {
                self.refuse("item_types", UiMessage::new(ITEM_TYPES_ERROR));
            } else if site().is_some() {
                let offered = content_types(self.state);
                if !new().all(|name| offered.iter().any(|(offered, _)| offered == name)) {
                    self.refuse(
                        "item_types",
                        UiMessage::new("Choose from the content types offered."),
                    );
                }
            }
            if wanted.is_empty() {
                rules.remove("item_types");
            } else {
                rules.insert("item_types".to_string(), json!(wanted));
            }
        }
        Value::Object(rules)
    }

    /// Everything about `fields` but a new tile's machine name.
    async fn all(&mut self, fields: &TileFields) -> Result<Checked> {
        let mut checked = self.placement(fields).await;
        let kind = checked
            .tile_type
            .as_deref()
            .or(self.before.map(|tile| tile.tile_type.as_str()))
            .unwrap_or_default()
            .to_string();
        let fresh = checked.tile_type.is_some() || self.before.is_none();
        if fresh
            && self
                .before
                .is_some_and(|tile| text_is_kept(self.user, tile))
        {
            self.refuse("tile_type", UiMessage::new(FORMAT_KEPT_ERROR));
        } else if TILE_TYPES.iter().any(|(known, _)| *known == kind) || !fresh {
            let config = self.config(fields, &kind, fresh).await?;
            if self.before.is_none_or(|tile| tile.config != config) {
                checked.config = Some(config);
            }
        }
        let empty = json!({});
        let stored = self.before.map_or(&empty, |tile| &tile.visibility);
        let visibility = self.visibility(fields, stored);
        if self.before.is_none_or(|tile| tile.visibility != visibility) {
            checked.visibility = Some(visibility);
        }
        Ok(checked)
    }
}

/// The refusal of a machine name another tile here has.
fn name_taken(name: &str) -> Problem {
    Problem {
        field: "machine_name",
        message: UiMessage::new("A tile with the machine name '{name}' already exists.")
            .arg("name", name),
    }
}

/// Everything wrong with adding a tile `machine_name` with `fields`, and what
/// it would be stored as.
async fn check_new(
    state: &AppState,
    user: &UserContext,
    machine_name: &str,
    fields: &TileFields,
) -> Result<(Checked, Vec<Problem>)> {
    let mut check = Check {
        state,
        user,
        before: None,
        problems: Vec::new(),
    };
    if !is_valid_machine_name(machine_name) {
        check.refuse(
            "machine_name",
            UiMessage::new(
                "Invalid machine name. Use only lowercase letters, numbers, and underscores.",
            ),
        );
    } else if machine_name.len() > MACHINE_NAME_MAX {
        check.refuse(
            "machine_name",
            UiMessage::new("A machine name is at most {max} characters.")
                .arg("max", MACHINE_NAME_MAX.to_string()),
        );
    } else if Tile::name_is_taken(state.db(), machine_name).await? {
        check.problems.push(name_taken(machine_name));
    }
    // The bound of every placement (`services::tile_placement`).
    if Tile::count_here(state.db()).await? >= MAX_PER_THEME {
        check.refuse(
            "machine_name",
            UiMessage::new("A site may have at most {max} placements for one theme.")
                .arg("max", MAX_PER_THEME.to_string()),
        );
    }
    let checked = check.all(fields).await?;
    Ok((checked, check.problems))
}

/// Everything wrong with adding a tile `machine_name` with `fields` here, each
/// at its own field.
///
/// # Errors
///
/// When what is on offer cannot be read.
pub async fn create_problems(
    state: &AppState,
    user: &UserContext,
    machine_name: &str,
    fields: &TileFields,
) -> Result<Vec<Problem>> {
    Ok(check_new(state, user, machine_name, fields).await?.1)
}

/// Everything wrong with changing `tile`, a tile of here, by `fields`, each at
/// its own field.
///
/// # Errors
///
/// When what is on offer cannot be read.
pub async fn update_problems(
    state: &AppState,
    user: &UserContext,
    tile: &Tile,
    fields: &TileFields,
) -> Result<Vec<Problem>> {
    let mut check = Check {
        state,
        user,
        before: Some(tile),
        problems: Vec::new(),
    };
    check.all(fields).await?;
    Ok(check.problems)
}

// ---------------------------------------------------------------------------
// The writes
// ---------------------------------------------------------------------------

/// Run a write with `user` as the account its audit records name, whatever
/// task it runs on.
async fn as_user<F: Future>(user: &UserContext, write: F) -> F::Output {
    AuditActor {
        user_id: Some(user.id),
        ..AuditActor::current()
    }
    .scope(write)
    .await
}

/// Add a tile to where the request is.
///
/// # Errors
///
/// [`SaveError::Invalid`] when a value is refused, a machine name another tile
/// here has among them. Nothing is stored then.
pub async fn create(
    state: &AppState,
    user: &UserContext,
    machine_name: &str,
    fields: &TileFields,
) -> Result<Tile, SaveError> {
    let (checked, problems) = check_new(state, user, machine_name, fields).await?;
    if !problems.is_empty() {
        return Err(SaveError::Invalid(problems));
    }
    let input = CreateTile {
        machine_name: machine_name.to_string(),
        label: checked.label.unwrap_or_default(),
        region: checked.region,
        tile_type: checked.tile_type,
        config: checked.config,
        visibility: checked.visibility,
        weight: fields.weight,
        status: Some(i32::from(fields.active.unwrap_or(true))),
        plugin: None,
        stage_id: None,
    };
    if let Some(tile) = as_user(user, state.tiles().create_named(input)).await? {
        return Ok(tile);
    }
    // The name, or the last place, was taken between the check and the write.
    let (_, mut problems) = check_new(state, user, machine_name, fields).await?;
    if problems.is_empty() {
        problems.push(name_taken(machine_name));
    }
    Err(SaveError::Invalid(problems))
}

/// How often [`update`] starts again when the tile changed under it.
const UPDATE_ATTEMPTS: usize = 3;

/// Change the tile `id` of where the request is.
///
/// The settings are laid over the stored ones, so the write asks that those
/// are still what was read and starts again when they are not: of two changes
/// at once to different settings, neither is lost.
///
/// # Errors
///
/// [`SaveError::Invalid`] when a value is refused and
/// [`SaveError::NotFound`] when there is no such tile here. Nothing is stored
/// then.
pub async fn update(
    state: &AppState,
    user: &UserContext,
    id: Uuid,
    fields: &TileFields,
) -> Result<Tile, SaveError> {
    for _ in 0..UPDATE_ATTEMPTS {
        let Some(tile) = Tile::find_by_id(state.db(), id).await? else {
            return Err(SaveError::NotFound);
        };
        let mut check = Check {
            state,
            user,
            before: Some(&tile),
            problems: Vec::new(),
        };
        let checked = check.all(fields).await?;
        if !check.problems.is_empty() {
            return Err(SaveError::Invalid(check.problems));
        }
        let input = UpdateTile {
            label: checked.label,
            region: checked.region,
            tile_type: checked.tile_type,
            config: checked.config,
            visibility: checked.visibility,
            weight: fields.weight,
            status: fields
                .active
                .filter(|active| *active != (tile.status == 1))
                .map(i32::from),
            plugin: None,
            stage_id: None,
        };
        if let Some(tile) = as_user(user, state.tiles().update_from(&tile, input)).await? {
            return Ok(tile);
        }
    }
    Err(SaveError::Busy)
}

/// Delete the tile `id` of where the request is; `false` when there is none.
///
/// # Errors
///
/// When the database fails.
pub async fn delete(state: &AppState, user: &UserContext, id: Uuid) -> Result<bool> {
    as_user(user, state.tiles().delete(id)).await
}
