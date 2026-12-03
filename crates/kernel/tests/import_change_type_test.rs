#![allow(clippy::unwrap_used, clippy::expect_used)]
//! B347: an `item` record whose `type` differs from the stored item's
//! changes the item to the new type, as a new revision.

mod common;

use common::{TestApp, run_test, shared_app};
use serde_json::json;
use trovato_kernel::import::{ImportFailed, ImportReport, import};
use uuid::Uuid;

const Y2014: i64 = 1_388_534_400;
const Y2015: i64 = 1_420_070_400;
const Y2016: i64 = 1_451_606_400;
const Y2017: i64 = 1_483_228_800;

async fn run(app: &TestApp, lines: &[serde_json::Value]) -> anyhow::Result<ImportReport> {
    let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
    import(&app.state, text.as_bytes(), false).await
}

/// A content type with the given fields, removed when the test ends.
async fn content_type(app: &TestApp, fields: serde_json::Value) -> String {
    let name = format!("b347_{}", &Uuid::now_v7().simple().to_string()[16..]);
    sqlx::query(
        "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
         VALUES ($1, $1, '', true, 'Title', 'core', '{}')",
    )
    .bind(&name)
    .execute(&app.db)
    .await
    .expect("seed type");
    app.cleanup_content_type_on_exit(&name);
    app.state
        .content_types()
        .replace(&name, &name, None, json!({ "fields": fields }))
        .await
        .expect("register type");
    name
}

fn forget(app: &TestApp, table: &'static str, ids: Vec<Uuid>, column: &'static str) {
    let pool = app.db.clone();
    common::defer_cleanup(move || async move {
        for id in ids {
            if table == "item" {
                let _ = sqlx::query("UPDATE item SET current_revision_id = NULL WHERE id = $1")
                    .bind(id)
                    .execute(&pool)
                    .await;
                let _ = sqlx::query("DELETE FROM item_revision WHERE item_id = $1")
                    .bind(id)
                    .execute(&pool)
                    .await;
            }
            let _ = sqlx::query(sqlx::AssertSqlSafe(format!(
                "DELETE FROM {table} WHERE {column} = $1"
            )))
            .bind(id)
            .execute(&pool)
            .await;
        }
    });
}

async fn author(app: &TestApp) -> Uuid {
    let name = common::username("b347");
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
    id
}

fn item_line(
    id: Uuid,
    writer: Uuid,
    item_type: &str,
    fields: serde_json::Value,
) -> serde_json::Value {
    json!({
        "type": "item", "id": id, "item_type": item_type, "title": "B347 story",
        "author_id": writer, "created": Y2014, "changed": Y2016, "fields": fields
    })
}

#[test]
fn an_import_changes_an_items_type_as_a_new_revision() {
    run_test(async {
        let app = shared_app().await;
        app.ensure_plugin_enabled("trovato_comments").await;
        app.ensure_plugin_enabled("trovato_redirects").await;
        common::ensure_plugin_tables(app, "trovato_redirects");
        let writer = author(app).await;
        let type_a = content_type(
            app,
            json!([{ "field_name": "field_a", "field_type": { "Text": { "max_length": null } },
                     "label": "A", "required": true }]),
        )
        .await;
        let type_b = content_type(
            app,
            json!([{ "field_name": "field_b", "field_type": "Integer",
                     "label": "Story count", "required": true }]),
        )
        .await;
        let item = Uuid::now_v7();
        let (comment, alias, redirect) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        forget(app, "item", vec![item], "id");
        forget(app, "comment", vec![comment], "id");
        forget(app, "url_alias", vec![alias], "id");
        forget(app, "redirect", vec![redirect], "id");
        let source = format!("/b347-old/{}", item.simple());
        let rest = vec![
            json!({
                "type": "comment", "id": comment, "item_id": item, "parent_id": null,
                "author_id": writer, "subject": "Re", "body": "<p>B347 comment</p>",
                "created": Y2015, "changed": Y2015
            }),
            json!({
                "type": "alias", "id": alias, "source": format!("/item/{item}"),
                "alias": format!("/b347/{}", item.simple()), "created": Y2015, "changed": Y2016
            }),
            json!({
                "type": "redirect", "id": redirect, "source": source,
                "destination": format!("/b347/{}", item.simple()), "created": Y2015
            }),
        ];
        let mut first = vec![item_line(
            item,
            writer,
            &type_a,
            json!({ "field_a": "hello" }),
        )];
        first.extend(rest.clone());
        run(app, &first).await.expect("first import");
        let before: Vec<Uuid> =
            sqlx::query_scalar("SELECT id FROM item_revision WHERE item_id = $1")
                .bind(item)
                .fetch_all(&app.db)
                .await
                .unwrap();
        assert_eq!(before.len(), 1);

        // Refused: a type that does not exist.
        let mut ghost = vec![item_line(item, writer, "b347_no_such_type", json!({}))];
        ghost[0]["changed"] = json!(Y2017);
        let error = run(app, &ghost).await.expect_err("unknown type");
        let failed = error.downcast_ref::<ImportFailed>().unwrap();
        assert!(failed.message.contains("does not exist"), "{failed}");

        // Refused: fields invalid for the new type, naming the field.
        let mut bad = vec![item_line(
            item,
            writer,
            &type_b,
            json!({ "field_b": "not a number" }),
        )];
        bad[0]["changed"] = json!(Y2017);
        let error = run(app, &bad).await.expect_err("invalid field");
        let failed = error.downcast_ref::<ImportFailed>().unwrap();
        assert!(
            failed.message.contains("Story count"),
            "names the field: {failed}"
        );
        let stored: String = sqlx::query_scalar("SELECT type FROM item WHERE id = $1")
            .bind(item)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(stored, type_a, "refused imports write nothing");

        // The change.
        let mut second = vec![item_line(item, writer, &type_b, json!({ "field_b": 7 }))];
        second[0]["changed"] = json!(Y2017);
        let report = run(app, &second).await.expect("type change");
        assert_eq!(report.of("item").updated, 1, "{:?}", report.counts);

        let (stored, fields, current, author_id, created, changed): (
            String,
            serde_json::Value,
            Uuid,
            Uuid,
            i64,
            i64,
        ) = sqlx::query_as(
            "SELECT type, fields, current_revision_id, author_id, created, changed \
             FROM item WHERE id = $1",
        )
        .bind(item)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(stored, type_b);
        assert_eq!(
            fields,
            json!({ "field_b": 7 }),
            "exactly the record's fields"
        );
        assert!(!before.contains(&current), "a new current revision");
        assert_eq!((author_id, created, changed), (writer, Y2014, Y2017));
        let revisions: Vec<(Uuid, serde_json::Value, Option<String>)> = sqlx::query_as(
            "SELECT id, fields, log FROM item_revision WHERE item_id = $1 ORDER BY created, id",
        )
        .bind(item)
        .fetch_all(&app.db)
        .await
        .unwrap();
        assert_eq!(revisions.len(), 2, "the old revision is still stored");
        assert_eq!(revisions[0].1, json!({ "field_a": "hello" }));
        assert_eq!(
            revisions[1].2.as_deref(),
            Some(format!("Type changed from {type_a} to {type_b}").as_str())
        );

        // Only the item record was imported: the others are as they were.
        let comments: Vec<(Uuid, String)> =
            sqlx::query_as("SELECT id, body FROM comment WHERE item_id = $1")
                .bind(item)
                .fetch_all(&app.db)
                .await
                .unwrap();
        assert_eq!(comments, vec![(comment, "<p>B347 comment</p>".to_string())]);
        let aliased: String = sqlx::query_scalar("SELECT source FROM url_alias WHERE id = $1")
            .bind(alias)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(aliased, format!("/item/{item}"), "alias kept");
        let redirected: String =
            sqlx::query_scalar("SELECT destination FROM redirect WHERE id = $1")
                .bind(redirect)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(
            redirected,
            format!("/b347/{}", item.simple()),
            "redirect kept"
        );

        let again = run(app, &second).await.expect("rerun");
        assert_eq!(again.changes(), 0, "{:?}", again.counts);
    });
}

/// Two types with the same fields: a record that differs only in its type is
/// still a change, and an explicit `log` wins over the default.
#[test]
fn a_type_change_alone_is_a_change() {
    run_test(async {
        let app = shared_app().await;
        let writer = author(app).await;
        let fields = json!([{ "field_name": "field_a", "field_type": { "Text": { "max_length": null } },
                              "label": "A", "required": false }]);
        let type_a = content_type(app, fields.clone()).await;
        let type_b = content_type(app, fields).await;
        let item = Uuid::now_v7();
        forget(app, "item", vec![item], "id");
        let first = vec![item_line(
            item,
            writer,
            &type_a,
            json!({ "field_a": "same" }),
        )];
        run(app, &first).await.expect("first import");

        let mut second = vec![item_line(
            item,
            writer,
            &type_b,
            json!({ "field_a": "same" }),
        )];
        second[0]["log"] = json!("Reclassified by the migration");
        let report = run(app, &second).await.expect("type change");
        assert_eq!(report.of("item").updated, 1, "{:?}", report.counts);
        let logs: Vec<Option<String>> = sqlx::query_scalar(
            "SELECT log FROM item_revision WHERE item_id = $1 ORDER BY created, id",
        )
        .bind(item)
        .fetch_all(&app.db)
        .await
        .unwrap();
        assert_eq!(logs.len(), 2);
        assert_eq!(logs[1].as_deref(), Some("Reclassified by the migration"));
        assert_eq!(run(app, &second).await.unwrap().changes(), 0);
    });
}

/// The stored fields belong to the old type: a value the new type refuses is
/// refused even though the item already holds it.
#[test]
fn a_value_stored_under_the_old_type_is_judged_by_the_new_one() {
    run_test(async {
        let app = shared_app().await;
        let writer = author(app).await;
        let type_a = content_type(
            app,
            json!([{ "field_name": "field_n", "field_type": { "Text": { "max_length": null } },
                     "label": "N", "required": false }]),
        )
        .await;
        let type_b = content_type(
            app,
            json!([{ "field_name": "field_n", "field_type": "Integer",
                     "label": "Count", "required": false }]),
        )
        .await;
        let item = Uuid::now_v7();
        forget(app, "item", vec![item], "id");
        run(
            app,
            &[item_line(
                item,
                writer,
                &type_a,
                json!({ "field_n": "abc" }),
            )],
        )
        .await
        .expect("first import");
        let same = [item_line(
            item,
            writer,
            &type_b,
            json!({ "field_n": "abc" }),
        )];
        let error = run(app, &same).await.expect_err("not grandfathered");
        let failed = error.downcast_ref::<ImportFailed>().unwrap();
        assert!(failed.message.contains("Count"), "{failed}");
    });
}
