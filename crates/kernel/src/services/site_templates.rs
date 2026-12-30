//! Templates: definitions an operator or a plugin wrote on the network that a
//! site gets its own copy of (hosted tenancy part S4,
//! `docs/design/hosted-tenancy.md`, "Catalogue definitions, templates and a
//! site's own").
//!
//! A site never reads a template live. It is copied into the site when the
//! site is created ([`copy_into_new_site_in`], on the creation's own
//! transaction) or when the operator adopts it into an existing site
//! ([`adopt`], `trovato site adopt-template`), and the copy records where it
//! came from in `template_origin`: the template's kind, its id and the hash
//! of what it held then. From then on the two change apart: a change to the
//! network's template reaches no site, and a site's change to its copy
//! reaches neither the network nor another site.
//!
//! The only kind so far is [`TemplateKind::Role`]: every ordinary network
//! role, those a plugin seeded (`category_admin`, `comment_moderator`, ...)
//! and those an operator wrote. The implicit roles and administrator roles
//! are no templates. A copy holds what a site role may hold of the
//! template's permissions ([`crate::models::role::site_role_may_hold`],
//! through [`site_roles::refuse_grants`]), and a template left with none is
//! not copied. A name the site has already keeps the site's own role. A copy
//! is assigned to nobody: only the site's owner gives it.
//!
//! **To add a kind:** a variant of [`TemplateKind`] with its name, and its
//! arms in [`TemplateKind::as_str`], [`copy_into_new_site_in`] and [`adopt`].

use std::collections::HashSet;

use anyhow::{Context, Result, bail};
use sqlx::PgPool;
use uuid::Uuid;

use crate::models::role::{SITE_CHOSEN_PERMISSIONS, permission_diff, site_role_may_hold};
use crate::services::audit::AuditTrail;
use crate::services::role::{record_grants, record_role};
use crate::services::site_roles::{self, IMPLICIT_ROLES};

/// The kinds of template a site copies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TemplateKind {
    /// A network role.
    Role,
}

impl TemplateKind {
    /// Every kind, as `trovato site adopt-template` lists them.
    pub const ALL: [TemplateKind; 1] = [Self::Role];

    /// The kind's name, on the command line and in `template_origin.kind`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Role => "role",
        }
    }

    /// The kind `name` names.
    ///
    /// # Errors
    ///
    /// When it names none, listing the kinds there are.
    pub fn parse(name: &str) -> Result<Self> {
        Self::ALL
            .into_iter()
            .find(|k| k.as_str() == name)
            .with_context(|| {
                let kinds: Vec<&str> = Self::ALL.iter().map(|k| k.as_str()).collect();
                format!(
                    "unknown template kind {name:?}: the kinds are: {}",
                    kinds.join(", ")
                )
            })
    }
}

/// A network role as a template.
#[derive(Debug, Clone)]
struct RoleTemplate {
    machine_name: String,
    label: String,
    is_admin: bool,
    /// Sorted by byte order.
    permissions: Vec<String>,
}

impl RoleTemplate {
    /// SHA-256 of what the template holds, as its origin records it.
    fn sha256(&self) -> String {
        crate::canonical::sha256_hex(&serde_json::json!({
            "kind": TemplateKind::Role.as_str(),
            "machine_name": self.machine_name,
            "label": self.label,
            "is_admin": self.is_admin,
            "permissions": self.permissions,
        }))
    }

    /// The permissions a copy on `tenant` holds: those a role of the site may
    /// be given, but the ones that spend or show the site's own AI
    /// ([`SITE_CHOSEN_PERMISSIONS`]), which only the site's owner gives there.
    fn copied_permissions(&self, tenant: Uuid) -> Vec<&str> {
        self.permissions
            .iter()
            .map(String::as_str)
            .filter(|p| {
                site_role_may_hold(tenant, p)
                    && !SITE_CHOSEN_PERMISSIONS.contains(p)
                    && site_roles::refuse_grants(tenant, &self.machine_name, &[p], &[]).is_ok()
            })
            .collect()
    }
}

/// The network's roles that are templates, or only `machine_name`: every
/// network role but the implicit ones, with its permissions, by machine
/// name. An administrator role is read too, for [`adopt`] to name; no copy
/// is made of it.
async fn role_templates_in(
    conn: &mut sqlx::PgConnection,
    machine_name: Option<&str>,
) -> Result<Vec<RoleTemplate>> {
    let implicit: Vec<Uuid> = IMPLICIT_ROLES.iter().map(|(_, id)| *id).collect();
    let rows: Vec<(String, String, bool, Vec<String>)> = sqlx::query_as(
        "SELECT r.machine_name, r.name, r.is_admin, \
                ARRAY(SELECT p.permission::text FROM role_permissions p \
                      WHERE p.role_id = r.id ORDER BY p.permission COLLATE \"C\") \
         FROM roles r \
         WHERE r.tenant_id IS NULL AND r.machine_name IS NOT NULL AND r.id <> ALL($1) \
           AND ($2::text IS NULL OR r.machine_name = $2) \
         ORDER BY r.machine_name COLLATE \"C\"",
    )
    .bind(&implicit)
    .bind(machine_name)
    .fetch_all(&mut *conn)
    .await
    .context("failed to read the network's roles")?;
    Ok(rows
        .into_iter()
        .map(
            |(machine_name, label, is_admin, permissions)| RoleTemplate {
                machine_name,
                label,
                is_admin,
                permissions,
            },
        )
        .collect())
}

/// Record that the site `tenant`'s role `role_id` is a copy of the template
/// `template_id` holding `sha256`, on `conn`.
async fn record_origin_in(
    conn: &mut sqlx::PgConnection,
    tenant: Uuid,
    kind: TemplateKind,
    template_id: &str,
    sha256: &str,
    role_id: Option<Uuid>,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO template_origin \
             (tenant_id, kind, template_id, template_sha256, role_id, copied) \
         VALUES ($1, $2, $3, $4, $5, EXTRACT(EPOCH FROM NOW())::BIGINT) \
         ON CONFLICT (tenant_id, kind, template_id) DO UPDATE \
             SET template_sha256 = EXCLUDED.template_sha256, role_id = EXCLUDED.role_id, \
                 copied = EXCLUDED.copied",
    )
    .bind(tenant)
    .bind(kind.as_str())
    .bind(template_id)
    .bind(sha256)
    .bind(role_id)
    .execute(&mut *conn)
    .await
    .context("failed to record where the copy came from")?;
    Ok(())
}

/// The label a copy of `template` takes on `tenant`: the template's, unless
/// another role of the site has it or it is no label a site role may have,
/// then its machine name, then its machine name and the first number from 2
/// that makes it one no role of the site has. One statement.
async fn copy_label(
    conn: &mut sqlx::PgConnection,
    tenant: Uuid,
    template: &RoleTemplate,
) -> Result<String> {
    let taken: HashSet<String> = sqlx::query_scalar(
        "SELECT COALESCE(local_name, machine_name)::text FROM roles WHERE tenant_id = $1",
    )
    .bind(tenant)
    .fetch_all(&mut *conn)
    .await
    .context("failed to read the site's role labels")?
    .into_iter()
    .collect();
    Ok(free_label(&taken, &template.label, &template.machine_name))
}

/// The first of `label` (trimmed), `machine_name`, `machine_name 2`,
/// `machine_name 3`, ... that a site role may have and `taken` does not hold.
fn free_label(taken: &HashSet<String>, label: &str, machine_name: &str) -> String {
    let usable = |candidate: &str| {
        !candidate.is_empty()
            && candidate.chars().count() <= site_roles::LABEL_MAX
            && !candidate.chars().any(char::is_control)
            && !taken.contains(candidate)
    };
    let label = label.trim();
    if usable(label) {
        return label.to_string();
    }
    if usable(machine_name) {
        return machine_name.to_string();
    }
    // `taken` is finite, so some number is free.
    let mut n = 2_usize;
    loop {
        let candidate = format!("{machine_name} {n}");
        if usable(&candidate) {
            return candidate;
        }
        n += 1;
    }
}

/// Make the site `tenant`'s own copy of `template`, holding `permissions`,
/// and record its origin, on `conn`. `None`, writing nothing, when the site
/// has a role of that name already. The caller holds the site's label lock
/// ([`site_roles::lock_labels`]), or the site is one its transaction is
/// creating, which nobody else sees yet; a role of the name that appears
/// all the same is refused, never added to.
async fn copy_role_in(
    conn: &mut sqlx::PgConnection,
    audit: &AuditTrail,
    tenant: Uuid,
    template: &RoleTemplate,
    permissions: &[&str],
) -> Result<Option<site_roles::RoleAdded>> {
    let name = template.machine_name.as_str();
    if site_roles::role_by_name_in(conn, tenant, name)
        .await?
        .is_some()
    {
        return Ok(None);
    }
    let label = copy_label(conn, tenant, template).await?;
    let added =
        site_roles::create_role_counted_in(conn, audit, tenant, name, Some(&label), permissions)
            .await?;
    if !added.created {
        bail!("the site was given a role {name:?} meanwhile; nothing was copied, try again");
    }
    record_origin_in(
        conn,
        tenant,
        TemplateKind::Role,
        name,
        &template.sha256(),
        Some(added.role.id),
    )
    .await?;
    Ok(Some(added))
}

/// Copy every template into the new site `tenant`, on its creation's own
/// transaction, after the roles every site has were seeded: each ordinary
/// network role holding a permission a site role may hold, under a name the
/// site does not have yet. Returns the machine names copied. Nobody is given
/// a copy, and the creation's own event stands for each, as for the roles
/// every site has.
///
/// # Errors
///
/// When a statement fails; the creation then rolls back whole.
pub async fn copy_into_new_site_in(
    conn: &mut sqlx::PgConnection,
    tenant: Uuid,
) -> Result<Vec<String>> {
    let mut copied = Vec::new();
    for kind in TemplateKind::ALL {
        match kind {
            TemplateKind::Role => {
                let audit = AuditTrail::disabled();
                for template in role_templates_in(conn, None).await? {
                    if template.is_admin || site_roles::kept_role(&template.machine_name).is_some()
                    {
                        continue;
                    }
                    let permissions = template.copied_permissions(tenant);
                    if permissions.is_empty() {
                        continue;
                    }
                    if copy_role_in(conn, &audit, tenant, &template, &permissions)
                        .await?
                        .is_some()
                    {
                        copied.push(template.machine_name);
                    }
                }
            }
        }
    }
    Ok(copied)
}

/// What [`adopt`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Adopted {
    /// The site had no copy and has one now, holding these permissions.
    Copied { permissions: Vec<String> },
    /// The site's own definition of the name is as it was.
    Unchanged,
    /// The site's copy now holds the template's permissions: these were
    /// added and these taken away.
    Replaced {
        added: Vec<String>,
        removed: Vec<String>,
    },
}

/// Give the site `site` (its machine name) its own copy of the network's
/// template `id` of `kind`. A site that has a definition of that name keeps
/// it as it is, unless `replace`: then it is given the template's
/// permissions, those it lacks added and those the template lacks taken
/// away. The copy records its origin. A role adopted or replaced writes the
/// events every change of a site's role writes, and every server drops what
/// it cached of the site's permissions.
///
/// # Errors
///
/// An unknown kind, site or template, a template that is none (an implicit
/// or administrator role, or a name every site has its own of), one holding
/// no permission a site role may hold, or a failed statement. Nothing is
/// changed then.
pub async fn adopt(
    pool: &PgPool,
    site: &str,
    kind: &str,
    id: &str,
    replace: bool,
) -> Result<Adopted> {
    let kind = TemplateKind::parse(kind)?;
    let tenant = site_roles::find_site(pool, site).await?.id;
    match kind {
        TemplateKind::Role => adopt_role(pool, tenant, id, replace).await,
    }
}

/// [`adopt`] for a role.
async fn adopt_role(pool: &PgPool, tenant: Uuid, name: &str, replace: bool) -> Result<Adopted> {
    if let Some(why) = site_roles::kept_role(name) {
        bail!("{name:?} is not a template: every site has a role of its own of that name ({why})");
    }
    let audit = AuditTrail::offline(pool.clone()).await;
    let mut tx = pool.begin().await?;
    // The side of the lock a site being made holds: a network type's or
    // field's deletion waits for this copy, or this for it, so no copy keeps
    // a grant of what was deleted (`ItemType::delete`).
    sqlx::query("SELECT pg_advisory_xact_lock_shared(96, 2)")
        .execute(&mut *tx)
        .await
        .context("failed to wait for the item types")?;
    let Some(template) = role_templates_in(&mut tx, Some(name)).await?.pop() else {
        bail!("the network has no role {name:?} to copy");
    };
    if template.is_admin {
        bail!("{name:?} is an administrator role, which no site holds a copy of");
    }
    let permissions = template.copied_permissions(tenant);
    if permissions.is_empty() {
        bail!("{name:?} holds no permission a site role may hold, so a site has nothing to copy");
    }
    // One change at a time names a role of the site: the screens that make
    // and rename one wait for this, and it for them.
    site_roles::lock_labels(&mut tx, tenant).await?;
    if let Some(added) = copy_role_in(&mut tx, &audit, tenant, &template, &permissions).await? {
        tx.commit().await?;
        site_roles::roles_changed(tenant);
        record_role(&audit, tenant, "create", added.role.id, &added.role.name).await;
        record_grants(&audit, tenant, added.role.id, &added.role.name, &added.diff).await;
        return Ok(Adopted::Copied {
            permissions: permissions.iter().map(|p| (*p).to_string()).collect(),
        });
    }
    if !replace {
        return Ok(Adopted::Unchanged);
    }
    let existing = site_roles::role_by_name_in(&mut tx, tenant, name)
        .await?
        .context("the site's role went away meanwhile")?;
    let current = crate::models::Role::get_permissions(&mut *tx, existing.id).await?;
    let wanted: Vec<String> = permissions.iter().map(|p| (*p).to_string()).collect();
    let (add, remove) = permission_diff(&current, &wanted);
    let add: Vec<&str> = add.iter().map(String::as_str).collect();
    // The site's own AI permissions are the site owner's choice, never the
    // template's: a copy keeps those it was given.
    let remove: Vec<&str> = remove
        .iter()
        .map(String::as_str)
        .filter(|p| !SITE_CHOSEN_PERMISSIONS.contains(p))
        .collect();
    let diff =
        site_roles::change_grants_in(&mut tx, &audit, tenant, &existing, &add, &remove).await?;
    if diff.is_empty() {
        // Nothing changed, so nothing is recorded either: the role's origin,
        // or its having none, stays as it was.
        return Ok(Adopted::Unchanged);
    }
    record_origin_in(
        &mut tx,
        tenant,
        TemplateKind::Role,
        name,
        &template.sha256(),
        Some(existing.id),
    )
    .await?;
    tx.commit().await?;
    site_roles::roles_changed(tenant);
    record_grants(&audit, tenant, existing.id, &existing.name, &diff).await;
    Ok(Adopted::Replaced {
        added: diff.granted,
        removed: diff.revoked,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_kind_is_named_or_refused_listing_the_kinds() {
        assert_eq!(TemplateKind::parse("role").ok(), Some(TemplateKind::Role));
        let refused = TemplateKind::parse("gather").err().map(|e| e.to_string());
        assert_eq!(
            refused.as_deref(),
            Some("unknown template kind \"gather\": the kinds are: role")
        );
    }

    #[test]
    fn a_copy_leaves_out_what_no_site_role_holds() {
        let template = RoleTemplate {
            machine_name: "desk".into(),
            label: "Desk".into(),
            is_admin: false,
            permissions: vec![
                "access administration pages".into(),
                "administer site configuration".into(),
                "administer users".into(),
                "use full_html".into(),
                // The site's own AI: only its owner gives these there.
                "use ai".into(),
                "configure ai".into(),
                "view ai usage".into(),
            ],
        };
        let site = Uuid::from_u128(0x5_4000);
        assert_eq!(
            template.copied_permissions(site),
            ["access administration pages"]
        );
        let mut changed = template.clone();
        changed.permissions.push("view own site mail".into());
        assert_ne!(template.sha256(), changed.sha256());
    }

    #[test]
    fn a_copy_takes_a_label_no_role_of_the_site_has() {
        let taken = |labels: &[&str]| -> HashSet<String> {
            labels.iter().map(|l| (*l).to_string()).collect()
        };
        assert_eq!(free_label(&taken(&["Owner"]), " Desk ", "desk"), "Desk");
        assert_eq!(free_label(&taken(&["Desk"]), "Desk", "desk"), "desk");
        assert_eq!(free_label(&taken(&["desk"]), "desk", "desk"), "desk 2");
        assert_eq!(
            free_label(&taken(&["Desk", "desk", "desk 2"]), "Desk", "desk"),
            "desk 3"
        );
        assert_eq!(free_label(&taken(&[]), "two\nlines", "desk"), "desk");
        assert_eq!(free_label(&taken(&[]), "", "desk"), "desk");
        let long = "x".repeat(site_roles::LABEL_MAX + 1);
        assert_eq!(free_label(&taken(&[]), &long, "desk"), "desk");
    }
}
