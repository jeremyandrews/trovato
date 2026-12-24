// Test code: an unwrap or expect that fails is the failure report.
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Media access (BG15 part 4): a media item is decided by its own rule, and
//! "the media the viewer may use" is one predicate.
//!
//! The rule's cases are in `tests/fixtures/access_cases.json`; this target
//! drives the two parts that read the database. First, the fact the rule
//! reads for "used by an item the viewer may view": a media item a draft uses
//! is not visible to the anonymous visitor and is to the draft's author, an
//! unpublished media item a published post uses is visible to its readers,
//! and the SQL site rule admits exactly what the item check allows. Second,
//! "the media the viewer may use": every media item of the site for a holder
//! of `access media overview`, `edit any media` or `administer media`, the
//! viewer's own for anyone else, and never a media item of another site.
//! Third, the writes the content grants once reached: a media item is created
//! by `create media` or `administer media` alone, at the create gate and in
//! the service, and `translate content` writes no media translation.
//!
//! Each test owns its content type, its media type, its users, its items, its
//! reference rows and its second site, and removes them when it ends.
//!
//! Requires Postgres + Redis (the shared `TestApp`).

mod common;

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use common::{TestApp, defer_cleanup, run_test, shared_app};
use serde_json::json;
use trovato_kernel::access::ViewerFacts;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{CreateItem, CreateItemType, Item, ItemType};
use trovato_kernel::tap::UserContext;
use trovato_kernel::tenant_scope::{self, Scope};
use uuid::Uuid;

fn suffix() -> String {
    Uuid::now_v7().simple().to_string()[20..].to_string()
}

/// What one test made: removed, in order, when it ends.
#[derive(Clone)]
struct Fixture {
    app: &'static TestApp,
    post_type: String,
    media_type: String,
    users: Arc<Mutex<Vec<Uuid>>>,
    items: Arc<Mutex<Vec<Uuid>>>,
    tenants: Arc<Mutex<Vec<Uuid>>>,
}

impl Fixture {
    async fn new(app: &'static TestApp) -> Self {
        let sfx = suffix();
        let fixture = Self {
            app,
            post_type: format!("bg15e_post_{sfx}"),
            media_type: format!("bg15e_img_{sfx}"),
            users: Arc::default(),
            items: Arc::default(),
            tenants: Arc::default(),
        };
        let deferred = fixture.clone();
        defer_cleanup(move || async move { deferred.cleanup().await });
        ItemType::create(
            &app.db,
            CreateItemType {
                type_name: fixture.post_type.clone(),
                label: fixture.post_type.clone(),
                description: None,
                has_title: Some(true),
                title_label: None,
                plugin: "core".to_string(),
                settings: Some(json!({ "fields": [] })),
                kind: "content".to_string(),
            },
        )
        .await
        .expect("a content type");
        ItemType::create(
            &app.db,
            CreateItemType {
                type_name: fixture.media_type.clone(),
                label: fixture.media_type.clone(),
                description: None,
                has_title: Some(true),
                title_label: None,
                plugin: "core".to_string(),
                settings: Some(json!({
                    "fields": [{ "field_name": "file", "field_type": "File", "label": "File" }],
                    "media": { "source": "file", "source_field": "file" }
                })),
                kind: "media".to_string(),
            },
        )
        .await
        .expect("a media type");
        fixture
    }

    async fn cleanup(&self) {
        let db = &self.app.db;
        let items = self.items.lock().unwrap().clone();
        for sql in [
            "DELETE FROM item_reference WHERE target_id = ANY($1) OR source_id = ANY($1)",
            "DELETE FROM url_alias WHERE source = ANY(SELECT '/item/' || id::text FROM unnest($1::uuid[]) AS t(id))",
            "DELETE FROM stage_item_revision WHERE item_id = ANY($1)",
            "UPDATE item SET current_revision_id = NULL WHERE id = ANY($1)",
            "DELETE FROM item_revision WHERE item_id = ANY($1)",
            "DELETE FROM item WHERE id = ANY($1)",
        ] {
            let _ = sqlx::query(sql).bind(&items).execute(db).await;
        }
        let _ = sqlx::query("DELETE FROM item_type WHERE type = ANY($1)")
            .bind(vec![self.post_type.clone(), self.media_type.clone()])
            .execute(db)
            .await;
        let users = self.users.lock().unwrap().clone();
        let _ = sqlx::query("DELETE FROM users WHERE id = ANY($1)")
            .bind(&users)
            .execute(db)
            .await;
        let tenants = self.tenants.lock().unwrap().clone();
        let _ = sqlx::query("DELETE FROM users WHERE tenant_id = ANY($1)")
            .bind(&tenants)
            .execute(db)
            .await;
        let _ = sqlx::query("DELETE FROM tenant WHERE id = ANY($1)")
            .bind(&tenants)
            .execute(db)
            .await;
    }

    /// A signed in account of its own.
    async fn user(&self, label: &str) -> Uuid {
        let name = format!("bg15e_{label}_{}", suffix());
        self.app
            .create_test_user(&name, "test-password-123", &format!("{name}@example.com"))
            .await;
        let id = common::user_id_of(self.app, &name).await;
        self.users.lock().unwrap().push(id);
        id
    }

    /// An item of `item_type` on Live, by `author`.
    async fn item(&self, item_type: &str, author: Uuid, published: bool) -> Uuid {
        let item = Item::create(
            &self.app.db,
            CreateItem {
                item_type: item_type.to_string(),
                title: format!("bg15e {}", suffix()),
                author_id: author,
                status: Some(i16::from(published)),
                promote: Some(0),
                sticky: Some(0),
                fields: Some(json!({})),
                stage_id: Some(LIVE_STAGE_ID),
                language: None,
                log: None,
            },
        )
        .await
        .expect("create an item");
        self.items.lock().unwrap().push(item.id);
        item.id
    }

    async fn media(&self, author: Uuid, published: bool) -> Uuid {
        let media_type = self.media_type.clone();
        self.item(&media_type, author, published).await
    }

    async fn post(&self, author: Uuid, published: bool) -> Uuid {
        let post_type = self.post_type.clone();
        self.item(&post_type, author, published).await
    }

    /// `source` uses `target`: the reference index row a `File` value of
    /// `source` writes for the media item owning its file.
    async fn uses(&self, source: Uuid, target: Uuid) {
        sqlx::query(
            "INSERT INTO item_reference \
             (target_id, source_id, field, stage_id, source_live_published, tenant_id) \
             SELECT $1, s.id, 'field_image', s.stage_id, \
                    (s.stage_id = $3 AND s.status = 1), s.tenant_id \
             FROM item s WHERE s.id = $2",
        )
        .bind(target)
        .bind(source)
        .bind(LIVE_STAGE_ID)
        .execute(&self.app.db)
        .await
        .expect("a reference row");
    }

    /// A second site, removed when the test ends.
    async fn other_site(&self) -> Uuid {
        let id = Uuid::now_v7();
        sqlx::query("INSERT INTO tenant (id, name, machine_name) VALUES ($1, $2, $2)")
            .bind(id)
            .bind(format!("bg15e_{}", id.simple()))
            .execute(&self.app.db)
            .await
            .expect("create a second site");
        self.tenants.lock().unwrap().push(id);
        id
    }

    /// Move `item` to the site `tenant`, its author the site's copy of
    /// `author`: content names an author of its own site.
    async fn move_to(&self, item: Uuid, tenant: Uuid, author: Uuid) {
        let author = self.app.account_on(tenant, author).await;
        sqlx::query("UPDATE item SET tenant_id = $2, author_id = $3 WHERE id = $1")
            .bind(item)
            .bind(tenant)
            .bind(author)
            .execute(&self.app.db)
            .await
            .expect("move the item to the second site");
    }

    /// Whether `ctx` may `op` the item `id`, by the item check.
    async fn may(&self, id: Uuid, op: &str, ctx: &UserContext) -> bool {
        let item = Item::find_by_id(&self.app.db, id)
            .await
            .expect("load the item")
            .expect("the item exists");
        self.app
            .state
            .items()
            .check_access(&item, op, ctx)
            .await
            .expect("check access")
    }

    /// Which of `ids` the SQL site rule admits to `ctx` for viewing.
    async fn sql_admits(&self, ids: &[Uuid], ctx: &UserContext) -> BTreeSet<Uuid> {
        let rule =
            trovato_kernel::access::sql::site_rule_sql(&ViewerFacts::of(ctx), "view", &[], "$2");
        let sql = format!(
            "SELECT id FROM item WHERE id = ANY($1) AND {}",
            rule.as_sql()
        );
        sqlx::query_scalar::<_, Uuid>(sqlx::AssertSqlSafe(sql))
            .bind(ids)
            .bind(ctx.id)
            .fetch_all(&self.app.db)
            .await
            .expect("run the site rule")
            .into_iter()
            .collect()
    }
}

fn anonymous_reader() -> UserContext {
    let mut ctx = UserContext::anonymous();
    ctx.permissions.push("access content".to_string());
    ctx
}

fn reader(id: Uuid, extra: &[&str]) -> UserContext {
    let mut permissions = vec!["access content".to_string()];
    permissions.extend(extra.iter().map(|p| p.to_string()));
    UserContext::authenticated(id, permissions)
}

/// The fact "used by an item the viewer may view", read through the item
/// check, and the SQL site rule admitting the same media items.
#[test]
fn a_media_item_is_visible_wherever_an_item_using_it_is() {
    run_test(async {
        let app = shared_app().await;
        let f = Fixture::new(app).await;
        let uploader = f.user("uploader").await;
        let writer = f.user("writer").await;
        let other = f.user("other").await;

        // A published image only a draft uses.
        let draft = f.post(writer, false).await;
        let in_draft = f.media(uploader, true).await;
        f.uses(draft, in_draft).await;
        // An unpublished image a published post uses.
        let post = f.post(writer, true).await;
        let in_post = f.media(uploader, false).await;
        f.uses(post, in_post).await;
        // An image nothing uses.
        let unused = f.media(uploader, true).await;

        let anonymous = anonymous_reader();
        let author = reader(writer, &["view own unpublished content"]);
        let stranger = reader(other, &["view any content", "edit any content"]);
        let owner = reader(uploader, &[]);

        assert!(
            !f.may(in_draft, "view", &anonymous).await,
            "a media item only a draft uses is hidden from the anonymous visitor"
        );
        assert!(
            f.may(in_draft, "view", &author).await,
            "the draft's author sees the media item the draft uses"
        );
        assert!(
            f.may(in_post, "view", &anonymous).await,
            "an unpublished media item a published post uses is visible to its readers"
        );
        assert!(
            f.may(in_post, "view", &stranger).await,
            "and to every reader of the post"
        );
        assert!(
            !f.may(unused, "view", &stranger).await,
            "view any content opens no media item that no visible item uses"
        );
        assert!(
            f.may(in_draft, "view", &stranger).await,
            "view any content shows the draft, and so the media item it uses"
        );
        assert!(
            !f.may(in_post, "edit", &stranger).await,
            "edit any content edits no media item"
        );
        for id in [in_draft, in_post, unused] {
            assert!(
                f.may(id, "view", &owner).await,
                "the uploader sees their own media"
            );
        }

        let all = [in_draft, in_post, unused];
        for (label, ctx) in [
            ("anonymous", &anonymous),
            ("author", &author),
            ("stranger", &stranger),
            ("owner", &owner),
        ] {
            let mut checked = BTreeSet::new();
            for id in all {
                if f.may(id, "view", ctx).await {
                    checked.insert(id);
                }
            }
            assert_eq!(
                f.sql_admits(&all, ctx).await,
                checked,
                "{label}: the SQL site rule admits what the item check allows"
            );
        }
    });
}

/// "The media the viewer may use": every media item of the site for the
/// three media permissions that see all, the viewer's own for anyone else,
/// and never another site's.
#[test]
fn the_media_the_viewer_may_use() {
    run_test(async {
        let app = shared_app().await;
        let f = Fixture::new(app).await;
        let a = f.user("a").await;
        let b = f.user("b").await;
        let staff = f.user("staff").await;

        let a_published = f.media(a, true).await;
        let a_unpublished = f.media(a, false).await;
        let b_published = f.media(b, true).await;
        let b_unpublished = f.media(b, false).await;
        let elsewhere = f.media(b, false).await;
        let site = f.other_site().await;
        f.move_to(elsewhere, site, b).await;
        // A content item is never media, whoever wrote it.
        let a_post = f.post(a, true).await;

        let mine = [
            a_published,
            a_unpublished,
            b_published,
            b_unpublished,
            elsewhere,
            a_post,
        ];
        let set = |ids: &[Uuid]| ids.iter().copied().collect::<BTreeSet<Uuid>>();
        let this_site = set(&[a_published, a_unpublished, b_published, b_unpublished]);

        let cases: Vec<(&str, UserContext, BTreeSet<Uuid>)> = vec![
            ("a", reader(a, &[]), set(&[a_published, a_unpublished])),
            ("b", reader(b, &[]), set(&[b_published, b_unpublished])),
            (
                "a with view any content",
                reader(a, &["view any content", "edit any content"]),
                set(&[a_published, a_unpublished]),
            ),
            ("anonymous", anonymous_reader(), BTreeSet::new()),
            (
                "overview",
                reader(staff, &["access media overview"]),
                this_site.clone(),
            ),
            (
                "edit any",
                reader(staff, &["edit any media"]),
                this_site.clone(),
            ),
            (
                "administer",
                reader(staff, &["administer media"]),
                this_site.clone(),
            ),
            (
                "site administrator",
                UserContext::administrator(staff, vec![]),
                this_site.clone(),
            ),
        ];
        let first = mine.iter().min().copied().unwrap();
        let before_first = Uuid::from_u128(first.as_u128() - 1);
        let last_mine = mine.iter().max().copied().unwrap();
        for (label, ctx, expected) in &cases {
            let among = trovato_kernel::content::media::may_use_among(&app.db, ctx, &mine)
                .await
                .expect("the media the viewer may use, among some");
            assert_eq!(&set(&among), expected, "{label}: among the test's items");
            // Page by page from before the test's first item until past its
            // last: other media rows of the site may sort between them.
            let mut seen = BTreeSet::new();
            let mut after = before_first;
            loop {
                let page =
                    trovato_kernel::content::media::may_use_page(&app.db, ctx, Some(after), 50)
                        .await
                        .expect("a page of the media the viewer may use");
                seen.extend(page.iter().copied().filter(|id| mine.contains(id)));
                match page.last() {
                    Some(last) if *last < last_mine && page.len() == 50 => after = *last,
                    _ => break,
                }
            }
            assert_eq!(
                &seen, expected,
                "{label}: the pages from before the test's items"
            );
            // Whatever the viewer may use, they may also view.
            for id in expected {
                assert!(
                    f.may(*id, "view", ctx).await,
                    "{label}: may use but not view"
                );
            }
        }

        // On the second site, only its own media item, whoever asks.
        let scope = Scope {
            tenant: site,
            network_host: false,
        };
        for (label, ctx, _) in &cases {
            let among = tenant_scope::scope(
                scope,
                trovato_kernel::content::media::may_use_among(&app.db, ctx, &mine),
            )
            .await
            .expect("the media the viewer may use on the second site");
            assert!(
                among.iter().all(|id| *id == elsewhere),
                "{label}: the second site shows only its own media: {among:?}"
            );
        }
        let staff_there = tenant_scope::scope(
            scope,
            trovato_kernel::content::media::may_use_among(
                &app.db,
                &reader(staff, &["administer media"]),
                &mine,
            ),
        )
        .await
        .expect("administer media on the second site");
        assert_eq!(staff_there, vec![elsewhere]);
    });
}

/// A new media item of the test's media type by `author`, unpublished, with
/// no file yet.
fn new_media(f: &Fixture, author: Uuid) -> CreateItem {
    CreateItem {
        item_type: f.media_type.clone(),
        title: format!("bg15e new {}", suffix()),
        author_id: author,
        status: Some(0),
        promote: Some(0),
        sticky: Some(0),
        fields: Some(json!({})),
        stage_id: None,
        language: None,
        log: None,
    }
}

/// A media item is created by `create media` or `administer media` alone: no
/// content grant makes one, at the gate the routes, the tools and the item
/// host API ask, nor in the service every create ends in.
#[test]
fn a_media_item_is_created_by_the_media_rule_alone() {
    run_test(async {
        let app = shared_app().await;
        let f = Fixture::new(app).await;
        let u = f.user("creator").await;
        let items = app.state.items();
        let own_type = format!("create {} content", f.media_type);
        let content = reader(
            u,
            &[
                "create content",
                own_type.as_str(),
                "edit any content",
                "publish content",
            ],
        );
        let creator = reader(u, &["create media"]);
        let administer = reader(u, &["administer media"]);

        assert!(
            !items
                .may_create_type(&f.media_type, &content, true)
                .await
                .unwrap(),
            "no content grant passes the create gate of a media type"
        );
        for (label, ctx) in [
            ("create media", &creator),
            ("administer media", &administer),
        ] {
            assert!(
                items
                    .may_create_type(&f.media_type, ctx, false)
                    .await
                    .unwrap(),
                "{label} passes the create gate of a media type"
            );
        }
        let post_type_permission = format!("create {} content", f.post_type);
        assert!(
            items
                .may_create_type(
                    &f.post_type,
                    &reader(u, &[post_type_permission.as_str()]),
                    false
                )
                .await
                .unwrap(),
            "a content type keeps its own create permission"
        );
        assert!(
            !items
                .may_create_type(&f.post_type, &creator, true)
                .await
                .unwrap(),
            "create media creates no content"
        );

        let refused = items.create(new_media(&f, u), &content).await;
        if let Ok(made) = &refused {
            f.items.lock().unwrap().push(made.id);
        }
        assert!(
            refused.is_err_and(|e| e.to_string().contains("access denied")),
            "the service refuses a media item to the content grants"
        );
        for (label, ctx) in [
            ("create media", &creator),
            ("administer media", &administer),
        ] {
            let made = items.create(new_media(&f, u), ctx).await;
            if let Ok(made) = &made {
                f.items.lock().unwrap().push(made.id);
            }
            let made = made.unwrap_or_else(|e| panic!("{label} creates a media item: {e:#}"));
            assert_eq!(made.kind, 5, "{label}: a media item");
        }
    });
}

/// A media item's translation is an edit of it: `translate content`, a
/// content grant, writes none, even for a viewer who may see the media item.
#[test]
fn translate_content_writes_no_media_translation() {
    run_test(async {
        let app = shared_app().await;
        let f = Fixture::new(app).await;
        let uploader = f.user("uploader").await;
        let writer = f.user("writer").await;
        let translator = f.user("translator").await;

        let post = f.post(writer, true).await;
        let image = f.media(uploader, true).await;
        f.uses(post, image).await;
        let load = |id: Uuid| async move {
            Item::find_by_id(&app.db, id)
                .await
                .expect("load the item")
                .expect("the item exists")
        };
        let image_item = load(image).await;
        let post_item = load(post).await;
        let items = app.state.items();

        for extra in [&[][..], &["access media overview"][..]] {
            let mut permissions = vec!["translate content"];
            permissions.extend_from_slice(extra);
            let ctx = reader(translator, &permissions);
            assert!(
                f.may(image, "view", &ctx).await,
                "{permissions:?}: sees the media item"
            );
            assert!(
                !items.may_translate(&image_item, &ctx).await,
                "{permissions:?}: translate content writes no media translation"
            );
        }
        assert!(
            items
                .may_translate(&post_item, &reader(translator, &["translate content"]))
                .await,
            "translate content still translates the post it may view"
        );
        assert!(
            items
                .may_translate(&image_item, &reader(translator, &["edit any media"]))
                .await,
            "edit any media translates the media item"
        );
    });
}
