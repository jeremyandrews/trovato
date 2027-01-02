//! `trovato generate`: a deterministic site of a requested size.
//!
//! For performance tests and benchmarks against large sites (BG14). The same
//! options always write the same rows: every id, title, body, date, author and
//! tag assignment is derived from the seed and the row number, in SQL, so
//! Postgres does the work and this binary only sends statements.
//!
//! What it writes into `DATABASE_URL`:
//!
//! - `--users` members (`gen_user_<n>`, mail `gen_user_<n>@example.invalid`)
//!   and one administrator, `gen_admin`, every one with `--admin-password`;
//! - `--tags` terms in the kernel's `tags` vocabulary (`topic-<n>`);
//! - `--items` published `blog` posts (the `trovato_blog` plugin's type), each
//!   with a body, two tags and one revision, newest first by number;
//! - each post's unique field claims, when the `blog` type has a unique field
//!   (`content::item_write::apply_row_effects`, the same as every item write);
//! - `--comments` published comments, spread over the posts newest first;
//! - `--media` media items of the five default media types (`trovato_media`
//!   installed), six images in every ten, then a document, a video, an audio
//!   and a remote video, each with one revision; every item of a file source
//!   owns one `file_managed` row (`media_id`), and no bytes are stored. Images are published with alt text, except one
//!   in ten published as decorative without it and one in ten unpublished
//!   without it and not decorative, the rows a "missing alt text" listing
//!   finds. With `--media 0` (the default) the marker is the
//!   one a site generated before the option holds;
//! - `--tiles` tile items (BG15 part 13), one of each of the eight tile types in
//!   turn, each published on Live with one revision; with `--tiles 0` (the
//!   default) the marker is the one a site generated before the option holds;
//! - `--menu-links` menu link items in the `main` menu, ten to a branch: one at
//!   the top and nine under it. Of every four, three lead to a post and one to a
//!   path; one in twenty is disabled. Pages draw
//!   them. With `--menu-links 0` (the default) the marker is the one a site
//!   generated before the option holds;
//! - the site marked installed, its front page set to `/blog`;
//! - an `account.created` security event for every account, the
//!   administrator's with `details.admin`, in the transaction that writes them.
//!
//! The `trovato_blog` plugin's own gathers give the site its listing (`/blog`), term
//! pages (`/blog/tag/<slug>`) and feeds. The command marks the fields they and
//! the types index before it writes an item ([`generate_indexed`]), so the
//! copy trigger writes each item's `filter_values` as it is inserted and the
//! first serve has no fill to do. Search vectors are built by the
//! item trigger as each post is written. A comment has its search
//! entry from the same trigger, so a search finds a post by what its comments
//! say. The triggers that queue the post of a written comment for the static
//! index are off.
//!
//! It does nothing when the same site is already there, and refuses any other
//! database that is not empty: a different generated site, a run that did not
//! finish, or a real site. `--demo themes` writes the theme demo sites instead
//! ([`demo`]), under the same rule.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use anyhow::{Context, Result, bail};
use sqlx::PgPool;
use uuid::Uuid;

pub mod demo;

/// What to generate.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct GenerateOptions {
    /// Blog posts.
    pub items: u64,
    /// Comments, in total.
    pub comments: u64,
    /// Terms in the `tags` vocabulary.
    pub tags: u64,
    /// Members (the administrator is extra).
    pub users: u64,
    /// Media items of the five default media types, mostly images. Left
    /// out of the marker when 0, so a site generated before the option keeps
    /// the marker it was written with.
    #[serde(skip_serializing_if = "is_zero")]
    pub media: u64,
    /// Tile items of the eight tile types (BG15 part 13), one of each in
    /// turn. Left out of the marker when 0, as `media` is.
    #[serde(skip_serializing_if = "is_zero")]
    pub tiles: u64,
    /// Menu link items in the `main` menu. Left out of the marker when 0, as
    /// `media` is.
    #[serde(skip_serializing_if = "is_zero")]
    pub menu_links: u64,
    /// The seed every value is derived from.
    pub seed: u64,
    /// Rows per statement. Shapes no row, so not part of the marker.
    #[serde(skip)]
    pub batch: u64,
    /// Statements in flight at once. Shapes no row, so not part of the marker.
    #[serde(skip)]
    pub parallel: usize,
}

/// Whether `n` is 0, for the marker.
#[allow(clippy::trivially_copy_pass_by_ref)] // serde passes the field by reference.
fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// The `site_config` key recording what was generated.
const MARKER: &str = "generated_site";

/// The words titles and bodies are made of.
const WORDS: [&str; 64] = [
    "river", "stone", "lantern", "harbor", "meadow", "copper", "willow", "signal", "garden",
    "orbit", "canvas", "thunder", "pepper", "violet", "bridge", "falcon", "marble", "ember",
    "glacier", "orchard", "compass", "velvet", "summit", "pixel", "cedar", "anchor", "prism",
    "saffron", "tundra", "echo", "quarry", "nimbus", "juniper", "basalt", "cobalt", "ripple",
    "sparrow", "timber", "zephyr", "lagoon", "beacon", "cinder", "dune", "fjord", "grove",
    "hollow", "island", "jasper", "kestrel", "linen", "mosaic", "nectar", "onyx", "pebble",
    "quill", "raven", "sable", "thistle", "umber", "valley", "wander", "yarrow", "zenith", "atlas",
];

/// Paragraphs a body is assembled from.
const PARAGRAPHS: [&str; 8] = [
    "A generated post for performance testing. Every word here was chosen by its number, so the same seed always writes the same site.",
    "Large sites behave differently from small ones: indexes grow, caches miss, and a query that was free at a thousand rows costs something at a hundred million.",
    "This paragraph exists to give the body some length, so pages, feeds and search results carry text of a realistic size.",
    "Nothing in this site is real. The authors are numbered, the tags are numbered, and the comments say what number they are.",
    "Trovato renders this through the same templates a real post uses, which is the point: the benchmark measures the real path.",
    "Search finds these posts by their words. Each title has three words from a fixed list, so a search for one of them matches about a twentieth of the site.",
    "Comments are spread over the newest posts first, the way readers spread them, so the front page carries threads.",
    "The last paragraph of a generated post. The next post is one number further and one minute older.",
];

/// The SQL array literal of `values`, quoted.
fn sql_array(values: &[&str]) -> String {
    let quoted: Vec<String> = values
        .iter()
        .map(|v| format!("'{}'", v.replace('\'', "''")))
        .collect();
    format!("ARRAY[{}]", quoted.join(","))
}

/// One phase's timing.
#[derive(Debug, Clone)]
pub struct PhaseReport {
    /// What was written.
    pub name: &'static str,
    /// How many rows.
    pub rows: u64,
    /// How long it took.
    pub seconds: f64,
}

/// What a run did.
#[derive(Debug, Clone, Default)]
pub struct GenerateReport {
    /// Each phase, in order.
    pub phases: Vec<PhaseReport>,
    /// Whether the site was already there and nothing was written.
    pub already_present: bool,
}

impl GenerateReport {
    /// Total seconds.
    pub fn total_seconds(&self) -> f64 {
        self.phases.iter().map(|p| p.seconds).sum()
    }
}

/// The deterministic id of row `n` of `kind`, as SQL over an integer column `n`.
fn id_sql(seed: u64, kind: &str, n: &str) -> String {
    format!("md5('{seed}:{kind}:' || ({n})::text)::uuid")
}

/// The five default media types (`trovato_media`), in the order of
/// [`MEDIA_ROTATION`]'s first use of each.
const MEDIA_TYPES: [&str; 5] = ["image", "document", "video", "audio", "remote_video"];

/// The type of media item `n`, by `(n - 1) % 10`: six images in ten, then
/// one of each other type.
const MEDIA_ROTATION: [&str; 10] = [
    "image",
    "image",
    "image",
    "image",
    "image",
    "image",
    "document",
    "video",
    "audio",
    "remote_video",
];

/// The statement writing media items `$1..=$3` (`$2` the generator's clock)
/// with their one revision each, and for every type on a file source the
/// `file_managed` row it owns (`media_id`, no stored bytes), as a save of the item
/// writes it.
///
/// Item `n` is of type `MEDIA_ROTATION[(n - 1) % 10]`. Counting images
/// alone from 0, image `i` is published with alt text, except when `i % 10`
/// is 3, a published decorative image without alt text, or 7, an unpublished
/// image without alt text and not decorative (the "missing alt text" rows).
/// Each media item is by member `1 + (n * 5) % users`, and every value comes
/// from the seed and `n`.
fn media_sql(seed: u64, users: u64, words: &str) -> String {
    let rotation = sql_array(&MEDIA_ROTATION);
    format!(
        "WITH base AS ( \
           SELECT n, (n - 1) % 10 AS r, ((n - 1) / 10) * 6 + (n - 1) % 10 AS i \
           FROM generate_series($1::bigint, $3::bigint) n \
         ), src AS ( \
           SELECT n, {item_id} AS id, {rev_id} AS rev, {file_id} AS file, {author} AS author, \
             ({rotation})[1 + r] AS type, \
             (ARRAY['jpg','jpg','jpg','jpg','jpg','jpg','pdf','mp4','mp3',''])[1 + r] AS ext, \
             (ARRAY['image/jpeg','image/jpeg','image/jpeg','image/jpeg','image/jpeg', \
                    'image/jpeg','application/pdf','video/mp4','audio/mpeg',''])[1 + r] AS mime, \
             r < 6 AND i % 10 = 3 AS decorative, \
             CASE WHEN r < 6 AND i % 10 = 7 THEN 0 ELSE 1 END AS status, \
             CASE WHEN r < 6 AND i % 10 NOT IN (3, 7) THEN \
               'A generated picture of ' || w[1 + (n * 17 + 3) % 64] || ' and ' \
                 || w[1 + (n * 23 + 7) % 64] END AS alt, \
             1000 + (n * 7919) % 500000 AS filesize, \
             640 + (n * 37) % 1280 AS width, 480 + (n * 53) % 720 AS height, \
             'Media ' || n || ': ' || w[1 + (n * 19) % 64] || ' ' || w[1 + (n * 31 + 9) % 64] \
               AS title, \
             $2::bigint - n * 60 AS created \
           FROM base, (SELECT {words} AS w) lists \
         ), rows AS ( \
           SELECT src.*, CASE WHEN type = 'remote_video' THEN jsonb_build_object( \
               'url', jsonb_build_object('uri', 'https://video.example.invalid/watch/' || n, \
                                         'title', ''), \
               'provider', 'video.example.invalid') \
             ELSE jsonb_strip_nulls(jsonb_build_object( \
               'file', file::text, 'mime', mime, 'filesize', filesize, \
               'width', CASE WHEN type = 'image' THEN width END, \
               'height', CASE WHEN type = 'image' THEN height END, \
               'alt', alt, 'decorative', CASE WHEN decorative THEN true END)) \
             END AS fields \
           FROM src \
         ), rev AS ( \
           INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, log) \
           SELECT rev, id, author, title, status, fields, created, 'generated' FROM rows \
         ), items AS ( \
           INSERT INTO item (id, current_revision_id, type, title, author_id, status, created, \
                             changed, promote, sticky, fields, language, \
                             item_group_id) \
           SELECT id, rev, type, title, author, status, created, created, 0, 0, fields, 'en', id \
           FROM rows \
         ) \
         INSERT INTO file_managed (id, owner_id, filename, uri, filemime, filesize, status, \
                                     created, changed, media_id, width, height) \
           SELECT file, author, 'media-' || n || '.' || ext, \
                  'local://generated/media/' || n || '.' || ext, mime, filesize, 1, created, \
                  created, id, CASE WHEN type = 'image' THEN width END, \
                  CASE WHEN type = 'image' THEN height END \
           FROM rows WHERE type <> 'remote_video'",
        item_id = id_sql(seed, "media", "n"),
        rev_id = id_sql(seed, "media_rev", "n"),
        file_id = id_sql(seed, "media_file", "n"),
        author = id_sql(seed, "user", &format!("1 + (n * 5) % {users}")),
    )
}

/// The tile types (BG15 part 13) in the order tile item `n` takes them, by
/// `(n - 1) % 8`: one of each seeded type in turn.
const TILE_ROTATION: [&str; 8] = [
    "basic",
    "menu",
    "gather_query",
    "language_switcher",
    "user_login",
    "search_form",
    "section_menu",
    "chat",
];

/// The statement writing tile items `$1..=$3` (`$2` the generator's clock),
/// each published on Live with its one revision, of type
/// `TILE_ROTATION[(n - 1) % 8]`, by member `1 + (n * 3) % users`. A basic
/// tile's body is two words in `filtered_html`; a menu tile shows `main`; a
/// gather tile the generated posts' listing, 1 to 10 rows; a section menu
/// needs 2 to 4 sections; a login tile's title is an `h3`; a search form has
/// its own words. Every value comes from the seed and `n`.
fn tiles_sql(seed: u64, users: u64, words: &str) -> String {
    let rotation = sql_array(&TILE_ROTATION);
    format!(
        "WITH src AS ( \
           SELECT n, {item_id} AS id, {rev_id} AS rev, {author} AS author, \
             ({rotation})[1 + (n - 1) % 8] AS type, \
             'Tile ' || n || ': ' || w[1 + (n * 13 + 5) % 64] || ' ' || w[1 + (n * 29 + 1) % 64] \
               AS title, \
             w[1 + (n * 7) % 64] || ' ' || w[1 + (n * 11 + 2) % 64] AS words, \
             $2::bigint - n * 60 AS created \
           FROM generate_series($1::bigint, $3::bigint) n, (SELECT {words} AS w) lists \
         ), rows AS ( \
           SELECT src.*, CASE type \
             WHEN 'basic' THEN jsonb_build_object('body', jsonb_build_object( \
               'value', '<p>' || words || '</p>', 'format', 'filtered_html')) \
             WHEN 'menu' THEN jsonb_build_object('menu', 'main') \
             WHEN 'gather_query' THEN jsonb_build_object('gather', 'blog_listing', \
               'items', 1 + n % 10) \
             WHEN 'user_login' THEN jsonb_build_object('title_heading', 'h3') \
             WHEN 'search_form' THEN jsonb_build_object('search_label', 'Find ' || words, \
               'search_placeholder', words) \
             WHEN 'section_menu' THEN jsonb_build_object('min_sections', 2 + n % 3) \
             ELSE '{{}}'::jsonb END AS fields \
           FROM src \
         ), rev AS ( \
           INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, log) \
           SELECT rev, id, author, title, 1, fields, created, 'generated' FROM rows \
         ) \
         INSERT INTO item (id, current_revision_id, type, title, author_id, status, created, \
                           changed, promote, sticky, fields, language, item_group_id) \
         SELECT id, rev, type, title, author, 1, created, created, 0, 0, fields, 'en', id \
         FROM rows",
        item_id = id_sql(seed, "tile", "n"),
        rev_id = id_sql(seed, "tile_rev", "n"),
        author = id_sql(seed, "user", &format!("1 + (n * 3) % {users}")),
    )
}

/// The statement writing menu links `$1..=$3` (`$2` the generator's clock) in
/// the default site's `main` menu, with their one revision each.
///
/// Link `n` is the first of its ten at the top of the menu, or under that one.
/// It leads to post `1 + (n * 13) % items`, or, for every fourth, to the path
/// `/section-<n>`; every twentieth is disabled. What the links name is indexed
/// afterwards ([`write_row_effects`]): a link's parent may be in another batch.
fn menu_links_sql(options: &GenerateOptions, words: &str) -> String {
    let seed = options.seed;
    format!(
        "WITH rows AS ( \
           SELECT n, {link_id} AS id, {rev_id} AS rev, {author} AS author, \
             'Link ' || n || ': ' || w[1 + (n * 19) % 64] || ' ' || w[1 + (n * 31 + 9) % 64] \
               AS title, \
             CASE WHEN n % 20 = 0 THEN 0 ELSE 1 END AS status, \
             $2::bigint - n * 60 AS created, \
             jsonb_strip_nulls(jsonb_build_object( \
               'link', CASE WHEN n % 4 = 0 THEN jsonb_build_object('uri', '/section-' || n) \
                 ELSE jsonb_build_object('target_item', {post_id}) END, \
               'parent', CASE WHEN n % 10 <> 1 THEN {parent_id} END, \
               'weight', n)) AS fields \
           FROM generate_series($1::bigint, $3::bigint) n, (SELECT {words} AS w) lists \
         ), rev AS ( \
           INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, log) \
           SELECT rev, id, author, title, status, fields, created, 'generated' FROM rows \
         ) \
         INSERT INTO item (id, current_revision_id, type, title, author_id, status, created, \
                           changed, promote, sticky, fields, language, \
                           item_group_id, menu_name) \
         SELECT id, rev, 'menu_link', title, author, status, created, created, 0, 0, fields, \
                'en', id, 'main' \
         FROM rows",
        link_id = id_sql(seed, "menu_link", "n"),
        rev_id = id_sql(seed, "menu_link_rev", "n"),
        author = id_sql(seed, "admin", "0"),
        post_id = id_sql(seed, "item", &format!("1 + (n * 13) % {}", options.items)),
        parent_id = id_sql(seed, "menu_link", "n - (n - 1) % 10"),
    )
}

/// Generate the site described by `options` into `pool`'s database.
///
/// The schema must be migrated and the `trovato_blog` plugin installed and
/// enabled (`AppState::new` does both on a fresh database). The item field
/// indexes are left to the first serve, which fills the copy of every
/// item: [`generate_indexed`] is what `trovato generate` runs.
pub async fn generate(
    pool: &PgPool,
    options: &GenerateOptions,
    admin_password: &str,
    progress: impl Fn(&str) + Send + Sync,
) -> Result<GenerateReport> {
    generate_with(pool, None, options, admin_password, progress).await
}

/// [`generate`], marking the fields `types` and `gather`'s gathers index
/// before it writes an item ([`crate::gather::field_index::prepare`]): the
/// copy trigger writes each item's `filter_values` as it is inserted, so the
/// first serve builds the indexes with nothing to fill.
pub async fn generate_indexed(
    pool: &PgPool,
    types: &crate::content::ContentTypeRegistry,
    gather: &crate::gather::GatherService,
    options: &GenerateOptions,
    admin_password: &str,
    progress: impl Fn(&str) + Send + Sync,
) -> Result<GenerateReport> {
    generate_with(
        pool,
        Some((types, gather)),
        options,
        admin_password,
        progress,
    )
    .await
}

async fn generate_with(
    pool: &PgPool,
    indexes: Option<(
        &crate::content::ContentTypeRegistry,
        &crate::gather::GatherService,
    )>,
    options: &GenerateOptions,
    admin_password: &str,
    progress: impl Fn(&str) + Send + Sync,
) -> Result<GenerateReport> {
    if options.items == 0 {
        bail!("--items must be at least 1");
    }
    // An even number of tags keeps a post's two tags apart: the second is
    // `1 + (11n + 3) % tags` against `1 + 7n % tags`, equal only when
    // `tags` divides the odd `4n + 3`.
    if options.users == 0 || options.tags < 2 || !options.tags.is_multiple_of(2) {
        bail!("--users must be at least 1 and --tags an even number of at least 2");
    }
    if admin_password.chars().count() < 12 {
        bail!("--admin-password must be at least 12 characters");
    }
    // All of them go in one menu, which holds no more.
    if i64::try_from(options.menu_links).unwrap_or(i64::MAX) > crate::content::menu_tree::MAX_LINKS
    {
        bail!(
            "--menu-links must be at most {}, the most links a menu holds",
            crate::content::menu_tree::MAX_LINKS
        );
    }
    let wanted = serde_json::to_value(options)?;
    if already_generated(pool, &wanted).await? {
        return Ok(GenerateReport {
            already_present: true,
            ..GenerateReport::default()
        });
    }
    let has_blog_type: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM item_type_of(NULL, 'blog'))")
            .fetch_one(pool)
            .await?;
    if !has_blog_type {
        bail!(
            "the `blog` item type is missing: install and enable the trovato_blog plugin \
             (`trovato plugin install trovato_blog && trovato plugin enable trovato_blog`)"
        );
    }
    if options.menu_links > 0 {
        // Every site has the menu; one whose setup has not run has no record.
        sqlx::query(
            "INSERT INTO menu (tenant_id, name, label) VALUES ($1, 'main', 'Main menu') \
             ON CONFLICT (tenant_id, name) DO NOTHING",
        )
        .bind(crate::models::tenant::DEFAULT_TENANT_ID)
        .execute(pool)
        .await
        .context("making the main menu")?;
        // The menu takes them all, as deep as they go, or nothing is written;
        // each batch checks again under the lock.
        let mut tx = pool.begin().await?;
        hold_for_links(
            &mut tx,
            "main",
            i64::try_from(options.menu_links)?,
            options.menu_links,
        )
        .await?;
        tx.commit().await?;
    }
    if options.tiles > 0 {
        let tile_types: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM item_types_of(NULL) WHERE kind = 'tile' AND type = ANY($1)",
        )
        .bind(&TILE_ROTATION[..])
        .fetch_one(pool)
        .await?;
        if tile_types != i64::try_from(TILE_ROTATION.len())? {
            bail!("--tiles needs the eight tile types the kernel's migrations install");
        }
    }
    if options.media > 0 {
        let media_types: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM item_types_of(NULL) WHERE kind = 'media' AND type = ANY($1)",
        )
        .bind(&MEDIA_TYPES[..])
        .fetch_one(pool)
        .await?;
        if media_types != i64::try_from(MEDIA_TYPES.len())? {
            bail!(
                "--media needs the five default media types: install and enable the \
                 trovato_media plugin \
                 (`trovato plugin install trovato_media && trovato plugin enable trovato_media`)"
            );
        }
    }

    if let Some((types, gather)) = indexes {
        progress("field indexes");
        crate::gather::field_index::prepare(pool, types, gather)
            .await
            .context("marking the indexed fields before writing")?;
    }

    let mut report = GenerateReport::default();
    let seed = options.seed;
    let now = 1_767_225_600_i64; // 2026-01-01, so dates do not move between runs.

    // Users and the administrator.
    let started = Instant::now();
    progress("users");
    let pass = crate::models::user::hash_password(admin_password)?;
    let members = i64::try_from(options.users)?;
    // The accounts and their `account.created` events in one transaction, the
    // events written by one statement per kind of account: a generated site
    // never holds an account the security log does not know about.
    let mut tx = pool.begin().await?;
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "INSERT INTO users (id, name, pass, mail, status, created, pass_changed) \
         SELECT {id}, 'gen_user_' || n, $1, 'gen_user_' || n || '@example.invalid', 1, \
                to_timestamp($2 - n * 3600), NOW() \
         FROM generate_series(1, $3::bigint) n",
        id = id_sql(seed, "user", "n")
    )))
    .bind(&pass)
    .bind(now)
    .bind(members)
    .execute(&mut *tx)
    .await
    .context("writing users")?;
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "INSERT INTO users (id, name, pass, mail, status, created, pass_changed) \
         VALUES ({id}, 'gen_admin', $1, 'gen_admin@example.invalid', 1, to_timestamp($2), \
                 NOW())",
        id = id_sql(seed, "admin", "0")
    )))
    .bind(&pass)
    .bind(now)
    .execute(&mut *tx)
    .await
    .context("writing the administrator")?;
    // The database held no account but the service ones, so these are the two
    // statements' own: each with its profile.
    sqlx::query(
        "SELECT create_profiles(array_agg(id)) FROM users \
         WHERE service_kind IS NULL AND name LIKE 'gen\\_%'",
    )
    .execute(&mut *tx)
    .await
    .context("writing the profiles")?;
    // The administrator holds the `administrator` role, the one privilege
    // `generate` gives, and the administrator's event says so (`admin`).
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "INSERT INTO user_roles (user_id, role_id) \
         SELECT {id}, id FROM roles \
         WHERE name = 'administrator' AND is_admin AND tenant_id IS NULL",
        id = id_sql(seed, "admin", "0")
    )))
    .execute(&mut *tx)
    .await
    .context("giving the administrator its role")?;
    let created = crate::services::user::account_created_event(Uuid::nil(), None, "generate", true);
    crate::audit::record_for_each_account(
        &mut tx,
        &created,
        // In id order, so each event's `user_id` lands at the end of its
        // index and its foreign key check reads the users index in order:
        // about a tenth less time than in row number order.
        &format!(
            "SELECT {id} FROM generate_series(1, {members}::bigint) n ORDER BY 1",
            id = id_sql(seed, "user", "n")
        ),
    )
    .await
    .context("recording the users in the security log")?;
    crate::audit::record_for_each_account(
        &mut tx,
        &created.detail("admin", true),
        &format!("SELECT {id}", id = id_sql(seed, "admin", "0")),
    )
    .await
    .context("recording the administrator in the security log")?;
    tx.commit().await?;
    report.phases.push(PhaseReport {
        name: "users",
        rows: options.users + 1,
        seconds: started.elapsed().as_secs_f64(),
    });

    // Tags.
    let started = Instant::now();
    progress("tags");
    // Tag items of the flat category `tags` (BG11 part 13), Live, each with
    // its one revision, in one statement: the two foreign keys between them
    // are checked at the end of it, when both rows exist.
    let tag_ids: Vec<uuid::Uuid> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "WITH rows AS ( \
           SELECT {id} AS id, {rev} AS rev, 'Topic ' || n AS title, \
                  jsonb_build_object('weight', 0, 'slug', 'topic-' || n) AS fields \
           FROM generate_series(1, $2::bigint) n \
         ), rev AS ( \
           INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, log) \
           SELECT rev, id, '00000000-0000-0000-0000-000000000000', title, 1, fields, $1, \
                  'generated' FROM rows \
         ) \
         INSERT INTO item (id, current_revision_id, type, title, author_id, status, created, \
                           changed, promote, sticky, fields, language, item_group_id, category_id) \
         SELECT id, rev, 'tag', title, '00000000-0000-0000-0000-000000000000', 1, $1, $1, 0, 0, \
                fields, 'en', id, 'tags' \
         FROM rows RETURNING id",
        id = id_sql(seed, "tag", "n"),
        rev = id_sql(seed, "tag_rev", "n"),
    )))
    .bind(now)
    .bind(i64::try_from(options.tags)?)
    .fetch_all(pool)
    .await
    .context("writing tags")?;
    // Each tag is written as a root: its tap, once.
    for id in tag_ids {
        crate::gather::term_taps::item_inserted(pool, id).await;
    }
    report.phases.push(PhaseReport {
        name: "tags",
        rows: options.tags,
        seconds: started.elapsed().as_secs_f64(),
    });

    // Items with their revisions, in one statement per batch: the two
    // foreign keys between them are checked at the end of the statement, when
    // both rows exist.
    let words = sql_array(&WORDS);
    let paragraphs = sql_array(&PARAGRAPHS);
    let (items, comments) = (options.items, options.comments);
    let item_sql = format!(
        "WITH src AS ( \
           SELECT n, {item_id} AS id, {rev_id} AS rev, \
             {author} AS author, \
             'Post ' || n || ': ' || w[1 + (n * 7) % 64] || ' ' || w[1 + (n * 13 + 5) % 64] \
               || ' ' || w[1 + (n * 29 + 11) % 64] AS title, \
             $2::bigint - n * 60 AS created, \
             jsonb_build_object( \
               'field_body', jsonb_build_object( \
                 'value', '<p>' || p[1 + n % 8] || '</p><p>' || p[1 + (n / 8) % 8] || '</p><p>' \
                   || w[1 + (n * 3) % 64] || ' ' || w[1 + (n * 5 + 1) % 64] || ' ' \
                   || w[1 + (n * 11 + 2) % 64] || '.</p>', \
                 'format', 'filtered_html'), \
               'field_tags', jsonb_build_array(({tag_a})::text, ({tag_b})::text) \
             ) AS fields \
           FROM generate_series($1::bigint, $3::bigint) n, \
                (SELECT {words} AS w, {paragraphs} AS p) lists \
         ), rev AS ( \
           INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, log) \
           SELECT rev, id, author, title, 1, fields, created, 'generated' FROM src \
         ) \
         INSERT INTO item (id, current_revision_id, type, title, author_id, status, created, \
                           changed, promote, sticky, fields, language, \
                           item_group_id) \
         SELECT id, rev, 'blog', title, author, 1, created, created, 0, 0, fields, 'en', \
           id \
         FROM src",
        item_id = id_sql(seed, "item", "n"),
        rev_id = id_sql(seed, "rev", "n"),
        author = id_sql(seed, "user", &format!("1 + n % {}", options.users)),
        tag_a = id_sql(seed, "tag", &format!("1 + (n * 7) % {}", options.tags)),
        tag_b = id_sql(seed, "tag", &format!("1 + (n * 11 + 3) % {}", options.tags)),
    );
    let started = Instant::now();
    run_batches(
        pool,
        "items",
        items,
        options,
        &progress,
        item_sql,
        vec![now],
        None,
    )
    .await
    .context("writing items")?;
    report.phases.push(PhaseReport {
        name: "items (with one revision each)",
        rows: items,
        seconds: started.elapsed().as_secs_f64(),
    });
    write_row_effects(pool, "blog", options, &progress).await?;
    let started = Instant::now();
    let indexed = index_tags(pool, options, &progress).await?;
    if indexed > 0 {
        report.phases.push(PhaseReport {
            name: "tag index and counts",
            rows: indexed,
            seconds: started.elapsed().as_secs_f64(),
        });
    }

    // Comments: comment `n` belongs to post `1 + (n - 1) % items`, so the
    // newest posts have the most, and is a second older than the one before,
    // so a post's first comment is the last of its numbers. Written as the
    // move of the comment table writes them: with the triggers that queue a
    // comment's post for the static index off, for these statements alone, and
    // the counts after.
    if comments > 0 {
        let started = Instant::now();
        let comment_sql = format!(
            "WITH src AS ( \
               SELECT {id} AS id, {rev} AS rev, {item} AS host, {author} AS author, \
                 jsonb_build_object('body', jsonb_build_object( \
                   'value', '<p>Comment ' || n || ' on post ' || (1 + (n - 1) % $3::bigint) || '.</p>', \
                   'format', 'filtered_html')) AS fields, \
                 $2::bigint - n AS created, \
                 {thread} AS thread \
               FROM (SELECT set_config('trovato.comment_move', 'on', true)) quiet, \
                    generate_series($1::bigint, $5::bigint) n \
             ), rev AS ( \
               INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, log) \
               SELECT rev, id, author, '', 1, fields, created, 'generated' FROM src \
             ) \
             INSERT INTO item (id, current_revision_id, type, title, author_id, status, created, \
                               changed, promote, sticky, fields, language, item_group_id, \
                               host_id, thread) \
             SELECT id, rev, 'comment', '', author, 1, created, created, 0, 0, fields, 'en', id, \
                    host, thread \
             FROM src",
            id = id_sql(seed, "comment", "n"),
            rev = id_sql(seed, "comment_rev", "n"),
            item = id_sql(seed, "item", "1 + (n - 1) % $3::bigint"),
            author = id_sql(seed, "user", &format!("1 + (n * 3) % {}", options.users)),
            // Of a post's `total` comments, comment `n` is the one before
            // `(n - 1) / items` others.
            thread = segment_sql(
                "($4::bigint / $3::bigint \
                  + CASE WHEN (n - 1) % $3::bigint < $4::bigint % $3::bigint THEN 1 ELSE 0 END \
                  - (n - 1) / $3::bigint)"
            ),
        );
        run_batches(
            pool,
            "comments",
            comments,
            options,
            &progress,
            comment_sql,
            vec![now, i64::try_from(items)?, i64::try_from(comments)?],
            None,
        )
        .await
        .context("writing comments")?;
        for scope in [crate::aggregate::ALL, crate::aggregate::PUBLIC] {
            sqlx::query(
                "INSERT INTO item_aggregate (name, key, scope, value) \
                 SELECT $1, host_id::text, $2, count(*) FROM item WHERE kind = 1 GROUP BY host_id \
                 ON CONFLICT (name, key, scope) DO UPDATE SET value = EXCLUDED.value",
            )
            .bind(crate::aggregate::COMMENTS)
            .bind(scope)
            .execute(pool)
            .await
            .context("counting comments")?;
        }
        report.phases.push(PhaseReport {
            name: "comments",
            rows: comments,
            seconds: started.elapsed().as_secs_f64(),
        });
    }

    // Media items, each with the file row it owns, in one statement per
    // batch: the foreign keys between the four are checked at its end.
    if options.media > 0 {
        let started = Instant::now();
        run_batches(
            pool,
            "media",
            options.media,
            options,
            &progress,
            media_sql(seed, options.users, &words),
            vec![now],
            None,
        )
        .await
        .context("writing media items")?;
        report.phases.push(PhaseReport {
            name: "media items (with their files)",
            rows: options.media,
            seconds: started.elapsed().as_secs_f64(),
        });
    }

    // Tile items (BG15 part 13), one statement per batch.
    if options.tiles > 0 {
        let started = Instant::now();
        run_batches(
            pool,
            "tiles",
            options.tiles,
            options,
            &progress,
            tiles_sql(seed, options.users, &words),
            vec![now],
            None,
        )
        .await
        .context("writing tile items")?;
        report.phases.push(PhaseReport {
            name: "tile items",
            rows: options.tiles,
            seconds: started.elapsed().as_secs_f64(),
        });
    }

    if options.menu_links > 0 {
        let started = Instant::now();
        run_batches(
            pool,
            "menu links",
            options.menu_links,
            options,
            &progress,
            menu_links_sql(options, &words),
            vec![now],
            Some("main"),
        )
        .await
        .context("writing menu links")?;
        write_row_effects(
            pool,
            crate::content::menu_link_kind::MENU_LINK_TYPE,
            options,
            &progress,
        )
        .await?;
        report.phases.push(PhaseReport {
            name: "menu links",
            rows: options.menu_links,
            seconds: started.elapsed().as_secs_f64(),
        });
    }

    // The site itself, and statistics for the planner.
    let started = Instant::now();
    progress("site settings and ANALYZE");
    for (key, value) in [
        ("installed", serde_json::json!(true)),
        ("site_name", serde_json::json!("Generated site")),
        ("site_front_page", serde_json::json!("/blog")),
        (MARKER, wanted),
    ] {
        crate::models::SiteConfig::set(pool, key, value).await?;
    }
    sqlx::query("ANALYZE users, category_tag, item, item_revision, item_aggregate, file_managed")
        .execute(pool)
        .await?;
    report.phases.push(PhaseReport {
        name: "settings and ANALYZE",
        rows: 0,
        seconds: started.elapsed().as_secs_f64(),
    });
    Ok(report)
}

/// The row side effects of the generated items of type `item_type`
/// ([`crate::content::item_write::apply_row_effects`]), which the batched
/// inserts above do not run: when the type has a unique field, each item claims
/// its values, and when it has a field that names items, each item's references
/// are written, `options.batch` items per transaction. A type with neither (the
/// plugin's own `blog`) costs one read of its definitions.
async fn write_row_effects(
    pool: &PgPool,
    item_type: &str,
    options: &GenerateOptions,
    progress: &(impl Fn(&str) + Send + Sync),
) -> Result<()> {
    let mut conn = pool.acquire().await?;
    let definitions =
        crate::content::file_refs::load_field_definitions(&mut conn, item_type).await?;
    drop(conn);
    if crate::content::unique::unique_fields(&definitions).is_empty()
        && !crate::content::references::has_reference_fields(&definitions)
    {
        return Ok(());
    }
    progress("unique claims and references");
    let batch = i64::try_from(options.batch.max(1))?;
    let mut after: Option<Uuid> = None;
    loop {
        let mut tx = pool.begin().await?;
        let rows: Vec<(Uuid, serde_json::Value)> = sqlx::query_as(
            "SELECT id, fields FROM item WHERE type = $3 AND ($1::uuid IS NULL OR id > $1) \
             ORDER BY id LIMIT $2",
        )
        .bind(after)
        .bind(batch)
        .bind(item_type)
        .fetch_all(&mut *tx)
        .await?;
        let Some(last) = rows.last().map(|r| r.0) else {
            return Ok(());
        };
        for (id, fields) in &rows {
            crate::content::item_write::apply_row_effects(
                &mut tx,
                None,
                Some(crate::content::item_write::ItemRow {
                    id: *id,
                    item_type,
                    fields,
                    // Not judged as a menu link: the batches wrote a tree two
                    // deep, of no more links than a menu holds, under the lock.
                    menu: None,
                }),
                crate::content::item_write::WriteStage::Row,
            )
            .await
            .context("writing the generated items' unique values and references")?;
        }
        tx.commit().await?;
        after = Some(last);
    }
}

/// The tag index rows and `tagged` counts of the generated posts
/// ([`crate::aggregate::tag_index`]), which the batched inserts above do not
/// write: one statement per `options.batch` posts (and one for their counts),
/// not one per post. A `blog` type with no field that holds tags writes none.
/// Returns how many posts were read.
async fn index_tags(
    pool: &PgPool,
    options: &GenerateOptions,
    progress: &(impl Fn(&str) + Send + Sync),
) -> Result<u64> {
    let mut conn = pool.acquire().await?;
    let definitions = crate::content::file_refs::load_field_definitions(&mut conn, "blog").await?;
    drop(conn);
    if !crate::aggregate::tag_index::has_tag_fields(&definitions) {
        return Ok(0);
    }
    progress("tag index");
    let batch = i64::try_from(options.batch.max(1))?;
    let mut after: Option<Uuid> = None;
    let mut read = 0u64;
    loop {
        let mut tx = pool.begin().await?;
        let rows: Vec<(Uuid, serde_json::Value)> = sqlx::query_as(
            "SELECT id, fields FROM item WHERE type = 'blog' AND ($1::uuid IS NULL OR id > $1) \
             ORDER BY id LIMIT $2",
        )
        .bind(after)
        .bind(batch)
        .fetch_all(&mut *tx)
        .await?;
        let Some(last) = rows.last().map(|r| r.0) else {
            return Ok(read);
        };
        let tagged: Vec<(Uuid, std::collections::BTreeSet<Uuid>)> = rows
            .iter()
            .map(|(id, fields)| {
                (
                    *id,
                    crate::aggregate::tag_index::tags_in(fields, &definitions),
                )
            })
            .collect();
        crate::aggregate::tag_index::sync(&mut tx, &tagged)
            .await
            .context("indexing the generated posts' tags")?;
        tx.commit().await?;
        read += rows.len() as u64;
        after = Some(last);
    }
}

/// Whether `wanted` is already generated here. Any other database that is
/// not empty is refused: a different generated site, a run that did not
/// finish (the marker is written last), or a real site.
async fn already_generated(pool: &PgPool, wanted: &serde_json::Value) -> Result<bool> {
    let existing: Option<serde_json::Value> =
        // `site_config`'s key is `(tenant_id, key)`; `SiteConfig::set`
        // writes the network's (default tenant's) row, so read that one.
        sqlx::query_scalar("SELECT value FROM site_config WHERE key = $1 AND tenant_id = $2")
            .bind(MARKER)
            .bind(crate::models::DEFAULT_TENANT_ID)
            .fetch_optional(pool)
            .await?;
    if let Some(existing) = existing {
        if &existing == wanted {
            return Ok(true);
        }
        bail!(
            "this database already holds a generated site ({existing}); generate into an empty one"
        );
    }
    // A migrated database starts with the anonymous user, the service accounts, the default site
    // and the Live stage tag, the tiles of its standard menus and the links of its
    // first menu (items of kinds 6 and 7), and nothing else any of these tables hold.
    let has_content: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM item WHERE kind NOT IN (6, 7)) \
         OR EXISTS (SELECT 1 FROM users WHERE id <> '00000000-0000-0000-0000-000000000000' AND service_kind IS NULL) \
         OR EXISTS (SELECT 1 FROM category_tag WHERE id <> $1) \
         OR EXISTS (SELECT 1 FROM file_managed) \
         OR EXISTS (SELECT 1 FROM tenant WHERE id <> $2)",
    )
    .bind(crate::models::stage::LIVE_STAGE_ID)
    .bind(crate::models::DEFAULT_TENANT_ID)
    .fetch_one(pool)
    .await?;
    if has_content {
        bail!(
            "this database holds content `trovato generate` did not write, or a run that did \
             not finish; generate into an empty database"
        );
    }
    Ok(false)
}

/// SQL for [`crate::content::comment_kind::segment`] of the number `n`, for up
/// to six digits: two billion comments on one post.
fn segment_sql(n: &str) -> String {
    let digit = |power: u64| {
        format!(
            "substr('0123456789abcdefghijklmnopqrstuvwxyz', (({n}) / {power} % 36)::int + 1, 1)"
        )
    };
    let mut sql = String::from("CASE");
    let mut digits = String::new();
    let mut power = 1_u64;
    for length in 1..=6 {
        digits = if digits.is_empty() {
            digit(power)
        } else {
            format!("{} || {digits}", digit(power))
        };
        power *= 36;
        sql.push_str(&format!(
            " WHEN ({n}) < {power} THEN '{length}' || {digits}"
        ));
    }
    sql.push_str(" END");
    sql
}

/// Lock `menu` of the site written now, as every writer of links does, and
/// check that it takes `adding` links more, of the tree `menu_links_sql`
/// writes for `total`: two levels deep, or one for a single link. Under the
/// lock, so no other write fills the menu meanwhile.
async fn hold_for_links(
    conn: &mut sqlx::PgConnection,
    menu: &str,
    adding: i64,
    total: u64,
) -> Result<()> {
    use crate::content::menu_tree::{DEPTH_LIMIT, MAX_LINKS, count_links, locked_menus};
    let held = locked_menus(conn, &[menu]).await?;
    let max_depth = held.first().map_or(1, |(_, depth)| *depth);
    let depth = if total > 1 { 2 } else { 1 };
    if max_depth.clamp(1, DEPTH_LIMIT) < depth {
        bail!("the menu {menu} is {max_depth} level deep, and the links generated are {depth}");
    }
    let have = count_links(conn, crate::tenant_scope::write_tenant(), menu).await?;
    if have + adding > MAX_LINKS {
        bail!(
            "the menu {menu} holds {have} links, and {adding} more would be more than {MAX_LINKS}, \
             the most a menu holds"
        );
    }
    Ok(())
}

/// Run `sql` for every batch of `1..=total`, `options.parallel` statements at
/// a time. The statement's parameters are the batch's first row number, then
/// `extra` in order, then the batch's last row number.
async fn run_batches(
    pool: &PgPool,
    what: &str,
    total: u64,
    options: &GenerateOptions,
    progress: &(impl Fn(&str) + Send + Sync),
    sql: String,
    extra: Vec<i64>,
    menu: Option<&'static str>,
) -> Result<()> {
    // No larger than the work, so the row numbers cannot overflow.
    let batch = options.batch.clamp(1, total.max(1));
    let next = Arc::new(AtomicU64::new(1));
    let done = Arc::new(AtomicU64::new(0));
    let sql = Arc::new(sql);
    let extra = Arc::new(extra);
    let started = Instant::now();
    let mut workers = tokio::task::JoinSet::new();
    for _ in 0..options.parallel.max(1) {
        let (next, done, sql, extra, pool) = (
            next.clone(),
            done.clone(),
            sql.clone(),
            extra.clone(),
            pool.clone(),
        );
        workers.spawn(async move {
            loop {
                let lo = next.fetch_add(batch, Ordering::Relaxed);
                if lo > total {
                    return Ok::<(), anyhow::Error>(());
                }
                let hi = (lo + batch - 1).min(total);
                let mut query = sqlx::query(sqlx::AssertSqlSafe(sql.as_str().to_owned()))
                    .bind(i64::try_from(lo)?);
                for value in extra.iter() {
                    query = query.bind(*value);
                }
                let query = query.bind(i64::try_from(hi)?);
                match menu {
                    // A batch of menu links locks its menu first, as every
                    // writer of links does (`content::menu_tree`).
                    Some(menu) => {
                        let mut tx = pool.begin().await?;
                        hold_for_links(&mut tx, menu, i64::try_from(hi - lo + 1)?, total).await?;
                        query.execute(&mut *tx).await?;
                        tx.commit().await?;
                    }
                    None => {
                        query.execute(&pool).await?;
                    }
                }
                done.fetch_add(hi - lo + 1, Ordering::Relaxed);
            }
        });
    }
    let mut last_report = Instant::now();
    while !workers.is_empty() {
        match tokio::time::timeout(std::time::Duration::from_secs(5), workers.join_next()).await {
            Ok(Some(joined)) => joined.context("a batch worker panicked")??,
            Ok(None) => break,
            Err(_) => {}
        }
        if last_report.elapsed().as_secs() >= 5 {
            last_report = Instant::now();
            let finished = done.load(Ordering::Relaxed);
            let secs = started.elapsed().as_secs_f64().max(0.001);
            #[allow(clippy::cast_precision_loss)]
            let rate = finished as f64 / secs;
            progress(&format!("{what}: {finished} of {total} ({rate:.0} rows/s)"));
        }
    }
    Ok(())
}
