#![allow(clippy::unwrap_used, clippy::expect_used)]
//! What waits for what where an account, its profile, its site, its language and the
//! menus of the links to it change at the same moment (BG11 part 14): nothing is ended
//! as a deadlock, and nothing of the first is lost. What a profile is and who sees it is
//! in `profile_items_test`.
//!
//! Requires Postgres and Redis.

mod common;
#[path = "common/profiles.rs"]
mod profiles;

use common::{TestApp, defer_cleanup, run_test, shared_app};
use profiles::{
    HEAL, admin, change, menu_with, nothing_left, on, one_profile, owner, person, profiles,
    remove_site, save_at, unhealed,
};
use serde_json::json;
use sqlx::PgPool;
use trovato_kernel::content::profile_kind::AccountWrite;
use trovato_kernel::models::UpdateUser;
use trovato_kernel::services::tenant_service;
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

// =============================================================================
// At the same moment
// =============================================================================

async fn backend(conn: &mut sqlx::PgConnection) -> i32 {
    sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(conn)
        .await
        .unwrap()
}

/// Until `asked` answers. One that never does hangs: the test says what it
/// waited for, rather than run until something stops it. No other test waits by
/// the clock, and none is quicker or slower for this.
async fn until<T>(what: &str, mut asked: impl AsyncFnMut() -> Option<T>) -> T {
    let hangs = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        if let Some(answer) = asked().await {
            return answer;
        }
        assert!(
            std::time::Instant::now() < hangs,
            "it hangs: {what} did not come about"
        );
        tokio::task::yield_now().await;
    }
}

/// The session that waits for a lock one of `holders` has, in a statement that
/// says `says`: the one of `run`, not any other on a shared database. `None` when
/// `run` ended without.
async fn waiter<T>(
    db: &PgPool,
    run: &tokio::task::JoinHandle<T>,
    holders: &[i32],
    says: &str,
) -> Option<i32> {
    until(&format!("a wait for the lock by `{says}`"), async || {
        let ended = run.is_finished();
        // As who signed in: the role a session takes sees no other's statement.
        let mut asking = db.begin().await.unwrap();
        sqlx::raw_sql("SET LOCAL ROLE NONE")
            .execute(&mut *asking)
            .await
            .unwrap();
        let found: Option<i32> = sqlx::query_scalar(
            "SELECT pid FROM pg_stat_activity WHERE datname = current_database() \
             AND pid <> ALL($1) AND pg_blocking_pids(pid) && $1 \
             AND position($2 IN query) > 0 LIMIT 1",
        )
        .bind(holders)
        .bind(says)
        .fetch_optional(&mut *asking)
        .await
        .unwrap();
        asking.rollback().await.unwrap();
        found.map(Some).or(ended.then_some(None))
    })
    .await
}

/// Until `run` waits for a lock `holder` has, in a statement that says `says`:
/// whether it does. `false` when it ended without.
async fn waits_for<T>(
    db: &PgPool,
    run: &tokio::task::JoinHandle<T>,
    holder: i32,
    says: &str,
) -> bool {
    waiter(db, run, &[holder], says).await.is_some()
}

const MOVE: &str = "UPDATE users SET tenant_id = $2 WHERE id = $1";

/// A profile made at the moment its account moves to another site ends on the
/// account's site, whichever comes first.
#[test]
fn a_profile_made_while_its_account_moves_is_on_the_accounts_site() {
    run_test(async {
        let (db, site, ids) = unhealed("bg11p14_move", 2).await;
        let pool = db.pool();
        for (id, moves_first) in [(ids[0], false), (ids[1], true)] {
            let mut first = pool.begin().await.unwrap();
            let holder = backend(&mut first).await;
            let second = pool.clone();
            let run = if moves_first {
                sqlx::query(MOVE)
                    .bind(id)
                    .bind(site)
                    .execute(&mut *first)
                    .await
                    .unwrap();
                tokio::spawn(async move { sqlx::query(HEAL).bind(id).execute(&second).await })
            } else {
                sqlx::query(HEAL)
                    .bind(id)
                    .execute(&mut *first)
                    .await
                    .unwrap();
                tokio::spawn(
                    async move { sqlx::query(MOVE).bind(id).bind(site).execute(&second).await },
                )
            };
            let says = if moves_first { HEAL } else { MOVE };
            let waited = waits_for(pool, &run, holder, says).await;
            first.commit().await.unwrap();
            run.await.unwrap().expect("the second one");
            assert_eq!(
                profiles(pool, id).await.len(),
                1,
                "moves first: {moves_first}"
            );
            assert_eq!(
                profiles(pool, id).await[0].1,
                site,
                "moves first: {moves_first}, waited: {waited}"
            );
            assert!(waited, "moves first: {moves_first}");
        }
    });
}

/// Neither an account that is deleted nor a site that is keeps a profile made
/// meanwhile, and none of them stops the other.
#[test]
fn a_profile_made_while_its_account_or_site_goes_goes_too() {
    run_test(async {
        let (db, site, ids) = unhealed("bg11p14_gone", 4).await;
        let pool = db.pool();
        sqlx::query("UPDATE users SET tenant_id = $1 WHERE id = ANY($2)")
            .bind(site)
            .bind(&ids[2..])
            .execute(pool)
            .await
            .unwrap();
        for (id, goes_first, sql, key) in [
            (ids[0], false, "DELETE FROM users WHERE id = $1", ids[0]),
            (ids[1], true, "DELETE FROM users WHERE id = $1", ids[1]),
            (ids[2], false, "DELETE FROM users WHERE id = $1", ids[2]),
            (ids[3], true, "DELETE FROM tenant WHERE id = $1", site),
        ] {
            let mut first = pool.begin().await.unwrap();
            let holder = backend(&mut first).await;
            let second = pool.clone();
            let run = if goes_first {
                sqlx::query(sql)
                    .bind(key)
                    .execute(&mut *first)
                    .await
                    .unwrap();
                tokio::spawn(async move { sqlx::query(HEAL).bind(id).execute(&second).await })
            } else {
                sqlx::query(HEAL)
                    .bind(id)
                    .execute(&mut *first)
                    .await
                    .unwrap();
                tokio::spawn(async move { sqlx::query(sql).bind(key).execute(&second).await })
            };
            assert!(
                waits_for(pool, &run, holder, if goes_first { HEAL } else { sql }).await,
                "{sql}, first: {goes_first}"
            );
            first.commit().await.unwrap();
            run.await.unwrap().expect("no deadlock and no error");
            assert!(
                profiles(pool, id).await.is_empty(),
                "{sql}, first: {goes_first}"
            );
        }
    });
}

/// The backfill never holds one account while it waits for another, so nothing
/// that takes accounts in another order can deadlock with it.
#[test]
fn the_backfill_waits_holding_nothing() {
    run_test(async {
        let (db, _, ids) = unhealed("bg11p14_order", 3).await;
        let pool = db.pool();
        let lock = "SELECT 1 FROM users WHERE id = $1 FOR UPDATE";
        let mut other = pool.begin().await.unwrap();
        let holder = backend(&mut other).await;
        sqlx::query(lock)
            .bind(ids[1])
            .execute(&mut *other)
            .await
            .unwrap();
        let filling = pool.clone();
        let run = tokio::spawn(async move {
            sqlx::raw_sql("CALL profiles_for_accounts(10)")
                .execute(&filling)
                .await
        });
        assert!(
            waits_for(pool, &run, holder, "profiles_for_accounts").await,
            "it waits for the account"
        );
        // The accounts on both sides of it: refused at once if they are held.
        for id in [ids[0], ids[2]] {
            sqlx::query("SELECT 1 FROM users WHERE id = $1 FOR UPDATE NOWAIT")
                .bind(id)
                .execute(&mut *other)
                .await
                .expect("the backfill holds no account while it waits");
        }
        sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(ids[1])
            .execute(&mut *other)
            .await
            .unwrap();
        other.commit().await.unwrap();
        run.await.unwrap().expect("the backfill ends");
        for (id, left) in ids.into_iter().zip([1, 0, 1]) {
            assert_eq!(profiles(pool, id).await.len(), left);
        }
    });
}

/// A language something is still written in is not deleted, and the profiles in
/// it are not touched to find that out: the refusal waits for nobody who holds
/// one. A language only profiles are in goes, and they move to the default.
#[test]
fn a_language_that_cannot_go_leaves_the_profiles_alone() {
    run_test(async {
        let db = common::migrated_db::migrated_scratch_db("bg11p14_lang").await;
        let pool = db.pool();
        let id = Uuid::now_v7();
        for sql in [
            "INSERT INTO language (id, label, weight, is_default, direction) \
             VALUES ('xx', 'Leaving', 9, false, 'ltr')",
            "INSERT INTO users (id, name, pass, mail, status) SELECT $1, 'speaker', '', '', 1",
        ] {
            let query = sqlx::query(sql);
            let query = if sql.contains("$1") {
                query.bind(id)
            } else {
                query
            };
            query.execute(pool).await.expect(sql);
        }
        sqlx::query(HEAL).bind(id).execute(pool).await.unwrap();
        let profile = one_profile(pool, id, "the account").await;
        let page = Uuid::now_v7();
        sqlx::query("UPDATE item SET language = 'xx' WHERE id = $1")
            .bind(profile)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO item (id, type, title, author_id, status, created, changed, language) \
             VALUES ($1, 'page', 'Written in it', $2, 1, 1, 1, 'xx')",
        )
        .bind(page)
        .bind(id)
        .execute(pool)
        .await
        .unwrap();

        let mut other = pool.begin().await.unwrap();
        let holder = backend(&mut other).await;
        sqlx::query("SELECT 1 FROM item WHERE id = $1 FOR UPDATE")
            .bind(profile)
            .execute(&mut *other)
            .await
            .unwrap();
        let deleting = pool.clone();
        let run =
            tokio::spawn(
                async move { trovato_kernel::models::Language::delete(&deleting, "xx").await },
            );
        let waited = waits_for(pool, &run, holder, "item").await;
        other.rollback().await.unwrap();
        let error = run.await.unwrap().expect_err("a page is written in it");
        assert!(error.to_string().contains("1 item(s)"), "{error:#}");
        assert!(!waited, "it held the profiles before it refused");

        sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(page)
            .execute(pool)
            .await
            .unwrap();
        let gone = trovato_kernel::models::Language::delete(pool, "xx").await;
        assert!(gone.expect("only a profile is in it"));
        let language: String = sqlx::query_scalar("SELECT language FROM item WHERE id = $1")
            .bind(profile)
            .fetch_one(pool)
            .await
            .unwrap();
        assert_eq!(language, "en");
    });
}

/// Until the session `pid` waits for a lock, whoever has it.
async fn blocked(db: &PgPool, pid: i32) {
    until(&format!("a lock session {pid} waits for"), async || {
        let waits: bool = sqlx::query_scalar("SELECT cardinality(pg_blocking_pids($1)) > 0")
            .bind(pid)
            .fetch_one(db)
            .await
            .unwrap();
        waits.then_some(())
    })
    .await;
}

/// The account a test signs in with goes under the lock of the guard that
/// keeps the last administrator: removed between the two counts of another
/// test's deletion, on a database with no other administrator, it made that
/// deletion a refused one.
#[test]
fn a_tests_administrator_is_not_removed_while_an_account_is_deleted() {
    run_test(async {
        let db = common::migrated_db::migrated_scratch_db("bg11p14_adm").await;
        let mut guard = db.pool().begin().await.unwrap();
        trovato_kernel::models::role::AdminGuard::begin(&mut guard)
            .await
            .unwrap();
        let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *guard)
            .await
            .unwrap();
        let pool = db.pool().clone();
        let run = tokio::spawn(async move { common::remove_account(&pool, "nobody").await });
        let waited = waits_for(db.pool(), &run, holder, "pg_advisory_xact_lock").await;
        guard.commit().await.unwrap();
        run.await.unwrap().unwrap();
        assert!(waited, "removed beside a deletion under way");
    });
}

/// Making a group type gives every site its types, and each site's `system`
/// role the right to make them. A role that goes at that moment, as each test
/// that removes its site has it, is waited for and passed over.
#[test]
fn a_site_that_loses_its_role_meanwhile_stops_no_group_type() {
    run_test(async {
        let db = common::migrated_db::migrated_scratch_db("bg11p14_role").await;
        let made = tenant_service::create_site_with_new_owner(
            db.pool(),
            "Second",
            "second",
            "owner",
            "owner@example.com",
            None,
            None,
            None,
        )
        .await
        .expect("make a site");
        sqlx::query(
            "INSERT INTO item_type (type, label, plugin, kind, template) \
             VALUES ('club', 'Club', 'core', 'content', TRUE)",
        )
        .execute(db.pool())
        .await
        .unwrap();
        let mut removal = db.pool().begin().await.unwrap();
        let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *removal)
            .await
            .unwrap();
        let gone =
            sqlx::query("DELETE FROM roles WHERE tenant_id = $1 AND machine_name = 'system'")
                .bind(made.tenant.id)
                .execute(&mut *removal)
                .await
                .unwrap();
        assert_eq!(gone.rows_affected(), 1);
        let pool = db.pool().clone();
        let run = tokio::spawn(async move {
            trovato_kernel::services::site_templates::give_item_types(&pool, &["club".to_string()])
                .await
        });
        assert!(waits_for(db.pool(), &run, holder, "role_permissions").await);
        removal.commit().await.unwrap();
        assert_eq!(run.await.unwrap().expect("the sites' types"), 1);
    });
}

/// What writes a profile, or hangs a row on it.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Writes {
    /// Its owner saves it.
    Owner,
    /// Who administers accounts saves it.
    Manager,
    /// Its owner, who may translate, writes a translation of it.
    Translator,
    /// Its owner saves it with the account, as the form of the two does.
    Both,
}

/// `id` saves `profile` with the name they are shown by, as the form of the two does.
async fn save_both(app: &TestApp, id: Uuid, profile: Uuid, digest: &str) -> anyhow::Result<bool> {
    let by = owner(id);
    let named = UpdateUser {
        display_name: Some(format!("Told {digest}")),
        ..Default::default()
    };
    let account = AccountWrite::new(app.state.users(), id, named, &by);
    let words = change(json!({ "digest_frequency": digest }));
    let saved = app.state.items();
    let saved = saved.update_with_account(profile, words, &account).await;
    saved.map(|user| user.is_some())
}

/// What takes a profile away with its account.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Goes {
    /// A new site takes the account over.
    Adopted,
    /// The account is deleted.
    Deleted,
}

/// A write of a profile and the end of its account where it is, begun in either
/// order while a third session holds the profile, so that both are under way
/// when it lets go: neither ends the other as a deadlock, and nothing of the
/// first is lost.
async fn a_write_beside(writes: Writes, goes: Goes, write_first: bool) {
    let app = shared_app().await;
    let what = format!("{writes:?} {goes:?}, the write first: {write_first}");
    let id = person(app, "bg11p14_beside").await;
    let manager = person(app, "bg11p14_manager").await;
    let profile = one_profile(&app.db, id, "the account").await;
    let writing = move || {
        tokio::spawn(async move {
            let items = app.state.items();
            if writes == Writes::Both {
                return save_both(app, id, profile, "weekly").await;
            }
            let by = match writes {
                Writes::Owner | Writes::Both => owner(id),
                Writes::Manager => UserContext::administrator(manager, Vec::new()),
                Writes::Translator => UserContext::administrator(id, Vec::new()),
            };
            if writes == Writes::Translator {
                let made = items
                    .save_translation(profile, "it", "Profilo", &json!({}), &by)
                    .await;
                return made.map(|_| true);
            }
            let words = change(json!({ "digest_frequency": "weekly" }));
            let saved = items.update(profile, words, &by).await;
            saved.map(|item| item.is_some())
        })
    };
    let going = move || {
        tokio::spawn(async move {
            if goes == Goes::Deleted {
                let sessions = app.state.session_registry();
                let gone = app.state.users().delete(id, &admin(), sessions).await;
                return gone.map(|_| None);
            }
            let machine = format!("bg11p14b-{}", &Uuid::now_v7().simple().to_string()[16..]);
            let made =
                tenant_service::create_site(&app.db, "Taker", &machine, id, None, None, None).await;
            made.map(|made| Some((made.tenant.id, made.owner_id)))
        })
    };
    // What either waits for the profile in.
    let ends = match goes {
        Goes::Adopted => "UPDATE users",
        Goes::Deleted => "FROM item",
    };
    let mut gate = app.db.begin().await.unwrap();
    let held = backend(&mut gate).await;
    sqlx::query("SELECT 1 FROM item WHERE id = $1 FOR UPDATE")
        .bind(profile)
        .execute(&mut *gate)
        .await
        .unwrap();
    let (write, gone) = if write_first {
        let write = writing();
        let first = waiter(&app.db, &write, &[held], "FROM item")
            .await
            .expect("it waits");
        let gone = going();
        let second = waiter(&app.db, &gone, &[held, first], "users").await;
        assert!(second.is_some(), "{what}: the second waits too");
        (write, gone)
    } else {
        let gone = going();
        let first = waiter(&app.db, &gone, &[held], ends)
            .await
            .expect("it waits");
        let write = writing();
        let second = waiter(&app.db, &write, &[held, first], "users").await;
        assert!(second.is_some(), "{what}: the second waits too");
        (write, gone)
    };
    gate.rollback().await.unwrap();
    let (write, gone) = (write.await.unwrap(), gone.await.unwrap());
    let gone = gone.unwrap_or_else(|e| panic!("{what}: the account: {e:#}"));
    // Here and not in the task: a cleanup belongs to the thread that asks for it.
    if let Some((site, _)) = gone {
        remove_site(app, site);
    }
    if write_first {
        let written = *write
            .as_ref()
            .unwrap_or_else(|e| panic!("{what}: the write: {e:#}"));
        // Its answer reads the item again, and a deletion may have come by then.
        assert!(
            written || goes == Goes::Deleted,
            "{what}: the profile was there to write"
        );
    } else if let Err(e) = &write {
        // The item is gone, or on a site the writer is not of: a refusal.
        let told = format!("{e:#}");
        assert!(!told.contains("deadlock"), "{what}: {told}");
    }
    let Some((site, owned_by)) = gone else {
        nothing_left(&app.db, id, profile).await;
        return;
    };
    // A site takes over who has written nothing but their profile, and copies
    // anybody else.
    if owned_by == id {
        assert_eq!(profiles(&app.db, id).await, [(profile, site)], "{what}");
    }
    if writes != Writes::Translator {
        // One a manager wrote in is still its account's.
        assert_eq!(owned_by, id, "{what}: the site has the account");
        let digest: Option<String> =
            sqlx::query_scalar("SELECT fields ->> 'digest_frequency' FROM item WHERE id = $1")
                .bind(profile)
                .fetch_one(&app.db)
                .await
                .unwrap();
        // One that comes second finds the profile on its new site, or is refused.
        let weekly = digest.as_deref() == Some("weekly");
        assert_eq!(weekly, write.is_ok(), "{what}: {digest:?}");
        // The account's half goes with the profile's.
        let named: String = sqlx::query_scalar("SELECT display_name FROM users WHERE id = $1")
            .bind(id)
            .fetch_one(&app.db)
            .await
            .unwrap();
        let both = writes == Writes::Both && weekly;
        assert_eq!(named == "Told weekly", both, "{what}: {named}");
    }
}

/// Two saves of one account with its profile take turns, whole: each holds the account
/// as it writes it from the start, so neither waits for the other with a part of it.
#[test]
fn two_saves_of_an_account_with_its_profile_take_turns() {
    run_test(async {
        let app = shared_app().await;
        let id = person(app, "bg11p14_twice").await;
        let profile = one_profile(&app.db, id, "the account").await;
        let mut gate = app.db.begin().await.unwrap();
        let held = backend(&mut gate).await;
        // Held as another change of the account holds it: both get as far as they can.
        sqlx::query("SELECT 1 FROM users WHERE id = $1 FOR NO KEY UPDATE")
            .bind(id)
            .execute(&mut *gate)
            .await
            .unwrap();
        let save = move |digest| tokio::spawn(save_both(app, id, profile, digest));
        let one = save("weekly");
        let first = waiter(&app.db, &one, &[held], "users").await;
        let two = save("daily");
        let second = waiter(&app.db, &two, &[held, first.unwrap()], "users").await;
        assert!(second.is_some(), "the second waits too");
        gate.rollback().await.unwrap();
        for save in [one, two] {
            assert!(save.await.unwrap().expect("no deadlock"));
        }
        let (named, digest): (String, String) = sqlx::query_as(
            "SELECT u.display_name, i.fields ->> 'digest_frequency' FROM users u \
             JOIN item i ON i.author_id = u.id AND i.kind = 4 WHERE u.id = $1",
        )
        .bind(id)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(
            named,
            format!("Told {digest}"),
            "one save, not half of each"
        );
    });
}

/// A save of an account with its profile holds the account as its own update does: what
/// refers to the account, as each row somebody writes does, waits for neither.
#[test]
fn a_save_of_both_passes_who_refers_to_the_account() {
    run_test(async {
        let app = shared_app().await;
        let id = person(app, "bg11p14_refers").await;
        let profile = one_profile(&app.db, id, "the account").await;
        let mut other = app.db.begin().await.unwrap();
        let held = backend(&mut other).await;
        sqlx::query("SELECT 1 FROM users WHERE id = $1 FOR KEY SHARE")
            .bind(id)
            .execute(&mut *other)
            .await
            .unwrap();
        let save = tokio::spawn(save_both(app, id, profile, "weekly"));
        assert!(!waits_for(&app.db, &save, held, "users").await);
        assert!(save.await.unwrap().expect("no wait"));
        other.rollback().await.unwrap();
    });
}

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

/// An import of a translation of a profile, of a version of it and of its end each
/// hold the account before the profile, as its deletion does: the deletion, which
/// has the account already, gets the profile and does not wait for the import.
#[test]
fn an_import_of_a_profiles_translation_holds_the_account_first() {
    run_test(async {
        let app = shared_app().await;
        let id = person(app, "bg11p14_imptr").await;
        let profile = one_profile(&app.db, id, "the account").await;
        let words = Uuid::now_v7();
        for record in [
            json!({ "type": "translation", "id": words, "item_id": profile, "language": "it",
                "title": "Profilo", "author_id": id, "created": 10, "changed": 20 }),
            json!({ "type": "revision", "id": Uuid::now_v7(), "item_id": words,
                "author_id": id, "title": "Prima", "created": 15 }),
            json!({ "type": "delete", "kind": "translation", "id": words }),
        ] {
            // As `delete_account` has it before it takes the profile.
            let mut deletion = app.db.begin().await.unwrap();
            let held = backend(&mut deletion).await;
            sqlx::query("SELECT 1 FROM users WHERE id = $1 FOR UPDATE")
                .bind(id)
                .execute(&mut *deletion)
                .await
                .unwrap();
            let line = record.to_string();
            let import = tokio::spawn(async move {
                trovato_kernel::import::import(&app.state, line.as_bytes(), false).await
            });
            assert!(
                waits_for(&app.db, &import, held, "FROM users").await,
                "{record}: the import waits for the account"
            );
            sqlx::query("SELECT 1 FROM item WHERE id = $1 FOR UPDATE NOWAIT")
                .bind(profile)
                .execute(&mut *deletion)
                .await
                .unwrap_or_else(|e| panic!("{record}: the import holds the profile: {e}"));
            deletion.rollback().await.unwrap();
            import
                .await
                .unwrap()
                .unwrap_or_else(|e| panic!("{record}: {e:#}"));
        }
        // The earlier version, the translation, and the one that took it off the site.
        let versions: Vec<(String, i16)> = sqlx::query_as(
            "SELECT title, status FROM item_revision WHERE item_id = $1 ORDER BY status DESC, title",
        )
        .bind(words)
        .fetch_all(&app.db)
        .await
        .unwrap();
        let versions: Vec<(&str, i16)> = versions.iter().map(|(t, s)| (t.as_str(), *s)).collect();
        assert_eq!(versions, [("Prima", 1), ("Profilo", 1), ("Profilo", 0)]);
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

/// A profile saved while a site takes its account over, by its owner and by who
/// administers accounts.
#[test]
fn a_profile_save_and_a_site_that_takes_the_account_wait_for_each_other() {
    run_test(async {
        for writes in [Writes::Owner, Writes::Manager, Writes::Both] {
            for write_first in [true, false] {
                a_write_beside(writes, Goes::Adopted, write_first).await;
            }
        }
    });
}

/// Whoever writes a menu link holds its menu and then refers to an account, so what
/// takes both of a person's takes the menus of the links to their profile first: a
/// save that changes its address, each way the account is deleted, and a site that
/// takes it over. While one waits for the menu, the account is free.
#[test]
fn the_menus_of_links_to_a_profile_are_held_before_its_account() {
    run_test(async {
        let app = shared_app().await;
        for way in [
            "a save",
            "deleted",
            "deleted by the row",
            "imported",
            "adopted",
        ] {
            let id = person(app, "bg11p14_menus").await;
            let profile = one_profile(&app.db, id, way).await;
            // A deletion finds it by the person's page too.
            let path = match way {
                "a save" => format!("/item/{profile}"),
                _ => format!("/user/{id}"),
            };
            let menu = menu_with(app, &[path]).await;
            let mut gate = app.db.begin().await.unwrap();
            let held = backend(&mut gate).await;
            sqlx::query("SELECT 1 FROM menu WHERE name = $1 FOR NO KEY UPDATE")
                .bind(&menu)
                .execute(&mut *gate)
                .await
                .unwrap();
            let run = tokio::spawn(async move {
                match way {
                    "a save" => save_at(app, id, profile, &format!("/ada-{id}"))
                        .await
                        .map(|()| None),
                    "deleted" => {
                        let sessions = app.state.session_registry();
                        let gone = app.state.users().delete(id, &admin(), sessions).await;
                        gone.map(|_| None)
                    }
                    "deleted by the row" => trovato_kernel::models::User::delete(&app.db, id)
                        .await
                        .map(|_| None),
                    "imported" => {
                        let line =
                            json!({ "type": "delete", "kind": "user", "id": id }).to_string();
                        trovato_kernel::import::import(&app.state, line.as_bytes(), false)
                            .await
                            .map(|_| None)
                    }
                    _ => {
                        let machine = format!("bg11p14m-{}", &id.simple().to_string()[16..]);
                        tenant_service::create_site(
                            &app.db, "Taker", &machine, id, None, None, None,
                        )
                        .await
                        .map(|made| Some(made.tenant.id))
                    }
                }
            });
            assert!(
                waits_for(&app.db, &run, held, "menu").await,
                "{way}: it waits for the menu"
            );
            // As the link it writes refers to the account.
            sqlx::query("SELECT 1 FROM users WHERE id = $1 FOR KEY SHARE NOWAIT")
                .bind(id)
                .execute(&mut *gate)
                .await
                .unwrap_or_else(|e| panic!("{way}: it holds the account: {e}"));
            gate.rollback().await.unwrap();
            let site: Option<Uuid> = run
                .await
                .unwrap()
                .unwrap_or_else(|e| panic!("{way}: {e:#}"));
            if let Some(site) = site {
                remove_site(app, site);
            }
            let links: i64 =
                sqlx::query_scalar("SELECT count(*) FROM item WHERE kind = 7 AND menu_name = $1")
                    .bind(&menu)
                    .fetch_one(&app.db)
                    .await
                    .unwrap();
            assert_eq!(
                links,
                i64::from(way == "a save"),
                "{way}: the link to the profile"
            );
        }
    });
}

/// Two ends of one account at once: it is deleted on its screen, which holds the account
/// while it tells the plugins and then takes the menus, while an import deletes it or a
/// new site takes it over, which take the menus first. One waits for the other from its
/// start, so neither is ended as a deadlock.
#[test]
fn two_ends_of_an_account_take_turns() {
    run_test(async {
        let app = shared_app().await;
        for way in ["imported", "adopted"] {
            let id = person(app, "bg11p14_ends").await;
            let profile = one_profile(&app.db, id, way).await;
            let menu = menu_with(app, &[format!("/item/{profile}")]).await;
            let mut gate = app.db.begin().await.unwrap();
            let held = backend(&mut gate).await;
            sqlx::query("SELECT 1 FROM menu WHERE name = $1 FOR NO KEY UPDATE")
                .bind(&menu)
                .execute(&mut *gate)
                .await
                .unwrap();
            let run = tokio::spawn(async move {
                if way == "imported" {
                    let line = json!({ "type": "delete", "kind": "user", "id": id }).to_string();
                    return trovato_kernel::import::import(&app.state, line.as_bytes(), false)
                        .await
                        .map(|_| None);
                }
                let machine = format!("bg11p14e-{}", &id.simple().to_string()[16..]);
                tenant_service::create_site(&app.db, "Taker", &machine, id, None, None, None)
                    .await
                    .map(|made| Some(made.tenant.id))
            });
            let first = waiter(&app.db, &run, &[held], "menu")
                .await
                .expect("the first waits for the menu");
            let screen = tokio::spawn(async move {
                let sessions = app.state.session_registry();
                app.state.users().delete(id, &admin(), sessions).await
            });
            let second = waiter(&app.db, &screen, &[held, first], "").await;
            assert!(second.is_some(), "{way}: the second waits too");
            gate.rollback().await.unwrap();
            let (run, screen) = (run.await.unwrap(), screen.await.unwrap());
            if let Ok(Some(site)) = &run {
                remove_site(app, *site);
            }
            run.unwrap_or_else(|e| panic!("{way}: {e:#}"));
            screen.unwrap_or_else(|e| panic!("{way}, the screen: {e:#}"));
            nothing_left(&app.db, id, profile).await;
        }
    });
}

/// The deletion of a language holds it and then moves the profiles written in it. So
/// what writes a profile again and refers to its language takes the language first: a
/// save that gives it an address, and a site that takes the account over. While one
/// waits for the language, the profile is free.
#[test]
fn a_profiles_language_is_held_before_the_profile() {
    run_test(async {
        let app = shared_app().await;
        for way in ["a save", "adopted"] {
            let language = format!("x{}", &Uuid::now_v7().simple().to_string()[26..]);
            // Before the account's, so that it runs after: the profile refers to it.
            let (db, old) = (app.db.clone(), language.clone());
            defer_cleanup(move || async move {
                let _ = sqlx::query("DELETE FROM language WHERE id = $1")
                    .bind(old)
                    .execute(&db)
                    .await;
            });
            let id = person(app, "bg11p14_lang").await;
            let profile = one_profile(&app.db, id, way).await;
            sqlx::query("INSERT INTO language (id, label) VALUES ($1, 'Old')")
                .bind(&language)
                .execute(&app.db)
                .await
                .unwrap();
            sqlx::query("UPDATE item SET language = $2 WHERE id = $1")
                .bind(profile)
                .bind(&language)
                .execute(&app.db)
                .await
                .unwrap();
            let mut gate = app.db.begin().await.unwrap();
            let held = backend(&mut gate).await;
            sqlx::query("SELECT 1 FROM language WHERE id = $1 FOR UPDATE")
                .bind(&language)
                .execute(&mut *gate)
                .await
                .unwrap();
            let run = tokio::spawn(async move {
                if way == "a save" {
                    return save_at(app, id, profile, &format!("/ada-{id}"))
                        .await
                        .map(|()| None);
                }
                let machine = format!("bg11p14g-{}", &id.simple().to_string()[16..]);
                tenant_service::create_site(&app.db, "Taker", &machine, id, None, None, None)
                    .await
                    .map(|made| Some(made.tenant.id))
            });
            assert!(
                waits_for(&app.db, &run, held, "").await,
                "{way}: it waits for the language"
            );
            sqlx::query("SELECT 1 FROM item WHERE id = $1 FOR UPDATE NOWAIT")
                .bind(profile)
                .execute(&mut *gate)
                .await
                .unwrap_or_else(|e| panic!("{way}: it holds the profile: {e}"));
            gate.rollback().await.unwrap();
            let site: Option<Uuid> = run
                .await
                .unwrap()
                .unwrap_or_else(|e| panic!("{way}: {e:#}"));
            if let Some(site) = site {
                remove_site(app, site);
            }
        }
    });
}

/// A profile saved while its account is deleted.
#[test]
fn a_profile_save_and_the_deletion_of_its_account_wait_for_each_other() {
    run_test(async {
        for writes in [Writes::Owner, Writes::Manager, Writes::Both] {
            for write_first in [true, false] {
                a_write_beside(writes, Goes::Deleted, write_first).await;
            }
        }
    });
}

/// And one that is translated meanwhile.
#[test]
fn a_profiles_translation_and_the_end_of_its_account_wait_for_each_other() {
    run_test(async {
        for goes in [Goes::Adopted, Goes::Deleted] {
            for write_first in [true, false] {
                a_write_beside(Writes::Translator, goes, write_first).await;
            }
        }
    });
}

/// A site that is deleted while a profile is being made on it waits for the
/// profile, whichever step the making has reached: the site is held before the
/// account, as its deletion takes them.
#[test]
fn a_site_that_goes_waits_for_a_profile_half_made() {
    run_test(async {
        let (db, site, ids) = unhealed("bg11p14_half", 1).await;
        let pool = db.pool();
        sqlx::query(MOVE)
            .bind(ids[0])
            .bind(site)
            .execute(pool)
            .await
            .unwrap();
        // Nobody writes an item meanwhile, so the making stops at its insert,
        // with the account held.
        let mut other = pool.begin().await.unwrap();
        sqlx::query("LOCK TABLE item IN SHARE MODE")
            .execute(&mut *other)
            .await
            .unwrap();
        let mut making = pool.acquire().await.unwrap();
        let maker = backend(&mut making).await;
        let id = ids[0];
        let made =
            tokio::spawn(async move { sqlx::query(HEAL).bind(id).execute(&mut *making).await });
        blocked(pool, maker).await;
        let mut going = pool.acquire().await.unwrap();
        let goer = backend(&mut going).await;
        let gone = tokio::spawn(async move {
            sqlx::query("DELETE FROM tenant WHERE id = $1")
                .bind(site)
                .execute(&mut *going)
                .await
        });
        blocked(pool, goer).await;
        other.rollback().await.unwrap();
        made.await.unwrap().expect("the profile is made");
        gone.await.unwrap().expect("and the site goes after it");
        assert!(profiles(pool, id).await.is_empty(), "with the profile");
    });
}

/// A site that takes an account over waits for whoever is at work on the
/// account, holding nothing of it: that session may still change the account.
#[test]
fn a_site_that_takes_an_account_over_does_not_deadlock_with_its_change() {
    run_test(async {
        let db = common::migrated_db::migrated_scratch_db("bg11p14_adopt").await;
        let pool = db.pool();
        let id: Uuid = sqlx::query_scalar(
            "INSERT INTO users (id, name, pass, mail, status) \
             VALUES ('0193a5a0-3333-7000-8000-000000000001', 'free', '', '', 1) RETURNING id",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        sqlx::query(HEAL).bind(id).execute(pool).await.unwrap();
        let mut first = pool.begin().await.unwrap();
        let holder = backend(&mut first).await;
        // What a reference to the account takes, then a change of it.
        sqlx::query("SELECT 1 FROM users WHERE id = $1 FOR KEY SHARE")
            .bind(id)
            .execute(&mut *first)
            .await
            .unwrap();
        let second = pool.clone();
        let run = tokio::spawn(async move {
            tenant_service::create_site(&second, "Taker", "taker", id, None, None, None).await
        });
        assert!(waits_for(pool, &run, holder, "users").await, "it waits");
        sqlx::query("UPDATE users SET access = now() WHERE id = $1")
            .bind(id)
            .execute(&mut *first)
            .await
            .expect("the account is free to change");
        first.commit().await.unwrap();
        let made = run.await.unwrap().expect("the site is made");
        assert_eq!(made.owner_id, id, "and has the account");
        assert_eq!(profiles(pool, id).await[0].1, made.tenant.id);
    });
}
