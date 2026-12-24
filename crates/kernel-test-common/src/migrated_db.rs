//! A migrated scratch database for each test, copied from one template.
//!
//! Running every kernel migration takes seconds, and a test file that gives
//! each test a database of its own used to pay that once per test. Here the
//! first test of a process migrates one template database, and each test gets
//! a copy of it: Postgres copies the migrated files in a fraction of the time,
//! and the copy is the test's own, which no other test can see.
//!
//! A test whose claim is about running the migrations themselves takes an
//! empty [`trovato_test_utils::ScratchDb::create`] and migrates it.
//!
//! The types are written with their paths, not imported: the flake gate reads
//! a changed `use` here as a change to every helper that uses the name, which
//! for `ScratchDb` is the whole suite.

/// This process's run and the name of its migrated template.
static MIGRATED_RUN: tokio::sync::OnceCell<(trovato_test_utils::ScratchRun, String)> =
    tokio::sync::OnceCell::const_new();

/// What the operator command line tests called their template while they kept
/// one of their own, which each run left for the next to drop.
const FORMER_CLI_TEMPLATE: &str = "cli_migrated_template";

/// A scratch database named for `label` (as much of it as fits) with every
/// kernel migration applied, dropped when the returned value is.
///
/// The template is dropped when the process exits, whether its tests passed
/// or failed. A process that was killed drops nothing; the first call in the
/// next process drops all that such runs left, whatever its age, and touches
/// nothing of a run still going on ([`trovato_test_utils::ScratchRun`]).
///
/// # Panics
///
/// If `DATABASE_URL` is unset, the server refuses a database, or a migration
/// fails.
pub async fn migrated_scratch_db(label: &str) -> trovato_test_utils::ScratchDb {
    let (run, template) = MIGRATED_RUN
        .get_or_init(|| async {
            let run = trovato_test_utils::ScratchRun::begin_scratch_run().await;
            trovato_test_utils::ScratchDb::drop_stale(FORMER_CLI_TEMPLATE).await;
            let db = trovato_test_utils::ScratchDb::create(&run.scratch_label("template")).await;
            trovato_kernel::db::run_migrations(db.pool())
                .await
                .expect("migrate the template database");
            (run, db.keep_until_exit().await)
        })
        .await;
    trovato_test_utils::ScratchDb::create_from_template(&run.scratch_label(label), template).await
}
