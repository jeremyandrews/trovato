//! Blog series navigation plugin for Trovato.
//!
//! When viewing a blog item that belongs to a series (identified by
//! `field_series_title`), injects series navigation data including
//! previous/next links and position within the series.

use serde::Deserialize;
use trovato_sdk::host;
use trovato_sdk::host_errors::ERR_SDK_OUTPUT_BUFFER_EXCEEDED;
use trovato_sdk::prelude::*;
use trovato_sdk::render::escape_html;

/// Row returned from the series sibling query.
#[derive(Debug, Deserialize)]
struct SeriesSibling {
    id: String,
    title: String,
    created: i64,
}

/// How many parts of a series one query reads. Titles long enough that so many
/// do not fit the answer are read in smaller pages.
const PAGE: usize = 500;

/// Every published part of the series the post `item` is in, oldest first, read
/// a page at a time. `None` when a query fails, which is logged.
fn series_parts(item: Uuid) -> Option<Vec<SeriesSibling>> {
    let mut parts: Vec<SeriesSibling> = Vec::new();
    let mut limit = PAGE;
    loop {
        // The part the page before ended at; before the first, none is.
        let (created, id) = parts
            .last()
            .map_or((i64::MIN, Uuid::nil().to_string()), |last| {
                (last.created, last.id.clone())
            });
        let answer = host::query_raw(
            // The content-type column on `item` is `type`, not `item_type`: the
            // latter is the *table* of type definitions. Querying `item_type` made
            // every sibling lookup fail, so this tap returned an empty fragment on
            // every blog post it was supposed to decorate.
            //
            // `kind = 0` (content) says nothing new of a blog post: it lets
            // PostgreSQL read them in date order by the kernel's index of
            // content, which holds no other kind.
            //
            // The series is the stored one of the post itself: the title the
            // tap was given is in the reader's language, which the other posts
            // are not stored under.
            "SELECT id::text, title, created FROM item \
             WHERE type = 'blog' AND kind = 0 \
             AND status = 1 \
             AND fields->>'field_series_title' = \
                 (SELECT s.fields->>'field_series_title' FROM item s WHERE s.id = $1::uuid) \
             AND (created, id) > ($2, $3::uuid) \
             ORDER BY created ASC, item.id ASC LIMIT $4",
            &[
                serde_json::json!(item.to_string()),
                serde_json::json!(created),
                serde_json::json!(id),
                serde_json::json!(limit),
            ],
        );
        let page: Vec<SeriesSibling> = match answer {
            Ok(json) => serde_json::from_str(&json).ok()?,
            Err(code) if code == ERR_SDK_OUTPUT_BUFFER_EXCEEDED && limit > 1 => {
                limit /= 2;
                continue;
            }
            Err(code) => {
                host::log(
                    "warn",
                    "trovato_series",
                    &format!("Series query failed with code {code}"),
                );
                return None;
            }
        };
        let last = page.len() < limit;
        parts.extend(page);
        if last {
            return Some(parts);
        }
    }
}

/// Register the series navigation permission.
#[plugin_tap]
pub fn tap_perm() -> Vec<PermissionDefinition> {
    vec![PermissionDefinition::new(
        "view series navigation",
        "View series navigation links on blog posts",
    )]
}

/// Render series navigation when viewing a blog item with a series title.
///
/// Queries for sibling items that share the same `field_series_title`, ordered
/// by creation date, and returns an HTML fragment — the item route appends a
/// view tap's output to the page's children, so markup is what it must be
/// handed. (Before the G-VIEW-OUTPUT-JSON-ENCODED fix this tap returned a JSON
/// metadata blob, which reached the page as escaped JSON text and rendered as
/// nothing a reader could use.)
///
/// Returns an empty string when the item is not part of a series.
#[plugin_tap]
pub fn tap_item_view(item: Item) -> String {
    // Only process blog items
    if item.item_type != "blog" {
        return String::new();
    }

    // The series as its reader sees it, for the heading.
    let series_title = match item.fields.get("field_series_title") {
        Some(serde_json::Value::String(s)) if !s.is_empty() => s.clone(),
        _ => return String::new(),
    };

    let Some(found) = series_parts(item.id) else {
        return String::new();
    };

    // The query over-approximates (it cannot see stage, group or access), so
    // the viewer's own access decides which parts they may be shown, before
    // anything is counted or linked.
    let ids: Vec<String> = found.iter().map(|s| s.id.clone()).collect();
    // The host call takes at most 1,000 ids, so a long series is asked in slices.
    let mut visible: std::collections::HashSet<String> = std::collections::HashSet::new();
    for slice in ids.chunks(1_000) {
        match host::visible_items(slice, "view") {
            Ok(v) => visible.extend(v),
            Err(code) => {
                host::log(
                    "warn",
                    "trovato_series",
                    &format!("Series access filter failed with code {code}"),
                );
                return String::new();
            }
        }
    }
    let siblings: Vec<SeriesSibling> = found
        .into_iter()
        .filter(|s| visible.contains(&s.id))
        .collect();

    // Need at least 2 items to show series navigation
    if siblings.len() < 2 {
        return String::new();
    }

    let current_id = item.id.to_string();
    let current_pos = siblings.iter().position(|s| s.id == current_id);

    let Some(pos) = current_pos else {
        return String::new();
    };

    let total = siblings.len();
    let position = pos + 1; // 1-based

    let mut html = String::new();
    html.push_str("<nav class=\"series-nav\" aria-label=\"Series navigation\">");
    html.push_str(&format!(
        "<p class=\"series-nav__position\">Part {position} of {total} in the series \
         <strong class=\"series-nav__title\">{}</strong></p>",
        escape_html(&series_title)
    ));

    html.push_str("<ul class=\"series-nav__links\">");
    if pos > 0 {
        let prev = &siblings[pos - 1];
        html.push_str(&format!(
            "<li class=\"series-nav__prev\"><a rel=\"prev\" href=\"/item/{}\">\
             &larr; {}</a></li>",
            escape_html(&prev.id),
            escape_html(&prev.title)
        ));
    }
    if pos + 1 < total {
        let nxt = &siblings[pos + 1];
        html.push_str(&format!(
            "<li class=\"series-nav__next\"><a rel=\"next\" href=\"/item/{}\">\
             {} &rarr;</a></li>",
            escape_html(&nxt.id),
            escape_html(&nxt.title)
        ));
    }
    html.push_str("</ul></nav>");

    html
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn make_blog_item(series_title: Option<&str>) -> Item {
        let mut fields = HashMap::new();
        if let Some(title) = series_title {
            fields.insert(
                "field_series_title".to_string(),
                serde_json::Value::String(title.to_string()),
            );
        }
        Item {
            id: Uuid::nil(),
            item_type: "blog".to_string(),
            title: "Test Post".to_string(),
            fields,
            status: 1,
            author_id: Uuid::nil(),
            current_revision_id: None,
            stage_id: live_stage_id(),
            created: 0,
            changed: 0,
            language: None,
            comment_mode: None,
        }
    }

    #[test]
    fn perm_returns_series_permission() {
        let perms = __inner_tap_perm();
        assert_eq!(perms.len(), 1);
        assert_eq!(perms[0].name, "view series navigation");
    }

    #[test]
    fn view_skips_non_blog_items() {
        let mut item = make_blog_item(Some("My Series"));
        item.item_type = "conference".to_string();
        assert!(__inner_tap_item_view(item).is_empty());
    }

    #[test]
    fn view_skips_items_without_series() {
        let item = make_blog_item(None);
        assert!(__inner_tap_item_view(item).is_empty());
    }

    #[test]
    fn view_skips_empty_series_title() {
        let item = make_blog_item(Some(""));
        assert!(__inner_tap_item_view(item).is_empty());
    }

    #[test]
    fn view_returns_empty_when_query_returns_empty() {
        // Stub query_raw returns "[]", so fewer than 2 siblings
        let item = make_blog_item(Some("Rust Series"));
        let result = __inner_tap_item_view(item);
        assert!(result.is_empty());
    }
}
