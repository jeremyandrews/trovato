// Test code: an unwrap or expect that fails is the failure report.
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Which page a menu link leads to (BG15 part 20).
//!
//! A link written as an address leads where that address leads, whoever has it
//! now, as it did when a link was no more than its path. Only when its address
//! leads nowhere does it follow the page it led to last. Each writer of an
//! address keeps `target_item` and the link's reference so, in its own
//! transaction, and every delete of a page takes the links that lead to it and
//! no other.
//!
//! And every writer that holds a page and changes its links locks their menus
//! before the page: a save of a link holds its menu and then takes a share of its
//! page's row, so the other order would end one of the two in a deadlock.
//!
//! Every test makes a site of its own on the `host` mode app.
//!
//! Requires Postgres and Redis.

mod common;

use std::sync::Arc;

use common::own_site::{OwnSite, host_app, own_site};
use common::{defer_cleanup, run_test};
use serde_json::{Value, json};
use trovato_kernel::models::menu_link::{CreateMenuLink, MenuLink};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::url_alias::{CreateUrlAlias, UpdateUrlAlias, UrlAlias};
use trovato_kernel::models::{Item, UpdateItem};
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

/// A site of the test's own and its owner, who writes its pages.
struct Site {
    own: OwnSite,
    owner: Uuid,
}

async fn site(label: &str) -> Arc<Site> {
    let own = own_site(label).await;
    let owner = sqlx::query_scalar("SELECT id FROM users WHERE tenant_id = $1 AND name = 'owner'")
        .bind(own.tenant)
        .fetch_one(&host_app().db)
        .await
        .expect("the site's owner");
    Arc::new(Site { own, owner })
}

impl Site {
    /// A page of the site by `author` on `stage`.
    async fn page_by(&self, author: Uuid, stage: Uuid) -> Uuid {
        let id = Uuid::now_v7();
        sqlx::query(
            "WITH made AS (INSERT INTO item (id, type, title, author_id, status, created, changed, \
                 fields, stage_id, language, item_group_id, tenant_id) \
                 VALUES ($1, 'page', 'A page', $2, 1, 0, 0, '{}', $3, 'en', $1, $4) RETURNING id) \
             SELECT id FROM made",
        )
        .bind(id)
        .bind(author)
        .bind(stage)
        .bind(self.own.tenant)
        .execute(&host_app().db)
        .await
        .expect("store a page");
        let revision = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, \
             tenant_id) VALUES ($1, $2, $3, 'A page', 1, '{}', 0, $4)",
        )
        .bind(revision)
        .bind(id)
        .bind(author)
        .bind(self.own.tenant)
        .execute(&host_app().db)
        .await
        .expect("store the page's revision");
        sqlx::query("UPDATE item SET current_revision_id = $2 WHERE id = $1")
            .bind(id)
            .bind(revision)
            .execute(&host_app().db)
            .await
            .expect("point the page at its revision");
        id
    }

    /// A Live page of the site with the address `alias`.
    async fn page(&self, alias: &str) -> Uuid {
        let id = self.page_by(self.owner, LIVE_STAGE_ID).await;
        self.alias(id, alias, "en", LIVE_STAGE_ID).await;
        id
    }

    async fn alias(&self, item: Uuid, alias: &str, language: &str, stage: Uuid) -> Uuid {
        self.alias_of(&format!("/item/{item}"), alias, language, stage)
            .await
    }

    async fn alias_of(&self, source: &str, alias: &str, language: &str, stage: Uuid) -> Uuid {
        self.own
            .within(UrlAlias::create(
                &host_app().db,
                CreateUrlAlias {
                    source: source.to_string(),
                    alias: alias.to_string(),
                    language: Some(language.to_string()),
                    stage_id: Some(stage),
                },
            ))
            .await
            .expect("store an address")
            .id
    }

    /// Change the address `id` through the model.
    async fn rename(&self, id: Uuid, alias: &str) {
        self.own
            .within(UrlAlias::update(
                &host_app().db,
                id,
                UpdateUrlAlias {
                    source: None,
                    alias: Some(alias.to_string()),
                    language: None,
                    stage_id: None,
                },
            ))
            .await
            .expect("change an address")
            .expect("the address is there");
    }

    /// Take the address `alias` from the page `from` and give it to `to`.
    async fn hand(&self, alias: &str, from: Uuid, to: Uuid) {
        self.drop_alias(self.alias_id(from).await).await;
        self.alias(to, alias, "en", LIVE_STAGE_ID).await;
    }

    async fn drop_alias(&self, id: Uuid) {
        self.own
            .within(UrlAlias::delete(&host_app().db, id))
            .await
            .expect("take an address away");
    }

    /// The Live address row of `item`.
    async fn alias_id(&self, item: Uuid) -> Uuid {
        sqlx::query_scalar("SELECT id FROM url_alias WHERE item_id = $1")
            .bind(item)
            .fetch_one(&host_app().db)
            .await
            .expect("the page's one address")
    }

    /// A link of the menu `side` written `path`.
    async fn link(&self, path: &str, stage: Uuid) -> Uuid {
        self.own
            .within(MenuLink::create(
                &host_app().db,
                CreateMenuLink {
                    menu_name: Some("side".to_string()),
                    path: path.to_string(),
                    title: "A link".to_string(),
                    parent_id: None,
                    weight: None,
                    hidden: None,
                    plugin: None,
                    stage_id: Some(stage),
                },
            ))
            .await
            .expect("store a link")
            .id
    }

    async fn delete(&self, item: Uuid) {
        assert!(
            self.own
                .within(Item::delete(&host_app().db, item))
                .await
                .expect("delete a page")
        );
    }

    /// The link `id` leads to `page` (`None`: to no page) and is drawn `path`, and
    /// the item it is, its current revision and its reference say so together.
    async fn leads(&self, id: Uuid, page: Option<Uuid>, path: &str) {
        let link = self
            .own
            .within(MenuLink::find_by_id(&host_app().db, id))
            .await
            .expect("read a link")
            .expect("the link is there");
        assert_eq!(link.path, path, "how it is drawn");
        let (fields, revision): (Value, Value) = sqlx::query_as(
            "SELECT i.fields, r.fields FROM item i JOIN item_revision r \
             ON r.id = i.current_revision_id WHERE i.id = $1",
        )
        .bind(id)
        .fetch_one(&host_app().db)
        .await
        .expect("the link's item and its revision");
        assert_eq!(fields, revision, "the change is a revision");
        assert_eq!(
            fields["link"].get("target_item").cloned(),
            page.map(|page| json!(page)),
            "the page it leads to: {fields}"
        );
        let named: Vec<Uuid> = sqlx::query_scalar(
            "SELECT target_id FROM item_reference WHERE source_id = $1 AND field = 'link'",
        )
        .bind(id)
        .fetch_all(&host_app().db)
        .await
        .expect("the link's reference");
        assert_eq!(named, page.into_iter().collect::<Vec<_>>(), "its reference");
    }
}

async fn is_there(id: Uuid) -> bool {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM item WHERE id = $1)")
        .bind(id)
        .fetch_one(&host_app().db)
        .await
        .expect("look for an item")
}

/// A stage of the test's own, emptied and removed when it ends.
async fn stage(label: &str) -> Uuid {
    let id = common::create_test_stage(host_app(), label).await;
    let pool = host_app().db.clone();
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM stage_deletion WHERE stage_id = $1",
            "DELETE FROM url_alias WHERE stage_id = $1",
            "DELETE FROM item WHERE stage_id = $1",
            "DELETE FROM stage_publish WHERE stage_id = $1",
            "DELETE FROM category_tag WHERE id = $1 AND category_id = 'stages'",
        ] {
            sqlx::query(sql)
                .bind(id)
                .execute(&pool)
                .await
                .expect("remove what the test's stage holds");
        }
    });
    id
}

/// Publish a stage that deletes the Live row `id` of `entity`.
async fn publish_deletion(label: &str, entity: &str, id: Uuid) -> Uuid {
    let stage = stage(label).await;
    sqlx::query(
        "INSERT INTO stage_deletion (stage_id, entity_type, entity_id, deleted_at) \
         VALUES ($1, $2, $3, $4)",
    )
    .bind(stage)
    .bind(entity)
    .bind(id.to_string())
    .bind(chrono::Utc::now().timestamp())
    .execute(&host_app().db)
    .await
    .expect("record a deletion");
    let result = host_app()
        .state
        .stage()
        .publish(stage)
        .await
        .expect("publish the stage");
    assert!(result.success, "{result:?}");
    stage
}

// =============================================================================
// The address decides
// =============================================================================

/// Page A gives `/about` up and page B takes it: the link written `/about` leads
/// to B. Deleting A leaves it, and deleting B takes it.
#[test]
fn an_address_handed_to_another_page_takes_the_link_with_it() {
    run_test(async {
        let site = site("bg15u-handed").await;
        let a = site.page("/about").await;
        let link = site.link("/about", LIVE_STAGE_ID).await;
        site.leads(link, Some(a), "/about").await;

        // A moves away: nobody has the address, so the link follows A.
        site.rename(site.alias_id(a).await, "/about-us").await;
        site.leads(link, Some(a), "/about-us").await;
        // B takes the address.
        let b = site.page("/about").await;
        site.leads(link, Some(b), "/about").await;
        site.delete(a).await;
        site.leads(link, Some(b), "/about").await;

        // The page it led to last is B now, not A: it follows B.
        site.rename(site.alias_id(b).await, "/b").await;
        site.leads(link, Some(b), "/b").await;
        site.delete(b).await;
        assert!(!is_there(link).await, "the link went with its page");
    });
}

/// An address that changes hands in one transaction, written past the models as a
/// plugin's own SQL is.
#[test]
fn an_address_that_changes_hands_in_sql_takes_the_link_with_it() {
    run_test(async {
        let site = site("bg15u-row").await;
        let a = site.page("/about").await;
        let b = site.page("/b").await;
        let link = site.link("/about", LIVE_STAGE_ID).await;
        let mut tx = host_app().db.begin().await.unwrap();
        sqlx::query("DELETE FROM url_alias WHERE item_id = $1")
            .bind(a)
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO url_alias (source, alias, created, tenant_id) VALUES ($1, '/about', 0, $2)",
        )
        .bind(format!("/item/{b}"))
        .bind(site.own.tenant)
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        site.leads(link, Some(b), "/about").await;
    });
}

/// A link written before its page has the address leads to the page once it does,
/// and to nothing of the kernel's when something that is no page has it.
#[test]
fn an_address_that_comes_to_lead_somewhere_takes_the_link_there() {
    run_test(async {
        let site = site("bg15u-later").await;
        let link = site.link("/later", LIVE_STAGE_ID).await;
        site.leads(link, None, "/later").await;
        let page = site.page("/later").await;
        site.leads(link, Some(page), "/later").await;

        // The page gives it up, and a listing gets it: the link leads there, and
        // the page's delete is nothing to it.
        site.drop_alias(site.alias_id(page).await).await;
        site.leads(link, Some(page), &format!("/item/{page}")).await;
        site.alias_of("/user/login", "/later", "en", LIVE_STAGE_ID)
            .await;
        site.leads(link, None, "/later").await;
        site.delete(page).await;
        site.leads(link, None, "/later").await;
    });
}

/// Another site's address of the same words changes nothing here, and neither
/// does one on a stage.
#[test]
fn an_address_of_another_site_or_a_stage_moves_no_link() {
    run_test(async {
        let site_a = site("bg15u-own-a").await;
        let site_b = site("bg15u-own-b").await;
        let stage = stage("bg15uo").await;
        let link = site_a.link("/shared-words", LIVE_STAGE_ID).await;
        site_b.page("/shared-words").await;
        site_a.leads(link, None, "/shared-words").await;
        let page = site_a.page_by(site_a.owner, LIVE_STAGE_ID).await;
        site_a.alias(page, "/shared-words", "en", stage).await;
        site_a.leads(link, None, "/shared-words").await;
    });
}

/// Two pages share an address in two languages: the link leads to the page the
/// address leads to, the default language's. Deleting the other one, or
/// publishing its deletion, leaves the link; the address goes to the other one
/// when the first gives it up.
#[test]
fn a_shared_address_leads_to_one_page_and_only_its_delete_takes_the_link() {
    run_test(async {
        let site = site("bg15u-shared").await;
        // The Italian page is the newer one and was there first.
        let italian = site.page_by(site.owner, LIVE_STAGE_ID).await;
        let english = site.page_by(site.owner, LIVE_STAGE_ID).await;
        site.alias(italian, "/shared", "it", LIVE_STAGE_ID).await;
        let link = site.link("/shared", LIVE_STAGE_ID).await;
        site.leads(link, Some(italian), "/shared").await;
        let row = site.alias(english, "/shared", "en", LIVE_STAGE_ID).await;
        site.leads(link, Some(english), "/shared").await;

        let other = site.page_by(site.owner, LIVE_STAGE_ID).await;
        site.alias(other, "/shared", "he", LIVE_STAGE_ID).await;
        site.leads(link, Some(english), "/shared").await;
        site.delete(other).await;
        site.leads(link, Some(english), "/shared").await;

        let published = site.page_by(site.owner, LIVE_STAGE_ID).await;
        site.alias(published, "/shared", "he", LIVE_STAGE_ID).await;
        publish_deletion("bg15upd", "item", published).await;
        assert!(!is_there(published).await, "the publish deleted the page");
        assert!(is_there(link).await, "the link leads to another page");
        site.leads(link, Some(english), "/shared").await;

        site.drop_alias(row).await;
        site.leads(link, Some(italian), "/shared").await;
        publish_deletion("bg15upi", "item", italian).await;
        assert!(!is_there(link).await, "the link went with its page");
    });
}

/// Which page a shared address leads to is the default language's say.
#[test]
fn another_default_language_leads_a_shared_address_elsewhere() {
    run_test(async {
        let site = site("bg15u-default").await;
        let english = site.page("/shared").await;
        let italian = site.page_by(site.owner, LIVE_STAGE_ID).await;
        site.alias(italian, "/shared", "it", LIVE_STAGE_ID).await;
        let link = site.link("/shared", LIVE_STAGE_ID).await;
        site.leads(link, Some(english), "/shared").await;

        // The default is every test's: changed in a transaction that never
        // commits.
        let mut tx = host_app().db.begin().await.unwrap();
        sqlx::query("UPDATE language SET is_default = FALSE WHERE is_default")
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query("UPDATE language SET is_default = TRUE WHERE id = 'it'")
            .execute(&mut *tx)
            .await
            .unwrap();
        let target: Option<Uuid> = sqlx::query_scalar(
            "SELECT (fields->'link'->>'target_item')::uuid FROM item WHERE id = $1",
        )
        .bind(link)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        tx.rollback().await.unwrap();
        assert_eq!(target, Some(italian));
    });
}

/// A staged page discarded with its staged address leaves a staged link whose
/// address leads to a Live page.
#[test]
fn a_discard_leaves_a_link_whose_address_leads_to_a_live_page() {
    run_test(async {
        let site = site("bg15u-discard").await;
        let stage = stage("bg15udi").await;
        let live = site.page("/kept").await;
        let staged = site.page_by(site.owner, stage).await;
        site.alias(staged, "/kept", "it", stage).await;
        site.alias(staged, "/gone", "en", stage).await;
        let kept = site.link("/kept", stage).await;
        let gone = site.link("/gone", stage).await;
        let own = site.link(&format!("/item/{staged}"), stage).await;
        let user = UserContext::authenticated(site.owner, vec![]);
        host_app()
            .state
            .stage()
            .discard(stage, &user, &format!("item:{staged}"))
            .await
            .expect("discard the staged page");
        assert!(!is_there(staged).await);
        site.leads(kept, Some(live), "/kept").await;
        assert!(!is_there(gone).await, "it led to the staged page alone");
        assert!(!is_there(own).await, "it named the staged page");
    });
}

/// An account erased with its pages leaves the link whose address leads to
/// somebody else's page.
#[test]
fn an_erasure_leaves_a_link_whose_address_leads_to_another_page() {
    run_test(async {
        let site = site("bg15u-erase").await;
        let account = account(&site).await;
        let theirs = site.page_by(account, LIVE_STAGE_ID).await;
        site.alias(theirs, "/shared", "it", LIVE_STAGE_ID).await;
        site.alias(theirs, "/theirs", "en", LIVE_STAGE_ID).await;
        let kept = site.page("/shared").await;
        let shared = site.link("/shared", LIVE_STAGE_ID).await;
        let gone = site.link("/theirs", LIVE_STAGE_ID).await;
        erase(account).await;
        assert!(!is_there(theirs).await);
        site.leads(shared, Some(kept), "/shared").await;
        assert!(!is_there(gone).await, "the link went with its page");
    });
}

/// A link an undo brings back leads where its address leads by then.
#[test]
fn a_link_an_undo_brings_back_leads_where_its_address_does_now() {
    run_test(async {
        let site = site("bg15u-undo").await;
        let a = site.page("/about").await;
        let link = site.link("/about", LIVE_STAGE_ID).await;
        let stage = publish_deletion("bg15uun", "menu_link", link).await;
        assert!(!is_there(link).await);
        let b = site.page("/b").await;
        site.hand("/about", a, b).await;

        let publish: Uuid = sqlx::query_scalar("SELECT id FROM stage_publish WHERE stage_id = $1")
            .bind(stage)
            .fetch_one(&host_app().db)
            .await
            .unwrap();
        let user = UserContext::authenticated(site.owner, vec!["administer site".to_string()]);
        let (undo, _) = host_app()
            .state
            .stage()
            .prepare_undo(publish, &user)
            .await
            .expect("prepare the undo");
        let pool = host_app().db.clone();
        defer_cleanup(move || async move {
            for sql in [
                "UPDATE stage_publish SET undo_stage_id = NULL WHERE undo_stage_id = $1",
                "DELETE FROM stage_deletion WHERE stage_id = $1",
                "DELETE FROM item WHERE stage_id = $1",
                "DELETE FROM category_tag WHERE id = $1 AND category_id = 'stages'",
            ] {
                sqlx::query(sql)
                    .bind(undo)
                    .execute(&pool)
                    .await
                    .expect("remove the undo's stage");
            }
        });
        site.leads(link, Some(b), "/about").await;
    });
}

/// An earlier version of a link brought back leads where its address leads now.
#[test]
fn a_link_reverted_to_an_earlier_version_leads_where_its_address_does_now() {
    run_test(async {
        let site = site("bg15u-revert").await;
        let a = site.page("/about").await;
        let link = site.link("/about", LIVE_STAGE_ID).await;
        let first: Uuid = sqlx::query_scalar("SELECT current_revision_id FROM item WHERE id = $1")
            .bind(link)
            .fetch_one(&host_app().db)
            .await
            .unwrap();
        let b = site.page("/b").await;
        site.hand("/about", a, b).await;
        site.leads(link, Some(b), "/about").await;
        let editor = UserContext::authenticated(
            site.owner,
            vec![
                "administer site menus".to_string(),
                "access content".to_string(),
            ],
        );
        let items = Arc::clone(host_app().state.items());
        items.invalidate(link);
        site.own
            .within(items.revert_to_revision(link, first, &editor))
            .await
            .expect("revert the link");
        site.leads(link, Some(b), "/about").await;
    });
}

// =============================================================================
// Menus before pages
// =============================================================================

/// An account of the site.
async fn account(site: &Site) -> Uuid {
    let id = Uuid::now_v7();
    let name = format!("bg15u_{}", id.simple());
    sqlx::query(
        "INSERT INTO users (id, name, pass, mail, status, tenant_id) \
         VALUES ($1, $2, 'test', $3, 1, $4)",
    )
    .bind(id)
    .bind(&name)
    .bind(format!("{name}@example.com"))
    .bind(site.own.tenant)
    .execute(&host_app().db)
    .await
    .expect("make an account");
    id
}

/// Delete the account `id`, with everything it wrote.
async fn erase(id: Uuid) {
    let state = &host_app().state;
    let deleted = state
        .users()
        .delete(
            id,
            &UserContext::authenticated(id, vec![]),
            state.session_registry(),
        )
        .await
        .expect("erase the account");
    assert!(deleted);
}

/// Run `write`, which changes the links of the menu `side`, while another
/// transaction holds that menu as a save of a link to `page` does, and take that
/// save's next lock, the share of the page's row its reference takes, once
/// `write` waits. It is there to be taken at once, or the two would wait for each
/// other for ever.
async fn waits_for_the_menu_without_the_page<F>(site: &Arc<Site>, page: Uuid, write: F)
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    let pool = &host_app().db;
    let mut link = pool.begin().await.unwrap();
    let holder: i32 = sqlx::query_scalar(
        "SELECT pg_backend_pid() FROM menu WHERE tenant_id = $1 AND name = 'side' \
         FOR NO KEY UPDATE",
    )
    .bind(site.own.tenant)
    .fetch_one(&mut *link)
    .await
    .expect("hold the menu");
    let write = tokio::spawn(write);
    loop {
        let waits: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid)))",
        )
        .bind(holder)
        .fetch_one(pool)
        .await
        .unwrap();
        if waits {
            break;
        }
        assert!(!write.is_finished(), "it changes the menu's links unlocked");
        tokio::task::yield_now().await;
    }
    let page_is_free = sqlx::query("SELECT 1 FROM item WHERE id = $1 FOR KEY SHARE NOWAIT")
        .bind(page)
        .execute(&mut *link)
        .await;
    link.rollback().await.unwrap();
    write.await.expect("the write ends");
    page_is_free.expect("the page is locked by a write that waits for the menu");
}

/// A save of a page.
async fn save(site: Arc<Site>, page: Uuid, change: Value) {
    let input: UpdateItem = serde_json::from_value(change).unwrap();
    site.own
        .within(Item::update(&host_app().db, page, site.owner, input))
        .await
        .expect("save the page")
        .expect("the page is there");
}

#[test]
fn a_page_moved_to_a_stage_waits_for_the_menu_before_it_holds_the_page() {
    run_test(async {
        let site = site("bg15u-lock-move").await;
        let stage = stage("bg15ulm").await;
        let page = site.page("/moved").await;
        let link = site.link(&format!("/item/{page}"), LIVE_STAGE_ID).await;
        let write = save(Arc::clone(&site), page, json!({ "stage_id": stage }));
        waits_for_the_menu_without_the_page(&site, page, write).await;
        let on: Uuid = sqlx::query_scalar("SELECT stage_id FROM item WHERE id = $1")
            .bind(link)
            .fetch_one(&host_app().db)
            .await
            .unwrap();
        assert_eq!(on, stage, "the link went with the page");
    });
}

/// A page that takes an address a link is written with changes that link.
#[test]
fn a_page_given_an_address_waits_for_the_menu_before_it_holds_the_page() {
    run_test(async {
        let site = site("bg15u-lock-alias").await;
        let page = site.page("/first").await;
        let link = site.link("/taken-later", LIVE_STAGE_ID).await;
        let editor = UserContext::authenticated(
            site.owner,
            vec!["edit any content".to_string(), "access content".to_string()],
        );
        let of = Arc::clone(&site);
        let write = async move {
            let input: UpdateItem = serde_json::from_value(json!({ "title": "Renamed" })).unwrap();
            of.own
                .within(host_app().state.items().update_addressed(
                    page,
                    input,
                    None,
                    None,
                    trovato_kernel::content::item_alias::AliasWrite::Set(
                        "/taken-later".to_string(),
                    ),
                    &editor,
                ))
                .await
                .expect("save the page")
                .expect("the page is there");
        };
        waits_for_the_menu_without_the_page(&site, page, write).await;
        site.leads(link, Some(page), "/taken-later").await;
    });
}

#[test]
fn a_deleted_page_waits_for_the_menu_before_it_holds_the_page() {
    run_test(async {
        let site = site("bg15u-lock-delete").await;
        let page = site.page("/deleted").await;
        let link = site.link("/deleted", LIVE_STAGE_ID).await;
        let of = Arc::clone(&site);
        let write = async move { of.delete(page).await };
        waits_for_the_menu_without_the_page(&site, page, write).await;
        assert!(!is_there(link).await);
    });
}

#[test]
fn an_erasure_waits_for_the_menus_before_it_holds_a_page() {
    run_test(async {
        let site = site("bg15u-lock-erase").await;
        let account = account(&site).await;
        let page = site.page_by(account, LIVE_STAGE_ID).await;
        let link = site.link(&format!("/item/{page}"), LIVE_STAGE_ID).await;
        waits_for_the_menu_without_the_page(&site, page, erase(account)).await;
        assert!(!is_there(link).await);
    });
}

#[test]
fn a_discard_waits_for_the_menu_before_it_holds_the_page() {
    run_test(async {
        let site = site("bg15u-lock-discard").await;
        let stage = stage("bg15uld").await;
        let page = site.page_by(site.owner, stage).await;
        let link = site.link(&format!("/item/{page}"), stage).await;
        let user = UserContext::authenticated(site.owner, vec![]);
        let write = async move {
            host_app()
                .state
                .stage()
                .discard(stage, &user, &format!("item:{page}"))
                .await
                .expect("discard the staged page");
        };
        waits_for_the_menu_without_the_page(&site, page, write).await;
        assert!(!is_there(link).await);
    });
}

/// A publish that hands an address over changes the links written with it.
#[test]
fn a_publish_waits_for_the_menus_of_the_addresses_it_moves() {
    run_test(async {
        let site = site("bg15u-lock-publish").await;
        let stage = stage("bg15ulp").await;
        let page = site.page_by(site.owner, stage).await;
        site.alias(page, "/arrives", "en", stage).await;
        let link = site.link("/arrives", LIVE_STAGE_ID).await;
        let write = async move {
            let result = host_app()
                .state
                .stage()
                .publish(stage)
                .await
                .expect("publish the stage");
            assert!(result.success, "{result:?}");
        };
        waits_for_the_menu_without_the_page(&site, page, write).await;
        site.leads(link, Some(page), "/arrives").await;
    });
}
