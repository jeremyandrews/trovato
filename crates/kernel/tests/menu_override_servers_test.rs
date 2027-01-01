#![allow(clippy::unwrap_used, clippy::expect_used)]
//! What a site says of the entries of plugins outlives a restart, and a plugin that is gone
//! for a while (BG15 part 21, decision 5).
//!
//! Apart from `menu_override_test`, whose tests would wait for these servers to start. The
//! site is that of `common/menu_entries.rs`. Requires Postgres (a user allowed to create a
//! database), Redis, and the plugins built (`./scripts/ci-build-plugins.sh`).

mod common;
#[path = "common/menu_entries.rs"]
mod menu_entries;
#[path = "common/menu_sites.rs"]
mod menu_sites;

use std::sync::OnceLock;

use common::TestApp;
use menu_entries::*;
use menu_sites::*;
use serde_json::json;

/// A second server on the site's database, which has the blog and none of the other
/// plugins. It reads what the site says when it is asked, so one does for every test.
fn without_a_plugin() -> &'static TestApp {
    static WITHOUT: OnceLock<TestApp> = OnceLock::new();
    WITHOUT.get_or_init(|| {
        site();
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || handle.block_on(server(&["trovato_blog"])))
            .join()
            .expect("the second server's init thread panicked")
    })
}

/// [`on_site`], with [`without_a_plugin`] started before the test holds the site.
fn with_another_server<F: std::future::Future<Output = ()>>(test: F) {
    without_a_plugin();
    on_site(test);
}

/// An override is there after a restart. While its plugin is gone it is kept and listed as
/// unused, where it can be taken away, and when the plugin is back it counts.
#[test]
fn an_override_outlives_a_restart_and_its_plugin() {
    with_another_server(async {
        let (_, editor) = editor().await;
        let on = |server: &'static TestApp, who: &Browser| Browser {
            host: who.host.clone(),
            cookies: who.cookies.clone(),
            on: server,
        };
        saved(&say(&editor, "main", LAST, &[("title", "Still here")]).await);
        saved(&say(&editor, "main", "/blog", &[("parent", LAST)]).await);

        let restarted: &'static TestApp = Box::leak(Box::new(server(&PLUGINS).await));
        trovato_kernel::menu::clear_local_config_menus();
        let expected = [
            (0, "/", "Home"),
            (0, LAST, "Still here"),
            (1, "/blog", "Blog"),
        ];
        assert_eq!(plain(&header(&on(restarted, &visitor())).await), expected);

        let without = without_a_plugin();
        assert_eq!(
            plain(&header(&on(without, &visitor())).await),
            [(0, "/", "Home"), (0, "/blog", "Blog")],
            "the blog is where its plugin has it"
        );
        let there = on(without, &editor);
        let html = there.page(&format!("{MENUS}/main")).await;
        assert!(html.contains("Overrides that are not used"), "{html}");
        let gone = row(&html, LAST).expect("the unused override");
        assert!(
            gone.contains("Still here") && gone.contains("Remove"),
            "{gone}"
        );
        // Saving another entry keeps it, and what that one says of a place that is gone.
        let form = there.page(&screen("main", "/blog")).await;
        assert!(
            form.contains(&format!("value=\"{LAST}\" selected")),
            "{form}"
        );
        saved(
            &say(
                &there,
                "main",
                "/blog",
                &[("parent", LAST), ("title", "News")],
            )
            .await,
        );
        let kept = settings("main").await;
        assert_eq!(
            kept["overrides"],
            json!({ LAST: { "title": "Still here" }, "/blog": { "title": "News", "parent": LAST } })
        );

        assert_eq!(
            plain(&header(&visitor()).await),
            [
                (0, "/", "Home"),
                (0, LAST, "Still here"),
                (1, "/blog", "News")
            ],
            "it counts where the plugin is"
        );

        // Its form there says what is stored and takes it away.
        let form = there.page(&screen("main", LAST)).await;
        assert!(form.contains("Still here"), "{form}");
        let mut remove = hidden(&form, FORM);
        remove.push(("reset".to_string(), "1".to_string()));
        saved(&there.post(&screen("main", LAST), &remove).await);
        assert_eq!(
            settings("main").await["overrides"],
            json!({ "/blog": { "title": "News", "parent": LAST } })
        );
    });
}

/// Moves that were each in order can store parents that lead round, when a plugin was off at
/// one of them. The site's own export is still imported as it is, and the import says so.
#[test]
fn a_sites_own_export_is_imported_when_its_parents_lead_round() {
    with_another_server(async {
        let (_, editor) = editor().await;
        saved(&say(&editor, "main", "/blog", &[("parent", LAST)]).await);
        saved(&say(&editor, "main", LAST, &[("parent", "/")]).await);
        let refused = say(&editor, "main", "/", &[("parent", "/blog")]).await;
        assert!(refused.body.contains(LOOP), "{}", refused.body);

        // Without the plugin of the one between them, nothing leads round.
        let without = without_a_plugin();
        let there = Browser {
            host: editor.host.clone(),
            cookies: editor.cookies.clone(),
            on: without,
        };
        saved(&say(&there, "main", "/", &[("parent", "/blog")]).await);

        // With it again they do. No entry is lost, and the export is taken back.
        trovato_kernel::menu::clear_local_config_menus();
        let drawn = header(&visitor()).await;
        assert_eq!(drawn.len(), 3, "{drawn:?}");
        let (stored, file) = (settings("main").await, export().await);
        store("main", None).await;
        let done = import(&file).await.expect("import the site's own export");
        let told: Vec<&String> = done
            .warnings
            .iter()
            .filter(|said| said.contains("lead round"))
            .collect();
        assert_eq!(told.len(), 1, "{:?}", done.warnings);
        assert!(told[0].contains("menu 'main'"), "{told:?}");
        assert_eq!(settings("main").await, stored);
        assert_eq!(header(&visitor()).await, drawn);
        assert_eq!(export().await, file, "byte for byte");
    });
}
