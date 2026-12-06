#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The media listing follows the item access rule (B437).
//!
//! `GET /api/v1/media/browse` admitted a file when its viewer uploaded it or a
//! published item on the Live stage referenced it. That listed a file in a
//! private group's item to every signed in user, listed published files to a
//! viewer without `access content`, and hid a file on an unpublished item its
//! own author may open. The listing now admits a file the viewer uploaded or
//! one an item they may view references, by the rule search uses, and the
//! download path (`GET /files/{path}`) gives the same answers.
//!
//! Six files, each named with this run's marker: on a public published item,
//! on a private group's item, on an unpublished item the author wrote, on an
//! Internal stage item, and on no item (the outsider's own upload, and
//! someone else's). Six viewers: an outsider, a group member, the author, a
//! viewer without `access content`, a holder of `access files`, and an
//! administrator. Each viewer's listing, its total and the download answer
//! for every file are asserted, and a viewer who may use stages sees the
//! Internal stage's file only while their session reads that stage.
//!
//! Requires Postgres + Redis (the shared `TestApp`).

mod common;

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use common::{TestApp, defer_cleanup, run_test, shared_app, test_ip_for};
use trovato_kernel::file::{FileStatus, MediaScope};
use trovato_kernel::group::{GroupRole, GroupType, GroupVisibility, MemberState, RoleScope};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{CreateItem, ItemType};
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

const AUTH: &str = "authenticated user";
const ANON: &str = "anonymous user";

/// Everything the test made, removed by [`Fixture::cleanup`].
#[derive(Clone)]
struct Fixture {
    db: sqlx::PgPool,
    app: &'static TestApp,
    marker: String,
    doc: String,
    group_type: String,
    stage: Arc<Mutex<Option<Uuid>>>,
    users: Arc<Mutex<Vec<Uuid>>>,
    files: Arc<Mutex<Vec<Uuid>>>,
}

impl Fixture {
    async fn new(app: &'static TestApp) -> Self {
        let sfx = Uuid::now_v7().simple().to_string();
        let sfx = sfx[sfx.len() - 10..].to_string();
        let fixture = Self {
            db: app.db.clone(),
            app,
            marker: format!("b437m{sfx}"),
            doc: format!("b437d{sfx}"),
            group_type: format!("b437g{sfx}"),
            stage: Arc::default(),
            users: Arc::default(),
            files: Arc::default(),
        };
        let deferred = fixture.clone();
        defer_cleanup(move || async move { deferred.cleanup().await });
        app.state
            .content_types()
            .create(
                &fixture.doc,
                "B437 doc",
                None,
                serde_json::json!({ "fields": [] }),
            )
            .await
            .expect("create doc type");
        fixture
    }

    /// A private group type holding the doc type: members view its content,
    /// outsiders do not.
    fn private_type(&self) -> GroupType {
        let mut t = GroupType::new(&self.group_type, "Private", GroupVisibility::Private);
        t.content_types = vec![trovato_kernel::group::GroupContentType {
            item_type: self.doc.clone(),
            cardinality: 1,
        }];
        t.roles = vec![
            GroupRole {
                name: "visitor".into(),
                label: "visitor".into(),
                scope: RoleScope::Outsider,
                site_roles: vec![ANON.into(), AUTH.into()],
                admin: false,
                permissions: vec!["view group".into(), "view content".into()],
            },
            GroupRole {
                name: "member".into(),
                label: "member".into(),
                scope: RoleScope::Insider,
                site_roles: vec![AUTH.into()],
                admin: false,
                permissions: vec!["view group".into(), "view content".into()],
            },
        ];
        t
    }

    /// A signed in user holding `permissions` beyond the authenticated role:
    /// their id and cookies.
    async fn person(&self, prefix: &str, permissions: &[&str]) -> (Uuid, String) {
        let (id, cookies) = common::user_holding(self.app, prefix, permissions).await;
        self.users.lock().unwrap().push(id);
        (id, cookies)
    }

    /// A signed in administrator: their id and cookies.
    async fn administrator(&self) -> (Uuid, String) {
        let name = format!("b437admin{}", Uuid::now_v7().simple());
        let cookies = self
            .app
            .create_and_login_admin(&name, "test-password-123", &format!("{name}@example.com"))
            .await;
        let id: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE name = $1")
            .bind(&name)
            .fetch_one(&self.db)
            .await
            .expect("admin id");
        self.users.lock().unwrap().push(id);
        (id, cookies)
    }

    /// Upload a file named `{marker}-{label}.txt` owned by `owner`; its id,
    /// uri and serve path. Marked permanent: the browser lists only those.
    async fn upload(&self, owner: Uuid, label: &str) -> (Uuid, String, String) {
        let up = self
            .app
            .state
            .files()
            .upload(
                owner,
                &format!("{}-{label}.txt", self.marker),
                "text/plain",
                b"b437 file body",
            )
            .await
            .expect("upload");
        self.files.lock().unwrap().push(up.id);
        self.app
            .state
            .files()
            .mark_permanent(up.id)
            .await
            .expect("mark permanent");
        let path = up.uri.strip_prefix("local://").unwrap().to_string();
        (up.id, up.uri, path)
    }

    /// A doc item referencing `uri`.
    async fn item(&self, title: &str, author: Uuid, status: i16, stage: Uuid, uri: &str) -> Uuid {
        self.app
            .state
            .items()
            .create(
                CreateItem {
                    item_type: self.doc.clone(),
                    title: format!("{} {title}", self.marker),
                    author_id: author,
                    status: Some(status),
                    promote: Some(0),
                    sticky: Some(0),
                    fields: Some(serde_json::json!({ "note": { "value": uri } })),
                    stage_id: Some(stage),
                    language: Some("en".to_string()),
                    log: Some("B437 media listing test".to_string()),
                },
                &UserContext::administrator(Uuid::nil(), vec![]),
            )
            .await
            .expect("create item")
            .id
    }

    async fn cleanup(&self) {
        let like = format!("%{}%", self.marker);
        let ids: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM item WHERE title LIKE $1")
            .bind(&like)
            .fetch_all(&self.db)
            .await
            .unwrap_or_default();
        let users: Vec<Uuid> = self.users.lock().unwrap().clone();
        sqlx::query(
            "DELETE FROM group_relationship WHERE group_id = ANY($1) \
             OR (target_type = 'item' AND target_id = ANY($1)) \
             OR (target_type = 'user' AND target_id = ANY($2))",
        )
        .bind(&ids)
        .bind(&users)
        .execute(&self.db)
        .await
        .ok();
        sqlx::query("DELETE FROM group_stats WHERE group_id = ANY($1)")
            .bind(&ids)
            .execute(&self.db)
            .await
            .ok();
        let _ = self.app.state.groups().delete_type(&self.group_type).await;
        sqlx::query("DELETE FROM item WHERE id = ANY($1)")
            .bind(&ids)
            .execute(&self.db)
            .await
            .ok();
        let files: Vec<Uuid> = self.files.lock().unwrap().clone();
        for id in files {
            let _ = self.app.state.files().delete(id).await;
        }
        // The group type made a content type of its own; `delete_type`
        // leaves it, so both go here, after the items of either type.
        for t in [&self.doc, &self.group_type] {
            let _ = ItemType::delete(&self.db, t).await;
        }
        let stage = *self.stage.lock().unwrap();
        if let Some(stage) = stage {
            let _ = trovato_kernel::models::stage::Stage::delete(&self.db, stage).await;
        }
        sqlx::query("DELETE FROM users WHERE id = ANY($1)")
            .bind(&users)
            .execute(&self.db)
            .await
            .ok();
    }
}

impl Fixture {
    /// Clean up now and assert nothing this fixture made is left: the suite
    /// runs twice on one database.
    async fn cleanup_and_check(&self) {
        self.cleanup().await;
        let users: Vec<Uuid> = self.users.lock().unwrap().clone();
        let files: Vec<Uuid> = self.files.lock().unwrap().clone();
        let left: i64 = sqlx::query_scalar(
            "SELECT (SELECT COUNT(*) FROM item WHERE title LIKE $1) \
             + (SELECT COUNT(*) FROM item_type WHERE type = ANY($2)) \
             + (SELECT COUNT(*) FROM group_type WHERE machine_name = ANY($2)) \
             + (SELECT COUNT(*) FROM file_managed WHERE id = ANY($3)) \
             + (SELECT COUNT(*) FROM users WHERE id = ANY($4))",
        )
        .bind(format!("%{}%", self.marker))
        .bind(vec![self.doc.clone(), self.group_type.clone()])
        .bind(&files)
        .bind(&users)
        .fetch_one(&self.db)
        .await
        .expect("leftover count");
        assert_eq!(left, 0, "the fixture leaves nothing behind");
    }
}

/// The marker's files `viewer` lists through the service, and the total, the
/// way the browse route asks: every file for a file administrator, the
/// viewer's own scope on Live otherwise.
async fn listed(app: &TestApp, viewer: &UserContext, marker: &str) -> (BTreeSet<String>, i64) {
    let scope = if trovato_kernel::file::administers_files(viewer) {
        MediaScope::All
    } else {
        MediaScope::VisibleTo(
            app.state
                .items()
                .media_viewer(viewer, &[LIVE_STAGE_ID])
                .await,
        )
    };
    let files = app.state.files();
    let status = Some(FileStatus::Permanent);
    let rows = files
        .list_filtered_media(status, None, Some(marker), &scope, "name", 100, 0)
        .await
        .expect("list media");
    let total = files
        .count_filtered_media(status, None, Some(marker), &scope)
        .await
        .expect("count media");
    (rows.into_iter().map(|f| f.filename).collect(), total)
}

/// The marker's files `cookies` lists through `GET /api/v1/media/browse`,
/// and the total.
async fn browsed(app: &TestApp, cookies: &str, who: Uuid, marker: &str) -> (BTreeSet<String>, i64) {
    let resp = app
        .request_with_cookies(
            Request::get(format!("/api/v1/media/browse?q={marker}&per_page=100"))
                .header("x-forwarded-for", test_ip_for(&who.to_string()))
                .body(Body::empty())
                .unwrap(),
            cookies,
        )
        .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let names = json["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["filename"].as_str().unwrap().to_string())
        .collect();
    (names, json["total"].as_i64().unwrap())
}

/// Switch the session to `stage` through the real route, CSRF token included.
async fn switch_stage(app: &TestApp, cookies: &str, stage: Uuid) {
    let resp = app
        .request_with_cookies(
            Request::get("/user/profile").body(Body::empty()).unwrap(),
            cookies,
        )
        .await;
    let html = String::from_utf8_lossy(&to_bytes(resp.into_body(), usize::MAX).await.unwrap())
        .into_owned();
    let pos = html.find("csrf-token").expect("csrf-token meta tag");
    let start = html[pos..].find("content=\"").map(|p| pos + p + 9).unwrap();
    let end = html[start..].find('"').map(|p| start + p).unwrap();
    let resp = app
        .request_with_cookies(
            Request::post("/admin/stage/switch")
                .header("content-type", "application/json")
                .header("x-forwarded-for", test_ip_for(cookies))
                .header("x-csrf-token", &html[start..end])
                .body(Body::from(
                    serde_json::json!({ "stage_id": stage.to_string() }).to_string(),
                ))
                .unwrap(),
            cookies,
        )
        .await;
    assert_eq!(resp.status(), StatusCode::OK, "stage switch");
}

/// Whether `GET /files/{path}` streams the file to `cookies`.
async fn downloads(app: &TestApp, cookies: &str, who: Uuid, path: &str) -> bool {
    let resp = app
        .request_with_cookies(
            Request::get(format!("/files/{path}"))
                .header("x-forwarded-for", test_ip_for(&who.to_string()))
                .body(Body::empty())
                .unwrap(),
            cookies,
        )
        .await;
    match resp.status() {
        StatusCode::OK => true,
        StatusCode::NOT_FOUND => false,
        other => panic!("unexpected download status {other} for {path}"),
    }
}

#[test]
fn the_media_listing_and_download_follow_the_item_access_rule() {
    run_test(async {
        let app = shared_app().await;
        let fx = Fixture::new(app).await;
        let groups = app.state.groups();
        groups
            .save_type(&fx.private_type())
            .await
            .expect("save group type");

        let internal_stage = common::create_test_stage(app, "b437").await;
        *fx.stage.lock().unwrap() = Some(internal_stage);

        let (uploader, _) = fx.person("b437up", &[]).await;
        let (outsider, outsider_cookies) = fx.person("b437out", &[]).await;
        let (member, member_cookies) = fx.person("b437mem", &[]).await;
        let (author, author_cookies) = fx
            .person("b437auth", &["view own unpublished content"])
            .await;
        let (filer, filer_cookies) = fx.person("b437filer", &["access files"]).await;
        let (admin, admin_cookies) = fx.administrator().await;
        let (bare, _) = fx.person("b437bare", &[]).await;

        let (_, public_uri, public_path) = fx.upload(uploader, "public").await;
        let (_, group_uri, group_path) = fx.upload(uploader, "group").await;
        let (_, draft_uri, draft_path) = fx.upload(uploader, "draft").await;
        let (_, internal_uri, internal_path) = fx.upload(uploader, "internal").await;
        let (_, _, mine_path) = fx.upload(outsider, "mine").await;
        let (_, _, theirs_path) = fx.upload(uploader, "theirs").await;

        fx.item("public", Uuid::nil(), 1, LIVE_STAGE_ID, &public_uri)
            .await;
        let grouped = fx
            .item("grouped", Uuid::nil(), 1, LIVE_STAGE_ID, &group_uri)
            .await;
        fx.item("draft", author, 0, LIVE_STAGE_ID, &draft_uri).await;
        fx.item("internal", Uuid::nil(), 1, internal_stage, &internal_uri)
            .await;

        let creator = UserContext::administrator(Uuid::nil(), vec![]);
        let group = groups
            .create_group(&fx.group_type, &format!("{} club", fx.marker), 1, &creator)
            .await
            .expect("create group")
            .id;
        groups
            .add_content(group, grouped)
            .await
            .expect("add content");
        groups
            .add_member(group, member, MemberState::Active)
            .await
            .expect("active member");

        let refs: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM file_reference fr JOIN file_managed f ON f.id = fr.file_id \
             WHERE f.filename LIKE $1",
        )
        .bind(format!("{}-%", fx.marker))
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(refs, 4, "each item references its file");

        let name = |label: &str| format!("{}-{label}.txt", fx.marker);
        let set = |labels: &[&str]| labels.iter().map(|l| name(l)).collect::<BTreeSet<_>>();
        let every = ["public", "group", "draft", "internal", "mine", "theirs"];
        let paths = [
            ("public", &public_path),
            ("group", &group_path),
            ("draft", &draft_path),
            ("internal", &internal_path),
            ("mine", &mine_path),
            ("theirs", &theirs_path),
        ];

        // Signed in viewers, over HTTP.
        let http_viewers: [(&str, Uuid, &str, &[&str]); 5] = [
            ("outsider", outsider, &outsider_cookies, &["public", "mine"]),
            ("member", member, &member_cookies, &["public", "group"]),
            ("author", author, &author_cookies, &["public", "draft"]),
            ("file administrator", filer, &filer_cookies, &every),
            ("administrator", admin, &admin_cookies, &every),
        ];
        let mut failures = Vec::new();
        for (who, id, cookies, expected) in http_viewers {
            let expected = set(expected);
            let (names, total) = browsed(app, cookies, id, &fx.marker).await;
            if names != expected || total != expected.len() as i64 {
                failures.push(format!(
                    "{who} browse: {names:?} total {total}, expected {expected:?}"
                ));
            }
            for (label, path) in &paths {
                let served = downloads(app, cookies, id, path).await;
                if served != expected.contains(&name(label)) {
                    failures.push(format!("{who} download of {label}: served {served}"));
                }
            }
        }

        // The stages the request reads: a viewer who may open every doc item
        // and may use stages sees the Internal stage's file only while their
        // session reads that stage.
        let view_docs = format!("view any {}", fx.doc);
        let (stager, stager_cookies) = fx.person("b437stage", &["use stages", &view_docs]).await;
        let on_live = set(&["public", "draft"]);
        let on_internal = set(&["public", "draft", "internal"]);
        for (stage, expected) in [
            (None, &on_live),
            (Some(internal_stage), &on_internal),
            (Some(LIVE_STAGE_ID), &on_live),
        ] {
            if let Some(stage) = stage {
                switch_stage(app, &stager_cookies, stage).await;
            }
            let (names, total) = browsed(app, &stager_cookies, stager, &fx.marker).await;
            if &names != expected || total != expected.len() as i64 {
                failures.push(format!(
                    "stage reader on {stage:?}: {names:?} total {total}, expected {expected:?}"
                ));
            }
        }
        if !downloads(app, &stager_cookies, stager, &internal_path).await {
            failures.push("stage reader download of internal: refused".to_string());
        }

        // A signed in viewer without `access content`: every signed in user
        // holds it through the authenticated role, so this one is asked of
        // the service the route calls, with the context taken away.
        let bare_ctx = UserContext::authenticated(bare, vec![]);
        let (names, total) = listed(app, &bare_ctx, &fx.marker).await;
        if !names.is_empty() || total != 0 {
            failures.push(format!(
                "viewer without access content listing: {names:?} total {total}"
            ));
        }
        for (label, _) in &paths {
            let uri = format!(
                "local://{}",
                paths.iter().find(|p| p.0 == *label).unwrap().1
            );
            let served = app
                .state
                .items()
                .can_serve_file(&uri, &bare_ctx)
                .await
                .expect("file access");
            if served {
                failures.push(format!(
                    "viewer without access content download of {label}: served"
                ));
            }
        }

        assert!(failures.is_empty(), "{failures:#?}");
        fx.cleanup_and_check().await;
    });
}
