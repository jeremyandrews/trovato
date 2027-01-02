//! The media library: every media item of the site, published or not, as a
//! table or a grid (BG15 part 7).
//!
//! One list with two addresses, `/admin/content/media` in the admin pages and
//! `/media` in the site's theme, both for `access media overview`. The rows and
//! their order come from [`crate::content::media_library`]; this module reads
//! what a page shows of each row by primary key, and draws it.
//!
//! The address says everything but the display: `type`, `sort`, and `after` or
//! `before`, the row a page starts after or ends before. `display` is a choice
//! that is remembered for the user, in both places, so no link carries it on.

use std::collections::HashMap;

use axum::{
    Router,
    extract::{Query, State},
    http::{StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::get,
};
use serde::Serialize;
use tower_sessions::Session;
use uuid::Uuid;

use super::admin_list::{ListState, StateView};
use super::admin_nav::{AdminText, Preferences};
use super::helpers::{
    inject_site_context_for, merge_page_assets, render_admin_template, render_server_error,
    require_permission, user_context_for,
};
use crate::access::media::ACCESS_MEDIA_OVERVIEW;
use crate::content::file_refs::file_field_values;
use crate::content::media::{self, MediaTypeSettings, SourceField};
use crate::content::media_library::{Cursor, Filters, LibraryPage, LibrarySort, Turn, page};
use crate::file::FileInfo;
use crate::form::{Form, FormElement};
use crate::models::Item;
use crate::state::AppState;
use crate::tap::UserContext;

/// The library in the admin pages.
const ADMIN_PATH: &str = "/admin/content/media";
/// The library in the site's theme.
const FRONT_PATH: &str = "/media";
/// The name of the filter form's submit button.
const FILTER_SUBMIT: &str = "op";
/// The image style a grid pictures images in.
const THUMBNAIL: &str = "thumbnail";

/// Mount the media library's routes.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/admin/content/media", get(admin_library))
        .route("/media", get(front_library))
        .route("/admin/media", get(old_library))
}

/// GET /admin/content/media
async fn admin_library(
    State(state): State<AppState>,
    session: Session,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    library(&state, &session, &params, Shell::Admin).await
}

/// GET /media
async fn front_library(
    State(state): State<AppState>,
    session: Session,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    library(&state, &session, &params, Shell::Front).await
}

/// GET /admin/media, the library's address before it listed media items: moved
/// for good, with what the address asked for where it still means something.
async fn old_library(Query(params): Query<HashMap<String, String>>) -> Response {
    moved_to(Asked::of_old(&params).address(ADMIN_PATH, &[]))
}

/// A permanent redirect to `address`.
fn moved_to(address: String) -> Response {
    (StatusCode::MOVED_PERMANENTLY, [(header::LOCATION, address)]).into_response()
}

/// The pages the library is drawn in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shell {
    Admin,
    Front,
}

/// How the library shows its rows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Display {
    #[default]
    Grid,
    Table,
}

impl Display {
    const fn word(self) -> &'static str {
        match self {
            Display::Grid => "grid",
            Display::Table => "table",
        }
    }

    fn of_word(word: &str) -> Option<Self> {
        [Display::Grid, Display::Table]
            .into_iter()
            .find(|display| display.word() == word)
    }
}

/// What an address asks of the library, but for the page.
#[derive(Debug, Clone, Default)]
struct Asked<'a> {
    /// One type of media.
    item_type: Option<&'a str>,
    sort: LibrarySort,
    display: Option<Display>,
    /// Published (1) or unpublished (0).
    status: Option<i16>,
    /// One language, by its code.
    language: Option<&'a str>,
    /// Another author, by the account's name.
    author: Option<&'a str>,
    /// The viewer's own media.
    mine: bool,
    /// Images with no alternative text that are not marked decorative.
    missing_alt: bool,
    /// Words of the name, alternative text, caption or file name.
    words: Option<&'a str>,
}

/// The longest text filter the library reads; anything longer is no filter.
const MAX_FILTER_TEXT: usize = 200;

impl<'a> Asked<'a> {
    fn of(params: &'a HashMap<String, String>) -> Self {
        let word = |name: &str| params.get(name).map(|value| value.trim());
        let text = |name: &str| {
            word(name).filter(|t| !t.is_empty() && t.chars().count() <= MAX_FILTER_TEXT)
        };
        Self {
            // `all` is how older addresses say no type.
            item_type: word("type").filter(|t| !t.is_empty() && *t != "all"),
            sort: word("sort")
                .and_then(LibrarySort::of_word)
                .unwrap_or_default(),
            display: word("display").and_then(Display::of_word),
            status: word("status").and_then(|s| match s {
                "0" => Some(0),
                "1" => Some(1),
                _ => None,
            }),
            // A language code: letters, digits and dashes.
            language: word("language").filter(|code| {
                !code.is_empty()
                    && code.len() <= 12
                    && code
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            }),
            author: text("author"),
            mine: word("mine") == Some("1"),
            // The checkbox sends `1`; an address writes `missing`.
            missing_alt: matches!(word("alt"), Some("missing" | "1")),
            words: text("q"),
        }
    }

    /// Only what an address of the old file library still means: its type,
    /// sort and display.
    fn of_old(params: &'a HashMap<String, String>) -> Self {
        let asked = Self::of(params);
        Self {
            item_type: asked.item_type,
            sort: asked.sort,
            display: asked.display,
            ..Self::default()
        }
    }

    /// Whether any filter is asked for.
    fn filtered(&self) -> bool {
        self.item_type.is_some()
            || self.status.is_some()
            || self.language.is_some()
            || self.author.is_some()
            || self.mine
            || self.missing_alt
            || self.words.is_some()
    }

    /// `path` asking for the same filters, sort and display, and for `more`.
    fn address(&self, path: &str, more: &[(&str, &str)]) -> String {
        let mut query = url::form_urlencoded::Serializer::new(String::new());
        if let Some(item_type) = self.item_type {
            query.append_pair("type", item_type);
        }
        if self.sort != LibrarySort::default() {
            query.append_pair("sort", self.sort.word());
        }
        if let Some(display) = self.display {
            query.append_pair("display", display.word());
        }
        if let Some(status) = self.status {
            query.append_pair("status", if status == 0 { "0" } else { "1" });
        }
        if let Some(language) = self.language {
            query.append_pair("language", language);
        }
        if let Some(author) = self.author {
            query.append_pair("author", author);
        }
        if self.mine {
            query.append_pair("mine", "1");
        }
        if self.missing_alt {
            query.append_pair("alt", "missing");
        }
        if let Some(words) = self.words {
            query.append_pair("q", words);
        }
        for (name, value) in more {
            query.append_pair(name, value);
        }
        let query = query.finish();
        if query.is_empty() {
            path.to_string()
        } else {
            format!("{path}?{query}")
        }
    }
}

/// What the `library` macro of `macros/media.html` draws.
#[derive(Debug, Serialize)]
struct Library {
    rows: Vec<Row>,
    display: Display,
    /// The sort's word, and the address of each sort by its word.
    sort: &'static str,
    sorts: HashMap<&'static str, String>,
    /// The address of each display by its word.
    displays: HashMap<&'static str, String>,
    /// The pages beside this one; empty when there is none.
    previous_url: String,
    next_url: String,
    /// Whether a filter is asked for, and the address that asks for none.
    filtered: bool,
    /// Whether `next_url` continues a search that met its bound with fewer
    /// than a page of matches ("continue searching").
    searching: bool,
    clear_url: String,
    /// Whether this is an admin page, which writes times its own way.
    in_admin: bool,
    /// The add chooser, for a viewer who may create media, in the admin.
    #[serde(skip_serializing_if = "Option::is_none")]
    add_url: Option<String>,
    /// The bulk delete form the table's row boxes join, for a viewer who may
    /// delete media, in the admin's table.
    #[serde(skip_serializing_if = "Option::is_none")]
    bulk_form: Option<String>,
    /// The form id the row boxes name.
    bulk_form_id: &'static str,
    /// Whether the table shows each row's count of uses: for `administer
    /// media` alone.
    show_uses: bool,
}

/// One media item as the page shows it.
#[derive(Debug, Serialize)]
struct Row {
    id: Uuid,
    title: String,
    /// Where it is edited, for a viewer who may.
    #[serde(skip_serializing_if = "Option::is_none")]
    edit: Option<String>,
    /// Where its translations are, for a viewer who may edit it, on a site
    /// that translates.
    #[serde(skip_serializing_if = "Option::is_none")]
    translations: Option<String>,
    /// The type's label, which is site data.
    type_label: String,
    /// The type's source, which picks the icon.
    source: String,
    /// The author's name; absent when the account is gone.
    #[serde(skip_serializing_if = "Option::is_none")]
    author: Option<String>,
    state: StateView,
    changed: i64,
    /// The picture to show, for an image.
    #[serde(skip_serializing_if = "Option::is_none")]
    picture: Option<String>,
    /// What it says the picture shows: absent when nobody has said, empty when
    /// it is marked decorative. A template tells the two apart, so the first is
    /// left out rather than null, which Tera cannot test for.
    #[serde(skip_serializing_if = "Option::is_none")]
    alt: Option<String>,
    /// Whether the viewer may read its alternative text.
    alt_shown: bool,
    /// How many uses it has, when the page shows them (`media_uses`).
    uses: i64,
}

/// The library in `shell`.
async fn library(
    state: &AppState,
    session: &Session,
    params: &HashMap<String, String>,
    shell: Shell,
) -> Response {
    let user = match require_permission(state, session, ACCESS_MEDIA_OVERVIEW).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    // An admin address never carries a language; one of the site does.
    let path = match shell {
        Shell::Admin => ADMIN_PATH.to_string(),
        Shell::Front => format!("{}{FRONT_PATH}", crate::i18n::request_language_prefix()),
    };
    let mut asked = Asked::of(params);
    // The library had numbered pages; it has none now.
    if params.contains_key("page") {
        return moved_to(asked.address(&path, &[]));
    }

    let preferences = Preferences::load(state.db(), user.id).await;
    let remembered = preferences
        .media_display
        .as_deref()
        .and_then(Display::of_word)
        .unwrap_or_default();
    // Taken out of `asked`, so the page's links do not carry it.
    let display = match asked.display.take() {
        Some(chosen) if chosen != remembered => {
            let change = serde_json::json!({ "media_display": chosen.word() });
            if let Err(e) = Preferences::merge(state.db(), user.id, change).await {
                // The page still shows what was asked for.
                tracing::warn!(error = %format!("{e:#}"), "failed to remember the media display");
            }
            chosen
        }
        _ => remembered,
    };

    let types = state.content_types().media_types();
    let place = |name: &str| {
        params
            .get(name)
            .and_then(|token| Cursor::parse(asked.sort, token))
    };
    let turn = match (place("after"), place("before")) {
        (Some(cursor), _) => Turn::After(cursor),
        (None, Some(cursor)) => Turn::Before(cursor),
        (None, None) => Turn::First,
    };
    // A type that is not one of media has none.
    let known = asked
        .item_type
        .is_none_or(|t| types.iter().any(|(def, _)| def.machine_name == t));
    // Another author is found by name; one nobody has authors nothing. The
    // filters combine, so "mine" with someone else's name is nobody's.
    let author = match asked.author {
        None => asked.mine.then_some(Some(user.id)),
        Some(name) => match crate::models::User::find_by_name(state.db(), name).await {
            Ok(found) => Some(
                found
                    .map(|account| account.id)
                    .filter(|id| !asked.mine || *id == user.id),
            ),
            Err(e) => {
                tracing::error!(error = %format!("{e:#}"), "failed to find a media author");
                return render_server_error("Failed to load media library.");
            }
        },
    };
    let filters = Filters {
        item_type: asked.item_type.map(str::to_string),
        status: asked.status,
        language: asked.language.map(str::to_string),
        author: author.flatten(),
        // The image types: those whose source is an image.
        missing_alt: asked.missing_alt.then(|| {
            types
                .iter()
                .filter(|(_, settings)| settings.as_ref().is_some_and(|s| s.source == "image"))
                .map(|(def, _)| def.machine_name.clone())
                .collect()
        }),
        words: asked.words.map(str::to_string),
    };
    let listed = if known && author != Some(None) {
        page(state.db(), asked.sort, &filters, turn.clone()).await
    } else {
        Ok(LibraryPage::default())
    };
    let listed = match listed {
        Ok(listed) => listed,
        Err(e) => {
            tracing::error!(error = %format!("{e:#}"), "failed to list media");
            return render_server_error("Failed to load media library.");
        }
    };
    let viewer = user_context_for(state, &user).await;
    // The admin's table shows the uses to `administer media`, and takes rows
    // to delete from whoever may delete media (BG15 part 9).
    let admin_table = shell == Shell::Admin && display == Display::Table;
    let show_uses =
        admin_table && (viewer.is_admin() || viewer.can(crate::access::media::ADMINISTER_MEDIA));
    let rows = match rows_of(
        state,
        &viewer,
        &types,
        &listed.ids,
        display,
        show_uses,
        asked.missing_alt,
    )
    .await
    {
        Ok(rows) => rows,
        Err(e) => {
            tracing::error!(error = %format!("{e:#}"), "failed to read a page of media");
            return render_server_error("Failed to load media library.");
        }
    };

    // The names the author field offers: those that start with what was
    // typed, else the authors the page names.
    let mut suggested: Vec<String> = match asked.author {
        Some(typed) => authors_starting(state, typed).await,
        None => Vec::new(),
    };
    for row in &rows {
        if let Some(name) = &row.author
            && !suggested.contains(name)
        {
            suggested.push(name.clone());
        }
    }

    let mut context = tera::Context::new();
    let form = filter_form(state, session, &viewer, &path, &asked, &types, &suggested).await;
    match form {
        Ok(form) => context.insert("filter_form", &form),
        Err(refusal) => return refusal,
    }
    let add_url = (shell == Shell::Admin
        && crate::access::media::may_create_media(&crate::access::ViewerFacts::of(&viewer)))
    .then(|| "/admin/content/media/add".to_string());
    let bulk_form =
        if admin_table && !rows.is_empty() && super::media_admin::may_delete_media(&viewer) {
            let text = AdminText::for_page(state, &viewer, &path).await;
            let form = super::media_admin::bulk_form();
            match super::admin_form::render_in(state, session, &viewer, &text, form, &[]).await {
                Ok(html) => Some(html),
                Err(refusal) => return refusal,
            }
        } else {
            None
        };
    // The sorts start over at the first page.
    let sorts: HashMap<&'static str, String> = LibrarySort::ALL
        .into_iter()
        .map(|sort| {
            let other = Asked {
                sort,
                ..asked.clone()
            };
            (sort.word(), other.address(&path, &[]))
        })
        .collect();
    // The displays keep the page.
    let place = match &turn {
        Turn::First => None,
        Turn::After(cursor) => Some(("after", cursor.token())),
        Turn::Before(cursor) => Some(("before", cursor.token())),
    };
    let place: Vec<(&str, &str)> = place.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let displays: HashMap<&'static str, String> = [Display::Grid, Display::Table]
        .into_iter()
        .map(|display| {
            let other = Asked {
                display: Some(display),
                ..asked.clone()
            };
            (display.word(), other.address(&path, &place))
        })
        .collect();
    let link = |name: &str, cursor: &Option<Cursor>| {
        cursor
            .as_ref()
            .map(|c| asked.address(&path, &[(name, c.token().as_str())]))
            .unwrap_or_default()
    };
    context.insert(
        "library",
        &Library {
            rows,
            display,
            sort: asked.sort.word(),
            sorts,
            displays,
            previous_url: link("before", &listed.previous),
            next_url: link("after", &listed.next),
            filtered: asked.filtered(),
            searching: listed.searching,
            clear_url: path,
            in_admin: shell == Shell::Admin,
            add_url,
            bulk_form,
            bulk_form_id: super::media_admin::BULK_FORM_ID,
            show_uses,
        },
    );

    match shell {
        Shell::Admin => {
            context.insert("path", ADMIN_PATH);
            render_admin_template(state, &viewer, "admin/media-library.html", context).await
        }
        Shell::Front => {
            merge_page_assets(
                state.theme(),
                &mut context,
                &["/static/css/media-library.css".to_string()],
                &[],
                None,
            );
            inject_site_context_for(state, session, &viewer, &mut context, FRONT_PATH).await;
            match state.theme().tera().render("media-library.html", &context) {
                Ok(html) => Html(html).into_response(),
                Err(e) => {
                    tracing::error!(error = ?e, "failed to render the media library");
                    render_server_error("Failed to load media library.")
                }
            }
        }
    }
}

/// The filters, as a GET form that keeps the sort: type, status, language on
/// a site of more than one, author (offered from `suggested`), "mine",
/// missing alternative text and words.
#[allow(clippy::too_many_arguments)] // The page's parts, each read once here.
async fn filter_form(
    state: &AppState,
    session: &Session,
    viewer: &UserContext,
    path: &str,
    asked: &Asked<'_>,
    types: &[(
        trovato_sdk::types::ContentTypeDefinition,
        Option<MediaTypeSettings>,
    )],
    suggested: &[String],
) -> Result<String, Response> {
    let text = AdminText::for_page(state, viewer, path).await;
    let clear = if asked.filtered() {
        format!(
            r#"<a class="filter-clear" href="{}">{}</a>"#,
            tera::escape_html(path),
            text.html("Clear filter", &[])
        )
    } else {
        String::new()
    };
    let options = types
        .iter()
        .map(|(def, _)| (def.machine_name.clone(), def.label.clone()))
        .collect();
    let statuses = vec![
        ("1".to_string(), text.plain("Published", &[])),
        ("0".to_string(), text.plain("Unpublished", &[])),
    ];
    // The names the browser offers as the author is typed.
    let authors: String = suggested
        .iter()
        .map(|name| format!(r#"<option value="{}">"#, tera::escape_html(name)))
        .collect();
    let mut form = Form::new("list-filter")
        .method("get")
        .action(path)
        .attribute("class", "filter-form")
        .attribute("role", "search")
        .attribute("aria-label", text.plain("Filter media", &[]))
        .element(
            "q",
            FormElement::textfield()
                .title("Words")
                .attribute("type", "search")
                .max_length(MAX_FILTER_TEXT)
                .default_value(asked.words.unwrap_or_default())
                .weight(0),
        )
        .element(
            "type",
            FormElement::select(options)
                .data_options()
                .title("Type")
                .placeholder("All files")
                .default_value(asked.item_type.unwrap_or_default())
                .weight(1),
        )
        .element(
            "status",
            FormElement::select(statuses)
                .data_options()
                .title("Status")
                .placeholder("Any status")
                .default_value(match asked.status {
                    Some(0) => "0",
                    Some(_) => "1",
                    None => "",
                })
                .weight(2),
        )
        .element(
            "author",
            FormElement::textfield()
                .title("Author")
                .attribute("list", "media-authors")
                .attribute("autocomplete", "off")
                .max_length(MAX_FILTER_TEXT)
                .default_value(asked.author.unwrap_or_default())
                .suffix(format!(
                    r#"<datalist id="media-authors">{authors}</datalist>"#
                ))
                .weight(4),
        )
        .element(
            "mine",
            FormElement::checkbox()
                .title("Mine")
                .default_value(asked.mine)
                .weight(5),
        )
        .element(
            "alt",
            FormElement::checkbox()
                .title("Missing alt text")
                .default_value(asked.missing_alt)
                .weight(6),
        );
    let languages = state.known_languages();
    if languages.len() > 1 {
        let names: HashMap<String, String> = crate::models::Language::list_all(state.db())
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|language| (language.id, language.label))
            .collect();
        let options = languages
            .iter()
            .map(|code| {
                let label = names.get(code).cloned().unwrap_or_else(|| code.clone());
                (code.clone(), label)
            })
            .collect();
        form = form.element(
            "language",
            FormElement::select(options)
                .data_options()
                .title("Language")
                .placeholder("Any language")
                .default_value(asked.language.unwrap_or_default())
                .weight(3),
        );
    }
    if asked.sort != LibrarySort::default() {
        form = form.element(
            "sort",
            FormElement::hidden()
                .default_value(asked.sort.word())
                .weight(98),
        );
    }
    let form = form.element(
        FILTER_SUBMIT,
        FormElement::submit("Filter")
            .attribute("class", "button--secondary")
            .suffix(clear)
            .weight(99),
    );
    super::admin_form::render_in(state, session, viewer, &text, form, &[]).await
}

/// Up to ten names of the site's accounts that start with `typed`, ignoring
/// case, by name: what the author field offers. None when the read fails.
async fn authors_starting(state: &AppState, typed: &str) -> Vec<String> {
    let mut pattern = String::with_capacity(typed.len() + 1);
    for c in typed.chars() {
        if matches!(c, '\\' | '%' | '_') {
            pattern.push('\\');
        }
        pattern.push(c);
    }
    pattern.push('%');
    sqlx::query_scalar(
        "SELECT name FROM users WHERE tenant_id = $1 AND LOWER(name) LIKE LOWER($2) ESCAPE '\\' \
         ORDER BY LOWER(name) LIMIT 10",
    )
    .bind(crate::tenant_scope::write_tenant())
    .bind(pattern)
    .fetch_all(state.db())
    .await
    .unwrap_or_else(|e| {
        tracing::warn!(error = %e, "failed to offer media authors");
        Vec::new()
    })
}

/// What a page shows of the media items `ids`, in their order, drawn as
/// `display`: the items, then what that display shows of them alone (the
/// files a grid pictures, the authors a table names), each in one statement
/// at most, by primary key. An item deleted since the page was read is left
/// out.
///
/// With `alt_filtered`, the page is of missing alternative text, and a row
/// whose alternative text or decorative mark the viewer may not read is left
/// out too: that it matched would tell what those fields hold.
async fn rows_of(
    state: &AppState,
    viewer: &UserContext,
    types: &[(
        trovato_sdk::types::ContentTypeDefinition,
        Option<MediaTypeSettings>,
    )],
    ids: &[Uuid],
    display: Display,
    show_uses: bool,
    alt_filtered: bool,
) -> anyhow::Result<Vec<Row>> {
    let type_of: HashMap<&str, (&str, Option<&MediaTypeSettings>)> = types
        .iter()
        .map(|(def, settings)| {
            (
                def.machine_name.as_str(),
                (def.label.as_str(), settings.as_ref()),
            )
        })
        .collect();
    let mut found: HashMap<Uuid, Item> = Item::find_by_ids(state.db(), ids)
        .await?
        .into_iter()
        .map(|item| (item.id, item))
        .collect();
    let items: Vec<Item> = ids.iter().filter_map(|id| found.remove(id)).collect();
    let grid = display == Display::Grid;

    // The field of an item's type that holds its file, when it holds one.
    let file_field = |item: &Item| -> Option<&str> {
        let settings = type_of.get(item.item_type.as_str())?.1?;
        (settings.source()?.field == SourceField::File).then_some(settings.source_field.as_str())
    };
    // What a grid shows of each item comes from fields a type may keep from
    // some viewers: its picture from the source field, what the picture
    // shows from the alternative text and the decorative mark. A table shows
    // none of them, but a page of missing alternative text is held to the
    // last two whatever its display.
    let decided = grid || alt_filtered;
    let asked: Vec<(Uuid, String, Vec<String>)> = if decided {
        items
            .iter()
            .map(|item| {
                let mut names: Vec<String> = media::ALT_FIELDS
                    .iter()
                    .chain([&media::DECORATIVE_FIELD])
                    .map(|name| (*name).to_string())
                    .collect();
                names.extend(file_field(item).map(str::to_string));
                (item.id, item.item_type.clone(), names)
            })
            .collect()
    } else {
        Vec::new()
    };
    let access = if decided {
        state
            .items()
            .field_access_decisions_page(viewer, &asked, "view", &Default::default())
            .await
    } else {
        vec![HashMap::new(); items.len()]
    };
    // The file of each item whose source field the viewer may read.
    let file_of: Vec<Option<Uuid>> = items
        .iter()
        .zip(&access)
        .map(|(item, may_read)| {
            let field = file_field(item).filter(|_| grid)?;
            if !may_read.get(field).copied().unwrap_or(false) {
                return None;
            }
            file_field_values(item.fields.get(field)).into_iter().next()
        })
        .collect();
    let file_ids: Vec<Uuid> = file_of.iter().flatten().copied().collect();
    let files: HashMap<Uuid, FileInfo> = state
        .files()
        .find_many(&file_ids)
        .await?
        .into_iter()
        .map(|file| (file.id, file))
        .collect();
    let pictures = Pictures::of(state);
    let author_ids: Vec<Uuid> = if grid {
        Vec::new()
    } else {
        items.iter().map(|item| item.author_id).collect()
    };
    let authors = state.users().find_many(&author_ids).await?;
    // One read of the counts, by their primary key.
    let uses = if show_uses {
        let keys: Vec<String> = items.iter().map(|item| item.id.to_string()).collect();
        crate::aggregate::values(
            state.db(),
            crate::aggregate::MEDIA_USES,
            crate::aggregate::ALL,
            &keys,
        )
        .await?
    } else {
        HashMap::new()
    };

    let translates = super::translation_home::offered(state);
    let mut rows = Vec::with_capacity(items.len());
    for ((item, may_read), file) in items.iter().zip(&access).zip(&file_of) {
        let (label, settings) = type_of
            .get(item.item_type.as_str())
            .copied()
            .unwrap_or((item.item_type.as_str(), None));
        let picture = file.and_then(|id| files.get(&id)).and_then(|file| {
            pictures.of_file(file, || state.files().storage().public_url(&file.uri))
        });
        let alt_readable = media::ALT_FIELDS
            .iter()
            .chain([&media::DECORATIVE_FIELD])
            .all(|name| may_read.get(*name).copied().unwrap_or(false));
        if alt_filtered && !alt_readable {
            continue;
        }
        let alt_shown = grid && alt_readable;
        let edit = state
            .items()
            .check_access(item, "edit", viewer)
            .await?
            .then(|| format!("{ADMIN_PATH}/{}/edit", item.id));
        rows.push(Row {
            id: item.id,
            title: item.title.clone(),
            translations: (edit.is_some() && translates)
                .then(|| super::translation_home::languages_path(item.id)),
            edit,
            type_label: label.to_string(),
            source: settings.map(|s| s.source.clone()).unwrap_or_default(),
            author: authors.get(&item.author_id).map(|user| user.name.clone()),
            state: ListState::of_item(item.status).view(),
            changed: item.changed,
            picture,
            alt: if alt_shown {
                media::alt_in(&item.fields)
            } else {
                None
            },
            alt_shown,
            uses: uses.get(&item.id.to_string()).copied().unwrap_or(0),
        });
    }
    Ok(rows)
}

/// Where a page's pictures are: the thumbnail image style's derivatives when
/// image styles are on and the style is there to make them, else the files
/// themselves. Decided once for the page.
struct Pictures {
    /// The thumbnail style's address segment, at its current version.
    thumbnail: Option<String>,
}

impl Pictures {
    fn of(state: &AppState) -> Self {
        let styled = state.is_plugin_enabled(crate::plugin::names::IMAGE_STYLES)
            && state.image_styles().is_some();
        Self::with(
            styled
                .then(|| crate::services::image_style::resolve(THUMBNAIL))
                .flatten(),
        )
    }

    /// The pictures when the thumbnail style resolves to `thumbnail`. A style
    /// that is gone (deleted, or not loaded yet) makes nothing, and its
    /// address would answer 404: the files themselves are shown.
    fn with(thumbnail: Option<crate::services::image_style::Resolved>) -> Self {
        Self {
            thumbnail: thumbnail.map(|resolved| {
                crate::services::image_style::segment(THUMBNAIL, &resolved.version)
            }),
        }
    }

    /// The picture of an image `file`, `original` being the file's own
    /// address; `None` when it is no image.
    fn of_file(&self, file: &FileInfo, original: impl FnOnce() -> String) -> Option<String> {
        use crate::services::image_style;
        if !file.filemime.starts_with("image/") {
            return None;
        }
        let styled = image_style::Format::of_mime(&file.filemime).is_some();
        file.uri
            .strip_prefix("local://")
            .filter(|path| styled && !path.is_empty())
            .zip(self.thumbnail.as_deref())
            // The versioned address: an edit to the style changes it.
            .map(|(path, segment)| {
                format!("/files/styles/{segment}/{}", image_style::encode_path(path))
            })
            .or_else(|| Some(original()))
    }
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn address(pairs: &[(&str, &str)]) -> String {
        let params = pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect();
        Asked::of(&params).address(ADMIN_PATH, &[])
    }

    #[test]
    fn an_address_keeps_only_what_the_library_reads() {
        assert_eq!(address(&[]), ADMIN_PATH);
        assert_eq!(
            address(&[
                ("page", "2"),
                ("type", "all"),
                ("status", "2"),
                ("mine", "yes")
            ]),
            ADMIN_PATH
        );
        // The filters are kept, in one order, the checkbox's `1` as `missing`.
        assert_eq!(
            address(&[
                ("q", " red boat "),
                ("alt", "1"),
                ("mine", "1"),
                ("author", "ann"),
                ("language", "fr"),
                ("status", "0"),
            ]),
            "/admin/content/media?status=0&language=fr&author=ann&mine=1&alt=missing&q=red+boat"
        );
        assert_eq!(address(&[("language", "f r"), ("q", "")]), ADMIN_PATH);
        assert_eq!(
            address(&[("sort", "name"), ("type", "a b"), ("display", "table")]),
            "/admin/content/media?type=a+b&sort=name&display=table"
        );
        assert_eq!(address(&[("sort", "x"), ("display", "y")]), ADMIN_PATH);
    }

    fn file(mime: &str) -> FileInfo {
        FileInfo {
            id: Uuid::nil(),
            owner_id: Uuid::nil(),
            filename: "boat 1.jpg".to_string(),
            uri: "local://2026/12/boat 1.jpg".to_string(),
            filemime: mime.to_string(),
            filesize: 1,
            status: crate::file::FileStatus::Permanent,
            created: 0,
            changed: 0,
        }
    }

    #[test]
    fn a_picture_is_the_thumbnail_only_while_the_style_is_there() {
        let original = || "/files/2026/12/boat%201.jpg".to_string();
        let styled = Pictures::with(Some(crate::services::image_style::Resolved {
            effects: Vec::new(),
            version: "v1".to_string(),
        }));
        assert_eq!(
            styled.of_file(&file("image/jpeg"), original).as_deref(),
            Some("/files/styles/thumbnail.v1/2026/12/boat%201.jpg")
        );
        // The style deleted: the file itself, never an address that is 404.
        let gone = Pictures::with(None);
        assert_eq!(
            gone.of_file(&file("image/jpeg"), original).as_deref(),
            Some("/files/2026/12/boat%201.jpg")
        );
        assert_eq!(styled.of_file(&file("application/pdf"), original), None);
    }
}
