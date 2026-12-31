#![allow(clippy::unwrap_used, clippy::expect_used)]
//! B663: when an enabled plugin that implements `tap_field_access` did not
//! load, or fails while answering, no visitor or member can read or change a
//! field it might guard.
//!
//! Each test has a database and a plugins directory of its own
//! (`field_guard_site`). Requires Postgres and Redis.

mod common;
#[path = "field_guard_site/mod.rs"]
mod field_guard_site;

use common::run_test;
use field_guard_site::{OPEN, SECRET};
use field_guard_site::{Site, admin, get, make_note, may, member, visitor};

/// The guard's module is broken: the server starts without it, and hides every
/// field from everyone but administrators. With the guard whole, only the
/// field it denies is hidden.
#[test]
fn a_guard_that_did_not_load_hides_every_field() {
    run_test(async {
        let site = Site::guarded("b663_broken").await;
        let app = site.start().await;
        let note = make_note(&app, "A note").await;
        for user in [visitor(), member()] {
            assert_eq!(may(&app, &user, "view").await, (false, true));
            assert_eq!(may(&app, &user, "edit").await, (false, true));
        }
        let (status, page) = get(&app, &format!("/item/{note}"), "").await;
        assert_eq!(status, 200, "{page}");
        assert!(page.contains(OPEN) && !page.contains(SECRET), "{page}");
        drop(app);

        std::fs::write(site.guard_file("wasm"), "not a module").unwrap();
        let app = site.start().await;
        for user in [visitor(), member()] {
            assert_eq!(may(&app, &user, "view").await, (false, false));
            assert_eq!(may(&app, &user, "edit").await, (false, false));
        }
        assert_eq!(may(&app, &admin(), "view").await, (true, true));
        assert_eq!(may(&app, &admin(), "edit").await, (true, true));
        let (status, page) = get(&app, &format!("/item/{note}"), "").await;
        assert_eq!(status, 200, "{page}");
        assert!(page.contains("A note"), "the title stays: {page}");
        assert!(!page.contains(SECRET), "the private note is shown");
        assert!(!page.contains(OPEN), "every field is hidden");
    });
}

/// The guard traps, then never returns: all the fields asked about are hidden,
/// and the next request, which it answers, is not held to that.
#[test]
fn a_guard_that_fails_to_answer_hides_the_fields_of_that_request_alone() {
    run_test(async {
        let site = Site::guarded("b663_trap").await;
        let app = site.start().await;
        for (mode, operation) in [("trap", "view"), ("trap", "edit"), ("spin", "view")] {
            for user in [visitor(), member()] {
                app.state.items().flush_field_access_cache();
                site.guard_mode(mode).await;
                let ask = may(&app, &user, operation);
                let answered = if mode == "spin" {
                    // The CPU budget, spent at once rather than after ten
                    // seconds.
                    let engine = app.state.plugin_runtime().engine().clone();
                    tokio::pin!(ask);
                    loop {
                        tokio::select! {
                            answered = &mut ask => break answered,
                            () = tokio::time::sleep(std::time::Duration::from_millis(5)) => {
                                engine.increment_epoch();
                            }
                        }
                    }
                } else {
                    ask.await
                };
                assert_eq!(answered, (false, false), "{mode} on {operation}");
                site.guard_mode("ok").await;
                assert_eq!(
                    may(&app, &user, operation).await,
                    (false, true),
                    "the next answer is the guard's own, after {mode} on {operation}"
                );
            }
        }
    });
}
