#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The text formats `trovato import --site` accepts (BG112).
//!
//! With no `--as` the command acts as the site's `system` account, whose role
//! may use no text format but `plain_text` and `filtered_html`; the import
//! still accepts an item body, a comment and a tile in any format the site
//! has, `full_html` and the site's own formats included, and refuses one the
//! site does not have, another site's own among them. With `--as` it is that
//! user's own format permissions. A dry run answers as the real run does.
//!
//! Each test makes its own site through the production service and removes it,
//! with every row the import wrote, when it ends.

mod common;

use common::{TestApp, run_test, shared_app};
use serde_json::json;
use trovato_kernel::import::{ImportFailed, ImportReport, import};
use trovato_kernel::tenant_scope::Scope;
use uuid::Uuid;

/// 2014-01-01 and 2015-01-01 (UTC).
const Y2014: i64 = 1_388_534_400;
const Y2015: i64 = 1_420_070_400;

/// A network account, removed when the test ends (after the rows registered
/// later, which name it).
async fn account(app: &TestApp, prefix: &str) -> (Uuid, String) {
    let name = common::username(prefix);
    app.create_test_user(&name, "test-password-123", &format!("{name}@example.com"))
        .await;
    let id = common::user_id_of(app, &name).await;
    let pool = app.db.clone();
    common::defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await;
    });
    (id, name)
}

/// Delete the rows `ids` of `table` when the test ends; an item with its
/// revisions.
fn forget_rows(app: &TestApp, table: &'static str, ids: Vec<Uuid>) {
    let pool = app.db.clone();
    common::defer_cleanup(move || async move {
        for id in ids {
            let statements: &[&'static str] = match table {
                "item" => &[
                    "UPDATE item SET current_revision_id = NULL WHERE id = $1",
                    "DELETE FROM item_revision WHERE item_id = $1",
                    "DELETE FROM item WHERE id = $1",
                ],
                "comment" => &["DELETE FROM comment WHERE id = $1"],
                "tile" => &["DELETE FROM tile WHERE id = $1"],
                other => panic!("no cleanup for {other}"),
            };
            for sql in statements {
                let _ = sqlx::query(*sql).bind(id).execute(&pool).await;
            }
        }
    });
}

// =============================================================================
// Text formats on a site, with and without `--as` (BG112)
// =============================================================================

/// A site made through the production service, removed with every row it
/// holds when the test ends; its scope, as `trovato import --site` runs in.
async fn bg112_site(app: &TestApp) -> Scope {
    let (owner, _) = account(app, "bg112_owner").await;
    let machine = format!("bg112-{}", &Uuid::now_v7().simple().to_string()[20..]);
    {
        let (db, machine) = (app.db.clone(), machine.clone());
        common::defer_cleanup(move || async move {
            let tenant: Option<Uuid> =
                sqlx::query_scalar("SELECT id FROM tenant WHERE machine_name = $1")
                    .bind(&machine)
                    .fetch_optional(&db)
                    .await
                    .ok()
                    .flatten();
            let Some(tenant) = tenant else { return };
            for sql in [
                "DELETE FROM user_tenant_role WHERE tenant_id = $1",
                "DELETE FROM user_tenant WHERE tenant_id = $1",
                "DELETE FROM users WHERE tenant_id = $1",
                "DELETE FROM role_permissions WHERE role_id IN (SELECT id FROM roles WHERE tenant_id = $1)",
                "DELETE FROM roles WHERE tenant_id = $1",
                "DELETE FROM tenant_domain WHERE tenant_id = $1",
                "DELETE FROM site_config WHERE tenant_id = $1",
                "DELETE FROM site_text_format WHERE tenant_id = $1",
                "DELETE FROM tenant WHERE id = $1",
            ] {
                let _ = sqlx::query(sql).bind(tenant).execute(&db).await;
            }
        });
    }
    let created = trovato_kernel::services::tenant_service::create_site(
        &app.db, "BG112", &machine, owner, None, None, None,
    )
    .await
    .expect("create the site");
    Scope {
        tenant: created.tenant.id,
        network_host: false,
    }
}

/// An item, a comment on it and a custom HTML tile, all in `format`, with
/// their ids; the rows are removed when the test ends.
fn bg112_records(app: &TestApp, format: &str) -> (Vec<serde_json::Value>, [Uuid; 3]) {
    let (item, comment, tile) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    forget_rows(app, "tile", vec![tile]);
    forget_rows(app, "item", vec![item]);
    forget_rows(app, "comment", vec![comment]);
    let lines = vec![
        json!({
            "type": "item", "id": item, "item_type": "page", "title": "BG112 item",
            "author_id": Uuid::nil(), "created": Y2014, "changed": Y2015,
            "fields": {"body": {"value": "<p>BG112 <iframe src=\"https://example.com\"></iframe></p>", "format": format}}
        }),
        json!({
            "type": "comment", "id": comment, "item_id": item, "parent_id": null,
            "author_id": Uuid::nil(), "subject": "BG112 comment", "body": "<p>BG112</p>",
            "body_format": format, "created": Y2015, "changed": Y2015
        }),
        json!({
            "type": "tile", "id": tile, "machine_name": format!("bg112_{}", tile.simple()),
            "label": "BG112 tile", "region": "sidebar_first", "status": 0,
            "config": {"body": "<p>BG112 tile</p>", "format": format},
            "created": Y2014, "changed": Y2015
        }),
    ];
    (lines, [item, comment, tile])
}

/// The import of `lines` in `scope`, as `trovato import --site` runs it: with
/// no `--as` through [`trovato_kernel::import::import`] (this process names
/// no `--as`, so it acts as the site's `system` account), and with one as that
/// account.
async fn bg112_import(
    app: &TestApp,
    scope: Scope,
    lines: &[serde_json::Value],
    dry_run: bool,
    acting_as: Option<&str>,
) -> anyhow::Result<ImportReport> {
    let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
    trovato_kernel::tenant_scope::scope(scope, async {
        let Some(name) = acting_as else {
            return import(&app.state, text.as_bytes(), dry_run).await;
        };
        let operator = trovato_kernel::services::operator::resolve_for(&app.state, Some(name))
            .await
            .expect("resolve the operator");
        trovato_kernel::import::import_as(
            &app.state,
            text.as_bytes(),
            dry_run,
            Default::default(),
            &operator,
        )
        .await
    })
    .await
}

/// The stored formats of the item's body, the comment and the tile.
async fn bg112_stored(app: &TestApp, [item, comment, tile]: [Uuid; 3]) -> [Option<String>; 3] {
    let item = sqlx::query_scalar("SELECT fields->'body'->>'format' FROM item WHERE id = $1")
        .bind(item)
        .fetch_optional(&app.db)
        .await
        .unwrap()
        .flatten();
    let comment = sqlx::query_scalar("SELECT body_format FROM comment WHERE id = $1")
        .bind(comment)
        .fetch_optional(&app.db)
        .await
        .unwrap();
    let tile = sqlx::query_scalar("SELECT config->>'format' FROM tile WHERE id = $1")
        .bind(tile)
        .fetch_optional(&app.db)
        .await
        .unwrap()
        .flatten();
    [item, comment, tile]
}

/// The line and message an import was refused with.
fn bg112_refusal(result: anyhow::Result<ImportReport>) -> (usize, String) {
    let error = result.expect_err("refused");
    let failed = error
        .downcast_ref::<ImportFailed>()
        .unwrap_or_else(|| panic!("an ImportFailed: {error:#}"));
    (failed.line, failed.message.clone())
}

/// `trovato import --site` with no `--as` acts as the site's `system`
/// account, whose role may not use `full_html`; it still stores an item body, a
/// comment and a tile in `full_html`, a format every site has. A dry run
/// reports what the real run then does, and writes nothing.
#[test]
fn an_import_with_no_as_stores_every_format_the_site_has() {
    run_test(async {
        let app = shared_app().await;
        let site = bg112_site(app).await;
        let (lines, ids) = bg112_records(app, "full_html");

        let dry = bg112_import(app, site, &lines, true, None)
            .await
            .expect("the dry run accepts full_html");
        let real = bg112_import(app, site, &lines, false, None)
            .await
            .expect("the import accepts full_html");
        for kind in ["item", "comment", "tile"] {
            assert_eq!(dry.of(kind).created, 1, "{kind} in the dry run");
            assert_eq!(dry.of(kind), real.of(kind), "{kind}: dry run and real run");
        }
        assert_eq!(
            bg112_stored(app, ids).await,
            [(); 3].map(|()| Some("full_html".to_string()))
        );
    });
}

/// A format the site does not have is refused on every record kind, in a dry
/// run and a real one alike, and nothing is written.
#[test]
fn an_import_with_no_as_refuses_a_format_the_site_lacks() {
    run_test(async {
        let app = shared_app().await;
        let site = bg112_site(app).await;
        let (lines, ids) = bg112_records(app, "made_up_html");
        let (item, comment, tile) = (&lines[0], &lines[1], &lines[2]);
        let mut good_item = item.clone();
        good_item["fields"]["body"]["format"] = json!("full_html");
        for (file, line, expected) in [
            (
                vec![item.clone()],
                1,
                "you may not use the made_up_html text format",
            ),
            (
                vec![good_item.clone(), comment.clone()],
                2,
                "text format 'made_up_html' is not one the site has",
            ),
            (
                vec![tile.clone()],
                1,
                "text format 'made_up_html' is not one the site has",
            ),
        ] {
            for dry_run in [true, false] {
                let (at, message) =
                    bg112_refusal(bg112_import(app, site, &file, dry_run, None).await);
                assert_eq!(at, line, "{message}");
                assert!(message.contains(expected), "dry run {dry_run}: {message}");
            }
        }
        assert_eq!(bg112_stored(app, ids).await, [None, None, None]);
    });
}

/// A format a site made for itself is one that site has: an import with no
/// `--as` stores an item body, a comment and a tile in it there, and refuses
/// the same name on another site, which does not have it.
#[test]
fn an_import_with_no_as_takes_a_sites_own_format_only_on_that_site() {
    use trovato_kernel::content::text_format::{self, FilterKind, TextFormat};
    run_test(async {
        let app = shared_app().await;
        let owner = bg112_site(app).await;
        let other = bg112_site(app).await;
        let own = format!("bg112_own_{}", &Uuid::now_v7().simple().to_string()[20..]);
        let format = TextFormat {
            format: own.clone(),
            name: "BG112 own".to_string(),
            weight: 5,
            filter: FilterKind::Html,
            allowed_tags: vec!["p".to_string()],
            allowed_attributes: Default::default(),
            convert_newlines: false,
            convert_urls: false,
        };
        trovato_kernel::tenant_scope::scope(owner, async {
            assert!(text_format::validate(&format, None).is_empty());
            text_format::save(&app.db, &format).await.expect("save");
        })
        .await;
        text_format::reload(&app.db).await.expect("reload");

        let (lines, ids) = bg112_records(app, &own);
        let report = bg112_import(app, owner, &lines, false, None)
            .await
            .expect("the owning site accepts its own format");
        for kind in ["item", "comment", "tile"] {
            assert_eq!(report.of(kind).created, 1, "{kind}");
        }
        assert_eq!(
            bg112_stored(app, ids).await,
            [(); 3].map(|()| Some(own.clone()))
        );

        let (lines, ids) = bg112_records(app, &own);
        let (item, comment, tile) = (&lines[0], &lines[1], &lines[2]);
        let mut good_item = item.clone();
        good_item["fields"]["body"]["format"] = json!("full_html");
        let missing = format!("text format '{own}' is not one the site has");
        for (file, line, expected) in [
            (
                vec![item.clone()],
                1,
                format!("you may not use the {own} text format"),
            ),
            (vec![good_item, comment.clone()], 2, missing.clone()),
            (vec![tile.clone()], 1, missing),
        ] {
            for dry_run in [true, false] {
                let (at, message) =
                    bg112_refusal(bg112_import(app, other, &file, dry_run, None).await);
                assert_eq!(at, line, "{message}");
                assert!(message.contains(&expected), "dry run {dry_run}: {message}");
            }
        }
        assert_eq!(bg112_stored(app, ids).await, [None, None, None]);
    });
}

/// With `--as` the import is checked against that user's own format
/// permissions: a member of the site without `use full_html` is refused it on
/// every record kind.
#[test]
fn an_import_as_a_user_without_full_html_is_refused_it() {
    run_test(async {
        let app = shared_app().await;
        let site = bg112_site(app).await;
        let (member, name) = account(app, "bg112_member").await;
        app.put_account_on_tenant(member, site.tenant).await;
        let (lines, ids) = bg112_records(app, "full_html");
        let (item, comment, tile) = (&lines[0], &lines[1], &lines[2]);
        let mut plain_item = item.clone();
        plain_item["fields"]["body"]["format"] = json!("plain_text");
        for (file, line) in [
            (vec![item.clone()], 1),
            (vec![plain_item.clone(), comment.clone()], 2),
            (vec![tile.clone()], 1),
        ] {
            for dry_run in [true, false] {
                let (at, message) =
                    bg112_refusal(bg112_import(app, site, &file, dry_run, Some(&name)).await);
                assert_eq!(at, line, "{message}");
                assert!(
                    message.contains("you may not use the full_html text format"),
                    "dry run {dry_run}: {message}"
                );
            }
        }
        assert_eq!(bg112_stored(app, ids).await, [None, None, None]);
    });
}
