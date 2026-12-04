#![allow(clippy::unwrap_used, clippy::expect_used)]
//! B451: an import that runs longer than the content type registry keeps its
//! entries still finds every stored type.
//!
//! The registry's copy of a type expires after its time to live (60 seconds by
//! default), and a background task reads the types again on the same period.
//! Between the two, the cache alone answers that a stored type does not exist,
//! and an import that asked only the cache failed a valid line there: a
//! 50,000 record import of a synthetic site failed at line 12,887, exactly 60
//! seconds in, with "content type 'page' does not exist". Expiry is what
//! [`ContentTypeRegistry::invalidate`] does to one entry, so the test expires
//! its own type that way instead of waiting a minute.

mod common;

use common::{run_test, shared_app};
use serde_json::json;
use trovato_kernel::import::import;
use uuid::Uuid;

/// 2014-01-01 (UTC).
const Y2014: i64 = 1_388_534_400;

#[test]
fn an_item_of_a_stored_type_imports_after_the_registrys_copy_expired() {
    run_test(async {
        let app = shared_app().await;

        // A type of this test's own, so expiring it touches no other test.
        let name = format!("b451_{}", &Uuid::now_v7().simple().to_string()[16..]);
        sqlx::query(
            "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, \
             settings) VALUES ($1, $1, '', true, 'Title', 'core', '{}')",
        )
        .bind(&name)
        .execute(&app.db)
        .await
        .expect("seed type");
        app.cleanup_content_type_on_exit(&name);
        app.state
            .content_types()
            .replace(&name, &name, None, json!({ "fields": [] }))
            .await
            .expect("register type");

        let writer_name = common::username("b451");
        app.create_test_user(
            &writer_name,
            "test-password-123",
            &format!("{writer_name}@example.com"),
        )
        .await;
        let writer = common::user_id_of(app, &writer_name).await;
        let item = Uuid::now_v7();
        let pool = app.db.clone();
        common::defer_cleanup(move || async move {
            let _ = sqlx::query("UPDATE item SET current_revision_id = NULL WHERE id = $1")
                .bind(item)
                .execute(&pool)
                .await;
            let _ = sqlx::query("DELETE FROM item_revision WHERE item_id = $1")
                .bind(item)
                .execute(&pool)
                .await;
            let _ = sqlx::query("DELETE FROM item WHERE id = $1")
                .bind(item)
                .execute(&pool)
                .await;
            let _ = sqlx::query("DELETE FROM users WHERE id = $1")
                .bind(writer)
                .execute(&pool)
                .await;
        });

        // What the time to live does to the entry, a minute early.
        app.state.content_types().invalidate(&name);
        assert!(
            app.state.content_types().get(&name).is_none(),
            "the registry's copy is gone, as it is once it expires"
        );

        let line = json!({
            "type": "item", "id": item, "item_type": name, "title": "B451 story",
            "author_id": writer, "created": Y2014, "changed": Y2014,
        });
        let report = import(&app.state, format!("{line}\n").as_bytes(), false)
            .await
            .expect("a stored type is found whatever the cache holds");
        assert_eq!(report.of("item").created, 1);
        let stored: Option<String> = sqlx::query_scalar("SELECT type FROM item WHERE id = $1")
            .bind(item)
            .fetch_optional(&app.db)
            .await
            .unwrap();
        assert_eq!(stored.as_deref(), Some(name.as_str()));
    });
}
