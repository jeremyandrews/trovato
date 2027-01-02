#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The options of a Gather page's exposed filters follow the access rule
//! (B436).
//!
//! The option lists were read from every published item on every stage, so a
//! value held only by a private group's item, or only by an item on an
//! Internal stage, was offered to everyone. They now come from the items the
//! viewer may open on the stages the request reads, by the rule the results
//! are read by, in all three option queries: `fetch_distinct_values`,
//! `fetch_faceted_distinct_values` and `fetch_faceted_reachable_tag_ids`.
//!
//! One item type with a text field and a tag field, each value held by one
//! item: `alpha` and `epsilon` on public published items, `beta` in a private
//! group, `gamma` on an unpublished item, `delta` on an Internal stage, and
//! the tag `unused` on nothing. The indexed paths are checked on the same
//! site in a database of their own, since they build indexes.
//!
//! The last test is a property over random sites: a viewer is offered exactly
//! the values of the items `check_access` allows them. It runs 40 cases by
//! default; `PROPTEST_CASES=10000` runs the full check.
//!
//! Requires Postgres, Redis and the blog plugin's `.wasm` (built by CI before
//! the test job).

mod common;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{TestApp, defer_cleanup, run_test, shared_app};
use proptest::prelude::*;
use proptest::strategy::ValueTree;
use proptest::test_runner::{Config, TestRunner};
use serde_json::json;
use sqlx::PgPool;
use trovato_kernel::content::ContentTypeRegistry;
use trovato_kernel::content::field_limits::{FieldLimits, permission};
use trovato_kernel::gather::{
    FacetAccess, FilterValue, GatherConfig, GatherExtensionRegistry, GatherQuery, GatherService,
    QueryContext, QueryDefinition, QueryDisplay, field_index,
};
use trovato_kernel::group::{
    GroupContentType, GroupRole, GroupType, GroupVisibility, MemberState, RoleScope,
};
use trovato_kernel::models::item_type::{CreateItemType, ItemType};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{CreateTag, Item, Tag};
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

const AUTH: &str = "authenticated";
const ANON: &str = "anonymous";
const COLOR: &str = "fields.color";
const TAGS: &str = "fields.tags";
const SIZE: &str = "fields.size";
const TERMS: [&str; 6] = ["alpha", "beta", "gamma", "delta", "epsilon", "unused"];

type Names = BTreeSet<String>;

fn names(values: &[&str]) -> Names {
    values.iter().map(|v| v.to_string()).collect()
}

/// One item to insert.
struct Entry {
    color: Option<String>,
    tags: Vec<Uuid>,
    size: &'static str,
    published: bool,
    stage: Uuid,
    author: Uuid,
    group: Option<Uuid>,
}

/// A site's worth of rows one test owns: an item type, a private and a public
/// group type holding it, an Internal and an Accessible stage, a vocabulary.
#[derive(Clone)]
struct World {
    app: &'static TestApp,
    sfx: String,
    doc: String,
    /// The type of the comments of [`World::seed_comments`], with the fields of `doc`.
    said: String,
    private_type: String,
    public_type: String,
    category: String,
    terms: HashMap<&'static str, Uuid>,
    internal: Uuid,
    accessible: Uuid,
    private_group: Uuid,
    public_group: Uuid,
    users: Arc<Mutex<Vec<Uuid>>>,
    /// A Gather service of the test's own, wired as the app's is, so no other
    /// test clears or fills its cached lists.
    gather: Arc<GatherService>,
}

fn own_gather(app: &TestApp) -> Arc<GatherService> {
    let gather = GatherService::new(
        app.db.clone(),
        app.state.categories().clone(),
        Arc::new(GatherExtensionRegistry::new()),
        GatherConfig {
            ttl: Duration::from_secs(60),
            max_page_size: 100,
            access: Default::default(),
        },
        None,
        Default::default(),
    );
    gather.set_item_service(app.state.items().clone());
    gather.set_content_types(app.state.content_types().clone());
    gather
}

fn role(name: &str, scope: RoleScope, site_roles: &[&str], permissions: &[&str]) -> GroupRole {
    GroupRole {
        name: name.to_string(),
        label: name.to_string(),
        scope,
        site_roles: site_roles.iter().map(|s| s.to_string()).collect(),
        admin: false,
        permissions: permissions.iter().map(|s| s.to_string()).collect(),
    }
}

async fn make_stage(db: &PgPool, id: Uuid, name: &str, visibility: &str) {
    sqlx::query(
        "INSERT INTO category_tag (id, category_id, label, weight, created, changed) \
         VALUES ($1, 'stages', $2, 0, 0, 0)",
    )
    .bind(id)
    .bind(name)
    .execute(db)
    .await
    .expect("insert stage tag");
    sqlx::query(
        "INSERT INTO stage_config (tag_id, machine_name, visibility, is_default) \
         VALUES ($1, $2, $3, false)",
    )
    .bind(id)
    .bind(name)
    .bind(visibility)
    .execute(db)
    .await
    .expect("insert stage config");
}

async fn make_user(db: &PgPool, made: &Arc<Mutex<Vec<Uuid>>>) -> Uuid {
    let id = Uuid::now_v7();
    let name = format!("b436u{}", id.simple());
    sqlx::query("INSERT INTO users (id, name, pass, mail) VALUES ($1, $2, '', $3)")
        .bind(id)
        .bind(&name)
        .bind(format!("{name}@example.invalid"))
        .execute(db)
        .await
        .expect("insert user");
    made.lock().unwrap().push(id);
    id
}

fn suffix() -> String {
    let id = Uuid::now_v7().simple().to_string();
    id[id.len() - 12..].to_string()
}

/// Create the item type of the world named `sfx`.
async fn make_doc_type(types: &ContentTypeRegistry, sfx: &str, filterable: bool) {
    types
        .create(
            &format!("b436d{sfx}"),
            "B436 doc",
            None,
            json!({ "fields": [
                { "field_name": "color", "field_type": { "Text": { "max_length": 60 } },
                  "label": "Colour", "required": false, "cardinality": 1,
                  "settings": { "filterable": filterable } },
                { "field_name": "size", "field_type": { "Text": { "max_length": 60 } },
                  "label": "Size", "required": false, "cardinality": 1,
                  "settings": { "filterable": filterable } },
                { "field_name": "tags",
                  "field_type": { "CategoryReference": format!("b436c{sfx}") },
                  "label": "Tags", "required": false, "cardinality": -1,
                  "settings": { "filterable": filterable } },
            ] }),
        )
        .await
        .expect("create the item type");
}

impl World {
    /// A world on a database other tests share. Its fields are not marked
    /// filterable: the statistics built for such a field are dropped with the
    /// type, and a query another process is planning on `item` at that moment
    /// fails ("cache lookup failed for statistics object").
    async fn new(app: &'static TestApp) -> Self {
        let sfx = suffix();
        make_doc_type(app.state.content_types(), &sfx, false).await;
        Self::around(app, sfx).await
    }

    /// The rest of the world, around the item type [`make_doc_type`] made.
    async fn around(app: &'static TestApp, sfx: String) -> Self {
        let mut world = Self {
            app,
            doc: format!("b436d{sfx}"),
            said: format!("b436k{sfx}"),
            private_type: format!("b436q{sfx}"),
            public_type: format!("b436p{sfx}"),
            category: format!("b436c{sfx}"),
            terms: HashMap::new(),
            internal: Uuid::now_v7(),
            accessible: Uuid::now_v7(),
            private_group: Uuid::nil(),
            public_group: Uuid::nil(),
            users: Arc::default(),
            gather: own_gather(app),
            sfx,
        };
        let deferred = world.clone();
        defer_cleanup(move || async move { deferred.cleanup().await });

        sqlx::query("INSERT INTO category (id, label) VALUES ($1, 'B436')")
            .bind(&world.category)
            .execute(&app.db)
            .await
            .expect("create the vocabulary");
        for label in TERMS {
            let tag = Tag::create(
                &app.db,
                CreateTag {
                    category_id: world.category.clone(),
                    label: format!("{label}{}", world.sfx),
                    description: None,
                    slug: None,
                    weight: Some(0),
                    parent_ids: None,
                },
            )
            .await
            .expect("create a term");
            world.terms.insert(label, tag.id);
        }
        for (id, name, visibility) in [
            (world.internal, "int", "internal"),
            (world.accessible, "acc", "accessible"),
        ] {
            make_stage(&app.db, id, &format!("b436{name}{}", world.sfx), visibility).await;
        }

        let creator = UserContext::administrator(make_user(&app.db, &world.users).await, vec![]);
        for (name, visibility) in [
            (&world.private_type, GroupVisibility::Private),
            (&world.public_type, GroupVisibility::Public),
        ] {
            let mut t = GroupType::new(name, "B436 group", visibility);
            t.content_types = vec![GroupContentType {
                item_type: world.doc.clone(),
                cardinality: 1,
            }];
            t.roles = vec![
                role(
                    "visitor",
                    RoleScope::Outsider,
                    &[ANON, AUTH],
                    &["view group", "view content"],
                ),
                role(
                    "member",
                    RoleScope::Insider,
                    &[AUTH],
                    &["view group", "view content"],
                ),
                role(
                    "editor",
                    RoleScope::Individual,
                    &[],
                    &["view unpublished content"],
                ),
            ];
            app.state
                .groups()
                .save_type(&t)
                .await
                .expect("save the group type");
        }
        let group = |t: String| {
            let creator = creator.clone();
            async move {
                app.state
                    .groups()
                    .create_group(&t, "B436 group", 1, &creator)
                    .await
                    .expect("create the group")
                    .id
            }
        };
        world.private_group = group(world.private_type.clone()).await;
        world.public_group = group(world.public_type.clone()).await;
        world
    }

    /// Insert `entries`, straight into the table: their ids.
    async fn insert(&self, item_type: &str, entries: &[Entry]) -> Vec<Uuid> {
        let mut ids = Vec::new();
        let mut placed: Vec<(Uuid, Uuid)> = Vec::new();
        let (mut fields, mut statuses, mut stages, mut authors) = (vec![], vec![], vec![], vec![]);
        for entry in entries {
            let id = Uuid::now_v7();
            ids.push(id);
            let mut doc = json!({ "size": entry.size, "tags": entry.tags });
            if let Some(color) = &entry.color {
                doc["color"] = json!(color);
            }
            fields.push(doc);
            statuses.push(i16::from(entry.published));
            stages.push(entry.stage);
            authors.push(entry.author);
            if let Some(group) = entry.group {
                placed.push((id, group));
            }
        }
        sqlx::query(
            "INSERT INTO item (id, type, title, fields, status, author_id, stage_id, \
                               created, changed, language) \
             SELECT id, $6, 'b436', fields, status, author, stage, 0, 0, 'en' \
             FROM unnest($1::uuid[], $2::jsonb[], $3::smallint[], $4::uuid[], $5::uuid[]) \
                  AS t(id, fields, status, author, stage)",
        )
        .bind(&ids)
        .bind(&fields)
        .bind(&statuses)
        .bind(&authors)
        .bind(&stages)
        .bind(item_type)
        .execute(&self.app.db)
        .await
        .expect("insert items");
        let (items, groups): (Vec<Uuid>, Vec<Uuid>) = placed.into_iter().unzip();
        sqlx::query(
            "INSERT INTO group_relationship (id, group_id, kind, target_type, target_id, state, created) \
             SELECT gen_random_uuid(), g, 'content', 'item', i, 'active', 0 \
             FROM unnest($1::uuid[], $2::uuid[]) AS t(i, g)",
        )
        .bind(&items)
        .bind(&groups)
        .execute(&self.app.db)
        .await
        .expect("place items in groups");
        ids
    }

    /// The five items of the fixture, one per value.
    async fn seed(&self, author: Uuid) {
        let entry = |value: &'static str| Entry {
            color: Some(value.to_string()),
            tags: vec![self.terms[value]],
            size: "one",
            published: true,
            stage: LIVE_STAGE_ID,
            author,
            group: None,
        };
        self.insert(
            &self.doc,
            &[
                entry("alpha"),
                Entry {
                    group: Some(self.private_group),
                    ..entry("beta")
                },
                Entry {
                    published: false,
                    ..entry("gamma")
                },
                Entry {
                    stage: self.internal,
                    ..entry("delta")
                },
                Entry {
                    size: "two",
                    ..entry("epsilon")
                },
            ],
        )
        .await;
    }

    /// On each item of [`Self::seed`] a comment with its values, and on the one everybody
    /// may open another by `author` that waits for review, which alone holds `unused`; and
    /// this world with the comments in place of the items.
    async fn seed_comments(&self, author: Uuid) -> Self {
        let app = self.app;
        let fields = app.state.content_types().get(&self.doc).expect("the type");
        let settings = json!({ "fields": fields.fields });
        ItemType::upsert(
            &app.db,
            CreateItemType {
                type_name: self.said.clone(),
                label: "B436 said".to_string(),
                description: None,
                has_title: Some(true),
                title_label: Some("Subject".to_string()),
                plugin: "core".to_string(),
                settings: Some(settings.clone()),
                kind: "comment".to_string(),
            },
        )
        .await
        .expect("store the comment type");
        app.state
            .content_types()
            .replace(&self.said, "B436 said", None, settings)
            .await
            .expect("register the comment type");
        sqlx::query(
            "INSERT INTO item (id, type, kind, title, fields, status, author_id, stage_id, \
                               created, changed, language, host_id, thread) \
             SELECT gen_random_uuid(), $2, 1, '', \
                    fields || CASE WHEN waits THEN $5 ELSE '{}'::jsonb END, \
                    CASE WHEN waits THEN 2 ELSE 1 END, \
                    CASE WHEN waits THEN $3 ELSE author_id END, $4, 0, 0, 'en', id, \
                    CASE WHEN waits THEN '12' ELSE '11' END \
             FROM item, unnest('{false,true}'::bool[]) AS waits \
             WHERE type = $1 AND (NOT waits OR fields->>'color' = 'alpha')",
        )
        .bind(&self.doc)
        .bind(&self.said)
        .bind(author)
        .bind(LIVE_STAGE_ID)
        .bind(json!({ "color": "unused", "tags": [self.terms["unused"]] }))
        .execute(&app.db)
        .await
        .expect("insert the comments");
        let mut world = self.clone();
        world.doc = self.said.clone();
        world
    }

    /// The values of the comment on the private group's item in another comment, on an item
    /// everybody may open, where this world is that of [`Self::seed_comments`].
    async fn say_beta_in_public(&self) -> Uuid {
        sqlx::query_scalar(
            "INSERT INTO item (id, type, kind, title, fields, status, author_id, stage_id, \
                               created, changed, language, host_id, thread) \
             SELECT gen_random_uuid(), b.type, 1, '', b.fields, 1, b.author_id, b.stage_id, \
                    0, 0, 'en', a.host_id, '13' \
             FROM item a, item b WHERE a.type = $1 AND b.type = $1 \
             AND a.fields->>'color' = 'alpha' AND b.fields->>'color' = 'beta' RETURNING id",
        )
        .bind(&self.said)
        .fetch_one(&self.app.db)
        .await
        .expect("insert the comment")
    }

    async fn user(&self, permissions: &[&str]) -> UserContext {
        let id = make_user(&self.app.db, &self.users).await;
        UserContext::authenticated(id, permissions.iter().map(|p| p.to_string()).collect())
            .with_roles(vec![AUTH.to_string()])
    }

    async fn join(&self, group: Uuid, user: Uuid) {
        self.app
            .state
            .groups()
            .add_member(group, user, MemberState::Active)
            .await
            .expect("add member");
    }

    /// A gather of the item type with the three filters exposed.
    fn definition(&self) -> QueryDefinition {
        serde_json::from_value(json!({
            "base_table": "item",
            "item_type": self.doc,
            "kinds": if self.doc == self.said { vec!["comment"] } else { vec![] },
            "filters": [
                { "field": COLOR, "operator": "equals", "value": null, "exposed": true,
                  "exposed_label": "Colour",
                  "widget": { "type": "dynamic_options", "source_field": COLOR } },
                { "field": TAGS, "operator": "has_tag_or_descendants", "value": null,
                  "exposed": true, "exposed_label": "Tag",
                  "widget": { "type": "category_select", "category": self.category } },
                { "field": SIZE, "operator": "equals", "value": null, "exposed": true,
                  "exposed_label": "Size" },
            ],
        }))
        .expect("definition")
    }

    async fn access(&self, viewer: &UserContext, stages: &[Uuid]) -> FacetAccess {
        self.gather
            .facet_access(&self.definition(), viewer, stages)
            .await
            .expect("facet access")
    }

    /// The terms of `ids`, without the test's suffix.
    fn labels(&self, ids: impl IntoIterator<Item = Uuid>) -> Names {
        ids.into_iter()
            .map(|id| {
                self.terms
                    .iter()
                    .find(|(_, t)| **t == id)
                    .map_or_else(|| id.to_string(), |(label, _)| label.to_string())
            })
            .collect()
    }

    /// What `viewer` is offered, by each of the three functions, with the size
    /// filter set to `size` or with no other filter active: the colours (from
    /// `fetch_distinct_values` too when no filter is active) and the terms.
    async fn offered(
        &self,
        viewer: &UserContext,
        stages: &[Uuid],
        size: Option<&str>,
    ) -> (Names, Names) {
        let gather = &self.gather;
        let access = self.access(viewer, stages).await;
        let filters = self.definition().filters;
        let active: HashMap<String, FilterValue> = size
            .map(|s| (SIZE.to_string(), FilterValue::String(s.to_string())))
            .into_iter()
            .collect();
        let faceted = gather
            .fetch_faceted_distinct_values(COLOR, &self.doc, &filters, COLOR, &active, &access)
            .await
            .expect("faceted values");
        assert!(!faceted.more);
        let colors: Names = faceted.values.iter().cloned().collect();
        if size.is_none() {
            let all = gather
                .fetch_distinct_values(COLOR, &self.doc, &access)
                .await
                .expect("distinct values");
            assert_eq!(all.values.iter().cloned().collect::<Names>(), colors);
        }
        let tags = gather
            .fetch_faceted_reachable_tag_ids(TAGS, &self.doc, &filters, TAGS, &active, &access)
            .await
            .expect("tags");
        (colors, self.labels(tags))
    }

    /// The colours of the rows the gather itself shows `viewer`.
    async fn shown(&self, viewer: &UserContext, stages: &[Uuid], size: Option<&str>) -> Names {
        let result = self
            .gather
            .execute_definition_with_stages(
                &self.definition(),
                &QueryDisplay {
                    items_per_page: Some(100),
                    ..QueryDisplay::default()
                },
                1,
                size.map(|s| (SIZE.to_string(), FilterValue::String(s.to_string())))
                    .into_iter()
                    .collect(),
                stages,
                &QueryContext {
                    viewer: Some(viewer.clone()),
                    ..QueryContext::default()
                },
            )
            .await
            .expect("the gather runs");
        result
            .items
            .iter()
            .filter_map(|row| row["fields"]["color"].as_str())
            .map(str::to_string)
            .collect()
    }

    async fn cleanup(&self) {
        let db = &self.app.db;
        let types = vec![
            self.doc.clone(),
            self.private_type.clone(),
            self.public_type.clone(),
            self.said.clone(),
        ];
        let users = self.users.lock().unwrap().clone();
        sqlx::query(
            "DELETE FROM group_relationship WHERE group_id IN (SELECT id FROM item WHERE type = ANY($1))",
        )
        .bind(&types)
        .execute(db)
        .await
        .expect("remove relationships");
        sqlx::query(
            "DELETE FROM group_stats WHERE group_id IN (SELECT id FROM item WHERE type = ANY($1))",
        )
        .bind(&types)
        .execute(db)
        .await
        .expect("remove group stats");
        for t in &types[1..] {
            let _ = self.app.state.groups().delete_type(t).await;
        }
        sqlx::query("DELETE FROM item WHERE type = ANY($1)")
            .bind(&types)
            .execute(db)
            .await
            .expect("remove items");
        for t in &types {
            common::remove_type(db, t).await.expect("remove the type");
        }
        for sql in [
            "DELETE FROM item WHERE category_id = $1",
            "DELETE FROM category WHERE id = $1",
        ] {
            sqlx::query(sql)
                .bind(&self.category)
                .execute(db)
                .await
                .expect("remove the vocabulary");
        }
        let stages = vec![self.internal, self.accessible];
        for sql in [
            "DELETE FROM stage_config WHERE tag_id = ANY($1)",
            "DELETE FROM category_tag WHERE id = ANY($1)",
        ] {
            sqlx::query(sql)
                .bind(&stages)
                .execute(db)
                .await
                .expect("remove the stages");
        }
        sqlx::query("DELETE FROM users WHERE id = ANY($1)")
            .bind(&users)
            .execute(db)
            .await
            .expect("remove the users");
    }
}

fn anonymous() -> UserContext {
    let mut viewer = UserContext::anonymous();
    viewer.permissions = vec!["access content".to_string()];
    viewer
}

/// Every viewer is offered the values of the items open to them and no
/// others, by each function, with and without another filter active, and the
/// gather itself shows them exactly those values. Asked in an order that puts
/// whoever sees most first and again last, so a list shared through the cache
/// would show.
async fn check_viewers(world: &World) {
    let author = make_user(&world.app.db, &world.users).await;
    world.seed(author).await;

    let live = vec![LIVE_STAGE_ID];
    let staged = vec![world.internal, LIVE_STAGE_ID];
    let outsider = world.user(&["access content"]).await;
    let member = world.user(&["access content"]).await;
    world.join(world.private_group, member.id).await;
    let editor = world
        .user(&["access content", "use stages", "view any content"])
        .await;
    let administrator =
        UserContext::administrator(make_user(&world.app.db, &world.users).await, vec![]);

    let viewers = [
        (
            "an administrator on the Internal stage",
            &administrator,
            &staged,
            names(&["alpha", "beta", "gamma", "delta"]),
        ),
        (
            "an anonymous visitor",
            &anonymous(),
            &live,
            names(&["alpha"]),
        ),
        (
            "an anonymous visitor asking for the Internal stage",
            &anonymous(),
            &staged,
            names(&["alpha"]),
        ),
        (
            "an administrator on Live",
            &administrator,
            &live,
            names(&["alpha", "beta", "gamma"]),
        ),
        ("an outsider", &outsider, &live, names(&["alpha"])),
        ("a group member", &member, &live, names(&["alpha", "beta"])),
        (
            "an editor on the Internal stage",
            &editor,
            &staged,
            names(&["alpha", "gamma", "delta"]),
        ),
        (
            "a viewer without access content",
            &world.user(&[]).await,
            &live,
            names(&[]),
        ),
    ];
    for (who, viewer, stages, of_size_one) in viewers.iter().chain(viewers.iter().rev()) {
        let mut any_size = of_size_one.clone();
        if !of_size_one.is_empty() {
            any_size.insert("epsilon".to_string());
        }
        for (size, expected) in [(None, &any_size), (Some("one"), of_size_one)] {
            let (colors, terms) = world.offered(viewer, stages, size).await;
            assert_eq!(&colors, expected, "colours offered to {who}, size {size:?}");
            assert_eq!(&terms, expected, "terms offered to {who}, size {size:?}");
            assert_eq!(
                &world.shown(viewer, stages, size).await,
                expected,
                "colours shown to {who}, size {size:?}"
            );
        }
    }

    // Leaving the group takes the value away at once: no list shaped by a
    // membership is cached.
    world
        .app
        .state
        .groups()
        .remove_member(world.private_group, member.id)
        .await
        .expect("leave the group");
    let (colors, terms) = world.offered(&member, &live, None).await;
    assert_eq!(colors, names(&["alpha", "epsilon"]), "a former member");
    assert_eq!(terms, names(&["alpha", "epsilon"]), "a former member");
}

#[test]
fn a_filter_offers_only_values_of_items_the_viewer_may_open() {
    run_test(async {
        let world = World::new(shared_app().await).await;
        check_viewers(&world).await;
    });
}

/// The same of comments: each viewer is offered the values of those on the items they may
/// open, in a group or on another stage too, and the value of one that waits for review
/// is offered to who wrote it and who moderates, whoever has looked before. The list is
/// read first and asked value by value, so it is asked in both orders and twice.
#[test]
fn a_filter_of_comments_offers_only_values_of_comments_the_viewer_may_see() {
    run_test(async {
        let items = World::new(shared_app().await).await;
        let author = make_user(&items.app.db, &items.users).await;
        items.seed(author).await;
        let writer = items.user(&["access content"]).await;
        let world = items.seed_comments(writer.id).await;

        let live = vec![LIVE_STAGE_ID];
        let staged = vec![world.internal, LIVE_STAGE_ID];
        let member = world.user(&["access content"]).await;
        world.join(world.private_group, member.id).await;
        let moderator = world.user(&["access content", "administer comments"]).await;
        let editor = world
            .user(&["access content", "use stages", "view any content"])
            .await;
        let chief =
            UserContext::administrator(make_user(&world.app.db, &world.users).await, vec![]);
        let viewers = [
            (
                "an administrator",
                &chief,
                &live,
                names(&["alpha", "beta", "gamma", "delta", "unused"]),
            ),
            ("a visitor", &anonymous(), &live, names(&["alpha"])),
            ("who wrote it", &writer, &live, names(&["alpha", "unused"])),
            ("a group member", &member, &live, names(&["alpha", "beta"])),
            (
                "a moderator",
                &moderator,
                &live,
                names(&["alpha", "unused"]),
            ),
            (
                "an editor",
                &editor,
                &staged,
                names(&["alpha", "gamma", "delta"]),
            ),
            (
                "who may read nothing",
                &world.user(&[]).await,
                &live,
                names(&[]),
            ),
        ];
        for (who, viewer, stages, of_size_one) in viewers.iter().chain(viewers.iter().rev()) {
            let mut any_size = of_size_one.clone();
            if !of_size_one.is_empty() {
                any_size.insert("epsilon".to_string());
            }
            for (size, expected) in [(None, &any_size), (Some("one"), of_size_one)] {
                let (colors, terms) = world.offered(viewer, stages, size).await;
                assert_eq!(&colors, expected, "colours offered to {who}, size {size:?}");
                assert_eq!(&terms, expected, "terms offered to {who}, size {size:?}");
                assert_eq!(
                    &world.shown(viewer, stages, size).await,
                    expected,
                    "colours shown to {who}, size {size:?}"
                );
            }
        }

        // No time left: nothing is offered, and nothing is said of what there is.
        let access = world.access(&anonymous(), &live).await;
        let late = world
            .gather
            .fetch_distinct_values(COLOR, &world.doc, &access.with_time_left(Duration::ZERO))
            .await
            .expect_err("the time is over");
        assert!(
            format!("{late:#}").contains("time for the choices"),
            "{late:#}"
        );
    });
}

/// A value no comment the viewer may see holds is asked for once, which reads every
/// comment, and not again until the lists are cleared: also with another filter active.
/// Who is under another rule is asked for on theirs. In a database of its own, as a stage
/// or a group type that another test makes changes every rule.
async fn check_refusals(world: &World) {
    let live = [LIVE_STAGE_ID];
    let member = world.user(&["access content"]).await;
    world.join(world.private_group, member.id).await;
    let before = names(&["alpha", "epsilon"]);
    let after = names(&["alpha", "beta", "epsilon"]);

    let all = (before.clone(), before);
    assert_eq!(world.offered(&anonymous(), &live, None).await, all);
    let said = world.say_beta_in_public().await;
    assert_eq!(world.offered(&anonymous(), &live, None).await, all);
    let some = (names(&["alpha"]), names(&["alpha"]));
    assert_eq!(world.offered(&anonymous(), &live, Some("one")).await, some);
    let all = (after.clone(), after);
    assert_eq!(world.offered(&member, &live, None).await, all);

    world.gather.refresh_local().await.expect("clear the lists");
    assert_eq!(world.offered(&anonymous(), &live, None).await, all);
    sqlx::query("DELETE FROM item WHERE id = $1")
        .bind(said)
        .execute(&world.app.db)
        .await
        .expect("delete the comment");
}

/// The same viewers and values with every field read through its index: the
/// option list is a walk down it, and a faceted one asks once per option. In
/// a database of its own, since it builds indexes on `item`.
#[test]
fn the_indexed_lists_follow_the_same_rule() {
    run_test(async {
        let db = common::migrated_db::migrated_scratch_db("b436facet").await;
        let name: String = sqlx::query_scalar("SELECT current_database()")
            .fetch_one(db.pool())
            .await
            .expect("the scratch database's name");
        let base = trovato_test_utils::env::database_url();
        let base = base.split('?').next().unwrap();
        let url = format!("{}/{name}", &base[..base.rfind('/').unwrap()]);
        // The type and its indexes are made before there is an app. An app
        // reconciles the field indexes itself whenever a cache is cleared, by
        // any process on this Redis, and two reconciles at once get in each
        // other's way; this way it finds nothing left to do for the type.
        let sfx = suffix();
        let types = ContentTypeRegistry::new(
            db.pool().clone(),
            Duration::from_secs(60),
            Default::default(),
        );
        types.reload_from_db().await.expect("read the types");
        make_doc_type(&types, &sfx, true).await;
        field_index::reconcile_with(db.pool(), &types.list(), &HashSet::new())
            .await
            .expect("queue the indexes");
        field_index::drain_with(db.pool(), 0)
            .await
            .expect("build the indexes");
        let app: &'static TestApp = Box::leak(Box::new(
            TestApp::with_config(|c| c.database_url = url).await,
        ));
        // Registered before the world's own cleanup, so run after it.
        defer_cleanup(move || async move {
            app.db.close().await;
            drop(db);
        });
        let world = World::around(app, sfx).await;
        world.gather.refresh_served().await;
        let (served, _) = world.gather.served(&world.doc);
        assert!(
            served.is_superset(&["color", "size", "tags"].map(String::from).into()),
            "the fields are read from their indexes: {served:?}"
        );
        check_viewers(&world).await;

        // A list of comments that is not read in its time is given up. The table is locked,
        // which this database of its own can bear.
        let world = world.seed_comments(Uuid::nil()).await;
        let access = world.access(&anonymous(), &[LIVE_STAGE_ID]).await;
        let access = access.with_time_left(Duration::from_secs(600));
        let mut lock = app.db.begin().await.expect("begin");
        sqlx::query("LOCK TABLE item IN ACCESS EXCLUSIVE MODE")
            .execute(&mut *lock)
            .await
            .expect("lock the items");
        let soon = access.clone().with_time_left(Duration::from_millis(100));
        let late = world
            .gather
            .fetch_distinct_values(COLOR, &world.doc, &soon)
            .await
            .expect_err("the time is over");
        assert!(
            format!("{late:#}").contains("time for the choices"),
            "{late:#}"
        );
        lock.rollback().await.expect("unlock");
        // For a while nobody waits for it again.
        let choices = async |access: FacetAccess| {
            let gather = &world.gather;
            let list = gather.fetch_distinct_values(COLOR, &world.doc, &access);
            list.await.expect("values").values.clone()
        };
        assert!(choices(access.clone()).await.is_empty());
        world.gather.refresh_local().await.expect("clear the lists");
        assert_eq!(choices(access.clone()).await, ["alpha", "epsilon"]);

        check_refusals(&world).await;

        // Under a time limit, which only the choices are, a read of the comment that holds
        // `beta` takes long. It is the last one, so that a question ends before it.
        world.gather.refresh_local().await.expect("clear the lists");
        let member = world.user(&["access content"]).await;
        world.offered(&member, &[LIVE_STAGE_ID], None).await; // the candidates
        for sql in [
            "UPDATE item SET title = 'last' WHERE kind = 1 AND fields->>'color' = 'beta'",
            "CREATE POLICY slow ON item USING (CASE WHEN kind = 1 \
             AND fields->>'color' = 'beta' AND current_setting('statement_timeout') <> '0' \
             THEN pg_sleep(3.1) IS NOT NULL ELSE TRUE END)",
            "ALTER TABLE item ENABLE ROW LEVEL SECURITY",
            "ALTER TABLE item FORCE ROW LEVEL SECURITY",
        ] {
            sqlx::query(sql).execute(&app.db).await.expect(sql);
        }
        // The read ends after two thirds of the time, when no more is asked, and well before
        // all of it, when the database would cancel it.
        // What was found is offered; then nothing is asked for a while.
        let short = || access.clone().with_time_left(Duration::from_millis(4500));
        assert_eq!(choices(short()).await, ["alpha"]);
        assert!(choices(short()).await.is_empty());
        // The page is shown, here with all its lists to read.
        let path = register(app, &format!("b436_slow_{}", world.sfx), world.definition()).await;
        let html = page(app, &path, "").await;
        assert!(html.contains("Colour"), "{html}");
        assert!(!html.contains("<option value=\"beta\""), "{html}");

        // The refusal found before the time was over is kept.
        sqlx::query("DROP POLICY slow ON item")
            .execute(&app.db)
            .await
            .expect("drop the policy");
        sqlx::query("ALTER TABLE item DISABLE ROW LEVEL SECURITY")
            .execute(&app.db)
            .await
            .expect("read the items again");
        world.say_beta_in_public().await;
        let filtered = world.definition().filters;
        let one = HashMap::from([(SIZE.to_string(), FilterValue::String("one".to_string()))]);
        for expected in [&["alpha"][..], &["alpha", "beta"]] {
            let list = world
                .gather
                .fetch_faceted_distinct_values(COLOR, &world.doc, &filtered, COLOR, &one, &access)
                .await
                .expect("values");
            assert_eq!(list.values, expected);
            world.gather.refresh_local().await.expect("clear the lists");
        }
    });
}

/// A list is cached under the whole rule it was read by. On a type no group
/// governs, two readers with the same grants share one; a viewer whose own
/// drafts are open to them has their own; and neither sees the other's.
#[test]
fn viewers_with_different_access_never_share_a_cached_list() {
    run_test(async {
        let world = World::new(shared_app().await).await;
        // A type of its own, held by no group type.
        let mut free = world.clone();
        free.doc = format!("b436f{}", world.sfx);
        let (app, doc) = (world.app, free.doc.clone());
        defer_cleanup(move || async move {
            sqlx::query("DELETE FROM item WHERE type = $1")
                .bind(&doc)
                .execute(&app.db)
                .await
                .expect("remove items");
            common::remove_type(&app.db, &doc)
                .await
                .expect("remove type");
        });
        app.state
            .content_types()
            .create(&free.doc, "B436 free", None, json!({ "fields": [] }))
            .await
            .expect("create the type");

        let author = world
            .user(&["access content", "view own unpublished content"])
            .await;
        let other_author = world
            .user(&["access content", "view own unpublished content"])
            .await;
        let reader = world.user(&["access content"]).await;
        let administrator = UserContext::administrator(Uuid::now_v7(), vec![]);
        let entry = |value: &'static str, published| Entry {
            color: Some(value.to_string()),
            tags: vec![world.terms[value]],
            size: "one",
            published,
            stage: LIVE_STAGE_ID,
            author: author.id,
            group: None,
        };
        world
            .insert(&free.doc, &[entry("alpha", true), entry("gamma", false)])
            .await;

        let live = [LIVE_STAGE_ID];
        let public = names(&["alpha"]);
        let with_draft = names(&["alpha", "gamma"]);
        for (viewer, expected) in [
            (&administrator, &with_draft),
            (&reader, &public),
            (&author, &with_draft),
            (&other_author, &public),
            (&anonymous(), &public),
            (&author, &with_draft),
            (&reader, &public),
        ] {
            let (colors, terms) = free.offered(viewer, &live, None).await;
            assert_eq!((&colors, &terms), (expected, expected));
        }

        // The administrator's and the anonymous visitor's lists are cached: a
        // second read gives the same list back. (A signed in reader's is too
        // unless a plugin decided one of the drafts.)
        for viewer in [&administrator, &anonymous()] {
            let access = free.access(viewer, &live).await;
            assert!(access.shareable());
            let gather = &free.gather;
            let first = gather
                .fetch_distinct_values(COLOR, &free.doc, &access)
                .await
                .expect("values");
            let second = gather
                .fetch_distinct_values(COLOR, &free.doc, &access)
                .await
                .expect("values");
            assert!(Arc::ptr_eq(&first, &second), "read from the cache");
        }
        // A list a membership could change is not, on the governed type.
        assert!(!world.access(&reader, &live).await.shareable());
        assert!(world.access(&anonymous(), &live).await.shareable());
    });
}

/// A listing that fixes `status = 1` offers no draft's value, even to an
/// administrator, whom its results show no draft.
#[test]
fn a_listing_of_published_items_offers_no_drafts_value() {
    run_test(async {
        let world = World::new(shared_app().await).await;
        let administrator =
            UserContext::administrator(make_user(&world.app.db, &world.users).await, vec![]);
        world.seed(administrator.id).await;
        let mut definition = world.definition();
        definition.filters.push(
            serde_json::from_value(json!({
                "field": "status", "operator": "equals", "value": 1
            }))
            .unwrap(),
        );
        let gather = &world.gather;
        let access = gather
            .facet_access(&definition, &administrator, &[LIVE_STAGE_ID])
            .await
            .expect("facet access");
        let offered = gather
            .fetch_distinct_values(COLOR, &world.doc, &access)
            .await
            .expect("values");
        assert_eq!(offered.values, ["alpha", "beta", "epsilon"]);
    });
}

static PLUGIN_APP: OnceLock<TestApp> = OnceLock::new();

/// An app that loads the plugins, which the shared one does not: the blog
/// plugin, on by default, votes on item access.
fn plugin_app() -> &'static TestApp {
    PLUGIN_APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(TestApp::with_config(|config| {
                if std::env::var_os("PLUGINS_DIR").is_none() {
                    config.plugins_dirs = vec![common::project_root().join("plugins")];
                }
            }))
        })
        .join()
        .expect("the plugin app's init thread panicked")
    })
}

/// The blog plugin opens an unpublished post to its author, whom no role
/// grant opens it to. Its value is offered to them, and to nobody else.
#[test]
fn a_value_only_a_plugin_opens_is_offered_to_that_viewer_alone() {
    run_test(async {
        let world = World::new(plugin_app()).await;
        let app = world.app;
        sqlx::query(
            "INSERT INTO item_type (type, label, description, has_title, title_label, \
             plugin, settings) \
             VALUES ('blog', 'Blog Post', 'A blog entry with body and tags', true, 'Title', \
             'trovato_blog', '{\"fields\": []}'::jsonb) \
             ON CONFLICT (type) DO NOTHING",
        )
        .execute(&app.db)
        .await
        .expect("the blog type");

        let author = world.user(&["access content"]).await;
        let other = world.user(&["access content"]).await;
        // The type is shared with other tests: the values are read from a
        // field only this test's posts hold.
        let field = format!("b436{}", world.sfx);
        let mut posts = Vec::new();
        for (value, published, by) in [("gamma", false, author.id), ("alpha", true, other.id)] {
            let id = Uuid::now_v7();
            posts.push(id);
            sqlx::query(
                "INSERT INTO item (id, type, title, fields, status, author_id, stage_id, \
                                   created, changed, language) \
                 VALUES ($1, 'blog', 'b436', $2, $3, $4, $5, 0, 0, 'en')",
            )
            .bind(id)
            .bind(json!({ &field: value, format!("{field}t"): [world.terms[value]] }))
            .bind(i16::from(published))
            .bind(by)
            .bind(LIVE_STAGE_ID)
            .execute(&app.db)
            .await
            .expect("insert a post");
        }
        let (db, made) = (app.db.clone(), posts.clone());
        defer_cleanup(move || async move {
            sqlx::query("DELETE FROM item WHERE id = ANY($1)")
                .bind(&made)
                .execute(&db)
                .await
                .expect("remove the posts");
        });
        let draft = Item::find_by_id(&app.db, posts[0])
            .await
            .expect("load")
            .expect("the draft");
        assert!(
            app.state
                .items()
                .check_access(&draft, "view", &author)
                .await
                .expect("check"),
            "the blog plugin opens the draft to its author"
        );

        let definition: QueryDefinition =
            serde_json::from_value(json!({ "item_type": "blog" })).expect("definition");
        let gather = &world.gather;
        let (all, public) = (["alpha", "gamma"].as_slice(), ["alpha"].as_slice());
        for (who, viewer, expected) in [
            ("the author", &author, all),
            ("another reader", &other, public),
            ("an anonymous visitor", &anonymous(), public),
            ("the author again", &author, all),
        ] {
            let access = gather
                .facet_access(&definition, viewer, &[LIVE_STAGE_ID])
                .await
                .expect("facet access");
            let values = gather
                .fetch_distinct_values(&format!("fields.{field}"), "blog", &access)
                .await
                .expect("values");
            assert_eq!(values.values, expected, "offered to {who}");
            let tags = gather
                .fetch_faceted_reachable_tag_ids(
                    &format!("fields.{field}t"),
                    "blog",
                    &[],
                    "",
                    &HashMap::new(),
                    &access,
                )
                .await
                .expect("tags");
            assert_eq!(world.labels(tags), names(expected), "terms for {who}");
            if viewer.id == author.id {
                assert!(!access.shareable(), "a list a plugin shaped is not cached");
            }
        }
    });
}

async fn page(app: &TestApp, path: &str, cookies: &str) -> String {
    let response = app
        .request_with_cookies(Request::get(path).body(Body::empty()).unwrap(), cookies)
        .await;
    assert_eq!(response.status(), StatusCode::OK, "{path}");
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    String::from_utf8_lossy(&body).into_owned()
}

/// Register `definition` as a gather page; its path. Removed with the test.
async fn register(app: &'static TestApp, query_id: &str, definition: QueryDefinition) -> String {
    let mut query: GatherQuery = serde_json::from_value(json!({
        "query_id": query_id, "label": "B436",
        "definition": { "item_type": "x" }, "display": {}, "plugin": "core"
    }))
    .expect("gather");
    query.definition = definition;
    let id = query_id.to_string();
    defer_cleanup(move || async move {
        let _ = app.state.gather().delete_query(&id).await;
    });
    app.state
        .gather()
        .register_query(query)
        .await
        .expect("register the gather");
    format!("/gather/{query_id}")
}

/// The page itself: an outsider's filters do not name the private group's
/// value or term, a member's do.
#[test]
fn the_page_lists_the_options_of_its_viewer() {
    run_test(async {
        let world = World::new(shared_app().await).await;
        let app = world.app;
        let (outsider, outsider_cookies) =
            common::user_holding(app, "b436out", &["access content"]).await;
        let (member, member_cookies) =
            common::user_holding(app, "b436in", &["access content"]).await;
        world.users.lock().unwrap().extend([outsider, member]);
        world.join(world.private_group, member).await;
        world.seed(outsider).await;
        let path = register(app, &format!("b436_page_{}", world.sfx), world.definition()).await;

        let option = |value: &str| format!("<option value=\"{value}\"");
        for (who, cookies, sees_beta) in [
            ("the member", &member_cookies, true),
            ("the outsider", &outsider_cookies, false),
        ] {
            let html = page(app, &path, cookies).await;
            assert!(html.contains(&option("alpha")), "{who}: {html}");
            assert!(html.contains(&option(&world.terms["alpha"].to_string())));
            assert_eq!(html.contains(&option("beta")), sees_beta, "{who}: {html}");
            assert_eq!(
                html.contains(&world.terms["beta"].to_string()),
                sees_beta,
                "{who}: {html}"
            );
            for hidden in ["gamma", "delta"] {
                assert!(!html.contains(&option(hidden)), "{who}: {html}");
                assert!(!html.contains(&world.terms[hidden].to_string()), "{who}");
            }
        }
    });
}

/// The part of `html` between a filter's opening `<select` and its end; empty
/// when the filter is no select.
fn select_of<'a>(html: &'a str, field: &str) -> &'a str {
    let Some(at) = html.find(&format!("name=\"{field}\"")) else {
        panic!("no control for {field}: {html}");
    };
    let start = html[..at].rfind('<').unwrap_or(at);
    if !html[start..].starts_with("<select") {
        return "";
    }
    let end = html[at..].find("</select>").expect("the select ends");
    &html[start..at + end]
}

/// Two filters on one vocabulary each list the terms their own field holds,
/// not the terms of whichever filter came first.
#[test]
fn two_filters_on_one_vocabulary_list_their_own_terms() {
    run_test(async {
        let world = World::new(shared_app().await).await;
        let app = world.app;
        let author = make_user(&app.db, &world.users).await;
        world.seed(author).await;
        sqlx::query("UPDATE item SET fields = fields || $2 WHERE type = $1")
            .bind(&world.doc)
            .bind(json!({ "more_tags": [world.terms["unused"]] }))
            .execute(&app.db)
            .await
            .expect("give the items a second tag field");
        let mut definition = world.definition();
        let mut second = definition.filters[1].clone();
        second.field = "fields.more_tags".to_string();
        definition.filters.push(second);
        let path = register(app, &format!("b436_two_{}", world.sfx), definition).await;

        let html = page(app, &path, "").await;
        let offers = |field: &str| -> Names {
            let select = select_of(&html, field);
            TERMS
                .iter()
                .filter(|term| select.contains(&world.terms[*term].to_string()))
                .map(|term| term.to_string())
                .collect()
        };
        assert_eq!(offers(TAGS), names(&["alpha", "epsilon"]), "{html}");
        assert_eq!(offers("fields.more_tags"), names(&["unused"]), "{html}");
    });
}

/// A field a viewer may not see (B531) offers them nothing: not its values,
/// its terms or its allowed values. A gather over every type still offers the
/// terms of a type on which the field is open. A viewer who may see the field
/// is offered them all.
#[test]
fn a_field_hidden_from_the_viewer_offers_nothing() {
    run_test(async {
        let world = World::new(shared_app().await).await;
        let app = world.app;
        let types = app.state.content_types();
        types
            .add_field_in_category(&world.doc, "mood", "Mood", "list", None)
            .await
            .expect("add the list field");
        types
            .set_field_setting(
                &world.doc,
                "mood",
                "allowed_values",
                json!([{ "key": "calm", "label": "Calm" }]),
            )
            .await
            .expect("set the allowed values");
        let hidden = ["color", "tags", "mood"];
        types
            .set_field_limits(
                &world.doc,
                &hidden.map(|name| {
                    (
                        name.to_string(),
                        FieldLimits {
                            view: true,
                            edit: false,
                        },
                    )
                }),
            )
            .await
            .expect("limit the fields");

        let grants = hidden.map(|name| permission("view", &world.doc, name));
        let mut held = vec!["access content"];
        let (reader, reader_cookies) = common::user_holding(app, "b436hid", &held).await;
        held.extend(grants.iter().map(String::as_str));
        let (granted, granted_cookies) = common::user_holding(app, "b436see", &held).await;
        world.users.lock().unwrap().extend([reader, granted]);
        world.seed(reader).await;
        // A second type with the same field, open to all.
        let open = format!("b436o{}", world.sfx);
        let made = open.clone();
        defer_cleanup(move || async move {
            sqlx::query("DELETE FROM item WHERE type = $1")
                .bind(&made)
                .execute(&app.db)
                .await
                .expect("remove items");
            common::remove_type(&app.db, &made)
                .await
                .expect("remove type");
        });
        types
            .create(
                &open,
                "B436 open",
                None,
                json!({ "fields": [
                    { "field_name": "tags",
                      "field_type": { "CategoryReference": world.category },
                      "label": "Tags", "required": false, "cardinality": -1,
                      "settings": {} },
                ] }),
            )
            .await
            .expect("create the open type");
        world
            .insert(
                &open,
                &[Entry {
                    color: None,
                    tags: vec![world.terms["unused"]],
                    size: "one",
                    published: true,
                    stage: LIVE_STAGE_ID,
                    author: reader,
                    group: None,
                }],
            )
            .await;

        let mut typed = world.definition();
        typed.filters.push(
            serde_json::from_value(json!({
                "field": "fields.mood", "operator": "equals", "value": null, "exposed": true
            }))
            .unwrap(),
        );
        let list_alone = QueryDefinition {
            filters: vec![typed.filters[3].clone()],
            ..typed.clone()
        };
        let of_every_type = QueryDefinition {
            item_type: None,
            filters: vec![typed.filters[1].clone()],
            ..typed.clone()
        };
        let term = world.terms["alpha"].to_string();
        for (name, definition, filters) in [
            (
                "typed",
                typed,
                vec![(COLOR, "alpha"), (TAGS, &*term), ("fields.mood", "calm")],
            ),
            ("list", list_alone, vec![("fields.mood", "calm")]),
            ("every", of_every_type, vec![(TAGS, &*term)]),
        ] {
            let path = register(app, &format!("b436_{name}_{}", world.sfx), definition).await;
            for (cookies, sees) in [(&granted_cookies, true), (&reader_cookies, false)] {
                let html = page(app, &path, cookies).await;
                if name == "every" {
                    let open_term = world.terms["unused"].to_string();
                    assert!(select_of(&html, TAGS).contains(&open_term), "{html}");
                }
                for (field, value) in &filters {
                    assert_eq!(
                        select_of(&html, field).contains(&format!("value=\"{value}\"")),
                        sees,
                        "{field} on the {name} gather: {html}"
                    );
                }
            }
        }
    });
}

/// What a reader types in a filter on a link they may not see, by its own path
/// or by the one of its translated title, narrows no other filter's options:
/// the filter is not theirs to use. It narrows those of one who may see it.
#[test]
fn a_filter_on_a_hidden_links_words_narrows_nothing() {
    run_test(async {
        let world = World::new(shared_app().await).await;
        let app = world.app;
        let types = app.state.content_types();
        types
            .add_field_in_category(&world.doc, "booking", "Booking", "link", None)
            .await
            .expect("add the link");
        let limits = FieldLimits {
            view: true,
            edit: false,
        };
        types
            .set_field_limits(&world.doc, &[("booking".to_string(), limits)])
            .await
            .expect("limit the link");
        let grant = permission("view", &world.doc, "booking");
        let (reader, reader_cookies) =
            common::user_holding(app, "b436lnk", &["access content"]).await;
        let (granted, granted_cookies) =
            common::user_holding(app, "b436lns", &["access content", &grant]).await;
        world.users.lock().unwrap().extend([reader, granted]);
        world.seed(reader).await;
        for (name, path) in [
            ("own", "fields.booking.title"),
            ("words", "fields._words.booking.title"),
        ] {
            let mut definition = world.definition();
            definition.filters.push(
                serde_json::from_value(json!({
                    "field": path, "operator": "equals", "value": null, "exposed": true
                }))
                .unwrap(),
            );
            let page_of = register(app, &format!("b436_{name}_{}", world.sfx), definition).await;
            let typed = format!("{page_of}?{path}=nothing");
            for (cookies, narrowed) in [(&reader_cookies, false), (&granted_cookies, true)] {
                let html = page(app, &typed, cookies).await;
                assert_eq!(
                    !select_of(&html, COLOR).contains("value=\"alpha\""),
                    narrowed,
                    "{path}: {html}"
                );
            }
        }
    });
}

/// Past the number of rows the plugins are asked about, the values of every
/// row they may decide are left out, and the published ones stay.
#[test]
fn past_the_plugin_limit_the_drafts_values_are_left_out() {
    run_test(async {
        let world = World::new(plugin_app()).await;
        let editor = world.user(&["access content", "view any content"]).await;
        world.seed(editor.id).await;
        let live = [LIVE_STAGE_ID];
        let (colors, _) = world.offered(&editor, &live, None).await;
        assert_eq!(colors, names(&["alpha", "epsilon", "gamma"]));

        let limit = usize::try_from(trovato_kernel::search::PLUGIN_REGION_LIMIT).unwrap();
        let drafts: Vec<Entry> = (0..limit)
            .map(|_| Entry {
                color: Some("gamma".to_string()),
                tags: vec![world.terms["gamma"]],
                size: "one",
                published: false,
                stage: LIVE_STAGE_ID,
                author: editor.id,
                group: None,
            })
            .collect();
        world.insert(&world.doc, &drafts).await;
        let (colors, terms) = world.offered(&editor, &live, None).await;
        assert_eq!(colors, names(&["alpha", "epsilon"]));
        assert_eq!(terms, names(&["alpha", "epsilon"]));
    });
}

/// A filter with 201 values lists 200 and says so; one with 200 says nothing.
#[test]
fn a_filter_with_more_than_200_values_says_so() {
    run_test(async {
        let world = World::new(shared_app().await).await;
        let app = world.app;
        let author = make_user(&app.db, &world.users).await;
        let entries = |count: usize, size: &'static str| -> Vec<Entry> {
            (0..count)
                .map(|n| Entry {
                    color: Some(format!("c{n:03}")),
                    tags: Vec::new(),
                    size,
                    published: true,
                    stage: LIVE_STAGE_ID,
                    author,
                    group: None,
                })
                .collect()
        };
        world.insert(&world.doc, &entries(201, "one")).await;
        world.insert(&world.doc, &entries(200, "two")).await;

        let gather = &world.gather;
        let access = world.access(&anonymous(), &[LIVE_STAGE_ID]).await;
        let all = gather
            .fetch_distinct_values(COLOR, &world.doc, &access)
            .await
            .expect("values");
        assert_eq!(all.values.len(), GatherService::DISTINCT_VALUES_LIMIT);
        assert!(all.more);

        let path = register(app, &format!("b436_many_{}", world.sfx), world.definition()).await;
        const NOTICE: &str = "Only the first 200 values are listed.";
        for (query, notice) in [
            ("", true),
            ("?fields.size=one", true),
            ("?fields.size=two", false),
        ] {
            let html = page(app, &format!("{path}{query}"), "").await;
            assert!(html.contains("c199"), "{query}: {html}");
            assert!(!html.contains("<option value=\"c200\""), "{query}");
            assert_eq!(html.contains(NOTICE), notice, "{query}: {html}");
        }
    });
}

// ---------------------------------------------------------------------------
// The property
// ---------------------------------------------------------------------------

/// One generated item, by index into the pools the test makes.
#[derive(Debug, Clone)]
struct Drawn {
    color: Option<usize>,
    tags: Vec<usize>,
    size: bool,
    published: bool,
    stage: usize,
    author: usize,
    group: usize,
}

/// One generated viewer and what they ask for.
#[derive(Debug, Clone)]
struct Asker {
    who: usize,
    permissions: Vec<&'static str>,
    stage: usize,
    size: Option<bool>,
}

fn drawn() -> impl Strategy<Value = Drawn> {
    (
        proptest::option::weighted(0.9, 0usize..4),
        proptest::collection::vec(0usize..4, 0..3),
        any::<bool>(),
        any::<bool>(),
        0usize..3,
        0usize..4,
        0usize..3,
    )
        .prop_map(
            |(color, tags, size, published, stage, author, group)| Drawn {
                color,
                tags,
                size,
                published,
                stage,
                author,
                group,
            },
        )
}

fn asker() -> impl Strategy<Value = Asker> {
    (
        // Anonymous, the four signed in users, an administrator.
        0usize..6,
        proptest::sample::subsequence(
            vec![
                "access content",
                "view any content",
                "view own content",
                "view own unpublished content",
                "bypass group access",
            ],
            0..=5,
        ),
        0usize..3,
        proptest::option::of(any::<bool>()),
    )
        .prop_map(|(who, permissions, stage, size)| Asker {
            who,
            permissions,
            stage,
            size,
        })
}

fn size_name(big: bool) -> &'static str {
    if big { "two" } else { "one" }
}

/// Run `cases` random sites on a world of their own.
async fn random_sites(mut world: World, cases: Vec<(Vec<Drawn>, Vec<Asker>)>) {
    let app = world.app;
    let mut users = Vec::new();
    for _ in 0..4 {
        users.push(make_user(&app.db, &world.users).await);
    }
    // The first is in no group; the second in the private one; the third in
    // both; the fourth holds the editor role in the private one.
    for (group, user) in [
        (world.private_group, users[1]),
        (world.private_group, users[2]),
        (world.public_group, users[2]),
        (world.private_group, users[3]),
    ] {
        world.join(group, user).await;
    }
    app.state
        .groups()
        .set_individual_roles(world.private_group, users[3], &["editor".to_string()])
        .await
        .expect("editor role");
    let stages = [LIVE_STAGE_ID, world.internal, world.accessible];
    let groups = [None, Some(world.private_group), Some(world.public_group)];
    let terms: Vec<Uuid> = TERMS[..4].iter().map(|t| world.terms[t]).collect();

    for (n, (items, askers)) in cases.into_iter().enumerate() {
        let entries: Vec<Entry> = items
            .iter()
            .map(|d| Entry {
                // The case's number is in the value, so a list cached for one
                // site never answers for the next one's rows unseen.
                color: d.color.map(|c| format!("{}-{n}", TERMS[c])),
                tags: d.tags.iter().map(|t| terms[*t]).collect(),
                size: size_name(d.size),
                published: d.published,
                stage: stages[d.stage],
                author: users[d.author],
                group: groups[d.group],
            })
            .collect();
        world.insert(&world.doc, &entries).await;
        // Each case is a new site of the same type: a service with no list
        // cached for the last one.
        world.gather = own_gather(app);
        let rows: Vec<Item> = sqlx::query_as(
            "SELECT id, current_revision_id, type, title, author_id, status, created, changed, \
             promote, sticky, fields, stage_id, language, item_group_id, retention_days, \
             comment_mode, kind FROM item WHERE type = $1",
        )
        .bind(&world.doc)
        .fetch_all(&app.db)
        .await
        .expect("read the site");

        for ask in &askers {
            let permissions: Vec<String> = ask.permissions.iter().map(|p| p.to_string()).collect();
            let viewer = match ask.who {
                0 => {
                    let mut viewer = UserContext::anonymous();
                    viewer.permissions = permissions;
                    viewer
                }
                5 => UserContext::administrator(users[0], vec![]),
                who => UserContext::authenticated(users[who - 1], permissions)
                    .with_roles(vec![AUTH.to_string()]),
            };
            let read: Vec<Uuid> = if ask.stage == 0 {
                vec![LIVE_STAGE_ID]
            } else {
                vec![stages[ask.stage], LIVE_STAGE_ID]
            };
            let allowed = app.state.items().access_batch(&rows, "view", &viewer).await;
            let size = ask.size.map(size_name);
            let open: Vec<&Item> = rows
                .iter()
                .zip(&allowed)
                .filter(|(item, allowed)| **allowed && read.contains(&item.stage_id))
                .map(|(item, _)| item)
                .filter(|item| size.is_none_or(|s| item.fields["size"] == s))
                .collect();
            let colors: Names = open
                .iter()
                .filter_map(|item| item.fields["color"].as_str())
                .map(str::to_string)
                .collect();
            let held: BTreeSet<Uuid> = open
                .iter()
                .filter_map(|item| item.fields["tags"].as_array())
                .flatten()
                .filter_map(|t| t.as_str()?.parse().ok())
                .collect();
            let (offered, offered_terms) = world.offered(&viewer, &read, size).await;
            // Every option comes from an item the check allows, and every
            // such item's value is offered: no plugin has a say on this type.
            assert_eq!(offered, colors, "case {n}: {ask:?} over {items:?}");
            assert_eq!(
                offered_terms,
                world.labels(held),
                "case {n}: {ask:?} over {items:?}"
            );
        }
        sqlx::query("DELETE FROM item WHERE type = $1")
            .bind(&world.doc)
            .execute(&app.db)
            .await
            .expect("empty the site");
    }
}

/// Every option offered is a value of an item `check_access` allows the
/// viewer on the stages they read, and the other way round.
#[test]
fn every_option_comes_from_an_item_the_viewer_may_open() {
    run_test(async {
        let cases: usize = std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(40);
        let site = (
            proptest::collection::vec(drawn(), 1..9),
            proptest::collection::vec(asker(), 1..5),
        );
        let mut runner = TestRunner::new(Config::default());
        let mut drawn: Vec<_> = (0..cases)
            .map(|_| site.new_tree(&mut runner).expect("a site").current())
            .collect();
        // Half the sites with no access plugin loaded, half with one that has a
        // say on another type only, so the rule is settled by asking it.
        let apps = [shared_app().await, plugin_app()];
        let share = cases.div_ceil(8).max(20);
        let mut runs = Vec::new();
        while !drawn.is_empty() {
            let rest = drawn.split_off(share.min(drawn.len()));
            let world = World::new(apps[runs.len() % 2]).await;
            runs.push(tokio::spawn(random_sites(
                world,
                std::mem::replace(&mut drawn, rest),
            )));
        }
        for run in runs {
            run.await.expect("the property holds");
        }
    });
}
