#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The `trovato_semantic` plugin answers semantic Gather filters.
//!
//! The kernel embeds a filter's text and asks the plugin to rank the items
//! from the embedding tables it owns. With the plugin disabled the filter
//! fails loudly, with it enabled the ranked ids are what the similarity query
//! returns, results stay access checked, and the host call the plugin uses
//! refuses a table the plugin does not own.
//!
//! The ranking tests need pgvector and say so when it is missing, the way the
//! vector store tests do; the rest run everywhere. Build the plugin first with
//! `./scripts/ci-build-plugins.sh`.

mod common;

use common::{run_test, shared_app};
use std::collections::HashMap;
use trovato_kernel::gather::ranked::{Candidates, RankedProviders};
use trovato_kernel::gather::{
    FilterOperator, FilterValue, QueryContext, QueryDefinition, QueryDisplay, QueryFilter,
};
use trovato_kernel::models::CreateItem;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::plugin::{DbPolicy, PluginInfo};
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

fn semantic_definition(text: &str) -> QueryDefinition {
    QueryDefinition {
        base_table: "item".to_string(),
        item_type: Some("conference".to_string()),
        filters: vec![QueryFilter {
            table_alias: None,
            field: "id".to_string(),
            operator: FilterOperator::SemanticSimilarity,
            value: FilterValue::String(text.to_string()),
            exposed: false,
            exposed_label: None,
            widget: Default::default(),
        }],
        stage_aware: true,
        ..Default::default()
    }
}

fn admin_ctx() -> QueryContext {
    QueryContext {
        viewer: Some(UserContext::administrator(
            Uuid::nil(),
            vec!["administer site".to_string()],
        )),
        ..QueryContext::default()
    }
}

async fn run(app: &common::TestApp, ctx: &QueryContext) -> anyhow::Result<u64> {
    let display = QueryDisplay {
        items_per_page: Some(25),
        ..Default::default()
    };
    app.state
        .gather()
        .execute_definition(
            &semantic_definition("rust"),
            &display,
            1,
            HashMap::new(),
            LIVE_STAGE_ID,
            ctx,
        )
        .await
        .map(|r| r.total)
}

/// The shared app loads no plugin, so `trovato_semantic` is disabled there: a
/// semantic Gather names the plugin to enable for an administrator and lists
/// nothing for anyone else, and never the unfiltered list.
#[test]
fn a_semantic_gather_with_the_plugin_disabled_fails_loudly() {
    run_test(async {
        let app = shared_app().await;
        app.ensure_conference_items().await;

        let err = run(app, &admin_ctx())
            .await
            .expect_err("an administrator sees an error");
        let text = format!("{err:#}");
        assert!(
            text.contains("trovato_semantic") && text.contains("enable the plugin"),
            "{text}"
        );
        let anonymous = run(app, &QueryContext::default())
            .await
            .expect("a visitor gets no rows, not an error");
        assert_eq!(anonymous, 0, "never the unfiltered list");
    });
}

/// With the plugin enabled the provider is there: the same gather no longer
/// fails, and with no embedding provider configured it degrades to no match.
#[test]
fn a_semantic_gather_with_the_plugin_enabled_reaches_the_provider() {
    run_test(async {
        let app = common::semantic::app();
        app.ensure_conference_items().await;
        let total = run(app, &admin_ctx())
            .await
            .expect("the provider is registered, so no error");
        assert_eq!(total, 0, "no embedding provider: no match, not widened");
    });
}

/// The provider is present exactly when its plugin is bound and implements the
/// tap; a name no filter may use has none.
#[test]
fn the_provider_exists_only_with_its_plugin() {
    run_test(async {
        let app = shared_app().await;
        let dispatcher = common::semantic::dispatcher();
        let providers = RankedProviders::new(None, 100);
        assert!(providers.get("trovato_no_such_provider").is_none());

        let filter = semantic_definition("rust").filters.remove(0);
        let unbound = providers.get("trovato_semantic").expect("a known name");
        assert!(matches!(
            unbound.candidates(&filter, false).await,
            Candidates::Unregistered
        ));

        providers.bind_plugins(
            dispatcher.clone(),
            common::semantic::services(&app.db, &dispatcher),
        );
        let bound = providers.get("trovato_semantic").expect("a known name");
        assert!(
            matches!(bound.candidates(&filter, false).await, Candidates::NoMatch),
            "with the plugin there and no AI wired the filter matches nothing"
        );
    });
}

/// The plugin owns its two embedding tables and nothing else, so the host call
/// the similarity query goes through refuses any other table.
#[test]
fn the_plugin_owns_the_embedding_tables_and_nothing_else() {
    let dir = common::project_root().join("plugins/trovato_semantic");
    let info = PluginInfo::parse(&dir.join("trovato_semantic.info.toml")).unwrap();
    let policy = DbPolicy::derive(&info, &dir);
    for owned in ["item_embeddings", "item_embed_status"] {
        assert!(policy.check_table(owned).is_ok(), "{owned}");
    }
    for foreign in ["item", "users", "site_config", "webhook", "item_unique"] {
        assert!(policy.check_table(foreign).is_err(), "{foreign}");
    }
    assert!(
        policy.check_raw_sql().is_err(),
        "the plugin holds no raw SQL"
    );
}

/// Create a live conference with `status` as an administrator, deleted when
/// the test ends.
async fn create_conference(app: &'static common::TestApp, title: &str, status: i16) -> Uuid {
    let admin = UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()]);
    let item = app
        .state
        .items()
        .create(
            CreateItem {
                item_type: "conference".to_string(),
                title: title.to_string(),
                author_id: Uuid::nil(),
                status: Some(status),
                promote: Some(0),
                sticky: Some(0),
                fields: Some(serde_json::json!({
                    "field_start_date": "2026-05-01",
                    "field_end_date": "2026-05-02"
                })),
                stage_id: Some(LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: None,
            },
            &admin,
        )
        .await
        .expect("create conference");
    let (state, id) = (app.state.clone(), item.id);
    common::defer_cleanup(move || async move {
        state
            .items()
            .delete(id, &admin)
            .await
            .expect("delete the conference");
    });
    item.id
}

/// Seeded embeddings come back from the plugin in the order the similarity
/// query ranks them, filtered to the model, once per item, and limited.
#[test]
fn the_plugin_ranks_the_same_ids_the_similarity_query_does() {
    run_test(async {
        let app = shared_app().await;
        let model = format!("b359d-rank-{}", Uuid::now_v7());
        if !common::semantic::pgvector_available(&app.db).await {
            println!("pgvector unavailable: the plugin answers no ids, without error");
            let ids = common::semantic::candidates(&app.db, &[1.0, 0.0], &model, 10, false).await;
            assert!(ids.is_empty());
            return;
        }
        // Three conferences of its own. Picking "the first three conferences"
        // took another test's items when that test's titles sorted first, and
        // its cleanup then deleted them, embeddings and all, between this
        // test's searches (B575k).
        app.ensure_conference_type().await;
        let mut items = Vec::new();
        for n in 1..=3 {
            let title = format!("B575k Rank {n} {}", Uuid::now_v7().simple());
            items.push(create_conference(app, &title, 1).await);
        }
        let vectors = [[1.0_f32, 0.0, 0.0], [0.5, 0.5, 0.0], [0.0, 1.0, 0.0]];
        let db = app.db.clone();
        let cleanup_model = model.clone();
        common::defer_cleanup(move || async move {
            sqlx::query("DELETE FROM item_embeddings WHERE model = $1")
                .bind(&cleanup_model)
                .execute(&db)
                .await
                .ok();
        });
        for (id, vector) in items.iter().zip(vectors) {
            common::semantic::store_embedding(&app.db, *id, "body", &model, &vector).await;
        }
        // A second field of the first item, and another model's embedding that
        // is nearer still: the first ranks once and the second is ignored.
        common::semantic::store_embedding(&app.db, items[0], "title", &model, &[0.9, 0.1, 0.0])
            .await;
        common::semantic::store_embedding(
            &app.db,
            items[2],
            "body",
            "b359d-other-model",
            &[1.0, 0.0, 0.0],
        )
        .await;
        let db = app.db.clone();
        common::defer_cleanup(move || async move {
            sqlx::query("DELETE FROM item_embeddings WHERE model = 'b359d-other-model'")
                .execute(&db)
                .await
                .ok();
        });

        let query = [1.0_f32, 0.0, 0.0];
        let oracle: Vec<Uuid> = sqlx::query_scalar(
            "SELECT item_id FROM item_embeddings WHERE model = $1 \
             ORDER BY embedding <=> $2::vector, item_id",
        )
        .bind(&model)
        .bind("[1,0,0]")
        .fetch_all(&app.db)
        .await
        .unwrap();
        let mut expected = Vec::new();
        for id in oracle {
            if !expected.contains(&id) {
                expected.push(id);
            }
        }
        assert_eq!(expected, vec![items[0], items[1], items[2]]);

        let ranked = common::semantic::candidates(&app.db, &query, &model, 100, false).await;
        assert_eq!(ranked, expected, "the same ranked ids as the query");

        // The limit counts rows, before an item embedded twice is collapsed: the
        // nearest two rows are both of the first item, so one id comes back.
        let limited = common::semantic::candidates(&app.db, &query, &model, 2, false).await;
        assert_eq!(limited, vec![items[0]], "the limit applies to rows");
        let limited = common::semantic::candidates(&app.db, &query, &model, 3, false).await;
        assert_eq!(limited, vec![items[0], items[1]], "three rows, two items");
    });
}

/// What the plugin ranks only narrows a gather: an item the viewer may not see
/// is ranked by the plugin and never listed.
#[test]
fn ranked_ids_stay_access_checked() {
    run_test(async {
        let app = shared_app().await;
        if !common::semantic::pgvector_available(&app.db).await {
            println!("pgvector unavailable: the access check rows are skipped");
            return;
        }
        app.ensure_conference_type().await;
        let mut made = Vec::new();
        for (title, status) in [("B359d Public Conf", 1), ("B359d Hidden Conf", 0)] {
            made.push(create_conference(app, title, status).await);
        }
        let (public, hidden) = (made[0], made[1]);
        let model = format!("b359d-access-{}", Uuid::now_v7());
        let db = app.db.clone();
        let cleanup_model = model.clone();
        common::defer_cleanup(move || async move {
            sqlx::query("DELETE FROM item_embeddings WHERE model = $1")
                .bind(&cleanup_model)
                .execute(&db)
                .await
                .ok();
        });
        // The hidden item is the nearer one.
        common::semantic::store_embedding(&app.db, hidden, "body", &model, &[1.0, 0.0]).await;
        common::semantic::store_embedding(&app.db, public, "body", &model, &[0.9, 0.1]).await;

        let ranked = common::semantic::candidates(&app.db, &[1.0, 0.0], &model, 100, false).await;
        assert_eq!(ranked, vec![hidden, public], "the plugin ranks both");

        let mut definition = semantic_definition("unused");
        definition.filters[0].operator = FilterOperator::In;
        definition.filters[0].value =
            FilterValue::List(ranked.into_iter().map(FilterValue::Uuid).collect());
        let display = QueryDisplay {
            items_per_page: Some(25),
            ..Default::default()
        };
        let listed = |ctx: QueryContext| {
            let app = &app;
            let definition = &definition;
            let display = &display;
            async move {
                app.state
                    .gather()
                    .execute_definition(definition, display, 1, HashMap::new(), LIVE_STAGE_ID, &ctx)
                    .await
                    .expect("gather runs")
                    .items
                    .iter()
                    .filter_map(|v| v["id"].as_str().map(String::from))
                    .collect::<Vec<_>>()
            }
        };
        // Both ranked items are listable: an administrator sees the two, so
        // the visitor's missing row below is the access check and nothing else.
        let everyone = listed(admin_ctx()).await;
        assert!(
            everyone.contains(&public.to_string()) && everyone.contains(&hidden.to_string()),
            "{everyone:?}"
        );
        // A visitor is the anonymous role, which holds `access content`. A bare
        // `UserContext::anonymous()` holds no permission at all, so it sees
        // neither item, published or not, and cannot tell the two apart.
        let mut visitor = UserContext::anonymous();
        visitor.permissions = vec!["access content".to_string()];
        let anonymous = listed(QueryContext {
            viewer: Some(visitor),
            ..QueryContext::default()
        })
        .await;
        assert!(anonymous.contains(&public.to_string()), "{anonymous:?}");
        assert!(
            !anonymous.contains(&hidden.to_string()),
            "the unpublished item stays hidden: {anonymous:?}"
        );
    });
}

/// An exposed semantic filter the reader left unanswered is not dropped as a
/// match all while its plugin is disabled: an administrator still sees which
/// plugin to enable, and a visitor still sees no rows, never the full list.
#[test]
fn an_unanswered_exposed_semantic_filter_still_fails_with_the_plugin_disabled() {
    run_test(async {
        let app = shared_app().await;
        app.ensure_conference_items().await;
        let mut definition = semantic_definition("");
        definition.filters[0].exposed = true;
        let display = QueryDisplay {
            items_per_page: Some(25),
            ..Default::default()
        };
        let run_as = |ctx: QueryContext| {
            let (definition, display) = (&definition, &display);
            async move {
                app.state
                    .gather()
                    .execute_definition(definition, display, 1, HashMap::new(), LIVE_STAGE_ID, &ctx)
                    .await
                    .map(|r| r.total)
            }
        };
        let err = run_as(admin_ctx())
            .await
            .expect_err("an administrator sees an error");
        assert!(format!("{err:#}").contains("trovato_semantic"), "{err:#}");
        assert_eq!(
            run_as(QueryContext::default())
                .await
                .expect("a visitor gets no rows"),
            0
        );
    });
}
