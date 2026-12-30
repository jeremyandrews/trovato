//! The theme option `post_list` read at last ([themes.md](../../../../docs/design/themes.md),
//! part (b)): the lens a list of posts draws each post through, whether the
//! teaser carries the list image, and how the posts are grouped.
//!
//! `full` draws the body; `cards` and `grid` draw cards; `dense` and
//! `titles` one line each, `dense`'s rows with their brief
//! ([`super::brief`]) under a `most_discussed` theme; `log` and `sections` the summary teaser. The
//! list image shows only in `log`, `cards`, `sections` and `grid`, and only
//! when the theme lists `featured_images` with it set to `on`. `titles` is
//! grouped by year, newest first, with a heading per year; `sections` by
//! the categories with the most recent posts, at most four, in the order of
//! their newest post, the posts of any other category after them under no
//! heading, so no post the page holds is left out. Never a template per
//! value: the list wrapper carries `post-list--<value>`.

use std::collections::HashMap;

use uuid::Uuid;

use super::lens;
use super::listing::Row;
use crate::theme::settings::{FeaturedImages, PostList, Signature};

/// The most category sections a `sections` list draws.
pub const SECTION_LIMIT: usize = 4;

/// How a list of posts is drawn under the active theme's settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shape {
    /// The theme's value, `None` for a theme that offers none.
    pub post_list: Option<PostList>,
    /// Whether the teaser carries the list image.
    pub image: bool,
}

impl Shape {
    /// The shape the theme's settings ask for.
    pub fn of(post_list: Option<PostList>, featured: Option<FeaturedImages>) -> Self {
        let carries = matches!(
            post_list,
            Some(PostList::Log | PostList::Cards | PostList::Sections | PostList::Grid)
        );
        Self {
            post_list,
            image: carries && featured == Some(FeaturedImages::On),
        }
    }

    /// The lens each post is drawn through.
    pub fn lens(self) -> &'static str {
        match self.post_list {
            Some(PostList::Full) => lens::FULL,
            Some(PostList::Cards | PostList::Grid) => lens::CARD,
            Some(PostList::Dense | PostList::Titles) => lens::COMPACT,
            _ => lens::SUMMARY,
        }
    }

    /// The list wrapper's class.
    pub fn class(self) -> String {
        match self.post_list {
            Some(p) => format!("post-list post-list--{}", p.as_str()),
            None => "post-list".to_string(),
        }
    }
}

/// One group of a list: its heading (none for an ungrouped list or the
/// posts after the sections) and the indices of its rows, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    /// The heading.
    pub label: Option<String>,
    /// The rows, by index into the list.
    pub rows: Vec<usize>,
}

/// Whether `shape`'s rows carry their brief: a `dense` list under a theme
/// with the `most_discussed` signature, whose dense row draws it (Cronaca).
/// Every other theme's dense row is its title alone and pays for no
/// brief.
fn briefed(state: &crate::state::AppState, shape: Shape) -> bool {
    shape.post_list == Some(PostList::Dense)
        && state.theme().current_signature() == Some(Signature::MostDiscussed)
}

/// The groups of `rows` under `shape`. `category_of` names each row's first
/// category term's label, read for `sections` only.
pub fn groups(shape: Shape, rows: &[Row], category_of: &HashMap<Uuid, String>) -> Vec<Group> {
    match shape.post_list {
        Some(PostList::Titles) => {
            let mut out: Vec<Group> = Vec::new();
            for (i, row) in rows.iter().enumerate() {
                let year = row
                    .meta
                    .created
                    .and_then(|t| chrono::DateTime::from_timestamp(t, 0))
                    .map(|d| chrono::Datelike::year(&d).to_string());
                match out.last_mut() {
                    Some(group) if group.label == year => group.rows.push(i),
                    _ => out.push(Group {
                        label: year,
                        rows: vec![i],
                    }),
                }
            }
            out
        }
        Some(PostList::Sections) => {
            // Rows come newest first, so a category's first row is its
            // newest post.
            let mut sections: Vec<Group> = Vec::new();
            let mut rest = Group {
                label: None,
                rows: Vec::new(),
            };
            for (i, row) in rows.iter().enumerate() {
                let label = row.id.and_then(|id| category_of.get(&id)).cloned();
                match label {
                    Some(label) => {
                        if let Some(group) = sections
                            .iter_mut()
                            .find(|g| g.label.as_deref() == Some(label.as_str()))
                        {
                            group.rows.push(i);
                        } else if sections.len() < SECTION_LIMIT {
                            sections.push(Group {
                                label: Some(label),
                                rows: vec![i],
                            });
                        } else {
                            rest.rows.push(i);
                        }
                    }
                    None => rest.rows.push(i),
                }
            }
            if !rest.rows.is_empty() {
                sections.push(rest);
            }
            sections
        }
        _ => vec![Group {
            label: None,
            rows: (0..rows.len()).collect(),
        }],
    }
}

/// Every term id candidate each row names, for `sections`, in order: a
/// tags field by convention first, then every uuid any field holds. Which
/// of them are terms the viewer may read is decided when they are loaded.
pub fn term_candidates<'a>(rows: impl IntoIterator<Item = &'a Row>) -> Vec<(Uuid, Vec<Uuid>)> {
    rows.into_iter()
        .filter_map(|row| {
            let id = row.id?;
            let fields = row.fields.as_object()?;
            let candidates: Vec<Uuid> = ["field_tags", "field_category", "field_section"]
                .iter()
                .filter_map(|name| fields.get(*name))
                .chain(fields.values())
                .flat_map(|v| crate::content::file_refs::uuid_values(Some(v)))
                .collect();
            Some((id, candidates))
        })
        .collect()
}

/// Each of `rows`' first category label the viewer may read, through the
/// same loader (tenant scoped, owned vocabularies checked) the category
/// looks use: one batched load, none for no rows.
async fn first_categories<'a>(
    state: &crate::state::AppState,
    viewer: &crate::tap::UserContext,
    rows: impl IntoIterator<Item = &'a Row>,
) -> HashMap<Uuid, String> {
    let candidates = term_candidates(rows);
    let ids: Vec<Uuid> = candidates
        .iter()
        .flat_map(|(_, c)| c.iter().copied())
        .collect();
    let terms = super::listing::load_terms(state, viewer, &ids, false).await;
    candidates
        .into_iter()
        .filter_map(|(row, c)| Some((row, c.iter().find_map(|id| terms.get(id))?.label.clone())))
        .collect()
}

/// The groups of `rows` under `shape` (by year for `titles`, by the
/// categories with the newest posts for `sections`, one group otherwise),
/// and the first category labels the shape read: every row's for
/// `sections`, and for `log` those of the rows with no
/// `field_place`, whose place they are. Each costs one batched load;
/// nothing else does.
pub async fn shape_groups(
    state: &crate::state::AppState,
    viewer: &crate::tap::UserContext,
    shape: Shape,
    rows: &[Row],
) -> (Vec<Group>, HashMap<Uuid, String>) {
    let categories = match shape.post_list {
        Some(PostList::Sections) => first_categories(state, viewer, rows).await,
        Some(PostList::Log) => {
            let placeless = rows
                .iter()
                .filter(|r| super::log::place(&r.fields).is_none());
            first_categories(state, viewer, placeless).await
        }
        _ => HashMap::new(),
    };
    (groups(shape, rows, &categories), categories)
}

/// A list of posts drawn: its markup and the behaviour modules its page
/// attaches.
#[derive(Debug, Clone, Default)]
pub struct Drawn {
    /// The list, `<div class="post-list …">` and its groups and rows.
    pub html: String,
    /// The behaviour modules the rows need.
    pub scripts: Vec<String>,
    /// The stylesheets the rows' plugin looks and layouts declare.
    pub stylesheets: Vec<String>,
    /// The newest post, for a theme's front page signature.
    pub latest: Option<Latest>,
    /// The `also_files` the viewer may be served, from the rows' one file
    /// lookup.
    pub files: HashMap<Uuid, serde_json::Value>,
}

/// The newest post of a list, as Bolina's latest position strip draws it.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Latest {
    /// Its title.
    pub title: String,
    /// Its address.
    pub url: String,
    /// Its log cells.
    pub log: super::log::Log,
    /// The photograph its row drew: its first `image` look holding exactly
    /// one image; `None` when it drew none or the theme's `featured_images`
    /// is `off`.
    pub image: Option<String>,
}

/// The id and title of the most recently written of `rows`: a list puts
/// its sticky posts first, whatever their age, so the first row need not be
/// the newest. The earlier row wins a tie.
fn newest(rows: &[Row]) -> Option<(Uuid, String)> {
    let row = rows
        .iter()
        .enumerate()
        .max_by_key(|(index, row)| (row.meta.created, std::cmp::Reverse(*index)))?
        .1;
    Some((row.id?, row.title.clone()))
}

/// The photograph a row drew, from its fields' `(look, html)`: the first
/// `image` look that drew exactly one image. A URL, a gallery or a
/// carousel is no single photograph for the strip.
fn photo<'a>(fields: impl Iterator<Item = (&'a str, &'a str)>) -> Option<String> {
    fields
        .filter(|(look, _)| *look == "image")
        .find(|(_, html)| html.matches("<img").count() == 1)
        .map(|(_, html)| html.to_string())
}

/// How many stories a front page with the `lead` signature draws above its
/// list: the lead and the two after it.
pub const LEAD_STORIES: usize = 3;

/// Draw `rows` (in the list's order, sticky first, each already cut by its
/// field access filter) as the active theme's `post_list` asks: through its
/// lens, with or without the list image, grouped. One more query, for the
/// category labels, only for `sections`, and for `log` when a
/// post has no place. `signature` is the front page's, `None` for any other
/// list. With `lead`, the first [`LEAD_STORIES`] rows are drawn above the
/// list instead of in it, so none appears twice, and through the summary
/// lens whatever the list's, in the same batch. With `project` the list
/// stands under the page's "News" heading. `also_files` are resolved
/// in the rows' file lookup and returned in [`Drawn::files`].
pub async fn render(
    state: &crate::state::AppState,
    viewer: &crate::tap::UserContext,
    rows: Vec<Row>,
    language: &str,
    stage_ids: &[Uuid],
    also_files: &[Uuid],
    signature: Option<Signature>,
) -> Drawn {
    if rows.is_empty() && also_files.is_empty() {
        return Drawn::default();
    }
    let settings = state.theme().current_settings();
    let shape = Shape::of(settings.post_list, settings.featured_images);
    let held = if signature == Some(Signature::Lead) {
        rows.len().min(LEAD_STORIES)
    } else {
        0
    };
    let (groups, categories) = shape_groups(state, viewer, shape, &rows[held..]).await;
    let labelled = groups.iter().any(|g| g.label.is_some());
    let newest = newest(&rows);
    let mut options = super::listing::Options::new(shape.lens(), language, stage_ids);
    // Under a heading of its own each post's title is one level further down.
    options.heading_level = if labelled || held > 0 || signature == Some(Signature::Project) {
        2
    } else {
        1
    };
    options.image = Some(shape.image);
    options.categories = Some(&categories);
    options.also_files = also_files;
    // A post list is its page's main listing: its first image is the page's
    // first, drawn eager and fetched first.
    options.eager_first_image = true;
    options.brief = briefed(state, shape);
    // The lead stories keep their shape whatever the list's: a summary, with
    // its photo unless list images are off.
    if held > 0 {
        options.lead = Some(super::listing::Lead {
            rows: held,
            lens: lens::SUMMARY,
            image: Some(Shape::of(Some(PostList::Sections), settings.featured_images).image),
        });
    }
    let listing = super::listing::render(state, viewer, rows, options).await;
    // A row the listing could not draw is left out of it, so the strip
    // shows the newest post only when its row was drawn.
    let latest = newest.and_then(|(id, title)| {
        let row = listing.rows.iter().find(|row| row.id == Some(id))?;
        Some(Latest {
            title,
            url: row.tree.lens.url.clone(),
            log: row.log.clone(),
            image: (settings.featured_images != Some(FeaturedImages::Off))
                .then(|| {
                    photo(
                        row.tree
                            .lens
                            .fields()
                            .map(|f| (f.look.as_str(), f.html.as_str())),
                    )
                })
                .flatten(),
        })
    });
    let mut html = String::new();
    if held > 0 {
        let lead = |html: &mut String, range: std::ops::Range<usize>| {
            for row in listing.rows.iter().skip(range.start).take(range.len()) {
                html.push_str(&row.html);
            }
        };
        html.push_str(&format!(
            "<section class=\"lead-stories\" aria-labelledby=\"lead-stories\">\
             <h2 class=\"visually-hidden\" id=\"lead-stories\">{}</h2>\
             <div class=\"lead-stories__lead\">",
            crate::i18n::html("Top stories", &[])
        ));
        lead(&mut html, 0..1);
        html.push_str("</div>");
        if held > 1 {
            html.push_str("<div class=\"lead-stories__more\">");
            lead(&mut html, 1..held);
            html.push_str("</div>");
        }
        html.push_str("</section>");
    }
    // Without a lead the wrapper is always drawn, as it always was.
    if held == 0 || listing.rows.len() > held {
        html.push_str(&format!("<div class=\"{}\">", shape.class()));
        if held > 0 && !labelled {
            html.push_str(&format!(
                "<h2 class=\"post-list__group-label\">{}</h2>",
                crate::i18n::html("More stories", &[])
            ));
        }
        for group in groups {
            if let Some(label) = &group.label {
                html.push_str(&format!(
                    "<h2 class=\"post-list__group-label\">{}</h2>",
                    crate::i18n::data_html(label)
                ));
            }
            for index in group.rows {
                if let Some(row) = listing.rows.get(held + index) {
                    html.push_str(&row.html);
                }
            }
        }
        html.push_str("</div>");
    }
    Drawn {
        html,
        scripts: listing.scripts(),
        stylesheets: listing.stylesheets(),
        latest,
        files: listing.files,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::display::plan::ItemMeta;

    fn row(created: i64) -> Row {
        Row {
            id: Some(Uuid::now_v7()),
            item_type: "blog".into(),
            title: "t".into(),
            fields: serde_json::json!({}),
            meta: ItemMeta {
                created: Some(created),
                ..ItemMeta::default()
            },
            media_read: false,
            files: HashMap::new(),
            comments: None,
            comment_mode: None,
        }
    }

    #[test]
    fn each_shape_has_its_lens_and_image_rule() {
        let on = Some(FeaturedImages::On);
        assert_eq!(Shape::of(None, on).lens(), "summary");
        assert_eq!(Shape::of(Some(PostList::Log), on).lens(), "summary");
        assert_eq!(Shape::of(Some(PostList::Cards), on).lens(), "card");
        assert_eq!(Shape::of(Some(PostList::Grid), on).lens(), "card");
        assert_eq!(Shape::of(Some(PostList::Full), on).lens(), "full");
        assert_eq!(Shape::of(Some(PostList::Dense), on).lens(), "compact");
        assert_eq!(Shape::of(Some(PostList::Titles), on).lens(), "compact");
        assert_eq!(Shape::of(Some(PostList::Sections), on).lens(), "summary");
        assert!(Shape::of(Some(PostList::Log), on).image);
        assert!(!Shape::of(Some(PostList::Log), Some(FeaturedImages::Off)).image);
        assert!(!Shape::of(Some(PostList::Dense), on).image);
        assert!(!Shape::of(Some(PostList::Titles), on).image);
        assert_eq!(
            Shape::of(Some(PostList::Grid), on).class(),
            "post-list post-list--grid"
        );
    }

    #[test]
    fn titles_group_by_year_newest_first() {
        // 2030-01-15, 2030-01-01, 2029-06-01
        let rows = vec![row(1_894_708_800), row(1_893_456_000), row(1_874_966_400)];
        let groups = groups(
            Shape::of(Some(PostList::Titles), None),
            &rows,
            &HashMap::new(),
        );
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].label.as_deref(), Some("2030"));
        assert_eq!(groups[0].rows, [0, 1]);
        assert_eq!(groups[1].label.as_deref(), Some("2029"));
    }

    #[test]
    fn sections_keep_four_categories_and_lose_no_post() {
        let rows: Vec<Row> = (0..7).map(|i| row(2_000_000_000 - i)).collect();
        let labels = ["a", "b", "a", "c", "d", "e", "b"];
        let category_of: HashMap<Uuid, String> = rows
            .iter()
            .zip(labels)
            .map(|(r, l)| (r.id.unwrap(), l.to_string()))
            .collect();
        let groups = groups(
            Shape::of(Some(PostList::Sections), None),
            &rows,
            &category_of,
        );
        let names: Vec<Option<&str>> = groups.iter().map(|g| g.label.as_deref()).collect();
        assert_eq!(names, [Some("a"), Some("b"), Some("c"), Some("d"), None]);
        assert_eq!(groups[0].rows, [0, 2]);
        assert_eq!(groups[1].rows, [1, 6]);
        assert_eq!(groups[4].rows, [5]);
        let total: usize = groups.iter().map(|g| g.rows.len()).sum();
        assert_eq!(total, rows.len());
    }

    #[test]
    fn the_newest_post_is_the_latest_written_not_the_first_listed() {
        // A sticky post from 2029 heads the list above one from 2030.
        let mut rows = vec![row(1_874_966_400), row(1_894_708_800), row(1_893_456_000)];
        rows[1].title = "newest".into();
        assert_eq!(newest(&rows), Some((rows[1].id.unwrap(), "newest".into())));
        rows[1].id = None;
        assert_eq!(newest(&rows), None);
        assert_eq!(newest(&[]), None);
    }

    #[test]
    fn the_strip_photo_is_one_image_drawn_by_the_image_look() {
        let one = r#"<figure class="look-image"><img src="/files/a.jpg" alt="A"></figure>"#;
        let two = r#"<img src="/files/a.jpg" alt="A"><img src="/files/b.jpg" alt="B">"#;
        assert_eq!(
            photo([("title", "<h2>T</h2>"), ("image", one)].into_iter()),
            Some(one.into())
        );
        for (look, html) in [
            ("image_url", "/files/a.jpg"),
            ("image_gallery", two),
            ("image_carousel", two),
            ("image_background", one),
            ("image", two),
            ("image", ""),
        ] {
            assert_eq!(photo([(look, html)].into_iter()), None, "{look}: {html}");
        }
        assert_eq!(
            photo([("image", two), ("image", one)].into_iter()),
            Some(one.into())
        );
    }
}
