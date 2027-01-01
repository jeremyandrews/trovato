#![allow(clippy::unwrap_used, clippy::expect_used)]
//! A Link field's `title` and a List field's label are searchable text, on
//! both backends, exactly like a text field; a Link's `uri` and a List's bare
//! key are not (B302).
//!
//! `item_search_vector` (Postgres) and the Pagefind export used to read only
//! `Text`/`TextLong` field names out of `item_type.settings`, so an item
//! findable only by a link's title or a chosen list value was invisible to
//! search.

mod common;

use common::{TestApp, run_test, shared_app};
use trovato_kernel::models::CreateItem;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::tap::UserContext;
use trovato_sdk::types::{FieldDefinition, FieldType};
use uuid::Uuid;

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

/// A fresh type with a Link, a List and a Telephone field. The List's key
/// and label carry `tag`, so a search for either can only match this test's
/// own item, whatever else the shared database holds.
async fn fresh_type(app: &TestApp, tag: &str) -> String {
    let name = format!("b302s_{}", &Uuid::now_v7().simple().to_string()[20..]);
    let key = format!("zqswkey{tag}");
    let label = format!("Golden zqswlabel{tag}");
    let fields = vec![
        FieldDefinition::new("field_link", FieldType::Link).label("Link"),
        FieldDefinition::new("field_choice", FieldType::List)
            .label("Choice")
            .allowed_values(&[(key.as_str(), label.as_str()), ("xk2", "Silver Medal")]),
        FieldDefinition::new("field_tel", FieldType::Telephone).label("Telephone"),
    ];
    create_type(app, &name, &fields).await;
    name
}

/// Create a content type with `fields`, removed with its items at cleanup.
async fn create_type(app: &TestApp, name: &str, fields: &[FieldDefinition]) {
    app.state
        .content_types()
        .create(
            name,
            "Search probe",
            Some("search link/list fixture"),
            serde_json::json!({ "fields": serde_json::to_value(fields).unwrap() }),
        )
        .await
        .expect("create the fixture type");

    let pool = app.db.clone();
    let registry = std::sync::Arc::clone(app.state.content_types());
    let machine_name = name.to_string();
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
}

/// What each backend finds for each of `words`, as the anonymous visitor:
/// the Pagefind export is read once for all of them, as nothing is written
/// between the searches.
async fn found(app: &TestApp, words: &[&str]) -> Vec<(Vec<Uuid>, Vec<Uuid>)> {
    let fragments: Vec<(Uuid, String)> =
        trovato_kernel::cron::indexable_documents(&app.db, app.state.items())
            .await
            .expect("export")
            .iter()
            .map(|d| (d.id, trovato_kernel::cron::render_fragment(d)))
            .collect();
    let mut results = Vec::with_capacity(words.len());
    for word in words {
        let pagefind = fragments
            .iter()
            .filter(|(_, fragment)| fragment.contains(word))
            .map(|(id, _)| *id)
            .collect();
        let postgres = app
            .state
            .search()
            .search_unrecorded(
                word,
                &trovato_kernel::search::SearchVisibility::public([LIVE_STAGE_ID]),
                50,
                0,
            )
            .await
            .expect("search")
            .results
            .into_iter()
            .map(|r| r.id)
            .collect();
        results.push((pagefind, postgres));
    }
    results
}

#[test]
fn a_link_title_and_a_list_label_are_found_by_both_backends() {
    run_test(async {
        let app = shared_app().await;
        let tag = Uuid::now_v7().simple().to_string();
        let item_type = fresh_type(app, &tag).await;
        let title_word = format!("zqswlinktitle{tag}");
        let uri_word = format!("zqswlinkuri{tag}");
        let label_word = format!("zqswlabel{tag}");
        let key_word = format!("zqswkey{tag}");

        let item = app
            .state
            .items()
            .create(
                CreateItem {
                    item_type: item_type.clone(),
                    title: "B302 search probe".to_string(),
                    author_id: Uuid::nil(),
                    status: Some(1),
                    promote: None,
                    sticky: None,
                    fields: Some(serde_json::json!({
                        "field_link": {
                            "uri": format!("/{uri_word}"),
                            "title": title_word,
                        },
                        "field_choice": key_word,
                    })),
                    stage_id: None,
                    language: None,
                    log: None,
                },
                &admin(),
            )
            .await
            .expect("create item");

        let results = found(app, &[&title_word, &label_word, &uri_word, &key_word]).await;
        // The link's title, and the list's label, are findable.
        assert_eq!(
            results[0],
            (vec![item.id], vec![item.id]),
            "a link's title is indexed"
        );
        assert_eq!(
            results[1],
            (vec![item.id], vec![item.id]),
            "a list field's label is indexed"
        );

        // Neither backend finds the item by the link's uri or the list's
        // bare key: those are not prose a reader would search for.
        assert_eq!(results[2], (vec![], vec![]), "a link's uri is not indexed");
        assert_eq!(
            results[3],
            (vec![], vec![]),
            "a list field's bare key is not indexed"
        );

        let pool = app.db.clone();
        let id = item.id;
        common::defer_cleanup(move || async move {
            let _ = sqlx::query("UPDATE item SET current_revision_id = NULL WHERE id = $1")
                .bind(id)
                .execute(&pool)
                .await;
            let _ = sqlx::query("DELETE FROM item_revision WHERE item_id = $1")
                .bind(id)
                .execute(&pool)
                .await;
            let _ = sqlx::query("DELETE FROM item WHERE id = $1")
                .bind(id)
                .execute(&pool)
                .await;
        });
    });
}

/// A Telephone field is never indexed, even when an admin gives it a search
/// weight through the field-type-agnostic search field configuration page:
/// that admin page does not restrict `field_name` to a text field, so both
/// backends must refuse to index a telephone number on their own, not rely
/// on the admin UI to keep one from being configured.
#[test]
fn a_telephone_manually_configured_for_search_is_never_indexed() {
    run_test(async {
        let app = shared_app().await;
        let item_type = fresh_type(app, &Uuid::now_v7().simple().to_string()).await;
        let tag: String = Uuid::now_v7()
            .simple()
            .to_string()
            .chars()
            .filter(char::is_ascii_digit)
            .take(6)
            .collect();
        let phone_word = format!("5550100{tag}");

        common::forget_vector_jobs_on_exit(&app.db, &item_type);
        app.state
            .search()
            .configure_field(&item_type, "field_tel", 'A')
            .await
            .expect("configure a search weight on the telephone field");

        let item = app
            .state
            .items()
            .create(
                CreateItem {
                    item_type: item_type.clone(),
                    title: "B302 telephone search probe".to_string(),
                    author_id: Uuid::nil(),
                    status: Some(1),
                    promote: None,
                    sticky: None,
                    fields: Some(serde_json::json!({ "field_tel": phone_word })),
                    stage_id: None,
                    language: None,
                    log: None,
                },
                &admin(),
            )
            .await
            .expect("create item");

        assert_eq!(
            found(app, &[&phone_word]).await,
            vec![(vec![], vec![])],
            "a telephone number is never indexed, even manually configured for search"
        );

        let pool = app.db.clone();
        let id = item.id;
        let field_type = item_type.clone();
        common::defer_cleanup(move || async move {
            let _ = sqlx::query("UPDATE item SET current_revision_id = NULL WHERE id = $1")
                .bind(id)
                .execute(&pool)
                .await;
            let _ = sqlx::query("DELETE FROM item_revision WHERE item_id = $1")
                .bind(id)
                .execute(&pool)
                .await;
            let _ = sqlx::query("DELETE FROM item WHERE id = $1")
                .bind(id)
                .execute(&pool)
                .await;
            let _ = sqlx::query("DELETE FROM site_search_field_config WHERE item_type = $1")
                .bind(&field_type)
                .execute(&pool)
                .await;
        });
    });
}

/// A Telephone field named like a text field the export reads by name is
/// never indexed or shown either, with no manual search configuration at
/// all: not under the long text field's fallback names (`field_body`, BL-21),
/// which assume a field under either name is text so a type that declares
/// no fields is still findable by its body, and not under the names the
/// result card's metas read (`field_description`, `field_city`,
/// `field_country`, `field_date_start`, `field_date_end`). Each must check
/// a field's real kind first. Pagefind is checked on the whole rendered
/// fragment, metas included.
#[test]
fn a_telephone_field_named_like_a_text_field_is_never_indexed() {
    run_test(async {
        let app = shared_app().await;
        let names = [
            "field_body",
            "field_description",
            "field_city",
            "field_country",
            "field_date_start",
            "field_date_end",
        ];
        let name = format!("b302t_{}", &Uuid::now_v7().simple().to_string()[20..]);
        let fields: Vec<FieldDefinition> = names
            .iter()
            .map(|n| FieldDefinition::new(n, FieldType::Telephone).label(n))
            .collect();
        create_type(app, &name, &fields).await;

        let tag: String = Uuid::now_v7()
            .simple()
            .to_string()
            .chars()
            .filter(char::is_ascii_digit)
            .take(6)
            .collect();
        let phones: Vec<String> = (0..names.len())
            .map(|i| format!("55599{i}0{tag}"))
            .collect();
        let values: serde_json::Map<String, serde_json::Value> = names
            .iter()
            .zip(&phones)
            .map(|(n, p)| ((*n).to_string(), serde_json::Value::String(p.clone())))
            .collect();

        let item = app
            .state
            .items()
            .create(
                CreateItem {
                    item_type: name.clone(),
                    title: "B302 telephone named like text probe".to_string(),
                    author_id: Uuid::nil(),
                    status: Some(1),
                    promote: None,
                    sticky: None,
                    fields: Some(serde_json::Value::Object(values)),
                    stage_id: None,
                    language: None,
                    log: None,
                },
                &admin(),
            )
            .await
            .expect("create item");

        let words: Vec<&str> = phones.iter().map(String::as_str).collect();
        let results = found(app, &words).await;
        for (field, result) in names.iter().zip(results) {
            assert_eq!(
                result,
                (vec![], vec![]),
                "a Telephone field named {field} is never indexed or shown by either backend"
            );
        }

        let pool = app.db.clone();
        let id = item.id;
        common::defer_cleanup(move || async move {
            let _ = sqlx::query("UPDATE item SET current_revision_id = NULL WHERE id = $1")
                .bind(id)
                .execute(&pool)
                .await;
            let _ = sqlx::query("DELETE FROM item_revision WHERE item_id = $1")
                .bind(id)
                .execute(&pool)
                .await;
            let _ = sqlx::query("DELETE FROM item WHERE id = $1")
                .bind(id)
                .execute(&pool)
                .await;
        });
    });
}
