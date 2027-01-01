//! Files already copied into the file store, registered as `file_managed`
//! rows with the id, owner and date the record gives.
//!
//! A migrated site's files arrive in the store before the importer ever runs:
//! a port copies them in (a directory, `UPLOADS_DIR`, or an S3 compatible
//! bucket, whatever `FILE_STORAGE` names), then writes a `file` record
//! naming where each one landed. The importer never writes, moves or rewrites
//! a byte of them: it reads the file at `path` through the site's own
//! [`FileStorage`](crate::file::FileStorage) to check it the way an upload is
//! checked ([`FileService::validate_file`]) and to measure its own size, then
//! writes one `file_managed` row whose `uri` is that same path. An item's File
//! field or embedded `local://`/`/files/` reference finds it exactly as it
//! would find an upload, because a save looks the file up by `file_managed`
//! id, uri or public path (`media::adopt_files`) and gives it its media item
//! then.
//!
//! On a `host` mode install a site's `path` is under the site's prefix
//! (hosted tenancy S16): the port copies the file to `{site}/{path}`, the row's
//! `uri` is `local://{site}/{path}`, and its `public_path` is `/files/{path}`,
//! the address the imported content names. The network's own files and a
//! single site's keep `path` as the storage key.

use std::path::{Component, Path};

use anyhow::{Context, Result};
use uuid::Uuid;

use super::record::FileRecord;
use super::{Outcome, Run, SiteTable, author_of, refuse_other_site, require_id, require_user};
use crate::file::{FileService, FileStatus, UploadRejected, is_not_found};

/// A stored file, as a record would describe it, with the storage URI import
/// does not let a record change.
#[derive(Debug, PartialEq, sqlx::FromRow)]
struct StoredFile {
    uri: String,
    /// The address it is served at when that is not its storage key: the
    /// record's own path on a site with a prefix.
    public_path: Option<String>,
    owner_id: Uuid,
    filename: String,
    filemime: String,
    filesize: i64,
    status: i16,
    created: i64,
}

/// Refuse a `path` that is not a relative path with no `..` component: the
/// same shape `config_storage::yaml::read_file_bytes` requires of a config
/// set's files, checked here against a `file` record's path instead.
fn reject_unsafe_shape(path: &str) -> Result<()> {
    let rel_path = Path::new(path);
    if rel_path.is_absolute()
        || !rel_path
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
    {
        anyhow::bail!("must be a relative path inside the files directory, with no '..'");
    }
    Ok(())
}

/// Confirm `rel` names a regular file inside `root`, once any symlink on its
/// path is followed. Local storage only: an object store has no directory for
/// a symlink to escape, so [`FileStorage::read`](crate::file::FileStorage::read)
/// is this import's one check there; on a directory, that same read does not
/// resolve symlinks itself, so containment is checked here first.
async fn check_local_containment(root: &Path, rel: &str) -> Result<()> {
    let root_real = tokio::fs::canonicalize(root)
        .await
        .with_context(|| format!("failed to resolve the files directory {}", root.display()))?;
    let resolved = tokio::fs::canonicalize(root_real.join(rel))
        .await
        .context("not found in the files directory")?;
    if !resolved.starts_with(&root_real) {
        anyhow::bail!("leads outside the files directory");
    }
    let metadata = tokio::fs::metadata(&resolved)
        .await
        .with_context(|| format!("failed to read '{rel}'"))?;
    if !metadata.is_file() {
        anyhow::bail!("'{rel}' is not a file");
    }
    Ok(())
}

/// Import one `file` record: a file already in the store, registered under
/// the id, owner and date the record gives. Never copies, moves or rewrites
/// the file.
pub(crate) async fn import_file(run: &mut Run<'_>, mut r: FileRecord) -> Result<Outcome> {
    require_id(r.id, "id")?;
    r.owner_id = author_of(run, r.owner_id).await?;
    require_user(run, r.owner_id, "owner_id").await?;
    let filename = r.filename.trim();
    if filename.is_empty() {
        anyhow::bail!("filename is required");
    }
    let path = r.path.trim();
    if path.is_empty() {
        anyhow::bail!("path is required");
    }
    reject_unsafe_shape(path).with_context(|| format!("'{path}'"))?;

    // On a `host` mode install a site's file is stored under the site's
    // prefix, where the port copied it, and served at the record's own path
    // (hosted tenancy S16). The network and a single site keep the record's
    // path as the storage key.
    let prefix =
        crate::file::prefix::site_prefix(run.state.runtime().tenant_resolution, run.tenant);
    if prefix.is_some()
        && path.split('/').next().is_some_and(|first| {
            first.eq_ignore_ascii_case("styles")
                || first.eq_ignore_ascii_case(crate::file::site_static::OBJECT_DIR)
        })
    {
        anyhow::bail!(
            "'{path}': a site's styles/ and {}/ directories are the kernel's own",
            crate::file::site_static::OBJECT_DIR
        );
    }
    // A site's file is served at its record's path, so the path is one the
    // `/files/` route answers.
    if prefix.is_some()
        && !crate::file::prefix::is_public_path(&crate::file::prefix::public_path_of(path))
    {
        anyhow::bail!("'{path}' is not a path /files/ serves");
    }
    // A site's path is relative to its own prefix, so one that starts with a
    // site's prefix names another site's tree (or this site's, spelled
    // twice): refused before anything is read.
    if let Some(own) = &prefix
        && let Some(named) = crate::file::prefix::prefix_of(path)
    {
        if named == own.as_str() {
            anyhow::bail!(
                "'{path}' names this site's own prefix: a site's file path is relative to it"
            );
        }
        anyhow::bail!("'{path}' belongs to another site");
    }
    let key = match &prefix {
        Some(prefix) => format!("{prefix}/{path}"),
        None => path.to_string(),
    };
    let mut uri = crate::file::address::uri_of(&key);
    let mut public_path = prefix
        .is_some()
        .then(|| crate::file::prefix::public_path_of(path));
    let mut key = key;

    // The rows first, the bytes after: a path or an id another site holds is
    // refused before this import reads a byte of it.
    let stored: Option<StoredFile> = sqlx::query_as(
        "SELECT uri, public_path, owner_id, filename, filemime, filesize, status, created FROM file_managed \
         WHERE id = $1 AND tenant_id = $2 FOR UPDATE",
    )
    .bind(r.id)
    .bind(run.tenant)
    .fetch_optional(&mut *run.tx)
    .await
    .context("failed to look up the file")?;
    if stored.is_none() {
        refuse_other_site(run, SiteTable::File, r.id).await?;
    }
    let legacy_uri = crate::file::address::uri_of(path);
    if let Some(stored) = &stored
        && stored.uri != uri
    {
        // A site's file imported before its files had a prefix stays where it
        // is, served at its key, until `trovato files relocate` moves it
        // (hosted tenancy S17).
        if prefix.is_some() && stored.uri == legacy_uri {
            uri = legacy_uri.clone();
            key = path.to_string();
            public_path = stored.public_path.clone();
        } else {
            anyhow::bail!(
                "file {} is stored at '{}', not '{uri}': a file's path cannot be changed by import",
                r.id,
                stored.uri
            );
        }
    }

    // The storage URI is unique: another id cannot already hold this path.
    let holder: Option<(Uuid, Uuid)> =
        sqlx::query_as("SELECT id, tenant_id FROM file_managed WHERE uri = $1 AND id <> $2")
            .bind(&uri)
            .bind(r.id)
            .fetch_optional(&mut *run.tx)
            .await
            .context("failed to look up the path")?;
    match holder {
        Some((_, tenant)) if tenant != run.tenant => {
            anyhow::bail!("'{path}' belongs to another site");
        }
        Some((holder, _)) => anyhow::bail!("'{path}' is already file {holder}"),
        None => {}
    }
    // One file per address on a site: no other of its files is served at the
    // record's path, by public path or by a storage key placed before S16.
    if let Some(address) = &public_path {
        let other: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM file_managed WHERE tenant_id = $1 AND id <> $2 \
             AND (public_path = $3 OR uri = $4) LIMIT 1",
        )
        .bind(run.tenant)
        .bind(r.id)
        .bind(address)
        .bind(&legacy_uri)
        .fetch_optional(&mut *run.tx)
        .await
        .context("failed to look up the address")?;
        if let Some(other) = other {
            anyhow::bail!("'{address}' is already the address of file {other}");
        }
    }

    let pending: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM pending_file_erasure WHERE lower(uri)=lower($1))",
    )
    .bind(&uri)
    .fetch_one(&mut *run.tx)
    .await?;
    anyhow::ensure!(!pending, "file is pending storage erasure");

    let storage = run.state.files().storage();
    if let Some(root) = storage.local_dir() {
        check_local_containment(root, &key)
            .await
            .with_context(|| format!("'{key}'"))?;
    }
    // The limit this record's owner and type would have met as an upload, read in
    // the run's transaction so an owner or role the same file creates counts.
    let limit = run
        .state
        .files()
        .upload_limit_in(&mut run.tx, r.owner_id, &r.mime_type)
        .await?;
    // Open the object for its size and read it only when the limit allows it,
    // so a refusal costs no more than the size lookup, whatever the file's size.
    let opened = storage.read_stream(&uri, None).await.map_err(|e| {
        if is_not_found(&e) {
            anyhow::anyhow!("'{key}' not found in the file store")
        } else {
            e.context(format!("failed to read '{path}'"))
        }
    })?;
    if opened.total > limit {
        let size = opened.total;
        if run.skip_upload_limits {
            run.warnings.push(format!(
                "'{path}' is {size} bytes, over the limit of {} for its owner and type; \
                 registered anyway because of --skip-upload-limits",
                crate::file::format_size(limit)
            ));
        } else {
            return Err(super::FileRefused(format!(
                "'{path}' is too large: {size} bytes (max {}); \
                 raise the limit on /admin/config/media, or import with --skip-upload-limits",
                crate::file::format_size(limit)
            ))
            .into());
        }
    }
    let data = {
        use tokio_stream::StreamExt;
        let mut stream = opened.stream;
        let mut data = Vec::new();
        while let Some(chunk) = stream.next().await {
            data.extend_from_slice(&chunk.with_context(|| format!("failed to read '{path}'"))?);
        }
        data
    };
    FileService::validate_file(filename, &r.mime_type, &data)
        .with_context(|| format!("'{path}' is not a valid {}", r.mime_type))?;

    let wanted = StoredFile {
        uri: uri.clone(),
        public_path: public_path.clone(),
        owner_id: r.owner_id,
        filename: filename.to_string(),
        filemime: r.mime_type.clone(),
        filesize: data.len() as i64,
        status: FileStatus::Permanent as i16,
        created: r.created,
    };
    if stored.as_ref() == Some(&wanted) {
        return Ok(Outcome::Unchanged);
    }

    // The one scan, before the row is written or changed: the file store already
    // holds the bytes, but nothing in the site can reach them until this row
    // exists. The audit actor is nil: the record's owner may be created in this
    // still open transaction (a separate connection cannot see it), and owning a
    // file is not running the import. An infected file is refused like an over limit one: nothing was
    // written for the record, so the import goes on with the rest.
    let scanned = match run
        .state
        .files()
        .scan(Uuid::nil(), filename, &r.mime_type, &data)
        .await
    {
        Ok(scanned) => scanned,
        Err(e) if e.downcast_ref::<UploadRejected>().is_some() => {
            return Err(super::FileRefused(format!("'{path}': {e}")).into());
        }
        Err(e) => return Err(e),
    };

    // An image's upright size, from the bytes already read, for the `width`
    // and `height` its pictures are drawn with (B478h).
    let (width, height): (Option<i32>, Option<i32>) = wanted
        .filemime
        .starts_with("image/")
        .then(|| crate::services::image_style::upright_dimensions(&data))
        .flatten()
        .and_then(|(w, h)| Some((i32::try_from(w).ok()?, i32::try_from(h).ok()?)))
        .unzip();

    if stored.is_some() {
        sqlx::query(
            "UPDATE file_managed SET owner_id = $2, filename = $3, filemime = $4, filesize = $5, \
             status = $6, created = $7, changed = $7, scan_verdict = $8, scan_provider = $9, \
             width = $10, height = $11, public_path = $12 WHERE id = $1",
        )
        .bind(r.id)
        .bind(wanted.owner_id)
        .bind(&wanted.filename)
        .bind(&wanted.filemime)
        .bind(wanted.filesize)
        .bind(wanted.status)
        .bind(wanted.created)
        .bind(scanned.verdict)
        .bind(&scanned.provider)
        .bind(width)
        .bind(height)
        .bind(&wanted.public_path)
        .execute(&mut *run.tx)
        .await
        .context("failed to update the file")?;
        return Ok(Outcome::Updated);
    }

    sqlx::query(
        "INSERT INTO file_managed (id, owner_id, filename, uri, filemime, filesize, status, \
         created, changed, tenant_id, scan_verdict, scan_provider, width, height, public_path) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $8, $9, $10, $11, $12, $13, $14)",
    )
    .bind(r.id)
    .bind(wanted.owner_id)
    .bind(&wanted.filename)
    .bind(&uri)
    .bind(&wanted.filemime)
    .bind(wanted.filesize)
    .bind(wanted.status)
    .bind(wanted.created)
    .bind(run.tenant)
    .bind(scanned.verdict)
    .bind(&scanned.provider)
    .bind(width)
    .bind(height)
    .bind(&wanted.public_path)
    .execute(&mut *run.tx)
    .await
    .context("failed to insert the file")?;
    Ok(Outcome::Created)
}

/// Import one `delete` record naming a file: unregister its `file_managed`
/// row, through [`FileService::delete_row_in`]. A path with bytes and no row
/// is unmanaged and served to anyone (`ItemService::file_access`'s
/// `Unmanaged` case), so the bytes must go too, for the same reason
/// [`FileService::delete`] removes them; unlike that path, the row goes
/// first here (inside the transaction, so `--dry-run` and a later line's
/// failure both leave it untouched) and the bytes are removed afterward,
/// queued on [`Run::file_bytes_to_remove`] for [`super::import`] to remove
/// once the transaction has committed. The gap between the commit and that
/// removal is the one window in which the path is unmanaged and servable; it
/// is as short as this function can make it (the removal is the first thing
/// `import` does once the transaction returns), and a crash inside that
/// window leaves the bytes on disk with nothing retrying their removal, the
/// same bound every storage write here already accepts (`FileStorage::delete`
/// has no transaction of its own either); when that happens, `import` adds it
/// to the report's `file_cleanup_warnings` rather than leaving it only in the
/// server log. An id that is not a stored file is unchanged, so a rerun is
/// idempotent.
pub(crate) async fn delete_file(run: &mut Run<'_>, id: Uuid) -> Result<Outcome> {
    require_id(id, "id")?;
    let stored: Option<String> = sqlx::query_scalar(
        "SELECT uri FROM file_managed WHERE id = $1 AND tenant_id = $2 FOR UPDATE",
    )
    .bind(id)
    .bind(run.tenant)
    .fetch_optional(&mut *run.tx)
    .await
    .context("failed to look up the file")?;
    let Some(uri) = stored else {
        refuse_other_site(run, SiteTable::File, id).await?;
        return Ok(Outcome::Unchanged);
    };
    FileService::delete_row_in(&mut run.tx, id).await?;
    run.file_bytes_to_remove.push(uri);
    Ok(Outcome::Deleted)
}
