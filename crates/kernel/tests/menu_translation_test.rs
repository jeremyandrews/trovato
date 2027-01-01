#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Menu links are translated (BG15 part 21): a link's own words in the page's language are
//! what every menu draws, over the title of its page and over the original, and no menu
//! shows the title of a page its viewer may not see.
//!
//! One `host` mode app on a scratch database of this process, with the translation plugin
//! on and three languages. Each test has sites of its own.
//! Requires Postgres (a user allowed to create a database) and Redis.

mod common;
#[path = "common/menu_sites.rs"]
mod menu_sites;

use std::collections::BTreeMap;

use axum::http::StatusCode;
use common::form_in;
use menu_sites::*;
use serde_json::{Value, json};
use trovato_kernel::config_storage::DirectConfigStorage;
use trovato_kernel::config_storage::yaml as config_yaml;
use trovato_kernel::group::{GroupContentType, GroupRole, GroupType, GroupVisibility, RoleScope};
use trovato_kernel::menu::{MenuTreeLink, SiteMenus};
use trovato_kernel::models::UpdateItem;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::tile::{CreateTile, Tile};
use trovato_kernel::plugin::site_plugins::{self, SitePolicy};
use trovato_kernel::tap::UserContext;
use trovato_kernel::tenant_scope;
use trovato_kernel::tools::ToolError;
use uuid::Uuid;

const PLUGIN: &str = "trovato_content_translation";
const FORM: &str = "content_translation_form";
/// What a title that the database cannot hold is refused with.
const NUL: &str = "This holds a character that cannot be stored. Type it again.";

/// Held by every test, and alone by one that changes for all of them where the plugin runs
/// or which language is the default.
static EVERY_SITE: tokio::sync::RwLock<()> = tokio::sync::RwLock::const_new(());

/// Run `test` with the languages and the plugin there.
fn translated<F: std::future::Future<Output = ()>>(test: F) {
    ready(async {
        common::hold_until_cleanup(EVERY_SITE.read().await);
        test.await;
    });
}

/// [`translated`] while no other test of this file runs.
fn translated_alone<F: std::future::Future<Output = ()>>(test: F) {
    ready(async {
        common::hold_until_cleanup(EVERY_SITE.write().await);
        test.await;
    });
}

fn ready<F: std::future::Future<Output = ()>>(test: F) {
    static READY: tokio::sync::OnceCell<()> = tokio::sync::OnceCell::const_new();
    common::ensure_translation_table(app());
    common::run_test(async {
        READY
            .get_or_init(|| async {
                app().ensure_plugin_enabled(PLUGIN).await;
                sqlx::query(
                    "INSERT INTO language (id, label, weight) VALUES ('it', 'Italian', 1), \
                                                                     ('fr', 'French', 2) \
                     ON CONFLICT DO NOTHING",
                )
                .execute(&app().db)
                .await
                .unwrap();
                app().state.reload_languages().await.unwrap();
            })
            .await;
        test.await;
    });
}

/// Somebody who reads the site without an account.
fn visitor() -> UserContext {
    let mut user = UserContext::anonymous();
    user.permissions.push("access content".to_string());
    user
}

fn reader(id: Uuid) -> UserContext {
    UserContext::authenticated(id, vec!["access content".to_string()])
}

/// The links of a tree, depth first, each as `depth title path`.
fn flat(tree: &[MenuTreeLink], depth: usize, into: &mut Vec<String>) {
    for link in tree {
        into.push(format!("{depth} {} {}", link.title, link.path));
        flat(&link.children, depth + 1, into);
    }
}

impl Site {
    async fn within<T>(&self, run: impl Future<Output = T>) -> T {
        tenant_scope::scope(scope_of(self.tenant), run).await
    }

    async fn menus(&self, viewer: &UserContext, language: &str) -> SiteMenus {
        self.within(trovato_kernel::menu::navigation::site_menus(
            &app().state,
            viewer,
            language,
            "/",
        ))
        .await
    }

    /// What `viewer` is drawn of `menu` in `language`.
    async fn drawn_for(&self, viewer: &UserContext, menu: &str, language: &str) -> Vec<String> {
        let menus = self.menus(viewer, language).await;
        let mut links = Vec::new();
        if let Some(tree) = menus.menus_by_name.get(menu) {
            flat(tree, 0, &mut links);
        }
        links
    }

    async fn drawn(&self, menu: &str, language: &str) -> Vec<String> {
        self.drawn_for(&visitor(), menu, language).await
    }

    /// Publish these words of `item`.
    async fn say(&self, item: Uuid, language: &str, title: &str) {
        self.say_as(item, language, title, true).await;
    }

    async fn say_as(&self, item: Uuid, language: &str, title: &str, published: bool) {
        self.tool(
            "item_translation_save",
            json!({ "id": item, "language": language, "title": title, "published": published }),
        )
        .await
        .unwrap_or_else(|e| panic!("say {title}: {e}"));
    }

    /// The versions of the words of `item`, the newest first.
    async fn versions(&self, item: Uuid, language: &str) -> Vec<(Uuid, String)> {
        sqlx::query_as(
            "SELECT r.id, r.title::text FROM item_revision r JOIN item i ON i.id = r.item_id \
             WHERE i.kind = 8 AND i.host_id = $1 AND i.language = $2 ORDER BY r.created DESC, r.id DESC",
        )
        .bind(item)
        .bind(language)
        .fetch_all(&app().db)
        .await
        .unwrap()
    }

    async fn change(&self, item: Uuid, changes: Value) {
        let changes: UpdateItem = serde_json::from_value(changes).unwrap();
        let admin = UserContext::administrator(self.owner, Vec::new());
        self.within(app().state.items().update(item, changes, &admin))
            .await
            .expect("change the item")
            .expect("the item is there");
    }

    /// The links of `menu`, gone.
    async fn empty(&self, menu: &str) {
        sqlx::query("DELETE FROM item WHERE kind = 7 AND tenant_id = $1 AND menu_name = $2")
            .bind(self.tenant)
            .bind(menu)
            .execute(&app().db)
            .await
            .unwrap();
        trovato_kernel::menu::invalidate_config_menus();
    }
}

fn languages_of(item: Uuid) -> String {
    format!("/admin/content/{item}/translate")
}

// ---------------------------------------------------------------------------
// What is drawn
// ---------------------------------------------------------------------------

/// The header and a tile of the docs menu show a link's own words on a page in its
/// language, three levels deep, and the original on a page in another.
#[test]
fn every_menu_shows_the_words_of_the_pages_language() {
    translated(async {
        let a = seed_site("bg15wdrawn").await;
        a.empty("main").await;
        let farm = a.link("main", "Farm", "/farm", None).await;
        let barn = a.link("main", "Barn", "/barn", Some(farm)).await;
        let loft = a.link("main", "Loft", "/loft", Some(barn)).await;
        a.menu("docs").await;
        let guide = a.link("docs", "Guide", "/guide", None).await;
        for (link, words) in [
            (farm, "Fattoria"),
            (barn, "Fienile"),
            (loft, "Soffitta"),
            (guide, "Guida"),
        ] {
            a.say(link, "it", words).await;
        }
        a.within(Tile::create(
            &app().db,
            CreateTile {
                machine_name: format!("bg15w_{}", suffix()),
                label: "Docs".to_string(),
                region: Some("sidebar".to_string()),
                tile_type: Some("menu".to_string()),
                config: Some(json!({ "menu_name": "docs", "display": "list" })),
                visibility: Some(json!({})),
                weight: Some(0),
                status: Some(1),
                plugin: None,
                stage_id: Some(LIVE_STAGE_ID),
            },
        ))
        .await
        .expect("place the tile");

        assert_eq!(
            a.drawn("main", "it").await,
            [
                "0 Fattoria /it/farm",
                "1 Fienile /it/barn",
                "2 Soffitta /it/loft"
            ]
        );
        assert_eq!(a.drawn("docs", "it").await, ["0 Guida /it/guide"]);
        let browser = Browser::anonymous(&a.host);
        let (english, italian) = (browser.page("/").await, browser.page("/it").await);
        for (original, words) in [
            ("Farm", "Fattoria"),
            ("Barn", "Fienile"),
            ("Guide", "Guida"),
        ] {
            let (original, words) = (format!(">{original}<"), format!(">{words}<"));
            assert!(italian.contains(&words), "{words}: {italian}");
            assert!(!italian.contains(&original), "{original}: {italian}");
            assert!(english.contains(&original), "{original}: {english}");
            assert!(!english.contains(&words), "{words}: {english}");
        }
    });
}

/// A link without words in a language shows the original there, whatever it has in
/// another.
#[test]
fn a_link_without_words_shows_the_original() {
    translated(async {
        let a = seed_site("bg15wnone").await;
        a.menu("farm").await;
        let barn = a.link("farm", "Barn", "/barn", None).await;
        a.link("farm", "Silo", "/silo", None).await;
        a.say(barn, "it", "Fienile").await;
        assert_eq!(
            a.drawn("farm", "it").await,
            ["0 Fienile /it/barn", "0 Silo /it/silo"]
        );
        assert_eq!(
            a.drawn("farm", "fr").await,
            ["0 Barn /fr/barn", "0 Silo /fr/silo"]
        );
        assert_eq!(
            a.drawn("farm", "en").await,
            ["0 Barn /barn", "0 Silo /silo"]
        );
    });
}

/// A label that is its page's title goes on showing the page's title in the language, by
/// whichever address it leads there, as on every site before links had words. The words of
/// the link itself win over it, and the address stays the page's.
#[test]
fn the_words_of_the_link_win_over_the_title_of_its_page() {
    translated(async {
        let a = seed_site("bg15wwins").await;
        a.menu("farm").await;
        let barn = a.page("Barn", "/barn", 1).await;
        a.page("Silo", "/silo", 1).await;
        let by_address = a.link("farm", "Barn", "/barn", None).await;
        a.link("farm", "Barn", &format!("/item/{barn}"), None).await;
        a.link("farm", "Our barn", "/barn#inside", None).await;
        let other = a.link("farm", "Silo", "/silo", None).await;
        a.say(barn, "it", "Fienile").await;
        // What a site draws that has never translated a link.
        assert_eq!(
            a.drawn("farm", "it").await,
            [
                "0 Fienile /it/barn".to_string(),
                format!("0 Fienile /it/item/{barn}"),
                "0 Our barn /it/barn#inside".to_string(),
                "0 Silo /silo".to_string(),
            ]
        );
        a.say(by_address, "it", "Il nostro fienile").await;
        a.say(other, "it", "Il silo").await;
        assert_eq!(
            a.drawn("farm", "it").await,
            [
                "0 Il nostro fienile /it/barn".to_string(),
                format!("0 Fienile /it/item/{barn}"),
                "0 Our barn /it/barn#inside".to_string(),
                // Its page is not translated, so the click opens the original.
                "0 Il silo /silo".to_string(),
            ]
        );
    });
}

/// A draft and words that were taken off the site are not drawn. Each change of the words
/// is drawn at once.
#[test]
fn a_draft_and_removed_words_are_not_drawn() {
    translated(async {
        let a = seed_site("bg15wdraft").await;
        a.menu("farm").await;
        let barn = a.link("farm", "Barn", "/barn", None).await;
        let title = async || a.drawn("farm", "it").await.remove(0);
        let named = |title: &str| format!("0 {title} /it/barn");
        assert_eq!(title().await, named("Barn"));
        a.say_as(barn, "it", "Bozza", false).await;
        assert_eq!(title().await, named("Barn"), "a draft");
        a.say(barn, "it", "Fienile").await;
        assert_eq!(title().await, named("Fienile"));
        let first = a.versions(barn, "it").await[0].0;
        a.say_as(barn, "it", "Altra bozza", false).await;
        assert_eq!(title().await, named("Fienile"), "a draft over them");
        a.say(barn, "it", "Granaio").await;
        assert_eq!(title().await, named("Granaio"));
        let words = json!({ "id": barn, "language": "it" });
        a.tool("item_translation_remove", words).await.unwrap();
        assert_eq!(title().await, named("Barn"), "taken off the site");
        let back = json!({ "id": barn, "language": "it", "revision_id": first });
        a.tool("item_translation_revert", back).await.unwrap();
        assert_eq!(title().await, named("Fienile"), "gone back to");
        let versions = a.versions(barn, "it").await;
        let gone = json!({
            "id": barn, "language": "it", "newest": versions[0].0, "versions": versions.len()
        });
        a.tool("item_translation_delete", gone).await.unwrap();
        assert_eq!(title().await, named("Barn"), "deleted for good");
    });
}

/// Where a link leads, its parent, its place, its menu and whether it is shown are the
/// original's in every language. The form names them, and a value sent for one is refused.
#[test]
fn what_is_no_word_is_the_same_in_every_language() {
    translated(async {
        let a = seed_site("bg15wsame").await;
        a.menu("farm").await;
        a.link_field("field_note", "Note", "text", false).await;
        let barn = a.link("farm", "Barn", "/barn", None).await;
        let silo = a.link("farm", "Silo", "/silo", None).await;
        let hens = a.link("farm", "Hens", "/hens", Some(silo)).await;
        // One weight, so that what sorts them is the title.
        for (link, words) in [(barn, "Zolla"), (silo, "Aia"), (hens, "Galline")] {
            a.say(link, "it", words).await;
        }
        assert_eq!(
            a.drawn("farm", "it").await,
            ["0 Zolla /it/barn", "0 Aia /it/silo", "1 Galline /it/hens"]
        );
        let hide = json!({ "id": silo, "hidden": true });
        a.tool("menu_link_update", hide).await.unwrap();
        for language in ["en", "it"] {
            assert_eq!(a.drawn("farm", language).await.len(), 1, "{language}");
        }

        let owner = a.owner().await;
        let at = format!("{}/it", languages_of(barn));
        let html = owner.page(&at).await;
        let form = form_in(&html, FORM).expect("the form");
        assert!(form.contains("name=\"field_note\""), "{form}");
        for shared in ["parent", "weight", "link", "menu_name", "hidden"] {
            assert!(
                !form.contains(&format!("name=\"{shared}\"")),
                "{shared}: {form}"
            );
        }
        for named in ["Menu", "Shown in the menu", "Weight"] {
            assert!(html.contains(named), "{named}: {html}");
        }
        let before = (stored(barn).await.fields, a.versions(barn, "it").await);
        for (name, value) in [
            ("parent", silo.to_string().as_str()),
            ("parent_id", &silo.to_string()),
            ("weight", "7"),
            ("link", "/elsewhere"),
            ("path", "/elsewhere"),
            ("menu_name", "main"),
            ("hidden", "1"),
        ] {
            let sent = [("title", "Fienile"), ("_published", "1"), (name, value)];
            let answer = owner.submit(&at, FORM, &sent).await;
            assert_ne!(answer.status, StatusCode::SEE_OTHER, "{name}");
            assert!(
                answer.body.contains("the same in every language"),
                "{name}: {}",
                answer.body
            );
        }
        let after = (stored(barn).await.fields, a.versions(barn, "it").await);
        assert_eq!(before, after, "nothing was saved");
        let sent = [
            ("title", "Fienile"),
            ("_published", "1"),
            ("field_note", "Nota"),
        ];
        saved(&owner.submit(&at, FORM, &sent).await);
        let note: Option<String> = sqlx::query_scalar(
            "SELECT fields->>'field_note' FROM item WHERE host_id = $1 AND kind = 8",
        )
        .bind(barn)
        .fetch_one(&app().db)
        .await
        .unwrap();
        assert_eq!(note.as_deref(), Some("Nota"));
    });
}

// ---------------------------------------------------------------------------
// Titles nobody may see
// ---------------------------------------------------------------------------

fn role(name: &str, scope: RoleScope, of: &[&str]) -> GroupRole {
    GroupRole {
        name: name.to_string(),
        label: name.to_string(),
        scope,
        site_roles: of.iter().map(|role| (*role).to_string()).collect(),
        admin: false,
        permissions: vec!["view group".to_string(), "view content".to_string()],
    }
}

/// A group of a type of its own, whose groups hold pages.
async fn group(a: &Site, visibility: GroupVisibility) -> (GroupType, Uuid) {
    let name = format!("bg15w_{}", suffix());
    let everybody = ["anonymous user", "authenticated user"];
    let mut kind = GroupType::new(&name, "Farmers", visibility);
    kind.content_types = vec![GroupContentType {
        item_type: "page".to_string(),
        cardinality: 1,
    }];
    kind.creator_membership = false;
    kind.roles = vec![
        role("visitor", RoleScope::Outsider, &everybody),
        role("member", RoleScope::Insider, &everybody[1..]),
    ];
    a.within(async {
        app()
            .state
            .content_types()
            .create(&name, "Farmers", None, json!({ "fields": [] }))
            .await
            .expect("a type of item");
        let groups = app().state.groups();
        groups.save_type(&kind).await.expect("a type of group");
        let admin = UserContext::administrator(a.owner, Vec::new());
        let made = groups.create_group(&name, "Farmers", 1, &admin).await;
        (kind, made.expect("a group").id)
    })
    .await
}

/// A menu gives nobody the title of a page they may not see: not of one that is not
/// published, nor of one in a private group, from the moment it is closed. They see the
/// text of the link. Who may see it goes on reading its title, without a statement.
#[test]
fn a_closed_page_gives_its_title_to_nobody() {
    translated(async {
        let a = seed_site("bg15wclosed").await;
        a.menu("farm").await;
        let mut pages = Vec::new();
        for (title, words) in [("Barn", "Fienile"), ("Silo", "Granaio"), ("Well", "Pozzo")] {
            let path = format!("/{}", title.to_lowercase());
            let page = a.page(title, &path, 1).await;
            a.link("farm", title, &path, None).await;
            a.say(page, "it", words).await;
            pages.push(page);
        }
        let (barn, silo, well) = (pages[0], pages[1], pages[2]);
        let (member, _) = a.member("hand", &[]).await;
        let admin = UserContext::administrator(a.owner, Vec::new());
        let titles = async |viewer: &UserContext| -> Vec<String> {
            let drawn = a.drawn_for(viewer, "farm", "it").await;
            let title = |link: String| link.split(' ').nth(1).unwrap().to_string();
            drawn.into_iter().map(title).collect()
        };
        let open = ["Fienile", "Granaio", "Pozzo"];
        for viewer in [&visitor(), &reader(member), &admin] {
            assert_eq!(titles(viewer).await, open);
        }

        a.change(barn, json!({ "status": 0 })).await;
        let (_, private) = group(&a, GroupVisibility::Private).await;
        let (mut kind, public) = group(&a, GroupVisibility::Public).await;
        // Of a type a group may hold, and in none.
        assert_eq!(titles(&visitor()).await, ["Barn", "Granaio", "Pozzo"]);
        let groups = app().state.groups();
        a.within(groups.add_content(private, silo)).await.unwrap();
        for viewer in [&visitor(), &reader(member)] {
            assert_eq!(titles(viewer).await, ["Barn", "Silo", "Pozzo"]);
        }
        // A group that is open to everybody closes nothing.
        a.within(groups.add_content(public, well)).await.unwrap();
        for viewer in [&visitor(), &reader(member)] {
            assert_eq!(titles(viewer).await, ["Barn", "Silo", "Pozzo"]);
        }
        assert_eq!(titles(&admin).await, open);
        // Neither the menus' other shapes nor a page of the site hold it.
        let menus = a.menus(&visitor(), "it").await;
        let all = serde_json::to_string(&menus).unwrap();
        assert!(
            !all.contains("Granaio") && !all.contains("Fienile"),
            "{all}"
        );

        // Warm, nobody costs a statement.
        for viewer in [&visitor(), &reader(member), &admin] {
            let mut fewest = usize::MAX;
            for _ in 0..12 {
                let (_, statements) = statements_of(a.menus(viewer, "it")).await;
                fewest = fewest.min(statements);
            }
            assert_eq!(fewest, 0);
        }

        // The type of the other group says another thing, and the page leaves its group.
        kind.visibility = GroupVisibility::Private;
        a.within(groups.save_type(&kind)).await.unwrap();
        assert_eq!(titles(&visitor()).await, ["Barn", "Silo", "Well"]);
        kind.visibility = GroupVisibility::Public;
        a.within(groups.save_type(&kind)).await.unwrap();
        a.within(groups.remove_content(private, silo))
            .await
            .unwrap();
        a.change(barn, json!({ "status": 1 })).await;
        assert_eq!(titles(&visitor()).await, open);
    });
}

/// What a link itself says is drawn for everybody, whatever becomes of its page.
#[test]
fn the_words_of_a_link_are_not_its_pages() {
    translated(async {
        let a = seed_site("bg15wown").await;
        a.menu("farm").await;
        let barn = a.page("Barn", "/barn", 0).await;
        let link = a.link("farm", "Barn", "/barn", None).await;
        a.say(barn, "it", "Fienile").await;
        assert_eq!(a.drawn("farm", "it").await, ["0 Barn /it/barn"]);
        a.say(link, "it", "Stalla").await;
        assert_eq!(a.drawn("farm", "it").await, ["0 Stalla /it/barn"]);
    });
}

/// What a link says on one site is on no page of another, and nobody there can translate
/// it.
#[test]
fn a_site_has_its_own_words() {
    translated(async {
        let (a, b) = (seed_site("bg15wa").await, seed_site("bg15wb").await);
        for site in [&a, &b] {
            site.menu("farm").await;
        }
        let (on_a, on_b) = (
            a.link("farm", "Barn", "/barn", None).await,
            b.link("farm", "Barn", "/barn", None).await,
        );
        a.say(on_a, "it", "Fienile").await;
        assert_eq!(a.drawn("farm", "it").await, ["0 Fienile /it/barn"]);
        assert_eq!(b.drawn("farm", "it").await, ["0 Barn /it/barn"]);
        b.say(on_b, "it", "Granaio").await;
        assert_eq!(a.drawn("farm", "it").await, ["0 Fienile /it/barn"]);
        assert_eq!(b.drawn("farm", "it").await, ["0 Granaio /it/barn"]);

        let theirs = json!({ "id": on_a, "language": "it", "title": "Loro", "published": true });
        let refused = b.tool("item_translation_save", theirs).await;
        assert!(
            matches!(refused, Err(ToolError::NotFound { .. })),
            "{refused:?}"
        );
        let owner = b.owner().await;
        for path in [languages_of(on_a), format!("{}/it", languages_of(on_a))] {
            let answer = owner.get(&path).await;
            assert_ne!(answer.status, StatusCode::OK, "{path}");
            assert!(!answer.body.contains("Fienile"), "{path}");
        }
        assert_eq!(a.drawn("farm", "it").await, ["0 Fienile /it/barn"]);
    });
}

// ---------------------------------------------------------------------------
// The ways in
// ---------------------------------------------------------------------------

/// The form of a link has a tab and its row an action that lead to its words, named by the
/// link, for who may use them. The screen leads back to the form.
#[test]
fn the_screens_of_a_link_lead_to_its_words() {
    translated(async {
        let a = seed_site("bg15wways").await;
        a.menu("farm").await;
        let barn = a.link("farm", "Barn", "/barn", None).await;
        let owned = a.link("farm", "Shop", "/shop", None).await;
        sqlx::query(
            "UPDATE item SET fields = fields || '{\"_plugin\": \"trovato_shop\"}' WHERE id = $1",
        )
        .bind(owned)
        .execute(&app().db)
        .await
        .unwrap();
        app().state.items().invalidate(owned);
        let (menu, edit) = (format!("{MENUS}/farm"), format!("{MENUS}/farm/{barn}/edit"));
        let keeper = ["administer site menus"];
        let (_, keeper) = a.member("keeper", &keeper).await;
        let owner = a.owner().await;
        for browser in [&owner, &keeper] {
            let list = browser.page(&menu).await;
            for link in [barn, owned] {
                let action = format!(
                    "<a id=\"act-translate-{link}\" aria-labelledby=\"act-translate-{link} \
                     row-{link}\" href=\"{}\">",
                    languages_of(link)
                );
                assert!(list.contains(&action), "{action}: {list}");
            }
            let form = browser.page(&edit).await;
            let to = format!("href=\"{}\"", languages_of(barn));
            let at = form.find(&to).unwrap_or_else(|| panic!("no tab: {form}"));
            let tab = &form[form[..at].rfind('<').unwrap()..];
            let tab = &tab[..tab.find("</a>").unwrap()];
            assert!(tab.contains("Translate") && tab.contains("Barn"), "{tab}");
        }
        let add = owner.page(&format!("{menu}/add")).await;
        assert!(!add.contains("/translate\""), "{add}");

        // Back to where the link is edited, or listed when a plugin has it.
        for path in [languages_of(barn), format!("{}/it", languages_of(barn))] {
            let html = owner.page(&path).await;
            assert!(html.contains(&format!("href=\"{edit}\"")), "{path}: {html}");
        }
        let html = owner.page(&languages_of(owned)).await;
        assert!(html.contains(&format!("href=\"{menu}\"")), "{html}");
        assert!(!html.contains(&format!("{owned}/edit")), "{html}");

        // Content rights open neither page, and no words of a link.
        let (id, translator) = a
            .member(
                "translator",
                &[
                    "translate content",
                    "edit any content",
                    "access administration pages",
                ],
            )
            .await;
        for path in [&menu, &edit, &languages_of(barn)] {
            assert_ne!(translator.get(path).await.status, StatusCode::OK, "{path}");
        }
        let words = json!({ "id": barn, "language": "it", "title": "Loro" });
        call(a.tenant, id, "item_translation_save", words)
            .await
            .expect_err("no right of a link");

        // Saved on the screen.
        let at = format!("{}/it", languages_of(barn));
        let sent = [("title", "Fienile"), ("_published", "1")];
        saved(&keeper.submit(&at, FORM, &sent).await);
        assert_eq!(a.drawn("farm", "it").await[0], "0 Fienile /it/barn");
    });
}

/// A type of link that is set to a workflow has none, for the form as for the write: what
/// is saved is published by the box.
#[test]
fn a_workflow_is_not_asked_of_the_words_of_a_link() {
    translated(async {
        let a = seed_site("bg15wflow").await;
        a.menu("farm").await;
        let barn = a.link("farm", "Barn", "/barn", None).await;
        // On the site's own copy of the type.
        a.link_field("field_note", "Note", "text", false).await;
        let set = sqlx::query(
            "UPDATE site_item_type SET settings = settings || '{\"moderation\": true}' \
             WHERE type = 'menu_link' AND tenant_id = $1",
        )
        .bind(a.tenant)
        .execute(&app().db)
        .await
        .unwrap();
        assert_eq!(set.rows_affected(), 1);
        app().state.content_types().reload_from_db().await.unwrap();
        let owner = a.owner().await;
        let at = format!("{}/it", languages_of(barn));
        let html = owner.page(&at).await;
        assert!(html.contains("name=\"_published\""), "{html}");
        let sent = [("title", "Fienile"), ("_published", "1")];
        saved(&owner.submit(&at, FORM, &sent).await);
        assert_eq!(a.drawn("farm", "it").await, ["0 Fienile /it/barn"]);
        assert!(owner.page(&languages_of(barn)).await.contains("Fienile"));
    });
}

// ---------------------------------------------------------------------------
// The original
// ---------------------------------------------------------------------------

/// Saving a link, hiding it or deleting the one above changes
/// none of its words. They go with the link.
#[test]
fn the_words_stay_with_their_link() {
    translated(async {
        let a = seed_site("bg15wstay").await;
        a.menu("farm").await;
        let farm = a.link("farm", "Farm", "/farm", None).await;
        let barn = a.link("farm", "Barn", "/barn", Some(farm)).await;
        a.say(barn, "it", "Fienile").await;
        let before = a.versions(barn, "it").await;
        let save = async |changes: Value| {
            let mut input = json!({ "id": barn });
            input
                .as_object_mut()
                .unwrap()
                .extend(changes.as_object().unwrap().clone());
            a.tool("menu_link_update", input)
                .await
                .expect("save the link");
        };
        save(json!({ "title": "Old barn", "weight": 3 })).await;
        assert_eq!(a.drawn("farm", "it").await[1], "1 Fienile /it/barn");
        a.tool("menu_link_delete", json!({ "id": farm }))
            .await
            .unwrap();
        assert_eq!(a.drawn("farm", "it").await, ["0 Fienile /it/barn"]);
        save(json!({ "hidden": true })).await;
        assert!(a.drawn("farm", "it").await.is_empty());
        save(json!({ "hidden": false })).await;
        assert_eq!(a.drawn("farm", "it").await, ["0 Fienile /it/barn"]);
        assert_eq!(a.versions(barn, "it").await, before);
        a.tool("menu_link_delete", json!({ "id": barn }))
            .await
            .unwrap();
        assert!(a.versions(barn, "it").await.is_empty());
    });
}

/// A title with a character the database cannot hold is refused with words, on the form of
/// the link, by its tools, and where it is translated.
#[test]
fn a_title_that_cannot_be_stored_is_refused() {
    translated(async {
        let a = seed_site("bg15wnul").await;
        a.menu("farm").await;
        let barn = a.link("farm", "Barn", "/barn", None).await;
        let invalid = |result: Result<Value, ToolError>| {
            let error = result.expect_err("it cannot be stored");
            assert!(matches!(error, ToolError::InvalidInput { .. }), "{error:?}");
            assert!(
                format!("{error:?}").contains("cannot be stored"),
                "{error:?}"
            );
        };
        let new = json!({ "menu_name": "farm", "title": "Si\0lo", "path": "/silo" });
        invalid(a.tool("menu_link_create", new).await);
        let change = json!({ "id": barn, "title": "Ba\0rn" });
        invalid(a.tool("menu_link_update", change).await);
        let words = json!({ "id": barn, "language": "it", "title": "Fie\0nile" });
        invalid(a.tool("item_translation_save", words).await);
        let words = json!({
            "id": barn, "language": "it", "title": "Fienile", "fields": { "description": "\0" }
        });
        invalid(a.tool("item_translation_save", words).await);

        let owner = a.owner().await;
        let form = format!("{MENUS}/farm/{barn}/edit");
        let answer = owner.submit(&form, LINK_FORM, &[("title", "Ba\0rn"), ("path", "/barn")]);
        assert!(answer.await.body.contains(NUL));
        let form = format!("{}/it", languages_of(barn));
        let answer = owner.submit(&form, FORM, &[("title", "Fie\0nile")]).await;
        assert!(answer.body.contains(NUL), "{}", answer.body);
        assert_eq!(stored(barn).await.title, "Barn");
        assert!(a.versions(barn, "it").await.is_empty());
    });
}

// ---------------------------------------------------------------------------
// Files, and other servers
// ---------------------------------------------------------------------------

type Files = BTreeMap<String, String>;

/// The files of the site's menus and of what is translated.
async fn exported(a: &Site) -> Files {
    let storage = DirectConfigStorage::new(app().db.clone());
    let dir = tempfile::tempdir().expect("a directory");
    a.within(config_yaml::export_config(
        &storage,
        &app().db,
        dir.path(),
        false,
    ))
    .await
    .expect("export the site");
    let named = |name: &str| name.starts_with("menu") || name.starts_with("item_translation");
    std::fs::read_dir(dir.path())
        .expect("read the set")
        .map(|entry| entry.expect("a file").path())
        .filter(|path| named(&path.file_name().unwrap().to_string_lossy()))
        .map(|path| {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            (name, std::fs::read_to_string(&path).expect("a file"))
        })
        .collect()
}

async fn import(a: &Site, files: &Files) {
    let storage = DirectConfigStorage::new(app().db.clone());
    let dir = tempfile::tempdir().expect("a directory");
    for (name, content) in files {
        std::fs::write(dir.path().join(name), content).expect("write a file");
    }
    a.within(config_yaml::import_config(
        &storage,
        &app().db,
        dir.path(),
        false,
    ))
    .await
    .unwrap_or_else(|e| panic!("import {files:?}: {e:#}"));
}

/// The files of a site's links and of their words make both on a site that has neither, and
/// make them once.
#[test]
fn the_words_travel_with_the_links() {
    translated(async {
        let (a, b) = (seed_site("bg15wout").await, seed_site("bg15win").await);
        a.menu("farm").await;
        let barn = a.link("farm", "Barn", "/barn", None).await;
        a.link("farm", "Silo", "/silo", None).await;
        a.say(barn, "it", "Fienile").await;
        let files = exported(&a).await;
        let holding = |word: &str| -> Vec<&String> {
            let with = files.iter().filter(|(_, text)| text.contains(word));
            with.map(|(name, _)| name).collect()
        };
        assert_eq!(holding("Fienile").len(), 1);
        assert!(holding("Fienile")[0].starts_with("item_translation"));

        let said = async |site: &Site| -> Vec<(String, String)> {
            sqlx::query_as(
                "SELECT l.title::text, t.title::text FROM item t JOIN item l ON l.id = t.host_id \
                 WHERE t.kind = 8 AND l.kind = 7 AND l.tenant_id = $1 AND t.tenant_id = $1",
            )
            .bind(site.tenant)
            .fetch_all(&app().db)
            .await
            .unwrap()
        };
        let words = [("Barn".to_string(), "Fienile".to_string())];
        // Ids another site has are given anew.
        for _ in 0..2 {
            import(&b, &files).await;
            assert_eq!(said(&b).await, words);
            assert_eq!(said(&a).await, words);
        }
        // And into the site they came from, without them.
        a.tool("menu_link_delete", json!({ "id": barn }))
            .await
            .unwrap();
        assert!(said(&a).await.is_empty());
        import(&a, &files).await;
        assert_eq!(said(&a).await, words);
    });
}

/// How often the menus of every server were told to go.
async fn told() -> i64 {
    use trovato_kernel::cache::generation::{self, CacheKind};
    assert!(generation::settled(std::time::Duration::from_secs(10)).await);
    generation::current(app().state.redis(), CacheKind::Menus)
        .await
        .expect("read the count")
}

/// Every way to change the words of a link, or who may see the title of its page, tells
/// the other servers to read their menus again.
#[test]
fn every_change_of_the_words_reaches_every_server() {
    translated(async {
        let a = seed_site("bg15wtold").await;
        a.menu("farm").await;
        let barn = a.link("farm", "Barn", "/barn", None).await;
        let page = a.page("Silo", "/silo", 1).await;
        let (_, private) = group(&a, GroupVisibility::Private).await;
        let admin = UserContext::administrator(a.owner, Vec::new());
        let items = app().state.items();
        let groups = app().state.groups();
        let nothing = json!({});
        let tells = async |door: &str, change: std::pin::Pin<Box<dyn Future<Output = ()> + '_>>| {
            let before = told().await;
            change.await;
            assert!(told().await > before, "{door} told nobody");
        };
        tells("a save", Box::pin(a.say(barn, "it", "Fienile"))).await;
        tells(
            "a plugin's save",
            Box::pin(async {
                let save = items.translate(barn, "it", "Granaio", &nothing, &admin);
                a.within(save).await.unwrap();
            }),
        )
        .await;
        let files = exported(&a).await;
        let changed: Files = files
            .into_iter()
            .filter(|(name, _)| name.starts_with("item_translation"))
            .map(|(name, text)| (name, text.replace("Granaio", "Stalla")))
            .collect();
        tells("an import", Box::pin(import(&a, &changed))).await;
        assert_eq!(a.drawn("farm", "it").await, ["0 Stalla /it/barn"]);
        tells(
            "a group",
            Box::pin(async {
                a.within(groups.add_content(private, page)).await.unwrap();
            }),
        )
        .await;
        let words = json!({ "id": barn, "language": "it" });
        tells(
            "a removal",
            Box::pin(async {
                a.tool("item_translation_remove", words).await.unwrap();
            }),
        )
        .await;
    });
}

/// Make `language` the default, as the language screen does.
async fn make_default(language: &str) {
    let db = &app().db;
    for sql in [
        "UPDATE language SET is_default = FALSE WHERE id <> $1",
        "UPDATE language SET is_default = TRUE WHERE id = $1",
    ] {
        sqlx::query(sql).bind(language).execute(db).await.unwrap();
    }
    app().state.reload_languages().await.unwrap();
    trovato_kernel::menu::invalidate_config_menus();
}

/// When another language becomes the default, the links written before show their words in
/// it, and those written since the text they were written with. A label without words of its
/// own shows its text in the default language, whatever its page is called there.
#[test]
fn the_default_language_shows_the_words_of_the_links() {
    translated_alone(async {
        common::defer_cleanup(|| make_default("en"));
        let a = seed_site("bg15wdefault").await;
        a.menu("farm").await;
        let barn = a.link("farm", "Barn", "/barn", None).await;
        let page = a.page("Hay", "/hay", 1).await;
        a.say(page, "it", "Fieno").await;
        a.link("farm", "Hay", "/hay", None).await;
        let shed = a.link("farm", "Shed", "/shed", None).await;
        a.say(barn, "it", "Fienile").await;
        a.say_as(shed, "it", "Bozza", false).await;
        assert_eq!(
            a.drawn("farm", "en").await,
            ["0 Barn /barn", "0 Hay /hay", "0 Shed /shed"]
        );

        make_default("it").await;
        let mill = a.link("farm", "Mulino", "/mulino", None).await;
        assert_eq!(
            a.drawn("farm", "it").await,
            [
                "0 Fienile /barn",
                "0 Hay /hay",
                "0 Mulino /mulino",
                "0 Shed /shed"
            ]
        );
        a.say(mill, "en", "Mill").await;
        assert_eq!(
            a.drawn("farm", "en").await,
            [
                "0 Barn /en/barn",
                "0 Hay /hay",
                "0 Mill /en/mulino",
                "0 Shed /en/shed"
            ]
        );
        assert_eq!(
            a.drawn("farm", "it").await,
            [
                "0 Fienile /barn",
                "0 Hay /hay",
                "0 Mulino /mulino",
                "0 Shed /shed"
            ]
        );
    });
}

/// A site that switches the plugin off is drawn the original links at once, and its words
/// again when it switches it on: on the server it did so on, and on every other.
#[test]
fn switching_the_plugin_is_drawn_at_once() {
    use trovato_kernel::cache::generation::{self, CacheKind};
    translated_alone(async {
        let db = app().db.clone();
        common::defer_cleanup(move || async move {
            site_plugins::set_policy(&db, PLUGIN, SitePolicy::Required)
                .await
                .expect("put the policy back");
        });
        let db = &app().db;
        let a = seed_site("bg15wswitch").await;
        a.menu("farm").await;
        let barn = a.link("farm", "Barn", "/barn", None).await;
        let page = a.page("Silo", "/silo", 1).await;
        a.link("farm", "Silo", "/silo", None).await;
        a.say(barn, "it", "Fienile").await;
        a.say(page, "it", "Granaio").await;
        let with = ["0 Fienile /it/barn", "0 Granaio /it/silo"];
        let without = ["0 Barn /it/barn", "0 Silo /silo"];
        assert_eq!(a.drawn("farm", "it").await, with);

        // The policy alone takes it from a site that has not chosen it.
        site_plugins::set_policy(db, PLUGIN, SitePolicy::SiteChoice)
            .await
            .unwrap();
        assert_eq!(a.drawn("farm", "it").await, without, "offered");
        for (on, drawn) in [(true, with), (false, without)] {
            site_plugins::set_for_site(db, &a.machine, PLUGIN, on)
                .await
                .unwrap();
            assert_eq!(a.drawn("farm", "it").await, drawn, "switched here: {on}");
        }
        // Another server stored the switch, and this one is told.
        for (on, drawn) in [(true, with), (false, without)] {
            sqlx::query(
                "UPDATE plugin_tenant SET enabled = $1 WHERE plugin = $2 AND tenant_id = $3",
            )
            .bind(on)
            .bind(PLUGIN)
            .bind(a.tenant)
            .execute(db)
            .await
            .unwrap();
            generation::clear_then_bump(&[CacheKind::SitePlugins]).await;
            assert_eq!(a.drawn("farm", "it").await, drawn, "switched there: {on}");
        }
    });
}

/// An erased account leaves the words it wrote, and they go on being drawn.
#[test]
fn an_erased_translator_leaves_the_words() {
    translated(async {
        let a = seed_site("bg15werased").await;
        a.menu("farm").await;
        let barn = a.link("farm", "Barn", "/barn", None).await;
        let keeper = ["administer site menus"];
        let (id, _) = a.member("keeper", &keeper).await;
        let words = json!({ "id": barn, "language": "it", "title": "Fienile", "published": true });
        call(a.tenant, id, "item_translation_save", words)
            .await
            .expect("translate the link");
        assert_eq!(a.drawn("farm", "it").await, ["0 Fienile /it/barn"]);
        a.within(trovato_kernel::models::User::delete(&app().db, id))
            .await
            .expect("erase the account");
        trovato_kernel::menu::clear_local_config_menus();
        assert_eq!(a.drawn("farm", "it").await, ["0 Fienile /it/barn"]);
        let named: i64 =
            sqlx::query_scalar("SELECT count(*) FROM item WHERE host_id = $1 AND author_id = $2")
                .bind(barn)
                .bind(id)
                .fetch_one(&app().db)
                .await
                .unwrap();
        assert_eq!(named, 0);
    });
}
