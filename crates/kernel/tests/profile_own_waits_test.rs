#![allow(clippy::unwrap_used, clippy::expect_used)]
//! What a save of a profile waits for, as `profile_save_waits_test`, where the test needs
//! an app and a database of its own: a plugin hears of the save, its site goes, the turns
//! at the profile's versions, and an item that refers to it (BG11 part 14).
//!
//! Requires Postgres and Redis.

mod common;
#[path = "common/profiles.rs"]
mod profiles;
#[path = "common/profile_waits.rs"]
mod waits;

use common::{TestApp, run_test};
use profiles::{change, nothing_left, on, one_profile, owner, person, profiles};
use serde_json::json;
use sqlx::PgPool;
use trovato_kernel::content::profile_kind::AccountWrite;
use trovato_kernel::models::UpdateUser;
use trovato_kernel::services::tenant_service;
use trovato_kernel::tap::UserContext;
use uuid::Uuid;
use waits::{backend, until, waiter, waits_for};

/// Somebody saves an item, and at that moment their profile that refers to it: the
/// item's save has the item and then refers to its author, and the profile's has the
/// author and then refers to the item.
#[test]
fn an_item_and_the_profile_that_refers_to_it_are_saved_at_once() {
    run_test(async {
        let (_own, app) = own_app("bg11p14_ref").await;
        app.state
            .content_types()
            .add_field("profile", "field_club", "Club", "record_reference")
            .await
            .unwrap();
        let id = person(app, "bg11p14_ref").await;
        let profile = one_profile(&app.db, id, "the account").await;
        let club: Uuid = sqlx::query_scalar(
            "INSERT INTO item (id, type, title, author_id, status, fields, created, changed) \
             VALUES ($2, 'page', 'The club', $1, 1, '{}', 1, 1) RETURNING id",
        )
        .bind(id)
        .bind(Uuid::now_v7())
        .fetch_one(&app.db)
        .await
        .unwrap();
        let mut item = app.db.begin().await.unwrap();
        let held = backend(&mut item).await;
        sqlx::query("SELECT 1 FROM item WHERE id = $1 FOR UPDATE")
            .bind(club)
            .execute(&mut *item)
            .await
            .unwrap();
        let save = tokio::spawn(async move {
            let by = owner(id);
            let named = UpdateUser {
                display_name: Some("Member".to_string()),
                ..Default::default()
            };
            let account = AccountWrite::new(app.state.users(), id, named, &by);
            let words = change(json!({ "field_club": club }));
            let items = app.state.items();
            items.update_with_account(profile, words, &account).await
        });
        assert!(
            waits_for(&app.db, &save, held, "item").await,
            "the profile's save has the account and waits for the item"
        );
        // As the item's save writes its version.
        sqlx::query("SELECT 1 FROM users WHERE id = $1 FOR KEY SHARE")
            .bind(id)
            .execute(&mut *item)
            .await
            .expect("the item's save goes on");
        item.commit().await.unwrap();
        assert!(save.await.unwrap().expect("no deadlock").is_some());
    });
}

/// An app on a database of its own.
async fn own_app(prefix: &str) -> (trovato_test_utils::ScratchDb, &'static TestApp) {
    let own = common::migrated_db::migrated_scratch_db(prefix).await;
    let app = TestApp::with_config(|config| config.database_url = own.url()).await;
    (own, Box::leak(Box::new(app)))
}

/// A site of `app` whose owner has a profile: the site, the owner and the profile.
async fn a_sites_profile(app: &TestApp, name: &str) -> [Uuid; 3] {
    let made = tenant_service::create_site_with_new_owner(
        &app.db,
        "Second",
        name,
        &format!("owner-{name}"),
        &format!("{name}@example.com"),
        None,
        None,
        None,
    )
    .await
    .expect("make a site");
    let profile = one_profile(&app.db, made.owner_id, "the owner").await;
    [made.tenant.id, made.owner_id, profile]
}

/// The owner's save of the profile, or of a translation of it, on its site.
fn saving(
    app: &'static TestApp,
    [site, id, profile]: [Uuid; 3],
    translates: bool,
) -> tokio::task::JoinHandle<anyhow::Result<bool>> {
    tokio::spawn(async move {
        let items = app.state.items();
        if translates {
            let by = UserContext::administrator(id, Vec::new());
            let made = on(
                site,
                items.save_translation(profile, "it", "P", &json!({}), &by),
            )
            .await;
            return made.map(|_| true);
        }
        let words = change(json!({ "digest_frequency": "weekly" }));
        let saved = on(site, items.update(profile, words, &owner(id))).await;
        saved.map(|item| item.is_some())
    })
}

/// A plugin told of a deletion in progress may save the profile of who leaves,
/// and the deletion waits for the plugin: a wait the database knows nothing of.
/// The save gives up with a refusal, and the deletion goes on.
#[test]
fn a_save_the_accounts_deletion_waits_for_is_refused() {
    run_test(async {
        let (_own, app) = own_app("bg11p14_tap").await;
        let of = a_sites_profile(app, "second").await;
        let [_, id, profile] = of;
        // As `delete_account` has it while it tells the plugins.
        let mut deletion = app.db.begin().await.unwrap();
        sqlx::query("SELECT service_kind FROM users WHERE id = $1 FOR UPDATE")
            .bind(id)
            .execute(&mut *deletion)
            .await
            .unwrap();
        // Both begin before either is waited for: each has the whole limit to wait out.
        let saves = [false, true].map(|translates| (translates, saving(app, of, translates)));
        for (translates, save) in saves {
            until("the end of the save", async || {
                save.is_finished().then_some(())
            })
            .await;
            let error = save.await.unwrap().expect_err("the account is held");
            let told = format!("{error:#}");
            assert!(
                told.contains("account is being changed or deleted"),
                "translates: {translates}: {told}"
            );
        }
        sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(id)
            .execute(&mut *deletion)
            .await
            .expect("the deletion goes on");
        deletion.commit().await.unwrap();
        nothing_left(&app.db, id, profile).await;
    });
}

/// From now on the database `db`, the test's own, keeps a row of
/// `version_told` for each version written, with the limit on waits it was written
/// under: also of a version that is deleted again.
async fn tell_versions(db: &PgPool) {
    sqlx::raw_sql(
        "CREATE TABLE version_told (wait_limit TEXT); \
         CREATE FUNCTION tell_version() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
         INSERT INTO version_told VALUES (current_setting('lock_timeout')); \
         RETURN NEW; END $$; \
         CREATE TRIGGER tells_version BEFORE INSERT ON item_revision \
         FOR EACH ROW EXECUTE FUNCTION tell_version()",
    )
    .execute(db)
    .await
    .unwrap();
}

/// The limit is for the account alone: what a save waits for after it, it waits
/// for as every save does.
#[test]
fn a_profile_save_waits_for_the_rest_as_any_save_does() {
    run_test(async {
        let (_own, app) = own_app("bg11p14_put").await;
        let of = a_sites_profile(app, "second").await;
        tell_versions(&app.db).await;
        for translates in [false, true] {
            assert!(saving(app, of, translates).await.unwrap().expect("a save"));
        }
        let usual: String = sqlx::query_scalar("SELECT current_setting('lock_timeout')")
            .fetch_one(&app.db)
            .await
            .unwrap();
        let limits: Vec<String> =
            sqlx::query_scalar("SELECT DISTINCT wait_limit FROM version_told")
                .fetch_all(&app.db)
                .await
                .unwrap();
        assert_eq!(limits, [usual]);
    });
}

/// A profile saved while the row of its site is deleted, which takes the site,
/// then its items, then its accounts: before the save begins, between what it
/// holds first and the profile, and between the profile and its new version. The
/// two wait for each other, and nothing of the site is left.
#[test]
fn a_profile_save_and_the_deletion_of_its_site_wait_for_each_other() {
    run_test(async {
        let (_own, app) = own_app("bg11p14_site").await;
        tell_versions(&app.db).await;
        for translates in [false, true] {
            for (nth, stops) in [
                "SELECT 1 FROM users WHERE id = $1 FOR KEY SHARE",
                "SELECT 1 FROM item WHERE author_id = $1 FOR UPDATE",
                "LOCK TABLE item_revision IN SHARE MODE",
            ]
            .into_iter()
            .enumerate()
            {
                let what = format!("translates: {translates}, {stops}");
                let of = a_sites_profile(app, &format!("site-{translates}-{nth}")).await;
                // Of this one's save alone.
                sqlx::query("DELETE FROM version_told")
                    .execute(&app.db)
                    .await
                    .unwrap();
                let [site, id, _] = of;
                let mut gate = app.db.begin().await.unwrap();
                let held = backend(&mut gate).await;
                let stop = sqlx::query(stops);
                let stop = if stops.contains("$1") {
                    stop.bind(id)
                } else {
                    stop
                };
                stop.execute(&mut *gate).await.unwrap();
                let deleting = || {
                    tokio::spawn(async move {
                        sqlx::query("DELETE FROM tenant WHERE id = $1")
                            .bind(site)
                            .execute(&app.db)
                            .await
                    })
                };
                let gone_says = "DELETE FROM tenant";
                let (save, gone) = if nth == 0 {
                    // The profile is deleted, and the account waited for.
                    let gone = deleting();
                    let first = waiter(&app.db, &gone, &[held], gone_says).await;
                    let first = first.expect("the deletion waits");
                    let save = saving(app, of, translates);
                    let second = waiter(&app.db, &save, &[first], "").await;
                    assert!(second.is_some(), "{what}: the save waits");
                    (save, gone)
                } else {
                    let save = saving(app, of, translates);
                    let first = waiter(&app.db, &save, &[held], "item").await;
                    let first = first.expect("the save waits");
                    let gone = deleting();
                    let second = waiter(&app.db, &gone, &[held, first], gone_says).await;
                    assert!(second.is_some(), "{what}: the deletion waits");
                    (save, gone)
                };
                gate.rollback().await.unwrap();
                let (save, gone) = (save.await.unwrap(), gone.await.unwrap());
                gone.unwrap_or_else(|e| panic!("{what}: the site: {e:#}"));
                // Of a profile that is gone there is nothing to translate.
                if let Err(e) = save {
                    let told = format!("{e:#}");
                    assert!(nth == 0 && !told.contains("deadlock"), "{what}: {told}");
                }
                // The save's own answer reads the item again, which may be gone
                // with the site by then: whether it was written is told here.
                let written: bool =
                    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM version_told)")
                        .fetch_one(&app.db)
                        .await
                        .unwrap();
                assert_eq!(written, nth > 0, "{what}");
                assert!(profiles(&app.db, id).await.is_empty(), "{what}");
            }
        }
    });
}
