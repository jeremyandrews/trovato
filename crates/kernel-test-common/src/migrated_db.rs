//! A migrated scratch database for each test, copied from one template.
//!
//! Running every kernel migration takes seconds, and a test file that gives
//! each test a database of its own used to pay that once per test. Here the
//! first test of a process migrates one template database, and each test gets
//! a copy of it: Postgres copies the migrated files in a fraction of the time,
//! and the copy is the test's own, which no other test can see.
//!
//! A test whose claim is about running the migrations themselves takes an
//! empty [`ScratchDb::create`] and migrates it.

use trovato_test_utils::ScratchDb;

/// The label of the template database, one per test process.
const TEMPLATE: &str = "migrated_template";

/// The most of a label that fits: Postgres cuts a name at 63 bytes, and
/// `trovato_<label>_<uuid>` spends 41 of them. In a longer name the id loses its
/// end, and [`ScratchDb::drop_stale`] no longer knows the database for its own.
const LABEL_MAX: usize = 22;

/// A scratch database named for `label` (its first 22 bytes) with every kernel migration applied,
/// dropped when the returned value is.
///
/// The template is dropped when the process exits, whether its tests passed
/// or failed. A process that was killed drops nothing, so the first call in a
/// process clears the templates, and each call the databases of its `label`,
/// that such a run left ([`ScratchDb::drop_stale`]).
///
/// # Panics
///
/// If `DATABASE_URL` is unset, the server refuses a database, or a migration
/// fails.
pub async fn migrated_scratch_db(label: &str) -> ScratchDb {
    static NAME: tokio::sync::OnceCell<String> = tokio::sync::OnceCell::const_new();
    let template = NAME
        .get_or_init(|| async {
            ScratchDb::drop_stale(TEMPLATE).await;
            let db = ScratchDb::create(TEMPLATE).await;
            trovato_kernel::db::run_migrations(db.pool())
                .await
                .expect("migrate the template database");
            db.keep_as_template_until_exit().await
        })
        .await;
    let label = label.get(..LABEL_MAX).unwrap_or(label);
    ScratchDb::drop_stale(label).await;
    ScratchDb::create_from_template(label, template).await
}
