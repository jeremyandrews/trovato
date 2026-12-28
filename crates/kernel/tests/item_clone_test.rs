#![allow(clippy::unwrap_used, clippy::expect_used)]
// `FieldType::File` is deprecated for new fields; its values work for all of 1.x,
// and these tests are what hold that.
#![allow(deprecated)]
//! Clone an item into a new unpublished draft (B306).
//!
//! `ItemService::clone_item` loads the source, then creates the copy through
//! `create_moderated` with the acting user, so every write gate the ordinary
//! create path runs applies here too: nothing is written if a gate refuses.
//! The copy deep-copies the source's fields (including a file reference,
//! which is pointed at rather than duplicated), prefixes its title with
//! "Copy of ", is unpublished, and records one extra audit row. The admin
//! route gates on a `clone {type} content` permission (or `administer
//! content`) plus view access to the source, and offers a confirmation form
//! whose "Also copy translations" checkbox only shows when the source has
//! translations.
//!
//! Requires Postgres + Redis (the shared `TestApp`); runs in CI.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::{TestApp, run_test, shared_app, user_holding};
use trovato_kernel::models::CreateItem;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::tap::UserContext;
use trovato_sdk::types::{FieldDefinition, FieldType};
use uuid::Uuid;

fn admin(id: Uuid) -> UserContext {
    UserContext::administrator(id, vec!["administer site".to_string()])
}

/// A fresh type of this test's own: a body field and a single-value File
/// field, so a clone test can prove a file reference is pointed at and not
/// duplicated. `promote_default`/`sticky_default` are both on, the opposite
/// of a source item's own explicit `0`/`0`, so a clone test can tell "took
/// the type's default" apart from "copied the source's own value".
async fn fresh_type(app: &TestApp) -> String {
    let name = format!("b306clone_{}", &Uuid::now_v7().simple().to_string()[20..]);
    let fields = vec![
        FieldDefinition::new("field_body", FieldType::TextLong).label("Body"),
        FieldDefinition::new("field_file", FieldType::File).label("File"),
    ];
    app.state
        .content_types()
        .create(
            &name,
            "Clone probe",
            Some("item clone fixture"),
            serde_json::json!({
                "fields": serde_json::to_value(&fields).unwrap(),
                "promote_default": true,
                "sticky_default": true,
            }),
        )
        .await
        .expect("create the fixture type");

    let pool = app.db.clone();
    let registry = std::sync::Arc::clone(app.state.content_types());
    let machine_name = name.clone();
    common::defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM item WHERE type = $1")
            .bind(&machine_name)
            .execute(&pool)
            .await;
        let _ = sqlx::query("DELETE FROM item_type WHERE type = $1")
            .bind(&machine_name)
            .execute(&pool)
            .await;
        registry.invalidate(&machine_name);
    });
    name
}

/// A fresh `file_managed` row, owned by `owner`.
async fn managed_file(app: &TestApp, owner: Uuid) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO file_managed (id, owner_id, filename, uri, filemime, filesize, status, created, changed) \
         VALUES ($1, $2, 'probe.png', $3, 'image/png', 4, 1, 1, 1)",
    )
    .bind(id)
    .bind(owner)
    .bind(format!("local://b306clone/{}.png", id.simple()))
    .execute(&app.db)
    .await
    .unwrap();
    common::defer_cleanup({
        let pool = app.db.clone();
        move || async move {
            let _ = sqlx::query("DELETE FROM file_managed WHERE id = $1")
                .bind(id)
                .execute(&pool)
                .await;
        }
    });
    id
}

/// A published source item of `item_type`, authored by `author`, with a body
/// and a file reference.
async fn source_item(app: &TestApp, item_type: &str, author: Uuid, file_id: Uuid) -> Uuid {
    app.state
        .items()
        .create(
            CreateItem {
                item_type: item_type.to_string(),
                title: "Original title".to_string(),
                author_id: author,
                status: Some(1),
                promote: Some(0),
                sticky: Some(0),
                fields: Some(serde_json::json!({
                    "field_body": { "value": "Original body" },
                    "field_file": file_id.to_string(),
                })),
                stage_id: Some(LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: Some("clone fixture".to_string()),
            },
            &admin(author),
        )
        .await
        .expect("create source item")
        .id
}

async fn file_ids_of(app: &TestApp, item_id: Uuid) -> Vec<Uuid> {
    sqlx::query_scalar::<_, Uuid>(
        "SELECT f.id FROM item_reference r JOIN file_managed f ON f.media_id = r.target_id WHERE r.source_id = $1 ORDER BY f.id",
    )
    .bind(item_id)
    .fetch_all(&app.db)
    .await
    .unwrap()
}

/// Cloning copies the type, fields and file reference, prefixes the title,
/// and lands as an unpublished draft authored by the acting user, not the
/// source's author.
#[test]
fn clone_copies_fields_and_file_reference_as_an_unpublished_draft() {
    run_test(async {
        let app = shared_app().await;
        let item_type = fresh_type(app).await;
        let (source_author, _) = user_holding(app, "b306cloneauthor", &[]).await;
        let (actor_id, _) = user_holding(app, "b306cloneactor", &["administer content"]).await;
        let file_id = managed_file(app, source_author).await;
        let source_id = source_item(app, &item_type, source_author, file_id).await;
        // No alias is copied from the source: give the source a real alias before
        // the clone (this fixture type has no pathauto pattern, so it has none
        // of its own) and check afterwards that no row names the clone's
        // address as that alias's source.
        let source_alias = format!("/b306clonealias-{}", Uuid::now_v7().simple());
        sqlx::query(
            "INSERT INTO url_alias (source, alias, language, stage_id, created) \
             VALUES ($1, $2, 'en', $3, 0)",
        )
        .bind(format!("/item/{source_id}"))
        .bind(&source_alias)
        .bind(LIVE_STAGE_ID)
        .execute(&app.db)
        .await
        .unwrap();
        common::defer_cleanup({
            let pool = app.db.clone();
            let source_alias = source_alias.clone();
            move || async move {
                let _ = sqlx::query("DELETE FROM url_alias WHERE alias = $1")
                    .bind(&source_alias)
                    .execute(&pool)
                    .await;
            }
        });

        let actor = admin(actor_id);
        let clone = app
            .state
            .items()
            .clone_item(source_id, &actor, false)
            .await
            .expect("clone the item");
        common::defer_cleanup({
            let pool = app.db.clone();
            move || async move {
                let _ = sqlx::query("DELETE FROM item WHERE id = $1")
                    .bind(clone.id)
                    .execute(&pool)
                    .await;
            }
        });

        assert_eq!(clone.title, "Copy of Original title");
        assert_eq!(clone.item_type, item_type);
        assert_eq!(clone.author_id, actor_id);
        assert_eq!(clone.language, "en");
        assert_eq!(clone.stage_id, LIVE_STAGE_ID);
        assert!(!clone.is_published(), "a clone lands as a draft");
        assert_eq!(
            clone.fields.get("field_body"),
            Some(&serde_json::json!({ "value": "Original body" })),
            "fields are deep-copied"
        );
        // The source was created with promote=0, sticky=0; the type's own
        // defaults are both on (see `fresh_type`). A clone takes the type's
        // defaults, not whatever the source happened to carry.
        assert_eq!(clone.promote, 1, "promote takes the type's default");
        assert_eq!(clone.sticky, 1, "sticky takes the type's default");

        // The clone points at the same file, which is not duplicated.
        let clone_files = file_ids_of(app, clone.id).await;
        assert_eq!(clone_files, vec![file_id]);
        // Neither the acting user nor the source's author owns a second file:
        // a copied file would have been created for one of them.
        let owned_by_actor: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM file_managed WHERE owner_id = $1")
                .bind(actor_id)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(owned_by_actor, 0, "no file is created for the cloning user");
        let owned_by_author: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM file_managed WHERE owner_id = $1")
                .bind(source_author)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(
            owned_by_author, 1,
            "the source's one file is not duplicated"
        );

        let clone_has_same_alias: Option<String> =
            sqlx::query_scalar("SELECT alias FROM url_alias WHERE alias = $1 AND source = $2")
                .bind(&source_alias)
                .bind(format!("/item/{}", clone.id))
                .fetch_optional(&app.db)
                .await
                .unwrap();
        assert!(
            clone_has_same_alias.is_none(),
            "the clone does not inherit the source's alias"
        );
    });
}

/// Cloning records one audit row, action `clone`, with the source id in its
/// details.
#[test]
fn clone_records_one_audit_row_naming_the_source() {
    run_test(async {
        let app = shared_app().await;
        common::ensure_plugin_tables(app, "trovato_audit_log");
        app.ensure_plugin_enabled("trovato_audit_log").await;
        let item_type = fresh_type(app).await;
        let (source_author, _) = user_holding(app, "b306auditauthor", &[]).await;
        let (actor_id, _) = user_holding(app, "b306auditactor", &["administer content"]).await;
        let file_id = managed_file(app, source_author).await;
        let source_id = source_item(app, &item_type, source_author, file_id).await;

        let actor = admin(actor_id);
        let clone = app
            .state
            .items()
            .clone_item(source_id, &actor, false)
            .await
            .expect("clone the item");
        common::defer_cleanup({
            let pool = app.db.clone();
            move || async move {
                let _ = sqlx::query("DELETE FROM item WHERE id = $1")
                    .bind(clone.id)
                    .execute(&pool)
                    .await;
            }
        });

        let rows: Vec<(String, serde_json::Value)> = sqlx::query_as(
            "SELECT action, details FROM audit_log WHERE entity_type = 'item' AND entity_id = $1 \
             AND action = 'clone' ORDER BY created",
        )
        .bind(clone.id.to_string())
        .fetch_all(&app.db)
        .await
        .unwrap();
        assert_eq!(rows.len(), 1, "exactly one clone audit row");
        assert_eq!(
            rows[0].1.get("source_id").and_then(|v| v.as_str()),
            Some(source_id.to_string()).as_deref()
        );
    });
}

/// With `with_translations`, every translation of the source is copied onto
/// the clone with its own title prefixed; without it, none are.
#[test]
fn with_translations_copies_every_translation_prefixed() {
    run_test(async {
        let app = shared_app().await;
        common::ensure_translation_table(app);
        let item_type = fresh_type(app).await;
        let (source_author, _) = user_holding(app, "b306translauthor", &[]).await;
        let (actor_id, _) = user_holding(app, "b306translactor", &["administer content"]).await;
        let file_id = managed_file(app, source_author).await;
        let source_id = source_item(app, &item_type, source_author, file_id).await;

        app.state
            .items()
            .save_translation(
                source_id,
                "it",
                "Titolo originale",
                &serde_json::json!({ "field_body": { "value": "Corpo originale" } }),
                &admin(source_author),
            )
            .await
            .expect("save a translation");

        let actor = admin(actor_id);

        // Without with_translations: none copied.
        let bare_clone = app
            .state
            .items()
            .clone_item(source_id, &actor, false)
            .await
            .expect("clone without translations");
        common::defer_cleanup({
            let pool = app.db.clone();
            move || async move {
                let _ = sqlx::query("DELETE FROM item WHERE id = $1")
                    .bind(bare_clone.id)
                    .execute(&pool)
                    .await;
            }
        });
        let bare_translations = app
            .state
            .items()
            .list_translations(bare_clone.id)
            .await
            .unwrap();
        assert!(bare_translations.is_empty());

        // With with_translations: the "it" translation is copied, title
        // prefixed in its own language.
        let full_clone = app
            .state
            .items()
            .clone_item(source_id, &actor, true)
            .await
            .expect("clone with translations");
        common::defer_cleanup({
            let pool = app.db.clone();
            move || async move {
                let _ = sqlx::query("DELETE FROM item WHERE id = $1")
                    .bind(full_clone.id)
                    .execute(&pool)
                    .await;
            }
        });
        let translations = app
            .state
            .items()
            .list_translations(full_clone.id)
            .await
            .unwrap();
        assert_eq!(translations.len(), 1);
        assert_eq!(translations[0].0, "it");
        assert_eq!(translations[0].1, "Copy of Titolo originale");
    });
}

/// Cloning refuses, and writes nothing, when the acting user lacks view
/// access to the source: the clone permission alone is not enough.
#[test]
fn clone_refuses_without_view_access_to_the_source_and_writes_nothing() {
    run_test(async {
        let app = shared_app().await;
        let item_type = fresh_type(app).await;
        let (source_author, _) = user_holding(app, "b306denyauthor", &[]).await;
        let file_id = managed_file(app, source_author).await;
        // An unpublished item: "view" falls through to role permissions,
        // which the acting user below holds none of.
        let source_id = app
            .state
            .items()
            .create(
                CreateItem {
                    item_type: item_type.clone(),
                    title: "Hidden source".to_string(),
                    author_id: source_author,
                    status: Some(0),
                    promote: Some(0),
                    sticky: Some(0),
                    fields: Some(serde_json::json!({
                        "field_body": { "value": "Hidden body" },
                        "field_file": file_id.to_string(),
                    })),
                    stage_id: Some(LIVE_STAGE_ID),
                    language: Some("en".to_string()),
                    log: None,
                },
                &admin(source_author),
            )
            .await
            .expect("create hidden source")
            .id;

        let (actor_id, _) = user_holding(
            app,
            "b306denyactor",
            &[&format!("clone {item_type} content")],
        )
        .await;
        let actor =
            UserContext::authenticated(actor_id, vec![format!("clone {item_type} content")]);

        let before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM item WHERE type = $1")
            .bind(&item_type)
            .fetch_one(&app.db)
            .await
            .unwrap();

        let result = app.state.items().clone_item(source_id, &actor, false).await;
        assert!(result.is_err(), "clone must refuse without view access");

        let after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM item WHERE type = $1")
            .bind(&item_type)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(before, after, "a refused clone writes nothing");
    });
}

async fn item_count(app: &TestApp, item_type: &str) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM item WHERE type = $1")
        .bind(item_type)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

/// The service itself refuses a user who may view the source but holds no
/// `clone {type} content`, writing nothing.
#[test]
fn the_service_refuses_a_user_without_the_clone_permission() {
    run_test(async {
        let app = shared_app().await;
        let item_type = fresh_type(app).await;
        let (author, _) = user_holding(app, "b306noclauthor", &[]).await;
        let file_id = managed_file(app, author).await;
        let source_id = source_item(app, &item_type, author, file_id).await;
        let actor = UserContext::authenticated(Uuid::now_v7(), vec!["access content".to_string()]);

        let before = item_count(app, &item_type).await;
        let error = app
            .state
            .items()
            .clone_item(source_id, &actor, false)
            .await
            .expect_err("no clone grant, no clone");
        assert!(error.to_string().contains("access denied"), "{error}");
        assert_eq!(item_count(app, &item_type).await, before);
    });
}

/// Copying translations onto a draft the user may not translate refuses the
/// whole clone: no draft, file reference, translation or audit row is left.
#[test]
fn a_clone_whose_translations_are_refused_leaves_nothing_behind() {
    run_test(async {
        let app = shared_app().await;
        common::ensure_translation_table(app);
        common::ensure_plugin_tables(app, "trovato_audit_log");
        app.ensure_plugin_enabled("trovato_audit_log").await;
        let item_type = fresh_type(app).await;
        let (author, _) = user_holding(app, "b306rbauthor", &[]).await;
        let file_id = managed_file(app, author).await;
        let source_id = source_item(app, &item_type, author, file_id).await;
        app.state
            .items()
            .save_translation(
                source_id,
                "it",
                "Titolo",
                &serde_json::json!({ "field_body": { "value": "Corpo" } }),
                &admin(author),
            )
            .await
            .expect("save a translation");

        // May view and clone, may not edit or translate the copy.
        let (actor_id, _) = user_holding(app, "b306rbactor", &[]).await;
        let actor = UserContext::authenticated(
            actor_id,
            vec![
                "access content".to_string(),
                format!("clone {item_type} content"),
            ],
        );

        // The clone alone is allowed, which shows the refusal below is the
        // translations'.
        let plain = app
            .state
            .items()
            .clone_item(source_id, &actor, false)
            .await
            .expect("a plain clone is allowed");
        let before = item_count(app, &item_type).await;

        let error = app
            .state
            .items()
            .clone_item(source_id, &actor, true)
            .await
            .expect_err("translations may not be written onto the copy");
        assert!(error.to_string().contains("access denied"), "{error}");
        assert_eq!(
            item_count(app, &item_type).await,
            before,
            "the unfinished draft is removed"
        );
        let clone_audits: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM audit_log WHERE entity_type = 'item' AND action = 'clone' \
             AND details->>'source_id' = $1",
        )
        .bind(source_id.to_string())
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(clone_audits, 1, "only the finished clone is audited");
        common::defer_cleanup({
            let pool = app.db.clone();
            move || async move {
                let _ = sqlx::query("DELETE FROM item WHERE id = $1")
                    .bind(plain.id)
                    .execute(&pool)
                    .await;
            }
        });
    });
}

async fn body_string(response: axum::response::Response) -> String {
    let bytes = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .expect("read body");
    String::from_utf8_lossy(&bytes).replace("&#x2F;", "/")
}

fn input_value(html: &str, name: &str) -> Option<String> {
    let needle = format!(r#"name="{name}""#);
    let at = html.find(&needle)?;
    let start = html[..at].rfind('<')?;
    let end = at + html[at..].find('>')?;
    let tag = &html[start..end];
    let vat = tag.find(r#"value=""#)? + 7;
    let vend = tag[vat..].find('"')? + vat;
    Some(tag[vat..vend].to_string())
}

/// The route GET /admin/content/{id}/clone shows the confirmation form, with
/// the translations checkbox only when the source has a translation, and
/// POST creates the draft and redirects to its edit form. A viewer with
/// neither `clone {type} content` nor `administer content` is forbidden.
#[test]
fn the_clone_route_confirms_then_redirects_to_the_new_drafts_edit_form() {
    run_test(async {
        let app = shared_app().await;
        let item_type = fresh_type(app).await;
        let (source_author, _) = user_holding(app, "b306routeauthor", &[]).await;
        let file_id = managed_file(app, source_author).await;
        let source_id = source_item(app, &item_type, source_author, file_id).await;

        let (_, admin_cookies) = user_holding(
            app,
            "b306routeadmin",
            &["administer content", "access content", "edit any content"],
        )
        .await;

        let get_response = app
            .request_with_cookies(
                Request::get(format!("/admin/content/{source_id}/clone"))
                    .body(Body::empty())
                    .unwrap(),
                &admin_cookies,
            )
            .await;
        assert_eq!(get_response.status(), StatusCode::OK);
        let html = body_string(get_response).await;
        assert!(
            !html.contains("with_translations"),
            "no checkbox when the source has no translation: {html}"
        );
        let token = input_value(&html, "_token").expect("a csrf token");
        let build_id = input_value(&html, "_form_build_id").expect("a form build id");

        let post_body = format!(
            "_token={}&_form_build_id={}&op=Clone",
            urlencoding::encode(&token),
            urlencoding::encode(&build_id),
        );
        let post_response = app
            .request_with_cookies(
                Request::builder()
                    .method("POST")
                    .uri(format!("/admin/content/{source_id}/clone"))
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .body(Body::from(post_body))
                    .unwrap(),
                &admin_cookies,
            )
            .await;
        assert!(
            post_response.status().is_redirection(),
            "{}",
            post_response.status()
        );
        let location = post_response
            .headers()
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string();
        assert!(
            location.contains("/edit"),
            "redirects to the new draft's edit form: {location}"
        );
        let new_id_str = location
            .trim_start_matches("/admin/content/")
            .trim_end_matches("/edit");
        let new_id: Uuid = new_id_str.parse().expect("a uuid in the redirect");
        common::defer_cleanup({
            let pool = app.db.clone();
            move || async move {
                let _ = sqlx::query("DELETE FROM item WHERE id = $1")
                    .bind(new_id)
                    .execute(&pool)
                    .await;
            }
        });

        let (_, no_perm_cookies) = user_holding(app, "b306routedenied", &[]).await;
        let refused = app
            .request_with_cookies(
                Request::get(format!("/admin/content/{source_id}/clone"))
                    .body(Body::empty())
                    .unwrap(),
                &no_perm_cookies,
            )
            .await;
        assert_eq!(refused.status(), StatusCode::FORBIDDEN);
    });
}

/// A user who may clone but not use the admin edit form lands on the item
/// page's own edit form, not on a page that refuses them.
#[test]
fn a_clone_without_admin_edit_access_redirects_to_the_item_edit_form() {
    run_test(async {
        let app = shared_app().await;
        let item_type = fresh_type(app).await;
        let (author, _) = user_holding(app, "b306plainauthor", &[]).await;
        let file_id = managed_file(app, author).await;
        let source_id = source_item(app, &item_type, author, file_id).await;
        let (_, cookies) = user_holding(
            app,
            "b306plainactor",
            &["access content", &format!("clone {item_type} content")],
        )
        .await;

        let get_response = app
            .request_with_cookies(
                Request::get(format!("/admin/content/{source_id}/clone"))
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(get_response.status(), StatusCode::OK);
        let html = body_string(get_response).await;
        let token = input_value(&html, "_token").expect("a csrf token");
        let build_id = input_value(&html, "_form_build_id").expect("a form build id");
        let response = app
            .request_with_cookies(
                Request::builder()
                    .method("POST")
                    .uri(format!("/admin/content/{source_id}/clone"))
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .body(Body::from(format!(
                        "_token={}&_form_build_id={}&op=Clone",
                        urlencoding::encode(&token),
                        urlencoding::encode(&build_id),
                    )))
                    .unwrap(),
                &cookies,
            )
            .await;
        assert!(response.status().is_redirection(), "{}", response.status());
        let location = response
            .headers()
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string();
        assert!(
            location.starts_with("/item/") && location.ends_with("/edit"),
            "{location}"
        );
        let new_id: Uuid = location
            .trim_start_matches("/item/")
            .trim_end_matches("/edit")
            .parse()
            .expect("a uuid in the redirect");
        common::defer_cleanup({
            let pool = app.db.clone();
            move || async move {
                let _ = sqlx::query("DELETE FROM item WHERE id = $1")
                    .bind(new_id)
                    .execute(&pool)
                    .await;
            }
        });
    });
}
