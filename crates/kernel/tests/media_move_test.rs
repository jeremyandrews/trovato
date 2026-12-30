#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The files move into media (BG15 part 5): the `files_into_media` migrations
//! on a database holding what the release before them wrote.
//!
//! A scratch database is migrated to the version before the move (the
//! migrator cut off there), with `trovato_media`'s own migrations and its old
//! `media` content type as that release left them, and one later column that
//! today's `create_site` reads. It is seeded with SQL
//! against that schema: files of every kind, a `media` item with two
//! revisions, items that use files through a `File` field and through an
//! embedded `/files/` path, and roles holding the old permissions. The rest of
//! the migrations then run as an upgrade runs them (`db::run_migrations`), and
//! the tests read what the move left.
//!
//! Requires Postgres (a user allowed to create a database) and Redis. Each
//! test's database is its own and is dropped when the test ends; no stored
//! file is written, the rows name bytes nobody reads.

mod common;

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::path::PathBuf;

use serde_json::{Value, json};
use sqlx::PgPool;
use sqlx::migrate::Migrator;
use trovato_kernel::config::Config;
use trovato_kernel::models::UpdateItem;
use trovato_kernel::state::AppState;
use trovato_kernel::tap::UserContext;
use trovato_test_utils::ScratchDb;
use uuid::Uuid;

/// What the move's file names hold, after the version.
const MOVE: &str = "incompatible_files_into_media";
const NETWORK: Uuid = Uuid::from_u128(0x0193_a5a0_0001_7000_8000_0000_0000_0001);
const LIVE: Uuid = Uuid::from_u128(0x0193_a5a0_0000_7000_8000_0000_0000_0001);

fn migrations_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("migrations")
}

/// The move's migration files, in order.
fn move_files() -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(migrations_dir())
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.file_name().unwrap().to_string_lossy().contains(MOVE))
        .collect();
    files.sort();
    files
}

/// The migrator of the release before the move: every kernel migration but
/// the move's files and what sorts after the first of them.
async fn previous_release() -> Migrator {
    let mut migrator = Migrator::new(migrations_dir().as_path()).await.unwrap();
    let first = move_files().first().map(|p| {
        let name = p.file_name().unwrap().to_string_lossy().to_string();
        name.split('_').next().unwrap().parse::<i64>().unwrap()
    });
    if let Some(first) = first {
        migrator.migrations = Cow::Owned(
            migrator
                .migrations
                .iter()
                .filter(|m| m.version < first)
                .cloned()
                .collect(),
        );
    }
    migrator
}

fn media_migration(name: &str) -> String {
    let path = common::project_root()
        .join("plugins/trovato_media/migrations")
        .join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// A database as the release before the move left it, `trovato_media` enabled.
async fn before_the_move(label: &str, default_types: bool) -> ScratchDb {
    trovato_test_utils::env::load_dotenv();
    let db = ScratchDb::create(label).await;
    let pool = db.pool();
    previous_release().await.run(pool).await.unwrap();
    // The fixture makes its site with today's code, which reads this column.
    // The upgrade adds it again, which changes nothing.
    let column = std::fs::read_dir(migrations_dir())
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| {
            p.to_string_lossy()
                .ends_with("_role_requires_second_factor.sql")
        })
        .expect("the migration that adds the column");
    sqlx::raw_sql(sqlx::AssertSqlSafe(
        std::fs::read_to_string(column).unwrap(),
    ))
    .execute(pool)
    .await
    .unwrap();
    // The type as `tap_item_info` declared it and the registry stored it.
    item_type(
        pool,
        "media",
        "trovato_media",
        json!([
            { "field_name": "field_file", "field_type": "File", "label": "File", "required": true },
            { "field_name": "field_alt_text", "field_type": { "Text": { "max_length": null } }, "label": "Alt Text" },
            { "field_name": "field_caption", "field_type": "TextLong", "label": "Caption" },
            { "field_name": "field_credit", "field_type": { "Text": { "max_length": null } }, "label": "Credit" }
        ]),
    )
    .await;
    let mut files = vec![
        "001_gather_queries.sql",
        "002_url_aliases.sql",
        "003_roles.sql",
        "004_media_full_lens.sql",
    ];
    if default_types {
        files.extend(["005_media_types.sql", "006_image_alt_text_rule.sql"]);
    }
    for file in files {
        sqlx::raw_sql(sqlx::AssertSqlSafe(media_migration(file)))
            .execute(pool)
            .await
            .unwrap_or_else(|e| panic!("{file}: {e}"));
        sqlx::query(
            "INSERT INTO plugin_migration (plugin, migration, applied_at) \
             VALUES ('trovato_media', $1, 1)",
        )
        .bind(format!("migrations/{file}"))
        .execute(pool)
        .await
        .unwrap();
    }
    db
}

async fn item_type(pool: &PgPool, name: &str, plugin: &str, fields: Value) {
    sqlx::query(
        "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
         VALUES ($1, $1, '', true, 'Title', $2, $3)",
    )
    .bind(name)
    .bind(plugin)
    .bind(json!({ "fields": fields }))
    .execute(pool)
    .await
    .unwrap();
}

async fn account(pool: &PgPool, name: &str, tenant: Uuid) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO users (id, name, pass, mail, status, tenant_id) \
         VALUES ($1, $2, '', $2 || '@example.com', 1, $3)",
    )
    .bind(id)
    .bind(name)
    .bind(tenant)
    .execute(pool)
    .await
    .unwrap();
    id
}

async fn site(pool: &PgPool, name: &str) -> Uuid {
    let owner = account(pool, &format!("{name}_owner"), NETWORK).await;
    trovato_kernel::services::tenant_service::create_site(pool, name, name, owner, None, None, None)
        .await
        .unwrap()
        .tenant
        .id
}

/// A site as the release before the move made it, on a database migrated only
/// that far. This release's site creation also copies the network's roles
/// into the site and records each copy in `template_origin` (BG57s4), a table
/// that schema does not have yet, and the release before made no copies. So
/// the tables come from their own migration for the creation, and the copies
/// and the tables then go, leaving what that release left.
async fn site_before_the_move(pool: &PgPool, name: &str) -> Uuid {
    let file = std::fs::read_dir(migrations_dir())
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| {
            p.file_name()
                .unwrap()
                .to_string_lossy()
                .ends_with("_catalogue_and_template_origin.sql")
        })
        .expect("the migration that makes template_origin");
    sqlx::raw_sql(sqlx::AssertSqlSafe(std::fs::read_to_string(&file).unwrap()))
        .execute(pool)
        .await
        .unwrap();
    let tenant = site(pool, name).await;
    sqlx::query(
        "DELETE FROM roles WHERE id IN \
           (SELECT role_id FROM template_origin WHERE tenant_id = $1)",
    )
    .bind(tenant)
    .execute(pool)
    .await
    .unwrap();
    sqlx::raw_sql("DROP TABLE template_origin; DROP TABLE catalogue_definition")
        .execute(pool)
        .await
        .unwrap();
    tenant
}

/// A file as an upload stores it: `status` 1 is permanent, 0 temporary.
struct Seed<'a> {
    name: &'a str,
    mime: &'a str,
    status: i16,
    alt: Option<&'a str>,
    owner: Uuid,
    tenant: Uuid,
}

fn uri(name: &str) -> String {
    format!("local://2026/12/{name}")
}

async fn file(pool: &PgPool, f: Seed<'_>) -> Uuid {
    let id = Uuid::now_v7();
    let image = f.mime.starts_with("image/");
    sqlx::query(
        "INSERT INTO file_managed (id, owner_id, filename, uri, filemime, filesize, status, \
                                   created, changed, alt_text, tenant_id, width, height) \
         VALUES ($1, $2, $3, $4, $5, 1234, $6, 1000, 2000, $7, $8, $9, $9)",
    )
    .bind(id)
    .bind(f.owner)
    .bind(f.name)
    .bind(uri(f.name))
    .bind(f.mime)
    .bind(f.status)
    .bind(f.alt)
    .bind(f.tenant)
    .bind(image.then_some(64))
    .execute(pool)
    .await
    .unwrap();
    id
}

/// An item with one revision per entry of `revisions`, the last one current,
/// and the `file_reference` rows a save writes for `files`.
async fn item(
    pool: &PgPool,
    item_type: &str,
    author: Uuid,
    tenant: Uuid,
    status: i16,
    revisions: &[Value],
    files: &[Uuid],
) -> Uuid {
    let id = Uuid::now_v7();
    let title = format!("{item_type} item");
    sqlx::query(
        "INSERT INTO item (id, type, title, author_id, status, created, changed, fields, tenant_id, \
                           item_group_id) \
         VALUES ($1, $2, $3, $4, $5, 1, 1, $6, $7, $1)",
    )
    .bind(id)
    .bind(item_type)
    .bind(&title)
    .bind(author)
    .bind(status)
    .bind(revisions.last().unwrap())
    .bind(tenant)
    .execute(pool)
    .await
    .unwrap();
    for (n, fields) in revisions.iter().enumerate() {
        sqlx::query(
            "WITH rev AS (INSERT INTO item_revision \
                 (id, item_id, author_id, title, status, fields, created, log, tenant_id) \
                 VALUES (gen_random_uuid(), $1, $2, $3, $4, $5, $6, 'seeded', $7) RETURNING id) \
             UPDATE item SET current_revision_id = (SELECT id FROM rev) WHERE id = $1",
        )
        .bind(id)
        .bind(author)
        .bind(&title)
        .bind(status)
        .bind(fields)
        .bind(1 + i64::try_from(n).unwrap())
        .bind(tenant)
        .execute(pool)
        .await
        .unwrap();
    }
    sqlx::query(
        "INSERT INTO file_reference (file_id, item_id, tenant_id) \
         SELECT f, $2, $3 FROM unnest($1::uuid[]) AS t(f)",
    )
    .bind(files)
    .bind(id)
    .bind(tenant)
    .execute(pool)
    .await
    .unwrap();
    id
}

async fn role(pool: &PgPool, name: &str, permissions: &[&str]) {
    sqlx::query(
        "WITH r AS (INSERT INTO roles (id, name) VALUES (gen_random_uuid(), $1) RETURNING id) \
         INSERT INTO role_permissions (role_id, permission) SELECT r.id, p FROM r, unnest($2::text[]) p",
    )
    .bind(name)
    .bind(permissions)
    .execute(pool)
    .await
    .unwrap();
}

/// The media permissions, old and new, the network role `name` holds.
async fn media_grants(pool: &PgPool, name: &str) -> BTreeSet<String> {
    grants(pool, NETWORK, name)
        .await
        .into_iter()
        .filter(|p| p.contains("media") && !p.contains("remote_video"))
        .collect()
}

/// Everything the role `machine_name` of `tenant` (or of the network) holds.
async fn grants(pool: &PgPool, tenant: Uuid, machine_name: &str) -> BTreeSet<String> {
    sqlx::query_scalar::<_, String>(
        "SELECT p.permission FROM role_permissions p JOIN roles r ON r.id = p.role_id \
         WHERE r.machine_name = $1 AND r.tenant_id IS NOT DISTINCT FROM $2",
    )
    .bind(machine_name)
    .bind((tenant != NETWORK).then_some(tenant))
    .fetch_all(pool)
    .await
    .unwrap()
    .into_iter()
    .collect()
}

fn set(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|n| (*n).to_string()).collect()
}

/// The media item that owns a file, as the move left it.
#[derive(Debug, sqlx::FromRow)]
struct Owner {
    id: Uuid,
    #[sqlx(rename = "type")]
    item_type: String,
    title: String,
    author_id: Uuid,
    status: i16,
    kind: i16,
    tenant_id: Uuid,
    fields: Value,
    revisions: i64,
}

async fn owner(pool: &PgPool, file: Uuid) -> Option<Owner> {
    sqlx::query_as(
        "SELECT i.id, i.type, i.title, i.author_id, i.status, i.kind, i.tenant_id, i.fields, \
                (SELECT count(*) FROM item_revision r WHERE r.item_id = i.id \
                   AND (r.id <> i.current_revision_id OR r.fields = i.fields)) AS revisions \
         FROM file_managed f JOIN item i ON i.id = f.media_id WHERE f.id = $1",
    )
    .bind(file)
    .fetch_optional(pool)
    .await
    .unwrap()
}

/// Every reference row: `(source, target, field, stage, published)`.
type ReferenceRow = (Uuid, Uuid, String, Uuid, bool);

async fn references(pool: &PgPool) -> BTreeSet<ReferenceRow> {
    sqlx::query_as::<_, ReferenceRow>(
        "SELECT source_id, target_id, field, stage_id, source_live_published FROM item_reference",
    )
    .fetch_all(pool)
    .await
    .unwrap()
    .into_iter()
    .collect()
}

/// The server's state on `db`, with no plugins loaded.
async fn state_on(db: &ScratchDb, plugins: &tempfile::TempDir) -> AppState {
    trovato_kernel::tls::install_crypto_provider();
    let mut config = Config::from_env().expect("load the config");
    config.database_url = db.url();
    config.plugins_dirs = vec![plugins.path().to_path_buf()];
    config.templates_dirs = vec![common::project_root().join("templates")];
    config.runtime.static_dirs = vec![common::project_root().join("static")];
    AppState::new(&config)
        .await
        .expect("start on the moved database")
}

/// Run the last of the move's files, its checks, again.
async fn checks_again(pool: &PgPool) -> Result<(), sqlx::Error> {
    let checks = move_files().pop().expect("the move's checks file");
    let sql = std::fs::read_to_string(checks).unwrap();
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
        .execute(pool)
        .await
        .map(|_| ())
}

#[tokio::test(flavor = "multi_thread")]
async fn every_permanent_file_moves_into_one_media_item_and_nothing_is_lost() {
    let db = before_the_move("bg15f_move", true).await;
    let pool = db.pool();
    let old_site = site_before_the_move(pool, "bg15f_before").await;
    // As the release before the move made a site: no role of it has a media
    // permission, nor the author one for the type `media` of that schema, and
    // one of its own types is named like a permission's end.
    sqlx::query(
        "DELETE FROM role_permissions p USING roles r WHERE r.id = p.role_id \
           AND r.tenant_id = $1 AND (p.permission LIKE '% media' \
                OR p.permission IN ('access media overview', 'create media content'))",
    )
    .bind(old_site)
    .execute(pool)
    .await
    .unwrap();
    for name in ["owner", "author"] {
        assert!(
            !grants(pool, old_site, name)
                .await
                .iter()
                .any(|p| p.contains("media")),
            "{name} before the move"
        );
    }
    sqlx::query(
        "INSERT INTO site_item_type (tenant_id, type, label) VALUES ($1, 'comments', 'Comments')",
    )
    .bind(old_site)
    .execute(pool)
    .await
    .unwrap();
    let ann = account(pool, "bg15f_ann", NETWORK).await;

    let seed = |name, mime, alt| Seed {
        name,
        mime,
        status: 1,
        alt,
        owner: ann,
        tenant: NETWORK,
    };
    let described = file(
        pool,
        seed("harbour.jpg", "image/jpeg", Some("Boats at dawn")),
    )
    .await;
    let decorative = file(pool, seed("swirl.png", "image/png", Some(""))).await;
    let undescribed = file(pool, seed("img_0042.webp", "image/webp", None)).await;
    let document = file(pool, seed("minutes.pdf", "application/pdf", None)).await;
    let video = file(pool, seed("tour.mp4", "video/mp4", None)).await;
    let audio = file(pool, seed("talk.mp3", "audio/mpeg", None)).await;
    let embedded = file(pool, seed("inline.png", "image/png", Some("In the text"))).await;
    let staged = file(pool, seed("staged.pdf", "application/pdf", None)).await;
    let first_cut = file(pool, seed("first-cut.jpg", "image/jpeg", None)).await;
    let final_cut = file(pool, seed("final-cut.jpg", "image/jpeg", None)).await;
    let hidden_cut = file(pool, seed("hidden-cut.jpg", "image/jpeg", None)).await;
    let temporary = file(
        pool,
        Seed {
            status: 0,
            ..seed("abandoned.jpg", "image/jpeg", None)
        },
    )
    .await;
    let on_site = file(
        pool,
        Seed {
            tenant: old_site,
            owner: account(pool, "bg15f_site_ann", old_site).await,
            ..seed("site.pdf", "application/pdf", None)
        },
    )
    .await;

    // The old `media` content item, whose file was replaced in its second
    // revision.
    let media = item(
        pool,
        "media",
        ann,
        NETWORK,
        1,
        &[
            json!({ "field_file": first_cut.to_string(), "field_alt_text": "First" }),
            json!({ "field_file": final_cut.to_string(), "field_alt_text": "Final" }),
        ],
        &[final_cut],
    )
    .await;
    let media_before: Vec<(Uuid, Value, String)> = sqlx::query_as(
        "SELECT id, fields, title FROM item_revision WHERE item_id = $1 ORDER BY id",
    )
    .bind(media)
    .fetch_all(pool)
    .await
    .unwrap();

    item_type(
        pool,
        "bg15f_page",
        "core",
        json!([
            { "field_name": "field_files", "field_type": "File", "label": "Files", "cardinality": -1 },
            { "field_name": "field_media", "field_type": { "RecordReference": "media" }, "label": "Media" },
            { "field_name": "field_body", "field_type": "TextLong", "label": "Body" }
        ]),
    )
    .await;
    let page_fields = json!({
        "field_files": [described.to_string(), document.to_string(), "not-a-uuid", temporary.to_string()],
        "field_media": { "target_id": media.to_string() },
        "field_body": { "format": "filtered_html", "value": format!(
            "<p><img src=\"/files/{0}\"> and <a href=\"/files/{0}\">again</a>, /files/no/such.png</p>",
            uri("inline.png").strip_prefix("local://").unwrap()
        ) },
        // Block editors nest their strings; the storage URI counts too.
        "undeclared": [{ "data": { "file": uri("tour.mp4") } }],
    });
    let page = item(
        pool,
        "bg15f_page",
        ann,
        NETWORK,
        1,
        std::slice::from_ref(&page_fields),
        &[described, document, embedded, video],
    )
    .await;
    // A published page shows a media item that is still a draft: its file was
    // not the visitor's to read, and must not become so.
    let hidden = item(
        pool,
        "media",
        ann,
        NETWORK,
        0,
        &[json!({ "field_file": hidden_cut.to_string() })],
        &[hidden_cut],
    )
    .await;
    let teaser = item(
        pool,
        "bg15f_page",
        ann,
        NETWORK,
        1,
        &[json!({ "field_media": hidden.to_string() })],
        &[],
    )
    .await;
    // A draft's use is a use, and not a published one.
    let draft = item(
        pool,
        "bg15f_page",
        ann,
        NETWORK,
        0,
        &[json!({ "field_files": undescribed.to_string() })],
        &[undescribed],
    )
    .await;
    // A stage's pending revision holds its own references.
    let stage = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO category_tag (id, category_id, label, created, changed) \
         SELECT $1, category_id, 'bg15f', 1, 1 FROM category_tag WHERE id = $2",
    )
    .bind(stage)
    .bind(LIVE)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "WITH rev AS (INSERT INTO item_revision \
             (id, item_id, author_id, title, status, fields, created, stage_id) \
             VALUES (gen_random_uuid(), $1, $2, 'staged', 1, $3, 9, $4) RETURNING id) \
         INSERT INTO stage_item_revision (stage_id, item_id, revision_id, staged_at) \
         SELECT $4, $1, id, 9 FROM rev",
    )
    .bind(page)
    .bind(ann)
    .bind(json!({ "field_files": staged.to_string() }))
    .bind(stage)
    .execute(pool)
    .await
    .unwrap();

    role(pool, "bg15f_viewer", &["view media content"]).await;
    role(pool, "bg15f_creator", &["create media content"]).await;
    role(pool, "bg15f_editor", &["edit media content"]).await;
    role(pool, "bg15f_deleter", &["delete media content"]).await;
    role(pool, "bg15f_files", &["access files"]).await;
    role(pool, "bg15f_writer", &["create bg15f_page content"]).await;
    role(pool, "bg15f_reviser", &["edit any bg15f_page"]).await;
    role(
        pool,
        "bg15f_reader",
        &["access content", "edit own comments"],
    )
    .await;

    // The upgrade.
    trovato_kernel::db::run_migrations(pool).await.unwrap();

    // Every permanent file is owned once; a temporary upload is not.
    let unowned: Vec<String> = sqlx::query_scalar(
        "SELECT filename FROM file_managed WHERE status = 1 AND media_id IS NULL ORDER BY 1",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(
        unowned,
        Vec::<String>::new(),
        "permanent files with no media item"
    );
    assert!(
        owner(pool, temporary).await.is_none(),
        "a temporary file moved"
    );
    let holders: Vec<(String, i64)> = sqlx::query_as(
        "SELECT f.filename::text, count(i.id) FROM file_managed f \
         JOIN item i ON i.kind = 5 AND f.id::text IN (i.fields ->> 'file', i.fields ->> 'field_file') \
         GROUP BY 1 HAVING count(i.id) <> 1",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(holders, vec![], "files held by more than one media item");

    // Type, title, author, alt text, decorative and status of the new items.
    for (id, item_type, title, status, alt, is_decorative) in [
        (
            described,
            "image",
            "harbour.jpg",
            1,
            Some("Boats at dawn"),
            None,
        ),
        (decorative, "image", "swirl.png", 0, None, Some(true)),
        (undescribed, "image", "img_0042.webp", 0, None, None),
        (document, "document", "minutes.pdf", 1, None, None),
        (video, "video", "tour.mp4", 1, None, None),
        (audio, "audio", "talk.mp3", 1, None, None),
        (
            embedded,
            "image",
            "inline.png",
            1,
            Some("In the text"),
            None,
        ),
    ] {
        let owner = owner(pool, id).await.unwrap();
        assert_eq!(owner.item_type, item_type, "{title}");
        assert_eq!(owner.title, title);
        assert_eq!(owner.author_id, ann, "{title}: authored by the uploader");
        assert_eq!(owner.status, status, "{title}: status");
        assert_eq!(owner.kind, 5, "{title}: kind");
        assert_eq!(
            owner.revisions, 1,
            "{title}: one revision, what the item holds"
        );
        assert_eq!(
            owner.fields.get("alt").and_then(Value::as_str),
            alt,
            "{title}"
        );
        assert_eq!(
            owner.fields.get("decorative").and_then(Value::as_bool),
            is_decorative,
            "{title}"
        );
        assert_eq!(owner.fields["file"], json!(id.to_string()));
        assert_eq!(owner.fields["filesize"], json!(1234));
        assert_eq!(
            owner.fields.get("width").and_then(Value::as_i64),
            (item_type == "image").then_some(64),
            "{title}"
        );
    }
    assert_eq!(owner(pool, on_site).await.unwrap().tenant_id, old_site);

    // The old media item: same id, type and revisions, of kind media.
    let converted = owner(pool, final_cut).await.unwrap();
    assert_eq!(converted.id, media);
    assert_eq!(converted.item_type, "media");
    assert_eq!(converted.kind, 5);
    assert_eq!(converted.status, 1);
    assert_eq!(
        owner(pool, first_cut).await.unwrap().id,
        media,
        "an earlier revision's file is the same media item's"
    );
    let media_after: Vec<(Uuid, Value, String)> = sqlx::query_as(
        "SELECT id, fields, title FROM item_revision WHERE item_id = $1 ORDER BY id",
    )
    .bind(media)
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(media_after, media_before, "the revisions are as they were");
    let (kind, settings): (String, Value) =
        sqlx::query_as("SELECT kind, settings FROM item_type WHERE type = 'media'")
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(kind, "media");
    assert_eq!(
        settings["media"],
        json!({ "source": "file", "source_field": "field_file" })
    );
    trovato_kernel::content::media::check_type_settings("media", &settings).unwrap();
    let names: Vec<&str> = settings["fields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["field_name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "field_file",
            "field_alt_text",
            "field_caption",
            "field_credit",
            "decorative",
            "mime",
            "filesize"
        ]
    );
    assert_eq!(
        settings["rules"],
        json!([{ "required_when": { "field": "field_alt_text", "when": [
            { "field": "decorative", "equals": "" },
            { "field": "status", "equals": "1" }
        ] } }])
    );

    // The references: a File field, an embedded path, a reference to the old
    // media item, a draft's and a stage's.
    let of = |f: Uuid| async move { owner(pool, f).await.unwrap().id };
    let wanted: BTreeSet<ReferenceRow> = [
        (page, of(described).await, "field_files", LIVE, true),
        (page, of(document).await, "field_files", LIVE, true),
        (page, of(embedded).await, "field_body", LIVE, true),
        (page, of(video).await, "undeclared", LIVE, true),
        (page, media, "field_media", LIVE, true),
        (teaser, hidden, "field_media", LIVE, true),
        (draft, of(undescribed).await, "field_files", LIVE, false),
        (page, of(staged).await, "field_files", stage, false),
    ]
    .into_iter()
    .map(|(s, t, f, g, p)| (s, t, f.to_string(), g, p))
    .collect();
    assert_eq!(references(pool).await, wanted);

    // The permissions, renamed and granted.
    assert_eq!(media_grants(pool, "bg15f_viewer").await, set(&[]));
    assert_eq!(
        media_grants(pool, "bg15f_creator").await,
        set(&["create media"])
    );
    assert_eq!(
        media_grants(pool, "bg15f_editor").await,
        set(&["edit any media"])
    );
    assert_eq!(
        media_grants(pool, "bg15f_deleter").await,
        set(&["delete any media"])
    );
    assert_eq!(
        media_grants(pool, "media_admin").await,
        set(&["create media", "edit any media", "delete any media"])
    );
    assert_eq!(
        media_grants(pool, "bg15f_files").await,
        set(&[
            "access media overview",
            "create media",
            "edit own media",
            "delete own media"
        ])
    );
    for name in ["bg15f_writer", "bg15f_reviser"] {
        assert_eq!(
            media_grants(pool, name).await,
            set(&["create media", "edit own media"]),
            "{name}"
        );
    }
    assert_eq!(
        media_grants(pool, "bg15f_reader").await,
        set(&[]),
        "`edit own comments` writes no content here, whatever a site names its types"
    );
    let old: i64 =
        sqlx::query_scalar("SELECT count(*) FROM role_permissions WHERE permission = ANY($1)")
            .bind(
                &[
                    "view media content",
                    "create media content",
                    "edit media content",
                    "delete media content",
                ][..],
            )
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(old, 0, "no role holds an old media permission");

    // An existing site's roles, and those of a site made after the move.
    let new_site = site(pool, "bg15f_after").await;
    for tenant in [old_site, new_site] {
        let author = set(&[
            "access media overview",
            "create media",
            "edit own media",
            "delete own media",
        ]);
        let mut of_owner = author.clone();
        of_owner.extend(set(&[
            "edit any media",
            "delete any media",
            "administer media",
        ]));
        for (role, wanted) in [("author", author), ("owner", of_owner)] {
            let held = grants(pool, tenant, role).await;
            assert!(
                held.is_superset(&wanted),
                "{role} of {tenant} holds {held:?}"
            );
        }
    }
    assert_eq!(
        grants(pool, old_site, "owner").await,
        grants(pool, new_site, "owner").await,
        "an existing owner holds what a new one does"
    );
    // A new site's author starts with the content types there are then: the
    // one added after the old site was made is not its author's.
    let mut author = grants(pool, old_site, "author").await;
    assert!(author.insert("create bg15f_page content".to_string()));
    assert_eq!(author, grants(pool, new_site, "author").await);

    // The public grid is gone.
    let left: (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM gather_query WHERE query_id = 'media_browser'), \
                (SELECT count(*) FROM url_alias WHERE alias = '/media')",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(left, (0, 0), "the media_browser gather and its alias");

    // The checks run again, and find what is wrong when something is.
    checks_again(pool)
        .await
        .expect("the checks pass a second time");
    sqlx::query("UPDATE file_managed SET media_id = NULL WHERE id = $1")
        .bind(document)
        .execute(pool)
        .await
        .unwrap();
    let refused = checks_again(pool)
        .await
        .expect_err("a file with no owner fails the checks");
    assert!(
        refused.to_string().contains("1 permanent file"),
        "{refused}"
    );
    sqlx::query("UPDATE file_managed SET media_id = (SELECT id FROM item WHERE fields ->> 'file' = $1::text) WHERE id = $1")
        .bind(document)
        .execute(pool)
        .await
        .unwrap();

    // The guards the move lifted for itself hold again, setting or not.
    let mut conn = pool.acquire().await.unwrap();
    for guarded in [
        "UPDATE item_type SET kind = 'content' WHERE type = 'media'",
        "UPDATE item SET type = 'bg15f_page' WHERE type = 'media'",
    ] {
        sqlx::query("SELECT set_config('trovato.media_move', 'on', false)")
            .execute(&mut *conn)
            .await
            .unwrap();
        let refused = sqlx::query(guarded).execute(&mut *conn).await;
        assert!(refused.is_err(), "{guarded}");
    }
    drop(conn);

    // The release before the move does not serve on this schema.
    let mut conn = pool.acquire().await.unwrap();
    let report = trovato_kernel::migrate::Report::read(
        &mut conn,
        &previous_release().await,
        &Default::default(),
    )
    .await
    .unwrap();
    assert!(
        !report.ready(),
        "the previous binary must refuse this schema"
    );
    // Every migration of the move, and the one that drops the old tables; later
    // incompatible ones are other changes' own.
    let of_files = report
        .problems()
        .iter()
        .filter(|problem| {
            problem.contains("incompatible files into media")
                || problem.contains("incompatible drop file reference")
        })
        .count();
    assert_eq!(of_files, 4, "{:?}", report.problems());
    drop(conn);

    // What a visitor could read through the page they still can, whatever the
    // media item's status, and nothing they could not.
    let plugins = tempfile::tempdir().unwrap();
    let state = state_on(&db, &plugins).await;
    let mut visitor = UserContext::anonymous();
    visitor.permissions = vec!["access content".to_string()];
    for (name, seen) in [
        ("harbour.jpg", true),
        ("minutes.pdf", true),
        ("inline.png", true),
        ("tour.mp4", true),
        ("final-cut.jpg", true),
        ("hidden-cut.jpg", false),
        ("img_0042.webp", false),
        ("swirl.png", false),
        ("staged.pdf", false),
    ] {
        assert_eq!(
            state
                .items()
                .can_serve_file(&uri(name), &visitor)
                .await
                .unwrap(),
            seen,
            "{name} to a visitor"
        );
    }
    let uploader = UserContext::authenticated(ann, vec!["access content".to_string()]);
    assert!(
        state
            .items()
            .can_serve_file(&uri("swirl.png"), &uploader)
            .await
            .unwrap(),
        "an uploader keeps reading a file no item uses"
    );

    // The rows are the ones the kernel itself writes: a rebuild changes none,
    // and a later save keeps the embedded one.
    trovato_kernel::content::references::rebuild_sites(pool, None)
        .await
        .unwrap();
    assert_eq!(
        references(pool).await,
        wanted,
        "a rebuild finds the same rows"
    );
    let admin = UserContext::administrator(ann, vec!["administer site".to_string()]);
    let mut fields = page_fields.clone();
    fields["field_media"] = Value::Null;
    fields["field_files"] = json!([
        described.to_string(),
        document.to_string(),
        temporary.to_string()
    ]);
    state
        .items()
        .update(
            page,
            UpdateItem {
                title: None,
                status: None,
                promote: None,
                sticky: None,
                fields: Some(fields),
                log: None,
                stage_id: None,
                author_id: None,
                created: None,
            },
            &admin,
        )
        .await
        .expect("save the page")
        .expect("the page");
    let mut kept = wanted.clone();
    kept.retain(|row| row.1 != media);
    // The save makes the temporary file it names permanent, and its media item.
    let now = owner(pool, temporary)
        .await
        .expect("the save adopts the upload");
    kept.insert((page, now.id, "field_files".to_string(), LIVE, true));
    assert_eq!(
        references(pool).await,
        kept,
        "a save keeps the embedded paths' rows"
    );
}

/// What the move must not assume: that the five default types exist, that
/// their names are free, that a file has one media item only, or that the
/// uploader's account is the site's.
#[tokio::test(flavor = "multi_thread")]
async fn the_move_makes_the_types_it_needs_and_leaves_a_sites_own_alone() {
    let db = before_the_move("bg15f_names", false).await;
    let pool = db.pool();
    let tenant = site_before_the_move(pool, "bg15f_names").await;
    let ann = account(pool, "bg15f_ann", NETWORK).await;
    // A content type of the site's own already uses one of the names, and a
    // hosted site has its own `audio`.
    item_type(
        pool,
        "document",
        "core",
        json!([{ "field_name": "field_pdf", "field_type": "File", "label": "PDF" }]),
    )
    .await;
    sqlx::query(
        "INSERT INTO site_item_type (tenant_id, type, label) VALUES ($1, 'audio', 'Audio')",
    )
    .bind(tenant)
    .execute(pool)
    .await
    .unwrap();
    let seed = |name, mime| Seed {
        name,
        mime,
        status: 1,
        alt: None,
        owner: ann,
        tenant: NETWORK,
    };
    let pdf = file(pool, seed("report.pdf", "application/pdf")).await;
    let song = file(pool, seed("song.ogg", "audio/ogg")).await;
    let picture = file(pool, seed("picture.png", "IMAGE/PNG")).await;
    let shared = file(pool, seed("shared.png", "image/png")).await;
    // Uploaded to a site by a network account, which cannot be an author there.
    let foreign = file(
        pool,
        Seed {
            tenant,
            ..seed("foreign.pdf", "application/pdf")
        },
    )
    .await;
    let page = item(
        pool,
        "document",
        ann,
        NETWORK,
        1,
        &[json!({ "field_pdf": pdf.to_string() })],
        &[pdf],
    )
    .await;
    let holding = json!({ "field_file": shared.to_string() });
    let first = item(
        pool,
        "media",
        ann,
        NETWORK,
        1,
        std::slice::from_ref(&holding),
        &[shared],
    )
    .await;
    let second = item(pool, "media", ann, NETWORK, 1, &[holding], &[shared]).await;

    trovato_kernel::db::run_migrations(pool).await.unwrap();

    for (id, wanted) in [
        (pdf, "media_document"),
        (foreign, "media_document"),
        (song, "media_audio"),
        (picture, "image"),
    ] {
        let owner = owner(pool, id).await.unwrap();
        assert_eq!(owner.item_type, wanted);
        assert_eq!(owner.kind, 5);
    }
    let owner_of_foreign = owner(pool, foreign).await.unwrap();
    assert_eq!(owner_of_foreign.tenant_id, tenant);
    let system: Uuid =
        sqlx::query_scalar("SELECT id FROM users WHERE tenant_id = $1 AND service_kind = 'system'")
            .bind(tenant)
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(owner_of_foreign.author_id, system);
    let kind: i16 = sqlx::query_scalar("SELECT kind FROM item WHERE id = $1")
        .bind(page)
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(kind, 0, "the site's own `document` items stay content");
    // Two media items named one file: the first owns it, both are media.
    assert_eq!(owner(pool, shared).await.unwrap().id, first);
    let kind: i16 = sqlx::query_scalar("SELECT kind FROM item WHERE id = $1")
        .bind(second)
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(kind, 5);

    // `trovato_media`'s own later migrations find its types there and add
    // nothing twice.
    let rules = |name: &'static str| async move {
        sqlx::query_scalar::<_, Value>("SELECT settings -> 'rules' FROM item_type WHERE type = $1")
            .bind(name)
            .fetch_one(pool)
            .await
            .unwrap()
    };
    let before = rules("image").await;
    assert_eq!(before.as_array().unwrap().len(), 1);
    for file in ["005_media_types.sql", "006_image_alt_text_rule.sql"] {
        sqlx::raw_sql(sqlx::AssertSqlSafe(media_migration(file)))
            .execute(pool)
            .await
            .unwrap();
    }
    assert_eq!(rules("image").await, before);
}

/// The release before the move gave a file a media item of its own whenever an
/// old `media` item holding it was saved. The `media` item takes the file back,
/// that one goes, and every old item is still saved. The move runs here one
/// row at a time, is started again, and leaves no reference nothing holds.
#[tokio::test(flavor = "multi_thread")]
async fn old_media_items_take_their_files_back_and_still_save() {
    let db = before_the_move("bg15f_back", true).await;
    let pool = db.pool();
    let ann = account(pool, "bg15f_ann", NETWORK).await;
    let picture = |name| Seed {
        name,
        mime: "image/png",
        status: 1,
        alt: None,
        owner: ann,
        tenant: NETWORK,
    };
    let old = |id: Uuid| json!({ "field_file": id.to_string(), "field_alt_text": "Words" });
    let adopted = file(pool, picture("adopted.png")).await;
    let edited = file(pool, picture("edited.png")).await;
    let shared = file(pool, picture("shared.png")).await;
    let logo = file(pool, picture("logo.png")).await;
    let hidden = file(pool, picture("hidden.png")).await;
    let malformed = file(pool, picture("malformed.png")).await;

    let mut items = Vec::new();
    for id in [adopted, edited, shared, shared, logo] {
        items.push(item(pool, "media", ann, NETWORK, 1, &[old(id)], &[id]).await);
    }
    let secret = item(pool, "media", ann, NETWORK, 0, &[old(hidden)], &[hidden]).await;
    let broken = item(
        pool,
        "media",
        ann,
        NETWORK,
        1,
        &[json!({ "field_file": format!("{{{malformed}") })],
        &[],
    )
    .await;
    // What the earlier release made: untouched, given words since, and chosen
    // as a site's image.
    let mut made = Vec::new();
    for (id, fields) in [
        (adopted, json!({ "file": adopted.to_string() })),
        (edited, json!({ "file": edited.to_string(), "alt": "Mine" })),
        (logo, json!({ "file": logo.to_string() })),
    ] {
        let revisions = vec![fields; if id == edited { 2 } else { 1 }];
        let owner = item(pool, "image", ann, NETWORK, 0, &revisions, &[id]).await;
        sqlx::query("UPDATE file_managed SET media_id = $1 WHERE id = $2")
            .bind(owner)
            .bind(id)
            .execute(pool)
            .await
            .unwrap();
        made.push(owner);
    }
    sqlx::query("INSERT INTO site_config (key, value) VALUES ('theme_settings.stock', $1)")
        .bind(json!({ "values": { "logo": made[2].to_string() } }))
        .execute(pool)
        .await
        .unwrap();

    item_type(
        pool,
        "bg15f_page",
        "core",
        json!([
            { "field_name": "field_files", "field_type": "File", "label": "Files", "cardinality": -1 },
            { "field_name": "field_media", "field_type": { "RecordReference": "media" }, "label": "Media" }
        ]),
    )
    .await;
    let page = item(
        pool,
        "bg15f_page",
        ann,
        NETWORK,
        1,
        &[json!({
            "field_files": [adopted.to_string()],
            "field_media": format!("{{{secret}")
        })],
        &[adopted],
    )
    .await;
    // The rows as they were, and one the page's values no longer hold.
    for (target, field) in [(made[0], "field_files"), (secret, "field_media")] {
        sqlx::query(
            "INSERT INTO item_reference (target_id, source_id, field, stage_id, \
                                         source_live_published, tenant_id) \
             VALUES ($1, $2, $3, $4, true, $5)",
        )
        .bind(target)
        .bind(page)
        .bind(field)
        .bind(LIVE)
        .bind(NETWORK)
        .execute(pool)
        .await
        .unwrap();
    }

    // The first file, then the move in batches of one, then the whole upgrade,
    // which runs the move again.
    let mut first = Migrator::new(
        common::project_root()
            .join("crates/kernel/migrations")
            .as_path(),
    )
    .await
    .unwrap();
    let version: i64 = move_files()[0]
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| n.split('_').next())
        .and_then(|n| n.parse().ok())
        .unwrap();
    first.migrations = Cow::Owned(
        first
            .migrations
            .iter()
            .filter(|m| m.version <= version)
            .cloned()
            .collect(),
    );
    first.run(pool).await.unwrap();
    sqlx::raw_sql("CALL files_into_media(1)")
        .execute(pool)
        .await
        .unwrap();
    trovato_kernel::db::run_migrations(pool).await.unwrap();

    assert_eq!(owner(pool, adopted).await.unwrap().id, items[0]);
    assert_eq!(
        owner(pool, edited).await.unwrap().id,
        made[1],
        "someone's work stays"
    );
    assert_eq!(owner(pool, shared).await.unwrap().id, items[2]);
    assert_eq!(
        owner(pool, logo).await.unwrap().id,
        made[2],
        "a site's logo stays"
    );
    assert_ne!(
        owner(pool, malformed).await.unwrap().id,
        broken,
        "a value the kernel reads as no id names no file"
    );
    let left: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM item WHERE id = ANY($1) ORDER BY id")
        .bind(&made)
        .fetch_all(pool)
        .await
        .unwrap();
    assert_eq!(left, made[1..], "only the untouched one goes");
    let wanted: BTreeSet<ReferenceRow> =
        [(page, items[0], "field_files".to_string(), LIVE, true)].into();
    let of_page = async || -> BTreeSet<ReferenceRow> {
        references(pool)
            .await
            .into_iter()
            .filter(|r| r.0 == page)
            .collect()
    };
    assert_eq!(of_page().await, wanted, "a row nothing holds goes");

    let plugins = tempfile::tempdir().unwrap();
    let state = state_on(&db, &plugins).await;
    let mut visitor = UserContext::anonymous();
    visitor.permissions = vec!["access content".to_string()];
    let secret_item = state.items().load(secret).await.unwrap().unwrap();
    assert!(
        !state
            .items()
            .check_access(&secret_item, "view", &visitor)
            .await
            .unwrap(),
        "a draft no page uses is not shown"
    );
    trovato_kernel::content::references::rebuild_sites(pool, None)
        .await
        .unwrap();
    assert_eq!(of_page().await, wanted, "a rebuild agrees");

    // Every old item is saved with the file it has; a new one may not take it.
    let admin = UserContext::administrator(ann, vec!["administer site".to_string()]);
    let ids = [adopted, edited, shared, shared, logo];
    for (id, held) in items.iter().zip(ids) {
        let mut fields = old(held);
        fields["field_caption"] = json!("A caption");
        state
            .items()
            .update(
                *id,
                UpdateItem {
                    title: None,
                    status: None,
                    promote: None,
                    sticky: None,
                    fields: Some(fields),
                    log: None,
                    stage_id: None,
                    author_id: None,
                    created: None,
                },
                &admin,
            )
            .await
            .unwrap_or_else(|e| panic!("save {id}: {e:#}"))
            .expect("the media item");
    }
    assert_eq!(
        owner(pool, shared).await.unwrap().id,
        items[2],
        "the owner stays"
    );
    let refused = state
        .items()
        .update(
            secret,
            UpdateItem {
                title: None,
                status: None,
                promote: None,
                sticky: None,
                fields: Some(old(shared)),
                log: None,
                stage_id: None,
                author_id: None,
                created: None,
            },
            &admin,
        )
        .await;
    assert!(refused.is_err(), "a file the item never held is another's");
}

/// A database with no files gains no media types from the kernel, and one that
/// installs `trovato_media` after the move gets no public grid and no old
/// permission from it.
#[tokio::test(flavor = "multi_thread")]
async fn a_fresh_install_has_no_grid_and_no_old_permission() {
    let db = ScratchDb::create("bg15f_fresh").await;
    let pool = db.pool();
    trovato_kernel::db::run_migrations(pool).await.unwrap();
    let types: i64 = sqlx::query_scalar("SELECT count(*) FROM item_type WHERE kind = 'media'")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(types, 0, "a database with no files needs no media types");

    let dir = common::project_root().join("plugins/trovato_media");
    let info = trovato_kernel::plugin::PluginInfo::parse(&dir.join("trovato_media.info.toml"))
        .expect("the plugin's manifest");
    trovato_kernel::plugin::migration::run_plugin_migrations(pool, "trovato_media", &info, &dir)
        .await
        .unwrap();
    let left: (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM gather_query WHERE query_id = 'media_browser'), \
                (SELECT count(*) FROM url_alias WHERE alias = '/media')",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(left, (0, 0));
    assert_eq!(
        media_grants(pool, "media_admin").await,
        set(&["create media", "edit any media", "delete any media"])
    );
}
