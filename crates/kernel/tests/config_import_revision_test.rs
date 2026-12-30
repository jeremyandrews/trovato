#![allow(clippy::unwrap_used, clippy::expect_used)]
//! A config import never loses an item's words (BG167a): every item it creates
//! or changes gets a version, an item it leaves as it was gets none, and the
//! words of a row that no version holds are kept as one before they are
//! overwritten.
//!
//! Each test has a database of its own, a copy of a migrated template, because
//! the repair (`versions_for_item_words`) walks every item of a database: on a
//! shared one it would touch the rows of whatever else runs.
//!
//! Requires Postgres (a user allowed to create a database) and Redis.

mod common;

use std::sync::Arc;

use serde_json::{Value, json};
use sqlx::PgPool;
use trovato_kernel::config::Config;
use trovato_kernel::config_storage::DirectConfigStorage;
use trovato_kernel::config_storage::yaml::import_config;
use trovato_kernel::file::{FileService, LocalFileStorage};
use trovato_kernel::models::stage::{CreateStage, LIVE_STAGE_ID, Stage};
use trovato_kernel::models::{CreateItem, Item, UpdateItem};
use trovato_kernel::stage::{ConflictResolution, ConflictType};
use trovato_kernel::state::AppState;
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

/// The log line of a version an import writes.
const IMPORTED: &str = "Config import";
/// A type that is not moderated.
const ARTICLE: &str = "bg167a_article";
/// A type on the `editorial` workflow.
const MODERATED: &str = "bg167a_moderated";

/// A migrated database of the test's own, with the two types and an account.
struct Site {
    db: Option<trovato_test_utils::ScratchDb>,
    editor: Uuid,
}

impl Site {
    async fn new(label: &str) -> Self {
        let db = common::migrated_db::migrated_scratch_file_copy(label).await;
        for (name, moderated) in [(ARTICLE, false), (MODERATED, true)] {
            sqlx::query(
                "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
                 VALUES ($1, $1, '', true, 'Title', 'core', $2)",
            )
            .bind(name)
            .bind(json!({
                "moderation": moderated,
                "fields": [
                    { "field_name": "field_note", "label": "Note",
                      "field_type": { "Text": { "max_length": null } } },
                    { "field_name": "field_picture", "label": "Picture", "field_type": "File" }
                ]
            }))
            .execute(db.pool())
            .await
            .unwrap();
        }
        let editor = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO users (id, name, pass, mail, status) \
             VALUES ($1, 'bg167a_editor', '', 'bg167a@example.com', 1)",
        )
        .bind(editor)
        .execute(db.pool())
        .await
        .unwrap();
        Self {
            db: Some(db),
            editor,
        }
    }

    fn db(&self) -> &trovato_test_utils::ScratchDb {
        self.db.as_ref().expect("held until drop")
    }

    fn pool(&self) -> &PgPool {
        self.db().pool()
    }

    fn admin(&self) -> UserContext {
        UserContext::administrator(self.editor, vec!["administer site".to_string()])
    }

    /// The services on this database.
    async fn state(&self) -> AppState {
        trovato_kernel::tls::install_crypto_provider();
        let mut config = Config::from_env().expect("load the config");
        config.database_url = self.db().url();
        config.plugins_dirs = Vec::new();
        config.templates_dirs = vec![common::project_root().join("templates")];
        config.runtime.static_dirs = vec![common::project_root().join("static")];
        AppState::new(&config).await.expect("start the services")
    }

    /// Import one `item` file.
    async fn import(&self, file: &File<'_>) -> anyhow::Result<()> {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(format!("item.{}.yml", file.id)),
            format!(
                "id: {}\ntype: {}\ntitle: {}\nstatus: {}\ncreated: 1000\nchanged: 2000\n\
                 fields:\n  field_note: {}\n",
                file.id, file.item_type, file.title, file.status, file.note
            ),
        )
        .unwrap();
        let storage = DirectConfigStorage::new(self.pool().clone());
        import_config(&storage, self.pool(), dir.path(), false)
            .await
            .map(|_| ())
    }

    /// Every version of `item`, in the order they are listed, oldest first.
    async fn versions(&self, item: Uuid) -> Vec<Version> {
        sqlx::query_as(
            "SELECT r.title, r.fields, r.status, r.log, r.moderation_state, \
                    u.service_kind AS author_kind, \
                    r.id IS NOT DISTINCT FROM i.current_revision_id AS current \
             FROM item i JOIN item_revision r ON r.item_id = i.id \
             LEFT JOIN users u ON u.id = r.author_id \
             WHERE i.id = $1 ORDER BY r.created, r.id",
        )
        .bind(item)
        .fetch_all(self.pool())
        .await
        .unwrap()
    }

    /// What an import of the release before this left: the row overwritten,
    /// its versions as they were.
    async fn overwrite(&self, item: Uuid, title: &str) {
        sqlx::query(
            "UPDATE item SET title = $2, fields = jsonb_build_object('field_note', $2::text) \
             WHERE id = $1",
        )
        .bind(item)
        .bind(title)
        .execute(self.pool())
        .await
        .unwrap();
    }

    async fn repair(&self) {
        sqlx::raw_sql("CALL versions_for_item_words(10000)")
            .execute(self.pool())
            .await
            .expect("the repair");
    }

    /// A published item made in the admin, in the state its type gives it.
    async fn page(&self, state: &AppState, item_type: &str, title: &str) -> Item {
        state
            .items()
            .create(
                CreateItem {
                    item_type: item_type.to_string(),
                    title: title.to_string(),
                    author_id: self.editor,
                    status: Some(1),
                    promote: None,
                    sticky: None,
                    fields: Some(json!({ "field_note": title })),
                    stage_id: Some(LIVE_STAGE_ID),
                    language: Some("en".to_string()),
                    log: None,
                },
                &self.admin(),
            )
            .await
            .expect("create an item")
    }
}

impl Drop for Site {
    fn drop(&mut self) {
        if let Some(db) = self.db.take() {
            db.drop_at_exit();
        }
    }
}

/// One `item` file; `note` is its only field.
struct File<'a> {
    id: Uuid,
    item_type: &'a str,
    title: &'a str,
    note: &'a str,
    status: i16,
}

fn article<'a>(id: Uuid, title: &'a str) -> File<'a> {
    File {
        id,
        item_type: ARTICLE,
        title,
        note: title,
        status: 1,
    }
}

#[derive(Debug, sqlx::FromRow)]
struct Version {
    title: String,
    fields: Value,
    status: i16,
    log: Option<String>,
    moderation_state: Option<String>,
    author_kind: Option<String>,
    current: bool,
}

/// The titles of `versions`, and that each holds the note of the same words.
fn words(versions: &[Version]) -> Vec<&str> {
    for v in versions {
        assert_eq!(v.fields, json!({ "field_note": v.title }), "{v:?}");
    }
    versions.iter().map(|v| v.title.as_str()).collect()
}

/// The one current version.
fn current(versions: &[Version]) -> &Version {
    let current: Vec<_> = versions.iter().filter(|v| v.current).collect();
    assert_eq!(current.len(), 1, "{versions:?}");
    current[0]
}

fn retitle(title: &str) -> UpdateItem {
    UpdateItem {
        title: Some(title.to_string()),
        status: None,
        promote: None,
        sticky: None,
        fields: Some(json!({ "field_note": title })),
        log: None,
        stage_id: None,
        author_id: None,
        created: None,
    }
}

async fn stage(pool: &PgPool) -> Uuid {
    Stage::create(
        pool,
        CreateStage {
            label: "BG167a".to_string(),
            machine_name: "bg167a".to_string(),
            description: None,
            visibility: None,
            is_default: None,
            weight: None,
        },
    )
    .await
    .expect("create a stage")
    .id
}

/// Whether publishing `stage` reports that Live changed under `item`.
async fn live_modified(state: &AppState, stage: Uuid, item: Uuid) -> bool {
    state
        .stage()
        .detect_conflicts(stage)
        .await
        .unwrap()
        .iter()
        .any(|c| {
            c.entity_id == item.to_string()
                && matches!(c.conflict_type, ConflictType::LiveModified { .. })
        })
}

#[tokio::test(flavor = "multi_thread")]
async fn importing_over_an_article_keeps_the_old_words_as_a_version() {
    let site = Site::new("bg167a_over").await;
    let state = site.state().await;
    let item = site.page(&state, ARTICLE, "Written by hand").await;

    site.import(&article(item.id, "Imported")).await.unwrap();

    let versions = site.versions(item.id).await;
    assert_eq!(words(&versions), ["Written by hand", "Imported"]);
    let now = current(&versions);
    assert_eq!(now.title, "Imported");
    assert_eq!(now.log.as_deref(), Some(IMPORTED));
    assert_eq!(now.author_kind.as_deref(), Some("system"));
    assert_eq!(now.moderation_state, None);
    assert_eq!(now.status, 1);

    // A change of what a version does not hold is a change of the item too.
    let mut hidden = article(item.id, "Imported");
    hidden.status = 0;
    site.import(&hidden).await.unwrap();
    let versions = site.versions(item.id).await;
    assert_eq!(versions.len(), 3, "{versions:?}");
    assert_eq!(current(&versions).status, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_item_gets_a_first_version_and_the_same_file_again_adds_none() {
    let site = Site::new("bg167a_new").await;
    let id = Uuid::now_v7();
    for round in ["first", "second", "third"] {
        site.import(&article(id, "Brand new")).await.unwrap();
        let versions = site.versions(id).await;
        assert_eq!(words(&versions), ["Brand new"], "{round} import");
        assert_eq!(current(&versions).log.as_deref(), Some(IMPORTED));
        assert_eq!(current(&versions).author_kind.as_deref(), Some("system"));
    }
    // And the repair finds nothing to do.
    site.repair().await;
    assert_eq!(site.versions(id).await.len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stage_with_a_pending_change_reports_a_conflict_after_an_import() {
    let site = Site::new("bg167a_stage").await;
    let state = site.state().await;
    let item = site.page(&state, ARTICLE, "On Live").await;
    let stage = stage(site.pool()).await;
    state
        .items()
        .update_in_stage(item.id, retitle("On the stage"), stage, &site.admin())
        .await
        .unwrap();
    assert!(!live_modified(&state, stage, item.id).await);

    site.import(&article(item.id, "Imported")).await.unwrap();
    assert!(live_modified(&state, stage, item.id).await);

    // Publishing over it anyway leaves the imported words in the history.
    state
        .stage()
        .publish_with_resolution(stage, ConflictResolution::OverwriteAll)
        .await
        .unwrap();
    let versions = site.versions(item.id).await;
    assert_eq!(current(&versions).title, "On the stage");
    assert!(words(&versions).contains(&"Imported"), "{versions:?}");
}

/// The next import keeps the words itself, on a database the repair has not
/// reached or that something else wrote since.
#[tokio::test(flavor = "multi_thread")]
async fn words_without_a_version_survive_the_next_import() {
    let site = Site::new("bg167a_next").await;
    let state = site.state().await;
    let item = site.page(&state, ARTICLE, "First").await;
    site.overwrite(item.id, "Left by an old import").await;
    // The same words again change nothing, so they add nothing.
    sqlx::query("UPDATE item SET created = 1000, changed = 2000 WHERE id = $1")
        .bind(item.id)
        .execute(site.pool())
        .await
        .unwrap();
    site.import(&article(item.id, "Left by an old import"))
        .await
        .unwrap();
    assert_eq!(site.versions(item.id).await.len(), 1);

    site.import(&article(item.id, "Imported")).await.unwrap();
    let versions = site.versions(item.id).await;
    assert_eq!(
        words(&versions),
        ["First", "Left by an old import", "Imported"]
    );
    assert_eq!(current(&versions).title, "Imported");
    let kept = &versions[1];
    assert_ne!(kept.log.as_deref(), Some(IMPORTED), "it says what it is");
    assert_eq!(kept.author_kind.as_deref(), Some("system"));

    // An item that never had a version at all.
    let bare = Uuid::now_v7();
    site.import(&article(bare, "Never kept")).await.unwrap();
    sqlx::query("UPDATE item SET current_revision_id = NULL WHERE id = $1")
        .bind(bare)
        .execute(site.pool())
        .await
        .unwrap();
    sqlx::query("DELETE FROM item_revision WHERE item_id = $1")
        .bind(bare)
        .execute(site.pool())
        .await
        .unwrap();
    site.import(&article(bare, "Imported")).await.unwrap();
    assert_eq!(
        words(&site.versions(bare).await),
        ["Never kept", "Imported"]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn words_without_a_version_survive_the_next_save_and_a_stage_reports_them() {
    let site = Site::new("bg167a_save").await;
    let state = site.state().await;
    let item = site.page(&state, ARTICLE, "First").await;
    let stage = stage(site.pool()).await;
    state
        .items()
        .update_in_stage(item.id, retitle("On the stage"), stage, &site.admin())
        .await
        .unwrap();
    site.overwrite(item.id, "Left by an old import").await;
    assert!(
        !live_modified(&state, stage, item.id).await,
        "what the repair is for"
    );

    site.repair().await;
    assert!(live_modified(&state, stage, item.id).await);
    state.items().invalidate(item.id);
    state
        .items()
        .update(item.id, retitle("Saved by hand"), &site.admin())
        .await
        .unwrap();
    let versions = site.versions(item.id).await;
    assert!(
        words(&versions).contains(&"Left by an old import"),
        "{versions:?}"
    );
    assert_eq!(current(&versions).title, "Saved by hand");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_moderated_item_follows_its_workflow_and_gets_one_version() {
    let site = Site::new("bg167a_moderated").await;
    let id = Uuid::now_v7();
    let mut expected = Vec::new();
    for (title, status, state) in [
        ("Published", 1, "published"),
        ("Changed", 1, "published"),
        ("Set aside", 0, "archived"),
    ] {
        let file = File {
            item_type: MODERATED,
            status,
            ..article(id, title)
        };
        for _ in 0..2 {
            site.import(&file).await.unwrap();
        }
        expected.push(title);
        let versions = site.versions(id).await;
        assert_eq!(words(&versions), expected);
        let now = current(&versions);
        assert_eq!(now.title, title);
        assert_eq!(now.moderation_state.as_deref(), Some(state));
        assert_eq!(now.log.as_deref(), Some(IMPORTED));
    }

    // Words no version holds keep the state the item was in.
    site.overwrite(id, "Left by an old import").await;
    let again = File {
        item_type: MODERATED,
        ..article(id, "Published again")
    };
    site.import(&again).await.unwrap();
    let versions = site.versions(id).await;
    assert_eq!(versions.len(), 5, "{versions:?}");
    assert_eq!(versions[3].title, "Left by an old import");
    assert_eq!(versions[3].moderation_state.as_deref(), Some("archived"));
    assert_eq!(current(&versions).title, "Published again");
    assert_eq!(
        current(&versions).moderation_state.as_deref(),
        Some("published")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_waiting_draft_is_still_the_waiting_draft() {
    let site = Site::new("bg167a_draft").await;
    let state = site.state().await;
    let id = Uuid::now_v7();
    let file = File {
        item_type: MODERATED,
        ..article(id, "Published")
    };
    site.import(&file).await.unwrap();
    for draft in ["An earlier draft", "The draft"] {
        state
            .items()
            .update_moderated(id, retitle(draft), Some("draft"), &site.admin())
            .await
            .unwrap();
    }
    let waiting = Item::latest_revision(site.pool(), id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(waiting.title, "The draft");

    // The draft is what an editor opens, and visitors get the row.
    let check = async |live: &str, when: &str| {
        state.items().invalidate(id);
        let item = state.items().load(id).await.unwrap().unwrap();
        assert_eq!((item.title.as_str(), item.status), (live, 1), "{when}");
        let latest = Item::latest_revision(site.pool(), id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(latest.id, waiting.id, "{when}");
        assert_ne!(item.current_revision_id, Some(waiting.id), "{when}");
        let (from, working) = state
            .items()
            .load_for_moderation(&item, None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (from.as_str(), working.title.as_str()),
            ("draft", "The draft"),
            "{when}"
        );
    };
    check("Published", "before").await;

    site.import(&file).await.unwrap();
    assert_eq!(site.versions(id).await.len(), 3);
    check("Published", "after an import that changes nothing").await;

    // An import that changes the item is refused, as before, and keeps nothing.
    let changed = File {
        item_type: MODERATED,
        ..article(id, "Imported")
    };
    let refused = site.import(&changed).await.unwrap_err();
    assert!(format!("{refused:#}").contains("draft"), "{refused:#}");
    assert_eq!(site.versions(id).await.len(), 3);

    site.repair().await;
    assert_eq!(site.versions(id).await.len(), 3, "nothing to repair");
    check("Published", "after a repair of nothing").await;

    site.overwrite(id, "Left by an old import").await;
    site.repair().await;
    let versions = site.versions(id).await;
    assert_eq!(versions.len(), 4, "{versions:?}");
    assert_eq!(current(&versions).title, "Left by an old import");
    assert_eq!(
        current(&versions).moderation_state.as_deref(),
        Some("published")
    );
    check("Left by an old import", "after the repair").await;

    // Both drafts are still ahead of the published words: with the newer one
    // deleted, the older one is the draft that waits.
    assert!(
        Item::delete_revision(site.pool(), id, waiting.id)
            .await
            .unwrap()
    );
    let latest = Item::latest_revision(site.pool(), id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(latest.title, "An earlier draft");
}

/// Outside a site's own host an import may overwrite an item of any site, and
/// a version names an author of its item's site.
#[tokio::test(flavor = "multi_thread")]
async fn an_import_over_another_sites_item_is_kept_under_that_sites_account() {
    let site = Site::new("bg167a_tenant").await;
    let id = Uuid::now_v7();
    site.import(&article(id, "Of the network")).await.unwrap();
    let other = trovato_kernel::services::tenant_service::create_site(
        site.pool(),
        "bg167a_other",
        "bg167a_other",
        site.editor,
        None,
        None,
        None,
    )
    .await
    .unwrap()
    .tenant
    .id;
    let account = trovato_kernel::services::system_account::account_id(site.pool(), other)
        .await
        .unwrap();
    let theirs = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO item (id, type, title, author_id, status, created, changed, fields, \
                           tenant_id, item_group_id) \
         VALUES ($1, $2, 'Theirs', $3, 1, 1000, 2000, '{\"field_note\": \"Theirs\"}', $4, $1)",
    )
    .bind(theirs)
    .bind(ARTICLE)
    .bind(account)
    .bind(other)
    .execute(site.pool())
    .await
    .unwrap();

    site.import(&article(theirs, "Imported")).await.unwrap();

    assert_eq!(words(&site.versions(theirs).await), ["Theirs", "Imported"]);
    let authors: Vec<(Uuid, Uuid)> =
        sqlx::query_as("SELECT author_id, tenant_id FROM item_revision WHERE item_id = $1")
            .bind(theirs)
            .fetch_all(site.pool())
            .await
            .unwrap();
    assert_eq!(authors, [(account, other); 2]);
}

/// The media items an import makes for the files its items use have a version,
/// and so has the alternative text it adds to one later: not even a draft of
/// the media item is put behind it.
#[tokio::test(flavor = "multi_thread")]
async fn a_media_item_keeps_its_words_when_an_import_describes_its_file() {
    let site = Site::new("bg167a_media").await;
    let pool = site.pool();
    sqlx::query(
        "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, kind, settings) \
         VALUES ('bg167a_image', 'Image', '', true, 'Title', 'core', 'media', $1)",
    )
    .bind(json!({
        "moderation": true,
        "media": { "source": "image", "source_field": "file" },
        "fields": [
            { "field_name": "file", "label": "File", "field_type": "File", "required": true },
            { "field_name": "alt", "label": "Alternative text",
              "field_type": { "Text": { "max_length": null } } }
        ]
    }))
    .execute(pool)
    .await
    .unwrap();
    let stored = tempfile::tempdir().unwrap();
    let files = FileService::new(
        pool.clone(),
        Arc::new(LocalFileStorage::new(stored.path(), "/files")),
    );
    let storage = DirectConfigStorage::new(pool.clone()).with_files(Arc::new(files));

    let set = tempfile::tempdir().unwrap();
    let (file, page) = (Uuid::now_v7(), Uuid::now_v7());
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(image::RgbImage::new(4, 4))
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    std::fs::write(set.path().join("picture.png"), png.into_inner()).unwrap();
    let describe = |alt: &str| {
        std::fs::write(
            set.path().join(format!("file.{file}.yml")),
            format!(
                "id: {file}\nfilename: picture.png\nfilemime: image/png\npath: picture.png\n{alt}"
            ),
        )
        .unwrap();
    };
    describe("");
    std::fs::write(
        set.path().join(format!("item.{page}.yml")),
        format!(
            "id: {page}\ntype: {ARTICLE}\ntitle: With a picture\nstatus: 1\n\
             fields:\n  field_picture: '{file}'\n"
        ),
    )
    .unwrap();
    import_config(&storage, pool, set.path(), false)
        .await
        .expect("import a picture and its page");
    let media: Uuid = sqlx::query_scalar("SELECT media_id FROM file_managed WHERE id = $1")
        .bind(file)
        .fetch_one(pool)
        .await
        .unwrap();
    let made = site.versions(media).await;
    assert_eq!(made.len(), 1, "{made:?}");
    assert!(made[0].current);

    // As an earlier import left one, with a draft an editor saved since.
    sqlx::query("UPDATE item SET current_revision_id = NULL WHERE id = $1")
        .bind(media)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM item_revision WHERE item_id = $1")
        .bind(media)
        .execute(pool)
        .await
        .unwrap();
    let draft = Item::insert_forward_revision(
        pool,
        media,
        site.editor,
        "A draft",
        &json!({ "file": file }),
        None,
        "draft",
    )
    .await
    .unwrap();

    describe("alt_text: A picture\n");
    import_config(&storage, pool, set.path(), false)
        .await
        .expect("import its description");
    let versions = site.versions(media).await;
    let alts: Vec<_> = versions
        .iter()
        .map(|v| (v.title.as_str(), v.fields["alt"].as_str(), v.current))
        .collect();
    assert_eq!(
        alts,
        [
            ("picture.png", None, false),
            ("picture.png", Some("A picture"), true),
            ("A draft", None, false)
        ]
    );
    let latest = Item::latest_revision(pool, media).await.unwrap().unwrap();
    assert_eq!(latest.id, draft, "the draft still waits");
}

/// An item of a type that is no longer moderated may have a draft left. The
/// import is not refused, and the draft is where it was if the type is
/// moderated again.
#[tokio::test(flavor = "multi_thread")]
async fn a_draft_left_when_moderation_was_turned_off_is_not_hidden() {
    let site = Site::new("bg167a_unmoderated").await;
    let state = site.state().await;
    let item = site.page(&state, MODERATED, "Published").await;
    state
        .items()
        .update_moderated(item.id, retitle("The draft"), Some("draft"), &site.admin())
        .await
        .unwrap();
    sqlx::query(
        "UPDATE item_type SET settings = settings || '{\"moderation\": false}' WHERE type = $1",
    )
    .bind(MODERATED)
    .execute(site.pool())
    .await
    .unwrap();

    for title in ["Imported", "Imported again"] {
        let file = File {
            item_type: MODERATED,
            ..article(item.id, title)
        };
        site.import(&file).await.unwrap();
        let versions = site.versions(item.id).await;
        assert_eq!(current(&versions).title, title);
        let latest = Item::latest_revision(site.pool(), item.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(latest.title, "The draft", "after {title}");
    }
    assert_eq!(
        words(&site.versions(item.id).await),
        ["Published", "Imported", "Imported again", "The draft"]
    );
}

/// A version may be dated in the future, by an import of another site's
/// history. The words it holds do not pass for a draft of what replaced them.
#[tokio::test(flavor = "multi_thread")]
async fn an_import_over_a_version_dated_in_the_future_is_the_latest() {
    let site = Site::new("bg167a_future").await;
    let id = Uuid::now_v7();
    let file = |title| File {
        item_type: MODERATED,
        ..article(id, title)
    };
    site.import(&file("First")).await.unwrap();
    sqlx::query(
        "WITH r AS (INSERT INTO item_revision (id, item_id, author_id, title, status, fields, \
                                               created, moderation_state) \
             SELECT 'ffffffff-ffff-4fff-bfff-ffff00000001', id, author_id, title, status, fields, \
                    4000000000, 'published' FROM item WHERE id = $1 RETURNING id) \
         UPDATE item SET current_revision_id = (SELECT id FROM r) WHERE id = $1",
    )
    .bind(id)
    .execute(site.pool())
    .await
    .unwrap();

    // The second would be refused if the first had left a draft waiting.
    for title in ["Imported", "Imported again"] {
        site.import(&file(title)).await.unwrap();
        let latest = Item::latest_revision(site.pool(), id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(latest.title, title);
        assert_eq!(current(&site.versions(id).await).title, title);
    }
}

/// An item a stage deleted before the repair ran comes back with a version of
/// its words, so the next save does not lose them.
#[tokio::test(flavor = "multi_thread")]
async fn an_undo_brings_words_without_a_version_back_with_one() {
    let site = Site::new("bg167a_undo").await;
    let state = site.state().await;
    let item = site.page(&state, ARTICLE, "First").await;
    site.overwrite(item.id, "Left by an old import").await;
    let stage = stage(site.pool()).await;
    sqlx::query(
        "INSERT INTO stage_deletion (stage_id, entity_type, entity_id, deleted_at) \
         VALUES ($1, 'item', $2::text, $3)",
    )
    .bind(stage)
    .bind(item.id)
    .bind(chrono::Utc::now().timestamp() + 60)
    .execute(site.pool())
    .await
    .unwrap();
    state
        .stage()
        .publish_with_resolution(stage, ConflictResolution::OverwriteAll)
        .await
        .unwrap();
    assert!(site.versions(item.id).await.is_empty(), "deleted");
    site.repair().await;

    let publish: Uuid = sqlx::query_scalar("SELECT id FROM stage_publish WHERE stage_id = $1")
        .bind(stage)
        .fetch_one(site.pool())
        .await
        .unwrap();
    state
        .stage()
        .prepare_undo(publish, &site.admin())
        .await
        .unwrap();
    let versions = site.versions(item.id).await;
    assert_eq!(words(&versions), ["First", "Left by an old import"]);
    assert_eq!(current(&versions).title, "Left by an old import");
}

/// The versions a config import writes, the one it keeps of words no
/// version held and the one the repair writes record the item's address as
/// it was then (BG15x), so a revert to one of them restores it; none of them
/// reads as a revision saved before addresses were recorded.
#[tokio::test(flavor = "multi_thread")]
async fn imported_and_kept_versions_record_the_address() {
    let site = Site::new("bg15x_import_alias").await;
    let state = site.state().await;
    let item = site.page(&state, ARTICLE, "First").await;
    sqlx::query(
        "INSERT INTO url_alias (id, source, alias, language, stage_id, created, changed) \
         VALUES ($1, $2, '/bg15x-imported', 'en', $3, 1, 1)",
    )
    .bind(Uuid::now_v7())
    .bind(format!("/item/{}", item.id))
    .bind(LIVE_STAGE_ID)
    .execute(site.pool())
    .await
    .unwrap();
    let addresses = || async {
        sqlx::query_as::<_, (String, Option<String>)>(
            "SELECT title, alias FROM item_revision WHERE item_id = $1 ORDER BY created, id",
        )
        .bind(item.id)
        .fetch_all(site.pool())
        .await
        .unwrap()
    };

    site.overwrite(item.id, "Left by an old import").await;
    site.import(&article(item.id, "Imported")).await.unwrap();
    let recorded = addresses().await;
    assert_eq!(
        recorded,
        vec![
            ("First".to_string(), Some(String::new())),
            (
                "Left by an old import".to_string(),
                Some("/bg15x-imported".to_string())
            ),
            ("Imported".to_string(), Some("/bg15x-imported".to_string())),
        ]
    );

    // The repair's version records it too.
    site.overwrite(item.id, "Left again").await;
    site.repair().await;
    assert_eq!(
        addresses().await.last(),
        Some(&(
            "Left again".to_string(),
            Some("/bg15x-imported".to_string())
        ))
    );

    // A revert to the imported version restores its address.
    let imported: Uuid = sqlx::query_scalar(
        "SELECT id FROM item_revision WHERE item_id = $1 AND title = 'Imported'",
    )
    .bind(item.id)
    .fetch_one(site.pool())
    .await
    .unwrap();
    sqlx::query("UPDATE url_alias SET alias = '/bg15x-moved' WHERE item_id = $1")
        .bind(item.id)
        .execute(site.pool())
        .await
        .unwrap();
    state
        .items()
        .revert_to_revision(item.id, imported, &site.admin())
        .await
        .expect("revert");
    let now: Vec<String> = sqlx::query_scalar("SELECT alias FROM url_alias WHERE item_id = $1")
        .bind(item.id)
        .fetch_all(site.pool())
        .await
        .unwrap();
    assert_eq!(now, vec!["/bg15x-imported".to_string()]);
}
