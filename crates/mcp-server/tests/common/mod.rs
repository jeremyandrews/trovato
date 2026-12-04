#![allow(clippy::unwrap_used, clippy::expect_used)]
// Not every target that says `mod common;` uses every helper.
#![allow(dead_code)]
//! Shared test infrastructure for MCP server integration tests.
//!
//! Uses the same shared-runtime pattern as kernel integration tests
//! to avoid PgPool connection staling across test runtimes.

use std::sync::OnceLock;

use uuid::Uuid;

use trovato_kernel::Config;
use trovato_kernel::models::User;
use trovato_kernel::state::AppState;
use trovato_kernel::tap::UserContext;

use trovato_mcp::server::TrovatoMcpServer;

/// Shared Tokio runtime that outlives all test runtimes.
///
/// `.env` is loaded from here, once per binary, before the runtime's worker
/// threads exist. That is *not* the same as "before any thread exists" — libtest
/// has already spawned a thread per test — which is why the load goes through the
/// workspace environment lock rather than calling `dotenvy` directly.
pub static SHARED_RT: std::sync::LazyLock<tokio::runtime::Runtime> =
    std::sync::LazyLock::new(|| {
        // `dotenvy::dotenv` calls `set_var` for every line it applies, so it is an
        // environment mutation like any other and takes the same lock.
        trovato_test_utils::env::load_dotenv();

        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("Failed to build shared test runtime")
    });

/// Global shared test context — initialized once.
static SHARED_CTX: OnceLock<TestContext> = OnceLock::new();

/// Run an async test body on the shared runtime.
pub fn run_test<F: std::future::Future<Output = ()> + Send>(f: F) {
    SHARED_RT.block_on(f);
}

/// Get the shared test context.
pub async fn shared_app() -> &'static TestContext {
    SHARED_CTX.get_or_init(|| {
        let handle = SHARED_RT.handle().clone();
        std::thread::spawn(move || handle.block_on(TestContext::new()))
            .join()
            .expect("TestContext init thread panicked")
    })
}

/// The project root, resolved from this crate's manifest directory.
///
/// Tests run with `crates/mcp-server/` as the working directory, so the template
/// and static defaults (`./templates`, `./static`) resolve to nothing and have to
/// be built from here.
fn project_root() -> std::path::PathBuf {
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| ".".to_string());
    std::path::Path::new(&manifest_dir)
        .parent() // crates/
        .and_then(|p| p.parent()) // project root
        .unwrap_or(std::path::Path::new("."))
        .to_path_buf()
}

/// Shared test context with AppState and pre-created test users.
pub struct TestContext {
    pub state: AppState,
    /// Admin user for privileged operations.
    pub admin_user: User,
    /// Admin user context with pre-loaded permissions.
    pub admin_user_ctx: UserContext,
    /// Unprivileged user context (no roles/permissions).
    pub unprivileged_user_ctx: UserContext,
    /// A `full` token of the admin user, for [`TestContext::mcp_server`].
    pub admin_token: String,
    /// A `full` token of the unprivileged user.
    unprivileged_token: String,
}

impl TestContext {
    async fn new() -> Self {
        let mut config = Config::from_env().expect("Failed to load config");
        let project_root = project_root();
        // Field overrides rather than environment writes. `templates_dirs` and
        // `static_dirs` used to need `set_env_default`, because the theme engine
        // and the static-file handler read the variables themselves; they are
        // `Config` fields now. Each still defers to the environment when it says
        // something.
        if std::env::var_os("TEMPLATES_DIR").is_none() {
            config.templates_dirs = vec![project_root.join("templates")];
        }
        if std::env::var_os("STATIC_DIR").is_none() {
            config.runtime.static_dirs = vec![project_root.join("static")];
        }
        if std::env::var_os("DATABASE_MAX_CONNECTIONS").is_none() {
            config.database_max_connections = 10;
        }
        let state = AppState::new(&config)
            .await
            .expect("Failed to initialize AppState");

        // Create admin user
        let admin_user = create_test_user(state.db(), "mcp_test_admin", true).await;
        let admin_user_ctx = trovato_mcp::auth::build_user_context(&state, &admin_user)
            .await
            .expect("build admin user context");

        // Create unprivileged user (no roles/permissions)
        let unprivileged_user = create_test_user(state.db(), "mcp_test_nopriv", false).await;
        let unprivileged_user_ctx =
            trovato_mcp::auth::build_user_context(&state, &unprivileged_user)
                .await
                .expect("build unprivileged user context");

        let admin_token = full_token(&state, admin_user.id).await;
        let unprivileged_token = full_token(&state, unprivileged_user.id).await;

        Self {
            state,
            admin_user,
            admin_user_ctx,
            unprivileged_user_ctx,
            admin_token,
            unprivileged_token,
        }
    }

    /// Build an MCP server instance for the unprivileged user.
    pub fn unprivileged_mcp_server(&self) -> TrovatoMcpServer {
        TrovatoMcpServer::new(self.state.clone(), self.unprivileged_token.clone())
    }

    /// Build an MCP server instance for the admin user.
    pub fn mcp_server(&self) -> TrovatoMcpServer {
        TrovatoMcpServer::new(self.state.clone(), self.admin_token.clone())
    }
}

/// A `full` token for `user_id`, under a name of its own.
///
/// The accounts are shared by every test binary, so a token is never deleted by
/// the shared name: another binary's live token would go with it. The binary
/// that minted one cannot delete it when it exits (nothing runs after the last
/// test), so a day old token of this name is swept at the next start instead;
/// the user rows outlive a run, and the tokens go with them when a test
/// deletes its user.
async fn full_token(state: &AppState, user_id: Uuid) -> String {
    let _ = sqlx::query(
        "DELETE FROM api_tokens WHERE user_id = $1 AND name LIKE 'mcp test %' \
         AND created < NOW() - INTERVAL '1 day'",
    )
    .bind(user_id)
    .execute(state.db())
    .await;
    let name = format!("mcp test {}", Uuid::now_v7().simple());
    let (_, raw) = trovato_kernel::models::api_token::ApiToken::create(
        state.db(),
        user_id,
        &name,
        &trovato_kernel::auth_scope::TokenGrant::full(),
    )
    .await
    .expect("mint a test token");
    raw
}

/// Create a test user in the database, returning the `User` model.
async fn create_test_user(pool: &sqlx::PgPool, username: &str, is_admin: bool) -> User {
    use argon2::{
        Argon2,
        password_hash::{PasswordHasher, SaltString, rand_core::OsRng},
    };

    let password = "testpassword12";
    let password_owned = password.to_owned();

    let password_hash = tokio::task::spawn_blocking(move || {
        let salt = SaltString::generate(&mut OsRng);
        let params = argon2::Params::new(4 * 1024, 1, 1, None).expect("test Argon2 params");
        let argon2 = Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params);
        argon2
            .hash_password(password_owned.as_bytes(), &salt)
            .expect("hash password")
            .to_string()
    })
    .await
    .expect("hash task");

    let id = Uuid::now_v7();
    let email = format!("{username}@test.local");

    sqlx::query(
        r#"
        INSERT INTO users (id, name, pass, mail, status, is_admin)
        VALUES ($1, $2, $3, $4, 1, $5)
        ON CONFLICT ((LOWER(name))) DO UPDATE SET pass = $3, is_admin = $5
        RETURNING id
        "#,
    )
    .bind(id)
    .bind(username)
    .bind(&password_hash)
    .bind(&email)
    .bind(is_admin)
    .execute(pool)
    .await
    .expect("create test user");

    // Load the user back to get the definitive record
    User::find_by_name(pool, username)
        .await
        .expect("find user")
        .expect("user should exist")
}

/// A user created for one test, holding exactly the permissions it asked for
/// through a role of its own, and the MCP server acting as them. The invoker
/// loads permissions from the database on every call, so a caller has to be
/// real. Call [`Caller::cleanup`] at the end of the test.
pub struct Caller {
    pub server: TrovatoMcpServer,
    pub user_id: Uuid,
    role_id: Uuid,
}

impl TestContext {
    /// Create a user holding `permissions`, and the server acting as them.
    pub async fn caller_holding(&self, permissions: &[&str]) -> Caller {
        use trovato_kernel::models::Role;

        let name = format!("mcp_t_{}", Uuid::now_v7().simple());
        let user = create_test_user(self.state.db(), &name, false).await;
        let role = Role::create(
            self.state.db(),
            &format!("mcp-role-{}", Uuid::now_v7().simple()),
        )
        .await
        .expect("create role");
        for permission in permissions {
            Role::add_permission(self.state.db(), role.id, permission)
                .await
                .expect("add permission");
        }
        Role::assign_to_user(self.state.db(), user.id, role.id)
            .await
            .expect("assign role");
        self.state.permissions().invalidate_user(user.id);
        let raw = full_token(&self.state, user.id).await;
        Caller {
            server: TrovatoMcpServer::new(self.state.clone(), raw),
            user_id: user.id,
            role_id: role.id,
        }
    }
}

impl Caller {
    /// Delete the user, their role and their audit rows.
    pub async fn cleanup(self, ctx: &TestContext) {
        let pool = ctx.state.db();
        let _ = sqlx::query("DELETE FROM tool_invocation WHERE user_id = $1")
            .bind(self.user_id)
            .execute(pool)
            .await;
        let _ = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(self.user_id)
            .execute(pool)
            .await;
        let _ = trovato_kernel::models::Role::delete(pool, self.role_id).await;
        ctx.state.permissions().invalidate_user(self.user_id);
    }
}
