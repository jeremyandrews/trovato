//! Trovato Kernel
//!
//! HTTP server, plugin runtime, and core services.

mod password_prompt;

use trovato_kernel::{
    cache, config_storage, content, db, form, generate, i18n, import, metrics, migrate, models,
    plugin, routes, services, session, system_log, tap, telemetry, tenant_scope, theme,
};

use std::net::SocketAddr;
use std::sync::Arc;

use anyhow::{Context, Result};
use axum::Router;
use axum::http::{HeaderValue, Method};
use clap::{Parser, Subcommand};
use tower_http::cors::CorsLayer;
use tower_sessions::cookie::SameSite;
use tracing::{error, info, warn};
use tracing_subscriber::util::SubscriberInitExt;
use uuid::Uuid;

use trovato_kernel::audit::{SecurityEvent, SecurityEventKind};
use trovato_kernel::cache::generation::CacheKind;
use trovato_kernel::config::Config;
use trovato_kernel::routes::health::WaitingServer;
use trovato_kernel::state::AppState;

#[derive(Parser)]
// `version` reads CARGO_PKG_VERSION, which is the one project version from the
// workspace Cargo.toml, so `trovato --version` cannot drift from the release.
#[command(name = "trovato", about = "Trovato", version)]
struct Cli {
    /// Run the command as this account, with exactly the access its roles grant.
    /// Without it a command runs as the `system` service account.
    #[arg(long = "as", global = true, value_name = "USER")]
    acting_as: Option<String>,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum AiAction {
    /// Show the effective state and reason for every feature.
    Status,
    /// Disable all AI or one feature.
    Off {
        #[arg(long)]
        reason: String,
        #[arg(long)]
        feature: Option<services::ai_switch::AiFeature>,
    },
    /// Clear the emergency restriction or enable one feature.
    On {
        #[arg(long)]
        feature: Option<services::ai_switch::AiFeature>,
    },
}

async fn run_ai_command(action: AiAction) -> Result<()> {
    let config = Config::from_env()?;
    let pool = sqlx::postgres::PgPoolOptions::new().connect_lazy(&config.database_url)?;
    let ai = services::ai_provider::AiProviderService::from_env(pool)?;
    let actor = format!(
        "CLI {}",
        std::env::var("USER").unwrap_or_else(|_| "operator".into())
    );
    let changing = !matches!(action, AiAction::Status);
    match action {
        AiAction::Status => (),
        AiAction::Off { reason, feature } => ai.set_ai_off(true, feature, &actor, &reason).await?,
        AiAction::On { feature } => {
            ai.set_ai_off(false, feature, &actor, "enabled by CLI")
                .await?;
        }
    }
    if changing {
        tracing::info!("{}", bump_from_cli(&config, &[CacheKind::SiteConfig]).await);
    }
    println!("{}", serde_json::to_string_pretty(&ai.ai_status().await)?);
    Ok(())
}

#[derive(Subcommand)]
enum Commands {
    /// Start the HTTP server (default).
    Serve,
    /// Install the site unattended: create the first administrator, record
    /// the site name and mail, and mark the site installed, with no browser
    /// involved. Meant to run once before `serve` in a container start
    /// command; safe to put there on every start, since an installed site
    /// exits 0 and changes nothing.
    ///
    /// The password is read from stdin (`--admin-password-stdin`) or a file
    /// named by TROVATO_INSTALL_ADMIN_PASSWORD_FILE, never from an argument
    /// or from the password itself in an environment variable. Every other
    /// value may come from its flag or from TROVATO_INSTALL_ADMIN_USER,
    /// TROVATO_INSTALL_ADMIN_MAIL, TROVATO_INSTALL_SITE_NAME or
    /// TROVATO_INSTALL_SITE_MAIL; a flag wins over its environment variable.
    Install {
        /// The first administrator's username.
        #[arg(long, value_name = "NAME")]
        admin_user: Option<String>,
        /// The first administrator's email address. Optional: without one
        /// the administrator gets no mail and cannot reset its password by
        /// email.
        #[arg(long, value_name = "MAIL")]
        admin_mail: Option<String>,
        /// Read the administrator's password from stdin (min 12 characters).
        #[arg(long)]
        admin_password_stdin: bool,
        /// The site's name.
        #[arg(long, value_name = "NAME")]
        site_name: Option<String>,
        /// The site's email address.
        #[arg(long, value_name = "MAIL")]
        site_mail: Option<String>,
    },
    /// Inspect or change the site's AI restrictions.
    Ai {
        #[command(subcommand)]
        action: AiAction,
    },
    /// Plugin management commands.
    Plugin {
        #[command(subcommand)]
        action: PluginAction,
    },
    /// Configuration export/import commands.
    Config {
        #[command(subcommand)]
        action: ConfigAction,
    },
    /// User management commands.
    User {
        #[command(subcommand)]
        action: UserAction,
    },
    /// Cache commands.
    Cache {
        #[command(subcommand)]
        action: CacheAction,
    },
    /// Interface translation commands.
    Locale {
        #[command(subcommand)]
        action: LocaleAction,
    },
    /// Network mail settings: one site's own sending limits, and the list
    /// of addresses no site may mail.
    Mail {
        #[command(subcommand)]
        action: MailAction,
    },
    /// Text messages (SMS or a chat gateway): queue one to test the
    /// `message.send` slot.
    Message {
        #[command(subcommand)]
        action: MessageAction,
    },
    /// The resident queue runner: drain queued jobs on a short cycle of
    /// their own instead of at each cron run. The same setting as the cron
    /// report's (`/admin/reports/cron`), for scripted setups.
    QueueRunner {
        #[command(subcommand)]
        action: QueueRunnerAction,
    },
    /// Moving the site to another domain.
    Domain {
        #[command(subcommand)]
        action: DomainAction,
    },
    /// Static search index commands.
    Search {
        #[command(subcommand)]
        action: SearchAction,
    },
    /// The item reference index (`item_reference`): which items reference
    /// which.
    References {
        #[command(subcommand)]
        action: ReferencesAction,
    },
    /// The aggregate store (`item_aggregate`): counts kept as items change,
    /// and the tag index they move with.
    Aggregates {
        #[command(subcommand)]
        action: AggregatesAction,
    },
    /// Item and revision management commands.
    Item {
        #[command(subcommand)]
        action: ItemAction,
    },
    /// Read a Drupal 10 or 11 site and write what Trovato can load.
    Drupal {
        #[command(subcommand)]
        action: DrupalAction,
    },
    /// Review, publish and discard stage content (B429): see what publishing a
    /// stage will change, then publish exactly that.
    Stage {
        #[command(subcommand)]
        action: StageAction,
    },
    /// Import content from another site, keeping each record's id and dates.
    ///
    /// Reads newline delimited JSON, one record per line
    /// (`docs/design/import.md`), and writes the whole file in one
    /// transaction, each record checked as the forms check it. A record
    /// identical to what is stored changes nothing, so a rerun reports 0
    /// changes. Any record that fails is reported with its line number, and
    /// nothing is written. Exits nonzero on any failure.
    ///
    /// When a server is serving the site, the file is handed to it as an
    /// import job and runs inside that server, which already holds the
    /// plugins and templates; this command waits and prints the same result.
    /// With no server running it imports in this process, and says so.
    Import {
        /// The file to import (`-` reads stdin).
        file: std::path::PathBuf,
        /// Check every record and report what would change; write nothing.
        #[arg(long)]
        dry_run: bool,
        /// Import in this process even when a server is running (an offline
        /// load, a fresh install).
        #[arg(long)]
        in_process: bool,
        /// Import into this site (its machine name) rather than the
        /// main site.
        #[arg(long)]
        site: Option<String>,
        /// Register a `file` record even when its file is over the upload
        /// limit that applies to its owner and type, with a warning in the
        /// summary. Without it such a record is refused on its own and the
        /// rest of the file is imported. Runs in this process.
        #[arg(long)]
        skip_upload_limits: bool,
    },
    /// Write part of the site as import records, for `trovato import`.
    Export {
        #[command(subcommand)]
        action: ExportAction,
    },
    /// Apply pending kernel and plugin migrations, under one lock.
    ///
    /// Safe to run from several places at once: a second run waits for the
    /// first, then finds nothing to do. Exits nonzero on any failure.
    Migrate {
        /// List applied, pending and unknown (newer) migrations; change nothing.
        #[arg(long, conflicts_with = "dry_run")]
        status: bool,
        /// List what would be applied; change nothing.
        #[arg(long)]
        dry_run: bool,
        /// Say whether this release may migrate the schema, and exit nonzero
        /// when it may not; change nothing.
        #[arg(long, conflicts_with_all = ["status", "dry_run"])]
        check: bool,
        /// Every server is stopped: migrate a schema that is more than one
        /// release behind, within one major version. Take a backup first.
        #[arg(long, conflicts_with_all = ["status", "dry_run"])]
        servers_stopped: bool,
        /// Seconds a migration statement may wait for a table lock before it
        /// fails and is tried again; 0 waits forever.
        #[arg(long, default_value_t = migrate::Policy::default().lock_timeout.as_secs())]
        lock_timeout: u64,
        /// Tries a migration gets when it keeps hitting the lock timeout.
        #[arg(long, default_value_t = migrate::Policy::default().attempts)]
        lock_attempts: u32,
        /// Milliseconds the wait between tries starts from; it doubles each
        /// try, up to 5 seconds, and is drawn at random below that.
        #[arg(long, default_value_t = migrate::Policy::default().backoff.as_millis() as u64)]
        retry_backoff_ms: u64,
    },
    /// Write a deterministic generated site of the given size into
    /// DATABASE_URL, for performance tests and benchmarks (BG14), or with
    /// `--demo themes` the theme demo sites. The same options always write
    /// the same rows.
    Generate {
        /// Blog posts to write.
        #[arg(long, required_unless_present = "demo")]
        items: Option<u64>,
        /// Write a demo instead of a site of a size: `themes`, the five sites
        /// at `<name>.demo.test` the theme checks read, from `assets/demo/`.
        /// The size options do not apply to it and are refused beside it.
        #[arg(
            long,
            value_enum,
            conflicts_with_all = ["items", "comments", "tags", "users", "media", "menu_links", "tiles", "seed", "batch", "parallel"]
        )]
        demo: Option<generate::demo::Demo>,
        /// Comments in total, spread over the newest posts first
        /// (default: one per post).
        #[arg(long)]
        comments: Option<u64>,
        /// Terms in the tags vocabulary.
        #[arg(long, default_value_t = 500)]
        tags: u64,
        /// Members (an administrator, gen_admin, is extra).
        #[arg(long, default_value_t = 1000)]
        users: u64,
        /// Media items of the five default media types (`trovato_media`),
        /// mostly images, each owning one file row; no file is stored.
        #[arg(long, default_value_t = 0)]
        media: u64,
        /// Menu link items in the main menu, one in ten at its top. No page
        /// draws them yet.
        #[arg(long, default_value_t = 0)]
        menu_links: u64,
        /// Tile items of the eight tile types, one of each in turn, each
        /// published on Live.
        #[arg(long, default_value_t = 0)]
        tiles: u64,
        /// The seed every value is derived from.
        #[arg(long, default_value_t = 1)]
        seed: u64,
        /// Rows per statement.
        #[arg(long, default_value_t = 20_000)]
        batch: u64,
        /// Statements in flight at once.
        #[arg(long, default_value_t = 16)]
        parallel: usize,
        /// The password of every generated account, `gen_admin` included.
        /// Required: a known default would be a working administrator login
        /// on any generated site that can be reached.
        #[arg(long)]
        admin_password: String,
    },
    /// Uploaded file commands.
    Files {
        #[command(subcommand)]
        action: FilesAction,
    },
    /// Hosted-site commands (BG4 part a).
    Site {
        #[command(subcommand)]
        action: SiteAction,
    },
    /// Site themes.
    Theme {
        #[command(subcommand)]
        action: ThemeAction,
    },
    /// Document commands: no database, Redis or config needed.
    Doc {
        #[command(subcommand)]
        action: DocAction,
    },
}

#[derive(Subcommand)]
enum ThemeAction {
    /// Set the theme of the site answering at a host, and its settings,
    /// checked as a save from the appearance screen is, as a network
    /// administrator. Live without a restart.
    Set {
        /// A host name the site answers at, or several, separated by commas,
        /// each site set in turn.
        #[arg(value_delimiter = ',', required = true)]
        host: Vec<String>,
        /// The theme's machine name.
        machine_name: String,
        /// A JSON file of settings for that theme (`docs/design/themes.md`,
        /// "Settings schema"); left out, the site keeps any it saved.
        #[arg(long)]
        settings: Option<std::path::PathBuf>,
    },
    /// Offer a theme to one site, as a network administrator. The only way a
    /// site may choose a theme marked `extra_only`; no other site is offered
    /// it. The site keeps the theme it uses.
    Offer {
        /// The theme's machine name.
        theme: String,
        /// The site's machine name (`trovato site list`).
        site: String,
    },
}

#[derive(Subcommand)]
enum DocAction {
    /// Convert a DOCX, ODT, HTML or text file to Markdown on stdout.
    Convert {
        /// The document to convert.
        file: std::path::PathBuf,
        /// Write the extracted images into this directory.
        #[arg(long)]
        images_dir: Option<std::path::PathBuf>,
        /// Print the quality report as JSON on stderr.
        #[arg(long)]
        report: bool,
    },
}

#[derive(Subcommand)]
enum SiteAction {
    /// Create a site: a tenant, its primary domain under `BASE_DOMAIN` (when
    /// configured), and an owner membership, live without a restart.
    Create {
        /// URL-safe machine name (lowercase letters, digits, `-`, `_`); also
        /// the label under `BASE_DOMAIN` (`{machine_name}.{BASE_DOMAIN}`).
        machine_name: String,
        /// Human-readable name shown in network administration.
        #[arg(long)]
        name: Option<String>,
        /// Username of the site's owner: an account made on the new site,
        /// holding the site's owner role, with no password until one is set
        /// with `trovato user reset-password --site`.
        #[arg(long)]
        owner: String,
        /// The owner account's email address (optional).
        #[arg(long)]
        owner_mail: Option<String>,
        /// An additional custom domain for this site (added by a network
        /// administrator only, see `docs/design/hosted-tenancy.md`).
        #[arg(long)]
        domain: Option<String>,
    },
    /// A site's members: add one, or list them.
    Member {
        #[command(subcommand)]
        action: SiteMemberAction,
    },
    /// A site's own roles.
    Role {
        #[command(subcommand)]
        action: SiteRoleAction,
    },
    /// A site's items.
    Item {
        #[command(subcommand)]
        action: SiteItemAction,
    },
    /// A site's own static files, served under `/static/` on its addresses.
    Static {
        #[command(subcommand)]
        action: SiteStaticAction,
    },
    /// Give an existing site its own copy of one of the network's templates.
    /// A new site gets a copy of each when it is created; a site made before a
    /// template existed gets it here. A `role` is an ordinary network role,
    /// copied with the permissions a site role may hold and given to nobody
    /// (the site's owner gives it). An `item_type` is an item type the main
    /// site wrote, copied with all its fields. A `category` is a category of the
    /// main site, copied without its tags. A site that already has one of the
    /// name keeps it as it is, unless `--replace`.
    AdoptTemplate {
        /// The site's machine name.
        machine_name: String,
        /// The template's kind: `role`, `item_type` or `category`.
        kind: String,
        /// The template's id: its machine name.
        id: String,
        /// Give the site's copy the template's permissions as they are now,
        /// adding what it lacks and taking away what the template does not
        /// hold, and print both. The site's own AI permissions (`use ai`,
        /// `configure ai`, `view ai usage`) are never copied nor taken away:
        /// only the site's owner gives them. An item type is made as the
        /// template is now, and the fields it gains and loses are printed; the
        /// site's items keep what they hold. A category takes the template's
        /// label, description, hierarchy, weight and tag type, and keeps its tags.
        #[arg(long)]
        replace: bool,
    },
    /// The catalogue: every item type, gather and text format the kernel and
    /// the enabled plugins ship, one per line as owner, kind, id and state:
    /// `shipped` (stored as the code shipped it), `edited` (changed since, an
    /// operator's edit, which is kept) or `missing` (not stored).
    Catalogue {
        /// Print JSON, with both hashes of each definition.
        #[arg(long)]
        json: bool,
    },
    /// A site's domains.
    Domain {
        #[command(subcommand)]
        action: SiteDomainAction,
    },
    /// Disable a site: it answers 503 "not available" to everyone but its
    /// own members, live without a restart.
    Disable {
        /// The site's machine name.
        machine_name: String,
    },
    /// Enable a disabled site again, live without a restart.
    Enable {
        /// The site's machine name.
        machine_name: String,
    },
    /// The catalogue plugins a site runs.
    Plugin {
        #[command(subcommand)]
        action: SitePluginAction,
    },
    /// A site's own limits: its request and write budgets, a minute counted
    /// on its own host across every server, and its share of the redirect
    /// and alias caches, a percentage. Show them, set any, or clear them back
    /// to the install wide defaults (`rate_limit.site`,
    /// `rate_limit.site_writes`, `rate_limit.site_cache_share`). `default`
    /// names the network itself, which has only a cache share. With
    /// `--default-cache-share` and no site, set the install wide share; with
    /// `--report`, print the sites that met a limit in the last 7 days. Live
    /// on every server within a second.
    Limits {
        /// The site's machine name (`default` for the network).
        #[arg(required_unless_present_any = ["report", "default_cache_share"])]
        machine_name: Option<String>,
        /// Requests a minute on the site's host (static files excepted).
        #[arg(long)]
        requests: Option<u32>,
        /// Writes (any method but GET, HEAD and OPTIONS) a minute on the
        /// site's host.
        #[arg(long)]
        writes: Option<u32>,
        /// The site's share of each of the redirect and alias caches, a
        /// percentage from 1 to 100.
        #[arg(long, value_parser = clap::value_parser!(u8).range(1..=100))]
        cache_share: Option<u8>,
        /// Give the site the install wide defaults again.
        #[arg(long, conflicts_with_all = ["requests", "writes", "cache_share"])]
        clear: bool,
        /// Set the install wide cache share, a percentage from 1 to 100, for
        /// every site without its own (`TROVATO_RATE_LIMIT_SITE_CACHE_SHARE`,
        /// when set, wins over it).
        #[arg(
            long,
            value_parser = clap::value_parser!(u8).range(1..=100),
            conflicts_with_all = ["machine_name", "requests", "writes", "cache_share", "clear"]
        )]
        default_cache_share: Option<u8>,
        /// Print every site that met a limit in the last 7 days, most events
        /// in the last 24 hours first: the network administrator's report
        /// (`/admin/network/limits`) as plain text.
        #[arg(
            long,
            conflicts_with_all = ["machine_name", "requests", "writes", "cache_share", "clear", "default_cache_share"]
        )]
        report: bool,
    },
}

#[derive(Subcommand)]
enum SitePluginAction {
    /// Enable a catalogue plugin on a site, live without a restart. Only a
    /// `site_choice` or `operator_assigned` plugin is switched per site.
    Enable {
        /// The site's machine name.
        machine_name: String,
        /// The plugin's machine name.
        plugin: String,
    },
    /// Disable a catalogue plugin on a site, live without a restart. Its
    /// data on the site is kept.
    Disable {
        /// The site's machine name.
        machine_name: String,
        /// The plugin's machine name.
        plugin: String,
    },
}

#[derive(Subcommand)]
enum SiteStaticAction {
    /// Make a site's static files match a directory: new and changed files are
    /// stored, unchanged ones left alone, and files the directory does not
    /// hold removed. Every file is checked before any is stored. Accepted:
    /// svg, png, jpg, jpeg, gif, webp, avif, ico, pdf, md and txt.
    Import {
        /// The site's machine name (`default` for the network, or for the one
        /// site of an install that is not a network).
        machine_name: String,
        /// The directory: `<directory>/art/icon.svg` is served as
        /// `/static/art/icon.svg`.
        directory: std::path::PathBuf,
    },
    /// List a site's static files, one a line by path: path, size in bytes and
    /// SHA-256, tab separated.
    List {
        /// The site's machine name.
        machine_name: String,
    },
}

#[derive(Subcommand)]
enum SiteDomainAction {
    /// Add a further domain to a site, live without a restart. The
    /// `BASE_DOMAIN` apex is taken only by `default`, the network itself.
    Add {
        /// The site's machine name.
        machine_name: String,
        /// The host name to route to the site.
        hostname: String,
    },
    /// Make one of a site's domains its primary domain, the address its
    /// absolute links name, live without a restart. The old primary stays a
    /// domain of the site.
    Primary {
        /// The site's machine name.
        machine_name: String,
        /// One of the site's domains.
        hostname: String,
    },
    /// Remove a domain from a site, live without a restart. The primary
    /// domain is refused: make another domain primary first.
    Remove {
        /// The site's machine name.
        machine_name: String,
        /// One of the site's domains, not its primary.
        hostname: String,
    },
}

#[derive(Subcommand)]
enum SiteMemberAction {
    /// Add an account to a site as a member holding one or more of the
    /// site's roles. The answer is the same whether or not such an account
    /// exists.
    Add {
        /// The site's machine name.
        machine_name: String,
        /// The account's exact username or email address.
        username_or_email: String,
        /// A role of the site's (`owner`, `author`, `moderator` or one it
        /// added); repeat for more than one.
        #[arg(long = "role", required = true)]
        roles: Vec<String>,
    },
    /// List a site's members and their roles there.
    List {
        /// The site's machine name.
        machine_name: String,
    },
}

#[derive(Subcommand)]
enum SiteRoleAction {
    /// Add a role of the site's own, or add permissions to one it has. A
    /// network only permission is refused.
    Add {
        /// The site's machine name.
        machine_name: String,
        /// The role's name on the site.
        role: String,
        /// A permission the role holds on the site; repeat for more.
        #[arg(long = "permission")]
        permissions: Vec<String>,
    },
    /// List the site's own roles and the permissions each holds, one grant
    /// a line (`role<TAB>permission`; a role holding nothing is its name
    /// alone), sorted.
    List {
        /// The site's machine name.
        machine_name: String,
        /// Only this role.
        role: Option<String>,
        /// Print a JSON array of `{"role", "permissions"}` instead.
        #[arg(long)]
        json: bool,
    },
    /// Take permissions from one of the site's roles, printing how many it
    /// held; with no `--permission`, delete a role the site added. The roles
    /// every site has (`owner`, `author`, `moderator`, `anonymous`,
    /// `authenticated`) are never deleted.
    Remove {
        /// The site's machine name.
        machine_name: String,
        /// The role's name on the site.
        role: String,
        /// A permission to take from the role; repeat for more.
        #[arg(long = "permission")]
        permissions: Vec<String>,
    },
}

#[derive(Subcommand)]
enum SiteItemAction {
    /// List the site's items, read only: id, type, status, title, alias and
    /// when each changed, by id, one page at a time. A full page ends with
    /// the `--after` that reads the next one, on stderr.
    List {
        /// The site's machine name.
        machine_name: String,
        /// Start after this item id: the last id of the page before.
        #[arg(long)]
        after: Option<uuid::Uuid>,
        /// Items on the page, 1 to 1000.
        #[arg(long, default_value_t = services::site_items::DEFAULT_LIMIT)]
        limit: i64,
        /// Only items of this content type.
        #[arg(long = "type")]
        item_type: Option<String>,
        /// Only items of this status: `published` (1) or `unpublished` (0).
        #[arg(long)]
        status: Option<String>,
        /// Print a JSON array of items instead.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum FilesAction {
    /// Copy every file under the uploads directory into the S3 bucket the
    /// `FILE_STORAGE=s3` and `S3_*` settings name, keeping each file's key.
    ///
    /// Each copy is read back and checked by SHA-256. A file the bucket
    /// already holds with the same SHA-256 is skipped, so an interrupted or
    /// partly failed run is finished by running it again. Nothing is deleted.
    /// Exits nonzero if any file was not copied.
    MigrateToS3 {
        /// The directory to copy from (default: `UPLOADS_DIR`).
        #[arg(long)]
        from: Option<std::path::PathBuf>,
        /// Files copied at once.
        #[arg(long, default_value_t = 16)]
        parallel: usize,
    },
}

/// Run a `trovato files` command. Needs no database: only the settings.
async fn run_files_command(action: FilesAction) -> Result<()> {
    let config = Config::from_env().context("failed to load configuration")?;
    match action {
        FilesAction::MigrateToS3 { from, parallel } => {
            if !matches!(
                config.file_storage,
                trovato_kernel::file::StorageConfig::S3(_)
            ) {
                anyhow::bail!(
                    "the destination is the S3 bucket: set FILE_STORAGE=s3 and S3_BUCKET \
                     (and S3_REGION, or S3_ENDPOINT for a non-AWS store) first"
                );
            }
            let from = from.unwrap_or_else(|| config.uploads_dir.clone());
            let dest = trovato_kernel::file::build_storage(
                &config.file_storage,
                &config.uploads_dir,
                &config.files_url,
            )?;
            dest.check_usable().await?;
            let report =
                trovato_kernel::file::migrate::copy_dir_to_storage(&from, dest.clone(), parallel)
                    .await?;
            for (key, reason) in &report.failed {
                eprintln!("failed: {key}: {reason}");
            }
            println!(
                "{} files under {}: {} copied, {} already in {}, {} failed",
                report.total,
                from.display(),
                report.copied,
                report.already_there,
                dest.describe(),
                report.failed.len()
            );
            if !report.failed.is_empty() {
                anyhow::bail!(
                    "{} files were not copied; fix the cause and run this again",
                    report.failed.len()
                );
            }
            Ok(())
        }
    }
}

#[derive(Subcommand)]
enum ConfigAction {
    /// Export the main site's config, or one site's, to YAML files.
    ///
    /// Without `--site` it writes the main site's content of every kind and
    /// what the network has for every site, and names each other site with the
    /// command that exports it. It is no backup of an install of several sites.
    Export {
        /// Output directory.
        #[arg(default_value = "config")]
        dir: String,
        /// Remove stale .yml config files after exporting.
        #[arg(long)]
        clean: bool,
        /// Export only this site's own config (`host` mode), by its machine
        /// name; nothing the site inherits from the network is written.
        #[arg(long)]
        site: Option<String>,
    },
    /// Import config from YAML files.
    Import {
        /// Input directory.
        #[arg(default_value = "config")]
        dir: String,
        /// Validate files without writing to the database.
        #[arg(long)]
        dry_run: bool,
        /// Import into this site (`host` mode), by its machine name: every
        /// row lands on it, and a file only the network holds is skipped.
        #[arg(long)]
        site: Option<String>,
        /// Leave out every entity already stored as its file says, counted
        /// as `unchanged` (always so with --site). A role is always written.
        #[arg(long)]
        skip_unchanged: bool,
    },
}

#[derive(Subcommand)]
enum MailAction {
    /// Show one site's sending limits, or set its own in place of the
    /// network's `MAIL_SITE_*_LIMIT` defaults. A limit not given keeps what
    /// the site has; 0 means no limit. With no site named, list the sites'
    /// machine names.
    Limits {
        /// The site's machine name.
        site: Option<String>,
        /// Bulk mail per hour.
        #[arg(long)]
        hourly: Option<u32>,
        /// Bulk mail per 24 hours.
        #[arg(long)]
        daily: Option<u32>,
        /// Transactional mail per hour.
        #[arg(long)]
        transactional_hourly: Option<u32>,
        /// Drop the site's own limits, so the network defaults apply again.
        #[arg(long, conflicts_with_all = ["hourly", "daily", "transactional_hourly"])]
        clear: bool,
    },
    /// Stop all mail to an address from every site, as a hard bounce does.
    Suppress {
        /// The address.
        address: String,
        /// A note kept with it: who asked, a ticket number.
        #[arg(long)]
        detail: Option<String>,
    },
    /// Say whether an address is on the suppression list, and why.
    Suppressed {
        /// The address.
        address: String,
    },
    /// Take an address off the suppression list, whatever put it there.
    Unsuppress {
        /// The address.
        address: String,
    },
}

#[derive(Subcommand)]
enum MessageAction {
    /// Queue one text message. The running server's message worker sends it
    /// through the providers chosen with `SLOT_MESSAGE_SEND`; with none chosen,
    /// the send is refused and nothing is queued. Subject to the site's daily
    /// cap and the recipient's hourly cap.
    Send {
        /// The recipient, with a country code (a leading + or 00), such as
        /// +14155550100.
        to: String,
        /// The message, plain text, at most 1600 characters.
        body: String,
    },
}

#[derive(Subcommand)]
enum QueueRunnerAction {
    /// Turn the runner on. Each server starts it when it next starts, unless
    /// its runner is already running (switched off since it started).
    Enable {
        /// Seconds between passes, from 1 to 3600 (default: keep the saved
        /// value, 5 when none is saved).
        #[arg(long)]
        poll_interval_secs: Option<u64>,
    },
    /// Turn the runner off. Running servers stop draining within one cycle,
    /// and cron drains the queue again.
    Disable,
    /// Print the saved setting.
    Show,
}

#[derive(Subcommand)]
enum SearchAction {
    /// Ask for a full rebuild of the static search index at the next cron
    /// run, instead of the incremental updates that follow each change.
    Rebuild,
}

#[derive(Subcommand)]
enum DomainAction {
    /// Before a domain move: how many passkeys would stop working, and which
    /// accounts would be left with no way to sign in (no password, no usable
    /// passkey). Read only; exits 1 when that list is not empty.
    Check {
        /// The `SITE_URL` the site would have after the move.
        #[arg(long)]
        site_url: String,
        /// The `WEBAUTHN_RP_ID` after the move. Default: the host of
        /// `--site-url`, as when the variable is unset.
        #[arg(long)]
        rp_id: Option<String>,
        /// The `WEBAUTHN_RELATED_ORIGINS` after the move, comma separated.
        #[arg(long, value_delimiter = ',')]
        related_origins: Vec<String>,
    },
    /// Rewrite links to the old origin stored in content (item fields, comment
    /// bodies, menu links, tile configuration, redirect destinations, site
    /// configuration) after a domain move. A dry run unless `--apply`.
    RewriteLinks {
        /// The old origin, e.g. `https://old.example`. Both `http://` and
        /// `https://` forms of its host are rewritten.
        #[arg(long)]
        from: String,
        /// The new origin, e.g. `https://new.example`.
        #[arg(long)]
        to: String,
        /// Rewrite for real, in one transaction. Without it nothing changes.
        #[arg(long)]
        apply: bool,
    },
}

#[derive(Subcommand)]
enum ReferencesAction {
    /// Rewrite every item's rows of the item reference index from its
    /// fields and its open stage revisions, 1,000 items per transaction.
    /// Safe to run on a live site, and again: it writes what the item writes
    /// would have. Run once after upgrading to the release that adds the
    /// index, and to repair it.
    Rebuild {
        /// Rebuild only this site (its machine name); every site otherwise.
        #[arg(long)]
        site: Option<String>,
    },
}

#[derive(Subcommand)]
enum AggregatesAction {
    /// Recount the aggregates from their source, online: for `tagged`, the
    /// tag index is rewritten from the items' fields (1,000 items per
    /// transaction), then each tag's count is recounted in its own short
    /// transaction under the count's row lock, so no write made meanwhile is
    /// lost or counted twice. Safe to run on a live site, and again. Run once
    /// after upgrading to the release that adds the store, and to repair it.
    Rebuild {
        /// The aggregate to rebuild (`tagged`, `comments` or `media_public_uses`); every
        /// one otherwise.
        name: Option<String>,
        /// Rebuild only this site (its machine name); every site otherwise.
        #[arg(long)]
        site: Option<String>,
    },
}

#[derive(Subcommand)]
enum LocaleAction {
    /// Import a gettext `.po` file's translations of the interface into one
    /// language: every translated entry, added or replacing the one stored.
    /// Needs `trovato_locale` installed (its table holds them). Running
    /// servers read them on the next request.
    Import {
        /// The language the file translates into (`it`, `es`, ...).
        #[arg(long)]
        language: String,
        /// The `.po` file.
        file: std::path::PathBuf,
    },
}

#[derive(Subcommand)]
enum ExportAction {
    /// Write the site's groups as import records: group types, the groups,
    /// memberships with their roles, open invitations and content
    /// relationships (`docs/design/import.md`, "Groups").
    ///
    /// The file imports into a site that has the same users, content types
    /// and content, and importing it again changes nothing.
    Groups {
        /// Write the records here instead of standard output.
        #[arg(short, long)]
        output: Option<std::path::PathBuf>,
        /// Export this site's groups (its machine name) rather than the
        /// main site's.
        #[arg(long)]
        site: Option<String>,
    },
    /// Write the site's book outlines (`trovato_book`) as import records: the
    /// item of every page, then the `book_page` records that place them
    /// (`docs/design/import.md`, "Book outlines").
    ///
    /// The file imports into a site that has the pages' authors and content
    /// types and `trovato_book` enabled, and importing it again changes nothing.
    Books {
        /// Write the records here instead of standard output.
        #[arg(short, long)]
        output: Option<std::path::PathBuf>,
        /// Export this site's outlines (its machine name) rather than the
        /// main site's.
        #[arg(long)]
        site: Option<String>,
    },
    /// Write a site's own accounts as `user` import records: id, name,
    /// address, display name, status and creation date, with no password and
    /// no roles. With `--site`, that site's accounts; without it, the
    /// main site's (the default tenant's).
    ///
    /// Importing the file into the same site (`trovato import --site`)
    /// reproduces the accounts, and importing it again changes nothing.
    Users {
        /// Write the records here instead of standard output.
        #[arg(short, long)]
        output: Option<std::path::PathBuf>,
        /// Export this site's accounts (its machine name).
        #[arg(long)]
        site: Option<String>,
    },
}

#[derive(Subcommand)]
enum CacheAction {
    /// Tell every running server to drop its in-memory caches, so a change
    /// written straight to the database is served on the next request.
    Clear {
        /// Clear only this kind (repeatable); every kind when omitted.
        #[arg(long = "kind", value_name = "KIND", value_parser = parse_cache_kind)]
        kinds: Vec<CacheKind>,
    },
}

/// A `--kind` value, by the name `cache:gen` uses for it.
fn parse_cache_kind(name: &str) -> std::result::Result<CacheKind, String> {
    CacheKind::from_name(name).ok_or_else(|| {
        let names: Vec<&str> = CacheKind::ALL.iter().map(|k| k.as_str()).collect();
        format!("unknown cache kind; one of: {}", names.join(", "))
    })
}

#[derive(Subcommand)]
enum UserAction {
    /// Create an account, with the checks the admin "Add user" form makes.
    ///
    /// The password is read from stdin, never from the command line. Exits 1,
    /// creating nothing, when the name or email is taken or missing.
    Create {
        /// Username.
        username: String,
        /// Email address (optional, as on the admin form). Without one the
        /// account logs in by name only, and anything that would mail it
        /// simply does not.
        #[arg(long, value_name = "ADDRESS")]
        mail: Option<String>,
        /// Shown to readers in place of the username (item bylines,
        /// comments, feeds). Leave unset to show the username.
        #[arg(long = "display-name", value_name = "NAME")]
        display_name: Option<String>,
        /// Give the account this role (repeatable).
        #[arg(long = "role", value_name = "ROLE")]
        roles: Vec<String>,
        /// Create the account blocked.
        #[arg(long)]
        blocked: bool,
        /// Create the account with no password: it cannot sign in until
        /// `trovato user reset-password` (or a password reset) sets one.
        #[arg(long)]
        no_password: bool,
    },
    /// Reset a user's password.
    ResetPassword {
        /// Username.
        username: String,
        /// New password (checked against the site's password policy). If
        /// omitted, reads from stdin.
        password: Option<String>,
        /// The account of this site (its machine name), not the network's.
        /// An account belongs to one site, or to the network; the same
        /// username may be on both.
        #[arg(long)]
        site: Option<String>,
    },
    /// Clear the lock that too many wrong passwords put on an account's sign
    /// in, typed as its username or its email address, from every address.
    /// Says whether there was one. The password is not changed.
    Unlock {
        /// Username.
        username: String,
        /// The account of this site (its machine name), not the network's.
        #[arg(long)]
        site: Option<String>,
    },
    /// Delete an account's second factor (its authenticator app and recovery
    /// codes) and end its sessions: the way back in for somebody who lost
    /// their phone, or when the server lost its `ENCRYPTION_KEY`. The password
    /// alone signs in again.
    ResetSecondFactor {
        /// Username.
        username: String,
        /// Remove the account's passkeys too.
        #[arg(long)]
        passkeys: bool,
        /// The account of this site (its machine name), not the network's.
        #[arg(long)]
        site: Option<String>,
    },
    /// Give a user a role: the operator's way back in when no active user
    /// holds an administrator role (`trovato user grant-role <user> administrator`).
    /// It needs shell access to the server, and nothing else grants it.
    #[command(alias = "grant-role")]
    RoleAdd {
        /// Username.
        username: String,
        /// Role machine name (as `trovato user roles` lists it).
        role: String,
    },
    /// Take a role away from a user.
    RoleRemove {
        /// Username.
        username: String,
        /// Role machine name (as `trovato user roles` lists it).
        role: String,
    },
    /// List the roles a user holds.
    Roles {
        /// Username.
        username: String,
    },
    /// Delete again every account the erasure ledger lists that exists in the
    /// database. Run it right after restoring a backup taken before those
    /// accounts were deleted.
    ReplayErasures,
}

#[derive(Subcommand)]
enum DrupalAction {
    /// Extract the structure of a Drupal site (content types, fields,
    /// vocabularies, roles and text formats) into config files that
    /// `trovato config import <out>/config` accepts, and write `report.json`
    /// and `report.md` listing everything that was not mapped.
    ///
    /// The Drupal database is only read: every session is read only and no
    /// write statement is issued. DATABASE_URL is never touched. The same
    /// source and site key always write the same files, so a rerun changes
    /// nothing.
    Extract {
        /// PostgreSQL URL of the Drupal database. It may carry a password, so
        /// prefer a read only database role.
        #[arg(long, value_name = "URL")]
        source: String,
        /// Directory to write into (`config/`, `report.json`, `report.md`).
        #[arg(long, value_name = "DIR")]
        out: std::path::PathBuf,
        /// Names the id space: the same key gives the same ids on every run.
        /// Defaults to the source database name.
        #[arg(long, value_name = "KEY")]
        site_key: Option<String>,
    },
}

#[derive(Subcommand)]
enum StageAction {
    /// List the stages, with whether each has changes to publish.
    List,
    /// What publishing a stage would change, its conflicts with what Skip
    /// keeps and what Overwrite loses, what is held back, and the
    /// fingerprint `publish` needs. Writes nothing.
    Review {
        /// The stage, by machine name or UUID.
        stage: String,
        /// Print the review as JSON.
        #[arg(long)]
        json: bool,
        /// Plan with Overwrite for this conflict (`type:id`, as the review
        /// names it); every other conflict is skipped. Repeatable.
        #[arg(long, value_name = "ENTITY")]
        overwrite: Vec<String>,
        /// Plan to publish nothing if there is any conflict.
        #[arg(long)]
        cancel_on_conflict: bool,
    },
    /// Publish a stage exactly as reviewed. Refused (exit nonzero, the new
    /// review printed) when the stage or Live changed since the review the
    /// fingerprint came from. Give the same --overwrite and
    /// --cancel-on-conflict as the review.
    Publish {
        /// The stage, by machine name or UUID.
        stage: String,
        /// The fingerprint `trovato stage review` printed.
        #[arg(long)]
        fingerprint: String,
        /// Overwrite this conflict; every other conflict is skipped.
        /// Repeatable.
        #[arg(long, value_name = "ENTITY")]
        overwrite: Vec<String>,
        /// Publish nothing if there is any conflict.
        #[arg(long)]
        cancel_on_conflict: bool,
        /// Print the outcome as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Remove one entry from a stage, never touching Live: `item:<id>` (with
    /// the stage's aliases and menu links to it), `url_alias:<id or path>`,
    /// `menu_link:<id>` or `deletion:<type>:<id>`.
    Discard {
        /// The stage, by machine name or UUID.
        stage: String,
        /// The entry's key, as the review names it.
        entity: String,
    },
    /// The publish records of a stage, newest first, or one record by id.
    Publishes {
        /// The stage, by machine name or UUID.
        stage: String,
        /// One record, in full, as JSON.
        #[arg(long)]
        id: Option<Uuid>,
    },
    /// Undo a whole publish (B432): Live returns to how it was before it for
    /// everything it touched, through a publish of its own. With --review,
    /// print what the undo would change, its conflicts (a Live edit since
    /// the publish, skipped unless named with --overwrite) and the
    /// fingerprint; without, undo exactly what that review showed.
    Undo {
        /// The publish record, by id (`trovato stage publishes` lists them).
        publish_id: Uuid,
        /// Only print the review; nothing is published.
        #[arg(long)]
        review: bool,
        /// The fingerprint `trovato stage undo --review` printed.
        #[arg(long)]
        fingerprint: Option<String>,
        /// Overwrite this conflict (`type:id`), losing the Live edit; every
        /// other conflict is skipped. Repeatable.
        #[arg(long, value_name = "ENTITY")]
        overwrite: Vec<String>,
        /// Print the review or the outcome as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Delete publish records older than a number of days. A pruned
    /// publish can no longer be undone; records are otherwise kept forever.
    PrunePublishes {
        /// Delete the records of publishes that finished more than this many
        /// days ago.
        #[arg(long, value_name = "DAYS")]
        older_than: u32,
    },
}

#[derive(Subcommand)]
enum ItemAction {
    /// Delete a past revision of an item: what an operator reaches for a
    /// revision nothing in the UI should offer deleting through a browser (a
    /// test edit, a private draft caught in history). Refused the same way
    /// the route is: the current revision (exit nonzero), one that does not
    /// belong to the item or does not exist (exit nonzero), and a revision the
    /// account the command acts as (`--as`, else the item's site's `system`
    /// account) may not delete (exit nonzero).
    RevisionDelete {
        /// The item's id.
        item: Uuid,
        /// The revision's id.
        revision: Uuid,
    },
    /// Delete one or more items with everything that goes with each: its
    /// revisions, comments, URL aliases, menu links, file references and
    /// search index entry, firing `tap_item_delete`. The same delete the
    /// admin delete button makes (`ItemService::delete`), as the account
    /// `revision-delete` acts as, decided on each item's own site. Prints one
    /// line per id and exits nonzero if any id was not found, refused or
    /// failed; the others are still deleted. No confirmation prompt.
    Delete {
        /// The ids of the items to delete.
        #[arg(required = true, value_name = "ID")]
        ids: Vec<Uuid>,
    },
}

#[derive(Subcommand)]
enum PluginAction {
    /// Scaffold a new plugin in the plugins/ directory.
    New {
        /// Plugin machine name (snake_case, e.g. my_plugin).
        name: String,
    },
    /// List discovered plugins and their status, and the ones that do not
    /// load, with the reason.
    List,
    /// Say which plugins on the search path would not load, and why, from
    /// `PLUGINS_DIR` and `PLUGIN_OVERRIDES` alone: no database, no Redis,
    /// nothing written. Fails when one would not, so run it with a new
    /// release before upgrading.
    Check,
    /// Install a plugin (run migrations, set enabled).
    Install {
        /// Plugin machine name.
        name: String,
    },
    /// Run pending migrations for a plugin (or all plugins).
    Migrate {
        /// Plugin name. If omitted, runs migrations for all plugins.
        name: Option<String>,
    },
    /// Enable a plugin.
    Enable {
        /// Plugin machine name.
        name: String,
    },
    /// Disable a plugin.
    Disable {
        /// Plugin machine name.
        name: String,
    },
    /// Uninstall a disabled plugin: its `tap_uninstall` runs, then the
    /// tables its migrations created are dropped, its migrations and status
    /// forgotten, and its permissions taken from every role. Refused while it
    /// is enabled. Its files stay.
    Uninstall {
        /// Plugin machine name.
        name: String,
    },
    /// Set how a catalogue plugin is offered to sites in `host` mode, live
    /// without a restart: `site_choice` (each site enables it for itself),
    /// `required` (on for every site, the default), `network_only` (never
    /// on a site) or `operator_assigned` (only on the sites the operator
    /// enables it for, with `trovato site plugin enable`; no site sees it).
    Policy {
        /// Plugin machine name.
        name: String,
        /// `site_choice`, `required`, `network_only` or `operator_assigned`.
        policy: String,
    },
    /// Put the network's rows of a plugin's tables declared per site
    /// (`site_tables`) on one site, in one transaction, printing the count
    /// per table: for a plugin that ran on that one site before it declared
    /// them. Refused unless the plugin is `operator_assigned` and enabled on
    /// exactly that site.
    SiteTables {
        /// Plugin machine name.
        name: String,
        /// The site's machine name.
        #[arg(long, value_name = "SITE")]
        assign: String,
        /// Print the counts and write nothing.
        #[arg(long)]
        dry_run: bool,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    // Before any pool, transport or client exists: they all read the process default.
    trovato_kernel::tls::install_crypto_provider();
    // Load .env file if present
    dotenvy::dotenv().ok();

    // Initialize tracing. The site log's rows wait in a channel until the
    // server has a database pool to write them to.
    let cli = Cli::parse();
    if let Some(name) = cli.acting_as.clone() {
        services::operator::set_acting_as(name);
    }
    // `trovato doc` reads one file and needs no database, Redis, config or
    // logging, so it runs before any of them is set up.
    if let Some(Commands::Doc { action }) = &cli.command {
        std::process::exit(run_doc_command(action));
    }
    // Keep diagnostics out of machine-readable command output.
    let log_to_stderr = matches!(
        cli.command,
        Some(
            Commands::Stage { .. }
                | Commands::Export { .. }
                | Commands::Ai { .. }
                | Commands::Site { .. }
        )
    );
    let log_receiver = init_tracing(log_to_stderr)?;

    let result = match cli.command {
        None | Some(Commands::Serve) => run_server(log_receiver).await,
        Some(Commands::Install {
            admin_user,
            admin_mail,
            admin_password_stdin,
            site_name,
            site_mail,
        }) => {
            run_install_command(InstallArgs {
                admin_user,
                admin_mail,
                admin_password_stdin,
                site_name,
                site_mail,
            })
            .await
        }
        Some(Commands::Ai { action }) => run_ai_command(action).await,
        Some(Commands::Plugin { action }) => run_plugin_command(action).await,
        Some(Commands::Config { action }) => run_config_command(action).await,
        Some(Commands::User { action }) => run_user_command(action).await,
        Some(Commands::Cache { action }) => run_cache_command(action).await,
        Some(Commands::Locale { action }) => run_locale_command(action).await,
        Some(Commands::Mail { action }) => run_mail_command(action).await,
        Some(Commands::Message { action }) => run_message_command(action).await,
        Some(Commands::QueueRunner { action }) => run_queue_runner_command(action).await,
        Some(Commands::Domain { action }) => run_domain_command(action).await,
        Some(Commands::Search { action }) => run_search_command(action).await,
        Some(Commands::References { action }) => run_references_command(action).await,
        Some(Commands::Aggregates { action }) => run_aggregates_command(action).await,
        Some(Commands::Item { action }) => run_item_command(action).await,
        Some(Commands::Stage { action }) => run_stage_command(action).await,
        Some(Commands::Drupal { action }) => run_drupal_command(action).await,
        Some(Commands::Import {
            file,
            dry_run,
            in_process,
            site,
            skip_upload_limits,
        }) => {
            run_import_command(
                &file,
                dry_run,
                in_process,
                site.as_deref(),
                import::ImportOptions { skip_upload_limits },
            )
            .await
        }
        Some(Commands::Export { action }) => run_export_command(action).await,
        Some(Commands::Migrate {
            status,
            dry_run,
            check,
            servers_stopped,
            lock_timeout,
            lock_attempts,
            retry_backoff_ms,
        }) => {
            let policy = migrate::Policy {
                lock_timeout: std::time::Duration::from_secs(lock_timeout),
                attempts: lock_attempts.max(1),
                backoff: std::time::Duration::from_millis(retry_backoff_ms),
            };
            let look = match (status, dry_run, check) {
                (true, _, _) => Some(MigrateLook::Status),
                (_, true, _) => Some(MigrateLook::DryRun),
                (_, _, true) => Some(MigrateLook::Check),
                _ => None,
            };
            run_migrate_command(look, servers_stopped, policy).await
        }
        Some(Commands::Generate {
            demo: Some(demo),
            admin_password,
            ..
        }) => run_demo_command(demo, &admin_password).await,
        Some(Commands::Generate {
            items,
            comments,
            tags,
            users,
            media,
            menu_links,
            tiles,
            seed,
            batch,
            parallel,
            admin_password,
            ..
        }) => {
            // Present: clap requires it without `--demo`.
            let items = items.unwrap_or_default();
            let options = generate::GenerateOptions {
                items,
                comments: comments.unwrap_or(items),
                tags,
                users,
                media,
                menu_links,
                tiles,
                seed,
                batch,
                parallel,
            };
            run_generate_command(options, &admin_password).await
        }
        // Handled before this match, with no logging or services; kept so the
        // match stays exhaustive.
        Some(Commands::Doc { action }) => std::process::exit(run_doc_command(&action)),
        Some(Commands::Files { action }) => run_files_command(action).await,
        Some(Commands::Site { action }) => run_site_command(action).await,
        Some(Commands::Theme { action }) => run_theme_command(action).await,
    };
    // The spans still waiting in the export batch are sent before the
    // process ends, for at most a few seconds: a collector that is down must
    // not hold the shutdown past its budget.
    if telemetry::export::active() {
        // The SDK enforces the limit itself: the runtime waits for a
        // blocking task to finish before the process exits, so a timeout
        // around this one would not shorten anything.
        let _ =
            tokio::task::spawn_blocking(|| telemetry::export::shutdown(EXPORT_FLUSH_LIMIT)).await;
    }
    result
}

/// `trovato generate`: write a deterministic site (`generate.rs`).
async fn run_generate_command(
    options: generate::GenerateOptions,
    admin_password: &str,
) -> Result<()> {
    let mut config = Config::from_env().context("failed to load configuration")?;
    config.database_max_connections = config.database_max_connections.max(
        u32::try_from(options.parallel)
            .unwrap_or(u32::MAX)
            .saturating_add(4),
    );
    // The full server state: migrations, plugin discovery (which installs and
    // enables trovato_blog on a fresh database) and its content types.
    let state = AppState::new(&config)
        .await
        .context("failed to initialize application state")?;
    println!("Generating {options:?}");
    let report = generate::generate(state.db(), &options, admin_password, |line| {
        println!("  {line}");
    })
    .await?;
    if report.already_present {
        println!("This database already holds exactly this generated site; nothing written.");
        return Ok(());
    }
    for phase in &report.phases {
        println!(
            "{:<34} {:>12} rows {:>10.1} s",
            phase.name, phase.rows, phase.seconds
        );
    }
    println!(
        "{:<34} {:>12}      {:>10.1} s",
        "total",
        "",
        report.total_seconds()
    );
    // Bulk rows written straight to the database: the static search index is
    // rebuilt in full by the next cron run rather than item by item.
    trovato_kernel::cron::request_search_index_rebuild(state.db()).await;
    println!("{}", bump_from_cli(&config, &CacheKind::ALL).await);
    Ok(())
}

/// `trovato generate --demo`: write a demo (`generate/demo.rs`).
async fn run_demo_command(demo: generate::demo::Demo, admin_password: &str) -> Result<()> {
    let config = Config::from_env().context("failed to load configuration")?;
    let state = AppState::new(&config)
        .await
        .context("failed to initialize application state")?;
    let report = generate::demo::seed(
        &state,
        demo,
        std::path::Path::new("assets/demo"),
        admin_password,
        config.runtime.network_host.as_deref(),
    )
    .await?;
    if report.already_present {
        println!("This database already holds this demo; nothing written.");
        return Ok(());
    }
    println!(
        "Wrote {} demo posts in {:.1} s: each site answers at <name>.{}; demo_admin and every \
         author sign in with the given password.",
        report.phases.iter().map(|p| p.rows).sum::<u64>(),
        report.total_seconds(),
        generate::demo::BASE_DOMAIN,
    );
    trovato_kernel::cron::request_search_index_rebuild(state.db()).await;
    println!("{}", bump_from_cli(&config, &CacheKind::ALL).await);
    Ok(())
}

/// `trovato theme offer`: one theme for one site
/// (`theme::choice::offer_to_site`).
async fn run_theme_offer(theme: &str, site: &str) -> Result<()> {
    let config = Config::from_env().context("failed to load configuration")?;
    let state = AppState::for_inspection(&config)
        .await
        .context("failed to initialize application state")?;
    let added = theme::choice::offer_to_site(state.db(), state.theme(), theme, site)
        .await
        .with_context(|| format!("{theme} was not offered to {site}"))?;
    if !added {
        println!("{theme} is already offered to {site}; nothing changed.");
        return Ok(());
    }
    println!("{theme} is now offered to {site}.");
    println!("{}", bump_from_cli(&config, &[CacheKind::Themes]).await);
    Ok(())
}

/// `trovato theme`: site themes (`theme::choice::set_for_host`).
async fn run_theme_command(action: ThemeAction) -> Result<()> {
    let (hosts, machine_name, settings) = match action {
        ThemeAction::Set {
            host,
            machine_name,
            settings,
        } => (host, machine_name, settings),
        ThemeAction::Offer { theme, site } => return run_theme_offer(&theme, &site).await,
    };
    let settings = settings
        .map(|path| -> Result<serde_json::Value> {
            let text = std::fs::read_to_string(&path)
                .with_context(|| format!("failed to read {}", path.display()))?;
            serde_json::from_str(&text).with_context(|| format!("{} is not JSON", path.display()))
        })
        .transpose()?;
    let config = Config::from_env().context("failed to load configuration")?;
    // The themes discovered and loaded as a server has them, without the
    // writes a starting server makes: a command that exits must not claim a
    // pending plugin installation it would leave unrun.
    let state = AppState::for_inspection(&config)
        .await
        .context("failed to initialize application state")?;
    let mut outcome = Ok(());
    let mut placed = false;
    for host in &hosts {
        let set = theme::choice::set_for_host(
            state.db(),
            state.theme(),
            host,
            &machine_name,
            settings.clone(),
        );
        let site = match set.await {
            Ok(tenant) => state.theme().site_theme(tenant),
            Err(e) => {
                outcome = Err(e).with_context(|| format!("{host} was not set"));
                break;
            }
        };
        println!("The site at {host} now uses {machine_name}.");
        println!(
            "  stylesheet /_theme/{}.css, body class \"{}\"",
            site.sheet.sha256, site.body_class
        );
        placed = true;
    }
    if !placed {
        return outcome;
    }
    // Sites set before a refused one are told to the servers all the same.
    // `write` bumped the generation already; this clear also waits the four
    // reads every server makes, so the command returns once they serve it.
    println!("{}", bump_from_cli(&config, &[CacheKind::Themes]).await);
    outcome
}

/// The forms of `trovato migrate` that only read the schema.
enum MigrateLook {
    Status,
    DryRun,
    Check,
}

/// `trovato migrate`: the migration step of an upgrade, run before new
/// servers start (`docs/design/upgrades-and-probes.md` §1).
async fn run_migrate_command(
    look: Option<MigrateLook>,
    servers_stopped: bool,
    policy: migrate::Policy,
) -> Result<()> {
    let config = Config::from_env().context("failed to load configuration")?;

    if let Some(look) = look {
        // No lock and no writes, so a report never waits on, or blocks, a run.
        let report = migrate::read_report(
            &config.database_url,
            db::migrator(),
            &config.plugin_path(),
            &config.disabled_plugins,
        )
        .await?;
        let text = match look {
            MigrateLook::Status => report.render_status(),
            MigrateLook::DryRun => report.render_dry_run(),
            MigrateLook::Check => report.check(servers_stopped)?,
        };
        print!("{text}");
        return Ok(());
    }

    let mut lock = migrate::MigrationLock::connect(&config.database_url).await?;
    lock.set_policy(policy).await?;
    let applied = migrate::run(
        &mut lock,
        db::migrator(),
        &config.plugin_path(),
        &config.disabled_plugins,
        servers_stopped,
    )
    .await?;
    lock.release().await?;
    println!(
        "Applied {} kernel and {} plugin migration(s).",
        applied.kernel, applied.plugins
    );
    if applied.plugins > 0 {
        // Running servers read again which functions the database has.
        println!(
            "{}",
            bump_from_cli(&config, &[CacheKind::SitePlugins]).await
        );
    }
    Ok(())
}

/// What a subcommand other than `serve` and `migrate` does about the schema
/// when it starts: migrate it (`MIGRATE_ON_START`, the default), or refuse to
/// run on a schema that is behind this binary.
async fn prepare_schema_for_cli(pool: &sqlx::PgPool, config: &Config) -> Result<()> {
    if config.migrate_on_start {
        return db::run_migrations(pool)
            .await
            .context("failed to run migrations");
    }
    check_schema_for_cli(config).await
}

/// Whether the database is a site's and has kernel migrations of this binary to
/// run. An empty one is no site's yet.
async fn is_behind(pool: &sqlx::PgPool, config: &Config) -> Result<bool> {
    let installed: bool = sqlx::query_scalar("SELECT to_regclass('plugin_status') IS NOT NULL")
        .fetch_one(pool)
        .await
        .context("failed to look for the site's tables")?;
    if !installed {
        return Ok(false);
    }
    let report = migrate::read_report(
        &config.database_url,
        db::migrator(),
        &config.plugin_path(),
        &config.disabled_plugins,
    )
    .await?;
    Ok(!report.kernel.pending.is_empty())
}

/// Read-only commands must never apply pending migrations.
async fn check_schema_for_cli(config: &Config) -> Result<()> {
    let report = migrate::read_report(
        &config.database_url,
        db::migrator(),
        &config.plugin_path(),
        &config.disabled_plugins,
    )
    .await?;
    trovato_kernel::release::check_at_start(report.release.as_deref())?;
    let kernel = &report.kernel;
    if !kernel.problems.is_empty() {
        anyhow::bail!(
            "the database schema cannot be used by this binary:\n  {}",
            kernel.problems.join("\n  ")
        );
    }
    if !kernel.pending.is_empty() {
        let pending: Vec<String> = kernel
            .pending
            .iter()
            .map(|(v, d)| format!("{v} {d}"))
            .collect();
        anyhow::bail!(
            "the database schema is behind this binary: \
             run `trovato migrate` first. Pending kernel migrations:\n  {}",
            pending.join("\n  ")
        );
    }
    Ok(())
}

// path_alias_fallback lives in middleware::path_alias and is reused by tests.

/// Run the HTTP server (original startup path).
async fn run_server(log_receiver: system_log::SystemLogReceiver) -> Result<()> {
    info!("Starting Trovato kernel");

    // Load configuration from environment
    let config = Config::from_env().context("failed to load configuration")?;
    info!(port = config.port, "Configuration loaded");
    trovato_kernel::config::warn_unwritable_dirs(&config);

    // Refuse to start on a file store this server cannot use (see
    // `file::startup_check`: a directory must pass in full; a remote store
    // that cannot be reached is logged and the server starts, so a pod
    // restarted during its outage does not crash loop).
    let file_store = trovato_kernel::file::build_storage(
        &config.file_storage,
        &config.uploads_dir,
        &config.files_url,
    )?;
    trovato_kernel::file::startup_check(file_store.as_ref()).await?;

    // With migrations as their own step, wait (alive, not ready) until the
    // schema this binary needs is there, rather than exit and crash loop.
    //
    // The signal is listened for from here on in that mode, once, so a SIGTERM
    // that arrives while the application is still being built is kept and
    // starts the drain as soon as the server runs. (Tokio replaces the default
    // action for good once a handler exists; a second listener created later
    // would not see it.) The default mode listens from the server start, as it
    // always has.
    let addr = SocketAddr::from(([0, 0, 0, 0], config.port));
    let mut stop_signal = None;
    let early_listener = if config.migrate_on_start {
        None
    } else {
        let signal = listen_for_signal();
        stop_signal = Some(signal.clone());
        match wait_for_schema(&config, addr, signal).await? {
            Some(listener) => Some(listener),
            // Asked to stop while waiting.
            None => return Ok(()),
        }
    };

    // Initialize application state (database connections, etc.)
    let state = AppState::new(&config)
        .await
        .context("failed to initialize application state")?;

    info!("Database and Redis connections established");

    // Only a server says where the site keeps its files: a command may be run
    // with other settings, and then must not erase from the wrong store.
    state
        .files()
        .record_site_store()
        .await
        .context("failed to record the file store")?;

    // Only a server knows whether this install hosts sites, which decides
    // whether its own site has a main menu to be given.
    trovato_kernel::services::site_menu::seed_main_site(
        state.db(),
        state.runtime().tenant_resolution,
    )
    .await
    .context("failed to give the main site its main menu")?;

    // The site log (`/admin/reports/log`): warnings and errors from here on
    // are written to `system_log`.
    system_log::spawn_writer(state.db().clone(), log_receiver);

    // The 404 log (`/admin/reports/page-not-found`).
    state.not_found_log().spawn_writer(state.db().clone()).await;

    // Create a cancellation token for coordinated shutdown of background tasks.
    let shutdown_token = tokio_util::sync::CancellationToken::new();

    // Spawn background task to monitor database pool utilization
    {
        let db = state.db().clone();
        let token = shutdown_token.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(30));
            loop {
                tokio::select! {
                    _ = interval.tick() => {
                        let size = db.size();
                        let idle = db.num_idle() as u32;
                        let active = size.saturating_sub(idle);
                        let pct = (active * 100).checked_div(size).unwrap_or(0);
                        if pct >= 80 {
                            warn!(
                                active = active,
                                total = size,
                                pct = pct,
                                "Database pool utilization at {pct}% ({active}/{size} connections active)"
                            );
                        }
                    }
                    _ = token.cancelled() => {
                        info!("DB pool monitor shutting down");
                        break;
                    }
                }
            }
        });
    }

    // Flush search analytics from memory to the database every 30 seconds, and
    // once more on shutdown, so a clean stop loses nothing and a crash at most
    // one window. `flush` logs its own failures and drops that batch.
    {
        let search = state.search().clone();
        let token = shutdown_token.clone();
        tokio::spawn(async move {
            let mut interval =
                tokio::time::interval(trovato_kernel::search::analytics::FLUSH_INTERVAL);
            loop {
                tokio::select! {
                    _ = interval.tick() => {
                        let _ = search.analytics().flush().await;
                    }
                    _ = token.cancelled() => {
                        let _ = search.analytics().flush().await;
                        break;
                    }
                }
            }
        });
    }

    // Spawn the resident plugin-queue runner (P11d / D-46), but only when it is
    // enabled in site_config at boot. The default deployment runs no queue
    // runner and drains the queue on the cron cadence (the built-in scheduler's
    // or an external caller's); enabling the
    // runner is an explicit, config-gated opt-in for sub-cron latency.
    //
    // Its token is cancelled when shutdown begins, not when the server has
    // stopped: it takes no new batch from SIGTERM on, and a batch it has claimed
    // finishes or, if the process is gone first, is reclaimed when its lease
    // expires.
    let workers_token = tokio_util::sync::CancellationToken::new();
    let mut queue_runner = None;
    {
        let cron = state.cron().clone();
        let runner_config = cron.queue_runner_config().await;
        if runner_config.enabled {
            let token = workers_token.clone();
            queue_runner = Some(tokio::spawn(
                async move { cron.run_queue_runner(token).await },
            ));
            info!(
                poll_interval_secs = runner_config.poll_interval_secs,
                "Resident plugin-queue runner enabled (cron drain steps aside)"
            );
        }
    }

    // The built-in cron scheduler (B178): calls `CronService::run` on its own
    // cadence, so a site runs cron (scheduled publishing, search rebuilds,
    // session and temp-file cleanup) with no external caller configured.
    // Always spawned, unlike the queue runner above: it rereads
    // `cron_interval_secs` every time it wakes, so turning it off or on, or
    // changing the interval, applies without a restart. `/cron/{key}` and the
    // admin "Run now" control are unaffected: all three call the same `run`
    // and share its Redis lock, so whichever arrives second is skipped.
    //
    // On `workers_token`, like the queue runner: it starts no new run from the
    // signal on, and where a drain is configured the run in flight is waited
    // for below, within the shutdown deadline.
    let cron_scheduler = {
        let cron = state.cron().clone();
        let scheduler_config = cron.scheduler_config().await;
        let token = workers_token.clone();
        info!(
            enabled = scheduler_config.enabled(),
            interval_secs = scheduler_config.interval_secs,
            source = ?scheduler_config.source,
            "Built-in cron scheduler starting"
        );
        // HTTP cron needs a `CRON_KEY` (B376). Without one `POST /cron/{key}`
        // refuses every key, so say so once: loudly when the built-in scheduler is
        // also off, because then cron never runs at all.
        if state.runtime().cron_key.is_none() {
            if scheduler_config.enabled() {
                info!(
                    "CRON_KEY has no usable value: HTTP cron is disabled; the built-in scheduler runs cron"
                );
            } else {
                tracing::warn!(
                    "CRON_KEY is unset, empty or the retired example value: HTTP cron is disabled, \
                     and the built-in cron scheduler is off too, so cron only runs from the admin \
                     reports page. Set CRON_KEY or CRON_INTERVAL_SECS"
                );
            }
        }
        tokio::spawn(async move { cron.run_scheduler(token).await })
    };

    // Precise timers (B278): one loop per process that sleeps until the next
    // timer is due, wakes for a write that moves one earlier (in this process,
    // and on every server through Postgres NOTIFY), and rechecks at least once
    // a minute. Always spawned: an idle site runs one indexed query a minute.
    // On `workers_token`, like the cron scheduler: no timer starts from the
    // signal on, and the ones firing are waited for below, within the
    // shutdown deadline.
    let timer_scheduler = {
        let timers = state.timers().clone();
        let token = workers_token.clone();
        tokio::spawn(async move { timers.run_scheduler(token).await })
    };

    // The mail workers (BG18): whenever a transport is configured, so a
    // queued message is sent within seconds with nothing else to enable. On the
    // same token as the queue runner: they take no new message from SIGTERM on,
    // put back what they claimed and did not start, and a killed process's
    // claims return when their leases expire.
    let mail_workers = state
        .email()
        .map(|email| services::mail_worker::spawn_workers(email, &workers_token))
        .unwrap_or_default();
    if !mail_workers.is_empty() {
        info!(workers = mail_workers.len(), "Mail workers started");
    }

    // The text message worker (B318): only when a provider is chosen for
    // `message.send`. With none, nothing is ever queued, and rows left from an
    // earlier choice wait for one rather than fail.
    let message_worker = state
        .message()
        .has_provider()
        .then(|| services::message::spawn_worker(state.message(), &workers_token));
    if message_worker.is_some() {
        info!("Message worker started");
    }

    // The import worker (B458): runs `trovato import` jobs inside this
    // process, one at a time, with the plugins and templates it already
    // holds. Always spawned: idle, it waits on a Postgres NOTIFY and looks
    // at the queue twice a minute. On `workers_token`: it claims nothing from
    // the signal on, and a job already running is waited for below.
    let import_worker = {
        let state = state.clone();
        let token = workers_token.clone();
        tokio::spawn(async move { trovato_kernel::import::job::run_worker(state, token).await })
    };

    // The write probe: this server writes to the database and the file store
    // once a minute and says on `/metrics` whether it could.
    if state.runtime().write_probe {
        tokio::spawn(trovato_kernel::write_probe::run(
            state.db().clone(),
            state.files().storage().clone(),
            state.metrics().clone(),
            workers_token.clone(),
        ));
    }

    // The edge cache purge drain (B303): turns pending tags into one
    // `tap_cache_purge` dispatch a second, for as long as the process runs.
    trovato_kernel::edge_cache::spawn_drain(state.clone());

    // Create session layer
    let same_site = match config.cookie_same_site.as_str() {
        "lax" => SameSite::Lax,
        "none" => SameSite::None,
        _ => SameSite::Strict,
    };
    // COOKIE_SECURE=never is legitimate only on a plain HTTP LAN or development
    // site; say so on every start, so it is never on by accident.
    if !config.runtime.cookie_secure.is_secure() {
        warn!(
            setting = "COOKIE_SECURE",
            value = config.runtime.cookie_secure.as_str(),
            "COOKIE_SECURE=never: the session cookie is not Secure and is sent over plain HTTP. \
             Use this only for a plain HTTP LAN or development site, never on the internet."
        );
    }
    let session_layer =
        session::create_session_layer(&config.redis_url, same_site, config.runtime.cookie_secure)
            .await
            .context("failed to create session layer")?;

    // Log plugin and content type info
    info!(
        plugins = state.plugin_runtime().plugin_count(),
        content_types = state.content_types().len(),
        "Plugins and content types loaded"
    );

    // Build CORS layer from config
    let cors = build_cors_layer(&config);

    // Build the inner router with all routes (no path alias — that's handled
    // by the fallback below so it runs BEFORE Axum route matching).
    // Say so, once, when a plugin declares a callback the kernel cannot reach.
    let plugin_menus = state.menu_registry().all().cloned().collect::<Vec<_>>();
    routes::plugin_api::warn_unreachable_callbacks(&plugin_menus);

    // Refuse, with a message naming the plugin, when one claims a path the
    // kernel serves and cannot yield. `Router::merge` panics on an overlapping
    // route, so before this check a plugin could take the process down at boot
    // with axum's message instead of an explanation of what to do about it.
    routes::sitemap::ensure_reserved_paths_unclaimed(&plugin_menus)?;

    state.site_problems().log();
    warn_second_factor_unasked(&state).await;
    warn_missing_field_indexes(&state).await;
    state.reconcile_field_indexes();

    let inner_router: Router<AppState> = routes::kernel_router(&state);

    // The routes built from data that changes while the server runs (hosted
    // tenancy part 5, `routes::live`): gather route aliases and feeds from
    // the gather display configs, plugin API routes from `tap_menu` entries
    // whose handler_type is `api` (G-NO-PLUGIN-HTTP; an entry that names a
    // callback without asking for `api` is logged and registers nothing), and
    // the owner routes of the vocabulary owners plugins declare (B108).
    // Rebuilt when the gathers change, so a new gather route or feed serves
    // without a restart, and looked up per site in `host` mode.
    let live_routes = routes::live::LiveRoutes::install(
        &state,
        inner_router.clone().with_state(state.clone()),
        true,
    )?;

    // Build the outer app with a fallback that serves the live routes, then
    // path aliases. In Axum 0.8, Router::layer() middleware runs AFTER route
    // matching, so URI rewriting in middleware cannot affect which route is
    // matched. The fallback receives all unmatched requests, tries the live
    // routes, then forwards to the kernel and live routes after resolving
    // any URL alias.
    let app = inner_router
        .fallback(move |request: axum::extract::Request| {
            routes::live::dispatch(live_routes.clone(), request)
        })
        // Middleware layers (last added = first executed in request flow):
        // TraceLayer → track_request_timing → security_headers → CORS → cache headers →
        // resolve_tenant → session → rate_limit(per-IP) → bearer_auth → api_token →
        // rate_limit(per-user) → install_check → negotiate_language → not_found_log →
        // redirect → routes
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            trovato_kernel::middleware::check_redirect,
        ))
        // The 404 log (B306): records a final 404 keyed on exactly the path
        // and language `check_redirect` just matched against. Directly
        // outside it, inside `negotiate_language`.
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            trovato_kernel::middleware::record_not_found,
        ))
        // Who is acting and from where, for the audit rows the write services
        // record. Inside the session and API token layers, which it reads.
        .layer(axum::middleware::from_fn(
            trovato_kernel::middleware::scope_audit_actor,
        ))
        // FR-7b: maintain the per-user session index. Inside the session layer
        // so it can read the session the handler just wrote (a login, or a
        // cycle_id), which is exactly what it needs to observe.
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            trovato_kernel::middleware::track_session,
        ))
        // The required-action gate (B351): inside language negotiation, so it
        // judges the path with any language prefix stripped (`/it/user/password`
        // is the change form too), and inside both authentication layers, so
        // it reads the session the handler runs on (the ephemeral one an API
        // token request without a signed-in cookie gets, which carries no
        // flag; otherwise the cookie session, flags and all).
        .layer(axum::middleware::from_fn(
            trovato_kernel::middleware::enforce_required_actions,
        ))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            trovato_kernel::middleware::negotiate_language,
        ))
        // The shared page cache (B313): directly outside language negotiation,
        // inside maintenance mode, so a hit has passed every gate above.
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            trovato_kernel::middleware::page_cache_lookup,
        ))
        // Maintenance mode: a 503 for everyone but a holder of the bypass
        // permission. After the installation check, inside the session layer.
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            trovato_kernel::middleware::check_maintenance,
        ))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            trovato_kernel::middleware::check_installation,
        ))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            trovato_kernel::middleware::check_authenticated_rate_limit,
        ))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            trovato_kernel::middleware::authenticate_api_token,
        ))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            trovato_kernel::middleware::authenticate_bearer_token,
        ))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            trovato_kernel::middleware::check_rate_limit,
        ))
        // Resolve the trusted-proxy-gated client IP once (RATE-1), outer to the
        // rate-limit checks and all handlers so they share one vetted value.
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            trovato_kernel::middleware::resolve_client_ip,
        ))
        // One error page (B84): every marked error, and every bare plain-text
        // one, rendered as the themed error page for a browser and as the
        // AppError body for anyone else. Inside the session layer, which the
        // page's navigation needs; outside everything else, so a rate-limit or
        // authentication refusal is rendered the same way.
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            trovato_kernel::middleware::render_error_pages,
        ))
        // The theme each render uses: the admin theme for `/admin`, the
        // default otherwise (B108). Outside the error-page layer, so an error
        // page is drawn in the request's theme too.
        .layer(axum::middleware::from_fn(trovato_kernel::middleware::scope_theme))
        .layer(session_layer)
        // Which site this request is for: a no-op in `Default` mode (the only
        // mode an install that never sets `TENANT_RESOLUTION_METHOD` ever
        // sees). In `Host` mode an unrecognised hostname gets its bare 404
        // here, outside the session, authentication, rate-limit and
        // error-page layers, so it never loads a session, never answers a
        // credential, and never draws the network's themed pages.
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            trovato_kernel::middleware::resolve_tenant,
        ))
        // Edge caching headers (B303): outside the session layer, so it sees
        // the session layer's `Set-Cookie`, and inside the security headers
        // layer below.
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            trovato_kernel::middleware::set_cache_headers,
        ))
        .layer(cors)
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            trovato_kernel::middleware::inject_security_headers,
        ))
        // Request timing, outside every other layer so `Server-Timing` measures
        // the whole request rather than a part of it.
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            trovato_kernel::middleware::track_request_timing,
        ))
        .layer(trovato_kernel::telemetry::trace_layer())
        .with_state(state.clone());

    // The front page: `/` served as the configured path, rewritten before
    // routing, outside every layer (`routes::front`).
    let app = routes::front::with_front_page(state.clone(), app);

    // Keep a reference to the DB pool for graceful shutdown cleanup.
    let db_pool = state.db().clone();

    // Start the server: on the socket the waiting server holds, if there is
    // one, handed over only now so the probes answer while the app is built.
    let listener = match early_listener {
        Some(waiting) => waiting
            .hand_over()
            .await
            .context("failed to take over the listening socket")?,
        None => tokio::net::TcpListener::bind(addr)
            .await
            .context("failed to bind to address")?,
    };

    // The address the socket really holds: the port a `PORT=0` server was
    // given, which a supervisor or a test reads here instead of choosing a
    // port beforehand and hoping it stays free until the bind.
    let bound = listener.local_addr().unwrap_or(addr);
    info!(%addr, %bound, "Server listening");

    // Shutdown (`docs/design/upgrades-and-probes.md` §6). At the signal,
    // readiness turns false and the queue runner stops taking work; on SIGTERM
    // the server keeps serving for the drain; then it stops accepting. With a
    // drain, in-flight requests, the queue runner and the pool close share one
    // SHUTDOWN_TIMEOUT_SECS from there. Without one, as before, in-flight requests
    // are not bounded, the queue runner is not waited for, and closing the
    // pool gets its own SHUTDOWN_TIMEOUT_SECS.
    let stop_signal = stop_signal.unwrap_or_else(listen_for_signal);
    let deadline = Arc::new(std::sync::OnceLock::<tokio::time::Instant>::new());
    let (stopping_tx, stopping_rx) = tokio::sync::oneshot::channel::<()>();
    let shutdown = {
        let probes = state.probes().clone();
        let workers = workers_token.clone();
        let drain = config.shutdown_drain;
        let deadline = deadline.clone();
        let timeout = config.shutdown_timeout;
        async move {
            let signal = signalled(stop_signal).await;
            probes.start_draining();
            workers.cancel();
            if signal == Signal::Terminate && !drain.is_zero() {
                info!(
                    drain_secs = drain.as_secs(),
                    "Draining: reporting not ready, still serving"
                );
                tokio::time::sleep(drain).await;
            }
            info!("No longer accepting connections; finishing in-flight requests");
            let _ = deadline.set(tokio::time::Instant::now() + timeout);
            let _ = stopping_tx.send(());
        }
    };
    let server = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown);
    // In-flight requests are cut off at the deadline only where a drain is
    // configured (Kubernetes, which kills the pod at its grace period anyway).
    // Without one, a single server waits for them as it always has.
    let bound_in_flight = !config.shutdown_drain.is_zero();
    let in_flight_deadline = async {
        match (stopping_rx.await, deadline.get()) {
            (Ok(()), Some(at)) if bound_in_flight => tokio::time::sleep_until(*at).await,
            _ => std::future::pending().await,
        }
    };
    tokio::select! {
        result = std::future::IntoFuture::into_future(server) => result.context("server error")?,
        () = in_flight_deadline => warn!(
            timeout_secs = config.shutdown_timeout.as_secs(),
            "In-flight requests did not finish within SHUTDOWN_TIMEOUT_SECS; closing them"
        ),
    }

    // Server has stopped accepting new connections.
    // Signal all background tasks to stop.
    info!("Signaling background tasks to shut down...");
    shutdown_token.cancel();
    let deadline = deadline
        .get()
        .copied()
        .unwrap_or_else(|| tokio::time::Instant::now() + config.shutdown_timeout);
    // Waited for only where a drain is configured, like in-flight requests: a
    // single server stops as fast as it did, its claims expiring as before.
    if let Some(runner) = queue_runner.filter(|_| bound_in_flight)
        && tokio::time::timeout_at(deadline, runner).await.is_err()
    {
        warn!(
            "The queue runner did not finish its batch; its claims are reclaimed when their leases expire"
        );
    }
    // Likewise the cron scheduler: it has stopped starting runs, and a run in
    // flight that is cut off here leaves the lock to expire on its TTL.
    if bound_in_flight
        && tokio::time::timeout_at(deadline, cron_scheduler)
            .await
            .is_err()
    {
        warn!("The scheduled cron run did not finish; its lock expires on its own TTL");
    }
    // Always waited for, within the deadline: a timer firing finishes, and
    // one cut off here is claimed again by any server when its lease ends.
    if tokio::time::timeout_at(deadline, timer_scheduler)
        .await
        .is_err()
    {
        warn!("A timer did not finish before the shutdown deadline; its lease returns it");
    }
    // Always waited for, within the deadline: an import job cut off here
    // rolls back with this process, and is failed as abandoned when next seen.
    if tokio::time::timeout_at(deadline, import_worker)
        .await
        .is_err()
    {
        warn!(
            "An import job did not finish before the shutdown deadline; it is failed and nothing it read is written"
        );
    }
    // Always waited for, within the deadline: a mail worker stops after at most
    // the one send in flight, and putting its other claims back now saves them
    // the lease (MAIL_CLAIM_LEASE_SECS) before another process may send them.
    for worker in mail_workers {
        if tokio::time::timeout_at(deadline, worker).await.is_err() {
            warn!("A mail worker did not stop in time; its claims return when their leases expire");
            break;
        }
    }

    if let Some(worker) = message_worker
        && tokio::time::timeout_at(deadline, worker).await.is_err()
    {
        warn!(
            "The message worker did not stop in time; its claims return when their leases expire"
        );
    }

    // Give background tasks a moment to finish their current iteration.
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;

    // The last purge drain (B644): what writes recorded since the drain's last
    // tick, the background work's included, reaches the page cache and every
    // purge plugin before the database closes. A kill skips this and loses at
    // most that second of purges; `PAGE_CACHE_TTL` bounds what it leaves.
    let drain_by = deadline.max(tokio::time::Instant::now() + std::time::Duration::from_secs(5));
    if tokio::time::timeout_at(drain_by, async {
        trovato_kernel::edge_cache::drain_at_shutdown(&state).await
    })
    .await
    .is_err()
    {
        warn!("The last purge drain did not finish before the shutdown deadline");
    }

    // Close external connections with a timeout.
    info!("Closing external connections...");
    // With a drain, what is left of the one budget, but at least a second.
    // Without one, a fresh SHUTDOWN_TIMEOUT_SECS, as a single server always had.
    let close_by = if bound_in_flight {
        deadline.max(tokio::time::Instant::now() + std::time::Duration::from_secs(1))
    } else {
        tokio::time::Instant::now() + config.shutdown_timeout
    };
    let drain_result = tokio::time::timeout_at(close_by, async {
        db_pool.close().await;
        info!("Database pool closed");
    })
    .await;

    if drain_result.is_err() {
        warn!(
            timeout_secs = config.shutdown_timeout.as_secs(),
            "Shutdown timeout reached, forcing exit"
        );
    }

    info!("Shutdown complete");
    Ok(())
}

/// `serve` with `MIGRATE_ON_START=false`: bind the port and answer the probes
/// (alive, not ready) until the schema has everything this binary needs,
/// checking every two seconds, so a pod started before its migration Job has
/// finished waits instead of crash looping. Changes nothing in the database.
///
/// Returns the waiting server, still answering, for the caller to
/// [`hand_over`](WaitingServer::hand_over) once the application is built; or
/// `None` when a shutdown signal came first.
async fn wait_for_schema(
    config: &Config,
    addr: SocketAddr,
    stop_signal: tokio::sync::watch::Receiver<Option<Signal>>,
) -> Result<Option<WaitingServer>> {
    let listener = std::net::TcpListener::bind(addr).context("failed to bind to address")?;
    listener
        .set_nonblocking(true)
        .context("failed to configure the listening socket")?;
    // The address the socket really holds, as "Server listening" reports it
    // later: a `PORT=0` server waiting here is reachable only on this port.
    let bound = listener.local_addr().unwrap_or(addr);
    let waiting = WaitingServer::start(listener).context("failed to share the listening socket")?;
    info!(%addr, %bound, "MIGRATE_ON_START=false: checking the schema; answering probes only until it is ready");

    let signal = signalled(stop_signal);
    tokio::pin!(signal);
    let mut last_reason = String::new();
    loop {
        // Waiting does not help: only another release can serve here.
        let mut refused = false;
        let report = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            migrate::read_report(
                &config.database_url,
                db::migrator(),
                &config.plugin_path(),
                &config.disabled_plugins,
            ),
        )
        .await;
        let reason = match report {
            Ok(Ok(report)) if report.ready() => return Ok(Some(waiting)),
            Ok(Ok(report)) => {
                let mut reason = format!(
                    "{} migration(s) pending, schema of release {}",
                    report.pending(),
                    report.release.as_deref().unwrap_or("not recorded")
                );
                let problems = report.problems();
                refused = !problems.is_empty();
                for problem in problems {
                    reason.push_str("; ");
                    reason.push_str(&problem);
                }
                reason
            }
            Ok(Err(e)) => format!("{e:#}"),
            Err(_) => "PostgreSQL did not answer within 5 seconds".to_string(),
        };
        if reason != last_reason {
            if refused {
                error!(%reason, "Not ready: this release cannot use the schema");
            } else {
                warn!(%reason, "Not ready: waiting for `trovato migrate`");
            }
            last_reason = reason;
        }
        tokio::select! {
            _ = &mut signal => {
                let _ = waiting.hand_over().await;
                return Ok(None);
            }
            () = tokio::time::sleep(std::time::Duration::from_secs(2)) => {}
        }
    }
}

/// Listen for SIGINT and SIGTERM from now on; the receiver holds the first.
fn listen_for_signal() -> tokio::sync::watch::Receiver<Option<Signal>> {
    let (tx, rx) = tokio::sync::watch::channel(None);
    tokio::spawn(async move {
        let signal = shutdown_signal().await;
        let _ = tx.send(Some(signal));
    });
    rx
}

/// Resolve once a signal has been received, now or before.
async fn signalled(mut rx: tokio::sync::watch::Receiver<Option<Signal>>) -> Signal {
    let received = rx.wait_for(Option::is_some).await.ok().and_then(|s| *s);
    match received {
        Some(signal) => signal,
        // The listener is gone without a signal: never stop on that.
        None => std::future::pending().await,
    }
}

/// Which signal asked the process to stop.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Signal {
    /// SIGINT (Ctrl-C at a terminal): stop without a drain.
    Interrupt,
    /// SIGTERM: drain for `SHUTDOWN_DRAIN_SECS` first (0 unless under Kubernetes or set).
    Terminate,
}

/// Wait for a shutdown signal (SIGINT or SIGTERM).
async fn shutdown_signal() -> Signal {
    let ctrl_c = tokio::signal::ctrl_c();

    #[cfg(unix)]
    {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut sigterm) => {
                tokio::select! {
                    _ = ctrl_c => {
                        info!("Received SIGINT, starting graceful shutdown");
                        Signal::Interrupt
                    }
                    _ = sigterm.recv() => {
                        info!("Received SIGTERM, starting graceful shutdown");
                        Signal::Terminate
                    }
                }
            }
            Err(e) => {
                warn!(error = %e, "Failed to install SIGTERM handler, using SIGINT only");
                ctrl_c.await.ok();
                info!("Received SIGINT, starting graceful shutdown");
                Signal::Interrupt
            }
        }
    }

    #[cfg(not(unix))]
    {
        ctrl_c.await.ok();
        info!("Received SIGINT, starting graceful shutdown");
        Signal::Interrupt
    }
}

/// What `trovato install` was given on the command line, each value still
/// possibly missing (its environment variable is tried next).
struct InstallArgs {
    admin_user: Option<String>,
    admin_mail: Option<String>,
    admin_password_stdin: bool,
    site_name: Option<String>,
    site_mail: Option<String>,
}

/// A flag's value, falling back to an environment variable: the flag wins
/// when both are given.
fn flag_or_env(flag: Option<String>, env_name: &str) -> Option<String> {
    flag.or_else(|| std::env::var(env_name).ok())
}

/// The administrator's password for `trovato install`, read from stdin when
/// `--admin-password-stdin` was given, or from the file named by
/// TROVATO_INSTALL_ADMIN_PASSWORD_FILE otherwise. Never a command-line
/// argument and never the password itself in an environment variable, so it
/// cannot appear in `ps`, shell history or a container's recorded env.
///
/// `Ok(None)` when neither was given: fine when no administrator needs
/// creating, an error otherwise.
fn resolve_install_password(admin_password_stdin: bool) -> Result<Option<String>> {
    if admin_password_stdin {
        return Ok(Some(password_prompt::read_password_from_stdin(
            "Admin password: ",
        )?));
    }
    match std::env::var("TROVATO_INSTALL_ADMIN_PASSWORD_FILE") {
        Ok(path) => {
            let contents = std::fs::read_to_string(&path).with_context(|| {
                format!("failed to read TROVATO_INSTALL_ADMIN_PASSWORD_FILE ({path})")
            })?;
            Ok(Some(contents.trim().to_string()))
        }
        Err(_) => Ok(None),
    }
}

/// `trovato install`: an unattended, idempotent path to a working site, so a
/// container start command can run it before `serve` with nobody opening the
/// web installer (B272). Creates the first administrator and completes the
/// site step the web installer's two POST handlers do
/// (`services::install::create_admin`, `services::install::finish_site_setup`),
/// through the same full server state `trovato generate` and `trovato user
/// create` build so a plugin's `tap_user_register` and the audit trail see
/// this account exactly as they see one the web installer created.
///
/// Exits 0 and changes nothing on a site that is already installed. A site
/// with an administrator but no site step done (a previous run that reached
/// the first step and stopped) completes only the missing step.
async fn run_install_command(args: InstallArgs) -> Result<()> {
    let config = Config::from_env().context("failed to load configuration")?;

    let pool = db::create_pool(&config)
        .await
        .context("failed to create database pool")?;

    prepare_schema_for_cli(&pool, &config).await?;

    // The administrator's role requires a second factor (B676), and an
    // authenticator app needs the key. This command writes no configuration,
    // so it says what to set; it never makes or prints a key itself.
    if config.encryption_key.is_none() {
        println!(
            "ENCRYPTION_KEY is not set, so nobody can set up an authenticator app. The \
             administrator's role requires a second factor: without the key that can only be a \
             passkey, which works over HTTPS or on localhost, and where neither works it is not \
             asked for. Set ENCRYPTION_KEY in the server's environment to the output of \
             `openssl rand -hex 32`, keep a copy of it, and restart the server."
        );
    }

    if models::SiteConfig::is_installed(&pool).await? {
        println!("The site is already installed; nothing to do.");
        return Ok(());
    }

    let admin_user = flag_or_env(args.admin_user, "TROVATO_INSTALL_ADMIN_USER")
        .context("--admin-user (or TROVATO_INSTALL_ADMIN_USER) is required")?;
    let admin_mail = flag_or_env(args.admin_mail, "TROVATO_INSTALL_ADMIN_MAIL").unwrap_or_default();
    let site_name = flag_or_env(args.site_name, "TROVATO_INSTALL_SITE_NAME")
        .context("--site-name (or TROVATO_INSTALL_SITE_NAME) is required")?;
    let site_mail = flag_or_env(args.site_mail, "TROVATO_INSTALL_SITE_MAIL");

    let state = AppState::new(&config)
        .await
        .context("failed to initialize application state")?;

    let admin_count = services::install::admin_count(&pool)
        .await
        .context("failed to count administrators")?;

    if admin_count == 0 {
        let password = resolve_install_password(args.admin_password_stdin)?.context(
            "an administrator password is required: pass --admin-password-stdin or set \
             TROVATO_INSTALL_ADMIN_PASSWORD_FILE",
        )?;
        match services::install::create_admin(&state, &admin_user, &admin_mail, password, "cli")
            .await
        {
            Ok(user) => {
                println!("Created administrator '{}' ({}).", user.name, user.id);
                if user.mail.is_empty() {
                    println!(
                        "The administrator has no email address, and so no password reset by email."
                    );
                }
            }
            Err(services::install::CreateAdminError::Username(msg)) => anyhow::bail!("{msg}"),
            Err(services::install::CreateAdminError::Email(msg)) => anyhow::bail!("{msg}"),
            Err(services::install::CreateAdminError::Password(msg)) => anyhow::bail!("{msg}"),
            Err(services::install::CreateAdminError::UsernameTaken) => {
                anyhow::bail!("Username '{admin_user}' already exists.")
            }
            Err(services::install::CreateAdminError::EmailTaken) => {
                anyhow::bail!("Email '{admin_mail}' is already in use.")
            }
            Err(services::install::CreateAdminError::AdminExists) => {
                println!("An administrator already exists; not creating one.");
            }
            Err(services::install::CreateAdminError::Failed(e)) => {
                return Err(e.context("failed to create administrator"));
            }
        }
    } else {
        println!("An administrator already exists; not creating one.");
    }

    match services::install::finish_site_setup(&pool, &site_name, None, site_mail.as_deref()).await
    {
        Ok(()) => println!("Site configuration saved; the site is now installed."),
        Err(services::install::FinishSiteSetupError::SiteNameRequired) => {
            anyhow::bail!("Site name is required.")
        }
        Err(services::install::FinishSiteSetupError::SiteNameSaveFailed(e)) => {
            return Err(e.context("failed to save site configuration"));
        }
        Err(services::install::FinishSiteSetupError::MarkInstalledFailed(e)) => {
            return Err(e.context("failed to mark the site installed"));
        }
    }

    println!("{}", bump_from_cli(&config, &CacheKind::ALL).await);
    Ok(())
}

/// Warn at startup wherever nobody can set up a second factor, so the one
/// that administrators and site owners need by default is not asked for
/// (B676): at `SITE_URL`, and on each hosted site whose own domains have no
/// passkeys, which its status report and admin pages also say.
async fn warn_second_factor_unasked(state: &AppState) {
    match services::second_factor::unasked_anywhere(state).await {
        Ok(unasked) if unasked.is_empty() => {}
        Ok(unasked) => tracing::warn!(
            where_unasked = %unasked.join(", "),
            "{}",
            services::second_factor::DEFAULTS_UNASKED
        ),
        Err(e) => tracing::warn!(error = %e, "could not read whether a second factor is asked for"),
    }
}

/// Run a plugin CLI command with a minimal context (pool only).
async fn run_plugin_command(action: PluginAction) -> Result<()> {
    // `New` needs no DB connection — handle it before pool setup.
    if let PluginAction::New { name } = action {
        let workspace_root = std::env::current_dir().context("failed to get current directory")?;
        return plugin::cli::cmd_plugin_new(&workspace_root, &name);
    }
    // Neither does `Check`, which a release not yet installed can run.
    if matches!(action, PluginAction::Check) {
        return plugin::cli::cmd_plugin_check(&trovato_kernel::config::plugin_path_from_env())
            .await;
    }

    let config = Config::from_env().context("failed to load configuration")?;

    let pool = db::create_pool(&config)
        .await
        .context("failed to create database pool")?;

    // Listing with a new release what would not load, before upgrading, must not
    // be the upgrade: a site behind this binary is listed as it is.
    if matches!(action, PluginAction::List) && is_behind(&pool, &config).await? {
        plugin::cli::cmd_plugin_list(&pool, &config.plugin_path(), None).await?;
        println!();
        println!(
            "The database has migrations to run: none were applied, and the plugins' routes \
             were not checked."
        );
        return Ok(());
    }

    // The kernel schema has to be current: plugin_status is a kernel table.
    prepare_schema_for_cli(&pool, &config).await?;

    match action {
        PluginAction::New { .. } | PluginAction::Check => unreachable!("handled above"),
        PluginAction::List => {
            // Loaded once, for the listing and for the routes.
            let state = AppState::for_inspection(&config)
                .await
                .context("failed to load the plugins");
            let loaded = state.as_ref().ok().map(|state| &**state.plugin_runtime());
            plugin::cli::cmd_plugin_list(&pool, &config.plugin_path(), loaded).await?;
            print_skipped_plugin_routes(state, &pool).await;
            return Ok(());
        }
        PluginAction::Install { name } => {
            let state = lifecycle_state(&config).await?;
            plugin::cli::cmd_plugin_install(&state, &name).await?;
        }
        PluginAction::Migrate { name } => {
            plugin::cli::cmd_plugin_migrate(&pool, &config.plugin_path(), name.as_deref()).await?;
        }
        PluginAction::Enable { name } => {
            let state = lifecycle_state(&config).await?;
            plugin::cli::cmd_plugin_enable(&state, &name).await?;
        }
        PluginAction::Disable { name } => match lifecycle_state(&config).await {
            Ok(state) => plugin::cli::cmd_plugin_disable(&state, &config.slots, &name).await?,
            // A plugin that stops the plugins loading must still be possible
            // to turn off: disabled without its tap_disable, which says so.
            Err(e) => {
                plugin::cli::cmd_plugin_disable_unloaded(&pool, &config.slots, &name, &e).await?;
            }
        },
        PluginAction::Uninstall { name } => {
            let state = lifecycle_state(&config).await?;
            plugin::cli::cmd_plugin_uninstall(&state, &name).await?;
        }
        PluginAction::SiteTables {
            name,
            assign,
            dry_run,
        } => {
            let path = config.plugin_path();
            let discovery = plugin::discovery::discover(&path).await;
            let (info, _dir) = discovery.get(&name, &path)?;
            let moved = plugin::site_tables::assign_to_site(&pool, info, &assign, dry_run).await?;
            for row in &moved {
                if dry_run {
                    println!(
                        "{}: {} row(s) would move to {assign} (dry run: nothing written)",
                        row.table, row.rows
                    );
                } else {
                    println!("{}: {} row(s) moved to {assign}", row.table, row.rows);
                }
            }
            return Ok(());
        }
        PluginAction::Policy { name, policy } => {
            let parsed = plugin::site_plugins::SitePolicy::parse(&policy).with_context(|| {
                format!(
                    "unknown policy {policy:?}: use site_choice, required, network_only or \
                     operator_assigned"
                )
            })?;
            // In `host` mode a policy changes which sites run the plugin, so
            // its tap_enable and tap_disable run there (`plugin::lifecycle`).
            let changed = if matches!(
                config.runtime.tenant_resolution,
                trovato_kernel::middleware::TenantResolution::Host
            ) {
                let state = lifecycle_state(&config).await?;
                let (changed, warnings) =
                    plugin::lifecycle::set_policy(&state, &name, parsed).await?;
                for warning in warnings {
                    eprintln!("Warning: {warning}");
                }
                changed
            } else {
                plugin::site_plugins::set_policy(&pool, &name, parsed).await?
            };
            println!(
                "{name} is {parsed} on sites{}.",
                if changed { "" } else { " (it already was)" }
            );
            if changed {
                println!(
                    "{}",
                    bump_from_cli(&config, &[CacheKind::SitePlugins]).await
                );
                purge_edge_from_cli(&config).await?;
            }
            return Ok(());
        }
    }

    // Install and migrate may write any table a plugin's migrations touch.
    // Which plugins run still waits for a restart.
    println!("{}", bump_from_cli(&config, &CacheKind::ALL).await);

    Ok(())
}

/// The application state a plugin lifecycle command calls the plugin's taps
/// with ([`plugin::lifecycle`]): the plugins loaded as `trovato serve` loads
/// them, without a starting server's writes ([`AppState::for_inspection`]).
async fn lifecycle_state(config: &Config) -> Result<AppState> {
    AppState::for_inspection(config)
        .await
        .context("failed to load the plugins")
}

/// Run a config CLI command with a minimal context (pool only).
async fn run_config_command(action: ConfigAction) -> Result<()> {
    let config = Config::from_env().context("failed to load configuration")?;

    let pool = db::create_pool(&config)
        .await
        .context("failed to create database pool")?;

    // Resolved before anything is written (schema preparation included), so
    // a name that is no site stops the command first.
    let site = match &action {
        ConfigAction::Export { site, .. } | ConfigAction::Import { site, .. } => site.as_deref(),
    };
    let scope = match site {
        Some(site) => Some(config_storage::site::scope(&pool, site).await?),
        None => None,
    };

    prepare_schema_for_cli(&pool, &config).await?;

    // `file` config entities carry bytes, which go to the site's file storage.
    let files = std::sync::Arc::new(
        trovato_kernel::file::FileService::new(
            pool.clone(),
            trovato_kernel::file::build_storage(
                &config.file_storage,
                &config.uploads_dir,
                &config.files_url,
            )?,
        )
        .with_upload_ceiling(config.runtime.upload_max_file_size)
        .with_hosted(
            config.runtime.tenant_resolution == trovato_kernel::middleware::TenantResolution::Host,
        )
        .with_scan_unavailable(
            config
                .slots
                .providers(trovato_kernel::slots::FILE_SCAN)
                .iter()
                .any(|p| matches!(p, trovato_kernel::slots::Provider::Plugin(_))),
        ),
    );
    // Plugin config tables are named in the manifests on disk.
    let plugins = config_storage::PluginConfigSet::discover(&config.plugin_path()).await;
    let storage = config_storage::DirectConfigStorage::new(pool.clone())
        .with_files(files)
        .with_plugins(plugins)
        .with_themes(config.themes_dirs.clone())
        .for_command()
        // Feed paths are compared per site only where sites are served apart.
        .with_host_mode(matches!(
            config.runtime.tenant_resolution,
            trovato_kernel::middleware::TenantResolution::Host
        ));
    // An import that writes calls the plugins' taps as every other writer
    // does: a plugin status it switches through `plugin::lifecycle`, a tag it
    // writes through `gather::term_taps`, which loading the plugins connects.
    let storage = match &action {
        ConfigAction::Import { dry_run: false, .. } => storage.with_lifecycle(config.clone()),
        _ => storage,
    };
    // The field kinds the enabled plugins declare, so an import can check the
    // values of a plugin kind (nothing is loaded when no enabled plugin
    // declares one). An export reads no values through them, so it loads none.
    if matches!(action, ConfigAction::Import { .. }) {
        let enabled: std::collections::HashSet<String> = plugin::status::get_enabled_names(&pool)
            .await
            .context("failed to read the enabled plugins")?
            .into_iter()
            .collect();
        storage.set_field_kinds(
            content::field_kinds::load_for_cli(&pool, &config.plugin_path(), &enabled).await,
        );
    }

    let run = async {
        match action {
            ConfigAction::Export { dir, clean, .. } => {
                let dir = std::path::PathBuf::from(dir);
                let result =
                    config_storage::yaml::export_config(&storage, &pool, &dir, clean).await?;
                print_config_summary("Exported", &dir, &result);
                Ok(None)
            }
            ConfigAction::Import {
                dir,
                dry_run,
                skip_unchanged,
                ..
            } => {
                let dir = std::path::PathBuf::from(dir);
                let result = if skip_unchanged {
                    config_storage::yaml::import_changed_config(&storage, &pool, &dir, dry_run)
                        .await?
                } else {
                    config_storage::yaml::import_config(&storage, &pool, &dir, dry_run).await?
                };
                let verb = if dry_run { "Would import" } else { "Imported" };
                print_config_summary(verb, &dir, &result);
                Ok((!dry_run).then_some(result))
            }
        }
    };
    // In the site's scope, as a request on its own host: every read and
    // write the command makes is the site's.
    let imported: Result<Option<config_storage::yaml::ConfigOpResult>> = match scope {
        Some(scope) => tenant_scope::scope(scope, run).await,
        None => run.await,
    };
    if let Some(result) = imported? {
        // Cache generations and the static search index are network wide.
        // Any cached kind may have changed, so every kind is bumped.
        println!("{}", bump_from_cli(&config, &CacheKind::ALL).await);
        // Imported content, aliases and search settings bypass the item
        // service, so the static search index is rebuilt in full.
        trovato_kernel::cron::request_search_index_rebuild(&pool).await;
        if result.counts.contains_key("plugin_status") {
            println!("{CLI_PLUGIN_RESTART_NOTE}");
        }
    }

    Ok(())
}

/// End every session of `user_id` through the session index in Redis, and say
/// what happened in a line fit for the terminal.
///
/// Used by the command line password reset, which runs in its own process
/// without an `AppState`. The site's session tracking refuses a session whose
/// index entry is gone, so removing the entries here ends the sessions in the
/// running site too.
async fn end_sessions_from_cli(config: &Config, user_id: uuid::Uuid) -> String {
    let registry = match redis::Client::open(config.redis_url.as_str()) {
        Ok(client) => services::session_registry::SessionRegistry::new(
            client,
            session::DEFAULT_SESSION_EXPIRY_HOURS * 3600,
        ),
        Err(e) => {
            return format!(
                "Existing sessions were NOT ended: the Redis URL is not usable ({e}). \
                 They end when they idle out, or from the user's sessions page."
            );
        }
    };
    match registry.revoke_all_except(user_id, None).await {
        Ok(revoked) => format!("Ended {} existing session(s).", revoked.len()),
        Err(e) => format!(
            "Existing sessions were NOT ended: Redis could not be reached ({e:#}). \
             They end when they idle out, or from the user's sessions page."
        ),
    }
}

/// Clear the sign in lock of `user` in Redis, as Unlock on the site does.
/// Returns whether there was one.
async fn clear_lock_from_cli(config: &Config, user: &models::User) -> Result<bool> {
    let redis = redis::Client::open(config.redis_url.as_str()).context("invalid REDIS_URL")?;
    trovato_kernel::lockout::LockoutService::new(redis)
        .clear_account(user)
        .await
}

/// Run a user CLI command with a minimal context (pool only).
async fn run_user_command(action: UserAction) -> Result<()> {
    let config = Config::from_env().context("failed to load configuration")?;

    let pool = db::create_pool(&config)
        .await
        .context("failed to create database pool")?;

    prepare_schema_for_cli(&pool, &config).await?;

    match action {
        UserAction::Create {
            username,
            mail,
            display_name,
            roles,
            blocked,
            no_password,
        } => {
            let account = NewAccount {
                username,
                // Trimmed: a whitespace-only address is "no address", as the
                // admin form's storage path treats it.
                mail: mail.unwrap_or_default().trim().to_string(),
                display_name: display_name.unwrap_or_default().trim().to_string(),
                roles,
                blocked,
            };
            let password = if no_password {
                None
            } else {
                Some(password_prompt::read_password_from_stdin("Password: ")?)
            };
            create_user_from_cli(&config, account, password).await?;
        }
        UserAction::ResetPassword {
            username,
            password,
            site,
        } => {
            let password = match password {
                Some(p) => p,
                None => password_prompt::read_password_from_stdin("New password: ")?,
            };

            if let Err(msg) = models::PasswordPolicy::load(&pool)
                .await?
                .validate(&password)
            {
                anyhow::bail!("{msg}");
            }

            let scope = export_scope(&pool, site.as_deref()).await?;
            let user = tenant_scope::scope(scope, models::User::find_by_name(&pool, &username))
                .await?
                .context(format!("User '{username}' not found."))?;

            let updated = services::user::reset_password_offline(&pool, user.id, &password).await?;
            if updated {
                println!("Password updated for user '{username}'.");
            } else {
                anyhow::bail!("Failed to update password for user '{username}'.");
            }

            // A reset ends the account's existing sessions, as a reset through
            // the site does. This process has no running site to ask, so it
            // goes to the same Redis-backed session index directly. The
            // password is already changed either way, so a Redis that cannot
            // be reached is reported rather than turned into a failure.
            println!("{}", end_sessions_from_cli(&config, user.id).await);
            // And clears the sign in lock wrong guesses at the old one made.
            match clear_lock_from_cli(&config, &user).await {
                Ok(true) => println!("Cleared the account's sign in lock."),
                Ok(false) => {}
                Err(e) => println!(
                    "A sign in lock, if there is one, was NOT cleared: Redis could not be \
                     reached ({e:#}). It ends by itself within 15 minutes."
                ),
            }
            println!("{}", bump_from_cli(&config, &[CacheKind::Users]).await);
        }
        UserAction::Unlock { username, site } => {
            let scope = export_scope(&pool, site.as_deref()).await?;
            let user = tenant_scope::scope(scope, models::User::find_by_name(&pool, &username))
                .await?
                .context(format!("User '{username}' not found."))?;
            if clear_lock_from_cli(&config, &user).await? {
                let audit = services::audit::AuditTrail::offline(pool.clone()).await;
                audit
                    .security(
                        SecurityEvent::new(SecurityEventKind::UserUnlocked)
                            .user(user.id)
                            .detail("via", "cli"),
                    )
                    .await;
                audit
                    .record_on(
                        user.tenant_id,
                        "unlock",
                        "user",
                        user.id,
                        None,
                        serde_json::json!({ "via": "cli" }),
                    )
                    .await;
                println!("Unlocked sign in for user '{username}'.");
            } else {
                println!("Sign in for user '{username}' was not locked: nothing to clear.");
            }
        }
        UserAction::ResetSecondFactor {
            username,
            passkeys,
            site,
        } => {
            use services::second_factor::{self, ResetBy};
            let scope = export_scope(&pool, site.as_deref()).await?;
            let user = tenant_scope::scope(scope, models::User::find_by_name(&pool, &username))
                .await?
                .context(format!("User '{username}' not found."))?;
            let audit = services::audit::AuditTrail::offline(pool.clone()).await;
            let reset = second_factor::reset(
                &pool,
                &trovato_kernel::audit::SecurityAudit::new(pool.clone()),
                user.id,
                passkeys,
                ResetBy::Cli,
            )
            .await?;
            if reset.factor {
                println!("Reset the second factor of user '{username}'.");
            } else {
                println!("User '{username}' has no second factor: nothing to reset.");
            }
            if passkeys {
                println!("Removed {} passkey(s).", reset.passkeys);
            }
            if reset.changed() {
                println!("{}", end_sessions_from_cli(&config, user.id).await);
                second_factor::record_reset(&audit, user.tenant_id, user.id, reset, ResetBy::Cli)
                    .await;
            }
        }
        UserAction::RoleAdd { username, role } => {
            let (user, role) = find_user_and_role(&pool, &username, &role).await?;
            // Idempotent: `assign_to_user` upserts, so re-running is not an
            // error, and saying which it was is more use than a bare "done".
            //
            // The grant and its `user.roles_changed` commit together.
            let audit = services::audit::AuditTrail::offline(pool.clone()).await;
            // Whether this assigned the role is the insert's own answer, so a
            // grant is recorded exactly when this run made it.
            let mut tx = pool.begin().await?;
            let already = !models::Role::assign_to_user(&mut *tx, user.id, role.id).await?;
            let name = if already {
                None
            } else {
                Some(
                    services::role::membership_event_in(&audit, &mut tx, user.id, role.id, "added")
                        .await?,
                )
            };
            tx.commit().await?;
            if let Some(name) = name {
                services::role::record_membership(&audit, user.id, role.id, &name, "added").await;
            }
            if already {
                println!(
                    "User '{username}' already had role '{}'.",
                    role.machine_name
                );
            } else {
                println!("User '{username}' now has role '{}'.", role.machine_name);
                println!(
                    "{}",
                    bump_from_cli(&config, &[CacheKind::Permissions]).await
                );
            }
        }
        UserAction::RoleRemove { username, role } => {
            let (user, role) = find_user_and_role(&pool, &username, &role).await?;
            // The removal and its `user.roles_changed` commit together.
            let audit = services::audit::AuditTrail::offline(pool.clone()).await;
            let mut tx = pool.begin().await?;
            let guard = models::role::AdminGuard::begin(&mut tx).await?;
            models::Role::remove_from_user(&mut *tx, user.id, role.id).await?;
            guard
                .finish(&mut tx, "removing this role from this user")
                .await?;
            let name =
                services::role::membership_event_in(&audit, &mut tx, user.id, role.id, "removed")
                    .await?;
            tx.commit().await?;
            services::role::record_membership(&audit, user.id, role.id, &name, "removed").await;
            println!(
                "User '{username}' no longer has role '{}'.",
                role.machine_name
            );
            println!(
                "{}",
                bump_from_cli(&config, &[CacheKind::Permissions]).await
            );
        }
        UserAction::ReplayErasures => {
            let state = AppState::new(&config)
                .await
                .context("failed to initialize application state")?;
            println!("Deleting the accounts the ledger lists:");
            // Each id prints once its deletion has committed, so a failure
            // partway still shows what was deleted before it.
            let count = services::user_erasure::replay_erasures(
                &pool,
                state.users(),
                state.session_registry(),
                |id| println!("  {id}"),
            )
            .await?;
            if count == 0 {
                println!("No erased account exists in this database.");
            } else {
                println!("Deleted {count} account(s).");
            }
        }
        UserAction::Roles { username } => {
            let user = models::User::find_by_name(&pool, &username)
                .await?
                .context(format!("User '{username}' not found."))?;
            let roles = models::Role::get_user_roles(&pool, user.id).await?;
            if roles.is_empty() {
                println!("User '{username}' holds no roles.");
            } else {
                println!("User '{username}' holds {} role(s):", roles.len());
                for role in roles {
                    println!("  {}", role.machine_name);
                }
            }
        }
    }

    Ok(())
}

/// `trovato site disable` and `enable`: one call into
/// `services::site_roles::set_enabled`, then the bump that tells every server.
async fn set_site_enabled(
    pool: &sqlx::PgPool,
    config: &Config,
    machine_name: &str,
    enable: bool,
) -> Result<()> {
    let changed = services::site_roles::set_enabled(pool, machine_name, enable).await?;
    if changed {
        record_on_site(
            pool,
            machine_name,
            "update",
            ("site", machine_name),
            serde_json::json!({ "enabled": enable }),
        )
        .await;
    }
    println!(
        "{machine_name} is {}{}.",
        if enable { "enabled" } else { "disabled" },
        if changed { "" } else { " (it already was)" }
    );
    println!(
        "{}",
        bump_from_cli(config, &[CacheKind::TenantDomains]).await
    );
    Ok(())
}

/// `trovato site limits <site>`: show a site's budgets and cache share, or
/// set the ones given (the others kept) or clear them all, then the bump
/// that tells every server.
async fn site_limits(
    pool: &sqlx::PgPool,
    config: &Config,
    machine_name: &str,
    change: trovato_kernel::middleware::SiteRateLimits,
    clear: bool,
) -> Result<()> {
    let changed = clear || change != Default::default();
    // A change is merged into what is stored in one statement, never read
    // here and written back whole, so a concurrent change of another limit
    // is kept.
    let limits = if clear {
        let cleared = trovato_kernel::middleware::SiteRateLimits::default();
        services::site_roles::set_rate_limits(pool, machine_name, cleared).await?;
        cleared
    } else if changed {
        services::site_roles::update_rate_limits(pool, machine_name, change).await?
    } else {
        services::site_roles::rate_limits(pool, machine_name).await?
    };
    if changed {
        record_on_site(
            pool,
            machine_name,
            "update",
            ("site", machine_name),
            serde_json::json!({ "limits": {
                "requests": limits.requests,
                "writes": limits.writes,
                "cache_share": limits.cache_share,
            } }),
        )
        .await;
    }
    let defaults = trovato_kernel::state::rate_limit_config_from(pool).await;
    let default_share = stored_default_cache_share(pool, config).await?;
    let describe = |own: Option<u32>, default: u32, what: &str| match own {
        Some(n) => format!("{n} {what} a minute (its own)"),
        None => format!("{what} a minute: the install default ({default})"),
    };
    let share = match limits.cache_share {
        Some(share) => format!("cache share {share}% of each cache (its own)"),
        None => format!("cache share: the install default ({default_share}% of each cache)"),
    };
    if machine_name == "default" {
        println!("{machine_name} (the network): {share}.");
    } else {
        println!(
            "{machine_name}: {}; {}; {share}.",
            describe(limits.requests, defaults.site.0, "requests"),
            describe(limits.writes, defaults.site_writes.0, "writes"),
        );
    }
    if changed {
        println!(
            "{}",
            bump_from_cli(config, &[CacheKind::TenantDomains]).await
        );
    }
    Ok(())
}

/// The install wide cache share as a server would read it: the environment
/// variable, else the stored setting, else the default.
async fn stored_default_cache_share(pool: &sqlx::PgPool, config: &Config) -> Result<u8> {
    use trovato_kernel::cache::site_share::{SHARE_CONFIG_KEY, effective_default_percent};
    let stored = if config.runtime.site_cache_share.is_some() {
        None
    } else {
        trovato_kernel::models::SiteConfig::get(pool, SHARE_CONFIG_KEY).await?
    };
    Ok(effective_default_percent(
        config.runtime.site_cache_share,
        stored.as_ref(),
    ))
}

/// `trovato site limits --default-cache-share <percent>`: store the install
/// wide share and tell every server.
async fn set_default_cache_share(pool: &sqlx::PgPool, config: &Config, share: u8) -> Result<()> {
    use trovato_kernel::cache::site_share::{SHARE_CONFIG_KEY, SHARE_ENV};
    trovato_kernel::models::SiteConfig::set(pool, SHARE_CONFIG_KEY, serde_json::json!(share))
        .await
        .context("failed to store the install wide cache share")?;
    println!("Every site without its own share now holds at most {share}% of each cache.");
    if config.runtime.site_cache_share.is_some() {
        println!(
            "{SHARE_ENV} is set in this environment and wins over the setting where it is set."
        );
    }
    println!(
        "{}",
        bump_from_cli(config, &[CacheKind::TenantDomains]).await
    );
    Ok(())
}

/// `trovato site limits --report`: the network administrator's limit report
/// as plain text, built as the page builds it, with no server's cache fill.
async fn site_limits_report(pool: &sqlx::PgPool, config: &Config) -> Result<()> {
    use trovato_kernel::services::limit_report;
    let directory = trovato_kernel::middleware::TenantDirectory::default();
    directory.set_env_share(config.runtime.site_cache_share);
    directory
        .reload_from_db(pool)
        .await
        .context("failed to load the sites")?;
    let policy = trovato_kernel::cache::site_share::installed().policy();
    let limits = trovato_kernel::state::rate_limit_config_from(pool).await;
    let redis = redis::Client::open(config.redis_url.as_str()).context("invalid REDIS_URL")?;
    let inputs = limit_report::Inputs {
        directory: &directory,
        config: &limits,
        policy: &policy,
        fill: None,
    };
    let rows = limit_report::build(&redis, &inputs, chrono::Utc::now().timestamp())
        .await
        .context("failed to read the limit events")?;
    print!("{}", limit_report::to_text(&rows));
    Ok(())
}

/// Keep stored control characters out of tab-separated terminal output.
fn plain_field(value: &str) -> String {
    value.replace(char::is_control, " ")
}

/// `items` joined by commas, or `none`.
fn listed(items: &[String]) -> String {
    if items.is_empty() {
        "none".to_string()
    } else {
        items.join(", ")
    }
}

/// Record on the site `machine_name`'s own audit log what the command line did to
/// it, as the network's screens record it: the site reads it as a network
/// administrator's. The change has happened, so a failure is a warning.
async fn record_on_site(
    pool: &sqlx::PgPool,
    machine_name: &str,
    action: &str,
    entity: (&str, &str),
    details: serde_json::Value,
) {
    let recorded = async {
        let site = services::site_roles::find_site(pool, machine_name).await?;
        // Whether the site runs the audit log.
        plugin::site_plugins::reload(pool).await?;
        services::audit::AuditTrail::offline(pool.clone())
            .await
            .record_on(site.id, action, entity.0, entity.1, None, details)
            .await;
        anyhow::Ok(())
    };
    if let Err(e) = recorded.await {
        eprintln!("Warning: not recorded in {machine_name}'s audit log: {e:#}");
    }
}

/// Run a hosted site command using the same services as the admin screens.
async fn run_site_command(action: SiteAction) -> Result<()> {
    let config = Config::from_env().context("failed to load configuration")?;
    let pool = db::create_pool(&config)
        .await
        .context("failed to create database pool")?;
    match &action {
        SiteAction::Item {
            action: SiteItemAction::List { .. },
        }
        | SiteAction::Role {
            action: SiteRoleAction::List { .. },
        }
        | SiteAction::Static {
            action: SiteStaticAction::List { .. },
        }
        | SiteAction::Catalogue { .. } => check_schema_for_cli(&config).await?,
        _ => prepare_schema_for_cli(&pool, &config).await?,
    }

    match action {
        SiteAction::AdoptTemplate {
            machine_name,
            kind,
            id,
            replace,
        } => {
            // Which formats a site owns decides which `use` permissions it may hold.
            content::text_format::reload(&pool)
                .await
                .context("failed to load the text formats")?;
            use services::site_templates::{Adopted, TemplateKind};
            let kind = TemplateKind::parse(&kind)?;
            let (parts, caches): (&str, &[CacheKind]) = match kind {
                TemplateKind::ItemType => (
                    "fields",
                    &[
                        CacheKind::ContentTypes,
                        CacheKind::Permissions,
                        CacheKind::Lenses,
                    ],
                ),
                TemplateKind::Role => ("permissions", &[CacheKind::Permissions]),
                TemplateKind::Category => ("definition", &[CacheKind::Categories]),
            };
            let kind = (kind, kind.as_str());
            match services::site_templates::adopt(&pool, &machine_name, kind.1, &id, replace)
                .await?
            {
                Adopted::Copied { holds } => {
                    println!(
                        "{machine_name} now has its own copy of the network's {} {id:?}{}",
                        kind.1,
                        match kind.0 {
                            TemplateKind::ItemType => ".",
                            TemplateKind::Role => ", given to nobody until its owner gives it.",
                            TemplateKind::Category => ", with no tags.",
                        }
                    );
                    if kind.0 != TemplateKind::Category {
                        println!("{parts}: {}", listed(&holds));
                    }
                    println!("{}", bump_from_cli(&config, caches).await);
                }
                Adopted::Unchanged => {
                    println!(
                        "{machine_name} already has its own {} {id:?}; nothing changed.{}",
                        kind.1,
                        if replace {
                            String::new()
                        } else if kind.0 == TemplateKind::Category && id == "stages" {
                            " It holds the workflow stages, which are the main site's: no \
                             command changes it."
                                .to_string()
                        } else {
                            format!(" With --replace it is given the template's {parts}.")
                        }
                    );
                }
                Adopted::Replaced { added, removed } => {
                    println!(
                        "{machine_name}'s {} {id:?} now holds the template's {parts}.",
                        kind.1
                    );
                    if kind.0 == TemplateKind::Category {
                        println!("changed: {}", listed(&added));
                    } else {
                        println!("added: {}", listed(&added));
                        println!("removed: {}", listed(&removed));
                    }
                    println!("{}", bump_from_cli(&config, caches).await);
                    purge_edge_from_cli(&config).await?;
                }
            }
        }
        SiteAction::Catalogue { json } => {
            let entries = trovato_kernel::catalogue::report(&pool).await?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&entries)
                        .context("failed to write the catalogue")?
                );
            } else {
                for e in &entries {
                    println!(
                        "{}\t{}\t{}\t{}",
                        plain_field(&e.owner),
                        plain_field(&e.kind),
                        plain_field(&e.id),
                        e.state.as_str()
                    );
                }
            }
        }
        SiteAction::Create {
            machine_name,
            name,
            owner,
            owner_mail,
            domain,
        } => {
            let site = services::tenant_service::create_site_with_new_owner(
                &pool,
                name.as_deref().unwrap_or(&machine_name),
                &machine_name,
                &owner,
                owner_mail.as_deref().unwrap_or_default(),
                config.runtime.base_domain.as_deref(),
                config.runtime.network_host.as_deref(),
                domain.as_deref(),
            )
            .await?;
            let machine_name = &site.tenant.machine_name;
            let nothing = serde_json::json!({});
            record_on_site(
                &pool,
                machine_name,
                "create",
                ("site", machine_name),
                nothing,
            )
            .await;
            println!(
                "Created site '{}' ({}), owned by '{}' (an account of the site, with no password).",
                site.tenant.name,
                site.tenant.id,
                owner.trim()
            );
            if let Some(primary) = &site.primary_domain {
                println!("Primary domain: {primary}");
            }
            if let Some(domain) = &domain {
                println!("Custom domain: {domain}");
            }
            println!(
                "{}",
                bump_from_cli(
                    &config,
                    // Its copies of the main site's templates come with it.
                    &[
                        CacheKind::TenantDomains,
                        CacheKind::ContentTypes,
                        CacheKind::Lenses
                    ]
                )
                .await
            );
        }
        SiteAction::Member {
            action:
                SiteMemberAction::Add {
                    machine_name,
                    username_or_email,
                    roles,
                },
        } => {
            let roles: Vec<&str> = roles.iter().map(String::as_str).collect();
            services::site_roles::add_member(&pool, &machine_name, &username_or_email, &roles)
                .await?;
            // Without the name typed, as on the network's screen.
            record_on_site(
                &pool,
                &machine_name,
                "add_member",
                ("site", &machine_name),
                serde_json::json!({ "roles": roles }),
            )
            .await;
            println!(
                "If an account {username_or_email:?} exists, it is now a member of {machine_name} \
                 holding {}.",
                roles.join(", ")
            );
            println!(
                "{}",
                bump_from_cli(&config, &[CacheKind::Permissions, CacheKind::TenantDomains]).await
            );
        }
        SiteAction::Member {
            action: SiteMemberAction::List { machine_name },
        } => {
            let site = services::site_roles::find_site(&pool, &machine_name).await?;
            for member in services::site_roles::list_members(&pool, site.id).await? {
                println!(
                    "{}\t{}\t{}",
                    member.name,
                    member.mail,
                    member.roles.join(",")
                );
            }
        }
        SiteAction::Role {
            action:
                SiteRoleAction::Add {
                    machine_name,
                    role,
                    permissions,
                },
        } => {
            let permissions: Vec<&str> = permissions.iter().map(String::as_str).collect();
            // Only a new grant needs to validate site-owned text formats.
            content::text_format::reload(&pool)
                .await
                .context("failed to load the text formats")?;
            let added =
                services::site_roles::add_role_counted(&pool, &machine_name, &role, &permissions)
                    .await?;
            println!("Role {role:?} on {machine_name} holds what it held and {permissions:?}.");
            println!("grants added: {}", added.added);
            println!(
                "{}",
                bump_from_cli(&config, &[CacheKind::Permissions]).await
            );
        }
        SiteAction::Role {
            action:
                SiteRoleAction::List {
                    machine_name,
                    role,
                    json,
                },
        } => {
            let roles =
                services::site_roles::list_role_grants(&pool, &machine_name, role.as_deref())
                    .await?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&roles).context("failed to write the roles")?
                );
            } else {
                for role in roles {
                    let name = plain_field(&role.role);
                    if role.permissions.is_empty() {
                        println!("{name}");
                    }
                    for permission in &role.permissions {
                        println!("{name}\t{}", plain_field(permission));
                    }
                }
            }
        }
        SiteAction::Role {
            action:
                SiteRoleAction::Remove {
                    machine_name,
                    role,
                    permissions,
                },
        } => {
            if permissions.is_empty() {
                services::site_roles::delete_role(&pool, &machine_name, &role).await?;
                println!("Role {role:?} has been deleted from {machine_name}.");
            } else {
                let permissions: Vec<&str> = permissions.iter().map(String::as_str).collect();
                let removed = services::site_roles::remove_permissions(
                    &pool,
                    &machine_name,
                    &role,
                    &permissions,
                )
                .await?;
                println!("Role {role:?} on {machine_name} no longer holds {permissions:?}.");
                println!("grants removed: {removed}");
                if removed == 0 {
                    return Ok(());
                }
            }
            println!(
                "{}",
                bump_from_cli(&config, &[CacheKind::Permissions]).await
            );
            purge_edge_from_cli(&config).await?;
        }
        SiteAction::Item {
            action:
                SiteItemAction::List {
                    machine_name,
                    after,
                    limit,
                    item_type,
                    status,
                    json,
                },
        } => {
            let filter = services::site_items::ItemFilter {
                item_type,
                status: status
                    .as_deref()
                    .map(services::site_items::parse_status)
                    .transpose()?,
                after,
                limit: Some(limit),
            };
            let items = services::site_items::list_items(&pool, &machine_name, &filter).await?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&items).context("failed to write the items")?
                );
            } else {
                for item in &items {
                    println!(
                        "{}\t{}\t{}\t{}\t{}\t{}",
                        item.id,
                        plain_field(&item.item_type),
                        if item.status == 1 {
                            "published"
                        } else {
                            "unpublished"
                        },
                        plain_field(&item.title),
                        plain_field(item.alias.as_deref().unwrap_or("-")),
                        item.changed
                    );
                }
            }
            if i64::try_from(items.len()).is_ok_and(|n| n == limit)
                && let Some(last) = items.last()
            {
                eprintln!("More may follow: --after {}", last.id);
            }
        }
        SiteAction::Static {
            action:
                SiteStaticAction::Import {
                    machine_name,
                    directory,
                },
        } => {
            use trovato_kernel::file::{build_storage, site_static};
            let site = tenant_scope::of_site(&pool, &machine_name).await?;
            let storage =
                build_storage(&config.file_storage, &config.uploads_dir, &config.files_url)?;
            let report =
                site_static::import(&pool, storage.as_ref(), site.tenant, &directory).await?;
            for path in &report.paths {
                if config
                    .runtime
                    .static_dirs
                    .iter()
                    .any(|dir| dir.join(path).is_file())
                {
                    println!("the install already serves {path}: its file is the one visitors get");
                }
            }
            println!(
                "Static files of {machine_name}: {} stored, {} unchanged, {} removed.",
                report.stored, report.unchanged, report.removed
            );
        }
        SiteAction::Static {
            action: SiteStaticAction::List { machine_name },
        } => {
            let site = tenant_scope::of_site(&pool, &machine_name).await?;
            for file in trovato_kernel::file::site_static::list(&pool, site.tenant).await? {
                println!("{}\t{}\t{}", file.path, file.size, file.sha256);
            }
        }
        SiteAction::Domain {
            action:
                SiteDomainAction::Add {
                    machine_name,
                    hostname,
                },
        } => {
            let hostname = services::tenant_service::add_domain(
                &pool,
                &machine_name,
                &hostname,
                config.runtime.base_domain.as_deref(),
                config.runtime.network_host.as_deref(),
            )
            .await?;
            record_on_site(
                &pool,
                &machine_name,
                "create",
                ("domain", &hostname),
                serde_json::json!({}),
            )
            .await;
            println!("{hostname} now serves {machine_name}.");
            println!(
                "{}",
                bump_from_cli(&config, &[CacheKind::TenantDomains]).await
            );
        }
        SiteAction::Domain {
            action:
                SiteDomainAction::Primary {
                    machine_name,
                    hostname,
                },
        } => {
            let changed =
                services::tenant_service::set_primary_domain(&pool, &machine_name, &hostname)
                    .await
                    .map_err(domain_refusal)?;
            if changed {
                record_on_site(
                    &pool,
                    &machine_name,
                    "update",
                    ("domain", &hostname),
                    serde_json::json!({ "primary": true }),
                )
                .await;
                println!("{hostname} is now the primary domain of {machine_name}.");
                println!(
                    "{}",
                    bump_from_cli(&config, &[CacheKind::TenantDomains]).await
                );
            } else {
                println!(
                    "{hostname} is already the primary domain of {machine_name}; nothing changed."
                );
            }
        }
        SiteAction::Domain {
            action:
                SiteDomainAction::Remove {
                    machine_name,
                    hostname,
                },
        } => {
            let removed = services::tenant_service::remove_domain(&pool, &machine_name, &hostname)
                .await
                .map_err(domain_refusal)?;
            record_on_site(
                &pool,
                &machine_name,
                "delete",
                ("domain", &removed),
                serde_json::json!({}),
            )
            .await;
            println!("{removed} has been removed from {machine_name}.");
            println!(
                "{}",
                bump_from_cli(&config, &[CacheKind::TenantDomains]).await
            );
        }
        SiteAction::Disable { machine_name } => {
            set_site_enabled(&pool, &config, &machine_name, false).await?;
        }
        SiteAction::Limits {
            machine_name,
            requests,
            writes,
            cache_share,
            clear,
            default_cache_share,
            report,
        } => {
            if report {
                site_limits_report(&pool, &config).await?;
            } else if let Some(share) = default_cache_share {
                set_default_cache_share(&pool, &config, share).await?;
            } else {
                let machine_name = machine_name.context("name the site whose limits to show")?;
                let change = trovato_kernel::middleware::SiteRateLimits {
                    requests,
                    writes,
                    cache_share,
                };
                site_limits(&pool, &config, &machine_name, change, clear).await?;
            }
        }
        SiteAction::Enable { machine_name } => {
            set_site_enabled(&pool, &config, &machine_name, true).await?;
        }
        SiteAction::Plugin { action } => {
            let (machine_name, plugin_name, enable) = match action {
                SitePluginAction::Enable {
                    machine_name,
                    plugin,
                } => (machine_name, plugin, true),
                SitePluginAction::Disable {
                    machine_name,
                    plugin,
                } => (machine_name, plugin, false),
            };
            // The plugins' routes come from `tap_menu`, so the plugins are
            // loaded, and the routes built, as `trovato serve` does, to
            // refuse a plugin whose route shape another plugin on the site
            // serves; the same state calls the plugin's tap_enable or
            // tap_disable on that site (`plugin::lifecycle`).
            let (state, skips) = plugin_routes_from_cli(&config).await?;
            let outcome = if enable {
                let menus: Vec<_> = state.menu_registry().all().cloned().collect();
                plugin::lifecycle::enable_on_site(
                    &state,
                    &machine_name,
                    &plugin_name,
                    &menus,
                    &skips,
                )
                .await?
            } else {
                plugin::lifecycle::disable_on_site(&state, &machine_name, &plugin_name).await?
            };
            for warning in &outcome.warnings {
                eprintln!("Warning: {plugin_name}'s tap_disable failed: {warning}");
            }
            let changed = outcome.changed;
            if changed {
                record_on_site(
                    &pool,
                    &machine_name,
                    if enable { "enable" } else { "disable" },
                    ("plugin", &plugin_name),
                    serde_json::json!({}),
                )
                .await;
            }
            println!(
                "{plugin_name} is {} on {machine_name}{}.",
                if enable { "enabled" } else { "disabled" },
                if changed { "" } else { " (it already was)" }
            );
            if changed {
                println!(
                    "{}",
                    bump_from_cli(&config, &[CacheKind::SitePlugins]).await
                );
                purge_edge_from_cli(&config).await?;
            }
        }
    }
    Ok(())
}

/// A domain change's refusal as the network admin screen words it, so
/// `trovato site domain` and the screen refuse alike; any other error as it
/// is.
fn domain_refusal(e: anyhow::Error) -> anyhow::Error {
    match e.downcast_ref::<services::tenant_service::Refusal>() {
        Some(refusal) => anyhow::anyhow!(routes::admin_network::refusal_message(refusal)),
        None => e,
    }
}

/// The plugins loaded and their routes built as `trovato serve` builds
/// them, without the writes a starting server makes
/// ([`AppState::for_inspection`]): the state, and the plugin routes the
/// build skipped.
async fn plugin_routes_from_cli(
    config: &Config,
) -> Result<(AppState, Arc<routes::live::PluginRouteSkips>)> {
    let state = AppState::for_inspection(config)
        .await
        .context("failed to load the plugins")?;
    let skips = plugin_routes_of(&state)?;
    Ok((state, skips))
}

/// The plugin routes `trovato serve` would skip with the plugins of `state`.
fn plugin_routes_of(state: &AppState) -> Result<Arc<routes::live::PluginRouteSkips>> {
    let kernel = routes::kernel_router(state).with_state(state.clone());
    routes::live::LiveRoutes::install(state, kernel, true)
        .context("the gather, feed and plugin routes could not be built")?;
    Ok(state.plugin_route_skips())
}

/// The part of `trovato plugin list` that needs the plugins loaded: each
/// plugin route the server would not serve, with the reason, network wide
/// and on each site that owns a gather it collides with, found the way
/// `trovato serve` finds them. Prints nothing when every route is served;
/// says so on stderr when the plugins could not be loaded or the routes
/// built, without failing the listing above it.
async fn print_skipped_plugin_routes(state: Result<AppState>, pool: &sqlx::PgPool) {
    let skips = match state.and_then(|state| plugin_routes_of(&state)) {
        Ok(skips) => skips,
        Err(e) => {
            eprintln!("Plugin routes not checked: {e:#}");
            return;
        }
    };
    if skips.shared.is_empty() && skips.sites.is_empty() {
        return;
    }
    println!();
    println!("Plugin routes not served:");
    for route in &skips.shared {
        println!(
            "  {:<20} {} {}  skipped: {}",
            route.plugin, route.method, route.path, route.reason
        );
    }
    for (site, routes) in &skips.sites {
        let name = match models::tenant::Tenant::find_by_id(pool, *site).await {
            Ok(Some(tenant)) => tenant.machine_name,
            _ => site.to_string(),
        };
        for route in routes {
            println!(
                "  {:<20} {} {}  skipped on {name}: {}",
                route.plugin, route.method, route.path, route.reason
            );
        }
    }
}

/// What `trovato user create` was asked for, short of the password.
struct NewAccount {
    username: String,
    mail: String,
    display_name: String,
    roles: Vec<String>,
    blocked: bool,
}

/// `trovato user create`: the admin "Add user" form's checks and write, from
/// the command line.
///
/// The account is written by the site's own `UserService`, as the form writes
/// it, so `tap_user_register` reaches the enabled plugins and the audit trail
/// records it; roles go through `RoleService`, which audits each grant as the
/// form's role checkboxes do. That takes the full server state, built here the
/// way `trovato generate` builds it. `password` is `None` for `--no-password`.
async fn create_user_from_cli(
    config: &Config,
    account: NewAccount,
    password: Option<String>,
) -> Result<()> {
    let state = AppState::new(config)
        .await
        .context("failed to initialize application state")?;

    let mut problems = routes::admin_user::new_account_problems(
        &state,
        None,
        &account.username,
        &account.mail,
        &account.display_name,
        password.as_deref(),
    )
    .await;
    let mut roles = Vec::new();
    for name in &account.roles {
        match models::Role::find_by_machine_name(state.db(), name).await? {
            Some(role) => roles.push(role),
            None => problems.push(form::ValidationError::form(format!(
                "Role '{name}' not found."
            ))),
        }
    }
    if !problems.is_empty() {
        let lines: Vec<String> = problems.iter().map(|p| p.message.clone()).collect();
        anyhow::bail!("{}", lines.join("\n"));
    }

    let input = models::CreateUser {
        name: account.username.clone(),
        password: password.unwrap_or_default(),
        mail: account.mail.clone(),
        display_name: account.display_name.clone(),
    };
    let nobody = tap::UserContext::anonymous();
    let user = if account.blocked {
        state
            .users()
            .create_with_status(input, 0, &nobody, "cli")
            .await?
    } else {
        state.users().create(input, &nobody, "cli").await?
    };
    // The account is committed before its roles, one grant at a time, as on
    // the form. A grant that fails (a role deleted since it was looked up, a
    // database error) cannot be undone by running the command again, which
    // would now refuse the taken name; so every grant is still tried, and the
    // failure names what is missing and the commands that add it.
    let mut missing = Vec::new();
    for role in &roles {
        if let Err(e) = state.roles().assign_to_user(user.id, role.id).await {
            missing.push((role.machine_name.as_str(), e));
        }
    }
    if !missing.is_empty() {
        println!(
            "{}",
            bump_from_cli(config, &[CacheKind::Users, CacheKind::Permissions]).await
        );
        let mut message = format!(
            "User '{}' ({}) was created, but {} of its roles could not be granted:",
            user.name,
            user.id,
            missing.len()
        );
        for (name, e) in &missing {
            message.push_str(&format!("\n  {name}: {e:#}"));
        }
        message.push_str("\nTo finish, run:");
        for (name, _) in &missing {
            message.push_str(&format!("\n  trovato user role-add {} {name}", user.name));
        }
        anyhow::bail!(message);
    }

    let status = if account.blocked { "blocked" } else { "active" };
    println!("Created {status} user '{}' ({}).", user.name, user.id);
    if !roles.is_empty() {
        let names: Vec<&str> = roles.iter().map(|r| r.machine_name.as_str()).collect();
        println!("Roles: {}.", names.join(", "));
    }
    if user.pass.is_empty() {
        println!(
            "It has no password and cannot sign in until one is set: \
             trovato user reset-password {}",
            user.name
        );
    }
    if let Some(warning) =
        routes::admin_user::access_rule_warning(&state, &user.name, &account.mail).await
    {
        println!("Warning: {warning}");
    }
    println!(
        "{}",
        bump_from_cli(config, &[CacheKind::Users, CacheKind::Permissions]).await
    );
    Ok(())
}

/// `trovato import`: content from another site, through `import::import`
/// (`docs/design/import.md`). The records are checked as the forms check
/// them, except that with no `--as` any text format the site has is accepted
/// (`import::allowed_formats`); with `--as`, only those that user may use.
///
/// When a server is serving the site, and `--in-process` is not given, the
/// file goes to that server as an import job (`import::job`) and this process
/// only waits for it, so the server's plugins and templates, already loaded,
/// are not loaded a second time here. With no server, the import runs here,
/// as it always has.
async fn run_import_command(
    file: &std::path::Path,
    dry_run: bool,
    in_process: bool,
    site: Option<&str>,
    options: import::ImportOptions,
) -> Result<()> {
    let config = Config::from_env().context("failed to load configuration")?;
    let name = file.display().to_string();
    let in_process = import_runs_here(
        in_process,
        &options,
        services::operator::is_acting_as_named(),
    );

    // Read once, for both paths, only when it is stdin: a file is opened
    // again by whichever path runs.
    let mut stdin_data = None;
    if !in_process {
        let pool = db::create_pool(&config).await?;
        let tenant = site_tenant(&pool, site).await?;
        match import_through_server(
            &config,
            &pool,
            file,
            &name,
            tenant,
            dry_run,
            &mut stdin_data,
        )
        .await?
        {
            Some(report) => {
                print_import_report(&name, &report);
                return refusals_are_a_failure(&report);
            }
            None => println!("No server is running for this site; importing in this process."),
        }
    }

    let state = AppState::new(&config)
        .await
        .context("failed to initialize application state")?;
    let run = async {
        if let Some(data) = &stdin_data {
            import::import_with(&state, data.as_slice(), dry_run, options).await
        } else if name == "-" {
            import::import_with(&state, std::io::stdin().lock(), dry_run, options).await
        } else {
            let opened =
                std::fs::File::open(file).with_context(|| format!("cannot open {name}"))?;
            import::import_with(&state, std::io::BufReader::new(opened), dry_run, options).await
        }
    };
    // In the same scope a server's job for the same site runs in, so the
    // database ends the same whichever path ran: a site's, or the network's
    // own site (every model write and delete scoped to it).
    let scope = match site {
        Some(site) => tenant_scope::of_site(state.db(), site).await?,
        None => tenant_scope::Scope {
            tenant: models::tenant::DEFAULT_TENANT_ID,
            network_host: true,
        },
    };
    let report = tenant_scope::scope(scope, run).await?;
    print_import_report(&name, &report);
    refusals_are_a_failure(&report)
}

/// Whether `trovato import` runs in this process rather than as a server's
/// import job: when `--in-process` asks for it, and whenever the run needs
/// what a job does not carry. A job acts as `system` and keeps every upload
/// limit, so `--skip-upload-limits` and an `--as` user (`acting_as_named`)
/// both run here, where that user's own text format permissions are checked.
fn import_runs_here(
    in_process: bool,
    options: &import::ImportOptions,
    acting_as_named: bool,
) -> bool {
    in_process || options.skip_upload_limits || acting_as_named
}

/// The tenant `--site` names, `None` for the network's own site.
async fn site_tenant(pool: &sqlx::PgPool, site: Option<&str>) -> Result<Option<Uuid>> {
    let Some(site) = site else {
        return Ok(None);
    };
    Ok(Some(tenant_scope::of_site(pool, site).await?.tenant))
}

/// Hand the import to the running server and wait for its result: `None`
/// when no server is serving the site (or none took the job, which is then
/// withdrawn), so the caller imports in process instead.
async fn import_through_server(
    config: &Config,
    pool: &sqlx::PgPool,
    file: &std::path::Path,
    name: &str,
    tenant: Option<Uuid>,
    dry_run: bool,
    stdin_data: &mut Option<Vec<u8>>,
) -> Result<Option<import::ImportReport>> {
    use import::job;

    match job::server_present(pool).await {
        Ok(true) => {}
        Ok(false) => return Ok(None),
        Err(e) => {
            println!("Could not ask the database whether a server is running ({e:#}).");
            return Ok(None);
        }
    }

    // Stdin is read once and kept for the fallback; a file is read here and
    // dropped once stored, and opened again if the fallback runs.
    let read;
    let data: &[u8] = if name == "-" {
        let mut data = Vec::new();
        std::io::Read::read_to_end(&mut std::io::stdin().lock(), &mut data)
            .context("cannot read stdin")?;
        stdin_data.insert(data).as_slice()
    } else {
        read = std::fs::read(file).with_context(|| format!("cannot open {name}"))?;
        read.as_slice()
    };
    let storage = trovato_kernel::file::build_storage(
        &config.file_storage,
        &config.uploads_dir,
        &config.files_url,
    )?;
    let tenant = tenant.unwrap_or(models::tenant::DEFAULT_TENANT_ID);
    let id = job::enqueue(pool, storage.as_ref(), tenant, name, data, dry_run).await?;
    println!("Handed to the running server as import job {id}; waiting for it.");
    let outcome = wait_for_import_job(pool, storage.as_ref(), id).await;
    // The server removes the upload from its storage; this removes it from
    // the command's, in case the two are not the same (a misconfiguration
    // the job fails on, which must not leave a site's content behind). Only
    // once the job is over: a job still queued or running reads it yet.
    match job::remove_upload_if_over(pool, storage.as_ref(), id).await {
        Ok(true) => {}
        Ok(false) => println!(
            "Import job {id} is still in the server's hands; its file is removed when it ends."
        ),
        Err(e) => warn!(error = %format!("{e:#}"), "could not remove the import file's upload"),
    }
    outcome
}

/// Wait for import job `id` to end, printing its progress. `None` when the
/// job was withdrawn unclaimed. Ctrl-C withdraws a job no server has claimed
/// yet; a claimed one carries on in the server, and the command says so.
async fn wait_for_import_job(
    pool: &sqlx::PgPool,
    storage: &dyn trovato_kernel::file::FileStorage,
    id: Uuid,
) -> Result<Option<import::ImportReport>> {
    use import::job::{self, JobState};
    let interrupted = tokio::signal::ctrl_c();
    tokio::pin!(interrupted);

    let queued_since = std::time::Instant::now();
    // Abandoned jobs are swept by every server too; a waiting command only
    // needs to notice its own server stopping, so it sweeps now and then.
    let mut last_sweep: Option<std::time::Instant> = None;
    let mut shown_progress = 0;
    let mut last_shown = std::time::Instant::now();
    loop {
        tokio::select! {
            () = tokio::time::sleep(std::time::Duration::from_millis(500)) => {}
            _ = &mut interrupted => {
                if job::withdraw(pool, storage, id).await? {
                    anyhow::bail!("Interrupted: import job {id} was withdrawn; nothing was imported.");
                }
                anyhow::bail!(
                    "Interrupted: import job {id} is already running in the server and carries \
                     on there; it commits all of the file or none of it."
                );
            }
        }
        // A job whose server stopped is failed here as anywhere else.
        if last_sweep.is_none_or(|at| at.elapsed() >= std::time::Duration::from_secs(15)) {
            last_sweep = Some(std::time::Instant::now());
            if let Err(e) = job::fail_orphans(pool, storage).await {
                warn!(error = %format!("{e:#}"), "could not check for abandoned import jobs");
            }
        }
        let Some(current) = job::load(pool, id).await? else {
            anyhow::bail!("import job {id} disappeared");
        };
        match current.state {
            JobState::Queued => {
                // No server took it, and none is there to: take it back.
                if queued_since.elapsed() > std::time::Duration::from_secs(30)
                    && !job::server_present(pool).await.unwrap_or(false)
                    && job::withdraw(pool, storage, id).await?
                {
                    println!("No server took import job {id}; withdrawn.");
                    return Ok(None);
                }
            }
            JobState::Running => {
                if current.progress != shown_progress
                    && last_shown.elapsed() >= std::time::Duration::from_secs(5)
                {
                    println!("  ... line {}", current.progress);
                    shown_progress = current.progress;
                    last_shown = std::time::Instant::now();
                }
            }
            JobState::Succeeded if current.finished => {
                return current
                    .report
                    .map(Some)
                    .ok_or_else(|| anyhow::anyhow!("import job {id} succeeded with no report"));
            }
            JobState::Succeeded => {}
            JobState::Failed => {
                let message = current
                    .error
                    .unwrap_or_else(|| "the import failed".to_string());
                return Err(match current.error_line {
                    Some(line) => import::ImportFailed {
                        line: usize::try_from(line).unwrap_or_default(),
                        message,
                    }
                    .into(),
                    None => anyhow::anyhow!("{message} (nothing was imported)"),
                });
            }
        }
    }
}

/// What `trovato import` prints for a finished import, from either path.
fn print_import_report(name: &str, report: &import::ImportReport) {
    let verb = if report.dry_run {
        "Would import"
    } else {
        "Imported"
    };
    println!("{verb} {} records from {name}:", report.records);
    for line in report.lines() {
        println!("{line}");
    }
    println!(
        "{} change(s){}.",
        report.changes(),
        if report.dry_run { ", none written" } else { "" }
    );
    if let Some(note) = &report.cache_note {
        println!("{note}");
    }
    for warning in &report.file_cleanup_warnings {
        println!("Warning: {warning}");
    }
    for warning in &report.warnings {
        println!("Warning: {warning}");
    }
    for refused in &report.refused {
        println!("Refused line {}: {}", refused.line, refused.message);
    }
}

/// The exit status of an import that refused records: the rest of the file was
/// imported, but a script must not read a partial import as a clean one.
fn refusals_are_a_failure(report: &import::ImportReport) -> Result<()> {
    if report.refused.is_empty() {
        return Ok(());
    }
    anyhow::bail!(
        "{} record(s) were refused for their size and not imported (see above)",
        report.refused.len()
    )
}

/// `trovato item`: an operator acting directly on an item, as the account the
/// command acts as (`--as`, else the `system` account), on the item's own site.
async fn run_item_command(action: ItemAction) -> Result<()> {
    let config = Config::from_env().context("failed to load configuration")?;
    let state = AppState::new(&config)
        .await
        .context("failed to initialize application state")?;
    let operator = services::operator::resolve(&state).await?;

    match action {
        ItemAction::RevisionDelete { item, revision } => {
            // Decided like the route: the account must see the item, hold
            // `delete revisions` and delete access on it, on the item's site.
            let Some(tenant) = item_site(&state, item).await? else {
                anyhow::bail!("No such revision '{revision}' of item '{item}' (or no such item).");
            };
            let outcome = tenant_scope::scope(tenant, async {
                let acting = operator.context(&state).await?;
                Ok::<_, anyhow::Error>(state.items().delete_revision(item, revision, &acting).await)
            })
            .await?;
            match outcome {
                Ok(()) => {
                    println!("Revision '{revision}' of item '{item}' deleted.");
                    settle_cli_writes(&config, &state, &[CacheKind::Items]).await;
                }
                Err(content::RevisionDeleted::NotFound) => {
                    anyhow::bail!(
                        "No such revision '{revision}' of item '{item}' (or no such item)."
                    );
                }
                Err(content::RevisionDeleted::Forbidden) => {
                    anyhow::bail!(
                        "Refused to delete revision '{revision}' of item '{item}': the account \
                         this command acts as may not (name another with --as)."
                    );
                }
                Err(content::RevisionDeleted::Current) => {
                    anyhow::bail!(
                        "Revision '{revision}' is item '{item}''s current revision and cannot be deleted."
                    );
                }
                Err(content::RevisionDeleted::Failed(e)) => {
                    return Err(e.context("failed to delete revision"));
                }
            }
        }
        ItemAction::Delete { ids } => {
            let mut failed = 0usize;
            let mut deleted = 0usize;
            for id in &ids {
                match delete_item_in_its_site(&state, *id, &operator).await {
                    Ok(true) => {
                        deleted += 1;
                        let id_text = id.to_string();
                        system_log::record_info(
                            state.db(),
                            "content",
                            "item deleted from the CLI",
                            &[("item_id", &id_text), ("source", "cli")],
                        )
                        .await;
                        println!("Item '{id}' deleted.");
                    }
                    Ok(false) => {
                        eprintln!("Item '{id}' not found.");
                        failed += 1;
                    }
                    Err(e) => {
                        eprintln!("Item '{id}' not deleted: {e:#}");
                        failed += 1;
                    }
                }
            }
            if deleted > 0 {
                // The deletes left their cache invalidations to this process:
                // the generation bumps are sent in the background and the
                // edge cache purge waits for a drain, and both would be lost
                // when the command exits. Send them now and wait for both.
                settle_cli_writes(&config, &state, &[CacheKind::Items, CacheKind::Menus]).await;
            }
            if failed > 0 {
                anyhow::bail!("{failed} of {} item(s) not deleted.", ids.len());
            }
        }
    }

    Ok(())
}

/// Delete item `id` through `ItemService::delete` inside the scope of the
/// site the item belongs to, as a request on that site's own host would: the
/// menu links and aliases the delete takes with it are then that site's
/// only, never another site's link at the same path. The operator's access is
/// decided there too: the site's own `system` account when no `--as` was
/// given, so a network account's grants never reach the site. `Ok(false)`
/// when there is no such item.
async fn delete_item_in_its_site(
    state: &AppState,
    id: Uuid,
    operator: &services::operator::Operator,
) -> Result<bool> {
    let Some(scope) = item_site(state, id).await? else {
        return Ok(false);
    };
    tenant_scope::scope(scope, async {
        let acting = operator.context(state).await?;
        state.items().delete(id, &acting).await
    })
    .await
}

/// The scope of the site item `id` belongs to, as a request on that site's
/// own host has it; `None` when there is no such item.
async fn item_site(state: &AppState, id: Uuid) -> Result<Option<tenant_scope::Scope>> {
    Ok(models::Item::find_by_id_with_tenant(state.db(), id)
        .await?
        .map(|(_, tenant)| tenant_scope::Scope {
            tenant,
            network_host: tenant == models::tenant::DEFAULT_TENANT_ID,
        }))
}

/// Run a `trovato stage` command through `StageService`. A `--as` account
/// needs `publish stages`, as the stage pages ask; without `--as` the command
/// acts with the database access whoever runs it already has, as the other
/// commands that administer the install do.
async fn run_stage_command(action: StageAction) -> Result<()> {
    let config = Config::from_env().context("failed to load configuration")?;
    let state = AppState::new(&config)
        .await
        .context("failed to initialize application state")?;
    // A publish or an undo records a purge of everything and bumps the item
    // and menu generations in the background; this process ends before a
    // server's drain would send them (B644).
    let writes = matches!(
        action,
        StageAction::Publish { .. } | StageAction::Undo { .. }
    );
    let outcome = stage_command(action, &state).await;
    if writes {
        settle_cli_writes(&config, &state, &[CacheKind::Items, CacheKind::Menus]).await;
    }
    outcome
}

/// The body of [`run_stage_command`], on its state.
async fn stage_command(action: StageAction, state: &AppState) -> Result<()> {
    use trovato_kernel::stage::review::{StaleReview, render_text, resolution_from};
    let state = state.clone();
    let resolved = services::operator::resolve(&state).await?;
    let operator = resolved.context(&state).await?;
    if resolved.is_person() && !operator.can("publish stages") {
        anyhow::bail!(
            "the account named by --as does not hold \"publish stages\", which every stage \
             command needs"
        );
    }
    let stages = state.stage();

    match action {
        StageAction::List => {
            let list = stages.list_stages().await?;
            let ids: Vec<Uuid> = list.iter().map(|s| s.id).collect();
            let with_changes = stages.stages_with_changes(&ids).await?;
            for stage in list {
                let pending = if stage.id == models::stage::LIVE_STAGE_ID {
                    "live"
                } else if with_changes.contains(&stage.id) {
                    "has changes"
                } else {
                    "no changes"
                };
                println!(
                    "{}  {}  ({}, {})",
                    stage.machine_name, stage.id, stage.label, pending
                );
            }
        }
        StageAction::Review {
            stage,
            json,
            overwrite,
            cancel_on_conflict,
        } => {
            let stage = stages.require_stage(&stage).await?;
            let resolution = resolution_from(&overwrite, cancel_on_conflict);
            let review = stages.review(stage.id, &operator, &resolution).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&review)?);
            } else {
                print!("{}", render_text(&review));
            }
        }
        StageAction::Publish {
            stage,
            fingerprint,
            overwrite,
            cancel_on_conflict,
            json,
        } => {
            let stage = stages.require_stage(&stage).await?;
            let resolution = resolution_from(&overwrite, cancel_on_conflict);
            match stages
                .publish_reviewed(stage.id, &operator, &resolution, &fingerprint)
                .await
            {
                Ok(outcome) => {
                    if json {
                        println!("{}", serde_json::to_string_pretty(&outcome)?);
                    } else if outcome.result.success {
                        println!(
                            "Published '{}': {} items published, {} deleted, {} aliases and menu links. Record {}.",
                            stage.machine_name,
                            outcome.result.items_published,
                            outcome.result.items_deleted,
                            outcome.result.dependents_published,
                            outcome
                                .publish_id
                                .map(|id| id.to_string())
                                .unwrap_or_default()
                        );
                    }
                    if !outcome.result.success {
                        anyhow::bail!(
                            "nothing was published: {}",
                            outcome.result.error_message.unwrap_or_default()
                        );
                    }
                }
                Err(e) => {
                    if let Some(stale) = e.downcast_ref::<StaleReview>() {
                        if json {
                            println!("{}", serde_json::to_string_pretty(&stale.review)?);
                        } else {
                            print!("{}", render_text(&stale.review));
                        }
                        anyhow::bail!(
                            "the stage or Live changed since that review; nothing was published. \
                             Read the review above and publish with --fingerprint {}",
                            stale.review.fingerprint
                        );
                    }
                    return Err(e);
                }
            }
        }
        StageAction::Discard { stage, entity } => {
            let stage = stages.require_stage(&stage).await?;
            let outcome = stages.discard(stage.id, &operator, &entity).await?;
            let r = &outcome.removed;
            println!(
                "Discarded '{}' from '{}': {} items, {} aliases, {} menu links, {} deletions. Live is unchanged.",
                entity,
                stage.machine_name,
                r.items.len(),
                r.aliases.len(),
                r.menu_links.len(),
                r.deletions.len()
            );
        }
        StageAction::Publishes { stage, id } => {
            // A record outlives its stage: a deleted stage is still named by
            // its UUID.
            let stage_id = match stages.find_stage(&stage).await? {
                Some(found) => found.id,
                None => Uuid::parse_str(&stage).map_err(|_| {
                    trovato_kernel::stage::review::StageRequestError::NotFound(format!(
                        "no stage '{stage}' (a deleted stage's records are read by its UUID)"
                    ))
                })?,
            };
            if let Some(id) = id {
                let record = stages
                    .publish_record(id)
                    .await?
                    .filter(|r| r.stage_id == stage_id)
                    .with_context(|| format!("no publish record {id} of this stage"))?;
                println!("{}", serde_json::to_string_pretty(&record)?);
            } else {
                for r in stages.publishes(stage_id).await? {
                    let undone = r
                        .undone_by
                        .map(|by| format!("  undone by {by}"))
                        .unwrap_or_default();
                    println!(
                        "{}  started {}  {} published, {} deleted, {} dependents, {} conflicts ({} skipped){}",
                        r.id,
                        r.started,
                        r.counts.items_published,
                        r.counts.items_deleted,
                        r.counts.dependents_published,
                        r.counts.conflicts,
                        r.counts.skipped,
                        undone
                    );
                }
            }
        }
        StageAction::Undo {
            publish_id,
            review,
            fingerprint,
            overwrite,
            json,
        } => {
            let resolution = resolution_from(&overwrite, false);
            let print_review = |review: &trovato_kernel::stage::review::StageReview| -> Result<()> {
                if json {
                    println!("{}", serde_json::to_string_pretty(review)?);
                } else {
                    print!("{}", render_text(review));
                }
                Ok(())
            };
            if review || fingerprint.is_none() {
                let (_, found) = stages
                    .undo_review(publish_id, &operator, &resolution)
                    .await?;
                if !json && let Some(record) = stages.publish_record(publish_id).await? {
                    println!(
                        "{}",
                        trovato_kernel::stage::undo::UndoCounts::of(&record.undo).sentence()
                    );
                    for gap in stages.undo_gaps(&record).await? {
                        println!("{gap}");
                    }
                }
                print_review(&found)?;
                if !review {
                    anyhow::bail!(
                        "no --fingerprint: nothing was undone. Read the review above and undo \
                         with --fingerprint {}",
                        found.fingerprint
                    );
                }
                return Ok(());
            }
            let fingerprint = fingerprint.unwrap_or_default();
            match stages
                .undo(publish_id, &operator, &resolution, &fingerprint)
                .await
            {
                Ok(outcome) => {
                    if json {
                        println!("{}", serde_json::to_string_pretty(&outcome)?);
                    } else if outcome.result.success {
                        println!(
                            "Undid publish {publish_id}: {} items published, {} deleted, {} aliases and menu links. Record {}.",
                            outcome.result.items_published,
                            outcome.result.items_deleted,
                            outcome.result.dependents_published,
                            outcome
                                .publish_id
                                .map(|id| id.to_string())
                                .unwrap_or_default()
                        );
                    }
                    if !outcome.result.success {
                        anyhow::bail!(
                            "nothing was undone: {}",
                            outcome.result.error_message.unwrap_or_default()
                        );
                    }
                }
                Err(e) => {
                    if let Some(stale) = e.downcast_ref::<StaleReview>() {
                        print_review(&stale.review)?;
                        anyhow::bail!(
                            "Live changed since that review; nothing was undone. Read the review \
                             above and undo with --fingerprint {}",
                            stale.review.fingerprint
                        );
                    }
                    return Err(e);
                }
            }
        }
        StageAction::PrunePublishes { older_than } => {
            // Only records of past publishes: no page shows them.
            let pruned = stages.prune_publishes(older_than).await?;
            println!(
                "Deleted {pruned} publish records older than {older_than} days. They can no longer be undone."
            );
        }
    }
    Ok(())
}

/// Resolve a username and a role name, or say which one was not found.
///
/// The role is found by its machine name, never its label: a label can be
/// renamed and a machine name cannot. Both lookups are by name rather than id,
/// because a name is what an operator
/// has in front of them. Naming the missing one matters: "not found" on its own
/// leaves them checking both.
async fn find_user_and_role(
    pool: &sqlx::PgPool,
    username: &str,
    role: &str,
) -> Result<(models::User, models::Role)> {
    let user = models::User::find_by_name(pool, username)
        .await?
        .context(format!("User '{username}' not found."))?;
    let role = models::Role::find_by_machine_name(pool, role)
        .await?
        .context(format!("Role '{role}' not found."))?;
    Ok((user, role))
}

/// Which plugins run is read at boot, on every server, so an imported plugin
/// status waits for a restart; everything else an import writes does not.
const CLI_PLUGIN_RESTART_NOTE: &str = "Plugin enable and disable take effect when the servers restart (all of them, if more than one).";

/// Run a `trovato queue-runner` command: the cron report's save path
/// ([`trovato_kernel::cron::save_queue_runner_config`]), and the same site log entry.
async fn run_queue_runner_command(action: QueueRunnerAction) -> Result<()> {
    let config = Config::from_env().context("failed to load configuration")?;
    let pool = db::create_pool(&config)
        .await
        .context("failed to create database pool")?;
    let mut setting = trovato_kernel::cron::load_queue_runner_config(&pool).await;
    let describe = |s: &trovato_kernel::cron::QueueRunnerConfig| {
        if s.enabled {
            format!("on, every {} seconds", s.poll_interval_secs)
        } else {
            format!(
                "off (cron drains the queue; the saved cycle is {} seconds)",
                s.poll_interval_secs
            )
        }
    };
    match action {
        QueueRunnerAction::Show => {
            println!("Resident queue runner: {}.", describe(&setting));
            return Ok(());
        }
        QueueRunnerAction::Enable { poll_interval_secs } => {
            setting.enabled = true;
            if let Some(secs) = poll_interval_secs {
                setting.poll_interval_secs = secs;
            }
        }
        QueueRunnerAction::Disable => setting.enabled = false,
    }
    trovato_kernel::cron::save_queue_runner_config(&pool, &setting).await?;
    let enabled = setting.enabled.to_string();
    let secs = setting.poll_interval_secs.to_string();
    system_log::record_info(
        &pool,
        "config",
        "queue runner setting saved",
        &[
            ("enabled", &enabled),
            ("poll_interval_secs", &secs),
            ("source", "cli"),
        ],
    )
    .await;
    println!("Resident queue runner: {}.", describe(&setting));
    if setting.enabled {
        println!(
            "A server whose runner is not already running starts it when it next starts: \
             restart those servers. Their cron keeps draining the queue until then."
        );
    } else {
        println!("Running servers stop draining within one cycle; cron drains the queue again.");
    }
    Ok(())
}

/// Run a `trovato mail` command, through the kernel's own write functions
/// (`services::mail_worker`), each change written to the site log.
async fn run_mail_command(action: MailAction) -> Result<()> {
    use trovato_kernel::services::mail_worker::{self, SiteMailLimits};
    let config = Config::from_env().context("failed to load configuration")?;
    let pool = db::create_pool(&config)
        .await
        .context("failed to create database pool")?;
    match action {
        MailAction::Limits {
            site,
            hourly,
            daily,
            transactional_hourly,
            clear,
        } => {
            let changing =
                clear || hourly.is_some() || daily.is_some() || transactional_hourly.is_some();
            let Some(site) = site else {
                if changing {
                    anyhow::bail!("name the site whose limits to change");
                }
                let sites: Vec<(String, String)> =
                    sqlx::query_as("SELECT machine_name, name FROM tenant ORDER BY machine_name")
                        .fetch_all(&pool)
                        .await
                        .context("failed to list the sites")?;
                println!("Sites, by machine name:");
                for (machine_name, name) in sites {
                    println!("  {machine_name}  ({name})");
                }
                return Ok(());
            };
            let tenant = models::tenant::Tenant::find_by_machine_name(&pool, &site)
                .await?
                .ok_or_else(|| anyhow::anyhow!("no site with machine name '{site}'"))?;
            let mut limits = mail_worker::site_mail_limits(&pool, tenant.id).await?;
            if clear {
                limits = SiteMailLimits::default();
            }
            limits.hourly = hourly.or(limits.hourly);
            limits.daily = daily.or(limits.daily);
            limits.transactional_hourly = transactional_hourly.or(limits.transactional_hourly);
            if changing {
                mail_worker::set_site_mail_limits(&pool, tenant.id, &limits).await?;
                let stored = serde_json::to_string(&limits)?;
                system_log::record_info(
                    &pool,
                    "config",
                    "site mail limits saved",
                    &[("site", &site), ("mail_limits", &stored), ("source", "cli")],
                )
                .await;
            }
            let shown = |own: Option<u32>, default: i64| match own {
                Some(0) => "no limit (this site's own)".to_string(),
                Some(n) => format!("{n} (this site's own)"),
                None if default == 0 => "no limit (network default)".to_string(),
                None => format!("{default} (network default)"),
            };
            println!(
                "Mail limits for '{site}' (network defaults as this shell's MAIL_SITE_* settings give them):"
            );
            println!(
                "  bulk per hour:          {}",
                shown(limits.hourly, config.mail.site_hourly_limit)
            );
            println!(
                "  bulk per day:           {}",
                shown(limits.daily, config.mail.site_daily_limit)
            );
            println!(
                "  transactional per hour: {}",
                shown(
                    limits.transactional_hourly,
                    config.mail.site_transactional_hourly_limit
                )
            );
        }
        MailAction::Suppress { address, detail } => {
            let done = mail_worker::suppress_address(&pool, &address, detail.as_deref()).await?;
            let address = mail_worker::suppression_address(&address)?;
            if done == mail_worker::Suppressed::Already {
                println!(
                    "{address} already gets no mail (a hard bounce or an earlier suppress); \
                     left as it was, without the note."
                );
            } else {
                system_log::record_info(
                    &pool,
                    "config",
                    "mail address suppressed",
                    &[
                        ("address", &mail_worker::masked_address(&address)),
                        ("source", "cli"),
                    ],
                )
                .await;
                if done == mail_worker::Suppressed::Widened {
                    println!(
                        "{address} was suppressed for a complaint (bulk mail only); no site \
                         will send it any mail now."
                    );
                } else {
                    println!("No site will mail {address} any more.");
                }
            }
        }
        MailAction::Suppressed { address } => {
            match mail_worker::suppression_reason(&pool, &address).await? {
                Some(reason) => println!("{address} is suppressed: {reason}."),
                None => println!("{address} is not suppressed."),
            }
        }
        MailAction::Unsuppress { address } => {
            let address = mail_worker::suppression_address(&address)?;
            match mail_worker::unsuppress_address(&pool, &address).await? {
                Some(reason) => {
                    system_log::record_info(
                        &pool,
                        "config",
                        "mail address unsuppressed",
                        &[
                            ("address", &mail_worker::masked_address(&address)),
                            ("reason", &reason),
                            ("source", "cli"),
                        ],
                    )
                    .await;
                    println!("{address} may be mailed again (it was suppressed for: {reason}).");
                }
                None => println!("{address} was not suppressed."),
            }
        }
    }
    Ok(())
}

/// Run a `trovato message` command: queue through the kernel's one send path
/// (`services::message::MessageService`), so the CLI meets the same checks and
/// caps a plugin does.
async fn run_message_command(action: MessageAction) -> Result<()> {
    use services::message::{BuiltinMessageTransport, MessageService, MessageTransport};
    let config = Config::from_env().context("failed to load configuration")?;
    let pool = db::create_pool(&config)
        .await
        .context("failed to create database pool")?;
    match action {
        MessageAction::Send { to, body } => {
            let providers = config.slots.providers(trovato_kernel::slots::MESSAGE_SEND);
            // This process only queues; the server's worker sends. A stand in
            // transport says a provider is chosen, which is all queueing asks.
            let chosen = providers
                .iter()
                .any(|p| matches!(p, trovato_kernel::slots::Provider::Plugin(_)));
            let transport = chosen.then(|| {
                std::sync::Arc::new(BuiltinMessageTransport) as std::sync::Arc<dyn MessageTransport>
            });
            let service = MessageService::new(pool.clone(), transport, config.message.clone());
            let id = service
                .queue(models::DEFAULT_TENANT_ID, &to, &body, "cli")
                .await
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            let via: Vec<String> = providers
                .iter()
                .map(trovato_kernel::slots::Provider::label)
                .collect();
            println!(
                "Queued {} for {}. A running server sends it, using the providers this \
                 command's SLOT_MESSAGE_SEND names ({}); the server must have the same setting.",
                service.message_id(id),
                to.trim(),
                via.join(", ")
            );
            // The queue only checks that a provider is named; say when a named
            // plugin is not enabled here, so the row would wait.
            let enabled = plugin::status::get_enabled_names(&pool)
                .await
                .unwrap_or_default();
            for p in providers {
                if let trovato_kernel::slots::Provider::Plugin(name) = p
                    && !enabled.contains(name)
                {
                    eprintln!(
                        "Warning: plugin {name} is not enabled, so it cannot send this message."
                    );
                }
            }
        }
    }
    Ok(())
}

async fn run_search_command(action: SearchAction) -> Result<()> {
    let config = Config::from_env().context("failed to load configuration")?;
    let pool = db::create_pool(&config)
        .await
        .context("failed to create database pool")?;
    match action {
        SearchAction::Rebuild => {
            trovato_kernel::cron::request_search_index_rebuild(&pool).await;
            println!(
                "A full search index rebuild will run at the next cron run \
                 (if the trovato_search plugin is installed)."
            );
        }
    }
    Ok(())
}

/// `trovato domain check`: report, change nothing, exit 1 when an account
/// would be locked out.
async fn run_domain_command(action: DomainAction) -> Result<()> {
    let (site_url, rp_id, related_origins) = match action {
        DomainAction::Check {
            site_url,
            rp_id,
            related_origins,
        } => (site_url, rp_id, related_origins),
        DomainAction::RewriteLinks { from, to, apply } => {
            return run_rewrite_links(&from, &to, apply).await;
        }
    };
    let config = Config::from_env().context("failed to load configuration")?;
    let current = services::webauthn::RelyingPartySettings::resolve(
        &config.site_url,
        config.webauthn_rp_id.as_deref(),
        &config.webauthn_related_origins,
    )?;
    let new = services::webauthn::RelyingPartySettings::resolve(
        &site_url,
        rp_id.as_deref(),
        &related_origins,
    )?;
    let pool = db::create_pool(&config)
        .await
        .context("failed to create database pool")?;
    let report = services::domain_check::check(&pool, &current.rp_id, &new.rp_id).await?;
    print!("{}", report.render());
    print_alias_state(&config, &site_url, &pool).await;
    if report.exit_code() != 0 {
        std::process::exit(report.exit_code());
    }
    Ok(())
}

/// `trovato references rebuild`.
async fn run_references_command(action: ReferencesAction) -> Result<()> {
    let config = Config::from_env().context("failed to load configuration")?;
    let pool = db::create_pool(&config)
        .await
        .context("failed to create database pool")?;
    match action {
        ReferencesAction::Rebuild { site } => {
            let reports =
                trovato_kernel::content::references::rebuild_sites(&pool, site.as_deref()).await?;
            for (name, report) in reports {
                println!(
                    "Rebuilt the references of {} items on '{name}': {} references.",
                    report.items, report.references
                );
            }
            repaired_from_cli(&config).await;
        }
    }
    Ok(())
}

/// After a repair from the command line (`references rebuild`, `aggregates
/// rebuild`): what it changed may show on any page of the sites it repaired,
/// whose purge it recorded in this process (B644). Tell the running servers
/// and send the purge now, as the command ends before any drain.
async fn repaired_from_cli(config: &Config) {
    if let Err(e) = clear_caches(config, &[CacheKind::Items, CacheKind::Gather]).await {
        eprintln!("Running servers were NOT told: Redis could not be reached ({e:#}).");
    }
    if let Err(e) = purge_edge_from_cli(config).await {
        eprintln!("The stored pages were NOT purged: {e:#}");
    }
}

/// `trovato aggregates rebuild`.
async fn run_aggregates_command(action: AggregatesAction) -> Result<()> {
    let config = Config::from_env().context("failed to load configuration")?;
    let pool = db::create_pool(&config)
        .await
        .context("failed to create database pool")?;
    match action {
        AggregatesAction::Rebuild { name, site } => {
            let report =
                trovato_kernel::aggregate::rebuild_site(&pool, name.as_deref(), site.as_deref())
                    .await?;
            println!("Indexed the tags of {} items.", report.items);
            for (name, keys) in &report.keys {
                println!("Recounted {keys} keys of '{name}'.");
            }
            if report.orphans > 0 {
                println!("Deleted {} counts of deleted tags.", report.orphans);
            }
            repaired_from_cli(&config).await;
        }
    }
    Ok(())
}

async fn run_locale_command(action: LocaleAction) -> Result<()> {
    let config = Config::from_env().context("failed to load configuration")?;
    match action {
        LocaleAction::Import { language, file } => {
            let text = std::fs::read_to_string(&file)
                .with_context(|| format!("failed to read {}", file.display()))?;
            let rows =
                i18n::po::parse(&text).map_err(|e| anyhow::anyhow!("{}: {e}", file.display()))?;
            let pool = db::create_pool(&config)
                .await
                .context("failed to create database pool")?;
            let locale = services::locale::LocaleService::new(
                pool,
                std::sync::Arc::new(metrics::Metrics::new()),
            );
            let count = locale
                .import_translations(&language, &rows)
                .await
                .context("failed to store the translations (is trovato_locale installed?)")?;
            println!("Imported {count} translations into '{language}'.");
            println!("{}", bump_from_cli(&config, &[CacheKind::Locale]).await);
        }
    }
    Ok(())
}

/// `trovato cache clear`.
async fn run_cache_command(action: CacheAction) -> Result<()> {
    let config = Config::from_env().context("failed to load configuration")?;
    match action {
        CacheAction::Clear { kinds } => {
            let kinds = if kinds.is_empty() {
                CacheKind::ALL.to_vec()
            } else {
                kinds
            };
            // Clearing is this command's whole job, so a Redis that cannot be
            // reached is a failure here, not the note it is after a write.
            clear_caches(&config, &kinds)
                .await
                .context("running servers were NOT told: Redis could not be reached")?;
            let names: Vec<&str> = kinds.iter().map(|k| k.as_str()).collect();
            println!("Cleared: {}.", names.join(", "));
            println!(
                "Running servers have dropped their cached copies; the next request reads the database."
            );
        }
    }
    Ok(())
}

/// Tell every running server to drop its caches of `kinds`: the one path every
/// command takes, `cache clear` included (`cache::clear_everywhere`).
///
/// A command runs in its own process, with no server cache of its own to
/// clear; the bump is how the servers hear about the write.
async fn clear_caches(config: &Config, kinds: &[CacheKind]) -> Result<()> {
    let client = redis::Client::open(config.redis_url.as_str())?;
    cache::clear_everywhere(&client, kinds).await
}

/// Send the edge cache purge a change queued in this process now: the
/// command ends before a server's drain would run, and the queue is this
/// process's own. A change to which plugins a site runs queues a purge of
/// everything, since a cached page may carry what a plugin rendered.
async fn purge_edge_from_cli(config: &Config) -> Result<()> {
    let state = AppState::new(config)
        .await
        .context("failed to initialize application state")?;
    if trovato_kernel::edge_cache::drain_now(&state).await
        == trovato_kernel::edge_cache::DrainOutcome::Failed
    {
        eprintln!(
            "A purge plugin could not take the edge cache purge; a CDN may serve pages \
             from before the change until they expire."
        );
    }
    Ok(())
}

/// [`clear_caches`] after a command's write, saying what happened in a line
/// fit for the terminal: the write has happened either way, so a Redis that
/// cannot be reached is reported rather than turned into a failure.
async fn bump_from_cli(config: &Config, kinds: &[CacheKind]) -> String {
    let said = match clear_caches(config, kinds).await {
        Ok(()) => {
            "Running servers have dropped their cached copies; the next request reads the database."
                .to_string()
        }
        Err(e) => format!(
            "Running servers were NOT told: Redis could not be reached ({e:#}). \
             They see this change when their caches expire."
        ),
    };
    // The page cache is cleared everywhere above; a CDN keeps pages only where
    // shared caches may (`EDGE_CACHE_S_MAXAGE`), and is told the same (B644).
    if config.runtime.edge_cache.s_maxage > 0 {
        trovato_kernel::edge_cache::purge_everything_in(
            trovato_kernel::edge_cache::PurgeScope::Network,
        );
        if let Err(e) = purge_edge_from_cli(config).await {
            eprintln!("The CDN was NOT told of the change: {e:#}");
        }
    }
    said
}

/// What a command that wrote through its [`AppState`] leaves to its process:
/// the generation bumps are sent in the background and the recorded purges
/// wait for a drain, and both would be lost when the command exits (B644).
/// Send them now: every running server drops its copies of `kinds` and every
/// stored page, and the page cache and every purge plugin take what the
/// command recorded.
async fn settle_cli_writes(config: &Config, state: &AppState, kinds: &[CacheKind]) {
    match clear_caches(config, kinds).await {
        Ok(()) => println!(
            "Running servers have dropped their cached copies; the next request reads the database."
        ),
        Err(e) => println!(
            "Running servers were NOT told: Redis could not be reached ({e:#}). \
             They see this change when their caches expire."
        ),
    }
    if trovato_kernel::edge_cache::drain_now(state).await
        == trovato_kernel::edge_cache::DrainOutcome::Failed
    {
        eprintln!(
            "A purge plugin could not take the edge cache purge; a CDN may serve pages \
             from before the change until they expire."
        );
    }
}

fn print_config_summary(
    verb: &str,
    dir: &std::path::Path,
    result: &config_storage::yaml::ConfigOpResult,
) {
    let (counts, warnings) = (&result.counts, &result.warnings);
    let total: usize = counts.values().sum();
    println!("{verb} {total} config entities ({})", dir.display());
    for (entity_type, count) in counts {
        println!("  {entity_type}: {count}");
    }
    // Only `--site` and `--skip-unchanged` count these, so a plain run prints as
    // it always has.
    for (label, count) in [("unchanged", result.unchanged), ("skipped", result.skipped)] {
        if count > 0 {
            println!("  {label}: {count}");
        }
    }
    for (entity_type, count) in &result.remapped {
        println!("  remapped {entity_type} ids: {count}");
    }
    // A dry run lists what it would replace in each item type it names.
    if !result.changes.is_empty() {
        println!("Changes to item types:");
        for change in &result.changes {
            println!("  {change}");
        }
    }
    if !warnings.is_empty() {
        println!("{} warning(s):", warnings.len());
        for warning in warnings {
            println!("  warning: {warning}");
        }
    }
}

fn build_cors_layer(config: &Config) -> CorsLayer {
    let methods = [
        Method::GET,
        Method::POST,
        Method::PUT,
        Method::DELETE,
        Method::OPTIONS,
    ];

    if config.cors_allowed_origins.len() == 1 && config.cors_allowed_origins[0] == "*" {
        CorsLayer::new()
            .allow_origin(tower_http::cors::Any)
            .allow_methods(methods)
            .allow_headers(tower_http::cors::Any)
    } else if config.cors_allowed_origins.is_empty() {
        // No CORS origins configured — block cross-origin requests.
        // Use a restrictive layer that allows nothing from other origins.
        CorsLayer::new().allow_methods(methods).allow_headers([
            axum::http::header::CONTENT_TYPE,
            axum::http::header::AUTHORIZATION,
        ])
    } else {
        let origins: Vec<HeaderValue> = config
            .cors_allowed_origins
            .iter()
            .filter_map(|o| match o.parse::<HeaderValue>() {
                Ok(v) => Some(v),
                Err(_) => {
                    warn!(origin = %o, "ignoring unparseable CORS origin");
                    None
                }
            })
            .collect();

        // Specific origins: enable credentials with explicit headers
        // (tower-http disallows credentials + wildcard headers).
        CorsLayer::new()
            .allow_origin(origins)
            .allow_methods(methods)
            .allow_headers([
                axum::http::header::CONTENT_TYPE,
                axum::http::header::AUTHORIZATION,
            ])
            .allow_credentials(true)
    }
}

/// How long shutdown waits for the last exported spans to be sent.
const EXPORT_FLUSH_LIMIT: std::time::Duration = std::time::Duration::from_secs(3);

fn init_tracing(to_stderr: bool) -> Result<system_log::SystemLogReceiver> {
    let filter = telemetry::log_filter(std::env::var("RUST_LOG").ok().as_deref());
    let (log_layer, log_receiver) = system_log::SystemLogLayer::new();

    // Trace export, off by default: then no layer wants a telemetry span and
    // none is ever built (`docs/tracing.md`).
    let export = telemetry::export::ExportSettings::from_env()?;
    let provider = if export.otlp {
        let exporter = telemetry::export::otlp_exporter()?;
        Some(telemetry::export::provider(&export, exporter))
    } else {
        None
    };
    let writer = if to_stderr {
        tracing_subscriber::fmt::writer::BoxMakeWriter::new(std::io::stderr)
    } else {
        tracing_subscriber::fmt::writer::BoxMakeWriter::new(std::io::stdout)
    };
    telemetry::subscriber(writer, filter, log_layer, provider).init();
    if export.otlp {
        info!(
            service = %export.service_name,
            sample_ratio = export.sample_ratio,
            "exporting traces over OTLP"
        );
    }
    Ok(log_receiver)
}

/// Name every field marked "Filterable and sortable" whose index is not
/// built yet (B207). The background reconcile started next queues the
/// missing ones; until each is built, filtering or sorting on that field
/// reads every item of its type.
async fn warn_missing_field_indexes(state: &AppState) {
    match trovato_kernel::gather::field_index::missing(state.db()).await {
        Ok(missing) => {
            for (item_type, field, index_state) in missing {
                warn!(
                    item_type,
                    field, index_state, "marked field has no ready index yet; it will be built"
                );
            }
        }
        Err(e) => warn!(error = %e, "could not check item field indexes"),
    }
}

/// `trovato drupal ...`: read a Drupal database, write Trovato files. Never
/// opens DATABASE_URL.
async fn run_drupal_command(action: DrupalAction) -> Result<()> {
    match action {
        DrupalAction::Extract {
            source,
            out,
            site_key,
        } => {
            let source = trovato_kernel::drupal::PgSource::connect(&source).await?;
            let site_key = site_key
                .filter(|k| !k.is_empty())
                .unwrap_or_else(|| trovato_kernel::drupal::Source::database_name(&source));
            let report = trovato_kernel::drupal::extract(&source, &out, &site_key).await?;
            println!("Wrote {}", out.join("config").display());
            for (kind, count) in &report.mapped {
                println!("  {kind}: {count}");
            }
            let unmapped: usize = report.unmapped.iter().map(|e| e.count).sum();
            println!(
                "{unmapped} thing(s) not mapped, {} note(s); see {}",
                report.notes.len(),
                out.join("report.md").display()
            );
            Ok(())
        }
    }
}

/// Run `trovato doc`, returning the process exit code. A failure prints one
/// line to stderr.
fn run_doc_command(action: &DocAction) -> i32 {
    match action {
        DocAction::Convert {
            file,
            images_dir,
            report,
        } => match convert_document(file, images_dir.as_deref(), *report) {
            Ok(()) => 0,
            Err(reason) => {
                eprintln!("error: {reason}");
                1
            }
        },
    }
}

/// Convert one file, write the Markdown to stdout, and the images and the
/// report where asked.
fn convert_document(
    file: &std::path::Path,
    images_dir: Option<&std::path::Path>,
    report: bool,
) -> std::result::Result<(), String> {
    use std::io::Write;
    use trovato_doc_convert::{Limits, convert, detect};

    let limits = Limits::default();
    // Read one byte past the cap, so an oversized file, a device or a file
    // that grows is refused without reading all of it.
    use std::io::Read;
    let mut bytes = Vec::new();
    std::fs::File::open(file)
        .and_then(|f| {
            f.take(limits.max_input_bytes.saturating_add(1))
                .read_to_end(&mut bytes)
        })
        .map_err(|e| format!("{}: {e}", file.display()))?;
    if bytes.len() as u64 > limits.max_input_bytes {
        return Err(trovato_doc_convert::ConvertError::TooLarge.to_string());
    }
    let name = file
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let kind =
        detect(&bytes, &name).ok_or_else(|| format!("{name}: unrecognised document type"))?;
    let out = convert(&bytes, kind, &limits).map_err(|e| e.to_string())?;
    if let Some(dir) = images_dir {
        write_images(dir, &out.images)?;
    }
    let mut stdout = std::io::stdout().lock();
    stdout
        .write_all(out.markdown.as_bytes())
        .map_err(|e| format!("stdout: {e}"))?;
    if report {
        let json = serde_json::to_string(&out.report).map_err(|e| e.to_string())?;
        eprintln!("{json}");
    }
    Ok(())
}

/// Write extracted images into `dir`, never replacing or following anything
/// already there: a name that exists (the input file, a symlink, an earlier
/// file) is an error, so the archive cannot choose what gets overwritten.
fn write_images(
    dir: &std::path::Path,
    images: &[trovato_doc_convert::ExtractedImage],
) -> std::result::Result<(), String> {
    use std::io::Write;
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    for img in images {
        let path = dir.join(&img.name);
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        f.write_all(&img.bytes)
            .map_err(|e| format!("{}: {e}", path.display()))?;
    }
    Ok(())
}
/// `trovato export`: write records in the import format.
async fn run_export_command(action: ExportAction) -> Result<()> {
    let config = Config::from_env().context("failed to load configuration")?;
    match action {
        ExportAction::Groups { output, site } => {
            let pool = db::create_pool(&config).await?;
            let scope = export_scope(&pool, site.as_deref()).await?;
            let records = tenant_scope::scope(scope, import::export_groups(&pool)).await?;
            write_export(&records, output)?;
        }
        ExportAction::Books { output, site } => {
            let pool = db::create_pool(&config).await?;
            let scope = export_scope(&pool, site.as_deref()).await?;
            let records = tenant_scope::scope(scope, import::export_books(&pool)).await?;
            write_export(&records, output)?;
        }
        ExportAction::Users { output, site } => {
            let pool = db::create_pool(&config).await?;
            let scope = export_scope(&pool, site.as_deref()).await?;
            let records = tenant_scope::scope(scope, import::export_users(&pool)).await?;
            write_export(&records, output)?;
        }
    }
    Ok(())
}

/// The scope an export runs in: the site's, or the network's own site.
async fn export_scope(pool: &sqlx::PgPool, site: Option<&str>) -> Result<tenant_scope::Scope> {
    match site {
        Some(site) => tenant_scope::of_site(pool, site).await,
        None => Ok(tenant_scope::Scope {
            tenant: models::tenant::DEFAULT_TENANT_ID,
            network_host: true,
        }),
    }
}

/// Write export records, one JSON value per line, to `output` or standard output.
fn write_export(records: &[serde_json::Value], output: Option<std::path::PathBuf>) -> Result<()> {
    use std::io::Write;
    let mut text = String::new();
    for record in records {
        text.push_str(&record.to_string());
        text.push('\n');
    }
    match output {
        Some(path) => {
            std::fs::write(&path, text)
                .with_context(|| format!("cannot write {}", path.display()))?;
            eprintln!("Wrote {} records to {}.", records.len(), path.display());
        }
        None => std::io::stdout()
            .lock()
            .write_all(text.as_bytes())
            .context("cannot write to standard output")?,
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::expect_used)] // tests assert by panicking
mod doc_cli_tests {
    use super::write_images;
    use trovato_doc_convert::ExtractedImage;

    fn img(name: &str) -> ExtractedImage {
        ExtractedImage {
            name: name.to_string(),
            mime: "image/png".to_string(),
            bytes: b"new".to_vec(),
        }
    }

    #[test]
    fn existing_files_and_symlinks_keep_their_bytes() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let input = tmp.path().join("input.docx");
        std::fs::write(&input, b"original").expect("write input");
        let err = write_images(tmp.path(), &[img("input.docx")]).expect_err("refuses");
        assert!(err.contains("input.docx"), "{err}");
        assert_eq!(std::fs::read(&input).expect("read"), b"original");

        #[cfg(unix)]
        {
            let target = tmp.path().join("target.txt");
            std::fs::write(&target, b"keep").expect("write target");
            std::os::unix::fs::symlink(&target, tmp.path().join("link.png")).expect("symlink");
            assert!(write_images(tmp.path(), &[img("link.png")]).is_err());
            assert_eq!(std::fs::read(&target).expect("read"), b"keep");
        }

        write_images(tmp.path(), &[img("fresh.png")]).expect("new name");
        assert_eq!(
            std::fs::read(tmp.path().join("fresh.png")).expect("read"),
            b"new"
        );
    }
}

#[cfg(test)]
mod generate_cli_tests {
    use clap::Parser;

    use super::Cli;

    /// `--demo` writes a fixed demo, so a size option beside it would be
    /// silently ignored: each is refused instead.
    #[test]
    fn the_demo_refuses_every_size_option() {
        let demo = [
            "trovato",
            "generate",
            "--demo",
            "themes",
            "--admin-password",
            "pw",
        ];
        assert!(Cli::try_parse_from(demo).is_ok(), "the demo alone");
        for option in [
            "--items",
            "--comments",
            "--tags",
            "--users",
            "--seed",
            "--batch",
            "--parallel",
            "--media",
            "--menu-links",
            "--tiles",
        ] {
            let err = Cli::try_parse_from(demo.into_iter().chain([option, "1"]))
                .err()
                .unwrap_or_else(|| panic!("--demo with {option} was accepted"));
            assert_eq!(
                err.kind(),
                clap::error::ErrorKind::ArgumentConflict,
                "{option}: {err}"
            );
        }
    }
}

/// `trovato domain rewrite-links`.
async fn run_rewrite_links(from: &str, to: &str, apply: bool) -> Result<()> {
    let config = Config::from_env().context("failed to load configuration")?;
    let pool = db::create_pool(&config)
        .await
        .context("failed to create database pool")?;
    let report = services::domain_rewrite::run(&pool, from, to, apply).await?;
    print!("{}", report.render());
    if apply && report.total_rows() > 0 {
        // Pages, menus, tiles and the site settings were all rendered from the
        // old text.
        println!(
            "{}",
            bump_from_cli(
                &config,
                &[
                    CacheKind::Items,
                    CacheKind::Menus,
                    CacheKind::Gather,
                    CacheKind::Redirects,
                    CacheKind::SiteConfig,
                ]
            )
            .await
        );
        purge_edge_from_cli(&config).await?;
    }
    Ok(())
}

/// The alias and link rewrite state `trovato domain check` adds to its report.
/// Read only; a failure of its own is printed, not fatal.
async fn print_alias_state(config: &Config, new_site_url: &str, pool: &sqlx::PgPool) {
    let host_of = |url: &str| {
        url::Url::parse(url)
            .ok()
            .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
    };
    let (Some(old_host), Some(new_host)) = (host_of(&config.site_url), host_of(new_site_url))
    else {
        return;
    };
    println!();
    if old_host == new_host {
        println!(
            "SITE_URL is already {new_host}. SITE_URL_ALIASES: {}.",
            if config.site_url_aliases.is_empty() {
                "none".to_string()
            } else {
                config.site_url_aliases.join(", ")
            }
        );
        // After the move the old origins are the aliases.
        let scheme = url::Url::parse(new_site_url)
            .map(|u| u.scheme().to_string())
            .unwrap_or_else(|_| "https".to_string());
        let Ok(to) = services::domain_rewrite::parse_origin(new_site_url) else {
            return;
        };
        for alias in &config.site_url_aliases {
            match services::domain_rewrite::run(pool, &format!("{scheme}://{alias}"), &to, false)
                .await
            {
                Ok(report) => print!("{}", report.render()),
                Err(e) => println!("Stored link survey for {alias} failed: {e:#}"),
            }
        }
        return;
    }
    if config.site_url_aliases.contains(&old_host) {
        println!("Old host {old_host} is in SITE_URL_ALIASES: it will redirect to the new host.");
    } else {
        println!(
            "Old host {old_host} is NOT in SITE_URL_ALIASES: after the move it would keep \
             serving a duplicate of the site. Set SITE_URL_ALIASES={old_host}."
        );
    }
    let (Ok(from), Ok(to)) = (
        services::domain_rewrite::parse_origin(&config.site_url),
        services::domain_rewrite::parse_origin(new_site_url),
    ) else {
        return;
    };
    match services::domain_rewrite::run(pool, &from, &to, false).await {
        Ok(report) => print!("{}", report.render()),
        Err(e) => println!("Stored link survey failed: {e:#}"),
    }
}

#[cfg(test)]
mod import_cli_tests {
    use super::import_runs_here;
    use trovato_kernel::import::ImportOptions;

    /// A server's import job acts as `system`, so an import with `--as`
    /// never goes to one: it runs here, checked against that user's formats.
    #[test]
    fn an_import_with_as_never_goes_to_a_server_job() {
        let plain = ImportOptions::default();
        assert!(!import_runs_here(false, &plain, false), "no flag, no --as");
        assert!(import_runs_here(false, &plain, true), "--as");
        assert!(import_runs_here(true, &plain, false), "--in-process");
        let skip = ImportOptions {
            skip_upload_limits: true,
        };
        assert!(
            import_runs_here(false, &skip, false),
            "--skip-upload-limits"
        );
    }
}
