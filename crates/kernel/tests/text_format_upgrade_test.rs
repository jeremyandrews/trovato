// Tests are allowed to use unwrap/expect freely.
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The `filtered_html_highlighting` migration (B346) and the caption one
//! after it (BG27ga): a site that edited `filtered_html` keeps its lists,
//! an unedited row gains the highlighting declarations and `caption`, and
//! a stored format with bare `class` renders as the previous release
//! rendered it.
//!
//! The scratch database is fully migrated first, so the rows the migration
//! meets are put back by hand and its SQL is applied again.

use trovato_kernel::content::FilterPipeline;
use trovato_kernel::content::text_format::{self, TextFormat};

const MIGRATION: &str =
    include_str!("../migrations/20261231000600_filtered_html_highlighting_classes.sql");
/// The later migration that adds `caption` to an unedited row (BG27ga).
const CAPTIONS: &str =
    include_str!("../migrations/20261231011742_filtered_html_table_captions.sql");

/// The seed as migration `20261124000002` wrote it.
const ORIGINAL_ATTRIBUTES: &str = r#"{"a": ["href", "title", "target"], "img": ["src", "alt", "title", "width", "height"], "td": ["colspan", "rowspan"], "th": ["colspan", "rowspan"]}"#;
const ORIGINAL_TAGS: &str = r#"["p", "br", "strong", "b", "em", "i", "u", "s", "h1", "h2", "h3", "h4", "h5", "h6", "ul", "ol", "li", "a", "blockquote", "pre", "code", "table", "thead", "tbody", "tr", "th", "td", "img", "hr"]"#;

/// What `ConfiguredHtmlFilter` on the previous release made of `INPUT` with
/// bare `class` on `p`, `span` and `code`.
const INPUT: &str =
    r#"<p class="lead x-1">a</p><span class="anything">b</span><code class="hljs evil">c</code>"#;
const PREVIOUS_RELEASE_OUTPUT: &str =
    r#"<p class="lead x-1">a</p><span class="anything">b</span><code class="hljs evil">c</code>"#;

async fn reset_filtered_html(pool: &sqlx::PgPool, tags: &str, attributes: &str) {
    sqlx::query(
        "UPDATE text_format SET allowed_tags = $1::jsonb, allowed_attributes = $2::jsonb \
         WHERE format = 'filtered_html'",
    )
    .bind(tags)
    .bind(attributes)
    .execute(pool)
    .await
    .unwrap();
}

async fn stored(pool: &sqlx::PgPool, format: &str) -> TextFormat {
    text_format::find(pool, format).await.unwrap().unwrap()
}

#[tokio::test]
async fn the_migration_updates_only_an_unedited_filtered_html() {
    let db = trovato_test_utils::ScratchDb::create("b346_text_format_upgrade").await;
    let pool = db.pool();
    trovato_kernel::db::run_migrations(pool).await.unwrap();
    let seeded = text_format::built_in()
        .into_iter()
        .find(|f| f.format == "filtered_html")
        .unwrap();

    // Unedited: the previous release's seed becomes the current one, once
    // the caption migration after it has run too.
    reset_filtered_html(pool, ORIGINAL_TAGS, ORIGINAL_ATTRIBUTES).await;
    sqlx::raw_sql(MIGRATION).execute(pool).await.unwrap();
    sqlx::raw_sql(CAPTIONS).execute(pool).await.unwrap();
    assert_eq!(stored(pool, "filtered_html").await, seeded);

    // Edited (the original seed plus a bare class on code): the whole row is
    // left exactly as it was, and any class stays on code.
    let edited = r#"{"a": ["href", "title", "target"], "img": ["src", "alt", "title", "width", "height"], "td": ["colspan", "rowspan"], "th": ["colspan", "rowspan"], "code": ["class"]}"#;
    reset_filtered_html(pool, ORIGINAL_TAGS, edited).await;
    let before = stored(pool, "filtered_html").await;
    sqlx::raw_sql(MIGRATION).execute(pool).await.unwrap();
    sqlx::raw_sql(CAPTIONS).execute(pool).await.unwrap();
    let row = stored(pool, "filtered_html").await;
    assert_eq!(row, before);
    assert_eq!(
        row.pipeline()
            .process(r#"<code class="hljs evil">c</code>"#),
        r#"<code class="hljs evil">c</code>"#
    );
}

#[tokio::test]
async fn a_custom_format_with_bare_class_renders_as_the_previous_release_did() {
    let db = trovato_test_utils::ScratchDb::create("b346_text_format_bare_class").await;
    let pool = db.pool();
    trovato_kernel::db::run_migrations(pool).await.unwrap();
    sqlx::query(
        "INSERT INTO text_format (format, name, weight, filter, allowed_tags, allowed_attributes, \
         convert_newlines, convert_urls, created, changed) \
         VALUES ('legacy_class', 'Legacy', 9, 'html', '[\"p\", \"span\", \"code\"]'::jsonb, \
         '{\"p\": [\"class\"], \"span\": [\"class\"], \"code\": [\"class\"]}'::jsonb, FALSE, FALSE, 1, 1)",
    )
    .execute(pool)
    .await
    .unwrap();
    sqlx::raw_sql(MIGRATION).execute(pool).await.unwrap();
    text_format::reload(pool).await.unwrap();
    assert_eq!(
        FilterPipeline::for_format("legacy_class").process(INPUT),
        PREVIOUS_RELEASE_OUTPUT
    );
}
