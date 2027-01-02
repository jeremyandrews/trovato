//! URL aliases and redirects, with the ids and dates the file gives.
//!
//! Both are checked as their admin forms check them: an alias's paths
//! normalised as `UrlAliasService` stores them, a redirect's source
//! canonicalised and its destination and status code refused as
//! `Redirect::create` refuses them. A redirect source may be any path but a
//! kernel account route (`/user/login`, not `/user/1`; B426), which a stored
//! redirect would never be served from. Aliases are on the live stage, where
//! every alias the forms make on it is.

use anyhow::{Context, Result};
use uuid::Uuid;

use super::record::{AliasRecord, RedirectRecord};
use super::{
    Outcome, Run, SiteTable, refuse_other_site, require_id, require_language, require_order,
};
use crate::models::UrlAlias;
use crate::models::stage::LIVE_STAGE_ID;
use crate::services::redirect::{
    EXACT, ORIGIN_ALIAS_CHANGE, ORIGIN_PERSON, PATTERN, PREFIX, canonicalize_source,
    validate_redirect_destination,
};
use crate::services::url_alias::normalize_path;

/// A stored alias, as a record would describe it.
#[derive(Debug, PartialEq, sqlx::FromRow)]
struct StoredAlias {
    source: String,
    alias: String,
    language: String,
    created: i64,
    changed: i64,
}

/// Import one `alias` record.
pub(crate) async fn import_alias(run: &mut Run<'_>, r: AliasRecord) -> Result<Outcome> {
    require_id(r.id, "id")?;
    require_order(r.created, r.changed)?;
    let source = normalize_path(&r.source);
    let alias = normalize_path(&r.alias);
    if source == "/" || alias == "/" {
        anyhow::bail!("source and alias are both required");
    }
    let language = r
        .language
        .clone()
        .unwrap_or_else(|| run.default_language.clone());
    require_language(run, &language).await?;

    let wanted = StoredAlias {
        source,
        alias,
        language,
        created: r.created,
        changed: r.changed,
    };
    // The menus of the links it leads here or away, before the alias's row.
    UrlAlias::hold_menus_in(&mut run.tx, r.id, Some(run.tenant), &[&wanted.alias]).await?;
    let stored: Option<StoredAlias> = sqlx::query_as(
        "SELECT source, alias, language, created, changed FROM url_alias \
         WHERE id = $1 AND tenant_id = $2 FOR UPDATE",
    )
    .bind(r.id)
    .bind(crate::tenant_scope::write_tenant())
    .fetch_optional(&mut *run.tx)
    .await
    .context("failed to look up the alias")?;
    if stored.as_ref() == Some(&wanted) {
        return Ok(Outcome::Unchanged);
    }

    // An address serves one page per language: the unique index would refuse
    // the write, and saying which alias holds it is more use.
    let holder: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM url_alias WHERE alias = $1 AND language = $2 AND stage_id = $3 \
         AND id <> $4 AND tenant_id = $5",
    )
    .bind(&wanted.alias)
    .bind(&wanted.language)
    .bind(LIVE_STAGE_ID)
    .bind(r.id)
    .bind(crate::tenant_scope::write_tenant())
    .fetch_optional(&mut *run.tx)
    .await
    .context("failed to look up the address")?;
    if let Some(holder) = holder {
        anyhow::bail!(
            "the address {} ({}) is already alias {holder}",
            wanted.alias,
            wanted.language
        );
    }

    if stored.is_some() {
        sqlx::query(
            "UPDATE url_alias SET source = $2, alias = $3, language = $4, created = $5, \
             changed = $6 WHERE id = $1",
        )
        .bind(r.id)
        .bind(&wanted.source)
        .bind(&wanted.alias)
        .bind(&wanted.language)
        .bind(wanted.created)
        .bind(wanted.changed)
        .execute(&mut *run.tx)
        .await
        .context("failed to update the alias")?;
        return Ok(Outcome::Updated);
    }
    sqlx::query(
        "INSERT INTO url_alias (id, source, alias, language, stage_id, created, changed, tenant_id) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
    )
    .bind(r.id)
    .bind(&wanted.source)
    .bind(&wanted.alias)
    .bind(&wanted.language)
    .bind(LIVE_STAGE_ID)
    .bind(wanted.created)
    .bind(wanted.changed)
    .bind(crate::tenant_scope::write_tenant())
    .execute(&mut *run.tx)
    .await
    .context("failed to insert the alias")?;
    Ok(Outcome::Created)
}

/// Import one `delete` record naming an alias: remove it, through
/// [`UrlAlias::delete_in`], the same path `UrlAliasService::delete` (the
/// admin delete link) takes. An id that is not a stored alias is unchanged,
/// so a rerun is idempotent.
pub(crate) async fn delete_alias(run: &mut Run<'_>, id: Uuid) -> Result<Outcome> {
    require_id(id, "id")?;
    UrlAlias::hold_menus_in(&mut run.tx, id, Some(run.tenant), &[]).await?;
    let stored: Option<i32> =
        sqlx::query_scalar("SELECT 1 FROM url_alias WHERE id = $1 AND tenant_id = $2 FOR UPDATE")
            .bind(id)
            .bind(run.tenant)
            .fetch_optional(&mut *run.tx)
            .await
            .context("failed to look up the alias")?;
    if stored.is_none() {
        refuse_other_site(run, SiteTable::Alias, id).await?;
        return Ok(Outcome::Unchanged);
    }
    UrlAlias::delete_in(&mut run.tx, id).await?;
    Ok(Outcome::Deleted)
}

/// A stored redirect, as a record would describe it.
#[derive(Debug, PartialEq, sqlx::FromRow)]
struct StoredRedirect {
    source: String,
    destination: String,
    status_code: i16,
    language: String,
    created: i64,
    match_kind: i16,
    weight: i32,
    target_item_id: Option<Uuid>,
    origin: i16,
}

/// Import one `redirect` record. The table is the kernel's (BG15w), so a site
/// without the `trovato_redirects` plugin stores it too; the run then ends
/// with one warning that nothing it stored is served
/// ([`unserved_redirects_warning`]).
pub(crate) async fn import_redirect(run: &mut Run<'_>, r: RedirectRecord) -> Result<Outcome> {
    require_id(r.id, "id")?;
    let source = canonicalize_source(&r.source)?;
    // Any source an operator likes, but never a page the kernel serves under
    // `/user` (B426): a stored row there is never served anyway.
    let source_path = source.split_once('?').map_or(source.as_str(), |(p, _)| p);
    if crate::services::reserved_path::is_account_route(&mut *run.tx, source_path).await? {
        anyhow::bail!("{source_path} is a kernel path and cannot be redirected away from");
    }
    // A redirect to an item has no destination of its own: it sends to the
    // item's address at the time of the request.
    if let Some(item) = r.target_item_id {
        if !r.destination.is_empty() {
            anyhow::bail!("a redirect to an item (target_item_id) has an empty destination");
        }
        // The item is one of the site imported into. The foreign key names
        // the item alone, so it is checked here, and an item of another site
        // is refused in the words of one that does not exist.
        let ours: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM item WHERE id = $1 AND tenant_id = $2)",
        )
        .bind(item)
        .bind(crate::tenant_scope::write_tenant())
        .fetch_one(&mut *run.tx)
        .await
        .context("failed to look for the redirect's target item")?;
        if !ours {
            anyhow::bail!("target_item_id {item} names no item of this site");
        }
    } else if !validate_redirect_destination(&r.destination) {
        anyhow::bail!("invalid redirect destination: must be a relative path or http(s) URL");
    }
    let status_code = r.status_code.unwrap_or(301);
    if !matches!(status_code, 301 | 302 | 303 | 307 | 308) {
        anyhow::bail!(
            "invalid redirect status code {status_code}: must be 301, 302, 303, 307, or 308"
        );
    }
    if !matches!(r.match_kind, EXACT | PREFIX | PATTERN) {
        anyhow::bail!(
            "invalid match_kind {}: must be 0 (exact), 1 (prefix) or 2 (pattern)",
            r.match_kind
        );
    }
    if !matches!(r.origin, ORIGIN_PERSON | ORIGIN_ALIAS_CHANGE) {
        anyhow::bail!(
            "invalid origin {}: must be 0 (a person or an import) or 1 (an alias change)",
            r.origin
        );
    }
    // As on the redirect form: no language is every language (`""`).
    let language = r.language.clone().unwrap_or_default();
    if !language.is_empty() {
        require_language(run, &language).await?;
    }

    let wanted = StoredRedirect {
        source,
        destination: r.destination.clone(),
        status_code,
        language,
        created: r.created,
        match_kind: r.match_kind,
        weight: r.weight,
        target_item_id: r.target_item_id,
        origin: r.origin,
    };
    let stored: Option<StoredRedirect> = sqlx::query_as(
        "SELECT source, destination, status_code, language, created, match_kind, weight, \
         target_item_id, origin FROM redirect WHERE id = $1 AND tenant_id = $2 FOR UPDATE",
    )
    .bind(r.id)
    .bind(crate::tenant_scope::write_tenant())
    .fetch_optional(&mut *run.tx)
    .await
    .context("failed to look up the redirect")?;
    if stored.as_ref() == Some(&wanted) {
        return Ok(Outcome::Unchanged);
    }
    if stored.is_some() {
        sqlx::query(
            "UPDATE redirect SET source = $2, destination = $3, status_code = $4, \
             language = $5, created = $6, match_kind = $7, weight = $8, target_item_id = $9, \
             origin = $10 WHERE id = $1",
        )
        .bind(r.id)
        .bind(&wanted.source)
        .bind(&wanted.destination)
        .bind(wanted.status_code)
        .bind(&wanted.language)
        .bind(wanted.created)
        .bind(wanted.match_kind)
        .bind(wanted.weight)
        .bind(wanted.target_item_id)
        .bind(wanted.origin)
        .execute(&mut *run.tx)
        .await
        .context("failed to update the redirect")?;
        return Ok(Outcome::Updated);
    }
    sqlx::query(
        "INSERT INTO redirect (id, source, destination, status_code, language, created, \
         tenant_id, match_kind, weight, target_item_id, origin) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
    )
    .bind(r.id)
    .bind(&wanted.source)
    .bind(&wanted.destination)
    .bind(wanted.status_code)
    .bind(&wanted.language)
    .bind(wanted.created)
    .bind(crate::tenant_scope::write_tenant())
    .bind(wanted.match_kind)
    .bind(wanted.weight)
    .bind(wanted.target_item_id)
    .bind(wanted.origin)
    .execute(&mut *run.tx)
    .await
    .context("failed to insert the redirect")?;
    Ok(Outcome::Created)
}

/// The one warning of a run that stored `stored` redirects on a site where
/// `trovato_redirects` is not enabled: they are kept, and none is served
/// until it is. A `dry_run` stores nothing, and says what it would store.
/// `None` when there is nothing to say.
pub(crate) fn unserved_redirects_warning(
    stored: usize,
    plugin_enabled: bool,
    dry_run: bool,
) -> Option<String> {
    if stored == 0 || plugin_enabled {
        return None;
    }
    let noun = if stored == 1 { "redirect" } else { "redirects" };
    let verb = if dry_run { "would be stored" } else { "stored" };
    Some(format!(
        "{stored} {noun} {verb}, but not served: the trovato_redirects plugin is not enabled \
         on this site. Enable it with `trovato plugin enable trovato_redirects` (on a site of \
         a host install, `trovato site plugin enable <site> trovato_redirects`)."
    ))
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn the_warning_counts_what_is_not_served() {
        assert_eq!(unserved_redirects_warning(0, false, false), None);
        assert_eq!(unserved_redirects_warning(3, true, false), None);
        let one = unserved_redirects_warning(1, false, false).unwrap();
        assert!(one.starts_with("1 redirect stored"), "{one}");
        let three = unserved_redirects_warning(3, false, false).unwrap();
        assert!(three.starts_with("3 redirects stored"), "{three}");
        assert!(three.contains("trovato plugin enable trovato_redirects"));
        let dry = unserved_redirects_warning(2, false, true).unwrap();
        assert!(dry.starts_with("2 redirects would be stored,"), "{dry}");
    }
}
