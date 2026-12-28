//! Book-style page trees: ordered hierarchy with previous/next/up navigation.
//!
//! Nothing in Trovato provided the Drupal 6 book model, and menu hierarchy alone does
//! not give it: a menu answers "what is under this", and a book answers "what comes
//! next", which is a different question and needs a total order over the whole tree.
//! The docs site wants this immediately — nine tutorial parts and nineteen design
//! documents are two books.
//!
//! # Storage
//!
//! One plugin-owned table, `book_page`, declared in `[capabilities] db_tables`. A row
//! per page: the item, its book, its parent, its weight. The kernel's tables are
//! untouched — a `book_id` column on `item` would make every site carry a column for
//! a feature most of them do not use, and would put a plugin's schema inside the
//! kernel's.
//!
//! A **book is identified by its own root page** (`book_id = item_id` for the root)
//! rather than by a separate book entity. That keeps the model to one table and makes
//! "which book is this page in" a column read rather than a join, and it means a book
//! is created by declaring its first page a root.
//!
//! # Reading order
//!
//! Depth-first, siblings by `(weight, title)`. That is the order a reader moves
//! through, so prev/next is "the page before/after this one in that sequence" and
//! traverses the whole book exactly once. Ties break on title so the order is total:
//! two siblings at the same weight must still have a defined "next".
//!
//! # What this plugin cannot do on the frozen plugin contract
//!
//! Two things the design would want, both blocked on kernel seams that do not exist.
//! Recorded here rather than worked around, because a reader of this file is the
//! person who will next want them:
//!
//! 1. **A fieldset on the item form.** The item form does not go through
//!    `FormService`, so `tap_form_alter`, `tap_form_validate` and `tap_form_submit`
//!    are never dispatched for it — `FormService` is constructed and exposed on
//!    `AppState` and no route calls `build` or `process`. Authoring therefore lives on
//!    this plugin's own screens, under `/admin/structure/books`, which is a complete
//!    path and not the one a Drupal user would expect.
//! 2. **A sidebar tile rendering the tree.** `services/tile.rs` dispatches on
//!    `tile_type` in a closed `match` in the kernel, so a plugin cannot register a
//!    tile type. The tree is rendered into the item view instead, which puts it in the
//!    content region rather than the sidebar.
//!
//! Both are additive kernel changes rather than contract breaks, and both are larger
//! than this plugin.
//!
//! # What it does do
//!
//! `tap_item_view` decorates a page with its breadcrumb trail, its up link and its
//! previous/next links, and with the book's tree. `tap_menu` plus `tap_page` serve the
//! admin screens. Placement, reparenting, reordering and removal happen there, with
//! cycle rejection on save.
//!
//! # On a site's own host
//!
//! The tree reads join `item` for titles, and the host refuses raw SQL naming
//! `item` on a site's own host (hosted tenancy) until raw SQL is scoped by site.
//! When it refuses one, the read is made again with the structured `select`, which
//! the host filters by the request's site: `book_page` by its rows, `item` for each
//! title. A single site, and the network host, run the joins as before.

use std::collections::{HashMap, HashSet};

use trovato_sdk::host;
use trovato_sdk::host_errors::ERR_SDK_OUTPUT_BUFFER_EXCEEDED;
use trovato_sdk::prelude::*;
use trovato_sdk::render::escape_html;
use trovato_sdk::types::{ApiRequest, ApiResponse, MenuRoute};

/// Plugin name, for logging.
const PLUGIN_NAME: &str = "trovato_book";

/// The permission the admin screens are gated on.
const PERM_ADMINISTER: &str = "administer books";

/// Most ids one `visible_items` call takes.
const MAX_VISIBLE_IDS: usize = 1_000;

/// How deep the tree renders before it stops.
///
/// A guard, not a design limit: cycles are rejected on save, and this keeps a row
/// that predates that rejection from rendering forever.
const MAX_DEPTH: usize = 32;

// ─── Permissions ─────────────────────────────────────────────────────

/// Declare the permission the admin screens gate on.
#[plugin_tap]
pub fn tap_perm() -> Vec<PermissionDefinition> {
    vec![PermissionDefinition::new(
        PERM_ADMINISTER,
        "Create books and place, reorder and remove their pages",
    )]
}

// ─── Routes ──────────────────────────────────────────────────────────

/// Register the admin screens.
///
/// `MenuRoute::route` rather than `MenuDefinition`, because a `MenuDefinition` leaves
/// `handler_type` at `"page"` and the kernel routes to `tap_page` only for a `"route"`
/// entry — declaring a callback on a page entry produces a path that is registered,
/// gated, listed and 404.
#[plugin_tap]
pub fn tap_menu() -> Vec<MenuRoute> {
    vec![
        MenuRoute::route("GET", "/admin/structure/books", "book_list")
            .title("Books")
            .permission(PERM_ADMINISTER)
            .parent("/admin/structure")
            .visible(),
        MenuRoute::route("GET", "/admin/structure/books/:book", "book_tree")
            .title("Book")
            .permission(PERM_ADMINISTER),
        MenuRoute::route("POST", "/admin/structure/books/create", "book_create")
            .title("Create a book")
            .permission(PERM_ADMINISTER),
        MenuRoute::route("POST", "/admin/structure/books/:book/place", "book_place")
            .title("Place a page")
            .permission(PERM_ADMINISTER),
        MenuRoute::route(
            "GET",
            "/admin/structure/books/:book/remove",
            "book_remove_confirm",
        )
        .title("Remove a page")
        .permission(PERM_ADMINISTER),
        MenuRoute::route("POST", "/admin/structure/books/:book/remove", "book_remove")
            .title("Remove a page")
            .permission(PERM_ADMINISTER),
    ]
}

/// Serve one admin request.
#[plugin_tap]
pub fn tap_page(request: ApiRequest) -> ApiResponse {
    match request.callback.as_str() {
        "book_list" => book_list(&request),
        "book_tree" => book_tree(&request),
        "book_create" => book_create(&request),
        "book_place" => book_place(&request),
        "book_remove_confirm" => book_remove_confirm(&request),
        "book_remove" => book_remove(&request),
        other => ApiResponse::error(404, &format!("no such callback: {other}")),
    }
}

// ─── The page decoration ─────────────────────────────────────────────

/// Decorate a page that belongs to a book.
///
/// Returns an empty string for an item that is not in one, which is most items on
/// most sites, and is the one case worth being cheap: it is a single indexed read.
#[plugin_tap]
pub fn tap_item_view(item: Item) -> String {
    // The item's id as a string, which is what this plugin's rows carry.
    let item_id = item.id.to_string();
    let Some(page) = load_page(&item_id) else {
        return String::new();
    };
    let pages = load_book(&page.book_id);
    if pages.is_empty() {
        return String::new();
    }
    // A page the viewer may not open is not decorated.
    if !pages.iter().any(|p| p.item_id == item_id) {
        return String::new();
    }

    let order = reading_order(&pages);
    let position = order.iter().position(|p| p.item_id == item_id);

    let mut html = String::from("<nav class=\"book-nav\" aria-label=\"Book\">\n");

    // The trail from the book's root down to this page's parent.
    let trail = ancestors_of(&pages, &item_id);
    if !trail.is_empty() {
        html.push_str("<ol class=\"book-nav__trail\">\n");
        for ancestor in &trail {
            html.push_str(&format!(
                "<li><a href=\"/item/{}\">{}</a></li>\n",
                escape_html(&ancestor.item_id),
                escape_html(&ancestor.title)
            ));
        }
        html.push_str("</ol>\n");
    }

    if let Some(index) = position {
        html.push_str("<ul class=\"book-nav__links\">\n");
        if let Some(previous) = order.get(index.wrapping_sub(1)).filter(|_| index > 0) {
            html.push_str(&format!(
                "<li class=\"book-nav__prev\"><a rel=\"prev\" href=\"/item/{}\">&larr; {}</a></li>\n",
                escape_html(&previous.item_id),
                escape_html(&previous.title)
            ));
        }
        if let Some(parent) = trail.last() {
            html.push_str(&format!(
                "<li class=\"book-nav__up\"><a rel=\"up\" href=\"/item/{}\">&uarr; {}</a></li>\n",
                escape_html(&parent.item_id),
                escape_html(&parent.title)
            ));
        }
        if let Some(next) = order.get(index + 1) {
            html.push_str(&format!(
                "<li class=\"book-nav__next\"><a rel=\"next\" href=\"/item/{}\">{} &rarr;</a></li>\n",
                escape_html(&next.item_id),
                escape_html(&next.title)
            ));
        }
        html.push_str("</ul>\n");
    }

    // The whole tree, with this page marked. This is where the sidebar tile would
    // have gone; see the module docs for why it is here instead.
    html.push_str("<div class=\"book-nav__tree\">\n");
    html.push_str(&render_tree(&pages, Some(&item_id)));
    html.push_str("</div>\n</nav>\n");

    html
}

// ─── Admin screens ───────────────────────────────────────────────────

/// The form that declares an item the root of a new book.
const FORM_CREATE: &str = "trovato_book_create";

/// The form that places or moves a page.
const FORM_PLACE: &str = "trovato_book_place";

/// The form that removes a page.
const FORM_REMOVE: &str = "trovato_book_remove";

/// Every book, with its page count, and the form that creates one.
fn book_list(_request: &ApiRequest) -> ApiResponse {
    let books = load_books();

    let mut body = String::new();
    if books.is_empty() {
        body.push_str(
            "<p>No books yet. A book is created by declaring an existing item its root \
             page.</p>\n",
        );
    } else {
        body.push_str("<table>\n<thead><tr><th>Book</th><th>Pages</th></tr></thead>\n<tbody>\n");
        for book in &books {
            body.push_str(&format!(
                "<tr><td><a href=\"/admin/structure/books/{id}\">{title}</a></td>\
                 <td>{pages}</td></tr>\n",
                id = escape_html(&book.book_id),
                title = escape_html(&book.title),
                pages = book.pages
            ));
        }
        body.push_str("</tbody>\n</table>\n");
    }

    ApiResponse::themed("Books", body).with_form(serde_json::json!({
        "form_id": FORM_CREATE,
        "action": "/admin/structure/books/create",
        "title": "Create a book",
        "description": "The item becomes the book's first page. Any item type can be a page.",
        "elements": {
            "item_id": {
                "type": "textfield", "title": "Root page item id", "required": true,
                "weight": 0
            },
            "create": {"type": "submit", "value": "Create book", "weight": 10}
        }
    }))
}

/// One book as an ordered tree, and the form that places a page in it.
fn book_tree(request: &ApiRequest) -> ApiResponse {
    let Some(book_id) = request.params.get("book") else {
        return ApiResponse::error(400, "missing book id");
    };
    let pages = load_book(book_id);
    if pages.is_empty() {
        return ApiResponse::error(404, "no such book");
    }

    let order = reading_order(&pages);
    let mut body = String::from("<p>Reading order, depth first by weight then title.</p>\n");
    body.push_str(
        "<table>\n<thead><tr><th>#</th><th>Page</th><th>Depth</th><th>Weight</th>\
                   <th></th></tr></thead>\n<tbody>\n",
    );
    for (index, page) in order.iter().enumerate() {
        body.push_str(&format!(
            "<tr><td>{n}</td><td>{indent}<a href=\"/item/{id}\">{title}</a></td>\
             <td>{depth}</td><td>{weight}</td><td>\
             <a href=\"/admin/structure/books/{book}/remove?item_id={id}\">Remove</a>\
             </td></tr>\n",
            n = index + 1,
            indent = "&mdash; ".repeat(page.depth),
            id = escape_html(&page.item_id),
            title = escape_html(&page.title),
            depth = page.depth,
            weight = page.weight,
            book = escape_html(book_id),
        ));
    }
    body.push_str("</tbody>\n</table>\n");

    ApiResponse::themed("Book", body).with_form(serde_json::json!({
        "form_id": FORM_PLACE,
        "action": format!("/admin/structure/books/{book_id}/place"),
        "title": "Place a page",
        "description": "Placing a page that is already in this book moves it. A page cannot \
                        be placed under itself or under one of its own descendants.",
        "elements": {
            "book": {"type": "hidden", "default_value": book_id},
            "item_id": {"type": "textfield", "title": "Item id", "required": true, "weight": 0},
            "parent_item_id": {
                "type": "textfield", "title": "Parent page item id (blank for top level)",
                "weight": 1
            },
            "weight": {
                "type": "input", "input_type": "number", "title": "Weight",
                "default_value": "0", "weight": 2
            },
            "place": {"type": "submit", "value": "Place", "weight": 10}
        }
    }))
}

/// Ask before removing a page: what removing it does, and the form that
/// does it.
fn book_remove_confirm(request: &ApiRequest) -> ApiResponse {
    let Some(book_id) = request.params.get("book") else {
        return ApiResponse::error(400, "missing book id");
    };
    let item_id = request.query.get("item_id").cloned().unwrap_or_default();
    let Some(page) = load_page(&item_id).filter(|page| &page.book_id == book_id) else {
        return ApiResponse::error(404, "that item is not a page in this book");
    };
    // The screen shows the page's title and link, so it answers as a missing page
    // when the viewer may not open the page or the book's root.
    let shown = visible_set(&[page.item_id.clone(), book_id.clone()]);
    if !shown.contains(&page.item_id) || !shown.contains(book_id) {
        return ApiResponse::error(404, "that item is not a page in this book");
    }

    let consequence = if page.parent_item_id.is_none() {
        "It is the book's root page, so the whole book is removed."
    } else {
        "Its child pages move up to its parent."
    };
    let body = format!(
        "<p>Remove <a href=\"/item/{id}\">{title}</a> from this book? {consequence} \
         The item itself is not deleted.</p>\n\
         <p><a href=\"/admin/structure/books/{book}\">Back to the book</a></p>\n",
        id = escape_html(&page.item_id),
        title = escape_html(&page.title),
        book = escape_html(book_id),
    );
    ApiResponse::themed("Remove a page", body).with_form(serde_json::json!({
        "form_id": FORM_REMOVE,
        "action": format!("/admin/structure/books/{book_id}/remove"),
        "elements": {
            "book": {"type": "hidden", "default_value": book_id},
            "item_id": {"type": "hidden", "default_value": page.item_id},
            "remove": {"type": "submit", "value": "Remove", "weight": 10}
        }
    }))
}

/// This plugin's checks on its three forms, as `(field, message)`. The kernel
/// has already refused an empty required field.
///
/// Run by `tap_form_validate`, so a problem is shown on the form, and again
/// by the handler before it writes, because the book may have changed since.
fn form_errors(form_id: &str, values: &serde_json::Value) -> Vec<(&'static str, String)> {
    let text = |name: &str| values[name].as_str().unwrap_or_default().trim().to_string();
    let item_id = text("item_id");
    let book_id = text("book");
    let mut errors = Vec::new();
    match form_id {
        FORM_CREATE => {
            if !item_exists(&item_id) {
                errors.push(("item_id", "No item has that id.".to_string()));
            } else if load_page(&item_id).is_some() {
                errors.push((
                    "item_id",
                    "That item is already a page in a book; an item belongs to at most one."
                        .to_string(),
                ));
            }
        }
        FORM_PLACE => {
            if text("weight").parse::<i64>().is_err() && !text("weight").is_empty() {
                errors.push(("weight", "The weight must be a whole number.".to_string()));
            }
            if load_book(&book_id).is_empty() {
                errors.push(("item_id", "This book no longer exists.".to_string()));
                return errors;
            }
            if !item_exists(&item_id) {
                errors.push(("item_id", "No item has that id.".to_string()));
                return errors;
            }
            // An item belongs to at most one book. Moving within this one is
            // fine; moving in from another is not, because the other book's
            // readers would lose a page silently.
            if let Some(existing) = load_page(&item_id)
                && existing.book_id != book_id
            {
                errors.push((
                    "item_id",
                    "That item is already a page in another book; remove it from that one \
                     first."
                        .to_string(),
                ));
            }
            let parent = text("parent_item_id");
            if !parent.is_empty() {
                match load_page(&parent) {
                    None => errors.push((
                        "parent_item_id",
                        "The parent is not a page in any book.".to_string(),
                    )),
                    Some(page) if page.book_id != book_id => errors.push((
                        "parent_item_id",
                        "The parent must be a page in this book.".to_string(),
                    )),
                    // The whole reason placement is validated here rather than
                    // by a constraint: a self-referential foreign key permits a
                    // cycle, and a cyclic book is one that cannot be read.
                    Some(_) if would_cycle(&load_book_all(&book_id), &item_id, &parent) => {
                        errors.push((
                            "parent_item_id",
                            "A page cannot be placed under itself or under one of its own \
                             descendants."
                                .to_string(),
                        ));
                    }
                    Some(_) => {}
                }
            }
        }
        FORM_REMOVE => match load_page(&item_id) {
            None => errors.push(("item_id", "That item is not a page in a book.".to_string())),
            Some(page) if page.book_id != book_id => {
                errors.push(("item_id", "That page is not in this book.".to_string()));
            }
            Some(_) => {}
        },
        _ => {}
    }
    errors
}

/// Check a submission of one of this plugin's forms.
#[plugin_tap]
pub fn tap_form_validate(input: serde_json::Value) -> serde_json::Value {
    let form_id = input["form_id"].as_str().unwrap_or_default();
    if ![FORM_CREATE, FORM_PLACE, FORM_REMOVE].contains(&form_id) {
        return serde_json::json!({});
    }
    let errors: Vec<serde_json::Value> = form_errors(form_id, &input["values"])
        .into_iter()
        .map(|(field, message)| serde_json::json!({"field": field, "message": message}))
        .collect();
    serde_json::json!({ "errors": errors })
}

/// The checked values of `form_id` posted with `request`, or the answer to
/// give when there are none or they no longer hold.
///
/// A post that did not come from the kernel-built form (no build id, so the
/// kernel checked only its token) gets `page` back and changes nothing.
#[allow(clippy::result_large_err)] // `Err(ApiResponse)` is the early answer, past the lint's size since 0.107.0.
fn checked_values(
    request: &ApiRequest,
    form_id: &str,
    page: impl FnOnce(&ApiRequest) -> ApiResponse,
) -> Result<serde_json::Value, ApiResponse> {
    let Some(values) = request.form_values.clone() else {
        return Err(page(request));
    };
    let values = serde_json::Value::Object(values);
    // The path names the book, and the form must be about the same one.
    if let Some(book) = request.params.get("book")
        && values["book"].as_str() != Some(book.as_str())
    {
        return Err(ApiResponse::error(400, "the form is for another book"));
    }
    match form_errors(form_id, &values).first() {
        Some((_, message)) => Err(ApiResponse::error(400, message)),
        None => Ok(values),
    }
}

/// Declare an item the root of a new book.
fn book_create(request: &ApiRequest) -> ApiResponse {
    let values = match checked_values(request, FORM_CREATE, book_list) {
        Ok(values) => values,
        Err(response) => return response,
    };
    let item_id = values["item_id"].as_str().unwrap_or_default().trim();

    // A root is its own book: `book_id = item_id`, no parent.
    let written = host::execute_raw(
        "INSERT INTO book_page (item_id, book_id, parent_item_id, weight) \
         VALUES ($1::uuid, $1::uuid, NULL, 0)",
        &[serde_json::json!(item_id)],
    );
    match written {
        Ok(_) => redirect(&format!("/admin/structure/books/{item_id}")),
        Err(code) => {
            host::log(PLUGIN_NAME, "error", &format!("book create failed: {code}"));
            ApiResponse::error(500, "could not create the book")
        }
    }
}

/// Place or move a page within a book.
fn book_place(request: &ApiRequest) -> ApiResponse {
    let values = match checked_values(request, FORM_PLACE, book_tree) {
        Ok(values) => values,
        Err(response) => return response,
    };
    let text = |name: &str| values[name].as_str().unwrap_or_default().trim().to_string();
    let (book_id, item_id) = (text("book"), text("item_id"));
    let parent = Some(text("parent_item_id")).filter(|p| !p.is_empty());
    let weight: i64 = text("weight").parse().unwrap_or(0);

    let written = host::execute_raw(
        "INSERT INTO book_page (item_id, book_id, parent_item_id, weight) \
         VALUES ($1::uuid, $2::uuid, $3::uuid, $4) \
         ON CONFLICT (item_id) DO UPDATE SET \
         book_id = EXCLUDED.book_id, parent_item_id = EXCLUDED.parent_item_id, \
         weight = EXCLUDED.weight",
        &[
            serde_json::json!(item_id),
            serde_json::json!(book_id),
            serde_json::json!(parent),
            serde_json::json!(weight),
        ],
    );
    match written {
        Ok(_) => redirect(&format!("/admin/structure/books/{book_id}")),
        Err(code) => {
            host::log(PLUGIN_NAME, "error", &format!("book place failed: {code}"));
            ApiResponse::error(500, "could not place the page")
        }
    }
}

/// Remove a page, promoting its children to its own parent.
fn book_remove(request: &ApiRequest) -> ApiResponse {
    let values = match checked_values(request, FORM_REMOVE, book_remove_confirm) {
        Ok(values) => values,
        Err(response) => return response,
    };
    let book_id = values["book"].as_str().unwrap_or_default().to_string();
    let item_id = values["item_id"]
        .as_str()
        .unwrap_or_default()
        .trim()
        .to_string();
    let Some(page) = load_page(&item_id) else {
        return ApiResponse::error(404, "that item is not a page in a book");
    };

    // Removing a root removes the book: every page's `book_id` points at it, so the
    // rest would be orphaned rather than reparented.
    if page.parent_item_id.is_none() {
        if let Err(code) = host::execute_raw(
            "DELETE FROM book_page WHERE book_id = $1::uuid",
            &[serde_json::json!(book_id)],
        ) {
            host::log(PLUGIN_NAME, "error", &format!("book delete failed: {code}"));
            return ApiResponse::error(500, "could not remove the book");
        }
        return redirect("/admin/structure/books");
    }

    // Promote the children to the removed page's own parent, so a branch does not
    // become a row of top-level pages.
    if let Err(code) = host::execute_raw(
        "UPDATE book_page SET parent_item_id = $1::uuid WHERE parent_item_id = $2::uuid",
        &[
            serde_json::json!(page.parent_item_id),
            serde_json::json!(item_id),
        ],
    ) {
        host::log(PLUGIN_NAME, "error", &format!("promote failed: {code}"));
        return ApiResponse::error(500, "could not reparent the page's children");
    }

    match host::execute_raw(
        "DELETE FROM book_page WHERE item_id = $1::uuid",
        &[serde_json::json!(item_id)],
    ) {
        Ok(_) => redirect(&format!("/admin/structure/books/{book_id}")),
        Err(code) => {
            host::log(PLUGIN_NAME, "error", &format!("book remove failed: {code}"));
            ApiResponse::error(500, "could not remove the page")
        }
    }
}

// ─── The model ───────────────────────────────────────────────────────

/// One page, as the tree functions see it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    /// The item that is this page.
    pub item_id: String,
    /// The book's root item id.
    pub book_id: String,
    /// The parent page, or `None` for a root.
    pub parent_item_id: Option<String>,
    /// Sort weight among siblings.
    pub weight: i64,
    /// The item's title, for display and for breaking weight ties.
    pub title: String,
    /// Depth from the root, filled in by [`reading_order`].
    pub depth: usize,
}

/// A book on the listing.
struct BookSummary {
    book_id: String,
    title: String,
    pages: usize,
}

/// The reading order: depth first, siblings by (weight, title).
///
/// Total by construction, which is what makes "the next page" answerable: two
/// siblings at the same weight still have a defined order. Every page is emitted
/// exactly once, and a page whose parent is missing from the set is treated as a
/// root rather than dropped — a page that cannot be reached is exactly the page an
/// operator needs to see in order to fix it.
pub fn reading_order(pages: &[Page]) -> Vec<Page> {
    let ids: std::collections::HashSet<&str> = pages.iter().map(|p| p.item_id.as_str()).collect();

    let mut children: HashMap<Option<&str>, Vec<&Page>> = HashMap::new();
    for page in pages {
        let parent = match page.parent_item_id.as_deref() {
            Some(parent) if ids.contains(parent) => Some(parent),
            // Absent, or pointing outside this book: a root.
            _ => None,
        };
        children.entry(parent).or_default().push(page);
    }
    for group in children.values_mut() {
        group.sort_by(|a, b| a.weight.cmp(&b.weight).then_with(|| a.title.cmp(&b.title)));
    }

    let mut ordered = Vec::with_capacity(pages.len());
    let mut emitted: std::collections::HashSet<&str> = std::collections::HashSet::new();
    let mut stack: Vec<(Option<&str>, usize)> = vec![(None, 0)];

    // An explicit stack rather than recursion: the depth guard is then a property of
    // the loop rather than of the call depth.
    while let Some((parent, depth)) = stack.pop() {
        if depth > MAX_DEPTH {
            continue;
        }
        let Some(group) = children.get(&parent) else {
            continue;
        };
        // Reversed, because the stack pops in reverse.
        for page in group.iter().rev() {
            stack.push((Some(page.item_id.as_str()), depth + 1));
        }
        // Emit in order by walking the group forward, and push children after, so a
        // parent precedes its subtree.
        let _ = group;
        for page in group.iter() {
            if emitted.insert(page.item_id.as_str()) {
                let mut page = (*page).clone();
                page.depth = depth;
                ordered.push(page);
            }
        }
    }

    // The stack above emits breadth-first within a level; re-walk depth-first for the
    // reading order, using the ordering already established.
    let mut result = Vec::with_capacity(pages.len());
    let mut visited: std::collections::HashSet<&str> = std::collections::HashSet::new();
    walk(&children, None, 0, &mut visited, &mut result);

    // Anything unreachable (a pre-existing cycle) is appended rather than lost.
    for page in pages {
        if !visited.contains(page.item_id.as_str()) {
            let mut page = page.clone();
            page.depth = 0;
            result.push(page);
        }
    }

    result
}

/// Depth-first walk, parent before subtree.
fn walk<'a>(
    children: &HashMap<Option<&'a str>, Vec<&'a Page>>,
    parent: Option<&'a str>,
    depth: usize,
    visited: &mut std::collections::HashSet<&'a str>,
    out: &mut Vec<Page>,
) {
    if depth > MAX_DEPTH {
        return;
    }
    let Some(group) = children.get(&parent) else {
        return;
    };
    for page in group {
        if !visited.insert(page.item_id.as_str()) {
            continue;
        }
        let mut owned = (*page).clone();
        owned.depth = depth;
        out.push(owned);
        walk(
            children,
            Some(page.item_id.as_str()),
            depth + 1,
            visited,
            out,
        );
    }
}

/// The ancestors of a page, root first, excluding the page itself.
pub fn ancestors_of(pages: &[Page], item_id: &str) -> Vec<Page> {
    let by_id: HashMap<&str, &Page> = pages.iter().map(|p| (p.item_id.as_str(), p)).collect();
    let mut trail = Vec::new();
    let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
    seen.insert(item_id);

    let mut cursor = by_id.get(item_id).and_then(|p| p.parent_item_id.as_deref());
    while let Some(id) = cursor {
        if !seen.insert(id) {
            // A cycle. Stop rather than loop; the tree view shows the page anyway.
            break;
        }
        let Some(page) = by_id.get(id) else { break };
        trail.push((*page).clone());
        cursor = page.parent_item_id.as_deref();
        if trail.len() > MAX_DEPTH {
            break;
        }
    }
    trail.reverse();
    trail
}

/// Whether placing `item_id` under `parent_id` would create a cycle.
///
/// True when the parent is the page itself, or is one of its descendants. Walks
/// upward from the proposed parent, which terminates because the walk stops on a
/// repeat.
pub fn would_cycle(pages: &[Page], item_id: &str, parent_id: &str) -> bool {
    if item_id == parent_id {
        return true;
    }
    let by_id: HashMap<&str, &Page> = pages.iter().map(|p| (p.item_id.as_str(), p)).collect();
    let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
    let mut cursor = Some(parent_id);
    while let Some(id) = cursor {
        if id == item_id {
            return true;
        }
        if !seen.insert(id) {
            // A cycle that already exists. Refusing is right either way.
            return true;
        }
        cursor = by_id.get(id).and_then(|p| p.parent_item_id.as_deref());
    }
    false
}

/// Render the tree as a nested list, marking `current`.
pub fn render_tree(pages: &[Page], current: Option<&str>) -> String {
    let order = reading_order(pages);
    if order.is_empty() {
        return String::new();
    }

    let mut html = String::new();
    let mut open = 0usize;
    for page in &order {
        while open > page.depth {
            html.push_str("</ul>\n");
            open -= 1;
        }
        while open < page.depth + 1 {
            html.push_str("<ul class=\"book-tree\">\n");
            open += 1;
        }
        let is_current = current == Some(page.item_id.as_str());
        html.push_str(&format!(
            "<li{cls}><a href=\"/item/{id}\"{aria}>{title}</a></li>\n",
            cls = if is_current {
                " class=\"book-tree__current\""
            } else {
                ""
            },
            aria = if is_current {
                " aria-current=\"page\""
            } else {
                ""
            },
            id = escape_html(&page.item_id),
            title = escape_html(&page.title),
        ));
    }
    while open > 0 {
        html.push_str("</ul>\n");
        open -= 1;
    }
    html
}

// ─── Database ────────────────────────────────────────────────────────

fn page_from_row(row: &serde_json::Value) -> Option<Page> {
    Some(Page {
        item_id: row.get("item_id")?.as_str()?.to_string(),
        book_id: row.get("book_id")?.as_str()?.to_string(),
        parent_item_id: row
            .get("parent_item_id")
            .and_then(|v| v.as_str())
            .map(String::from),
        weight: row
            .get("weight")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(0),
        title: row
            .get("title")
            .and_then(|v| v.as_str())
            .unwrap_or("(untitled)")
            .to_string(),
        depth: 0,
    })
}

/// One page, or `None` when the item is not in a book.
fn load_page(item_id: &str) -> Option<Page> {
    match raw_rows(
        "SELECT bp.item_id, bp.book_id, bp.parent_item_id, bp.weight, i.title \
         FROM book_page bp JOIN item i ON i.id = bp.item_id \
         WHERE bp.item_id = $1::uuid",
        &[serde_json::json!(item_id)],
    ) {
        Some(rows) => rows.first().and_then(page_from_row),
        None => select(serde_json::json!({
            "table": "book_page",
            "columns": PAGE_COLUMNS,
            "where": {"item_id": item_id},
        }))
        .iter()
        .find_map(titled_page),
    }
}

/// Every page row of one book, whatever the viewer may open. [`load_book`]
/// filters it before anything is shown; the placement check reads it whole so
/// a page hidden from the viewer still counts as a descendant when it looks
/// for a cycle, and it never reaches the viewer.
fn load_book_all(book_id: &str) -> Vec<Page> {
    // Each page of rows starts after the row the one before ended at.
    let rows = raw_pages(
        "SELECT bp.item_id, bp.book_id, bp.parent_item_id, bp.weight, i.title \
         FROM book_page bp JOIN item i ON i.id = bp.item_id \
         WHERE bp.book_id = $1::uuid \
           AND (bp.weight::bigint, i.title, bp.item_id) > ($2, $3, $4::uuid) \
         ORDER BY bp.weight, i.title, bp.item_id LIMIT $5",
        |last, limit| {
            vec![
                serde_json::json!(book_id),
                last.map_or(serde_json::json!(i64::MIN), |row| row["weight"].clone()),
                last.map_or(serde_json::json!(""), |row| row["title"].clone()),
                last.map_or(serde_json::json!(Uuid::nil()), |row| row["item_id"].clone()),
                serde_json::json!(limit),
            ]
        },
    );
    match rows {
        Some(rows) => rows.iter().filter_map(page_from_row).collect(),
        None => {
            let mut pages: Vec<Page> = select(serde_json::json!({
                "table": "book_page",
                "columns": PAGE_COLUMNS,
                "where": {"book_id": book_id},
            }))
            .iter()
            .filter_map(titled_page)
            .collect();
            pages.sort_by(|a, b| a.weight.cmp(&b.weight).then_with(|| a.title.cmp(&b.title)));
            pages
        }
    }
}

/// The ids of `ids` the viewer may view, asked of the kernel in slices of its
/// limit. A failed ask fails closed: nothing is visible.
fn visible_set(ids: &[String]) -> HashSet<String> {
    let mut seen = HashSet::new();
    for slice in ids.chunks(MAX_VISIBLE_IDS) {
        match host::visible_items(slice, "view") {
            Ok(found) => seen.extend(found),
            Err(code) => {
                host::log(
                    "error",
                    PLUGIN_NAME,
                    &format!("access filter failed: {code}"),
                );
                return HashSet::new();
            }
        }
    }
    seen
}

/// The pages the viewer may see, each under its nearest visible ancestor.
///
/// A page whose parent is hidden is lifted to the nearest visible ancestor
/// on its chain (or left at the top when none is), so the outline stays a
/// tree and a hidden page leaves no trace in it. A chain longer than
/// [`MAX_DEPTH`], or a cycle, stops the climb.
fn lift_pages(all: Vec<Page>, visible: &HashSet<String>) -> Vec<Page> {
    let parents: HashMap<String, Option<String>> = all
        .iter()
        .map(|p| (p.item_id.clone(), p.parent_item_id.clone()))
        .collect();
    all.into_iter()
        .filter(|p| visible.contains(&p.item_id))
        .map(|mut page| {
            let mut parent = page.parent_item_id.take();
            let mut steps = 0;
            while let Some(candidate) = parent.clone() {
                if visible.contains(&candidate) {
                    break;
                }
                steps += 1;
                if steps > MAX_DEPTH {
                    parent = None;
                    break;
                }
                parent = parents.get(&candidate).cloned().flatten();
            }
            page.parent_item_id = parent;
            page
        })
        .collect()
}

/// Every page of one book the viewer may open. A book whose root the viewer
/// may not open is empty.
fn load_book(book_id: &str) -> Vec<Page> {
    let all = load_book_all(book_id);
    let mut ids: Vec<String> = all.iter().map(|p| p.item_id.clone()).collect();
    ids.push(book_id.to_string());
    let visible = visible_set(&ids);
    if !visible.contains(book_id) {
        return Vec::new();
    }
    lift_pages(all, &visible)
}

/// Every book the viewer may open, with the count of its pages they may open.
fn load_books() -> Vec<BookSummary> {
    // One row per page, a page of rows at a time. Counting happens here, after
    // the access filter, not in SQL.
    let rows = raw_pages(
        "SELECT bp.book_id::text AS book_id, i.title, bp.item_id::text AS item_id \
         FROM book_page bp JOIN item i ON i.id = bp.book_id \
         WHERE (i.title, bp.book_id, bp.item_id) > ($1, $2::uuid, $3::uuid) \
         ORDER BY i.title, bp.book_id, bp.item_id LIMIT $4",
        |last, limit| {
            vec![
                last.map_or(serde_json::json!(""), |row| row["title"].clone()),
                last.map_or(serde_json::json!(Uuid::nil()), |row| row["book_id"].clone()),
                last.map_or(serde_json::json!(Uuid::nil()), |row| row["item_id"].clone()),
                serde_json::json!(limit),
            ]
        },
    );
    let books_pages: Vec<(String, String, Vec<String>)> = match rows {
        Some(rows) => {
            let mut books: Vec<(String, String, Vec<String>)> = Vec::new();
            for row in &rows {
                let (Some(book), Some(page)) = (
                    row.get("book_id").and_then(|v| v.as_str()),
                    row.get("item_id").and_then(|v| v.as_str()),
                ) else {
                    continue;
                };
                // A book's rows come together.
                match books.last_mut() {
                    Some((last, _, pages)) if last == book => pages.push(page.to_string()),
                    _ => {
                        let title = row.get("title").and_then(|v| v.as_str());
                        books.push((
                            book.to_string(),
                            title.unwrap_or("(untitled)").to_string(),
                            vec![page.to_string()],
                        ));
                    }
                }
            }
            books
        }
        None => {
            // Group first, so a root's title is read once per book, not once
            // per page.
            let mut order: Vec<String> = Vec::new();
            let mut grouped: HashMap<String, Vec<String>> = HashMap::new();
            for row in
                select(serde_json::json!({"table": "book_page", "columns": ["book_id", "item_id"]}))
            {
                let (Some(book), Some(page)) = (
                    row.get("book_id").and_then(|v| v.as_str()),
                    row.get("item_id").and_then(|v| v.as_str()),
                ) else {
                    continue;
                };
                grouped
                    .entry(book.to_string())
                    .or_insert_with(|| {
                        order.push(book.to_string());
                        Vec::new()
                    })
                    .push(page.to_string());
            }
            let mut rows: Vec<(String, String, Vec<String>)> = order
                .into_iter()
                .filter_map(|book| {
                    let title = item_title(&book)?;
                    let pages = grouped.remove(&book)?;
                    Some((book, title, pages))
                })
                .collect();
            rows.sort_by(|a, b| a.1.cmp(&b.1));
            rows
        }
    };

    let mut ids: Vec<String> = Vec::new();
    let mut seen = HashSet::new();
    for (book, _, pages) in &books_pages {
        for id in std::iter::once(book).chain(pages) {
            if seen.insert(id.clone()) {
                ids.push(id.clone());
            }
        }
    }
    let visible = visible_set(&ids);

    books_pages
        .into_iter()
        .filter(|(book, _, _)| visible.contains(book))
        .map(|(book_id, title, pages)| BookSummary {
            book_id,
            title,
            pages: pages.iter().filter(|p| visible.contains(*p)).count(),
        })
        .collect()
}

/// Whether an item exists. A page has to be an item; a typo should say so rather
/// than creating a page pointing at nothing.
fn item_exists(item_id: &str) -> bool {
    match raw_rows(
        "SELECT id FROM item WHERE id = $1::uuid",
        &[serde_json::json!(item_id)],
    ) {
        Some(rows) => !rows.is_empty(),
        None => item_title(item_id).is_some(),
    }
}

/// The `book_page` columns a page is read from.
const PAGE_COLUMNS: [&str; 4] = ["item_id", "book_id", "parent_item_id", "weight"];

/// The rows of a raw read; `None` when the host refused it because it names a
/// table that holds site rows on a site's own host, which a structured read
/// answers instead. Any other failure is logged and reads as no rows.
fn raw_rows(sql: &str, params: &[serde_json::Value]) -> Option<Vec<serde_json::Value>> {
    match read_raw(sql, params) {
        Ok(rows) => Some(rows),
        Err(code) if code == trovato_sdk::host_errors::ERR_TABLE_NOT_DECLARED => None,
        Err(_) => Some(Vec::new()),
    }
}

/// The rows of a raw read, or the host's code; a failure other than the
/// refusal [`raw_rows`] tells of is logged.
fn read_raw(sql: &str, params: &[serde_json::Value]) -> Result<Vec<serde_json::Value>, i32> {
    host::query_raw(sql, params)
        .map(|json| serde_json::from_str(&json).unwrap_or_default())
        .inspect_err(|code| {
            if *code != trovato_sdk::host_errors::ERR_TABLE_NOT_DECLARED
                && *code != ERR_SDK_OUTPUT_BUFFER_EXCEEDED
            {
                host::log(PLUGIN_NAME, "error", &format!("query failed: {code}"));
            }
        })
}

/// How many rows one read of a long outline asks for. Titles long enough that
/// so many do not fit the answer are read in smaller pages.
const ROWS_PER_READ: usize = 500;

/// Every row of `sql`, [`ROWS_PER_READ`] at a time or fewer. `params` are the
/// values of the page after the row it is given, or of the first page, and of a
/// page of so many rows. As [`raw_rows`],
/// `None` for a refusal and no rows at all for a failure, on whichever page: an
/// outline is whole or not shown.
fn raw_pages(
    sql: &str,
    params: impl Fn(Option<&serde_json::Value>, usize) -> Vec<serde_json::Value>,
) -> Option<Vec<serde_json::Value>> {
    let mut rows: Vec<serde_json::Value> = Vec::new();
    let mut limit = ROWS_PER_READ;
    loop {
        let page = match read_raw(sql, &params(rows.last(), limit)) {
            Ok(page) => page,
            Err(code) if code == ERR_SDK_OUTPUT_BUFFER_EXCEEDED && limit > 1 => {
                limit /= 2;
                continue;
            }
            Err(code) if code == trovato_sdk::host_errors::ERR_TABLE_NOT_DECLARED => return None,
            Err(_) => return Some(Vec::new()),
        };
        let last = page.len() < limit;
        rows.extend(page);
        if last {
            return Some(rows);
        }
    }
}

/// A structured read, which the host filters by site on a site's own host.
/// A failure is logged and reads as no rows.
fn select(query: serde_json::Value) -> Vec<serde_json::Value> {
    host::db::select(&query).unwrap_or_else(|code| {
        host::log(PLUGIN_NAME, "error", &format!("select failed: {code}"));
        Vec::new()
    })
}

/// The title of an item the request may read through a structured read, or
/// `None` when there is no such item here.
fn item_title(item_id: &str) -> Option<String> {
    select(serde_json::json!({
        "table": "item",
        "columns": ["title"],
        "where": {"id": item_id},
    }))
    .first()
    .map(|row| {
        row.get("title")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string()
    })
}

/// A page from a structured `book_page` row and its item's title; `None` when
/// the item is not there, as the join drops it.
fn titled_page(row: &serde_json::Value) -> Option<Page> {
    let title = item_title(row.get("item_id")?.as_str()?)?;
    let mut row = row.clone();
    row.as_object_mut()?
        .insert("title".to_string(), serde_json::json!(title));
    page_from_row(&row)
}

// ─── Plumbing ────────────────────────────────────────────────────────

/// A 303 back to a screen, so a form post does not leave the browser on a POST.
fn redirect(location: &str) -> ApiResponse {
    // A real `303` the kernel checks and sends. It was a page that refreshed
    // to `location`, which a raw HTML answer can no longer do: the kernel
    // serves one sandboxed, and a sandboxed page does not refresh (B364).
    ApiResponse::redirect(location)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn hidden_parent_lifts_page_to_nearest_visible_ancestor() {
        let all = vec![
            page("root", None, 0, "Root"),
            page("a", Some("root"), 0, "A"),
            page("b", Some("a"), 0, "B"),
            page("c", Some("b"), 0, "C"),
        ];
        let visible: HashSet<String> = ["root", "c"].iter().map(|s| s.to_string()).collect();
        let lifted = lift_pages(all, &visible);
        assert_eq!(lifted.len(), 2);
        assert_eq!(lifted[1].item_id, "c");
        assert_eq!(lifted[1].parent_item_id.as_deref(), Some("root"));
    }

    fn page(id: &str, parent: Option<&str>, weight: i64, title: &str) -> Page {
        Page {
            item_id: id.to_string(),
            book_id: "root".to_string(),
            parent_item_id: parent.map(String::from),
            weight,
            title: title.to_string(),
            depth: 0,
        }
    }

    /// A ten-page book, three levels, deliberately built out of order.
    fn fixture() -> Vec<Page> {
        vec![
            page("root", None, 0, "Handbook"),
            page("c", Some("root"), 20, "Part Three"),
            page("a", Some("root"), 0, "Part One"),
            page("b", Some("root"), 10, "Part Two"),
            page("a2", Some("a"), 10, "One Two"),
            page("a1", Some("a"), 0, "One One"),
            page("a1b", Some("a1"), 10, "One One B"),
            page("a1a", Some("a1"), 0, "One One A"),
            page("b1", Some("b"), 0, "Two One"),
            page("c1", Some("c"), 0, "Three One"),
        ]
    }

    #[test]
    fn the_reading_order_is_depth_first_by_weight_then_title() {
        let order = reading_order(&fixture());
        let ids: Vec<&str> = order.iter().map(|p| p.item_id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["root", "a", "a1", "a1a", "a1b", "a2", "b", "b1", "c", "c1"]
        );
        let depths: Vec<usize> = order.iter().map(|p| p.depth).collect();
        assert_eq!(depths, vec![0, 1, 2, 3, 3, 2, 1, 2, 1, 2]);
    }

    /// The property prev/next depends on: every page once, and only once.
    #[test]
    fn the_reading_order_visits_every_page_exactly_once() {
        let pages = fixture();
        let order = reading_order(&pages);
        assert_eq!(order.len(), pages.len(), "every page must be visited");

        let mut ids: Vec<&str> = order.iter().map(|p| p.item_id.as_str()).collect();
        ids.sort_unstable();
        let mut expected: Vec<&str> = pages.iter().map(|p| p.item_id.as_str()).collect();
        expected.sort_unstable();
        assert_eq!(ids, expected, "and no page twice");
    }

    #[test]
    fn siblings_at_the_same_weight_are_ordered_by_title() {
        let pages = vec![
            page("root", None, 0, "Book"),
            page("z", Some("root"), 0, "Alpha"),
            page("y", Some("root"), 0, "Beta"),
        ];
        let order = reading_order(&pages);
        let ids: Vec<&str> = order.iter().map(|p| p.item_id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["root", "z", "y"],
            "the tie must break on title, so the order is total"
        );
    }

    #[test]
    fn the_trail_runs_from_the_root_down_to_the_parent() {
        let pages = fixture();
        let trail_pages = ancestors_of(&pages, "a1b");
        let trail: Vec<&str> = trail_pages.iter().map(|p| p.item_id.as_str()).collect();
        assert_eq!(trail, vec!["root", "a", "a1"]);
        assert!(
            ancestors_of(&pages, "root").is_empty(),
            "the root has no ancestors"
        );
    }

    #[test]
    fn a_page_cannot_be_placed_under_itself_or_its_descendants() {
        let pages = fixture();
        assert!(would_cycle(&pages, "a", "a"), "under itself");
        assert!(would_cycle(&pages, "a", "a1"), "under its child");
        assert!(would_cycle(&pages, "a", "a1b"), "under its grandchild");
        assert!(!would_cycle(&pages, "a", "b"), "under a sibling is fine");
        assert!(
            !would_cycle(&pages, "a1", "b1"),
            "under another branch is fine"
        );
        assert!(!would_cycle(&pages, "c1", "root"), "under the root is fine");
    }

    /// Orphan handling: a page whose parent is gone is still reachable, at the top.
    #[test]
    fn a_page_whose_parent_is_missing_is_treated_as_a_root() {
        let pages = vec![
            page("root", None, 0, "Book"),
            page("orphan", Some("gone"), 0, "Orphan"),
        ];
        let order = reading_order(&pages);
        assert_eq!(order.len(), 2, "the orphan must still be listed: {order:?}");
        assert!(order.iter().all(|p| p.depth == 0));
    }

    /// A pre-existing cycle does not hang and does not vanish.
    #[test]
    fn a_cyclic_pair_is_listed_rather_than_dropped_or_looped() {
        let pages = vec![page("x", Some("y"), 0, "X"), page("y", Some("x"), 0, "Y")];
        let order = reading_order(&pages);
        assert_eq!(order.len(), 2, "both pages must appear: {order:?}");
        assert!(
            ancestors_of(&pages, "x").len() <= 2,
            "the trail must terminate"
        );
    }

    #[test]
    fn the_tree_marks_the_current_page_and_nests_by_depth() {
        let html = render_tree(&fixture(), Some("a1a"));
        assert!(
            html.contains("book-tree__current"),
            "the current page is marked"
        );
        assert!(html.contains("aria-current=\"page\""), "and announced");
        // Three levels of nesting under the root means four open lists at the deepest.
        assert!(
            html.matches("<ul class=\"book-tree\">").count() >= 4,
            "the tree must nest, got: {html}"
        );
    }

    #[test]
    fn a_title_is_escaped_on_the_way_into_the_tree() {
        let pages = vec![page("root", None, 0, "<script>alert(1)</script>")];
        let html = render_tree(&pages, None);
        assert!(!html.contains("<script>"), "no raw markup may survive");
        assert!(html.contains("&lt;script&gt;"));
    }

    #[test]
    fn validation_ignores_every_other_form() {
        let result = __inner_tap_form_validate(serde_json::json!({
            "form_id": "user_login",
            "values": {"item_id": "x"},
        }));
        assert_eq!(result, serde_json::json!({}));
    }

    #[test]
    fn a_post_that_did_not_come_from_the_form_changes_nothing() {
        let mut request = ApiRequest::new(
            "book_create",
            "POST",
            "/admin/structure/books/create",
            "00000000-0000-0000-0000-000000000000",
            true,
        );
        request.body = "item_id=abc".to_string();
        let response = __inner_tap_page(request);
        assert_eq!(response.title, "Books", "the list page, not a write");
        assert!(response.form.is_some());
    }

    #[test]
    fn the_form_names_must_belong_to_this_plugin() {
        for form_id in [FORM_CREATE, FORM_PLACE, FORM_REMOVE] {
            assert!(form_id.starts_with("trovato_book_"), "{form_id}");
        }
    }

    #[test]
    fn every_registered_route_is_an_api_route_with_a_callback() {
        for entry in __inner_tap_menu() {
            assert_eq!(
                entry.handler_type, "route",
                "{} must be routable",
                entry.path
            );
            assert!(
                !entry.callback.is_empty(),
                "{} needs a callback",
                entry.path
            );
            assert_eq!(
                entry.permission, PERM_ADMINISTER,
                "{} must be gated on the book permission",
                entry.path
            );
        }
    }

    #[test]
    fn an_unknown_callback_is_a_404() {
        let request = ApiRequest::new(
            "not_a_callback",
            "GET",
            "/admin/structure/books",
            "00000000-0000-0000-0000-000000000000",
            true,
        );
        assert_eq!(__inner_tap_page(request).status, 404);
    }

    /// An item that is not in a book gets no decoration, which is most items.
    #[test]
    fn an_item_outside_a_book_is_not_decorated() {
        let item = Item {
            id: Uuid::nil(),
            item_type: "page".to_string(),
            title: "Loose page".to_string(),
            fields: std::collections::HashMap::new(),
            status: 1,
            author_id: Uuid::nil(),
            current_revision_id: None,
            created: 0,
            changed: 0,
            language: None,
            comment_mode: None,
            stage_id: Uuid::nil(),
        };
        // With the stub host, `query_raw` returns "[]", so there is no page row.
        assert!(__inner_tap_item_view(item).is_empty());
    }
}
