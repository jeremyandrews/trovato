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
use crate::content::media::{self, MediaTypeSettings, SourceField};
use crate::content::media_library::{Cursor, LibraryPage, LibrarySort, Turn, page};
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
    moved_to(Asked::of(&params).address(ADMIN_PATH, &[]))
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
}

impl<'a> Asked<'a> {
    fn of(params: &'a HashMap<String, String>) -> Self {
        let word = |name: &str| params.get(name).map(|value| value.trim());
        Self {
            // `all` is how older addresses say no type.
            item_type: word("type").filter(|t| !t.is_empty() && *t != "all"),
            sort: word("sort")
                .and_then(LibrarySort::of_word)
                .unwrap_or_default(),
            display: word("display").and_then(Display::of_word),
        }
    }

    /// `path` asking for the same type, sort and display, and for `more`.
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
    /// Whether one type is asked for, and the address that asks for none.
    filtered: bool,
    clear_url: String,
    /// Whether this is an admin page, which writes times its own way.
    in_admin: bool,
}

/// One media item as the page shows it.
#[derive(Debug, Serialize)]
struct Row {
    id: Uuid,
    title: String,
    /// Where it is edited, for a viewer who may.
    #[serde(skip_serializing_if = "Option::is_none")]
    edit: Option<String>,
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
    let listed = if known {
        page(state.db(), asked.sort, asked.item_type, turn.clone()).await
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
    let rows = match rows_of(state, &viewer, &types, &listed.ids).await {
        Ok(rows) => rows,
        Err(e) => {
            tracing::error!(error = %format!("{e:#}"), "failed to read a page of media");
            return render_server_error("Failed to load media library.");
        }
    };

    let mut context = tera::Context::new();
    let form = filter_form(state, session, &viewer, &path, &asked, &types).await;
    match form {
        Ok(form) => context.insert("filter_form", &form),
        Err(refusal) => return refusal,
    }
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
            filtered: asked.item_type.is_some(),
            clear_url: path,
            in_admin: shell == Shell::Admin,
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

/// The type select, as a GET form that keeps the sort.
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
) -> Result<String, Response> {
    let text = AdminText::for_page(state, viewer, path).await;
    let clear = if asked.item_type.is_some() {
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
    let mut form = Form::new("list-filter")
        .method("get")
        .action(path)
        .attribute("class", "filter-form")
        .attribute("role", "search")
        .attribute("aria-label", text.plain("Filter media", &[]))
        .element(
            "type",
            FormElement::select(options)
                .data_options()
                .title("Type")
                .placeholder("All files")
                .default_value(asked.item_type.unwrap_or_default())
                .weight(0),
        );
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

/// What a page shows of the media items `ids`, in their order: the items, their
/// files and their authors, each in one statement at most, by primary key. An
/// item deleted since the page was read is left out.
async fn rows_of(
    state: &AppState,
    viewer: &UserContext,
    types: &[(
        trovato_sdk::types::ContentTypeDefinition,
        Option<MediaTypeSettings>,
    )],
    ids: &[Uuid],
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

    // A file by the id its item's source field holds.
    let file_of = |item: &Item| -> Option<Uuid> {
        let settings = type_of.get(item.item_type.as_str())?.1?;
        if settings.source()?.field != SourceField::File {
            return None;
        }
        Uuid::parse_str(item.fields.get(&settings.source_field)?.as_str()?).ok()
    };
    let file_ids: Vec<Uuid> = items.iter().filter_map(file_of).collect();
    let files: HashMap<Uuid, FileInfo> = state
        .files()
        .find_many(&file_ids)
        .await?
        .into_iter()
        .map(|file| (file.id, file))
        .collect();
    let author_ids: Vec<Uuid> = items.iter().map(|item| item.author_id).collect();
    let authors = state.users().find_many(&author_ids).await?;
    // A type may keep its alternative text from some viewers.
    let alt_fields = media::ALT_FIELDS.map(str::to_string).to_vec();
    let asked: Vec<(Uuid, String, Vec<String>)> = items
        .iter()
        .map(|item| (item.id, item.item_type.clone(), alt_fields.clone()))
        .collect();
    let alt_access = state
        .items()
        .field_access_decisions_page(viewer, &asked, "view")
        .await;

    let mut rows = Vec::with_capacity(items.len());
    for (item, may_read) in items.iter().zip(alt_access) {
        let (label, settings) = type_of
            .get(item.item_type.as_str())
            .copied()
            .unwrap_or((item.item_type.as_str(), None));
        let file = file_of(item).and_then(|id| files.get(&id));
        let picture = file.and_then(|file| picture(state, file));
        let alt_shown = may_read.values().all(|allowed| *allowed);
        rows.push(Row {
            id: item.id,
            title: item.title.clone(),
            edit: state
                .items()
                .check_access(item, "edit", viewer)
                .await?
                .then(|| format!("/item/{}/edit", item.id)),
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
        });
    }
    Ok(rows)
}

/// Where the picture of an image `file` is: its thumbnail when image styles are
/// on and can make one of it, else the file itself. `None` when it is no image.
fn picture(state: &AppState, file: &FileInfo) -> Option<String> {
    if !file.filemime.starts_with("image/") {
        return None;
    }
    let styled = state.is_plugin_enabled(crate::plugin::names::IMAGE_STYLES)
        && state.image_styles().is_some()
        && crate::services::image_style::Format::of_mime(&file.filemime).is_some();
    file.uri
        .strip_prefix("local://")
        .filter(|_| styled)
        // The versioned address: an edit to the style changes it.
        .and_then(|path| crate::services::image_style::derivative_url("thumbnail", path))
        .or_else(|| Some(state.files().storage().public_url(&file.uri)))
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
            address(&[("q", "boat"), ("page", "2"), ("type", "all")]),
            ADMIN_PATH
        );
        assert_eq!(
            address(&[("sort", "name"), ("type", "a b"), ("display", "table")]),
            "/admin/content/media?type=a+b&sort=name&display=table"
        );
        assert_eq!(address(&[("sort", "x"), ("display", "y")]), ADMIN_PATH);
    }
}
