#![allow(clippy::unwrap_used, clippy::expect_used)]
//! A link field of a profile that names an item (BG11 part 14): a gather cannot ask who
//! may open the item while it chooses its rows, so there the field reads as empty for
//! everybody, an administrator too, as a comment's does (`comment_field_links_test`).
//!
//! Requires Postgres and Redis.

mod common;
#[path = "common/profile_site.rs"]
mod profile_site;

use std::collections::HashMap;

use common::run_test;
use profile_site::{Person, ProfileSite, manager, visitor};
use serde_json::{Value, json};
use trovato_kernel::gather::{FilterValue, QueryContext, QueryDefinition, QueryFilter};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::tap::UserContext;
use trovato_kernel::tenant_scope::{self, Scope};
use uuid::Uuid;

/// What the link to the item nobody may open says.
const SECRET: &str = "My secret draft";
/// What a link to an address says.
const AWAY: &str = "Away with you";
/// What other fields of a profile say, which are private, for members, and deleted.
const DIARY: &str = "Written for myself";
const PHONE: &str = "555-0147-88";
const GONE: &str = "Said in a field that is gone";
/// What a link under a deleted field says.
const LOST: &str = "My lost draft";
const TOPIC: &str = "0198c0de-0000-7000-8000-00000000c0de";

struct World {
    site: ProfileSite,
    /// Links to an item nobody but an administrator may open.
    ada: Person,
    /// Links to an address.
    bert: Person,
    /// An item of the site that nobody but an administrator may open.
    shut: Uuid,
}

fn link(name: &str, many: i64, shown: &str) -> Value {
    json!({ "field_name": name, "field_type": "Link", "label": name, "required": false,
            "cardinality": many, "settings": { "visibility": shown } })
}

impl World {
    async fn new(label: &str) -> Self {
        let site = ProfileSite::shared_plain(label).await;
        for (name, many) in [("field_site", 1), ("field_sites", -1), ("field_topics", -1)] {
            site.add_field(name, "public").await;
            if name != "field_topics" {
                site.redefine(name, link(name, many, "public")).await;
            }
        }
        sqlx::query(
            "INSERT INTO site_item_type (tenant_id, type, label, plugin, settings, kind) \
             VALUES ($1, 'pfl_page', 'Page', 'core', $2, 'content')",
        )
        .bind(site.site.tenant)
        .bind(json!({ "fields": [link("field_site", 1, "public")] }))
        .execute(&site.app.db)
        .await
        .unwrap();
        let types = site.app.state.content_types();
        site.within(types.reload_site(site.site.tenant))
            .await
            .unwrap();
        let (ada, bert) = (site.newcomer(label).await, site.newcomer(label).await);
        let world = Self {
            shut: content(&site, 0, json!({})).await,
            site,
            ada,
            bert,
        };
        world.holds(&world.ada, world.secret(SECRET)).await;
        let away = json!({ "uri": "https://example.com/", "title": AWAY });
        world.holds(&world.bert, away).await;
        world
    }

    fn secret(&self, title: &str) -> Value {
        json!({ "target_item": self.shut, "title": title })
    }

    /// `person`'s profile has `link`, alone and in a list.
    async fn holds(&self, person: &Person, link: Value) {
        let fields = json!({ "field_site": link, "field_sites": [link], "field_topics": [TOPIC] });
        self.stores(person, fields).await;
    }

    /// `person`'s profile has `fields` beside what it holds.
    async fn stores(&self, person: &Person, fields: Value) {
        sqlx::query("UPDATE item SET fields = fields || $2 WHERE id = $1")
            .bind(person.profile)
            .bind(fields)
            .execute(&self.site.app.db)
            .await
            .unwrap();
    }

    /// `person`'s profile holds `plain` and `more`, and nothing else.
    async fn replaces(&self, person: &Person, plain: &Value, more: Value) {
        sqlx::query("UPDATE item SET fields = $2::jsonb || $3 WHERE id = $1")
            .bind(person.profile)
            .bind(plain)
            .bind(more)
            .execute(&self.site.app.db)
            .await
            .unwrap();
    }

    /// The profiles have no field `name` any more.
    async fn drops(&self, name: &str) {
        let types = self.site.app.state.content_types();
        self.site
            .within(types.delete_field("profile", name))
            .await
            .expect("the field is deleted");
    }

    /// `ada`'s profile in Italian, with `fields`.
    async fn translates(&self, language: &str, fields: Value) {
        let db = &self.site.app.db;
        sqlx::query(
            "INSERT INTO language (id, label, weight, is_default) VALUES ($1, $2, 1, false) \
             ON CONFLICT DO NOTHING",
        )
        .bind(language)
        // By its name, which other tests on the suite's database read.
        .bind(if language == "fr" { "French" } else { "Italian" })
        .execute(db)
        .await
        .unwrap();
        let words = common::translate(db, self.ada.profile, language, "P", fields).await;
        sqlx::query("UPDATE item SET tenant_id = $2 WHERE id = $1")
            .bind(words)
            .bind(self.site.site.tenant)
            .execute(db)
            .await
            .unwrap();
    }

    /// A gather of `kinds` with `more`.
    fn definition(&self, kinds: &[&str], more: Value) -> QueryDefinition {
        let mut given = json!({ "base_table": "item", "kinds": kinds });
        for (key, value) in more.as_object().unwrap() {
            given[key] = value.clone();
        }
        serde_json::from_value(given).unwrap()
    }

    /// The rows `viewer` is given.
    async fn rows(
        &self,
        viewer: &UserContext,
        definition: &QueryDefinition,
        exposed: Value,
    ) -> Vec<Value> {
        let context = context(viewer);
        let found = self
            .site
            .within(self.site.app.state.gather().execute_definition(
                definition,
                &serde_json::from_value(json!({ "items_per_page": 50 })).unwrap(),
                1,
                serde_json::from_value(exposed).unwrap(),
                LIVE_STAGE_ID,
                &context,
            ))
            .await
            .unwrap();
        assert_eq!(found.total, found.items.len() as u64, "the total");
        found.items
    }

    /// Who may see what here: a visitor, who administers accounts, and everything.
    fn viewers(&self) -> [(&'static str, UserContext); 3] {
        let all = UserContext::administrator(Uuid::now_v7(), vec!["access content".into()]);
        [
            ("a visitor", visitor()),
            ("who administers accounts", manager()),
            ("an administrator", all),
        ]
    }
}

fn context(viewer: &UserContext) -> QueryContext {
    QueryContext {
        current_user_id: Some(viewer.id),
        viewer: Some(viewer.clone()),
        ..Default::default()
    }
}

/// A page of the site everybody may open, called `title`.
async fn titled(site: &ProfileSite, title: &str) {
    let page = content(site, 1, json!({})).await;
    sqlx::query("UPDATE item SET title = $2 WHERE id = $1")
        .bind(page)
        .bind(title)
        .execute(&site.app.db)
        .await
        .unwrap();
}

/// A content item of the site's own type with a link field of the profiles' name.
async fn content(site: &ProfileSite, status: i16, fields: Value) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO item (id, type, kind, title, author_id, status, created, changed, fields, \
                           item_group_id, stage_id, tenant_id) \
         SELECT i, 'pfl_page', 0, 'A page', $1, $2, 1, 1, $3, i, $4, $5 \
         FROM gen_random_uuid() i RETURNING id",
    )
    .bind(Uuid::nil())
    .bind(status)
    .bind(fields)
    .bind(LIVE_STAGE_ID)
    .bind(site.site.tenant)
    .fetch_one(&site.app.db)
    .await
    .unwrap()
}

fn by(field: &str, operator: &str, value: &str) -> Value {
    json!({ "field": format!("fields.{field}"), "operator": operator, "value": value })
}

/// Whose rows `rows` are, in their order.
fn ids(rows: &[Value], of: &str) -> Vec<String> {
    rows.iter()
        .map(|row| row[of].as_str().expect(of).to_string())
        .collect()
}

/// The row shows the link to who may open the item, in the column and in the whole of
/// the fields; a part of the link to nobody.
#[test]
fn a_row_shows_no_link_to_an_item_its_viewer_may_not_open() {
    run_test(async {
        let world = World::new("pflrow").await;
        let mut told = Vec::new();
        for (who, viewer) in world.viewers() {
            for (column, shows) in [
                (None, true),
                (Some("fields"), true),
                (Some("fields.field_site"), true),
                (Some("fields.field_sites"), true),
                (Some("fields.field_site.title"), false),
            ] {
                let fields: Vec<Value> = column
                    .iter()
                    .flat_map(|name| [json!({ "field_name": "id" }), json!({ "field_name": name })])
                    .collect();
                let definition = world.definition(&["profile"], json!({ "fields": fields }));
                let rows = world.rows(&viewer, &definition, json!({})).await;
                let all = json!(rows).to_string();
                assert!(all.contains(AWAY), "{who}, {column:?}: {all}");
                let seen = all.contains(SECRET) || all.contains(&world.shut.to_string());
                if seen != (shows && viewer.is_admin()) {
                    told.push(format!("{who}, {column:?}: {all}"));
                }
            }
        }
        assert!(told.is_empty(), "{told:#?}");
    });
}

/// Which rows are listed, how many, and their order say nothing of the link, whoever
/// asks: a filter of the gather's own or a visitor's, on the field or a part of it, for
/// profiles alone and among content, whose own links are found as before.
#[test]
fn no_filter_and_no_order_tells_of_a_link_to_an_item() {
    run_test(async {
        let world = World::new("pflsay").await;
        let page = content(
            &world.site,
            1,
            json!({ "field_site": world.secret(SECRET) }),
        )
        .await;
        let (ada, bert) = (
            world.ada.profile.to_string(),
            world.bert.profile.to_string(),
        );
        let shut = world.shut.to_string();
        let mut told = Vec::new();
        for (who, viewer) in world.viewers() {
            for kinds in [&["profile"][..], &["content", "profile"]] {
                for field in ["field_site", "field_site.title", "field_sites"] {
                    for value in [SECRET, &shut] {
                        let asked = by(field, "contains", value);
                        let mut open = asked.clone();
                        open["value"] = Value::Null;
                        open["exposed"] = json!(true);
                        let typed = json!({ format!("fields.{field}"): value });
                        for (filter, typed) in [(asked, json!({})), (open, typed)] {
                            let definition =
                                world.definition(kinds, json!({ "filters": [filter] }));
                            let rows = world.rows(&viewer, &definition, typed).await;
                            let mut found = ids(&rows, "id");
                            found.retain(|id| *id != page.to_string());
                            if !found.is_empty() {
                                told.push(format!("{who}, {kinds:?}: {filter} finds {found:?}"));
                            }
                            let content = kinds.contains(&"content") && field != "field_sites";
                            let titled = field != "field_site.title" || value == SECRET;
                            let listed = rows.len() - found.len();
                            assert_eq!(listed, usize::from(content && titled), "{who}: {filter}");
                        }
                    }
                }
            }
            for (operator, finds) in [("is_not_null", &bert), ("is_null", &ada)] {
                let asked = json!({ "field": "fields.field_site", "operator": operator,
                                    "value": null });
                let definition = world.definition(&["profile"], json!({ "filters": [asked] }));
                let mut found = ids(&world.rows(&viewer, &definition, json!({})).await, "id");
                found.retain(|id| *id == ada || *id == bert);
                if found != std::slice::from_ref(finds) {
                    told.push(format!("{who}: {operator} finds {found:?}"));
                }
            }
            let found = by("field_site", "contains", AWAY);
            let definition = world.definition(&["profile"], json!({ "filters": [found] }));
            let found = ids(&world.rows(&viewer, &definition, json!({})).await, "id");
            assert_eq!(
                found,
                std::slice::from_ref(&bert),
                "{who}: an address is found"
            );
            for field in ["field_site", "field_site.title", "field_sites"] {
                let sorts = json!([{ "field": format!("fields.{field}"), "direction": "asc" }]);
                let definition = world.definition(&["profile"], json!({ "sorts": sorts }));
                let mut orders = Vec::new();
                for title in ["Aaaa", "Zzzz"] {
                    world.holds(&world.ada, world.secret(title)).await;
                    orders.push(ids(
                        &world.rows(&viewer, &definition, json!({})).await,
                        "id",
                    ));
                }
                if orders[0] != orders[1] {
                    told.push(format!("{who}: the order by {field}: {orders:?}"));
                }
            }
            world.holds(&world.ada, world.secret(SECRET)).await;
        }
        assert!(told.is_empty(), "{told:#?}");
    });
}

/// What a filter offers: no link to an item, and no topic of who is found by one.
#[test]
fn the_choices_of_a_filter_have_no_link_to_an_item() {
    run_test(async {
        let world = World::new("pfloffer").await;
        // Nobody else has the topic.
        sqlx::query("UPDATE item SET fields = fields - 'field_topics' WHERE id = $1")
            .bind(world.bert.profile)
            .execute(&world.site.app.db)
            .await
            .unwrap();
        let gather = world.site.app.state.gather();
        let all: Vec<QueryFilter> = ["field_site", "field_topics"]
            .iter()
            .map(|name| {
                let mut filter = by(name, "equals", "");
                filter["exposed"] = json!(true);
                serde_json::from_value(filter).unwrap()
            })
            .collect();
        let stored = world.site.stored(&world.ada).await["field_site"].clone();
        let held: String = sqlx::query_scalar("SELECT ($1::jsonb)::text")
            .bind(&stored)
            .fetch_one(&world.site.app.db)
            .await
            .unwrap();
        let active = HashMap::from([(
            "fields.field_site".to_string(),
            FilterValue::String(held.clone()),
        )]);
        let mut told = Vec::new();
        for (who, viewer) in world.viewers() {
            let definition = world.definition(&["profile"], json!({}));
            let asked = world.site.within(async {
                let access = gather
                    .facet_access(&definition, &viewer, &[LIVE_STAGE_ID])
                    .await
                    .unwrap();
                let mut offered = Vec::new();
                for name in ["fields.field_site", "fields.field_sites"] {
                    let found = gather.fetch_distinct_values(name, "profile", &access).await;
                    offered.extend(found.unwrap().values.clone());
                }
                let mut topics = Vec::new();
                for item_type in ["profile", ""] {
                    for active in [&HashMap::new(), &active] {
                        let found = gather
                            .fetch_faceted_reachable_tag_ids(
                                "fields.field_topics",
                                item_type,
                                &all,
                                "fields.field_topics",
                                active,
                                &access,
                            )
                            .await;
                        topics.push((item_type, active.len(), found.unwrap().len()));
                    }
                }
                (offered, topics)
            });
            let (offered, topics) = asked.await;
            assert!(
                offered.iter().any(|o| o.contains(AWAY)),
                "{who}: {offered:?}"
            );
            if offered
                .iter()
                .any(|o| o.contains(SECRET) || o.contains(&world.shut.to_string()))
            {
                told.push(format!("{who} is offered {offered:?}"));
            }
            for (item_type, filters, found) in topics {
                if found != usize::from(filters == 0) {
                    told.push(format!(
                        "{who}: {found} topics of {item_type:?}, {filters} set"
                    ));
                }
            }
        }
        assert!(told.is_empty(), "{told:#?}");
    });
}

/// A background export, and a listing of every site.
#[test]
fn neither_an_export_nor_a_listing_of_every_site_finds_a_link_to_an_item() {
    run_test(async {
        let world = World::new("pflwide").await;
        let gather = world.site.app.state.gather();
        let mut told = Vec::new();
        for (who, viewer) in world.viewers() {
            for (what, more, rows) in [
                ("rows", json!({}), true),
                (
                    "chosen",
                    json!({ "filters": [by("field_site", "contains", SECRET)] }),
                    false,
                ),
            ] {
                let definition = world.definition(&["profile"], more);
                let context = context(&viewer);
                let window = world
                    .site
                    .within(async {
                        let plan = gather.prepare_export(&definition, &context).await.unwrap();
                        gather.export_window(&plan, None, 50).await.unwrap()
                    })
                    .await;
                assert!(!rows || !window.rows.is_empty(), "{who}: {what}");
                let all = json!(window.rows).to_string();
                let may = rows && viewer.is_admin();
                if all.contains(SECRET) != may || (!rows && !window.rows.is_empty()) {
                    told.push(format!("{who}: an export's {what}: {all}"));
                }
            }
            let network = Scope {
                tenant: DEFAULT_TENANT_ID,
                network_host: true,
            };
            for field in ["field_site", "field_sites"] {
                let wide = world.definition(
                    &["profile"],
                    json!({ "network_wide": true,
                            "filters": [by(field, "contains", &world.shut.to_string())] }),
                );
                let found = tenant_scope::scope(
                    network,
                    Box::pin(gather.execute_definition(
                        &wide,
                        &serde_json::from_value(json!({ "items_per_page": 50 })).unwrap(),
                        1,
                        HashMap::new(),
                        LIVE_STAGE_ID,
                        &context(&viewer),
                    )),
                )
                .await
                .unwrap();
                if found.total != 0 {
                    told.push(format!("{who}: {field} on every site: {:?}", found.items));
                }
            }
        }
        assert!(told.is_empty(), "{told:#?}");
    });
}

/// The words of a profile in another language say nothing of a link of the profile's.
#[test]
fn a_translation_of_a_profile_tells_nothing_of_its_links() {
    run_test(async {
        let world = World::new("pflwords").await;
        // As this release stores one, and as another program may.
        for (language, fields) in [
            (
                "it",
                json!({ "_words": { "field_site": { "title": SECRET } } }),
            ),
            (
                "fr",
                json!({ "field_site": world.secret(SECRET),
                    "field_sites": [world.secret(SECRET)] }),
            ),
        ] {
            world.translates(language, fields).await;
        }
        let mut told = Vec::new();
        for (who, viewer) in world.viewers() {
            for field in [
                "_words.field_site.title",
                "field_site",
                "field_site.title",
                "field_sites",
            ] {
                let chosen = json!({ "filters": [by(field, "contains", SECRET)] });
                let definition = world.definition(&["translation"], chosen);
                let rows = world.rows(&viewer, &definition, json!({})).await;
                if !rows.is_empty() {
                    told.push(format!("{who}: chosen by {field}: {rows:?}"));
                }
                let fields = json!({ "fields": [{ "field_name": "id" },
                    { "field_name": format!("fields.{field}"), "label": "told" }] });
                let definition = world.definition(&["translation"], fields);
                let rows = world.rows(&viewer, &definition, json!({})).await;
                assert_eq!(rows.len(), 2, "{who}: {rows:?}");
                let all = json!(rows).to_string();
                if !viewer.is_admin() && all.contains(SECRET) {
                    told.push(format!("{who}: {field} in a row: {all}"));
                }
            }
            let definition = world.definition(&["translation"], json!({}));
            let all = json!(world.rows(&viewer, &definition, json!({})).await).to_string();
            if !viewer.is_admin() && (all.contains(SECRET) || all.contains(&world.shut.to_string()))
            {
                told.push(format!("{who}: a whole row: {all}"));
            }
        }
        assert!(told.is_empty(), "{told:#?}");
    });
}

/// What an include of a listing of profiles may be matched on is what a filter of it
/// could read: no link to an item, for nobody, and no field its viewer is not shown. A
/// page that is called what such a value says would tell of it by being listed beside
/// the person. An address is matched, and a field by who is shown it.
#[test]
fn no_include_is_matched_on_a_link_to_an_item_or_a_hidden_field() {
    run_test(async {
        let world = World::new("pflinc").await;
        world.site.add_field("field_diary", "private").await;
        world.site.add_field("field_phone", "members").await;
        world.site.add_field("field_gone", "public").await;
        for (field, value) in [
            ("field_diary", DIARY),
            ("field_phone", PHONE),
            ("field_gone", GONE),
        ] {
            world.stores(&world.ada, json!({ field: value })).await;
        }
        world.drops("field_gone").await;
        let words = json!({ "_words": { "field_site": { "title": SECRET } },
                    "field_site": world.secret(SECRET) });
        world.translates("it", words).await;
        let shut = world.shut.to_string();
        let listed = world.site.stored(&world.ada).await["field_sites"].clone();
        let as_text: String = sqlx::query_scalar("SELECT ($1::jsonb)::text")
            .bind(&listed)
            .fetch_one(&world.site.app.db)
            .await
            .unwrap();
        let listed = listed.to_string();
        for title in [
            SECRET,
            AWAY,
            DIARY,
            PHONE,
            GONE,
            &shut,
            &listed,
            &as_text,
            &world.ada.name,
        ] {
            titled(&world.site, title).await;
        }
        sqlx::query("UPDATE item SET author_id = $2 WHERE title = $1 AND type = 'pfl_page'")
            .bind(&world.ada.name)
            .bind(world.ada.id)
            .execute(&world.site.app.db)
            .await
            .unwrap();
        let pages = json!({ "base_table": "item", "item_type": "pfl_page",
                            "fields": [{ "field_name": "id" }, { "field_name": "title" }] });
        let id = json!({ "field_name": "id" });
        let column = |name: &str, label: &str| {
            let name = format!("fields.{name}");
            json!([id, { "field_name": "author_id" }, { "field_name": name, "label": label }])
        };
        let whole = json!([id, { "field_name": "author_id" }, { "field_name": "fields" }]);
        let mut wrong = Vec::new();
        for (who, viewer) in world.viewers() {
            let trusted = who != "a visitor";
            for (fields, parent, ada, bert) in [
                (json!([]), "fields.field_site.title", None, Some(AWAY)),
                (json!([]), "fields.field_site.target_item", None, None),
                (json!([]), "fields.field_sites", None, None),
                (json!([]), "fields.field_gone", None, None),
                (
                    json!([]),
                    "fields.field_diary",
                    trusted.then_some(DIARY),
                    None,
                ),
                (
                    json!([]),
                    "fields.field_phone",
                    trusted.then_some(PHONE),
                    None,
                ),
                (whole.clone(), "fields.field_site.title", None, Some(AWAY)),
                (
                    whole.clone(),
                    "fields.field_diary",
                    trusted.then_some(DIARY),
                    None,
                ),
                (
                    column("field_site", "fields"),
                    "fields.title",
                    None,
                    Some(AWAY),
                ),
                (column("field_site.title", "told"), "told", None, Some(AWAY)),
                (column("field_site.target_item", "told"), "told", None, None),
                (column("field_sites", "told"), "told", None, None),
                (column("field_gone", "told"), "told", None, None),
                (
                    column("field_diary", "told"),
                    "told",
                    trusted.then_some(DIARY),
                    None,
                ),
            ] {
                let found = json!({ "found": { "definition": pages, "parent_field": parent,
                                               "child_field": "title", "singular": false } });
                let listed = json!({ "fields": fields, "includes": found });
                let inner = world.definition(&["profile"], listed.clone());
                let above = json!({ "fields": [{ "field_name": "author_id" }],
                    "filters": [{ "field": "title", "operator": "equals",
                                  "value": world.ada.name }],
                    "includes": { "said": { "definition": inner, "parent_field": "author_id",
                                            "child_field": "author_id", "singular": false } } });
                let rows = world.rows(&viewer, &inner, json!({})).await;
                let above = world.definition(&["content"], above);
                let under = world.rows(&viewer, &above, json!({})).await;
                let under = under[0]["said"].as_array().unwrap();
                let of = |rows: &[Value], person: &Person| {
                    let row = rows.iter().find(|r| r["id"] == json!(person.profile));
                    let row = row.unwrap_or_else(|| panic!("{} is not in {rows:?}", person.name));
                    ids(row["found"].as_array().expect("an include"), "title")
                };
                for (how, found, expected) in [
                    ("ada", of(&rows, &world.ada), ada),
                    ("bert", of(&rows, &world.bert), bert),
                    ("ada, one level down", of(under, &world.ada), ada),
                ] {
                    let expected: Vec<&str> = expected.into_iter().collect();
                    if found != expected {
                        wrong.push(format!("{who}: {how} by {parent} of {fields}: {found:?}"));
                    }
                }
            }
            // The words of a profile in another language, as rows.
            for (fields, parent) in [
                (json!([]), "fields.field_site.title"),
                (json!([]), "fields._words.field_site.title"),
                (column("_words.field_site.title", "told"), "told"),
            ] {
                let found = json!({ "found": { "definition": pages, "parent_field": parent,
                                               "child_field": "title", "singular": false } });
                let listed = json!({ "fields": fields, "includes": found });
                let definition = world.definition(&["translation"], listed);
                let rows = world.rows(&viewer, &definition, json!({})).await;
                let found: Vec<&Value> = rows.iter().map(|r| &r["found"]).collect();
                if found != [&json!([])] {
                    wrong.push(format!("{who}: a translation by {parent}: {found:?}"));
                }
            }
            // People matched to the page that says what their profile does.
            for (title, child, finds) in [
                (SECRET, "fields.field_site.title", 0),
                (GONE, "fields.field_gone", 0),
                (DIARY, "fields.field_diary", usize::from(trusted)),
                (AWAY, "fields.field_site.title", 1),
            ] {
                let people = world.definition(&["profile"], json!({}));
                let above = json!({ "item_type": "pfl_page",
                    "filters": [{ "field": "title", "operator": "equals", "value": title }],
                    "includes": { "found": { "definition": people, "parent_field": "title",
                                             "child_field": child, "singular": false } } });
                let above = world.definition(&["content"], above);
                let rows = world.rows(&viewer, &above, json!({})).await;
                let found = rows[0]["found"].as_array().unwrap().len();
                if found != finds {
                    wrong.push(format!("{who}: {found} people by {child}"));
                }
            }
        }
        assert!(wrong.is_empty(), "matched: {wrong:#?}");
    });
}

/// The whole of a profile's fields, in an order or a filter, reads as empty where it
/// holds a link to an item or a value left under no field. A profile without them is
/// found and ordered by its fields, for who could before.
#[test]
fn the_whole_of_a_profiles_fields_tells_of_no_link_and_nothing_left() {
    run_test(async {
        let world = World::new("pflall").await;
        world.site.add_field("field_free", "public").await;
        world.site.add_field("field_left", "public").await;
        world.drops("field_left").await;
        let plain: Value = json!({ "notify_email": true });
        let says = |name: &str, word: &str| match name {
            "field_site" => json!({ "field_site": world.secret(word) }),
            "field_sites" => json!({ "field_sites": [world.secret(word)] }),
            name => json!({ name: word }),
        };
        let mut told = Vec::new();
        for (name, tells) in [
            ("field_site", false),
            ("field_sites", false),
            ("field_left", false),
            ("field_free", true),
        ] {
            let mut orders: Vec<Vec<Vec<String>>> = Vec::new();
            for word in ["aaaa", "zzzz"] {
                for (person, word) in [(&world.ada, word), (&world.bert, "mmmm")] {
                    world.replaces(person, &plain, says(name, word)).await;
                }
                let mut each = Vec::new();
                for (_, viewer) in world.viewers() {
                    for field in ["fields", "filter_values"] {
                        let sorts = json!([{ "field": field, "direction": "asc" }]);
                        let definition = world.definition(&["profile"], json!({ "sorts": sorts }));
                        each.push(ids(
                            &world.rows(&viewer, &definition, json!({})).await,
                            "id",
                        ));
                    }
                }
                orders.push(each);
            }
            let guess = world.site.stored(&world.ada).await;
            for (at, (who, viewer)) in world.viewers().into_iter().enumerate() {
                let trusted = who != "a visitor";
                if (orders[0][2 * at] != orders[1][2 * at]) != (tells && trusted) {
                    told.push(format!("{who}: the order by {name}"));
                }
                if !tells && orders[0][2 * at + 1] != orders[1][2 * at + 1] {
                    told.push(format!("{who}: the order of the copy by {name}"));
                }
                let asked = json!({ "field": "fields", "operator": "equals", "value": null,
                                    "exposed": true });
                let definition = world.definition(&["profile"], json!({ "filters": [asked] }));
                let typed = json!({ "fields": guess.to_string() });
                let found = world.rows(&viewer, &definition, typed).await.len();
                if found != usize::from(tells && trusted) {
                    told.push(format!("{who}: a guess of {name} finds {found}"));
                }
            }
        }
        assert!(told.is_empty(), "told: {told:#?}");
    });
}

/// What a profile holds under a name its type no longer has a field for went with the
/// field for everybody, the person and an administrator too: no row, filter, order,
/// choice or export has it, on the site or in a listing of every site. The kernel's own
/// values stay, and so does what the person's own download says.
#[test]
fn what_is_left_of_a_deleted_field_is_shown_to_nobody() {
    run_test(async {
        let world = World::new("pflgone").await;
        let site = &world.site;
        site.add_field("field_gone", "public").await;
        site.add_field("field_ref", "public").await;
        site.redefine("field_ref", link("field_ref", 1, "public"))
            .await;
        let left = json!({ "field_gone": GONE, "field_ref": world.secret(LOST) });
        world.stores(&world.ada, left).await;
        let other = json!({ "field_gone": "mmmm", "field_ref": world.secret("mmmm") });
        world.stores(&world.bert, other).await;
        // Another site has a field of the name still, for its own people alone.
        let elsewhere = ProfileSite::shared_plain("pflhas").await;
        elsewhere.add_field("field_gone", "public").await;
        let says = |text: &str| text.contains(GONE) || text.contains(LOST);
        let gather = site.app.state.gather();
        let mut told = Vec::new();
        for declared in [true, false] {
            if !declared {
                world.drops("field_gone").await;
                world.drops("field_ref").await;
            }
            let mut viewers = world.viewers().to_vec();
            viewers.push(("the person", world.ada.context()));
            for (who, viewer) in viewers {
                let all = world.definition(&["profile"], json!({}));
                let rows = world.rows(&viewer, &all, json!({})).await;
                // While there is a field it is shown, which the rest is measured by.
                if says(&json!(rows).to_string()) != declared {
                    told.push(format!("{who}, {declared}: a whole row"));
                }
                let keeps = rows.iter().find(|r| r["id"] == json!(world.ada.profile));
                let keeps = keeps.unwrap()["fields"].get("notify_email").is_some();
                assert_eq!(keeps, who != "a visitor", "{who}: the kernel's own");
                for name in ["field_gone", "field_ref", "field_ref.title"] {
                    let fields = json!([{ "field_name": "id" },
                        { "field_name": format!("fields.{name}"), "label": "told" }]);
                    let definition = world.definition(&["profile"], json!({ "fields": fields }));
                    let rows = world.rows(&viewer, &definition, json!({})).await;
                    if !declared && says(&json!(rows).to_string()) {
                        told.push(format!("{who}: the column {name}"));
                    }
                }
                if declared {
                    continue;
                }
                for (name, value) in [
                    ("field_gone", GONE),
                    ("field_ref", LOST),
                    ("field_ref.title", LOST),
                ] {
                    let chosen = json!({ "filters": [by(name, "contains", value)] });
                    let chosen = world.definition(&["profile"], chosen);
                    if !world.rows(&viewer, &chosen, json!({})).await.is_empty() {
                        told.push(format!("{who}: chosen by {name}"));
                    }
                    let window = site
                        .within(async {
                            let context = context(&viewer);
                            let plan = gather.prepare_export(&chosen, &context).await.unwrap();
                            gather.export_window(&plan, None, 50).await.unwrap()
                        })
                        .await;
                    if !window.rows.is_empty() {
                        told.push(format!("{who}: an export chosen by {name}"));
                    }
                    let sorts = json!([{ "field": format!("fields.{name}"), "direction": "asc" }]);
                    let sorted = world.definition(&["profile"], json!({ "sorts": sorts }));
                    let early = json!({ "field_gone": "aaaa", "field_ref": world.secret("aaaa") });
                    world.stores(&world.ada, early).await;
                    let before = ids(&world.rows(&viewer, &sorted, json!({})).await, "id");
                    let last = json!({ "field_gone": "zzzz", "field_ref": world.secret("zzzz") });
                    world.stores(&world.ada, last).await;
                    let after = ids(&world.rows(&viewer, &sorted, json!({})).await, "id");
                    let first = json!({ "field_gone": GONE, "field_ref": world.secret(LOST) });
                    world.stores(&world.ada, first).await;
                    if before != after {
                        told.push(format!("{who}: the order by {name}"));
                    }
                    let offered = site
                        .within(async {
                            let access = gather
                                .facet_access(&all, &viewer, &[LIVE_STAGE_ID])
                                .await
                                .unwrap();
                            let name = format!("fields.{name}");
                            let found = gather.fetch_distinct_values(&name, "profile", &access);
                            found.await.unwrap().values.clone()
                        })
                        .await;
                    if !offered.is_empty() {
                        told.push(format!("{who}: {name} offers {offered:?}"));
                    }
                }
                let network = Scope {
                    tenant: DEFAULT_TENANT_ID,
                    network_host: true,
                };
                for more in [
                    json!({ "filters": [{ "field": "author_id", "operator": "equals",
                                          "value": world.ada.id }] }),
                    json!({ "filters": [by("field_gone", "contains", GONE)] }),
                ] {
                    let mut wide = world.definition(&["profile"], more);
                    wide.network_wide = true;
                    let context = context(&viewer);
                    let page = serde_json::from_value(json!({})).unwrap();
                    let found = tenant_scope::scope(
                        network,
                        gather.execute_definition(
                            &wide,
                            &page,
                            1,
                            HashMap::new(),
                            LIVE_STAGE_ID,
                            &context,
                        ),
                    )
                    .await
                    .unwrap();
                    let chosen = found
                        .items
                        .iter()
                        .any(|_| wide.filters[0].field != "author_id");
                    if chosen || says(&json!(found.items).to_string()) {
                        told.push(format!("{who}: every site: {:?}", found.items));
                    }
                }
            }
        }
        let (_, _, page) = site
            .get(&world.ada.cookies, &format!("/user/{}", world.ada.id))
            .await;
        if says(&page) {
            told.push("the person's own page".to_string());
        }
        let download = "/user/data-export.json";
        let (_, _, own) = site.get(&world.ada.cookies, download).await;
        assert!(
            own.contains(GONE),
            "what is stored is in the person's download"
        );
        assert!(told.is_empty(), "{told:#?}");
    });
}

/// A translation of a profile shows of each field what the profile itself would show the
/// same viewer, whoever wrote the words: nothing of a field that was deleted, a limited
/// one to who passes the limit, a private one to the person. So too where its values
/// match an include, and in a listing of every site, by the site the profile is on.
#[test]
fn a_translation_shows_what_its_profile_would() {
    run_test(async {
        let world = World::new("pflwords").await;
        let site = &world.site;
        let says: [(&str, &str, &[&str]); 5] = [
            ("field_open", "public", &["all"]),
            ("field_members", "members", &["in"]),
            ("field_shut", "private", &["own", "trusted", "admin"]),
            ("field_limited", "public", &["admin"]),
            ("field_gone", "public", &[]),
        ];
        let word = |name: &str| format!("Zegt {name}");
        for (name, visibility, _) in says {
            site.add_field(name, visibility).await;
            titled(site, &word(name)).await;
        }
        let limit = json!({ "view": true });
        let types = site.app.state.content_types();
        site.within(types.set_field_setting("profile", "field_limited", "access", limit))
            .await
            .unwrap();
        let words: serde_json::Map<String, Value> = says
            .iter()
            .map(|(name, _, _)| ((*name).to_string(), json!(word(name))))
            .collect();
        world.translates("it", Value::Object(words)).await;
        // Who wrote the words is not who they are about.
        let id: Uuid =
            sqlx::query_scalar("UPDATE item SET author_id = $2 WHERE host_id = $1 RETURNING id")
                .bind(world.ada.profile)
                .bind(world.bert.id)
                .fetch_one(&site.app.db)
                .await
                .unwrap();
        world.drops("field_gone").await;

        let [_, (_, manager), (_, admin)] = world.viewers();
        let mut wrong = Vec::new();
        for (who, viewer, is) in [
            ("a visitor", visitor(), &["all"][..]),
            ("who wrote them", world.bert.context(), &["all", "in"]),
            ("the person", world.ada.context(), &["all", "in", "own"]),
            (
                "who administers accounts",
                manager.clone(),
                &["all", "in", "trusted"],
            ),
            ("an administrator", admin.clone(), &["all", "in", "admin"]),
        ] {
            let item = site.app.state.items().load(id).await.unwrap().unwrap();
            for (name, _, to) in says {
                let shown = is.iter().any(|i| to.contains(i));
                let mut check = |how: &str, found: bool| {
                    if found != shown {
                        wrong.push(format!("{who}: {how} of {name}: {found}"));
                    }
                };
                let items = site.app.state.items();
                let names = [name.to_string()];
                let open = site.within(items.accessible_fields_of(&viewer, &item, &names, "view"));
                check("the item", !open.await.is_empty());
                let whole = json!([{ "field_name": "id" }, { "field_name": "fields" }]);
                let column = json!([{ "field_name": "id" },
                    { "field_name": format!("fields.{name}"), "label": "told" }]);
                for (how, fields, parent) in [
                    ("a row", json!([]), format!("fields.{name}")),
                    ("the column of all", whole, format!("fields.{name}")),
                    ("a column", column, "told".to_string()),
                ] {
                    let pages = json!({ "item_type": "pfl_page", "base_table": "item",
                        "fields": [{ "field_name": "title" }] });
                    let found = json!({ "found": { "definition": pages, "parent_field": parent,
                                                   "child_field": "title", "singular": false } });
                    let listed = json!({ "fields": fields, "includes": found });
                    let listed = world.definition(&["translation"], listed);
                    let mut rows = world.rows(&viewer, &listed, json!({})).await;
                    assert_eq!(rows.len(), 1, "{who}: {rows:?}");
                    let found = rows[0].as_object_mut().unwrap().remove("found").unwrap();
                    check(how, rows[0].to_string().contains(&word(name)));
                    let matched = !found.as_array().unwrap().is_empty();
                    check(&format!("an include by {how}"), matched);
                }
            }
        }
        // On the network, where the types that are read are the main site's.
        for (who, viewer) in [
            ("who administers accounts", manager),
            ("the network's", admin),
        ] {
            let all = json!({ "filters": [{ "field": "id", "operator": "equals", "value": id }] });
            let mut wide = world.definition(&["translation"], all);
            wide.network_wide = true;
            let context = context(&viewer);
            let page = serde_json::from_value(json!({})).unwrap();
            let gather = site.app.state.gather();
            let found = tenant_scope::scope(
                Scope {
                    tenant: DEFAULT_TENANT_ID,
                    network_host: true,
                },
                gather.execute_definition(&wide, &page, 1, HashMap::new(), LIVE_STAGE_ID, &context),
            )
            .await
            .unwrap();
            let text = json!(found.items).to_string();
            for (name, _, _) in says {
                let shown = viewer.is_admin() && name != "field_gone";
                if text.contains(&word(name)) != shown {
                    wrong.push(format!("{who}: every site's: {name}: {text}"));
                }
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    });
}

/// A value shaped as a link to an item, under a field that is no link, as of a field that
/// was made again with another type, is as none to everybody: nothing of it is in a row
/// or on a page.
#[test]
fn a_link_under_a_field_that_is_none_is_shown_to_nobody() {
    run_test(async {
        let world = World::new("pflodd").await;
        let names = ["field_word", "field_words"];
        for name in names {
            world.site.add_field(name, "public").await;
        }
        let odd = json!({ "field_word": world.secret(SECRET),
                          "field_words": [world.secret(SECRET)] });
        world
            .holds(
                &world.ada,
                json!({ "uri": "https://example.com/", "title": AWAY }),
            )
            .await;
        world.stores(&world.ada, odd.clone()).await;
        world
            .stores(&world.bert, json!({ "field_word": "Plain" }))
            .await;
        world.translates("it", odd).await;
        let says = |text: &str| text.contains(SECRET) || text.contains(&world.shut.to_string());
        let mut told = Vec::new();
        let mut viewers = world.viewers().to_vec();
        viewers.push(("the person", world.ada.context()));
        for (who, viewer) in viewers {
            for kind in ["profile", "translation"] {
                for column in [
                    None,
                    Some("fields"),
                    Some("fields.field_word"),
                    Some("fields.field_words"),
                ] {
                    let fields: Vec<Value> = column
                        .iter()
                        .flat_map(|name| {
                            [json!({ "field_name": "id" }), json!({ "field_name": name })]
                        })
                        .collect();
                    let definition = world.definition(&[kind], json!({ "fields": fields }));
                    let rows = world.rows(&viewer, &definition, json!({})).await;
                    let text = json!(rows).to_string();
                    if says(&text) {
                        told.push(format!("{who}: {kind}, {column:?}: {text}"));
                    }
                    let plain = kind == "translation" || column == Some("fields.field_words");
                    assert!(plain || text.contains("Plain"), "{who}, {column:?}: {text}");
                }
            }
        }
        for path in [
            format!("/user/{}", world.ada.id),
            format!("/it/user/{}", world.ada.id),
        ] {
            let (_, _, page) = world.site.get(&world.ada.cookies, &path).await;
            assert!(page.contains(AWAY), "{path}: {page}");
            if says(&page) {
                told.push(path);
            }
        }
        assert!(told.is_empty(), "{told:#?}");
    });
}
