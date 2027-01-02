//! `trovato import`: content from another site, with its ids and dates.
//!
//! A newline delimited JSON file, one record per line, written into the site
//! in one transaction, each record validated as the kernel's own forms
//! validate it. The format, the rules and the reasons are in
//! `docs/design/import.md`.
//!
//! Choosing a record's id and its dates is a migration power. It lives here
//! and nowhere else: the statements that write a caller's id and dates are
//! private to this module's children, no input struct elsewhere gained an id
//! or a date, and the only way in is the `trovato import` command, run in its
//! own process or handed to the running server as an import job ([`job`]),
//! which only the command queues: `import_job` is a table no plugin may name.
//! No route, API or plugin host function calls [`import`].

mod alias;
mod book;
mod comment;
mod export;
mod file;
mod group;
mod item;
pub mod job;
mod record;
mod tile;
mod translation;
mod user;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::BufRead;

use anyhow::{Context, Result};
use sqlx::{Postgres, Transaction};
use tracing::warn;
use uuid::Uuid;

use crate::cache::generation::CacheKind;
use crate::services::operator::Operator;
use crate::state::AppState;

pub use export::{export_books, export_groups, export_users};
pub use record::RECORD_TYPES;
use record::Record;

/// How many records of one type an import created, updated, left alone and
/// deleted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Counts {
    /// Absent before, written now.
    pub created: usize,
    /// Stored and different: changed to what the file says.
    pub updated: usize,
    /// Stored and identical: nothing written.
    pub unchanged: usize,
    /// Stored, and removed by a `delete` record. An id a `delete` named that
    /// was not stored counts as `unchanged`, not here.
    pub deleted: usize,
}

impl Counts {
    /// Records this import wrote.
    pub fn changes(&self) -> usize {
        self.created + self.updated + self.deleted
    }
}

/// What an import did, or with `dry_run`, would have done.
#[derive(Debug, Clone, Default)]
pub struct ImportReport {
    /// Whether this was `--dry-run`: everything checked, nothing kept.
    pub dry_run: bool,
    /// Records read (blank and `#` lines not counted).
    pub records: usize,
    /// Per record type, in the order of [`RECORD_TYPES`] when printed.
    pub counts: BTreeMap<&'static str, Counts>,
    /// What telling the running servers came to, when anything changed.
    pub cache_note: Option<String>,
    /// A `file` delete whose bytes could not be confirmed removed after the
    /// commit (storage returned an error, or the check for a path reclaimed
    /// since could not be answered): the uri, and why. Not a failure of the
    /// import, which has already committed by the time this is known, but
    /// still something the operator must see and act on, since nothing here
    /// retries it.
    pub file_cleanup_warnings: Vec<String>,
    /// Records refused because a file was over the upload limit that applies
    /// to its owner and type. Each is refused on its own: the rest of the file
    /// is still imported.
    pub refused: Vec<ImportRefusal>,
    /// What the operator should know of a record that was imported: a file
    /// over its limit that `skip_upload_limits` let through, or a value of a
    /// translation that was not stored.
    pub warnings: Vec<String>,
}

/// One record an import refused and went on without: the file's line and why.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ImportRefusal {
    /// The file's line number, from 1.
    pub line: usize,
    /// Why the record was refused.
    pub message: String,
}

/// What `trovato import` may be told beyond the file.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ImportOptions {
    /// Register files over the upload limit that applies to their owner and
    /// type (`--skip-upload-limits`), with a warning in the report each. The
    /// files are already in the store; the limit only guards what is written
    /// to it.
    pub skip_upload_limits: bool,
}

/// A `file` record refused (over its limit, infected, or not scannable): the one error an import goes on
/// after, because nothing was written for the record.
#[derive(Debug)]
pub(crate) struct FileRefused(pub(crate) String);

impl std::fmt::Display for FileRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for FileRefused {}

impl ImportReport {
    /// Records written, of every type.
    pub fn changes(&self) -> usize {
        self.counts.values().map(Counts::changes).sum()
    }

    /// The counts of `record_type`, zero when the file had none.
    pub fn of(&self, record_type: &str) -> Counts {
        self.counts.get(record_type).copied().unwrap_or_default()
    }

    /// The report as the command prints it: one line per record type the
    /// file held.
    pub fn lines(&self) -> Vec<String> {
        RECORD_TYPES
            .iter()
            .filter_map(|t| self.counts.get(t).map(|c| (t, c)))
            .map(|(t, c)| {
                format!(
                    "  {t}: {} created, {} updated, {} unchanged, {} deleted",
                    c.created, c.updated, c.unchanged, c.deleted
                )
            })
            .collect()
    }
}

/// An import refused: the line that failed and why. Nothing was written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportFailed {
    /// The file's line number, from 1.
    pub line: usize,
    /// What is wrong with it.
    pub message: String,
}

impl std::fmt::Display for ImportFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "line {}: {} (nothing was imported)",
            self.line, self.message
        )
    }
}

impl std::error::Error for ImportFailed {}

/// What each record is checked and written with.
pub(crate) struct Run<'a> {
    pub(crate) state: &'a AppState,
    pub(crate) tx: Transaction<'static, Postgres>,
    /// The site every row this run reads by id or writes belongs to: the
    /// tenant scope's (`tenant_scope::write_tenant`), the default tenant
    /// outside one. A record naming an id another site holds fails
    /// ([`refuse_other_site`]), so a job for one site never reads or writes
    /// another's rows.
    pub(crate) tenant: Uuid,
    /// The site's default language, for a record that names none.
    pub(crate) default_language: String,
    /// Who a moderated item's transitions are asked for: the `--as` person,
    /// or, with none, a principal holding every permission, as the rest of an
    /// import acts with the database access whoever runs it has. It gets no
    /// transition a workflow lacks.
    pub(crate) mover: crate::tap::UserContext,
    /// The moderation workflow of each type a record has named, `None` for a
    /// type that is not moderated.
    pub(crate) workflows: HashMap<String, Option<crate::content::moderation::ModerationWorkflow>>,
    /// The comment type of each content type a comment record has met.
    pub(crate) comment_types: HashMap<String, String>,
    /// The text formats a record may name ([`allowed_formats`]): every one
    /// the site has, or with `--as` those the person may use.
    pub(crate) formats: Vec<String>,
    /// Security events for the accounts this run creates or changes, written
    /// in the run's transaction just before it commits: the run's changes
    /// and their events commit together, and a run that rolls back (a later
    /// record failing, or `dry_run`) leaves no record claiming it happened.
    pub(crate) security_events: Vec<crate::audit::SecurityEvent>,
    /// `(user, role)` grants this run made, recorded as `user.roles_changed`
    /// in the same transaction, as `trovato user role-add` records one.
    pub(crate) role_grants: Vec<(Uuid, Uuid)>,
    /// `(kind, id)` an earlier line in this run created, updated or left
    /// unchanged. A later `delete` naming one of these fails: a delete and a
    /// create of the same id in one file are refused, in either order.
    touched: HashSet<(&'static str, Uuid)>,
    /// Whether `trovato_book`'s table exists, once a record has asked
    /// ([`book`]); asking also takes the outline lock.
    book_table: Option<bool>,
    /// `(kind, id)` a `delete` on an earlier line in this run removed or
    /// found already gone. A later create or change naming one of these
    /// fails, for the same reason.
    deleted: HashSet<(&'static str, Uuid)>,
    /// Items whose comments are not in the order of their dates, because this
    /// run wrote one before a comment already there: put in order before the
    /// commit ([`crate::content::comment_kind::order_thread`]).
    pub(crate) threads_to_order: std::collections::BTreeSet<Uuid>,
    /// Storage URIs a `delete` record unregistered the `file_managed` row
    /// for, removed from storage once the transaction has committed (never
    /// before: storage deletion cannot be rolled back, and a `file_managed`
    /// row restored by a rollback must still have its bytes behind it).
    pub(crate) file_bytes_to_remove: Vec<String>,
    /// Accounts a `delete` record removed, whose sessions are ended once the
    /// transaction has committed: Redis cannot join the transaction, and a
    /// rolled back import (a later line failing, or `--dry-run`) must not end
    /// a session for an account it did not, after all, delete.
    pub(crate) users_to_revoke_sessions: Vec<Uuid>,
    /// `--skip-upload-limits`: a file over its limit is registered anyway.
    pub(crate) skip_upload_limits: bool,
    /// The line being imported.
    pub(crate) line: usize,
    /// `(line, link)` of every item a `Link` field a record changed names, to be
    /// checked once every record is stored ([`item::verify_links`]).
    pub(crate) link_targets: Vec<(usize, crate::content::field_values::LinkTarget)>,
    /// Warnings the records raised, for the report.
    pub(crate) warnings: Vec<String>,
    /// What records of translations say and an import did not store, for the
    /// report.
    not_stored: translation::Notes,
    /// Group types a group record wrote or whose groups it touched: their
    /// cached grants are dropped once the transaction has committed.
    pub(crate) group_types: HashSet<(String, Option<Uuid>)>,
    /// Users whose memberships a group record wrote, for the same.
    pub(crate) group_users: HashSet<Uuid>,
    /// `(line, item)` of every `book_page` record this run placed: the outlines
    /// are checked as a whole once the file has been read ([`book::verify`]).
    pub(crate) book_pages: Vec<(usize, Uuid)>,
}

/// What became of one record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outcome {
    Created,
    Updated,
    Unchanged,
    /// Stored, and removed.
    Deleted,
}

/// Import the records read from `input` (named `source` in messages).
///
/// Every record is checked and written in turn inside one transaction, which
/// commits only after the last line passed; a record that fails rolls all of
/// it back and is returned as an [`ImportFailed`] inside the error. With
/// `dry_run` the transaction always rolls back. After a commit that changed
/// anything, every cache kind is bumped once, so running servers serve the
/// imported content on their next request.
pub async fn import(state: &AppState, input: impl BufRead, dry_run: bool) -> Result<ImportReport> {
    import_with(state, input, dry_run, ImportOptions::default()).await
}

/// [`import`] with `options`.
pub async fn import_with(
    state: &AppState,
    input: impl BufRead,
    dry_run: bool,
    options: ImportOptions,
) -> Result<ImportReport> {
    let operator = crate::services::operator::resolve(state).await?;
    import_as(state, input, dry_run, options, &operator).await
}

/// [`import_with`], acting as `operator` rather than whoever `--as` named:
/// with [`Operator::System`] a long text, comment or tile may name any text
/// format the site has; with [`Operator::Person`] only those the person may
/// use (`allowed_formats`).
///
/// # Errors
///
/// As [`import`], and when the person's permissions cannot be loaded.
pub async fn import_as(
    state: &AppState,
    input: impl BufRead,
    dry_run: bool,
    options: ImportOptions,
    operator: &Operator,
) -> Result<ImportReport> {
    import_from(
        state,
        Input::Read(input.lines()),
        dry_run,
        options,
        operator,
        None,
    )
    .await
}

/// The text formats an import acting as `operator` may write, in the
/// current tenant scope.
///
/// The commands that administer the install act with the database access
/// whoever runs them has (`services::operator`), so an import with no `--as`
/// accepts every format the site has ([`site_text_formats`]); a format the
/// site does not have is still refused. With `--as` it is the person's own
/// `use <format>` permissions, as a form checks them.
///
/// # Errors
///
/// Fails when the person's permissions cannot be loaded.
pub(crate) async fn allowed_formats(state: &AppState, operator: &Operator) -> Result<Vec<String>> {
    match operator {
        Operator::System => Ok(site_text_formats()),
        Operator::Person(_) => Ok(crate::content::submission::permitted_text_formats(
            &operator.context(state).await?,
        )),
    }
}

/// Refuse a comment's or a tile's `format` unless the run may write it: a
/// format the site does not have, or (with `--as`) one the person may not use.
pub(crate) fn require_format(run: &Run<'_>, format: &str) -> Result<()> {
    if run.formats.iter().any(|f| f == format) {
        return Ok(());
    }
    if site_text_formats().iter().any(|f| f == format) {
        anyhow::bail!("you may not use the {format} text format");
    }
    anyhow::bail!("text format '{format}' is not one the site has")
}

/// Every text format the site in scope has, `plain_text` first.
pub(crate) fn site_text_formats() -> Vec<String> {
    let mut formats = vec![crate::content::text_format::PLAIN_TEXT.to_string()];
    for format in crate::content::text_format::all().iter() {
        if !formats.contains(&format.format) {
            formats.push(format.format.clone());
        }
    }
    formats
}

/// The lines an import reads: a file or stdin read in this process, or a
/// job's upload streamed from the site's file storage, one line at a time
/// either way.
pub(crate) enum Input<R> {
    /// Read here, as `trovato import` in process reads its file.
    Read(std::io::Lines<R>),
    /// Streamed from storage, as a server reads a job's upload.
    Stored(tokio::io::Lines<job::StoredReader>),
}

impl<R: BufRead> Input<R> {
    async fn next_line(&mut self) -> Option<std::io::Result<String>> {
        match self {
            Self::Read(lines) => lines.next(),
            Self::Stored(lines) => lines.next_line().await.transpose(),
        }
    }
}

/// [`import`], from either kind of [`Input`], and inside a server's job when
/// `job` is given: its progress is counted there, and the job is marked
/// succeeded in the import's own transaction, so the two commit together
/// (`job::JobRun::confirm_in`).
pub(crate) async fn import_from<R: BufRead>(
    state: &AppState,
    mut input: Input<R>,
    dry_run: bool,
    options: ImportOptions,
    operator: &Operator,
    job: Option<&job::JobRun>,
) -> Result<ImportReport> {
    let default_language = crate::models::Language::get_default(state.db())
        .await?
        .map(|l| l.id)
        .unwrap_or_else(|| "en".to_string());
    let formats = allowed_formats(state, operator).await?;
    let mover = match operator {
        Operator::System => crate::tap::UserContext::administrator(Uuid::nil(), Vec::new()),
        Operator::Person(_) => operator.context(state).await?,
    };
    let mut run = Run {
        state,
        tx: state
            .db()
            .begin()
            .await
            .context("failed to start the import")?,
        default_language,
        formats,
        mover,
        workflows: HashMap::new(),
        comment_types: HashMap::new(),
        tenant: crate::tenant_scope::write_tenant(),
        security_events: Vec::new(),
        role_grants: Vec::new(),
        touched: HashSet::new(),
        deleted: HashSet::new(),
        threads_to_order: Default::default(),
        file_bytes_to_remove: Vec::new(),
        users_to_revoke_sessions: Vec::new(),
        skip_upload_limits: options.skip_upload_limits,
        warnings: Vec::new(),
        not_stored: translation::Notes::default(),
        group_types: HashSet::new(),
        group_users: HashSet::new(),
        book_pages: Vec::new(),
        line: 0,
        link_targets: Vec::new(),
        book_table: None,
    };
    let mut report = ImportReport {
        dry_run,
        ..ImportReport::default()
    };

    // Items and translations created or changed: their references are written
    // again at the end, once every item the import stores exists.
    let mut written_items = Vec::new();
    let mut written_translations = Vec::new();
    let mut number = 0;
    while let Some(line) = input.next_line().await {
        number += 1;
        let fail = |message: String| ImportFailed {
            line: number,
            message,
        };
        let line = line.map_err(|e| fail(format!("could not be read: {e}")))?;
        let text = line.trim();
        if text.is_empty() || text.starts_with('#') {
            continue;
        }
        let record: Record = serde_json::from_str(text).map_err(|e| fail(e.to_string()))?;
        let bucket = record.bucket().map_err(|e| fail(e.to_string()))?;
        let key = (bucket, record.id());
        let mut newly_touched = false;
        let is_delete = matches!(record, Record::Delete(_));
        if let Record::Delete(_) = &record {
            if run.touched.contains(&key) {
                return Err(fail(format!(
                    "{bucket} {} was created or changed earlier in this import, and cannot \
                     also be deleted",
                    key.1
                ))
                .into());
            }
            run.deleted.insert(key);
        } else {
            if run.deleted.contains(&key) {
                return Err(fail(format!(
                    "{bucket} {} was deleted earlier in this import, and cannot also be \
                     created or changed",
                    key.1
                ))
                .into());
            }
            newly_touched = run.touched.insert(key);
        }
        run.line = number;
        let outcome = match apply(&mut run, record).await {
            Ok(outcome) => outcome,
            // A refused file wrote nothing: report it, keep going.
            Err(e) if e.downcast_ref::<FileRefused>().is_some() => {
                // Nothing was written, so a later delete of it is still allowed.
                if newly_touched {
                    run.touched.remove(&key);
                }
                report.refused.push(ImportRefusal {
                    line: number,
                    message: format!("{e:#}"),
                });
                continue;
            }
            Err(e) => return Err(fail(format!("{e:#}")).into()),
        };
        report.records += 1;
        if let Some(job) = job {
            job.progress(number);
        }
        if bucket == "item" && matches!(outcome, Outcome::Created | Outcome::Updated) {
            written_items.push(key.1);
        }
        if bucket == "translation" && matches!(outcome, Outcome::Created | Outcome::Updated) {
            written_translations.push(key.1);
        }
        if bucket == "book_page" && !is_delete {
            run.book_pages.push((number, key.1));
        }
        let counts = report.counts.entry(bucket).or_default();
        match outcome {
            Outcome::Created => counts.created += 1,
            Outcome::Updated => counts.updated += 1,
            Outcome::Unchanged => counts.unchanged += 1,
            Outcome::Deleted => counts.deleted += 1,
        }
    }

    // A page's parent may be written after it, so the outlines are checked
    // with every record stored.
    let outlines = std::mem::take(&mut run.book_pages);
    book::verify(&mut run, &outlines).await?;

    item::verify_links(&mut run).await?;
    // A record may name an item a later line creates: with all of them
    // stored, the items' references are written again: every item's before any
    // translation's, the order in which they are locked (`stage::hosted`).
    let batch = crate::content::references::REBUILD_BATCH_SIZE;
    let written = [&written_items, &written_translations];
    for chunk in written.into_iter().flat_map(|ids| ids.chunks(batch)) {
        crate::content::references::rewrite(&mut run.tx, chunk, true)
            .await
            .context("failed to write the imported items' references")?;
    }
    // Redirects are stored on every site (BG15w) but served only where the
    // redirects plugin is enabled: say so once, for the whole run.
    let redirects = report.of("redirect");
    if let Some(warning) = alias::unserved_redirects_warning(
        redirects.created + redirects.updated + redirects.unchanged,
        state.is_plugin_enabled(crate::plugin::names::REDIRECTS),
        dry_run,
    ) {
        run.warnings.push(warning);
    }
    report.warnings = std::mem::take(&mut run.warnings);
    report
        .warnings
        .extend(std::mem::take(&mut run.not_stored).into_warnings());
    if dry_run || report.changes() == 0 {
        run.tx
            .rollback()
            .await
            .context("failed to end the import")?;
        return Ok(report);
    }
    for host in std::mem::take(&mut run.threads_to_order) {
        crate::content::comment_kind::order_thread(&mut run.tx, host).await?;
    }
    // The run's security events go in its own transaction: an import whose
    // events cannot be written does not happen.
    state
        .audit_trail()
        .security_all_in(&mut run.tx, std::mem::take(&mut run.security_events))
        .await
        .context("failed to record the import's security events")?;
    let mut grants = Vec::new();
    for (user_id, role_id) in std::mem::take(&mut run.role_grants) {
        let name = crate::services::role::membership_event_in(
            state.audit_trail(),
            &mut run.tx,
            user_id,
            role_id,
            "added",
        )
        .await
        .context("failed to record an imported role grant")?;
        grants.push((user_id, role_id, name));
    }
    // A server's job is marked succeeded in this same transaction: if it is
    // no longer this server's to finish (seen as orphaned, and failed, while
    // this run was stalled), nothing commits.
    if let Some(job) = job {
        job.confirm_in(&mut run.tx, &report).await?;
    }
    run.tx
        .commit()
        .await
        .context("failed to commit the import")?;

    // This server's copy of the group types, and every cached grant computed
    // from what the run changed. Other servers drop theirs on the cache bump
    // below (`CacheKind::GroupTypes`).
    if !run.group_types.is_empty() {
        let rules = state.items().group_rules();
        if let Err(e) = rules.reload().await {
            warn!(error = %format!("{e:#}"), "import: failed to reload the group types");
            rules.clear();
        }
        for (name, owner) in &run.group_types {
            rules.forget_type(name, *owner).await;
        }
        for user in &run.group_users {
            rules.forget_user(*user).await;
        }
    }

    // The `file_managed` rows are gone now, committed; remove the bytes
    // behind them, unless some other row has since claimed the same storage
    // path (a later `file` record in this same file, registering new bytes
    // at a path a `delete` just freed). Neither a failed check nor a failed
    // storage delete is turned into a failure of the import: the row is
    // already gone, and there is nothing left to roll back to. But a check
    // that could not be answered skips the delete rather than risking it:
    // unknown is treated as claimed, the direction that cannot expose bytes.
    for uri in std::mem::take(&mut run.file_bytes_to_remove) {
        // The derivatives of the deleted file's bytes go whether or not
        // another row has claimed its path: none of them shows what is (or
        // will be) stored there.
        state.files().remove_derivatives(&uri).await;
        let claimed: Result<Option<i32>, _> =
            sqlx::query_scalar("SELECT 1 FROM file_managed WHERE uri = $1")
                .bind(&uri)
                .fetch_optional(state.db())
                .await;
        match claimed {
            Ok(Some(_)) => continue,
            Ok(None) => {
                if let Err(e) = state.files().storage().delete(&uri).await {
                    warn!(
                        uri = %uri, error = %format!("{e:#}"),
                        "import: failed to delete a file's bytes after its delete record committed"
                    );
                    report.file_cleanup_warnings.push(format!(
                        "{uri}: its bytes could not be deleted after the delete record \
                         committed ({e:#})"
                    ));
                }
            }
            Err(e) => {
                warn!(
                    uri = %uri, error = %format!("{e:#}"),
                    "import: could not check whether another file claimed this path; its bytes \
                     were left in place rather than risk deleting a path now in use"
                );
                report.file_cleanup_warnings.push(format!(
                    "{uri}: could not check whether another file had claimed this path; its \
                     bytes were left in place rather than risk deleting a path now in use ({e:#})"
                ));
            }
        }
    }

    // Ending a deleted account's sessions is not transactional either
    // (Redis), so it waits for the same reason the file bytes above do: a
    // commit that already happened is the only thing that makes an account's
    // deletion real.
    for user_id in std::mem::take(&mut run.users_to_revoke_sessions) {
        if let Err(e) = state
            .session_registry()
            .revoke_all_except(user_id, None)
            .await
        {
            warn!(
                user_id = %user_id, error = %format!("{e:#}"),
                "import: failed to end a deleted account's sessions"
            );
        }
    }

    for (user_id, role_id, name) in grants {
        crate::services::role::record_membership(
            state.audit_trail(),
            user_id,
            role_id,
            &name,
            "added",
        )
        .await;
    }

    let summary: BTreeMap<&str, serde_json::Value> = report
        .counts
        .iter()
        .map(|(t, c)| {
            (
                *t,
                serde_json::json!({
                    "created": c.created, "updated": c.updated, "unchanged": c.unchanged,
                    "deleted": c.deleted
                }),
            )
        })
        .collect();
    state
        .audit_trail()
        .record(
            "import",
            "import",
            Uuid::now_v7(),
            None,
            serde_json::json!({ "counts": summary }),
        )
        .await;

    // A page an edge cache holds may show an item as it was (its type
    // included); the import does not say which, so drop them all.
    crate::edge_cache::purge_everything();

    // The write has happened either way: a Redis that cannot be reached is
    // reported, not turned into a failure.
    report.cache_note = Some(
        match crate::cache::clear_everywhere(state.redis(), &CacheKind::ALL).await {
            Ok(()) => "Running servers have dropped their cached copies; \
                       the next request reads the database."
                .to_string(),
            Err(e) => format!(
                "Running servers were NOT told: Redis could not be reached ({e:#}). \
                 They see this import when their caches expire, or after \
                 `trovato cache clear`."
            ),
        },
    );
    Ok(report)
}

/// Check and write one record.
async fn apply(run: &mut Run<'_>, record: Record) -> Result<Outcome> {
    match record {
        Record::Item(r) => item::import_item(run, r).await,
        Record::Revision(r) => item::import_revision(run, r).await,
        Record::Translation(r) => translation::import_translation(run, r).await,
        Record::Comment(r) => comment::import_comment(run, r).await,
        Record::Alias(r) => alias::import_alias(run, r).await,
        Record::Redirect(r) => alias::import_redirect(run, r).await,
        Record::User(r) => user::import_user(run, r).await,
        Record::Tile(r) => tile::import_tile(run, r).await,
        Record::File(r) => file::import_file(run, r).await,
        Record::GroupType(r) => group::import_group_type(run, r).await,
        Record::Membership(r) => group::import_membership(run, r).await,
        Record::Invitation(r) => group::import_invitation(run, r).await,
        Record::Relationship(r) => group::import_relationship(run, r).await,
        Record::BookPage(r) => book::import_book_page(run, r).await,
        Record::Delete(r) => match record::delete_kind(&r.kind)? {
            "item" => item::delete_item(run, r.id).await,
            "translation" => translation::delete_translation(run, r.id).await,
            "comment" => comment::delete_comment(run, r.id).await,
            "alias" => alias::delete_alias(run, r.id).await,
            "tile" => tile::delete_tile(run, r.id).await,
            "file" => file::delete_file(run, r.id).await,
            "user" => user::delete_user(run, r.id).await,
            "book_page" => book::delete_book_page(run, r.id).await,
            other => unreachable!("record::delete_kind only returns a known kind: {other}"),
        },
    }
}

/// Refuse a nil id: the record's id is its identity, and nil is nobody's.
pub(crate) fn require_id(id: Uuid, what: &str) -> Result<()> {
    if id.is_nil() {
        anyhow::bail!("{what} must not be the nil UUID");
    }
    Ok(())
}

/// Refuse a flag outside 0 and 1.
pub(crate) fn require_flag(value: i16, what: &str) -> Result<()> {
    if !(0..=1).contains(&value) {
        anyhow::bail!("{what} must be 0 or 1, not {value}");
    }
    Ok(())
}

/// Refuse a `changed` before `created`.
pub(crate) fn require_order(created: i64, changed: i64) -> Result<()> {
    if changed < created {
        anyhow::bail!("changed ({changed}) is before created ({created})");
    }
    Ok(())
}

/// The author or owner `id` a record names, as an account of this site.
///
/// The nil id is read as the site's `deleted user` account, as the upgrade
/// migration reads it: an export from an install before accounts were explicit
/// wrote it for content whose author was gone (or that configuration import
/// wrote). Another site's service account is this site's account of the same
/// kind: service accounts are per site and are not exported, so content moved
/// between sites keeps what it was (kept, or written by background work). No
/// row is written with the nil id.
pub(crate) async fn author_of(run: &mut Run<'_>, id: Uuid) -> Result<Uuid> {
    use crate::models::user::{ServiceKind, User};
    let kind = if id.is_nil() {
        Some(ServiceKind::Deleted)
    } else {
        let other: Option<String> = sqlx::query_scalar(
            "SELECT service_kind FROM users WHERE id = $1 AND tenant_id <> $2 \
             AND service_kind IN ('system', 'deleted')",
        )
        .bind(id)
        .bind(run.tenant)
        .fetch_optional(&mut *run.tx)
        .await
        .context("failed to look up an author")?;
        match other.as_deref() {
            Some("system") => Some(ServiceKind::System),
            Some(_) => Some(ServiceKind::Deleted),
            None => None,
        }
    };
    match kind {
        Some(kind) => User::service_account_id(&mut run.tx, run.tenant, kind).await,
        None => Ok(id),
    }
}

/// Refuse a user id that is neither stored nor on an earlier line.
pub(crate) async fn require_user(run: &mut Run<'_>, id: Uuid, what: &str) -> Result<()> {
    // The nil id names no account: an item, revision or file record's is read
    // as the site's `deleted user` first ([`author_of`]), and an anonymous
    // comment keeps it as its author marker (`comment::import_comment`).
    if id.is_nil() {
        anyhow::bail!(
            "{what} is the nil UUID, which names no account: name a real one (the site's \
             `deleted user` account for content whose author is gone)"
        );
    }
    let found: Option<i32> =
        sqlx::query_scalar("SELECT 1 FROM users WHERE id = $1 AND tenant_id = $2 FOR KEY SHARE")
            .bind(id)
            .bind(run.tenant)
            .fetch_optional(&mut *run.tx)
            .await
            .context("failed to look up a user")?;
    if found.is_none() {
        anyhow::bail!("{what} {id} is not a user (stored, or on an earlier line)");
    }
    Ok(())
}

/// A per site table whose rows a record names by id.
#[derive(Debug, Clone, Copy)]
pub(crate) enum SiteTable {
    Item,
    Revision,
    Comment,
    Tile,
    File,
    Alias,
}

/// Refuse `id` when another site holds it in `table`: a record names only
/// its own site's rows. Called where the run's own, tenant filtered lookup
/// found nothing, so an id stored nowhere passes, and the insert that follows
/// is the run's to make.
pub(crate) async fn refuse_other_site(run: &mut Run<'_>, table: SiteTable, id: Uuid) -> Result<()> {
    let (sql, what) = match table {
        SiteTable::Item => ("SELECT tenant_id FROM item WHERE id = $1", "item"),
        SiteTable::Revision => (
            "SELECT tenant_id FROM item_revision WHERE id = $1",
            "revision",
        ),
        SiteTable::Comment => (
            "SELECT tenant_id FROM item WHERE id = $1 AND kind = 1",
            "comment",
        ),
        SiteTable::Tile => ("SELECT tenant_id FROM tile_placement WHERE id = $1", "tile"),
        SiteTable::File => ("SELECT tenant_id FROM file_managed WHERE id = $1", "file"),
        SiteTable::Alias => ("SELECT tenant_id FROM url_alias WHERE id = $1", "alias"),
    };
    let holder: Option<Uuid> = sqlx::query_scalar(sql)
        .bind(id)
        .fetch_optional(&mut *run.tx)
        .await
        .with_context(|| format!("failed to look up the {what}"))?;
    if holder.is_some_and(|holder| holder != run.tenant) {
        anyhow::bail!("{what} {id} belongs to another site, and an import writes only its own");
    }
    Ok(())
}

/// Refuse a language the site does not have.
pub(crate) async fn require_language(run: &mut Run<'_>, language: &str) -> Result<()> {
    let found: Option<i32> = sqlx::query_scalar("SELECT 1 FROM language WHERE id = $1")
        .bind(language)
        .fetch_optional(&mut *run.tx)
        .await
        .context("failed to look up a language")?;
    if found.is_none() {
        anyhow::bail!("language '{language}' is not one of the site's languages");
    }
    Ok(())
}
