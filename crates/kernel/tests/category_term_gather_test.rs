#![allow(clippy::unwrap_used, clippy::expect_used)]
//! B185: a gather over one category's terms.
//!
//! `category_term` is the kernel's own built-in lightweight-record type (over
//! the tag items, not a plugin's table), so unlike
//! `record_gather_fixture_test.rs` this needs no WASM plugin: the registry is
//! built directly with [`RecordTypeRegistry::with_builtin`], the same call
//! `AppState::new` makes at startup.
//!
//! Requires Postgres.

mod common;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use trovato_kernel::content::{
    CATEGORY_TERM_RECORD_TYPE, RecordTypeRegistry, category_term_record_type,
};
use trovato_kernel::gather::{
    CategoryService, FilterOperator, FilterValue, GatherExtensionRegistry, GatherService,
    QueryContext, QueryDefinition, QueryDisplay, QueryFilter, QuerySort, SortDirection,
};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{CreateUrlAlias, UrlAlias};
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

use common::{defer_cleanup, run_test};

fn database_url() -> String {
    trovato_test_utils::env::load_dotenv();
    std::env::var("DATABASE_URL")
        .unwrap_or_else(|_| "postgres://trovato:trovato@localhost:5432/trovato".to_string())
}

/// A standalone `GatherService` wired exactly like `AppState::new` wires one
/// for the built-in `category_term` record type: no plugin, no item service
/// (field-level access is irrelevant here, only the tag columns
/// this record type maps are ever read).
fn wire(pool: sqlx::PgPool) -> Arc<GatherService> {
    let registry = RecordTypeRegistry::default()
        .with_builtin(category_term_record_type(), &Default::default());
    assert!(registry.contains(CATEGORY_TERM_RECORD_TYPE));

    let categories =
        CategoryService::new(pool.clone(), Duration::from_secs(60), Default::default());
    let gather = GatherService::new(
        pool,
        categories,
        Arc::new(GatherExtensionRegistry::new()),
        trovato_kernel::gather::GatherConfig {
            ttl: Duration::from_secs(60),
            max_page_size: 100,
            access: trovato_kernel::gather::GatherAccessConfig::default(),
        },
        None,
        Default::default(),
    );
    gather.set_record_types(Arc::new(registry));
    gather
}

/// A fresh, short-lived vocabulary id: `category.id` is `VARCHAR(32)`, and each
/// test gets its own so parallel test functions never see one another's terms.
/// `Uuid::new_v4()` (not `now_v7()`): two ids minted microseconds apart in the
/// same test share a v7's leading timestamp bits, and this is used in full as
/// the id (`category.id` is 32 chars, exactly one hex UUID with no room for a
/// prefix).
fn fresh_category_id() -> String {
    Uuid::new_v4().simple().to_string()
}

async fn create_category(pool: &sqlx::PgPool, id: &str) {
    sqlx::query("INSERT INTO category (id, label, description, hierarchy) VALUES ($1, $1, '', 0)")
        .bind(id)
        .execute(pool)
        .await
        .expect("create test category");
    // Terms first, then the vocabulary; registered here so a failing assert
    // still removes both.
    let pool = pool.clone();
    let id = id.to_string();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM item WHERE category_id = $1")
            .bind(&id)
            .execute(&pool)
            .await;
        let _ = sqlx::query("DELETE FROM category WHERE id = $1")
            .bind(&id)
            .execute(&pool)
            .await;
    });
}

async fn create_term(pool: &sqlx::PgPool, category_id: &str, label: &str, weight: i16) -> Uuid {
    let id = Uuid::now_v7();
    // A tag item (BG11 part 13), as the category service makes one.
    let mut tag = common::tags::SeedTag::new(id, category_id, label);
    tag.description = Some("");
    tag.weight = weight;
    tag.created = 1_700_000_000;
    common::tags::insert_tag(pool, tag).await;
    id
}

/// The run-time refusal of a term gather that binds no category.
const REFUSAL: &str = "would list every vocabulary's terms together";

fn context() -> QueryContext {
    QueryContext {
        current_user_id: None,
        viewer: Some(UserContext::anonymous()),
        url_args: HashMap::new(),
        language: None,
        current_item_id: None,
        current_item_fields: None,
        page_at: None,
        page_size_cap: None,
    }
}

/// A term gather filtered to one category, sorted weight then name, the
/// shape a site writes to list a vocabulary's terms.
fn term_gather(category_id: &str) -> QueryDefinition {
    QueryDefinition {
        record_type: Some(CATEGORY_TERM_RECORD_TYPE.to_string()),
        filters: vec![QueryFilter {
            field: "category".to_string(),
            operator: FilterOperator::Equals,
            value: FilterValue::String(category_id.to_string()),
            exposed: false,
            exposed_label: None,
            widget: Default::default(),
            table_alias: None,
        }],
        sorts: vec![
            QuerySort {
                as_listed: false,
                field: "weight".to_string(),
                direction: SortDirection::Asc,
                nulls: None,
                table_alias: None,
            },
            QuerySort {
                as_listed: false,
                field: "title".to_string(),
                direction: SortDirection::Asc,
                nulls: None,
                table_alias: None,
            },
        ],
        ..Default::default()
    }
}

async fn pool() -> sqlx::PgPool {
    let pool = sqlx::postgres::PgPool::connect(&database_url())
        .await
        .expect("connect to test database");
    trovato_kernel::db::run_migrations(&pool)
        .await
        .expect("migrate the test database");
    pool
}

#[test]
fn term_gather_orders_by_weight_then_name_and_stays_within_its_category() {
    run_test(async {
        let pool = pool().await;
        let cat_a = fresh_category_id();
        let cat_b = fresh_category_id();
        create_category(&pool, &cat_a).await;
        create_category(&pool, &cat_b).await;

        // Out of insertion order, and two terms share a weight to exercise the
        // name tie-break.
        create_term(&pool, &cat_a, "Rust", 5).await;
        create_term(&pool, &cat_a, "Zebra", 1).await;
        create_term(&pool, &cat_a, "Apple", 1).await;
        // A term in another vocabulary: must never appear in cat_a's listing.
        create_term(&pool, &cat_b, "Intruder", 0).await;

        let gather = wire(pool.clone());
        let result = gather
            .execute_definition_with_stages(
                &term_gather(&cat_a),
                &QueryDisplay::default(),
                1,
                HashMap::new(),
                &[LIVE_STAGE_ID],
                &context(),
            )
            .await
            .expect("gather execution");

        assert_eq!(result.total, 3, "only cat_a's three terms: {result:?}");
        let labels: Vec<&str> = result
            .items
            .iter()
            .map(|r| r.get("title").and_then(|v| v.as_str()).expect("title"))
            .collect();
        assert_eq!(
            labels,
            vec!["Apple", "Zebra", "Rust"],
            "weight asc, then name asc within a tied weight: {labels:?}"
        );
        assert!(
            result
                .items
                .iter()
                .all(|r| r.get("title").and_then(|v| v.as_str()) != Some("Intruder")),
            "never returns another category's terms: {:?}",
            result.items
        );
        for row in &result.items {
            assert!(row.get("weight").is_some(), "carries weight: {row}");
            assert!(row.get("id").is_some(), "carries id: {row}");
            assert!(row.get("url").is_some(), "carries url: {row}");
        }
    });
}

#[test]
fn term_gather_pages() {
    run_test(async {
        let pool = pool().await;
        let cat = fresh_category_id();
        create_category(&pool, &cat).await;
        create_term(&pool, &cat, "A", 0).await;
        create_term(&pool, &cat, "B", 1).await;
        create_term(&pool, &cat, "C", 2).await;

        let gather = wire(pool.clone());
        let display = QueryDisplay {
            items_per_page: Some(2),
            ..Default::default()
        };

        let page1 = gather
            .execute_definition_with_stages(
                &term_gather(&cat),
                &display,
                1,
                HashMap::new(),
                &[LIVE_STAGE_ID],
                &context(),
            )
            .await
            .expect("page 1");
        assert_eq!(page1.total, 3);
        assert_eq!(page1.total_pages, 2);
        assert!(page1.has_next);
        assert!(!page1.has_prev);
        let page1_labels: Vec<&str> = page1
            .items
            .iter()
            .map(|r| r.get("title").and_then(|v| v.as_str()).unwrap())
            .collect();
        assert_eq!(page1_labels, vec!["A", "B"]);

        let page2 = gather
            .execute_definition_with_stages(
                &term_gather(&cat),
                &display,
                2,
                HashMap::new(),
                &[LIVE_STAGE_ID],
                &context(),
            )
            .await
            .expect("page 2");
        assert!(!page2.has_next);
        assert!(page2.has_prev);
        let page2_labels: Vec<&str> = page2
            .items
            .iter()
            .map(|r| r.get("title").and_then(|v| v.as_str()).unwrap())
            .collect();
        assert_eq!(page2_labels, vec!["C"]);
    });
}

#[test]
fn term_gather_carries_alias_when_set_else_term_path() {
    run_test(async {
        let pool = pool().await;
        let cat = fresh_category_id();
        create_category(&pool, &cat).await;
        let aliased = create_term(&pool, &cat, "Aliased", 0).await;
        let plain = create_term(&pool, &cat, "Plain", 1).await;

        let alias_path = format!("/nice-term-{}", aliased.simple());
        UrlAlias::create(
            &pool,
            CreateUrlAlias {
                source: format!("/api/v1/tag/{aliased}"),
                alias: alias_path.clone(),
                language: None,
                stage_id: Some(LIVE_STAGE_ID),
            },
        )
        .await
        .expect("create alias");
        {
            let pool = pool.clone();
            let source = format!("/api/v1/tag/{aliased}");
            defer_cleanup(move || async move {
                let _ = sqlx::query("DELETE FROM url_alias WHERE source = $1")
                    .bind(&source)
                    .execute(&pool)
                    .await;
            });
        }

        let gather = wire(pool.clone());
        let result = gather
            .execute_definition_with_stages(
                &term_gather(&cat),
                &QueryDisplay::default(),
                1,
                HashMap::new(),
                &[LIVE_STAGE_ID],
                &context(),
            )
            .await
            .expect("gather execution");

        let row = |id: Uuid| {
            result
                .items
                .iter()
                .find(|r| r.get("id").and_then(|v| v.as_str()) == Some(id.to_string()).as_deref())
                .unwrap_or_else(|| panic!("row {id} present"))
        };
        let aliased_url = row(aliased).get("url").and_then(|v| v.as_str()).unwrap();
        assert!(
            aliased_url == alias_path,
            "carries its alias: {aliased_url}"
        );
        let plain_url = row(plain).get("url").and_then(|v| v.as_str()).unwrap();
        assert_eq!(
            plain_url,
            format!("/api/v1/tag/{plain}"),
            "falls back to the served term resource with no alias or route"
        );
    });
}

#[test]
fn term_gather_without_a_bound_category_filter_is_refused() {
    run_test(async {
        let pool = pool().await;
        let cat = fresh_category_id();
        create_category(&pool, &cat).await;
        create_term(&pool, &cat, "Lonely", 0).await;

        let gather = wire(pool.clone());
        let unfiltered = QueryDefinition {
            record_type: Some(CATEGORY_TERM_RECORD_TYPE.to_string()),
            ..Default::default()
        };
        let err = gather
            .execute_definition_with_stages(
                &unfiltered,
                &QueryDisplay::default(),
                1,
                HashMap::new(),
                &[LIVE_STAGE_ID],
                &context(),
            )
            .await
            .expect_err("a category-term gather with no category filter must be refused");
        assert!(
            format!("{err:#}").contains(REFUSAL),
            "refused for want of a bound category: {err:#}"
        );

        // A saved definition whose category filter is exposed, with a bound
        // default, passes save validation; a reader who answers it blank
        // drops it, and the run must refuse rather than list every
        // vocabulary.
        let mut exposed = term_gather(&cat);
        exposed.filters[0].exposed = true;
        assert!(GatherService::validate_definition(&exposed).is_empty());
        let blank = HashMap::from([("category".to_string(), FilterValue::String(String::new()))]);
        let err = gather
            .execute_definition_with_stages(
                &exposed,
                &QueryDisplay::default(),
                1,
                blank,
                &[LIVE_STAGE_ID],
                &context(),
            )
            .await
            .expect_err("an exposed category filter answered blank must be refused");
        assert!(
            format!("{err:#}").contains(REFUSAL),
            "refused for want of a bound category: {err:#}"
        );
    });
}

#[test]
fn saving_a_term_gather_with_no_category_filter_is_rejected() {
    let unfiltered = QueryDefinition {
        record_type: Some(CATEGORY_TERM_RECORD_TYPE.to_string()),
        ..Default::default()
    };
    let errors = GatherService::validate_definition(&unfiltered);
    assert!(
        errors.iter().any(|e| e.contains("category")),
        "save-time validation flags the missing filter: {errors:?}"
    );

    let filtered = term_gather("whatever");
    let errors = GatherService::validate_definition(&filtered);
    assert!(
        errors.is_empty(),
        "a gather with a bound category filter is valid: {errors:?}"
    );
}

fn run_args() -> (QueryDisplay, HashMap<String, FilterValue>) {
    (QueryDisplay::default(), HashMap::new())
}

#[test]
fn owned_vocabulary_terms_are_hidden_from_a_viewer_who_cannot_read_it() {
    run_test(async {
        let pool = pool().await;
        let owned = fresh_category_id();
        let open = fresh_category_id();
        create_category(&pool, &owned).await;
        create_category(&pool, &open).await;
        sqlx::query("UPDATE category SET owner_type = 'club', owner_id = 'c1' WHERE id = $1")
            .bind(&owned)
            .execute(&pool)
            .await
            .expect("own the vocabulary");
        create_term(&pool, &owned, "Secret", 0).await;
        create_term(&pool, &open, "Public", 0).await;

        let gather = wire(pool.clone());
        let (display, args) = run_args();
        let hidden = gather
            .execute_definition_with_stages(
                &term_gather(&owned),
                &display,
                1,
                args.clone(),
                &[LIVE_STAGE_ID],
                &context(),
            )
            .await
            .expect("gather execution");
        assert!(hidden.items.is_empty(), "no rows: {hidden:?}");
        assert_eq!(hidden.total, 0, "no total either: {hidden:?}");

        let site_wide = gather
            .execute_definition_with_stages(
                &term_gather(&open),
                &display,
                1,
                args,
                &[LIVE_STAGE_ID],
                &context(),
            )
            .await
            .expect("gather execution");
        assert_eq!(site_wide.total, 1, "a site-wide vocabulary still lists");
    });
}

#[test]
fn a_category_filter_inside_a_group_does_not_bind_the_listing() {
    run_test(async {
        let pool = pool().await;
        let cat = fresh_category_id();
        create_category(&pool, &cat).await;
        create_term(&pool, &cat, "One", 0).await;

        let mut grouped = term_gather(&cat);
        let filter = grouped.filters.remove(0);
        grouped.filter_groups = vec![trovato_kernel::gather::FilterGroup {
            conjunction: trovato_kernel::gather::Conjunction::Or,
            filters: vec![filter],
            groups: vec![],
        }];

        let (display, args) = run_args();
        let gather = wire(pool.clone());
        let err = gather
            .execute_definition_with_stages(
                &grouped,
                &display,
                1,
                args,
                &[LIVE_STAGE_ID],
                &context(),
            )
            .await
            .expect_err("a grouped category filter may sit under an OR, so it does not bind");
        assert!(
            format!("{err:#}").contains(REFUSAL),
            "refused for want of a bound category: {err:#}"
        );
    });
}

#[test]
fn explicit_fields_keep_the_title_and_the_mapped_route_with_the_language_prefix() {
    run_test(async {
        let pool = pool().await;
        let cat = fresh_category_id();
        create_category(&pool, &cat).await;
        let term = create_term(&pool, &cat, "Soup", 0).await;
        sqlx::query("UPDATE item SET fields = fields || '{\"slug\": \"soup\"}' WHERE id = $1")
            .bind(term)
            .execute(&pool)
            .await
            .expect("set slug");

        let gather = wire(pool.clone());
        let query_id = format!("term_route_{}", Uuid::new_v4().simple());
        gather
            .register_query(trovato_kernel::gather::GatherQuery {
                query_id: query_id.clone(),
                label: "Term route".to_string(),
                description: None,
                definition: term_gather(&cat),
                display: QueryDisplay {
                    routes: vec![trovato_kernel::gather::GatherRoute {
                        path: format!("/recipes-{cat}/{{slug}}"),
                        params: vec![trovato_kernel::gather::GatherRouteParam {
                            segment: "slug".to_string(),
                            param: "tag".to_string(),
                            tag_category: Some(cat.clone()),
                            user: false,
                        }],
                    }],
                    ..Default::default()
                },
                plugin: "test".to_string(),
                created: 0,
                changed: 0,
            })
            .await
            .expect("register route query");
        {
            let gather = gather.clone();
            let query_id = query_id.clone();
            defer_cleanup(move || async move {
                let _ = gather.delete_query(&query_id).await;
            });
        }

        let mut definition = term_gather(&cat);
        definition.fields = ["id", "title", "weight"]
            .into_iter()
            .map(|name| trovato_kernel::gather::QueryField {
                field_name: name.to_string(),
                table_alias: None,
                label: None,
            })
            .collect();

        let (display, args) = run_args();
        let result = trovato_kernel::i18n::scope_request(async {
            trovato_kernel::i18n::set_request_language("it", "/it");
            gather
                .execute_definition_with_stages(
                    &definition,
                    &display,
                    1,
                    args,
                    &[LIVE_STAGE_ID],
                    &context(),
                )
                .await
        })
        .await
        .expect("gather execution");

        let row = result.items.first().expect("one row");
        assert_eq!(row.get("title").and_then(|v| v.as_str()), Some("Soup"));
        assert_eq!(
            row.get("url").and_then(|v| v.as_str()),
            Some(format!("/it/recipes-{cat}/soup").as_str()),
            "mapped route, language prefix kept: {row}"
        );

        // A list naming the title alone still links each term.
        let mut title_only = term_gather(&cat);
        title_only.fields = vec![trovato_kernel::gather::QueryField {
            field_name: "title".to_string(),
            table_alias: None,
            label: None,
        }];
        let (display, args) = run_args();
        let result = gather
            .execute_definition_with_stages(
                &title_only,
                &display,
                1,
                args,
                &[LIVE_STAGE_ID],
                &context(),
            )
            .await
            .expect("gather execution");
        let row = result.items.first().expect("one row");
        assert_eq!(row.get("title").and_then(|v| v.as_str()), Some("Soup"));
        assert_eq!(
            row.get("url").and_then(|v| v.as_str()),
            Some(format!("/recipes-{cat}/soup").as_str()),
            "a title-only list keeps the link: {row}"
        );
    });
}

/// A site of the hosted network, removed with every row on it when the test
/// ends (registered before the rows, so it runs after their cleanups).
async fn create_site(pool: &sqlx::PgPool) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO tenant (id, name, machine_name) VALUES ($1, $2, $2)")
        .bind(id)
        .bind(format!("b185_{}", id.simple()))
        .execute(pool)
        .await
        .expect("create test site");
    let pool = pool.clone();
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM item WHERE tenant_id = $1",
            "DELETE FROM category WHERE tenant_id = $1",
            "DELETE FROM tenant WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(id).execute(&pool).await;
        }
    });
    id
}

/// Give `site` its own category of the name the main site has.
async fn give_category(pool: &sqlx::PgPool, id: &str, site: Uuid) {
    sqlx::query("INSERT INTO category (id, label, hierarchy, tenant_id) VALUES ($1, $1, 0, $2)")
        .bind(id)
        .bind(site)
        .execute(pool)
        .await
        .expect("give the site a category");
}

async fn move_term_to(pool: &sqlx::PgPool, term: Uuid, site: Uuid) {
    sqlx::query("UPDATE item SET tenant_id = $2 WHERE id = $1")
        .bind(term)
        .bind(site)
        .execute(pool)
        .await
        .expect("move term to site");
}

#[test]
fn on_a_site_host_a_term_gather_lists_that_sites_terms_only() {
    run_test(async {
        let pool = pool().await;
        let site_a = create_site(&pool).await;
        let site_b = create_site(&pool).await;

        // A vocabulary each site has of one name, holding one term of each.
        let shared = fresh_category_id();
        create_category(&pool, &shared).await;
        give_category(&pool, &shared, site_a).await;
        give_category(&pool, &shared, site_b).await;
        let a_term = create_term(&pool, &shared, "A's own", 0).await;
        move_term_to(&pool, a_term, site_a).await;
        let b_term = create_term(&pool, &shared, "B's own", 1).await;
        move_term_to(&pool, b_term, site_b).await;

        // A vocabulary of site B alone.
        let private_b = fresh_category_id();
        create_category(&pool, &private_b).await;
        give_category(&pool, &private_b, site_b).await;
        let b_private = create_term(&pool, &private_b, "B's private", 0).await;
        move_term_to(&pool, b_private, site_b).await;
        sqlx::query("DELETE FROM category WHERE id = $1 AND tenant_id <> $2")
            .bind(&private_b)
            .bind(site_b)
            .execute(&pool)
            .await
            .expect("site B alone has the vocabulary");

        let gather = wire(pool.clone());
        let on_a = trovato_kernel::tenant_scope::Scope {
            tenant: site_a,
            network_host: false,
        };
        let (display, args) = run_args();
        let listed = trovato_kernel::tenant_scope::scope(
            on_a,
            gather.execute_definition_with_stages(
                &term_gather(&shared),
                &display,
                1,
                args.clone(),
                &[LIVE_STAGE_ID],
                &context(),
            ),
        )
        .await
        .expect("gather execution");
        let titles: Vec<&str> = listed
            .items
            .iter()
            .filter_map(|r| r.get("title").and_then(|v| v.as_str()))
            .collect();
        assert_eq!(titles, vec!["A's own"], "site A's terms only: {listed:?}");
        assert_eq!(listed.total, 1, "the total counts site A's terms only");

        let foreign = trovato_kernel::tenant_scope::scope(
            on_a,
            gather.execute_definition_with_stages(
                &term_gather(&private_b),
                &display,
                1,
                args,
                &[LIVE_STAGE_ID],
                &context(),
            ),
        )
        .await
        .expect("gather execution");
        assert!(foreign.items.is_empty(), "no rows: {foreign:?}");
        assert_eq!(foreign.total, 0, "no total either: {foreign:?}");
    });
}

#[test]
fn a_joined_tables_category_does_not_authorize_the_listed_terms() {
    run_test(async {
        let pool = pool().await;
        let owned = fresh_category_id();
        let open = fresh_category_id();
        create_category(&pool, &owned).await;
        create_category(&pool, &open).await;
        sqlx::query("UPDATE category SET owner_type = 'club', owner_id = 'c1' WHERE id = $1")
            .bind(&owned)
            .execute(&pool)
            .await
            .expect("own the vocabulary");
        create_term(&pool, &owned, "Secret", 7).await;
        create_term(&pool, &open, "Bait", 7).await;

        // The listed terms are the owned vocabulary's; a join to terms of
        // equal weight is filtered to the open one, ahead of the base filter.
        let mut definition = term_gather(&owned);
        definition.relationships = vec![trovato_kernel::gather::QueryRelationship {
            name: "peer".to_string(),
            target_table: "category_tag".to_string(),
            join_type: Default::default(),
            local_field: "weight".to_string(),
            foreign_field: "weight".to_string(),
            mode: Default::default(),
            conditions: vec![],
            local_table: None,
        }];
        definition.filters.insert(
            0,
            QueryFilter {
                field: "category_id".to_string(),
                operator: FilterOperator::Equals,
                value: FilterValue::String(open.clone()),
                exposed: false,
                exposed_label: None,
                widget: Default::default(),
                table_alias: Some("peer".to_string()),
            },
        );

        let gather = wire(pool.clone());
        let (display, args) = run_args();
        let result = gather
            .execute_definition_with_stages(
                &definition,
                &display,
                1,
                args,
                &[LIVE_STAGE_ID],
                &context(),
            )
            .await
            .expect("gather execution");
        assert!(result.items.is_empty(), "no owned terms: {result:?}");
        assert_eq!(result.total, 0, "no total either: {result:?}");
    });
}
