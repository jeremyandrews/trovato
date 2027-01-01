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

use menu_sites::*;
use serde_json::{Value, json};
use trovato_kernel::config_storage::DirectConfigStorage;
use trovato_kernel::config_storage::yaml as config_yaml;
use trovato_kernel::group::{GroupContentType, GroupRole, GroupType, GroupVisibility, RoleScope};
use trovato_kernel::menu::{MenuTreeLink, SiteMenus};
use trovato_kernel::models::UpdateItem;
use trovato_kernel::tap::UserContext;
use trovato_kernel::tenant_scope;
use trovato_kernel::tools::ToolError;
use uuid::Uuid;

const PLUGIN: &str = "trovato_content_translation";
const FORM: &str = "content_translation_form";
/// What a title that the database cannot hold is refused with.
const NUL: &str = "This holds a character that cannot be stored. Type it again.";

/// Run `test` with the languages and the plugin there.
fn translated<F: std::future::Future<Output = ()>>(test: F) {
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
}

fn languages_of(item: Uuid) -> String {
    format!("/admin/content/{item}/translate")
}

// ---------------------------------------------------------------------------
// What is drawn
// ---------------------------------------------------------------------------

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

// ---------------------------------------------------------------------------
// The ways in
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// The original
// ---------------------------------------------------------------------------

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
