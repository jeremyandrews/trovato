#![allow(clippy::unwrap_used, clippy::expect_used)]
//! What the menu screens and the menu settings of an item's form cost in statements (BG15
//! part 21).
//!
//! Apart from `menu_admin_items_test`: the caches are the process's, and what another test
//! clears a page reads again, so each test here runs with no other beside it.
//! Requires Postgres (a user allowed to create a database) and Redis.

mod common;
#[path = "common/menu_sites.rs"]
mod menu_sites;

use common::form_in;
use menu_sites::*;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use uuid::Uuid;

/// Held by each test while it runs.
static ALONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn run_alone(test: impl Future<Output = ()>) {
    common::run_test(async {
        let _alone = ALONE.lock().await;
        test.await;
    });
}

/// A menu's page sends as many statements for a thousand links as for ten, and reads
/// the links by their menu.
#[test]
fn a_menu_of_a_thousand_links_reads_no_more_than_one_of_ten() {
    run_alone(async {
        let a = seed_site("bg15vsize").await;
        a.menu("small").await;
        a.menu("large").await;
        // Three more of a thousand, so that a menu is a part of what its site has: the
        // links of a site that has them all in one are read as well by the site.
        let mut menus = vec![("small", 10), ("large", 1000)];
        for menu in ["second", "third", "fourth"] {
            a.menu(menu).await;
            menus.push((menu, 1000));
        }
        for (menu, links) in menus {
            a.many_links(menu, links).await;
        }
        let owner = a.owner().await;
        let read = async |path: String| fewest(&owner, &path).await.1;
        let link_in = |menu: &'static str, n: i32| async move {
            sqlx::query_scalar::<_, Uuid>("SELECT md5($1 || $2::int)::uuid")
                .bind(menu)
                .bind(n)
                .fetch_one(&app().db)
                .await
                .unwrap()
        };
        let first = link_in("large", 7).await;
        let small = link_in("small", 7).await;
        for (of_ten, of_a_thousand) in [
            (format!("{MENUS}/small"), format!("{MENUS}/large")),
            (format!("{MENUS}/small/add"), format!("{MENUS}/large/add")),
            (
                format!("{MENUS}/small/{small}/edit"),
                format!("{MENUS}/large/{first}/edit"),
            ),
            (
                format!("{MENUS}/small/{small}/delete"),
                format!("{MENUS}/large/{first}/delete"),
            ),
        ] {
            let (ten, thousand) = (read(of_ten).await, read(of_a_thousand.clone()).await);
            assert!(ten > 0, "statements are counted");
            println!("{of_a_thousand}: {thousand} statements");
            assert_eq!(ten, thousand, "{of_a_thousand}");
        }
        let html = owner.page(&format!("{MENUS}/large")).await;
        assert!(html.contains("Page 1 <code>"), "a page's title: {html}");

        sqlx::query("ANALYZE item")
            .execute(&app().db)
            .await
            .unwrap();
        let mut tx = app().db.begin().await.unwrap();
        sqlx::query("SET LOCAL enable_seqscan = off")
            .execute(&mut *tx)
            .await
            .unwrap();
        let plan: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "EXPLAIN SELECT id, menu_name, path, title, parent_id, weight, hidden, plugin, \
                    stage_id, created, changed, target_id \
             FROM {} menu_link WHERE menu_name = 'large' AND stage_id = '{LIVE_STAGE_ID}' \
               AND tenant_id = '{}' ORDER BY weight ASC, title ASC, id ASC",
            trovato_kernel::models::menu_link_store::LINK_ROWS,
            a.tenant
        )))
        .fetch_all(&mut *tx)
        .await
        .unwrap();
        let plan = plan.join("\n");
        assert!(plan.contains("idx_item_menu_links"), "{plan}");
    });
}

/// The form of a page names the links written with its address, which are not its own,
/// and reads them with the links it reads anyway.
#[test]
fn the_form_of_a_page_names_the_links_written_with_its_address() {
    run_alone(async {
        let a = seed_site("bg15vnote").await;
        let page = a.page("About us", "/about", 1).await;
        let other = a.page("Contact", "/contact", 1).await;
        let owner = a.owner().await;
        let form = format!("/admin/content/{page}/edit");
        let read = async || fewest(&owner, &form).await;
        a.link("main", "Other", "/contact", None).await;
        let (html, before) = read().await;
        assert!(!html.contains("This page is also in"), "{html}");
        let id = a.link("main", "About", "/about", None).await;
        let (html, after) = read().await;
        assert!(
            html.contains("This page is also in Main") && html.contains("as a link to /about."),
            "{html}"
        );
        assert!(
            html.contains(&format!("href=\"{MENUS}/main/{id}/edit\"")),
            "{html}"
        );
        let form_html = form_in(&html, "item_edit_page").unwrap();
        assert_eq!(
            common::input_value_in(form_html, "_menu_link")
                .as_deref()
                .unwrap_or_default(),
            "",
            "it is not the form's own"
        );
        assert!(before > 0);
        println!("the form of a page: {before} statements, with the note {after}");
        // The links are read with the others: what is one more is the language its editor
        // reads.
        assert!(
            after <= before + 1,
            "{before} statements, with the note {after}"
        );

        // A save of the page leaves it alone.
        let mut fields = hidden(&html, "item_edit_page");
        fields.push(("title".to_string(), "About us".to_string()));
        fields.push(("_menu_rendered".to_string(), "1".to_string()));
        fields.push(("_menu_link".to_string(), String::new()));
        let kept = stored(id).await;
        saved(&owner.post(&form, &fields).await);
        assert_eq!(stored(id).await.fields, kept.fields);

        // Nobody who may not change the menus reads of it.
        let (_, editor) = a
            .member("editor", &["edit any page content", "edit any content"])
            .await;
        let answer = editor.get(&form).await;
        assert!(!answer.body.contains("This page is also in"));
        let _ = other;
    });
}

/// What a site says of the entries of plugins is read with its links: a page costs the same
/// with 50 overrides as with none, whether its menus are cached or read again, and whether
/// the site has no link or a thousand. So does the page of the menu that lists them.
#[test]
fn overrides_of_plugin_entries_cost_no_statement() {
    run_alone(async {
        let set = async |tenant: Uuid, overrides: i32| {
            sqlx::query(
                "INSERT INTO menu (tenant_id, name, label, settings) \
                 SELECT $1, name, name, CASE WHEN $2 = 0 THEN '{}'::jsonb ELSE \
                        jsonb_build_object('overrides', (SELECT jsonb_object_agg('/entry-' || n, \
                            jsonb_build_object('title', 'Entry ' || n, 'weight', n)) \
                          FROM generate_series(1, $2) n)) END \
                 FROM unnest(ARRAY['main', 'account']) name \
                 ON CONFLICT (tenant_id, name) DO UPDATE SET settings = EXCLUDED.settings",
            )
            .bind(tenant)
            .bind(overrides)
            .execute(&app().db)
            .await
            .expect("store the overrides");
            trovato_kernel::menu::invalidate_config_menus();
        };
        for links in [0, 1000] {
            let site = seed_site("bg15vover").await;
            sqlx::query("DELETE FROM item WHERE tenant_id = $1 AND kind = 7")
                .bind(site.tenant)
                .execute(&app().db)
                .await
                .unwrap();
            if links > 0 {
                site.many_links("main", links).await;
            }
            let (visitor, owner) = (Browser::anonymous(&site.host), site.owner().await);
            let menu = format!("{MENUS}/main");
            // The fewest of some reads: warm, after the menus are cleared, and of the menu page.
            let cost = async |fewest: &mut [usize; 3]| {
                for (at, (who, path, cold)) in [
                    (&visitor, "/", false),
                    (&visitor, "/", true),
                    (&owner, menu.as_str(), false),
                ]
                .into_iter()
                .enumerate()
                {
                    for _ in 0..4 {
                        if cold {
                            trovato_kernel::menu::clear_local_config_menus();
                        }
                        let (answer, statements) = statements_of(who.get(path)).await;
                        assert_eq!(answer.status, axum::http::StatusCode::OK);
                        fewest[at] = fewest[at].min(statements);
                    }
                }
            };
            // Another process may clear the menus before each read of a round. A further round
            // only brings a figure down to what the page costs, so one statement more for an
            // override is there after the last round too.
            let (mut none, mut fifty) = ([usize::MAX; 3], [usize::MAX; 3]);
            for _ in 0..12 {
                set(site.tenant, 0).await;
                cost(&mut none).await;
                set(site.tenant, 50).await;
                cost(&mut fifty).await;
                if none == fifty && none[0] < none[1] {
                    break;
                }
            }
            println!("{links} links: [warm, cold, menu page] {none:?}, with overrides {fifty:?}");
            assert!(none[0] > 0 && none[0] < none[1], "statements are counted");
            assert_eq!(none, fifty, "{links} links");
        }
    });
}
