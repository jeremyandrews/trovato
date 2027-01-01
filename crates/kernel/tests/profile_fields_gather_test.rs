#![allow(clippy::unwrap_used, clippy::expect_used)]
//! What a gather of profiles says of a field to whom it is shown, and to whom it is
//! not: by its rows and their number, their order, the values a filter offers, and
//! the same of a translation (BG11 part 14).
//!
//! `profile_gather_shapes_test` asks the same of every shape a gather can have.
//!
//! Requires Postgres and Redis.

mod common;
#[path = "common/profile_site.rs"]
mod profile_site;

use std::collections::HashMap;

use common::run_test;
use profile_site::{FIELDS, Person, ProfileSite, manager, member, visitor};
use serde_json::{Value, json};
use trovato_kernel::gather::{QueryContext, QueryDefinition};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

/// Three people whose fields all hold "a…", "b…" and "c…": Ada, Bert and Cleo.
struct World {
    site: ProfileSite,
    people: [Person; 3],
}

impl World {
    async fn new(label: &str) -> Self {
        let site = ProfileSite::shared(label).await;
        let mut people = Vec::new();
        for letter in ["a", "b", "c"] {
            let person = site.newcomer(label).await;
            let holds: serde_json::Map<String, Value> = FIELDS
                .iter()
                .map(|(name, _)| ((*name).to_string(), json!(format!("{letter} {name}"))))
                .collect();
            site.tell(&person, Value::Object(holds)).await;
            people.push(person);
        }
        Self {
            site,
            people: people.try_into().ok().unwrap(),
        }
    }

    fn definition(&self, more: Value) -> QueryDefinition {
        let ids: Vec<Uuid> = self.people.iter().map(|p| p.id).collect();
        let mut given = json!({ "base_table": "item", "kinds": ["profile"],
            "filters": [{ "field": "author_id", "operator": "in", "value": ids }] });
        for (key, value) in more.as_object().unwrap() {
            match key.as_str() {
                "filters" => given["filters"]
                    .as_array_mut()
                    .unwrap()
                    .extend(value.as_array().unwrap().clone()),
                _ => given[key] = value.clone(),
            }
        }
        serde_json::from_value(given).unwrap()
    }

    /// Who is listed, by the place among the three, and the total.
    async fn listed(&self, viewer: &UserContext, more: Value, exposed: Value) -> (String, u64) {
        let context = QueryContext {
            current_user_id: Some(viewer.id),
            viewer: Some(viewer.clone()),
            ..Default::default()
        };
        let definition = self.definition(more);
        let result = self
            .site
            .within(self.site.app.state.gather().execute_definition(
                &definition,
                &serde_json::from_value(json!({ "items_per_page": 50 })).unwrap(),
                1,
                serde_json::from_value(exposed).unwrap(),
                LIVE_STAGE_ID,
                &context,
            ))
            .await
            .unwrap();
        let place = |row: &Value| {
            let id = row["author_id"].as_str().unwrap();
            let at = self.people.iter().position(|p| p.id.to_string() == id);
            ["a", "b", "c"][at.unwrap()]
        };
        (result.items.iter().map(place).collect(), result.total)
    }

    /// The values a filter on `field` offers `viewer`.
    async fn offered(&self, viewer: &UserContext, field: &str) -> Vec<String> {
        let gather = self.site.app.state.gather();
        self.site
            .within(async {
                let access = gather
                    .facet_access(&self.definition(json!({})), viewer, &[LIVE_STAGE_ID])
                    .await
                    .unwrap();
                let found = gather
                    .fetch_distinct_values(field, "profile", &access)
                    .await
                    .unwrap();
                found.values.clone()
            })
            .await
    }

    /// Each sort of viewer, with the fields they are shown of Bert.
    fn viewers(&self) -> [(&'static str, UserContext, &'static [&'static str]); 4] {
        [
            ("a visitor", visitor(), &["field_town"]),
            ("a member", member(), &["field_town", "field_phone"]),
            (
                "Ada",
                self.people[0].context(),
                &["field_town", "field_phone"],
            ),
            (
                "who administers accounts",
                manager(),
                &["field_town", "field_phone", "field_diary"],
            ),
        ]
    }
}

#[test]
fn a_filter_finds_by_a_field_who_is_shown_it() {
    run_test(async {
        let world = World::new("pggfilter").await;
        for (who, viewer, shown) in world.viewers() {
            for (field, _) in FIELDS {
                let sees = shown.contains(&field);
                for (letter, own) in [("a", who == "Ada"), ("b", false)] {
                    let expected = match sees || own {
                        true => (letter.to_string(), 1),
                        false => (String::new(), 0),
                    };
                    let value = format!("{letter} {field}");
                    let name = format!("fields.{field}");
                    let fixed = json!({ "filters": [
                        { "field": name, "operator": "equals", "value": value }] });
                    let got = world.listed(&viewer, fixed, json!({})).await;
                    assert_eq!(got, expected, "{who}: {name} is {value}");
                }
                // One a visitor sets: denied, it is ignored for everybody alike.
                let more = json!({ "filters": [{ "field": format!("fields.{field}"),
                    "operator": "equals", "value": null, "exposed": true }] });
                let set = |value: String| json!({ format!("fields.{field}"): value });
                let (one, _) = world
                    .listed(&viewer, more.clone(), set(format!("b {field}")))
                    .await;
                let (none, _) = world
                    .listed(&viewer, more, set("nobody's".to_string()))
                    .await;
                assert_eq!(one == "b" && none.is_empty(), sees, "{who}: {field}");
                assert!(sees || one == none, "{who}: {field}: {one} and {none}");
            }
        }
    });
}

#[test]
fn an_order_by_a_field_is_told_to_who_is_shown_it() {
    run_test(async {
        let world = World::new("pggorder").await;
        for (who, viewer, shown) in world.viewers() {
            for (field, _) in FIELDS {
                let by = |direction: &str| {
                    json!({ "sorts": [
                    { "field": format!("fields.{field}"), "direction": direction }] })
                };
                let up = world.listed(&viewer, by("asc"), json!({})).await;
                let down = world.listed(&viewer, by("desc"), json!({})).await;
                if shown.contains(&field) {
                    assert_eq!(up, ("abc".to_string(), 3), "{who}: {field}");
                    assert_eq!(down, ("cba".to_string(), 3), "{who}: {field}");
                } else {
                    assert_eq!(up, down, "{who}: {field}");
                }
            }
            // One hidden field among them hides what an open one would say of it.
            let both = json!({
                "filters": [
                { "field": "fields.field_town", "operator": "equals", "value": "b field_town" },
                { "field": "fields.field_diary", "operator": "equals", "value": "b field_diary" }] });
            let found = world.listed(&viewer, both, json!({})).await;
            let all = shown.len() == 3;
            assert_eq!(found.1, u64::from(all), "{who}: {found:?}");
        }
    });
}

#[test]
fn a_filter_offers_the_values_of_a_field_to_who_is_shown_it() {
    run_test(async {
        let world = World::new("pggoffer").await;
        for (who, viewer, shown) in world.viewers() {
            for (field, _) in FIELDS {
                let offered = world.offered(&viewer, &format!("fields.{field}")).await;
                let every = ["a", "b", "c"].map(|l| format!("{l} {field}"));
                let expected = match shown.contains(&field) {
                    true => every.to_vec(),
                    false if who == "Ada" => every[..1].to_vec(),
                    false => Vec::new(),
                };
                assert_eq!(offered, expected, "{who}: {field}");
            }
        }
        // What changed is offered no more, at once: the value, and the visibility.
        let [ada, bert, _] = &world.people;
        world
            .site
            .tell(bert, json!({ "field_town": "x field_town" }))
            .await;
        let offered = world.offered(&visitor(), "fields.field_town").await;
        assert_eq!(offered, ["a field_town", "c field_town", "x field_town"]);
        let block = trovato_kernel::models::UpdateUser {
            status: Some(0),
            ..Default::default()
        };
        let users = world.site.app.state.users();
        let by = UserContext::administrator(ada.id, Vec::new());
        world
            .site
            .within(users.update(bert.id, block, &by))
            .await
            .unwrap();
        let offered = world.offered(&visitor(), "fields.field_town").await;
        assert_eq!(offered, ["a field_town", "c field_town"]);
        world
            .site
            .show_to("field_town", json!("private"))
            .await
            .unwrap();
        let offered = world.offered(&visitor(), "fields.field_town").await;
        assert_eq!(offered, Vec::<String>::new());
        world
            .site
            .show_to("field_diary", json!("public"))
            .await
            .unwrap();
        let offered = world.offered(&visitor(), "fields.field_diary").await;
        assert_eq!(offered, ["a field_diary", "c field_diary"]);
    });
}

/// The words of a profile in another language, by the rule of the profile's field.
#[test]
fn a_translation_is_found_by_the_fields_its_profile_shows() {
    run_test(async {
        let world = World::new("pggwords").await;
        let bert = &world.people[1];
        let fields: HashMap<&str, &str> = FIELDS.iter().map(|(name, _)| (*name, "zz")).collect();
        let db = &world.site.app.db;
        let words = common::translate(db, bert.profile, "it", "P", json!(fields)).await;
        // Its author is who put it there, and the listing is of the three.
        sqlx::query("UPDATE item SET author_id = $2 WHERE id = $1")
            .bind(words)
            .bind(bert.id)
            .execute(db)
            .await
            .unwrap();
        for (who, viewer, shown) in world.viewers() {
            for (field, _) in FIELDS {
                let more = json!({ "kinds": ["translation"], "filters": [
                    { "field": format!("fields.{field}"), "operator": "equals", "value": "zz" }] });
                let (_, total) = world.listed(&viewer, more, json!({})).await;
                assert_eq!(total, u64::from(shown.contains(&field)), "{who}: {field}");
            }
        }
    });
}

/// A field the site limits steers nothing for who does not pass the limit, as no row
/// shows it to them: who administers accounts, and the person of their own.
#[test]
fn a_limited_field_steers_nothing_for_who_is_refused_it() {
    run_test(async {
        let world = World::new("pgglimit").await;
        let types = world.site.app.state.content_types();
        let limit = json!({ "view": true });
        world
            .site
            .within(types.set_field_setting("profile", "field_town", "access", limit))
            .await
            .unwrap();
        let mut passes = manager();
        passes
            .permissions
            .push("view field profile field_town".to_string());
        let admin = UserContext::administrator(Uuid::now_v7(), vec!["access content".into()]);
        let mut told = Vec::new();
        for (who, viewer, shown) in [
            ("a visitor", visitor(), false),
            ("the person", world.people[1].context(), false),
            ("who administers accounts", manager(), false),
            ("who passes the limit", passes, true),
            ("an administrator", admin, true),
        ] {
            let filter = |operator: &str, value: &str| {
                json!({ "filters": [{ "field": "fields.field_town", "operator": operator,
                                      "value": value }] })
            };
            let (found, total) = world
                .listed(&viewer, filter("equals", "b field_town"), json!({}))
                .await;
            if (found.as_str(), total) != if shown { ("b", 1) } else { ("", 0) } {
                told.push(format!("{who}: a filter finds {total}"));
            }
            for field in ["fields.field_town", "fields"] {
                let by = |way: &str| json!({ "sorts": [{ "field": field, "direction": way }] });
                let up = world.listed(&viewer, by("asc"), json!({})).await;
                let down = world.listed(&viewer, by("desc"), json!({})).await;
                if (up != down) != shown {
                    told.push(format!("{who}: the order by {field}: {up:?}, {down:?}"));
                }
            }
            let offered = world.offered(&viewer, "fields.field_town").await;
            if offered.len() != if shown { 3 } else { 0 } {
                told.push(format!("{who}: is offered {offered:?}"));
            }
            // The fields beside it are as they were.
            let sees_all = who.contains("administ") || shown;
            let offered = world.offered(&viewer, "fields.field_diary").await.len();
            let own = usize::from(who == "the person");
            assert_eq!(offered, if sees_all { 3 } else { own }, "{who}: the diary");
        }
        assert!(told.is_empty(), "{told:#?}");
    });
}

/// A search of everything at once finds an item by its comments for everybody,
/// and of the profiles the viewer's own alone: one that is found says what its fields
/// hold. No profile has words to find unless another release left some.
#[test]
fn a_search_of_every_kind_finds_no_profile_of_somebody_else() {
    run_test(async {
        let world = World::new("pggwords").await;
        let [ada, bert, _] = &world.people;
        let db = &world.site.app.db;
        let word = format!("harbour{}", &Uuid::now_v7().simple().to_string()[16..]);
        let page = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO item (id, type, title, author_id, status, created, changed, tenant_id) \
             VALUES ($1, 'page', 'A page', $2, 1, 1, 1, $3)",
        )
        .bind(page)
        .bind(ada.id)
        .bind(world.site.site.tenant)
        .execute(db)
        .await
        .unwrap();
        trovato_kernel_test_common::comments::Seed::new(page, bert.id, &word)
            .store(db)
            .await;
        sqlx::query(
            "UPDATE item SET search_vector = to_tsvector('english', $2) WHERE id = ANY($1)",
        )
        .bind([ada.profile, bert.profile])
        .bind(&word)
        .execute(db)
        .await
        .unwrap();
        let listed = async |viewer: &UserContext, search: bool| {
            let mut asked = json!({ "base_table": "item", "filters": [],
                "kinds": ["content", "profile"] });
            if search {
                asked["filters"] = json!([{ "field": "search_vector",
                    "operator": "full_text_search", "value": word }]);
            }
            let context = QueryContext {
                current_user_id: Some(viewer.id),
                viewer: Some(viewer.clone()),
                ..Default::default()
            };
            let gather = world.site.app.state.gather();
            let result = world
                .site
                .within(gather.execute_definition(
                    &serde_json::from_value(asked).unwrap(),
                    &serde_json::from_value(json!({ "items_per_page": 50 })).unwrap(),
                    1,
                    HashMap::new(),
                    LIVE_STAGE_ID,
                    &context,
                ))
                .await
                .unwrap();
            let id = |row: &Value| row["id"].as_str().unwrap().parse::<Uuid>().unwrap();
            let mut ids: Vec<Uuid> = result.items.iter().map(id).collect();
            ids.sort();
            (ids, result.total)
        };
        for (who, viewer, own) in [
            ("a visitor", visitor(), None),
            ("a member", member(), None),
            ("Ada", ada.context(), Some(ada.profile)),
        ] {
            let (all, _) = listed(&viewer, false).await;
            assert!(all.contains(&bert.profile), "{who} may read it");
            let mut expected: Vec<Uuid> = [page].into_iter().chain(own).collect();
            expected.sort();
            let total = expected.len() as u64;
            assert_eq!(listed(&viewer, true).await, (expected, total), "{who}");
        }
    });
}
