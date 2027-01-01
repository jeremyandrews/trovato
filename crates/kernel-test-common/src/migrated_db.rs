//! A migrated scratch database for each test, copied from one template.
//!
//! Running every kernel migration takes seconds, and a test file that gives
//! each test a database of its own used to pay that once per test. Here the
//! first process on a server that needs it migrates one template database, and
//! each test gets a copy of it: Postgres copies the migrated files in a fraction
//! of the time, and the copy is the test's own, which no other test can see. The
//! template is named for a hash of the migrations and stays, so the other
//! processes of a CI shard copy it too (B686).
//!
//! A test whose claim is about running the migrations themselves takes an
//! empty [`trovato_test_utils::ScratchDb::create`] and migrates it.
//!
//! The types are written with their paths, not imported: the flake gate reads
//! a changed `use` here as a change to every helper that uses the name, which
//! for `ScratchDb` is the whole suite.

/// This process's run.
static MIGRATED_RUN: tokio::sync::OnceCell<trovato_test_utils::ScratchRun> =
    tokio::sync::OnceCell::const_new();

/// What the operator command line tests called their template while they kept
/// one of their own, which each run left for the next to drop.
const FORMER_CLI_TEMPLATE: &str = "cli_migrated_template";

/// A scratch database named for `label` (as much of it as fits) with every
/// kernel migration applied, dropped when the returned value is.
///
/// The template it is copied from stays on the server for the next process
/// ([`trovato_test_utils::standing_template`]). A process that was killed drops
/// none of its copies; the first call in the next process drops all that such
/// runs left, whatever their age, and touches nothing of a run still going on
/// ([`trovato_test_utils::ScratchRun`]).
///
/// # Panics
///
/// If `DATABASE_URL` is unset, the server refuses a database, or a migration
/// fails.
pub async fn migrated_scratch_db(label: &str) -> trovato_test_utils::ScratchDb {
    let template = migrated_template().await;
    trovato_test_utils::ScratchDb::create_from_template(
        &migrated_run().await.scratch_label(label),
        template,
    )
    .await
}

/// [`migrated_scratch_db`], copied file by file, for a test file that drops its
/// copies when the process exits ([`trovato_test_utils::ScratchDb::drop_at_exit`])
/// rather than as each test ends.
///
/// Measured on `config_import_test` (B575bh): each `DROP DATABASE` checkpoints,
/// and with four tests at a time each test's drop waited for the pages of the
/// copies its neighbours had just made to be written out. Its 55 copies took
/// about 40 % of its test time in those drops. Copied file by file, a copy
/// leaves nothing for a checkpoint to write; dropped at exit, no test waits on
/// another's.
///
/// # Panics
///
/// As [`migrated_scratch_db`].
pub async fn migrated_scratch_file_copy(label: &str) -> trovato_test_utils::ScratchDb {
    let template = migrated_template().await;
    trovato_test_utils::ScratchDb::create_from_template_file_copy(
        &migrated_run().await.scratch_label(label),
        template,
    )
    .await
}

/// A scratch database named for `label` with the kernel migrations before the
/// whose file name has `first` in it applied, and not that one: for the tests of
/// a migration that moves rows, which put the old rows in and then migrate.
///
/// # Panics
///
/// As [`migrated_scratch_db`], or when no migration is named so.
pub async fn scratch_db_migrated_before(label: &str, first: &str) -> trovato_test_utils::ScratchDb {
    // One lock, and so one connection, for each template this process uses, and
    // one reading of the migrations.
    type Name = std::sync::Arc<tokio::sync::OnceCell<String>>;
    static BEFORE: std::sync::Mutex<std::collections::BTreeMap<String, Name>> =
        std::sync::Mutex::new(std::collections::BTreeMap::new());
    let run = migrated_run().await;
    let name = BEFORE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .entry(first.to_string())
        .or_default()
        .clone();
    let template = name
        .get_or_init(|| async {
            let migrator = migrations_before(first).await;
            let key = format!("before_{}", hash_of(&migrator));
            trovato_test_utils::standing_template(run, &key, |pool| async move {
                migrator
                    .run(&pool)
                    .await
                    .expect("migrate the template database");
            })
            .await
        })
        .await;
    trovato_test_utils::ScratchDb::create_from_template(&run.scratch_label(label), template).await
}

/// The kernel migrations that sort before the one whose file name has `first`
/// in it.
async fn migrations_before(first: &str) -> sqlx::migrate::Migrator {
    let mut migrator = migrations_on_disk().await;
    let limit = migrator
        .migrations
        .iter()
        .find(|m| m.description.replace(' ', "_").contains(first))
        .map(|m| m.version)
        .unwrap_or_else(|| panic!("no migration is named {first}"));
    migrator.migrations = migrator
        .migrations
        .iter()
        .filter(|m| m.version < limit)
        .cloned()
        .collect();
    migrator
}

async fn migrated_run() -> &'static trovato_test_utils::ScratchRun {
    MIGRATED_RUN
        .get_or_init(|| async {
            let run = trovato_test_utils::ScratchRun::begin_scratch_run().await;
            trovato_test_utils::ScratchDb::drop_stale(FORMER_CLI_TEMPLATE).await;
            run
        })
        .await
}

/// The name of the template with every migration, built as a server builds its
/// own database.
async fn migrated_template() -> &'static str {
    static TEMPLATE: tokio::sync::OnceCell<String> = tokio::sync::OnceCell::const_new();
    TEMPLATE
        .get_or_init(|| async {
            let key = format!("all_{}", hash_of(trovato_kernel::db::migrator()));
            trovato_test_utils::standing_template(migrated_run().await, &key, |pool| async move {
                trovato_kernel::db::run_migrations(&pool)
                    .await
                    .expect("migrate the template database");
            })
            .await
        })
        .await
}

async fn migrations_on_disk() -> sqlx::migrate::Migrator {
    let dir = super::project_root().join("crates/kernel/migrations");
    sqlx::migrate::Migrator::new(dir.as_path())
        .await
        .expect("read the migrations")
}

/// A hash of the migrations, text and all: a changed file is another template.
fn hash_of(migrator: &sqlx::migrate::Migrator) -> String {
    use std::hash::{Hash, Hasher};
    // Not for secrets: two sets of migrations on one server have to differ.
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for migration in migrator.iter() {
        (migration.version, &migration.checksum).hash(&mut hasher);
    }
    format!("{:016x}", hasher.finish())
}
