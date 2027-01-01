#![allow(clippy::unwrap_used, clippy::expect_used)]
//! No field of a profile but a `Link` holds a link to an item of the site: the type
//! refuses a field of another kind under a name whose links people still have, and a
//! save that was checked against the type before is held to it as it is (BG11 part 14).
//!
//! Requires Postgres and Redis.

mod common;
#[path = "common/profile_site.rs"]
mod profile_site;
#[path = "common/profile_waits.rs"]
mod waits;

use std::path::Path;
use std::sync::Arc;

use common::run_test;
use profile_site::{Person, ProfileSite};
use serde_json::{Value, json};
use trovato_kernel::config_storage::yaml::{export_config, import_config};
use trovato_kernel::config_storage::{ConfigEntity, ConfigStorage, DirectConfigStorage};
use trovato_kernel::content::item_checks::test_hooks::overtaken;
use trovato_kernel::models::{CreateItemType, ItemType, UpdateItem};
use uuid::Uuid;
use waits::{backend, waiter};

const FIELDS: &str = "/admin/structure/types/profile/fields";
const LEFT: &str = "profiles still hold links under this name. Give the field another name.";
const TITLE: &str = "My secret draft";

/// A link to an item of the site: which, nobody asks here.
fn link() -> Value {
    json!({ "target_item": Uuid::nil(), "title": TITLE })
}

/// What is done to the field `name` of the site's profiles, and the answer.
async fn add(site: &ProfileSite, name: &str, kind: &str) -> Result<(), String> {
    let types = site.app.state.content_types();
    site.within(types.add_field("profile", name, name, kind))
        .await
        .map_err(|e| e.to_string())
}

/// A site whose profiles had a link field of each of `names`, which went, and a person.
async fn had_links(label: &str, names: &[&str]) -> (ProfileSite, Person) {
    let site = ProfileSite::shared_plain(label).await;
    let person = site.newcomer(label).await;
    for name in names {
        add(&site, name, "link").await.unwrap();
        drops(&site, name).await;
    }
    (site, person)
}

async fn drops(site: &ProfileSite, name: &str) {
    let types = site.app.state.content_types();
    site.within(types.delete_field("profile", name))
        .await
        .unwrap();
}

/// The stored fields of the item `id` are `fields`.
async fn stores(site: &ProfileSite, id: Uuid, fields: Value) {
    sqlx::query("UPDATE item SET fields = $2 WHERE id = $1")
        .bind(id)
        .bind(fields)
        .execute(&site.app.db)
        .await
        .unwrap();
}

/// The definition of each field of the site's profiles, by its name.
async fn defined(site: &ProfileSite) -> Value {
    let settings: Value = sqlx::query_scalar("SELECT settings FROM item_type_of($1, 'profile')")
        .bind(site.site.tenant)
        .fetch_one(&site.app.db)
        .await
        .unwrap();
    let fields = settings["fields"].as_array().unwrap().iter();
    fields
        .map(|f| (f["field_name"].as_str().unwrap().to_string(), f.clone()))
        .collect::<serde_json::Map<_, _>>()
        .into()
}

/// The form that adds a field says it beside the name, for a link alone, one in a list
/// and one a translation has. A link field of the name is as it was, and a text field
/// under a name that holds plain words is made.
#[test]
fn a_name_that_still_holds_links_takes_only_a_link() {
    run_test(async {
        let names = ["field_one", "field_many", "field_words", "field_plain"];
        let (site, ada) = had_links("pflleft", &names).await;
        let owner = site.owner().await;
        stores(
            &site,
            ada.profile,
            json!({ "field_one": link(), "field_many": [link()], "field_plain": "Zuidlaren" }),
        )
        .await;
        let db = &site.app.db;
        let words = json!({ "field_plain": "Zuidlaren" });
        let words = common::translate(db, ada.profile, "it", "P", words).await;
        stores(&site, words, json!({ "field_words": link() })).await;

        let adds = async |name: &str, kind: &str| {
            let typed = [
                ("label", "Made again"),
                ("name", name),
                ("field_type", kind),
            ];
            let to = format!("{FIELDS}/add");
            site.submit(&owner.cookies, FIELDS, "manage_fields_profile", &to, &typed)
                .await
        };
        let before = defined(&site).await;
        for name in ["field_one", "field_many", "field_words"] {
            let (status, _, html) = adds(name, "text").await;
            assert!(!status.is_redirection(), "{name} was made");
            assert!(html.contains(LEFT) && html.contains(name), "{name}: {html}");
            let beside = html.split_once(r#"id="name-error""#).expect("beside it").1;
            assert!(beside[..beside.find("</p>").unwrap()].contains(LEFT));
            assert!(!html.contains(TITLE), "{html}");
        }
        assert_eq!(defined(&site).await, before);
        for (name, kind) in [("field_one", "link"), ("field_plain", "text")] {
            let (status, _, html) = adds(name, kind).await;
            assert!(status.is_redirection(), "{name}: {html}");
            site.show_to(name, json!("public")).await.expect(name);
        }
        // Nobody holds one any more.
        stores(&site, words, json!({})).await;
        add(&site, "field_words", "text").await.expect("it is free");
    });
}

/// A field that is there already is not opened over such a link, on its form, by who may
/// see it at all, or where the whole type is written.
#[test]
fn a_field_over_links_is_not_opened() {
    run_test(async {
        let site = ProfileSite::shared_plain("pflopen").await;
        let owner = site.owner().await;
        let ada = site.newcomer("pflopen").await;
        for name in ["field_one", "field_two"] {
            add(&site, name, "text").await.unwrap();
        }
        // As an install may have it from before.
        stores(&site, ada.profile, json!({ "field_one": link() })).await;
        let at = format!("{FIELDS}/field_one/edit");
        let (status, _, html) = site
            .submit(
                &owner.cookies,
                &at,
                "field_edit_form",
                &at,
                &[("visibility", "members")],
            )
            .await;
        assert!(!status.is_redirection() && html.contains(LEFT), "{html}");
        let refused = site.show_to("field_one", json!("public")).await;
        assert!(refused.unwrap_err().to_string().contains(LEFT));
        // What opens nothing is in no way, and neither is another field.
        let (status, _, html) = site
            .submit(
                &owner.cookies,
                &at,
                "field_edit_form",
                &at,
                &[("label", "Named anew")],
            )
            .await;
        assert!(status.is_redirection(), "{html}");
        site.show_to("field_two", json!("public")).await.unwrap();

        // The screen of who sees what changes nothing either, the roles' rights included.
        let open = json!({ "settings": { "visibility": "public" } });
        site.redefine("field_one", open).await;
        let role: Uuid = sqlx::query_scalar(
            "SELECT id FROM roles WHERE tenant_id = $1 AND machine_name NOT IN \
               ('owner', 'system', 'anonymous', 'authenticated') LIMIT 1",
        )
        .bind(site.site.tenant)
        .fetch_one(&site.app.db)
        .await
        .unwrap();
        let rules = ["view", "edit"].map(|operation| {
            json!({ "field": "field_two", "operation": operation, "anyone": false,
                    "roles": [role] })
        });
        let rules = json!({ "content_type": "profile", "rules": rules });
        let by = trovato_kernel::tools::Principal::session(owner.id);
        let limit = trovato_kernel::tools::invoke(
            &site.app.state,
            &by,
            trovato_kernel::tools::Channel::Form,
            "field_access_set",
            rules,
            trovato_kernel::tools::Mode::Execute,
        );
        let refused = site.within(limit).await.expect_err("over a link");
        assert!(refused.to_string().contains(LEFT), "{refused}");
        let granted: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM role_permissions WHERE role_id = $1 \
             AND permission LIKE '% field profile %'",
        )
        .bind(role)
        .fetch_one(&site.app.db)
        .await
        .unwrap();
        assert_eq!(granted, 0);
    });
}

async fn import(site: &ProfileSite, dir: &Path, dry: bool) -> Result<(), String> {
    let storage = DirectConfigStorage::new(site.app.db.clone());
    site.within(import_config(&storage, &site.app.db, dir, dry))
        .await
        .map(|_| ())
        .map_err(|e| format!("{e:#}"))
}

/// A configuration file is refused before anything is written, in a dry run as well, and
/// so is the write of the type itself.
#[test]
fn a_file_makes_no_field_over_links() {
    run_test(async {
        let (site, ada) = had_links("pflfile", &["field_one"]).await;
        let whole = tempfile::tempdir().unwrap();
        let storage = DirectConfigStorage::new(site.app.db.clone());
        site.within(export_config(&storage, &site.app.db, whole.path(), false))
            .await
            .unwrap();
        let file = std::fs::read_dir(whole.path())
            .unwrap()
            .map(|f| f.unwrap().path())
            .find(|p| {
                let name = p.file_name().unwrap().to_string_lossy().into_owned();
                name.starts_with("item_type.") && name.ends_with("profile.yml")
            })
            .expect("the file of the profile type");
        let text = std::fs::read_to_string(&file).unwrap();
        let of = |kind: &str| {
            let dir = tempfile::tempdir().unwrap();
            let mut held: serde_yml::Value = serde_yml::from_str(&text).unwrap();
            let field = json!({ "field_name": "field_one", "field_type": kind, "label": "One",
                                "settings": { "visibility": "public" } });
            held["settings"]["fields"]
                .as_sequence_mut()
                .unwrap()
                .push(serde_yml::to_value(field).unwrap());
            let to = dir.path().join(file.file_name().unwrap());
            std::fs::write(to, serde_yml::to_string(&held).unwrap()).unwrap();
            dir
        };
        let (words, links) = (of("TextLong"), of("Link"));
        stores(&site, ada.profile, json!({ "field_one": link() })).await;
        let before = defined(&site).await;
        for dry in [true, false] {
            let refused = import(&site, words.path(), dry).await;
            let why = refused.expect_err("a field over links");
            assert!(why.contains(LEFT) && why.contains("field_one"), "{why}");
        }
        let mut given = site
            .within(ItemType::find_by_type(&site.app.db, "profile"))
            .await
            .unwrap()
            .unwrap();
        given.settings["fields"].as_array_mut().unwrap().push(
            json!({ "field_name": "field_one", "field_type": "TextLong", "label": "One",
                    "settings": {} }),
        );
        let given = ConfigEntity::ItemType(given);
        let written = site.within(storage.save(&given)).await;
        let why = format!("{:#}", written.expect_err("a field over links"));
        assert!(why.contains("field_one"), "{why}");
        assert_eq!(defined(&site).await, before);

        import(&site, links.path(), true).await.expect("a link");
        import(&site, links.path(), false).await.expect("a link");
        drops(&site, "field_one").await;
        stores(&site, ada.profile, json!({ "field_one": "Plain" })).await;
        import(&site, words.path(), false).await.expect("words");
    });
}

/// The type every site without its own reads is asked about the people of each of them,
/// and of no site that has its own. One that is put back as shipped reads it again.
#[test]
fn a_shared_type_asks_every_site_that_reads_it() {
    run_test(async {
        let site = ProfileSite::shut("pflshared").await;
        let ada = site.person("pflshared").await;
        stores(&site, ada.profile, json!({ "field_one": link() })).await;
        let shared = async || {
            let mut settings: Value =
                sqlx::query_scalar("SELECT settings FROM item_type WHERE type = 'profile'")
                    .fetch_one(&site.app.db)
                    .await
                    .unwrap();
            let fields = settings["fields"].as_array_mut().unwrap();
            fields.retain(|f| f["field_name"] != "field_one");
            fields.push(json!({ "field_name": "field_one", "field_type": "TextLong",
                                "label": "One", "settings": {} }));
            let whole = CreateItemType {
                type_name: "profile".to_string(),
                label: "Profile".to_string(),
                description: None,
                has_title: None,
                title_label: None,
                plugin: "core".to_string(),
                settings: Some(settings),
                kind: "profile".to_string(),
            };
            let written = ItemType::upsert(&site.app.db, whole).await;
            written.map(|_| ()).map_err(|e| format!("{e:#}"))
        };
        shared().await.expect("the site has its own type");
        let back = ItemType::restore(&site.app.db, "profile");
        let why = format!("{:#}", site.within(back).await.expect_err("over links"));
        assert!(why.contains("field_one"), "{why}");
        let gone = ItemType::delete(&site.app.db, "profile");
        let why = format!("{:#}", site.within(gone).await.expect_err("over links"));
        assert!(why.contains("field_one"), "{why}");

        // A site that reads the shared one.
        sqlx::query("DELETE FROM site_item_type WHERE tenant_id = $1 AND type = 'profile'")
            .bind(site.site.tenant)
            .execute(&site.app.db)
            .await
            .unwrap();
        sqlx::query(
            "UPDATE item_type SET settings = jsonb_set(settings, '{fields}', (SELECT \
               jsonb_agg(f) FROM jsonb_array_elements(settings->'fields') f \
               WHERE f->>'field_name' <> 'field_one')) WHERE type = 'profile'",
        )
        .execute(&site.app.db)
        .await
        .unwrap();
        let why = shared().await.expect_err("over links");
        assert!(why.contains("field_one"), "{why}");
        stores(&site, ada.profile, json!({})).await;
        shared().await.expect("nobody holds one");
    });
}

/// `person` saves `fields` over what their profile holds.
async fn save(site: &ProfileSite, person: &Person, fields: Value) -> Result<(), String> {
    let input = UpdateItem {
        title: None,
        status: None,
        promote: None,
        sticky: None,
        fields: Some(fields),
        log: None,
        stage_id: None,
        author_id: None,
        created: None,
    };
    let (items, by) = (site.app.state.items(), person.context());
    site.within(items.update(person.profile, input, &by))
        .await
        .map(|_| ())
        .map_err(|e| format!("{e:#}"))
}

/// A page of the site that everybody may open.
async fn page(site: &ProfileSite) -> Uuid {
    sqlx::query(
        "INSERT INTO site_item_type (tenant_id, type, label, plugin, settings, kind) \
         VALUES ($1, 'pfl_left', 'Page', 'core', '{\"fields\": []}', 'content')",
    )
    .bind(site.site.tenant)
    .execute(&site.app.db)
    .await
    .unwrap();
    sqlx::query_scalar(
        "INSERT INTO item (id, type, kind, title, author_id, status, created, changed, fields, \
                           item_group_id, stage_id, tenant_id) \
         SELECT i, 'pfl_left', 0, 'A page', $1, 1, 1, 1, '{}', i, $2, $3 \
         FROM gen_random_uuid() i RETURNING id",
    )
    .bind(Uuid::nil())
    .bind(trovato_kernel::models::stage::LIVE_STAGE_ID)
    .bind(site.site.tenant)
    .fetch_one(&site.app.db)
    .await
    .unwrap()
}

/// A save that was checked when the field was a link, and was overtaken while the link went
/// and a text field of the name was made, stores no link in it; nor does an old version of
/// a profile, or of its translation, that is brought back.
#[test]
fn a_save_checked_before_is_held_to_the_type_as_it_is() {
    run_test(async {
        let site = ProfileSite::shared_plain("pflrace").await;
        let (ada, bert) = (
            site.newcomer("pflrace").await,
            site.newcomer("pflrace").await,
        );
        add(&site, "field_one", "link").await.unwrap();
        let own = json!({ "settings": { "visibility": "public", "translatable": true } });
        site.redefine("field_one", own).await;
        let to = json!({ "field_one": { "target_item": page(&site).await, "title": TITLE } });
        let db = &site.app.db;

        // Bert had one, and has none now.
        save(&site, &bert, to.clone()).await.expect("a link");
        save(&site, &bert, json!({})).await.expect("none");
        let first: Uuid = sqlx::query_scalar(
            "SELECT id FROM item_revision WHERE item_id = $1 \
             AND fields -> 'field_one' ? 'target_item'",
        )
        .bind(bert.profile)
        .fetch_one(db)
        .await
        .expect("the version with the link");
        // And an old version of his translation has one.
        let words = common::translate(db, bert.profile, "it", "P", json!({})).await;
        let old: Uuid = sqlx::query_scalar(
            "INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, \
                                        tenant_id) \
             SELECT gen_random_uuid(), id, author_id, title, 1, $2, 1, tenant_id \
             FROM item WHERE id = $1 RETURNING id",
        )
        .bind(words)
        .bind(&to)
        .fetch_one(db)
        .await
        .unwrap();

        let saved = overtaken(save(&site, &ada, to.clone()), async {
            drops(&site, "field_one").await;
            let made = add(&site, "field_one", "text").await;
            made.expect("nobody has a link");
        });
        let why = saved.await.expect_err("a link in a text field");
        assert!(why.contains("cannot hold a link"), "{why}");

        let (items, by) = (site.app.state.items(), bert.context());
        let admin = trovato_kernel::tap::UserContext::administrator(
            bert.id,
            vec!["administer site".to_string()],
        );
        let back = site
            .within(items.revert_to_revision(bert.profile, first, &by))
            .await;
        assert!(back.is_err(), "an old version brings the link back");
        let back = items.revert_translation(bert.profile, "it", old, &admin);
        let back = site.within(back).await;
        assert!(back.is_err(), "an old translation brings the link back");
        let held: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM item WHERE COALESCE(host_id, id) = ANY($1) \
             AND fields -> 'field_one' ? 'target_item'",
        )
        .bind(vec![ada.profile, bert.profile])
        .fetch_one(db)
        .await
        .unwrap();
        assert_eq!(held, 0);
    });
}

/// A field that is made while a save under way puts a link under its name waits for the
/// save, and is refused.
#[test]
fn a_field_waits_for_the_save_under_way() {
    run_test(async {
        let (site, ada) = had_links("pflwaits", &["field_one"]).await;
        let site = Arc::new(site);
        let db = &site.app.db;
        let mut saving = db.begin().await.unwrap();
        let held = backend(&mut saving).await;
        sqlx::query("UPDATE item SET fields = $2 WHERE id = $1")
            .bind(ada.profile)
            .bind(json!({ "field_one": link() }))
            .execute(&mut *saving)
            .await
            .unwrap();
        let made = tokio::spawn({
            let site = site.clone();
            async move { add(&site, "field_one", "text").await }
        });
        let waits = waiter(db, &made, &[held], "FROM item p").await;
        saving.commit().await.unwrap();
        let why = made.await.unwrap().expect_err("over a link");
        assert!(why.contains(LEFT), "{why}");
        assert!(waits.is_some(), "it waits for the save");
    });
}
