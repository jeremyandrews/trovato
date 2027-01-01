#![allow(clippy::unwrap_used, clippy::expect_used)]
//! What a save of a profile, of a translation of it or of its account waits for, and what
//! waits for it, where the account, its site, its language and the menus of the links to
//! it change at the same moment (BG11 part 14): nothing is ended as a deadlock, and
//! nothing of the first is lost. An account that gets its profile meanwhile is in
//! `profile_waits_test`, and a save that needs an app of its own in
//! `profile_own_waits_test`.
//!
//! Requires Postgres and Redis.

mod common;
#[path = "common/profiles.rs"]
mod profiles;
#[path = "common/profile_waits.rs"]
mod waits;

use common::{TestApp, defer_cleanup, run_test, shared_app};
use profiles::{
    admin, change, menu_with, nothing_left, one_profile, owner, person, profiles, remove_site,
    save_at,
};
use serde_json::json;
use trovato_kernel::content::profile_kind::AccountWrite;
use trovato_kernel::models::UpdateUser;
use trovato_kernel::services::tenant_service;
use trovato_kernel::tap::UserContext;
use uuid::Uuid;
use waits::{backend, waiter, waits_for};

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
