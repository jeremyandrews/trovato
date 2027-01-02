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
use sqlx::{ConnectOptions, Connection};
use trovato_kernel::config_storage::{ConfigEntity, ConfigStorage, DirectConfigStorage};
use trovato_kernel::content::item_alias::AliasWrite;
use trovato_kernel::models::language::{CreateLanguage, Language};
use trovato_kernel::models::menu_link::{CreateMenuLink, MenuLink};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::url_alias::{CreateUrlAlias, UpdateUrlAlias, UrlAlias};
use trovato_kernel::models::{
    Category, CreateCategory, CreateItem, CreateTag, Item, Tag, UpdateItem,
};
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

/// A site of the test's own and its owner, who writes its pages.
struct Site {
    own: OwnSite,
    owner: Uuid,
}

/// The tests a few at a time, whatever the machine: many hold several connections of
/// the one pool.
static TURNS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(3);

/// A connection outside the app's small pool, for a transaction a test holds.
async fn apart() -> sqlx::PgConnection {
    host_app()
        .db
        .connect_options()
        .connect()
        .await
        .expect("connect apart from the app")
}

/// The turn of a test that changes the default language, or that looks for the one
/// write waiting for a menu while it does: a change asks for the menus of every site,
/// in another process too. It ends with the connection.
async fn languages_turn() -> sqlx::PgConnection {
    let mut turn = apart().await;
    sqlx::query("SELECT pg_advisory_lock(hashtext('menu_link_address_test: default language'))")
        .execute(&mut turn)
        .await
        .expect("a turn with the default language");
    turn
}

async fn site(label: &str) -> Arc<Site> {
    common::hold_until_cleanup(TURNS.acquire().await.expect("a turn"));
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

    /// [`Self::hand`] with whoever has `alias`.
    async fn hand_over(&self, alias: &str, to: Uuid) {
        let id = sqlx::query_scalar("SELECT id FROM url_alias WHERE tenant_id = $1 AND alias = $2")
            .bind(self.own.tenant)
            .bind(alias)
            .fetch_one(&host_app().db)
            .await
            .expect("the address");
        self.drop_alias(id).await;
        self.alias(to, alias, "en", LIVE_STAGE_ID).await;
    }

    async fn drop_alias(&self, id: Uuid) {
        self.own
            .within(UrlAlias::delete(&host_app().db, id))
            .await
            .expect("take an address away");
    }

    /// Make a page at `alias` as an editor does.
    async fn make(&self, alias: &str) -> Uuid {
        let editor = UserContext::authenticated(
            self.owner,
            vec![
                "create page content".to_string(),
                "publish content".to_string(),
                "access content".to_string(),
            ],
        );
        self.own
            .within(host_app().state.items().create_addressed(
                CreateItem {
                    item_type: "page".to_string(),
                    title: "Made".to_string(),
                    author_id: self.owner,
                    status: Some(1),
                    promote: Some(0),
                    sticky: Some(0),
                    fields: Some(json!({})),
                    stage_id: Some(LIVE_STAGE_ID),
                    language: Some("en".to_string()),
                    log: None,
                },
                None,
                None,
                None,
                AliasWrite::Set(alias.to_string()),
                &editor,
            ))
            .await
            .expect("make a page")
            .id
    }

    /// Save `page` with `alias` as an editor does.
    async fn save_at(&self, page: Uuid, alias: AliasWrite) {
        let editor = UserContext::authenticated(
            self.owner,
            vec!["edit any content".to_string(), "access content".to_string()],
        );
        let input: UpdateItem = serde_json::from_value(json!({ "title": "Saved" })).unwrap();
        self.own
            .within(
                host_app()
                    .state
                    .items()
                    .update_addressed(page, input, None, None, alias, &editor),
            )
            .await
            .expect("save the page")
            .expect("the page is there");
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

/// A stage of the site's own, emptied and removed when the test ends.
async fn stage(site: &Site, label: &str) -> Uuid {
    let id = site
        .own
        .within(common::create_test_stage(host_app(), label))
        .await;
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

/// Publish a stage of the site that deletes its Live row `id` of `entity`.
async fn publish_deletion(site: &Site, label: &str, entity: &str, id: Uuid) -> Uuid {
    let stage = stage(site, label).await;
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
    let result = site
        .own
        .within(host_app().state.stage().publish(stage))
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
        let stage = stage(&site_a, "bg15uo").await;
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
        publish_deletion(&site, "bg15upd", "item", published).await;
        assert!(!is_there(published).await, "the publish deleted the page");
        assert!(is_there(link).await, "the link leads to another page");
        site.leads(link, Some(english), "/shared").await;

        site.drop_alias(row).await;
        site.leads(link, Some(italian), "/shared").await;
        publish_deletion(&site, "bg15upi", "item", italian).await;
        assert!(!is_there(link).await, "the link went with its page");
    });
}

/// Which page a shared address leads to is the default language's say.
#[test]
fn another_default_language_leads_a_shared_address_elsewhere() {
    run_test(async {
        let site = site("bg15u-default").await;
        let _turn = languages_turn().await;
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

/// So does a language that is new, or there already, stored as the default. The
/// shared address is of two languages that are the default no more, so it leads to
/// the newer page.
#[test]
fn a_language_stored_as_the_default_leads_a_shared_address_elsewhere() {
    run_test(async {
        let site = site("bg15u-new-default").await;
        let _turn = languages_turn().await;
        let english = site.page("/shared").await;
        let italian = site.page_by(site.owner, LIVE_STAGE_ID).await;
        site.alias(italian, "/shared", "it", LIVE_STAGE_ID).await;
        let link = site.link("/shared", LIVE_STAGE_ID).await;
        site.leads(link, Some(english), "/shared").await;

        let new = format!("qx-{}", &Uuid::now_v7().simple().to_string()[24..]);
        for language in [new.as_str(), "it"] {
            // As above, never committed.
            let mut tx = host_app().db.begin().await.unwrap();
            sqlx::query("UPDATE language SET is_default = FALSE WHERE is_default")
                .execute(&mut *tx)
                .await
                .unwrap();
            sqlx::query(
                "INSERT INTO language (id, label, weight, is_default, direction) \
                 VALUES ($1, 'The default', 0, TRUE, 'ltr') \
                 ON CONFLICT (id) DO UPDATE SET is_default = EXCLUDED.is_default",
            )
            .bind(language)
            .execute(&mut *tx)
            .await
            .unwrap();
            let (stored, led): (Option<Uuid>, Option<Uuid>) = sqlx::query_as(
                "SELECT (fields->'link'->>'target_item')::uuid, menu_link_page(tenant_id, fields) \
                 FROM item WHERE id = $1",
            )
            .bind(link)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
            tx.rollback().await.unwrap();
            assert_eq!((stored, led), (Some(italian), Some(italian)), "{language}");
        }
    });
}

/// A staged page discarded with its staged address leaves a staged link whose
/// address leads to a Live page.
#[test]
fn a_discard_leaves_a_link_whose_address_leads_to_a_live_page() {
    run_test(async {
        let site = site("bg15u-discard").await;
        let stage = stage(&site, "bg15udi").await;
        let live = site.page("/kept").await;
        let staged = site.page_by(site.owner, stage).await;
        site.alias(staged, "/kept", "it", stage).await;
        site.alias(staged, "/gone", "en", stage).await;
        let kept = site.link("/kept", stage).await;
        let gone = site.link("/gone", stage).await;
        let own = site.link(&format!("/item/{staged}"), stage).await;
        let user = UserContext::authenticated(site.owner, vec![]);
        let entry = format!("item:{staged}");
        site.own
            .within(host_app().state.stage().discard(stage, &user, &entry))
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
        let stage = publish_deletion(&site, "bg15uun", "menu_link", link).await;
        assert!(!is_there(link).await);
        let b = site.page("/b").await;
        site.hand("/about", a, b).await;

        let publish: Uuid = sqlx::query_scalar("SELECT id FROM stage_publish WHERE stage_id = $1")
            .bind(stage)
            .fetch_one(&host_app().db)
            .await
            .unwrap();
        let user = UserContext::authenticated(site.owner, vec!["administer site".to_string()]);
        let (undo, _) = site
            .own
            .within(host_app().state.stage().prepare_undo(publish, &user))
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
    let share = "SELECT 1 FROM item WHERE id = $1 FOR KEY SHARE NOWAIT";
    waits_for_the_menu_without(site, share, page, write).await;
}

/// [`waits_for_the_menu_without_the_page`] with the next lock of the save it stands
/// for: `share` takes it, of the row `id`.
async fn waits_for_the_menu_without<F>(site: &Arc<Site>, share: &'static str, id: Uuid, write: F)
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    let pool = &host_app().db;
    let mut link = apart().await;
    let mut link = link.begin().await.unwrap();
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
    let is_free = sqlx::query(share).bind(id).execute(&mut *link).await;
    link.rollback().await.unwrap();
    write.await.expect("the write ends");
    is_free.expect("the row is locked by a write that waits for the menu");
}

/// Run `write`, which changes the links of the menu `side`, while another
/// transaction holds that menu, and look at what it has locked once it waits for
/// it: nothing a save of a link may ask for next, neither a page, an address, a
/// language nor an account. A write that never waits fails, and so does one that
/// does not end.
async fn waits_for_the_menu_first<F>(site: &Arc<Site>, write: F)
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    let (held, ended) = first_waits_for_the_menu(site, write, true).await;
    assert_eq!(held, Vec::<String>::new(), "locked before the menu");
    ended.await.expect("the write ends");
}

/// [`waits_for_the_menu_first`] with what `write` has locked by then, and `write`,
/// which goes on, or is broken off where it waits.
async fn first_waits_for_the_menu<F>(
    site: &Arc<Site>,
    write: F,
    goes_on: bool,
) -> (Vec<String>, tokio::task::JoinHandle<()>)
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    let pool = &host_app().db;
    let mut link = apart().await;
    let mut link = link.begin().await.unwrap();
    let holder: i32 = sqlx::query_scalar(
        "SELECT pg_backend_pid() FROM menu WHERE tenant_id = $1 AND name = 'side' \
         FOR NO KEY UPDATE",
    )
    .bind(site.own.tenant)
    .fetch_one(&mut *link)
    .await
    .expect("hold the menu");
    let write = tokio::spawn(async move {
        tokio::time::timeout(LIMIT, write)
            .await
            .expect("the write ends in time");
    });
    let started = std::time::Instant::now();
    let held = loop {
        let waiting: Option<Vec<String>> = sqlx::query_scalar(
            "SELECT ARRAY(SELECT DISTINCT l.relation::regclass::text FROM pg_locks l \
                          WHERE l.pid = a.pid AND l.mode IN ('RowShareLock', 'RowExclusiveLock') \
                            AND l.relation IN ('item'::regclass, 'url_alias'::regclass, \
                                               'language'::regclass, 'users'::regclass) \
                          ORDER BY 1) \
             FROM pg_stat_activity a WHERE $1 = ANY(pg_blocking_pids(a.pid)) LIMIT 1",
        )
        .bind(holder)
        .fetch_optional(pool)
        .await
        .unwrap();
        if let Some(held) = waiting {
            break held;
        }
        if write.is_finished() {
            write.await.expect("the write ends");
            panic!("it changes the menu's links unlocked");
        }
        assert!(started.elapsed() < LIMIT, "it never asks for the menu");
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    };
    if !goes_on {
        write.abort();
    }
    link.rollback().await.unwrap();
    (held, write)
}

/// How long a write may take, and be waited for.
const LIMIT: std::time::Duration = std::time::Duration::from_secs(15);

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
        let stage = stage(&site, "bg15ulm").await;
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
        let stage = stage(&site, "bg15uld").await;
        let page = site.page_by(site.owner, stage).await;
        let link = site.link(&format!("/item/{page}"), stage).await;
        let user = UserContext::authenticated(site.owner, vec![]);
        let of = Arc::clone(&site);
        let write = async move {
            let entry = format!("item:{page}");
            of.own
                .within(host_app().state.stage().discard(stage, &user, &entry))
                .await
                .expect("discard the staged page");
        };
        waits_for_the_menu_without_the_page(&site, page, write).await;
        assert!(!is_there(link).await);
    });
}

// The same of every other writer of an address.

#[test]
fn the_address_screens_wait_for_the_menu_before_they_hold_an_address() {
    run_test(async {
        let site = site("bg15u-lock-screens").await;
        let a = site.page("/first").await;
        let link = site.link("/handed", LIVE_STAGE_ID).await;

        let of = Arc::clone(&site);
        let create = async move {
            of.alias(a, "/handed", "en", LIVE_STAGE_ID).await;
        };
        waits_for_the_menu_first(&site, create).await;
        site.leads(link, Some(a), "/handed").await;
        let handed: Uuid =
            sqlx::query_scalar("SELECT id FROM url_alias WHERE item_id = $1 AND alias = '/handed'")
                .bind(a)
                .fetch_one(&host_app().db)
                .await
                .unwrap();

        // By the address it has and by the one it gets.
        for to in ["/elsewhere", "/handed"] {
            let of = Arc::clone(&site);
            waits_for_the_menu_first(&site, async move { of.rename(handed, to).await }).await;
        }

        let of = Arc::clone(&site);
        waits_for_the_menu_first(&site, async move { of.drop_alias(handed).await }).await;
        site.leads(link, Some(a), "/first").await;
    });
}

#[test]
fn an_item_that_loses_its_addresses_waits_for_the_menu_before_it_holds_them() {
    run_test(async {
        let site = site("bg15u-lock-clear").await;
        let page = site.page("/cleared").await;
        site.link("/cleared", LIVE_STAGE_ID).await;
        for every_stage in [true, false] {
            let of = Arc::clone(&site);
            let clear = async move {
                let state = &host_app().state;
                let removed = of
                    .own
                    .within(async {
                        let item = Item::find_by_id(&host_app().db, page)
                            .await
                            .unwrap()
                            .expect("the page is there");
                        if every_stage {
                            state.aliases().clear_for_item(&item).await
                        } else {
                            state.aliases().clear_for_item_on_its_stage(&item).await
                        }
                    })
                    .await
                    .expect("take the addresses away");
                assert_eq!(removed, 1);
            };
            waits_for_the_menu_first(&site, clear).await;
            site.alias(page, "/cleared", "en", LIVE_STAGE_ID).await;
        }
    });
}

#[test]
fn a_config_import_of_an_address_waits_for_the_menu_before_it_holds_the_address() {
    run_test(async {
        let site = site("bg15u-lock-config").await;
        let a = site.page("/a").await;
        let link = site.link("/imported", LIVE_STAGE_ID).await;
        let id = Uuid::now_v7();
        let alias = UrlAlias {
            id,
            source: format!("/item/{a}"),
            alias: "/imported".to_string(),
            language: "en".to_string(),
            stage_id: LIVE_STAGE_ID,
            created: 1,
            changed: 1,
        };
        let of = Arc::clone(&site);
        let import = async move {
            let storage = DirectConfigStorage::new(host_app().db.clone());
            of.own
                .within(storage.save(&ConfigEntity::UrlAlias(alias)))
                .await
                .expect("import an address");
        };
        waits_for_the_menu_first(&site, import).await;
        site.leads(link, Some(a), "/imported").await;
        let of = Arc::clone(&site);
        let delete = async move {
            let storage = DirectConfigStorage::new(host_app().db.clone());
            let deleted = of
                .own
                .within(storage.delete("url_alias", &id.to_string()))
                .await
                .expect("delete an address");
            assert!(deleted);
        };
        waits_for_the_menu_first(&site, delete).await;
        site.leads(link, Some(a), "/a").await;
    });
}

#[test]
fn a_content_import_of_an_address_waits_for_the_menu_before_it_holds_the_address() {
    run_test(async {
        let site = site("bg15u-lock-import").await;
        let page = site.page("/a").await;
        let link = site.link("/imported", LIVE_STAGE_ID).await;
        let id = Uuid::now_v7();
        let created = json!({ "type": "alias", "id": id, "source": format!("/item/{page}"),
                              "alias": "/imported", "language": "en", "created": 1, "changed": 1 });
        let renamed = json!({ "type": "alias", "id": id, "source": format!("/item/{page}"),
                              "alias": "/renamed", "language": "en", "created": 1, "changed": 2 });
        let deleted = json!({ "type": "delete", "kind": "alias", "id": id });
        for (record, drawn) in [
            (created.clone(), "/imported"),
            (renamed, "/a"),
            (created, "/imported"),
            (deleted, "/a"),
        ] {
            let of = Arc::clone(&site);
            let import = async move {
                let report = of
                    .own
                    .within(trovato_kernel::import::import(
                        &host_app().state,
                        record.to_string().as_bytes(),
                        false,
                    ))
                    .await
                    .expect("import an address");
                assert!(report.refused.is_empty(), "{report:?}");
            };
            waits_for_the_menu_first(&site, import).await;
            if drawn == "/imported" {
                site.leads(link, Some(page), drawn).await;
            }
        }
    });
}

#[test]
fn a_page_made_with_an_address_waits_for_the_menu_before_it_is_stored() {
    run_test(async {
        let site = site("bg15u-lock-create").await;
        let link = site.link("/made", LIVE_STAGE_ID).await;
        let of = Arc::clone(&site);
        let make = async move {
            of.make("/made").await;
        };
        waits_for_the_menu_first(&site, make).await;
        let made: Uuid = sqlx::query_scalar(
            "SELECT item_id FROM url_alias WHERE tenant_id = $1 AND alias = '/made'",
        )
        .bind(site.own.tenant)
        .fetch_one(&host_app().db)
        .await
        .unwrap();
        site.leads(link, Some(made), "/made").await;
    });
}

/// An undo puts a deleted page and its links back: their menus first.
#[test]
fn an_undo_waits_for_the_menus_of_its_links_before_it_puts_an_item_back() {
    run_test(async {
        let site = site("bg15u-lock-undo").await;
        let page = site.page("/undone").await;
        let link = site.link("/undone", LIVE_STAGE_ID).await;
        let stage = publish_deletion(&site, "bg15ulu", "item", page).await;
        assert!(!is_there(link).await);
        let publish: Uuid = sqlx::query_scalar("SELECT id FROM stage_publish WHERE stage_id = $1")
            .bind(stage)
            .fetch_one(&host_app().db)
            .await
            .unwrap();
        let pool = host_app().db.clone();
        defer_cleanup(move || async move {
            let undo: Option<Uuid> =
                sqlx::query_scalar("SELECT undo_stage_id FROM stage_publish WHERE id = $1")
                    .bind(publish)
                    .fetch_one(&pool)
                    .await
                    .expect("the undo's stage");
            for sql in [
                "UPDATE stage_publish SET undo_stage_id = NULL WHERE undo_stage_id = $1",
                "DELETE FROM stage_deletion WHERE stage_id = $1",
                "DELETE FROM url_alias WHERE stage_id = $1",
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
        let user = UserContext::authenticated(site.owner, vec!["administer site".to_string()]);
        let of = Arc::clone(&site);
        let prepare = async move {
            of.own
                .within(host_app().state.stage().prepare_undo(publish, &user))
                .await
                .expect("prepare the undo");
        };
        waits_for_the_menu_first(&site, prepare).await;
        assert!(is_there(link).await && is_there(page).await);
    });
}

#[test]
fn a_deleted_category_waits_for_the_menus_of_all_its_tags_before_it_holds_one() {
    run_test(async {
        let site = site("bg15u-lock-category").await;
        let category = format!("bg15u_{}", &Uuid::now_v7().simple().to_string()[20..]);
        let pool = &host_app().db;
        let input: CreateCategory =
            serde_json::from_value(json!({ "id": category, "label": "Topics" })).unwrap();
        site.own
            .within(Category::create(pool, input))
            .await
            .expect("create the category");
        let mut tags = Vec::new();
        for label in ["First", "Second"] {
            let input: CreateTag =
                serde_json::from_value(json!({ "category_id": category, "label": label })).unwrap();
            let tag = site
                .own
                .within(Tag::create(pool, input))
                .await
                .expect("create the tag");
            tags.push(tag.id);
        }
        tags.sort();
        // Only the tag that goes last is in the menu.
        let link = site
            .link(&format!("/item/{}", tags[1]), LIVE_STAGE_ID)
            .await;
        let of = Arc::clone(&site);
        let delete = async move {
            let deleted = of
                .own
                .within(Category::delete(&host_app().db, &category))
                .await
                .expect("delete the category");
            assert!(deleted);
        };
        waits_for_the_menu_first(&site, delete).await;
        assert!(!is_there(link).await);
        assert!(!is_there(tags[0]).await && !is_there(tags[1]).await);
    });
}

/// An erasure holds no menu while the plugins are told of it, since one may change a
/// link then: it asks for the menus with the account held. Not against a new item of
/// the account's, though, whose writer may hold a menu and ask for a share of it.
#[test]
fn an_erasure_waits_for_the_menus_and_leaves_the_account_to_a_new_link() {
    run_test(async {
        let site = site("bg15u-lock-account").await;
        let account = account(&site).await;
        let page = site.page_by(account, LIVE_STAGE_ID).await;
        site.link(&format!("/item/{page}"), LIVE_STAGE_ID).await;
        let share = "SELECT 1 FROM users WHERE id = $1 FOR KEY SHARE NOWAIT";
        waits_for_the_menu_without(&site, share, account, erase(account)).await;
    });
}

/// The default language, as a deleted language, takes the menus of the links it
/// leads elsewhere before the languages. It is every test's, so the change is broken
/// off where it waits.
#[test]
fn another_default_language_waits_for_the_menus_before_it_holds_a_language() {
    run_test(async {
        let site = site("bg15u-lock-default").await;
        let _turn = languages_turn().await;
        let english = site.page("/shared").await;
        let italian = site.page_by(site.owner, LIVE_STAGE_ID).await;
        site.alias(italian, "/shared", "it", LIVE_STAGE_ID).await;
        let link = site.link("/shared", LIVE_STAGE_ID).await;
        let write = async move {
            Language::upsert(
                &host_app().db,
                CreateLanguage {
                    id: "it".to_string(),
                    label: "Italiano".to_string(),
                    weight: None,
                    is_default: Some(true),
                    direction: None,
                },
            )
            .await
            .expect("change the default language");
        };
        let (held, write) = first_waits_for_the_menu(&site, write, false).await;
        assert!(write.await.unwrap_err().is_cancelled());
        assert_eq!(held, Vec::<String>::new(), "locked before the menu");
        site.leads(link, Some(english), "/shared").await;
    });
}

// A save that sends the address its page has already.

/// It changes no link, so it waits for no menu.
#[test]
fn a_page_saved_with_the_address_it_has_waits_for_no_menu() {
    run_test(async {
        let site = site("bg15u-same").await;
        let addressed = site.page("/same").await;
        let bare = site.page_by(site.owner, LIVE_STAGE_ID).await;
        site.link("/same", LIVE_STAGE_ID).await;
        site.link(&format!("/item/{bare}"), LIVE_STAGE_ID).await;
        let mut held = host_app().db.begin().await.unwrap();
        sqlx::query("SELECT 1 FROM menu WHERE tenant_id = $1 AND name = 'side' FOR NO KEY UPDATE")
            .bind(site.own.tenant)
            .execute(&mut *held)
            .await
            .expect("hold the menu");
        for (page, alias) in [
            (addressed, AliasWrite::Set("/same".to_string())),
            (bare, AliasWrite::Clear),
        ] {
            tokio::time::timeout(LIMIT, site.save_at(page, alias))
                .await
                .expect("the save waits for the menu");
        }
        held.rollback().await.unwrap();
    });
}

/// The address is taken from the page between the look at it and the lock on the
/// page: the save, which then does change links, still takes the menu before it
/// holds the page.
#[test]
fn an_address_that_goes_while_its_page_is_saved_makes_the_save_wait_for_the_menu() {
    run_test(async {
        let site = site("bg15u-same-race").await;
        let page = site.page("/ours").await;
        let link = site.link("/ours", LIVE_STAGE_ID).await;
        let pool = &host_app().db;
        // Holds the page, so that the save has looked and waits for it.
        let mut other = apart().await;
        let mut other = other.begin().await.unwrap();
        let holder: i32 =
            sqlx::query_scalar("SELECT pg_backend_pid() FROM item WHERE id = $1 FOR NO KEY UPDATE")
                .bind(page)
                .fetch_one(&mut *other)
                .await
                .unwrap();
        let of = Arc::clone(&site);
        let save = tokio::spawn(async move {
            tokio::time::timeout(
                LIMIT,
                of.save_at(page, AliasWrite::Set("/ours".to_string())),
            )
            .await
            .expect("the save ends in time");
        });
        let blocked_by = async |holder: i32| {
            let started = std::time::Instant::now();
            loop {
                let waits: bool = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM pg_stat_activity \
                                    WHERE $1 = ANY(pg_blocking_pids(pid)))",
                )
                .bind(holder)
                .fetch_one(pool)
                .await
                .unwrap();
                if waits {
                    return;
                }
                assert!(started.elapsed() < LIMIT, "nothing waits");
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        };
        blocked_by(holder).await;
        // A write the page's lock does not keep off, by its own statement: the menu
        // is free, and held from here on by a third.
        let mut third = apart().await;
        sqlx::query("SET lock_timeout = '5s'")
            .execute(&mut third)
            .await
            .unwrap();
        sqlx::query("UPDATE url_alias SET alias = '/theirs' WHERE item_id = $1")
            .bind(page)
            .execute(&mut third)
            .await
            .expect("change the address: the save holds no menu yet");
        let mut third = third.begin().await.unwrap();
        let menu: i32 = sqlx::query_scalar(
            "SELECT pg_backend_pid() FROM menu WHERE tenant_id = $1 AND name = 'side' \
             FOR NO KEY UPDATE",
        )
        .bind(site.own.tenant)
        .fetch_one(&mut *third)
        .await
        .unwrap();
        other.rollback().await.unwrap();
        blocked_by(menu).await;
        let page_is_free = sqlx::query("SELECT 1 FROM item WHERE id = $1 FOR KEY SHARE NOWAIT")
            .bind(page)
            .execute(&mut *third)
            .await;
        third.rollback().await.unwrap();
        save.await.expect("the save ends");
        page_is_free.expect("the page is locked by a save that waits for the menu");
        site.leads(link, Some(page), "/ours").await;
    });
}

// =============================================================================
// What an address leaves behind
// =============================================================================

/// Each change of an address gives a link a version, and they are in order within
/// one second, and after one from a clock that was ahead.
#[test]
fn the_versions_an_address_makes_are_in_the_order_they_were_made() {
    run_test(async {
        let site = site("bg15u-versions").await;
        let a = site.page("/turns").await;
        let b = site.page("/b").await;
        let link = site.link("/turns", LIVE_STAGE_ID).await;
        let ahead = chrono::Utc::now().timestamp() + 1_000;
        sqlx::query("UPDATE item SET current_revision_id = NULL WHERE id = $1")
            .bind(link)
            .execute(&host_app().db)
            .await
            .unwrap();
        let first: Uuid = sqlx::query_scalar(
            "INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, \
                                        tenant_id) \
             SELECT gen_random_uuid(), id, author_id, title, status, fields, $2, tenant_id \
             FROM item WHERE id = $1 RETURNING id",
        )
        .bind(link)
        .bind(ahead)
        .fetch_one(&host_app().db)
        .await
        .unwrap();
        sqlx::query("UPDATE item SET current_revision_id = $2 WHERE id = $1")
            .bind(link)
            .bind(first)
            .execute(&host_app().db)
            .await
            .unwrap();
        let mut made = vec![ahead];
        for page in [b, a, b] {
            site.hand_over("/turns", page).await;
            site.leads(link, Some(page), "/turns").await;
            made.push(
                sqlx::query_scalar(
                    "SELECT r.created FROM item i JOIN item_revision r \
                     ON r.id = i.current_revision_id WHERE i.id = $1",
                )
                .bind(link)
                .fetch_one(&host_app().db)
                .await
                .unwrap(),
            );
        }
        assert!(made.windows(2).all(|two| two[0] < two[1]), "{made:?}");
    });
}

/// A publish that hands an address over changes the links written with it.
#[test]
fn a_publish_waits_for_the_menus_of_the_addresses_it_moves() {
    run_test(async {
        let site = site("bg15u-lock-publish").await;
        let stage = stage(&site, "bg15ulp").await;
        let page = site.page_by(site.owner, stage).await;
        site.alias(page, "/arrives", "en", stage).await;
        let link = site.link("/arrives", LIVE_STAGE_ID).await;
        let of = Arc::clone(&site);
        let write = async move {
            let result = of
                .own
                .within(host_app().state.stage().publish(stage))
                .await
                .expect("publish the stage");
            assert!(result.success, "{result:?}");
        };
        waits_for_the_menu_without_the_page(&site, page, write).await;
        site.leads(link, Some(page), "/arrives").await;
    });
}
