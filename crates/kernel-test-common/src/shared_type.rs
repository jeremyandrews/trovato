//! A content type several tests use, which outlives every process that uses
//! it: [`SharedContentType`].
//!
//! A test file whose tests share one content type removes it when the last of
//! them ends, because other tests list the content types. Counting the users
//! in a `static` counts one process only. Two processes of one file on one
//! database (the flake gate's two lanes) each kept their own count, so the
//! last test of one deleted the type between the other's making it and its
//! first item of it: `item type ... is not a type of this site` (B575cg).
//!
//! Here each process holds a PostgreSQL advisory lock, shared, while any of
//! its tests uses the type, and only a process that then gets the lock alone
//! deletes it. Every wait asks again on an idle connection rather than waiting
//! inside a statement, for the reason [`crate::site_lock`] gives.
//!
//! The flake gate runs every test file that has a name defined or imported in a
//! changed line here. So the names are this module's own, and nothing is
//! imported: `new` or `use sqlx::PgPool` would select the whole suite, and so
//! would `&'static str`, which it reads as an item called `str`.

/// The name of an advisory lock or a content type: a `str` under a name of its
/// own (see the module docs).
pub type AdvisoryName = str;

/// How long a waiting session is left idle before it asks for its lock again.
const ASK_TYPE_LOCK_AGAIN_AFTER: std::time::Duration = std::time::Duration::from_millis(20);

/// Ask once for an advisory lock, shared.
pub const TRY_ADVISORY_SHARED: &str = "SELECT pg_try_advisory_lock_shared(hashtextextended($1, 0))";
/// Ask once for an advisory lock, alone.
pub const TRY_ADVISORY_ALONE: &str = "SELECT pg_try_advisory_lock(hashtextextended($1, 0))";

/// A connection of its own, for a session advisory lock.
///
/// # Panics
///
/// When the database cannot be reached.
pub async fn advisory_session() -> sqlx::PgConnection {
    // The database the test was pointed at, never a default.
    trovato_test_utils::env::load_dotenv();
    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    <sqlx::PgConnection as sqlx::Connection>::connect(&url)
        .await
        .expect("a connection to hold an advisory lock on")
}

/// Take the advisory lock `key` on `session` with `try_lock` ([`TRY_ADVISORY_SHARED`]
/// or [`TRY_ADVISORY_ALONE`]), asking again until it is free.
///
/// Not `pg_advisory_lock`, which waits inside a statement. A waiting statement
/// is an open transaction, and an index build on `item` waits for those while
/// it holds the table: a test that has this lock and wants the table alone
/// (`triggers::begin_without_triggers`) would then wait for itself.
///
/// # Panics
///
/// When the database refuses the question.
pub async fn ask_until_locked(
    session: &mut sqlx::PgConnection,
    try_lock: &'static AdvisoryName,
    key: &str,
) {
    while !sqlx::query_scalar::<_, bool>(try_lock)
        .bind(key)
        .fetch_one(&mut *session)
        .await
        .expect("ask for an advisory lock")
    {
        tokio::time::sleep(ASK_TYPE_LOCK_AGAIN_AFTER).await;
    }
}

/// A session advisory lock this process holds shared while any of its users
/// runs, on one connection, so every process on the database counts as one
/// holder. A process that needs the state alone takes the same key
/// exclusively, and waits for every other process's users.
pub struct SharedAcrossProcesses {
    key: &'static AdvisoryName,
    held: tokio::sync::Mutex<(usize, Option<sqlx::PgConnection>)>,
}

impl SharedAcrossProcesses {
    /// The lock `key`, held by nobody yet.
    pub const fn with_advisory_key(key: &'static AdvisoryName) -> Self {
        Self {
            key,
            held: tokio::sync::Mutex::const_new((0, None)),
        }
    }

    /// The advisory lock's name.
    pub fn advisory_key(&self) -> &'static AdvisoryName {
        self.key
    }

    /// Count one more user here, taking the shared lock for the first.
    pub async fn join_users(&self) {
        let mut held = self.held.lock().await;
        if held.0 == 0 {
            let mut session = advisory_session().await;
            ask_until_locked(&mut session, TRY_ADVISORY_SHARED, self.key).await;
            held.1 = Some(session);
        }
        held.0 += 1;
    }

    /// Count one user fewer; the last gives the shared lock back and is told
    /// so (`true`).
    pub async fn leave_users(&self) -> bool {
        let mut held = self.held.lock().await;
        held.0 -= 1;
        if held.0 > 0 {
            return false;
        }
        if let Some(mut session) = held.1.take() {
            let _ = sqlx::query("SELECT pg_advisory_unlock_shared(hashtextextended($1, 0))")
                .bind(self.key)
                .execute(&mut session)
                .await;
            let _ = sqlx::Connection::close(session).await;
        }
        true
    }
}

/// A content type several tests of a file use, made by the first and removed
/// by the last, counted over every process on the database.
///
/// ```ignore
/// static POSTS: SharedContentType = SharedContentType::shared_type_named("bg55_feed_path_test", "BG55 Test");
///
/// POSTS.use_type_until_cleanup(app).await; // before anything of the type is made
/// ```
///
/// Its advisory lock has the type's name. The type is removed only when no
/// item of it is left, so each test removes its own items.
pub struct SharedContentType {
    name: &'static AdvisoryName,
    label: &'static AdvisoryName,
    users: SharedAcrossProcesses,
}

impl SharedContentType {
    /// The type `name`, not made yet.
    pub const fn shared_type_named(
        name: &'static AdvisoryName,
        label: &'static AdvisoryName,
    ) -> Self {
        Self {
            name,
            label,
            users: SharedAcrossProcesses::with_advisory_key(name),
        }
    }

    /// The type, without fields, for the length of the calling test. Call it
    /// before anything of the type is made: cleanups run last first, so it is
    /// given back after the test's items are gone.
    pub async fn use_type_until_cleanup(self: &'static SharedContentType, app: &crate::TestApp) {
        self.use_type_with_settings(app, serde_json::json!({ "fields": [] }))
            .await;
    }

    /// [`Self::use_type_until_cleanup`] with `settings`, which every user of the
    /// type gives alike.
    pub async fn use_type_with_settings(
        self: &'static SharedContentType,
        app: &crate::TestApp,
        settings: serde_json::Value,
    ) {
        self.users.join_users().await;
        let db = app.db.clone();
        crate::defer_cleanup(move || async move { self.give_type_back(&db).await });
        self.put_type_row(app, settings).await;
    }

    /// Count one more user and make the type. The caller gives it back with
    /// [`Self::give_type_back`]; a test wants [`Self::use_type_until_cleanup`].
    pub async fn take_type(&self, app: &crate::TestApp) {
        self.users.join_users().await;
        self.put_type_row(app, serde_json::json!({ "fields": [] }))
            .await;
    }

    /// Count one user fewer. The last one here removes the type, unless
    /// another process's test still holds it: then that process's last does.
    pub async fn give_type_back(&self, db: &sqlx::PgPool) {
        if !self.users.leave_users().await {
            return;
        }
        let mut session = advisory_session().await;
        let alone: bool = sqlx::query_scalar(TRY_ADVISORY_ALONE)
            .bind(self.users.advisory_key())
            .fetch_one(&mut session)
            .await
            .unwrap_or(false);
        if alone {
            let _ = sqlx::query("DELETE FROM item_type WHERE type = $1")
                .bind(self.name)
                .execute(db)
                .await;
            let _ = sqlx::query("SELECT pg_advisory_unlock(hashtextextended($1, 0))")
                .bind(self.users.advisory_key())
                .execute(&mut session)
                .await;
        }
        let _ = sqlx::Connection::close(session).await;
    }

    /// Store the type and tell `app` of it.
    async fn put_type_row(&self, app: &crate::TestApp, settings: serde_json::Value) {
        // The insert's trigger takes `roles` rows, as any other item type
        // write does, so another process's type write can deadlock with it;
        // Postgres aborts one side, which asks again.
        for attempt in 1.. {
            let stored = sqlx::query(
                "INSERT INTO item_type \
                 (type, label, description, has_title, title_label, plugin, settings) \
                 VALUES ($1, $2, 'Fixture type', true, 'Title', 'core', $3) \
                 ON CONFLICT (type) DO NOTHING",
            )
            .bind(self.name)
            .bind(self.label)
            .bind(&settings)
            .execute(&app.db)
            .await;
            match stored {
                Ok(_) => break,
                Err(e) if ended_a_deadlock(&e) && attempt < 5 => {}
                Err(e) => panic!("store the shared content type {:?}: {e:?}", self.name),
            }
        }
        app.state
            .content_types()
            .replace(self.name, self.label, Some("Fixture type"), settings)
            .await
            .ok();
    }
}

/// Whether `e` is Postgres refusing a transaction to end a deadlock (40P01).
pub fn ended_a_deadlock(e: &sqlx::Error) -> bool {
    e.as_database_error()
        .and_then(|d| d.code())
        .is_some_and(|code| code == "40P01")
}
