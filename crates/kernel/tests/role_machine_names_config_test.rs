#![allow(clippy::unwrap_used, clippy::expect_used)]
//! BG96: roles in config files and on sites.
//!
//! A role file carries the machine name and the label, an import never
//! changes a stored role's machine name, and a rename of a site's role label
//! changes neither the site's grants nor any network role.
//!
//! The config half runs against its own scratch database. The site half
//! uses the shared app and removes the site it makes.
//!
//! Requires Postgres + Redis.

mod common;

use common::{defer_cleanup, run_test, shared_app};
use sqlx::PgPool;
use trovato_kernel::config_storage::DirectConfigStorage;
use trovato_kernel::config_storage::yaml::{export_config, import_config};
use trovato_kernel::models::Role;
use uuid::Uuid;

/// The network's two built in roles by id and machine name: rows no other test
/// renames or replaces (a label can change, an id and machine name cannot).
const BUILT_IN_ROLES: &str = "SELECT id, machine_name FROM roles \
     WHERE id IN ('00000000-0000-0000-0000-000000000001', '00000000-0000-0000-0000-000000000002') \
     ORDER BY id";

async fn scratch(label: &str) -> trovato_test_utils::ScratchDb {
    let db = trovato_test_utils::ScratchDb::create(&format!("bg96_{label}")).await;
    trovato_kernel::db::run_migrations(db.pool())
        .await
        .expect("migrate the scratch database");
    db
}

fn role_file(id: &str, machine: &str, label: &str) -> String {
    format!(
        "id: {id}\nmachine_name: {machine}\nlabel: {label}\ncreated: \"2026-01-01T00:00:00Z\"\n\
         permissions:\n- access content\n"
    )
}

async fn rows(pool: &PgPool) -> Vec<(String, String)> {
    sqlx::query_as(
        "SELECT machine_name, name FROM roles WHERE tenant_id IS NULL ORDER BY machine_name",
    )
    .fetch_all(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn config_export_then_import_round_trips_machine_names_and_labels() {
    let first = scratch("roundtrip_a").await;
    let second = scratch("roundtrip_b").await;
    let id = "0193a5a0-0002-7000-8000-0000000000c1";
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(format!("role.{id}.yml")),
        role_file(id, "club_editors", "Club editors"),
    )
    .unwrap();
    let storage = DirectConfigStorage::new(first.pool().clone());
    import_config(&storage, first.pool(), dir.path(), false)
        .await
        .expect("import");

    let out = tempfile::tempdir().unwrap();
    export_config(&storage, first.pool(), out.path(), false)
        .await
        .expect("export");
    let exported = std::fs::read_to_string(out.path().join(format!("role.{id}.yml"))).unwrap();
    assert!(
        exported.contains("machine_name: club_editors"),
        "{exported}"
    );
    assert!(exported.contains("label: Club editors"), "{exported}");

    let other = DirectConfigStorage::new(second.pool().clone());
    import_config(&other, second.pool(), out.path(), false)
        .await
        .expect("import the export");
    let a = rows(first.pool()).await;
    let b = rows(second.pool()).await;
    assert_eq!(a, b);
    assert!(a.contains(&("club_editors".to_string(), "Club editors".to_string())));
}

#[tokio::test]
async fn config_import_never_changes_a_machine_name() {
    let db = scratch("immutable").await;
    let id = "0193a5a0-0002-7000-8000-0000000000c2";
    let storage = DirectConfigStorage::new(db.pool().clone());
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(format!("role.{id}.yml")),
        role_file(id, "first_name", "First"),
    )
    .unwrap();
    import_config(&storage, db.pool(), dir.path(), false)
        .await
        .expect("import");

    // The same id with another machine name is refused and changes nothing.
    std::fs::write(
        dir.path().join(format!("role.{id}.yml")),
        role_file(id, "second_name", "Second"),
    )
    .unwrap();
    let outcome = import_config(&storage, db.pool(), dir.path(), false).await;
    assert!(outcome.is_err(), "a changed machine name is refused");
    let stored = rows(db.pool()).await;
    assert!(stored.contains(&("first_name".to_string(), "First".to_string())));
    assert!(!stored.iter().any(|(m, _)| m == "second_name"));

    // The same machine name with a new label is a rename and is accepted.
    std::fs::write(
        dir.path().join(format!("role.{id}.yml")),
        role_file(id, "first_name", "Renamed"),
    )
    .unwrap();
    import_config(&storage, db.pool(), dir.path(), false)
        .await
        .expect("a label change imports");
    assert!(
        rows(db.pool())
            .await
            .contains(&("first_name".to_string(), "Renamed".to_string()))
    );
}

#[test]
fn a_site_role_rename_changes_no_grant_and_no_network_role() {
    run_test(async {
        let app = shared_app().await;
        let site = Uuid::now_v7();
        let machine = format!("bg96_{}", site.simple());
        sqlx::query("INSERT INTO tenant (id, name, machine_name) VALUES ($1, $2, $3)")
            .bind(site)
            .bind(&machine)
            .bind(&machine)
            .execute(&app.db)
            .await
            .unwrap();
        let db = app.db.clone();
        defer_cleanup(move || async move {
            sqlx::query("DELETE FROM tenant WHERE id = $1")
                .bind(site)
                .execute(&db)
                .await
                .unwrap();
        });
        sqlx::query(
            "INSERT INTO role_permissions (role_id, permission) \
             SELECT id, 'search content' FROM roles \
             WHERE tenant_id = $1 AND machine_name = 'authenticated' \
             ON CONFLICT DO NOTHING",
        )
        .bind(site)
        .execute(&app.db)
        .await
        .unwrap();

        let network_before: Vec<(Uuid, Option<String>)> = sqlx::query_as(BUILT_IN_ROLES)
            .fetch_all(&app.db)
            .await
            .unwrap();
        let account = Uuid::now_v7();
        let before = Role::site_assignments(&app.db, account, site)
            .await
            .unwrap();
        assert!(before.permissions.contains(&"search content".to_string()));
        assert!(
            before.roles.iter().any(|r| r == "authenticated"),
            "{:?}",
            before.roles
        );

        sqlx::query(
            "UPDATE roles SET local_name = 'Everyone here' \
             WHERE tenant_id = $1 AND machine_name = 'authenticated'",
        )
        .bind(site)
        .execute(&app.db)
        .await
        .unwrap();

        let after = Role::site_assignments(&app.db, account, site)
            .await
            .unwrap();
        assert_eq!(
            before.permissions, after.permissions,
            "the site's grants hold"
        );
        assert_eq!(
            before.roles, after.roles,
            "the role is still known by its machine name"
        );
        let network_after: Vec<(Uuid, Option<String>)> = sqlx::query_as(BUILT_IN_ROLES)
            .fetch_all(&app.db)
            .await
            .unwrap();
        assert_eq!(
            network_before, network_after,
            "the network's built in roles were not touched"
        );
    });
}

#[tokio::test]
async fn config_import_refuses_a_built_in_machine_name_under_another_id() {
    let db = scratch("builtin").await;
    let storage = DirectConfigStorage::new(db.pool().clone());
    let dir = tempfile::tempdir().unwrap();
    let id = "0193a5a0-0002-7000-8000-0000000000c3";
    std::fs::write(
        dir.path().join(format!("role.{id}.yml")),
        role_file(id, "authenticated", "Everyone"),
    )
    .unwrap();
    assert!(
        import_config(&storage, db.pool(), dir.path(), false)
            .await
            .is_err(),
        "the built in role keeps its id"
    );
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM roles WHERE machine_name = 'authenticated' AND tenant_id IS NULL",
    )
    .fetch_all(db.pool())
    .await
    .unwrap();
    assert_eq!(
        ids,
        [trovato_kernel::models::role::well_known::AUTHENTICATED_ROLE_ID]
    );
}

#[tokio::test]
async fn config_import_keeps_two_legacy_labels_that_derive_one_machine_name_apart() {
    let db = scratch("collide").await;
    let storage = DirectConfigStorage::new(db.pool().clone());
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (
        "0193a5a0-0002-7000-8000-0000000000c4",
        "0193a5a0-0002-7000-8000-0000000000c5",
    );
    for (id, label, permission) in [
        (a, "Content Editor", "edit any content"),
        (b, "content-editor", "publish content"),
    ] {
        std::fs::write(
            dir.path().join(format!("role.{id}.yml")),
            format!(
                "id: {id}\nname: {label}\ncreated: \"2026-01-01T00:00:00Z\"\n\
                 permissions:\n- {permission}\n"
            ),
        )
        .unwrap();
    }
    let outcome = import_config(&storage, db.pool(), dir.path(), false).await;
    assert!(outcome.is_err(), "the second label is not the first role");
    // Whichever was written first keeps its own grant: the other never
    // replaced or absorbed it.
    let grants: Vec<(String, String)> = sqlx::query_as(
        "SELECT r.name, rp.permission FROM roles r JOIN role_permissions rp ON rp.role_id = r.id \
         WHERE r.id IN ($1, $2) ORDER BY r.name",
    )
    .bind(a.parse::<Uuid>().unwrap())
    .bind(b.parse::<Uuid>().unwrap())
    .fetch_all(db.pool())
    .await
    .unwrap();
    assert!(grants.len() <= 1, "{grants:?}");
}
