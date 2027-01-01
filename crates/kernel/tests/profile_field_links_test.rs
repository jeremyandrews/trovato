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
        let site = ProfileSite::plain(label).await;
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
        sqlx::query("UPDATE item SET fields = fields || $2 WHERE id = $1")
            .bind(person.profile)
            .bind(fields)
            .execute(&self.site.app.db)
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
        let db = &world.site.app.db;
        // As this release stores one, and as another program may.
        sqlx::query(
            "INSERT INTO language (id, label, weight, is_default) \
             VALUES ('it', 'Italian', 1, false), ('fr', 'French', 2, false) \
             ON CONFLICT DO NOTHING",
        )
        .execute(db)
        .await
        .unwrap();
        let mut words = Vec::new();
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
            words.push(common::translate(db, world.ada.profile, language, "P", fields).await);
        }
        sqlx::query("UPDATE item SET tenant_id = $2 WHERE id = ANY($1)")
            .bind(&words)
            .bind(world.site.site.tenant)
            .execute(db)
            .await
            .unwrap();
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
