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
#[path = "common/profile_waits.rs"]
mod waits;

use common::run_test;
use profiles::{HEAL, one_profile, profiles, unhealed};
use sqlx::PgPool;
use trovato_kernel::services::tenant_service;
use uuid::Uuid;
use waits::{backend, until, waits_for};

// =============================================================================
// At the same moment
// =============================================================================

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
            trovato_kernel::services::site_templates::adopt(
                &pool,
                "second",
                "item_type",
                "club",
                false,
            )
            .await
        });
        assert!(waits_for(db.pool(), &run, holder, "role_permissions").await);
        removal.commit().await.unwrap();
        assert!(matches!(
            run.await.unwrap().expect("the site's type"),
            trovato_kernel::services::site_templates::Adopted::Copied { .. }
        ));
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
