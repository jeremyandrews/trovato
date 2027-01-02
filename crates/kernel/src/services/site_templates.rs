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
//! [`TemplateKind::ItemType`] is an item type the main site wrote, which
//! `item_type.template` marks. The copy is the whole definition, with the search
//! weights and the lenses the main site has of its own for it, and lets the
//! site's `system` role create items of it. A name the site has already keeps
//! the site's own type. The types the kernel and the plugins ship are no
//! templates: every site has them.
//!
//! [`TemplateKind::GroupType`] is every group type of the main site. The copy is its
//! label, settings, roles and content types, with each item type of the main
//! site's it is made of that the site lacks.
//!
//! [`TemplateKind::Gather`] is a gather of the main site's own marked "Copy to new
//! sites" (`site_gather_query.template`), which one it writes is unless it says
//! otherwise. The copy is the whole definition, its addresses and feeds too. One
//! that is the network's alone ([`crate::gather::QueryDefinition::network_wide`])
//! is no template: no site is served it.
//!
//! [`TemplateKind::Role`] is every ordinary network role, those a plugin seeded (`category_admin`, `comment_moderator`, ...)
//! and those an operator wrote. The implicit roles and administrator roles
//! are no templates. A copy holds what a site role may hold of the
//! template's permissions ([`crate::models::role::site_role_may_hold`],
//! through [`site_roles::refuse_grants`]), and a template left with none is
//! not copied. A name the site has already keeps the site's own role. A copy
//! is assigned to nobody: only the site's owner gives it.
//!
//! [`TemplateKind::Category`] is a category of the main site no plugin's owner
//! has. A new site gets a copy of `tags`, `topics` and `stages`
//! ([`NEW_SITE_CATEGORIES`]), and any other by adoption. The copy is the
//! category's row, never its tags, and a machine name the site has already keeps
//! the site's own.
//!
//! **To add a kind:** a variant of [`TemplateKind`] with its name, and its
//! arms in [`TemplateKind::as_str`], [`copy_into_new_site_in`] and [`adopt`].

use std::collections::HashSet;

use anyhow::{Context, Result, bail};
use sqlx::PgPool;
use uuid::Uuid;

use crate::display::store;
use crate::gather::{AddressTaken, GatherQuery, store as gathers};
use crate::group::rules::parse_type;
use crate::group::{GroupError, GroupType};
use crate::models::role::{SITE_CHOSEN_PERMISSIONS, permission_diff, site_role_may_hold};
use crate::models::tenant::DEFAULT_TENANT_ID;
use crate::models::{CategoryRefused, ItemType};
use crate::search::weights;
use crate::services::audit::AuditTrail;
use crate::services::role::{record_grants, record_role};
use crate::services::site_roles::{self, IMPLICIT_ROLES};

/// The kinds of template a site copies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TemplateKind {
    /// A network role.
    Role,
    /// An item type the main site wrote.
    ItemType,
    /// A group type of the main site.
    GroupType,
    /// A gather of the main site marked "Copy to new sites".
    Gather,
    /// A category of the main site, without its tags.
    Category,
}

/// The categories of the main site a new site gets a copy of.
pub const NEW_SITE_CATEGORIES: &[&str] = &["tags", "topics", "stages"];

impl TemplateKind {
    /// Every kind, as `trovato site adopt-template` lists them.
    pub const ALL: [TemplateKind; 5] = [
        Self::Role,
        Self::ItemType,
        Self::GroupType,
        Self::Category,
        Self::Gather,
    ];

    /// The kind's name, on the command line and in `template_origin.kind`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Role => "role",
            Self::ItemType => "item_type",
            Self::GroupType => "group_type",
            Self::Gather => "gather",
            Self::Category => "category",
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

/// Record that the site `tenant`'s definition `template_id` of `kind` (the role
/// `role_id`, for a role) is a copy of the template holding `sha256`, on `conn`.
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
    let added = site_roles::create_role_counted_in(
        conn,
        audit,
        tenant,
        name,
        Some(&label),
        permissions,
        false,
    )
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

/// `permissions` without those over a field the site `tenant` does not have: the
/// main site's own change of a type is not the site's, and a field of the name
/// the site makes later must not inherit a grant.
async fn of_the_sites_fields<'a>(
    conn: &mut sqlx::PgConnection,
    tenant: Uuid,
    permissions: Vec<&'a str>,
) -> Result<Vec<&'a str>> {
    let unknown: Vec<String> = sqlx::query_scalar(
        "SELECT p FROM UNNEST($2::text[]) p \
         WHERE p ~ '^(view|edit) field [^ ]+ [^ ]+$' \
           AND NOT EXISTS (SELECT 1 FROM item_type_of($1, split_part(p, ' ', 3)) t, \
                                  jsonb_array_elements(COALESCE(t.settings -> 'fields', '[]')) f \
                           WHERE f ->> 'field_name' = split_part(p, ' ', 4))",
    )
    .bind(tenant)
    .bind(&permissions)
    .fetch_all(conn)
    .await
    .context("failed to look for the site's fields")?;
    Ok(permissions
        .into_iter()
        .filter(|p| !unknown.iter().any(|u| u == p))
        .collect())
}

/// What came to a site with an item type for searching and drawing its items.
#[derive(Debug, Default)]
struct Drawn {
    /// Whether the site's search weights are others now.
    weights: bool,
    /// The lenses that are others now.
    lenses: Vec<String>,
}

impl Drawn {
    /// Say it in the `details` of the event of the item type's copy.
    fn tell(self, details: &mut serde_json::Value) {
        if self.weights {
            details["search_weights"] = true.into();
        }
        if !self.lenses.is_empty() {
            details["lenses"] = self.lenses.into();
        }
    }
}

/// Give the site `tenant` its own copy of the item type `template`, record its
/// origin and let the site's `system` role create items of it, on `conn`.
/// `None`, writing nothing, when the site has a type of the name of its own.
async fn copy_item_type_in(
    conn: &mut sqlx::PgConnection,
    tenant: Uuid,
    template: &ItemType,
) -> Result<Option<Drawn>> {
    let name = template.type_name.as_str();
    if !ItemType::copy_to_site_in(conn, tenant, name).await? {
        return Ok(None);
    }
    // What the main site set for searching and drawing its items comes along.
    let drawn = Drawn {
        weights: weights::copy_from_main_in(conn, &[tenant], name).await?,
        lenses: store::copy_from_main_in(conn, &[tenant], name).await?,
    };
    record_origin_in(
        conn,
        tenant,
        TemplateKind::ItemType,
        name,
        &template.definition_sha256(),
        None,
    )
    .await?;
    if !crate::content::kind::is_kernels_own(&template.kind) {
        sqlx::query(
            "INSERT INTO role_permissions (role_id, permission) \
             SELECT r.id, 'create ' || $2 || ' content' FROM roles r \
             WHERE r.tenant_id = $1 AND r.machine_name = 'system' \
             FOR KEY SHARE OF r \
             ON CONFLICT DO NOTHING",
        )
        .bind(tenant)
        .bind(name)
        .execute(&mut *conn)
        .await
        .context("failed to let the site create items of its type")?;
    }
    Ok(Some(drawn))
}

/// Give the site `tenant` the comment type `template` names for its comments,
/// unless the site has it, on `conn`: a content type names a comment type of its
/// own site. The name of the one that was copied, and what came with it.
///
/// # Errors
///
/// When the site has a type of that name that is no comment type, or the main
/// site has no such template, or a statement fails.
async fn copy_comment_type_in(
    conn: &mut sqlx::PgConnection,
    tenant: Uuid,
    template: &ItemType,
) -> Result<Option<(String, Drawn)>> {
    let named = crate::content::comment_fields::type_of(Some(&template.settings));
    let comments = |t: &ItemType| t.kind == crate::content::kind::COMMENT_KIND;
    // A network may have a type of its own of the name the kernel's comment type
    // has: comments then have the kernel's fields alone, and there is none to copy.
    let kernels = named == crate::content::comment_kind::COMMENT_TYPE;
    match ItemType::find_for(&mut *conn, tenant, named).await? {
        Some(own) if kernels || comments(&own) => return Ok(None),
        Some(_) => bail!(
            "the comments of {:?} are of the comment type {named:?}, and the site has a type of \
             that name which is none",
            template.type_name
        ),
        None => {}
    }
    let Some(row) = ItemType::hold_shared(&mut *conn, named)
        .await?
        .filter(|row| row.template && comments(&row.item_type))
    else {
        if kernels {
            return Ok(None);
        }
        bail!(
            "the comments of {:?} are of the comment type {named:?}, which the main site does not \
             have",
            template.type_name
        );
    };
    let drawn = copy_item_type_in(conn, tenant, &row.item_type).await?;
    Ok(drawn.map(|drawn| (named.to_string(), drawn)))
}

/// Copy every template into the new site `tenant`, on its creation's own
/// transaction, after the roles every site has were seeded: each item type the
/// main site wrote, each of its group types, each gather it marks for new sites, each ordinary network role
/// holding a permission a site role may hold, and the categories of
/// [`NEW_SITE_CATEGORIES`] without their tags, under a name the site does not have
/// yet. Returns the names copied. Nobody is given a copied role, and the
/// creation's own event stands for each, as for the roles every site has.
///
/// # Errors
///
/// When a statement fails; the creation then rolls back whole.
pub async fn copy_into_new_site_in(
    conn: &mut sqlx::PgConnection,
    tenant: Uuid,
) -> Result<Vec<String>> {
    let mut copied = Vec::new();
    // The types first: a role's grants are over the fields the site has.
    for kind in [
        TemplateKind::ItemType,
        TemplateKind::GroupType,
        TemplateKind::Gather,
        TemplateKind::Role,
        TemplateKind::Category,
    ] {
        match kind {
            TemplateKind::Role => {
                let audit = AuditTrail::disabled();
                for template in role_templates_in(conn, None).await? {
                    if template.is_admin || site_roles::kept_role(&template.machine_name).is_some()
                    {
                        continue;
                    }
                    let permissions = template.copied_permissions(tenant);
                    let permissions = of_the_sites_fields(conn, tenant, permissions).await?;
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
            TemplateKind::ItemType => {
                for template in ItemType::templates_in(conn).await? {
                    if copy_item_type_in(conn, tenant, &template).await?.is_some() {
                        copied.push(template.type_name);
                    }
                }
            }
            TemplateKind::GroupType => {
                for template in GroupTypeTemplate::read_in(conn, None).await? {
                    template.copy_in(conn, tenant).await?;
                    copied.push(template.machine_name);
                }
            }
            TemplateKind::Gather => {
                for template in gathers::templates_in(conn, None).await? {
                    if copy_gather_in(conn, tenant, &template, false).await? {
                        copied.push(template.query_id);
                    }
                }
            }
            TemplateKind::Category => {
                for id in NEW_SITE_CATEGORIES {
                    // One the main site deleted is not made again here.
                    if let Some(template) = CategoryTemplate::read_in(conn, id).await?
                        && copy_category_in(conn, tenant, &template).await?
                    {
                        copied.push(template.id);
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
    /// The site had no copy and has one now, holding these permissions (a role),
    /// fields (an item type), content types (a group type), addresses (a gather)
    /// or nothing (a category).
    Copied { holds: Vec<String> },
    /// The site's own definition of the name is as it was.
    Unchanged,
    /// The site's copy is now as the template: these permissions, fields,
    /// content types or addresses were added and these taken away. Of a category,
    /// `added` names what of it was changed.
    Replaced {
        added: Vec<String>,
        removed: Vec<String>,
    },
}

/// Give the site `site` (its machine name) its own copy of the network's
/// template `id` of `kind`. A site that has a definition of that name keeps
/// it as it is, unless `replace`: then it is given the template's
/// permissions, those it lacks added and those the template lacks taken
/// away, the gather's whole definition, the item type's with its search weights
/// and lenses (its items keep what they hold), the group type's label and
/// settings (its groups stay), or the category's label,
/// description, hierarchy, weight and tag type (its tags stay).
/// The copy records its origin. A role adopted or replaced writes the
/// events every change of a site's role writes, and every server drops what
/// it cached of the site's permissions.
///
/// # Errors
///
/// An unknown kind, site or template, a template that is none (an implicit
/// or administrator role, a name every site has its own of, an item type or a
/// gather every site has, or a category an owner has), a replacement of `stages`,
/// one holding no permission a site role may hold, a gather at an address another
/// gather of the site has, a group type that does not fit the site's content or its
/// other group types, or a failed statement. Nothing is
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
        TemplateKind::ItemType => adopt_item_type(pool, tenant, id, replace).await,
        TemplateKind::GroupType => adopt_group_type(pool, tenant, id, replace).await,
        TemplateKind::Gather => adopt_gather(pool, tenant, id, replace).await,
        TemplateKind::Category => adopt_category(pool, tenant, id, replace).await,
    }
}

/// A category of the main site as a template: its row, but the owner.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
struct CategoryTemplate {
    id: String,
    label: String,
    description: Option<String>,
    hierarchy: i16,
    weight: i16,
    tag_type: String,
}

impl CategoryTemplate {
    /// The category `id` of the main site, when it has one no owner has.
    async fn read_in(conn: &mut sqlx::PgConnection, id: &str) -> Result<Option<Self>> {
        sqlx::query_as(
            "SELECT id, label, description, hierarchy, weight, tag_type FROM category \
             WHERE tenant_id = $1 AND id = $2 AND owner_type IS NULL",
        )
        .bind(DEFAULT_TENANT_ID)
        .bind(id)
        .fetch_optional(conn)
        .await
        .context("failed to read the main site's category")
    }

    /// SHA-256 of what the template holds, as its origin records it.
    fn sha256(&self) -> String {
        crate::canonical::sha256_hex(&serde_json::json!({
            "kind": TemplateKind::Category.as_str(),
            "id": self.id,
            "label": self.label,
            "description": self.description,
            "hierarchy": self.hierarchy,
            "weight": self.weight,
            "tag_type": self.tag_type,
        }))
    }

    /// What of the category differs from `other`.
    fn differs_in(&self, other: &Self) -> Vec<String> {
        [
            ("label", self.label != other.label),
            ("description", self.description != other.description),
            ("hierarchy", self.hierarchy != other.hierarchy),
            ("weight", self.weight != other.weight),
            ("tag type", self.tag_type != other.tag_type),
        ]
        .into_iter()
        .filter(|(_, differs)| *differs)
        .map(|(name, _)| name.to_string())
        .collect()
    }
}

/// Give the site `tenant` its own copy of the category `template`, with no tags,
/// and record its origin, on `conn`. `false`, writing nothing, when the site has
/// a category of the name.
async fn copy_category_in(
    conn: &mut sqlx::PgConnection,
    tenant: Uuid,
    template: &CategoryTemplate,
) -> Result<bool> {
    let made = sqlx::query(
        "INSERT INTO category (tenant_id, id, label, description, hierarchy, weight, tag_type) \
         VALUES ($1, $2, $3, $4, $5, $6, $7) ON CONFLICT (tenant_id, id) DO NOTHING",
    )
    .bind(tenant)
    .bind(&template.id)
    .bind(&template.label)
    .bind(&template.description)
    .bind(template.hierarchy)
    .bind(template.weight)
    .bind(&template.tag_type)
    .execute(&mut *conn)
    .await
    .context("failed to copy the category")?
    .rows_affected()
        > 0;
    if made {
        record_origin_in(
            conn,
            tenant,
            TemplateKind::Category,
            &template.id,
            &template.sha256(),
            None,
        )
        .await?;
    }
    Ok(made)
}

/// [`adopt`] for a category.
async fn adopt_category(pool: &PgPool, tenant: Uuid, id: &str, replace: bool) -> Result<Adopted> {
    if tenant == DEFAULT_TENANT_ID {
        bail!("the templates are the main site's own, which has nothing to copy");
    }
    let mut tx = pool.begin().await?;
    // Before any row of the site, as every write of a site's definitions waits.
    ItemType::wait_for_site_deletions(&mut tx).await?;
    let Some(template) = CategoryTemplate::read_in(&mut tx, id).await? else {
        let owned: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM category WHERE tenant_id = $1 AND id = $2)",
        )
        .bind(DEFAULT_TENANT_ID)
        .bind(id)
        .fetch_one(&mut *tx)
        .await
        .context("failed to look for the main site's category")?;
        if owned {
            bail!(
                "the category {id:?} belongs to an owner on the main site, a group for one, so no site copies it"
            );
        }
        bail!("the main site has no category {id:?} to copy");
    };
    let has_type: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM item_type_of($1, $2) WHERE kind = 'tag')")
            .bind(tenant)
            .bind(&template.tag_type)
            .fetch_one(&mut *tx)
            .await
            .context("failed to look for the category's tag type")?;
    if !has_type {
        bail!(
            "the tags of {id:?} are of the item type {:?}, which the site does not have: adopt that \
             item type first",
            template.tag_type
        );
    }
    let done = if copy_category_in(&mut tx, tenant, &template).await? {
        Adopted::Copied { holds: Vec::new() }
    } else {
        if !replace {
            return Ok(Adopted::Unchanged);
        }
        if id == "stages" {
            return Err(CategoryRefused::Stages.into());
        }
        let own: CategoryTemplate = sqlx::query_as(
            "SELECT id, label, description, hierarchy, weight, tag_type FROM category \
             WHERE tenant_id = $1 AND id = $2 FOR NO KEY UPDATE",
        )
        .bind(tenant)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await
        .context("failed to read the site's category")?
        .context("the site's category went away meanwhile")?;
        let changed = template.differs_in(&own);
        if changed.is_empty() {
            return Ok(Adopted::Unchanged);
        }
        // The row is locked, and every new tag waits for that lock.
        crate::content::tag_kind::refuse_type_under_tags(
            &mut tx,
            tenant,
            id,
            &own.tag_type,
            &template.tag_type,
        )
        .await?;
        sqlx::query(
            "UPDATE category SET label = $3, description = $4, hierarchy = $5, weight = $6, \
                                 tag_type = $7 \
             WHERE tenant_id = $1 AND id = $2",
        )
        .bind(tenant)
        .bind(id)
        .bind(&template.label)
        .bind(&template.description)
        .bind(template.hierarchy)
        .bind(template.weight)
        .bind(&template.tag_type)
        .execute(&mut *tx)
        .await
        .context("failed to replace the site's category")?;
        record_origin_in(
            &mut tx,
            tenant,
            TemplateKind::Category,
            id,
            &template.sha256(),
            None,
        )
        .await?;
        Adopted::Replaced {
            added: changed,
            removed: Vec::new(),
        }
    };
    tx.commit().await?;
    crate::cache::generation::bump_tenant(crate::cache::generation::CacheKind::Categories, tenant);
    let action = match &done {
        Adopted::Replaced { .. } => "update",
        _ => "create",
    };
    AuditTrail::offline(pool.clone())
        .await
        .record_on(
            tenant,
            action,
            "category",
            id,
            None,
            serde_json::json!({ "label": template.label }),
        )
        .await;
    Ok(done)
}

/// [`adopt`] for an item type.
async fn adopt_item_type(
    pool: &PgPool,
    tenant: Uuid,
    name: &str,
    replace: bool,
) -> Result<Adopted> {
    if tenant == DEFAULT_TENANT_ID {
        bail!("the templates are the main site's own, which has nothing to copy");
    }
    let mut tx = pool.begin().await?;
    // The side of the lock a site being made holds, as for a role: the
    // template's deletion waits for this copy, or this for it.
    sqlx::query("SELECT pg_advisory_xact_lock_shared(96, 2)")
        .execute(&mut *tx)
        .await
        .context("failed to wait for the item types")?;
    // Before it touches a row of the site.
    ItemType::wait_for_site_deletions(&mut tx).await?;
    ItemType::wait_for_comments(&mut tx, tenant, name).await?;
    // Held, so that the copy is of the template as it is when this commits.
    let template = match ItemType::hold_shared(&mut tx, name).await? {
        Some(row) if row.template => row.item_type,
        Some(_) => bail!("{name:?} is no template: every site has this item type already"),
        None => bail!("the main site has no item type {name:?} to copy"),
    };
    let mut fields = crate::content::type_import::field_names(&template.settings);
    let mut reindexed = false;
    // Only where the site takes the template's settings: one that keeps its own
    // type keeps the comment type that names.
    let takes = replace || ItemType::find_own(&mut *tx, tenant, name).await?.is_none();
    let comments = match takes {
        true => copy_comment_type_in(&mut tx, tenant, &template).await?,
        false => None,
    };
    let drawn;
    let done = if let Some(copied) = copy_item_type_in(&mut tx, tenant, &template).await? {
        drawn = copied;
        Adopted::Copied { holds: fields }
    } else {
        let own = ItemType::find_own(&mut *tx, tenant, name)
            .await?
            .context("the site's item type went away meanwhile")?;
        if !replace {
            return Ok(Adopted::Unchanged);
        }
        drawn = Drawn {
            weights: weights::follow_main_in(&mut tx, tenant, name).await?,
            lenses: store::follow_main_in(&mut tx, tenant, name).await?,
        };
        if !drawn.weights && drawn.lenses.is_empty() && own.same_definition(&template) {
            return Ok(Adopted::Unchanged);
        }
        ItemType::replace_own_in(&mut tx, tenant, &template).await?;
        // With the change, so that no search finds an item by the words of a
        // field the template limits to see.
        reindexed = crate::search::type_changed_in(&mut tx, tenant, &own, &template).await?;
        if !reindexed && drawn.weights {
            weights::changed_in(&mut tx, tenant, name).await?;
        }
        record_origin_in(
            &mut tx,
            tenant,
            TemplateKind::ItemType,
            name,
            &template.definition_sha256(),
            None,
        )
        .await?;
        let mut removed = crate::content::type_import::field_names(&own.settings);
        let had = removed.clone();
        removed.retain(|field| !fields.contains(field));
        fields.retain(|field| !had.contains(field));
        Adopted::Replaced {
            added: fields,
            removed,
        }
    };
    tx.commit().await?;
    crate::cache::generation::bump_tenant(
        crate::cache::generation::CacheKind::ContentTypes,
        tenant,
    );
    crate::cache::generation::bump_tenant(crate::cache::generation::CacheKind::Lenses, tenant);
    store::purge_lenses(tenant, name, &drawn.lenses);
    if reindexed {
        crate::search::reindexed(tenant);
    }
    site_roles::roles_changed(tenant);
    let (action, mut details) = match &done {
        Adopted::Replaced { added, removed } => (
            "update",
            serde_json::json!({ "name": name, "added": added, "removed": removed }),
        ),
        _ => ("create", serde_json::json!({ "name": name })),
    };
    drawn.tell(&mut details);
    let audit = AuditTrail::offline(pool.clone()).await;
    if let Some((comments, drawn)) = comments {
        let mut details = serde_json::json!({ "name": &comments });
        drawn.tell(&mut details);
        audit
            .record_on(tenant, "create", "item_type", &comments, None, details)
            .await;
    }
    audit
        .record_on(tenant, action, "item_type", name, None, details)
        .await;
    Ok(done)
}

/// Give the site `tenant` its own copy of the gather `template` and record its
/// origin, on `conn`: whether it was given one. One of the id the site has of its
/// own stays, unless `replace`.
async fn copy_gather_in(
    conn: &mut sqlx::PgConnection,
    tenant: Uuid,
    template: &GatherQuery,
    replace: bool,
) -> Result<bool> {
    let id = template.query_id.as_str();
    if !gathers::copy_template_in(conn, tenant, id, replace).await? {
        return Ok(false);
    }
    let sha256 = gathers::sha256(template);
    record_origin_in(conn, tenant, TemplateKind::Gather, id, &sha256, None).await?;
    Ok(true)
}

/// [`adopt`] for a gather.
async fn adopt_gather(pool: &PgPool, tenant: Uuid, id: &str, replace: bool) -> Result<Adopted> {
    if tenant == crate::models::tenant::DEFAULT_TENANT_ID {
        bail!("the templates are the main site's own, which has nothing to copy");
    }
    let mut tx = pool.begin().await?;
    // As for an item type: the side of the lock a site being made holds, then the
    // one a site's deletion does.
    sqlx::query("SELECT pg_advisory_xact_lock_shared(96, 2)")
        .execute(&mut *tx)
        .await
        .context("failed to wait for the gathers")?;
    ItemType::wait_for_site_deletions(&mut tx).await?;
    let Some(template) = gathers::templates_in(&mut tx, Some(id)).await?.pop() else {
        bail!(
            "the main site has no gather {id:?} to copy: one it wrote, or changed, with \
             \"Copy to new sites\" on, that a site can be served"
        );
    };
    let own = gathers::find_own(&mut *tx, tenant, id).await?;
    if let Some(own) = &own
        && (!replace || gathers::definition_of(&own.query) == gathers::definition_of(&template))
    {
        return Ok(Adopted::Unchanged);
    }
    for row in gathers::served_to(&mut *tx, tenant, None).await? {
        let other = row.parse()?;
        if other.query_id != id
            && let Some(taken) = AddressTaken::between(&template, &other)
        {
            bail!("{taken}");
        }
    }
    copy_gather_in(&mut tx, tenant, &template, true).await?;
    tx.commit().await?;
    crate::cache::generation::bump_tenant(crate::cache::generation::CacheKind::Gather, tenant);
    crate::edge_cache::purge([crate::edge_cache::tags::of_site_tag(tenant)]);

    let mut added = crate::routes::live::claimed_paths(&template);
    let (action, details, done) = match &own {
        None => (
            "create",
            serde_json::json!({ "name": id }),
            Adopted::Copied { holds: added },
        ),
        Some(own) => {
            let mut removed = crate::routes::live::claimed_paths(&own.query);
            let had = removed.clone();
            removed.retain(|path| !added.contains(path));
            added.retain(|path| !had.contains(path));
            (
                "update",
                serde_json::json!({ "name": id, "added": &added, "removed": &removed }),
                Adopted::Replaced { added, removed },
            )
        }
    };
    AuditTrail::offline(pool.clone())
        .await
        .record_on(tenant, action, "gather", id, None, details)
        .await;
    Ok(done)
}

/// A group type of the main site as a template: its row.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
struct GroupTypeTemplate {
    machine_name: String,
    label: String,
    config: serde_json::Value,
}

impl GroupTypeTemplate {
    /// The main site's group types, or the one named `name`, by name. Held, so
    /// that the copy is of each as it is when `conn` commits.
    async fn read_in(conn: &mut sqlx::PgConnection, name: Option<&str>) -> Result<Vec<Self>> {
        sqlx::query_as(
            "SELECT machine_name, label, config FROM group_type \
             WHERE tenant_id IS NULL AND ($1::text IS NULL OR machine_name = $1) \
             ORDER BY machine_name FOR SHARE",
        )
        .bind(name)
        .fetch_all(conn)
        .await
        .context("failed to read the main site's group types")
    }

    /// The row as a group type.
    fn parsed(&self) -> Result<GroupType> {
        parse_type(
            self.machine_name.clone(),
            self.label.clone(),
            self.config.clone(),
        )
    }

    /// SHA-256 of what the template holds, as its origin records it.
    fn sha256(&self) -> String {
        crate::canonical::sha256_hex(&serde_json::json!({
            "kind": TemplateKind::GroupType.as_str(),
            "machine_name": self.machine_name,
            "label": self.label,
            "config": self.config,
        }))
    }

    /// Write the template as the site `tenant`'s own group type, over the one it
    /// has, and record its origin, on `conn`.
    async fn copy_in(&self, conn: &mut sqlx::PgConnection, tenant: Uuid) -> Result<()> {
        sqlx::query(
            "INSERT INTO group_type (machine_name, label, config, created, changed, tenant_id) \
             VALUES ($1, $2, $3, EXTRACT(EPOCH FROM NOW())::BIGINT, \
                     EXTRACT(EPOCH FROM NOW())::BIGINT, $4) \
             ON CONFLICT (tenant_id, machine_name) WHERE tenant_id IS NOT NULL DO UPDATE \
             SET label = EXCLUDED.label, config = EXCLUDED.config, changed = EXCLUDED.changed",
        )
        .bind(&self.machine_name)
        .bind(&self.label)
        .bind(&self.config)
        .bind(tenant)
        .execute(&mut *conn)
        .await
        .context("failed to copy the group type")?;
        record_origin_in(
            conn,
            tenant,
            TemplateKind::GroupType,
            &self.machine_name,
            &self.sha256(),
            None,
        )
        .await
    }
}

/// The item types of `names` the site `tenant` lacks and the main site wrote,
/// copied on `conn`, each after the comment type it names: those copied, and what
/// came with each.
async fn copy_missing_item_types_in(
    conn: &mut sqlx::PgConnection,
    tenant: Uuid,
    names: impl Iterator<Item = &str>,
) -> Result<Vec<(String, Drawn)>> {
    let mut copied = Vec::new();
    for name in names {
        if ItemType::find_for(&mut *conn, tenant, name)
            .await?
            .is_some()
        {
            continue;
        }
        ItemType::wait_for_comments(conn, tenant, name).await?;
        let Some(row) = ItemType::hold_shared(conn, name)
            .await?
            .filter(|row| row.template)
        else {
            continue;
        };
        copied.extend(copy_comment_type_in(conn, tenant, &row.item_type).await?);
        if let Some(drawn) = copy_item_type_in(conn, tenant, &row.item_type).await? {
            copied.push((name.to_string(), drawn));
        }
    }
    Ok(copied)
}

/// [`adopt`] for a group type.
async fn adopt_group_type(
    pool: &PgPool,
    tenant: Uuid,
    name: &str,
    replace: bool,
) -> Result<Adopted> {
    if tenant == DEFAULT_TENANT_ID {
        bail!("the templates are the main site's own, which has nothing to copy");
    }
    let mut tx = pool.begin().await?;
    // As for an item type, which it may copy too.
    sqlx::query("SELECT pg_advisory_xact_lock_shared(96, 2)")
        .execute(&mut *tx)
        .await
        .context("failed to wait for the item types")?;
    ItemType::wait_for_site_deletions(&mut tx).await?;
    let Some(template) = GroupTypeTemplate::read_in(&mut tx, Some(name)).await?.pop() else {
        bail!("the main site has no group type {name:?} to copy");
    };
    let wanted = template.parsed()?;
    let own: Vec<GroupTypeTemplate> = sqlx::query_as(
        "SELECT machine_name, label, config FROM group_type \
         WHERE tenant_id = $1 ORDER BY machine_name FOR UPDATE",
    )
    .bind(tenant)
    .fetch_all(&mut *tx)
    .await
    .context("failed to read the site's group types")?;
    let (own, others): (Vec<_>, Vec<_>) = own.into_iter().partition(|t| t.machine_name == name);
    let own = own.first();
    if own.is_some_and(|own| !replace || *own == template) {
        return Ok(Adopted::Unchanged);
    }

    // It must fit the site, as a type its owner saves does.
    wanted.validate(&others.iter().map(|t| t.machine_name.clone()).collect())?;
    for other in &others {
        if other.parsed()?.content_type(name).is_some() {
            bail!(GroupError::ListedAsContent(
                name.to_string(),
                other.machine_name.clone()
            ));
        }
    }
    let holds = |t: &GroupType| -> Vec<String> {
        t.content_types
            .iter()
            .map(|c| c.item_type.clone())
            .collect()
    };
    let mut added = holds(&wanted);
    let mut removed = Vec::new();
    if let Some(own) = own {
        removed = holds(&own.parsed()?);
        let had = removed.clone();
        removed.retain(|t| !added.contains(t));
        added.retain(|t| !had.contains(t));
        if let Some(held) =
            crate::group::service::content_in_groups(&mut tx, tenant, name, &removed).await?
        {
            bail!(GroupError::ContentTypeInUse(held));
        }
    } else if sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (SELECT 1 FROM item WHERE type = $1 AND tenant_id = $2)",
    )
    .bind(name)
    .bind(tenant)
    .fetch_one(&mut *tx)
    .await
    .context("failed to look for the site's items of the name")?
    {
        bail!(
            "the site has content of a type of its own named {name:?}, which would become groups"
        );
    }

    let made_of = std::iter::once(name).chain(wanted.content_types.iter().map(|c| &*c.item_type));
    let item_types = copy_missing_item_types_in(&mut tx, tenant, made_of).await?;
    if ItemType::find_for(&mut *tx, tenant, name).await?.is_none() {
        bail!("neither the site nor the main site has an item type {name:?} for its groups");
    }
    template.copy_in(&mut tx, tenant).await?;
    if own.is_none() {
        crate::aggregate::media_uses::close_type(&mut tx, name, tenant).await?;
    }
    let done = match own {
        None => Adopted::Copied { holds: added },
        Some(_) => Adopted::Replaced { added, removed },
    };
    tx.commit().await?;

    let items = crate::search::index_queue::group_type_items(pool, name, tenant)
        .await
        .unwrap_or_else(|e| {
            tracing::warn!(error = %e, "failed to find a group type's items for the search index");
            Vec::new()
        });
    crate::group::service::announce_type(pool, name, &items).await;
    use crate::cache::generation::{CacheKind, bump_tenant};
    if !item_types.is_empty() {
        bump_tenant(CacheKind::ContentTypes, tenant);
        bump_tenant(CacheKind::Lenses, tenant);
        site_roles::roles_changed(tenant);
    }
    let audit = AuditTrail::offline(pool.clone()).await;
    for (item_type, drawn) in item_types {
        store::purge_lenses(tenant, &item_type, &drawn.lenses);
        let mut details = serde_json::json!({ "name": &item_type });
        drawn.tell(&mut details);
        audit
            .record_on(tenant, "create", "item_type", &item_type, None, details)
            .await;
    }
    let (action, details) = match &done {
        Adopted::Replaced { added, removed } => (
            "update",
            serde_json::json!({ "name": name, "added": added, "removed": removed }),
        ),
        _ => ("create", serde_json::json!({ "name": name })),
    };
    audit
        .record_on(tenant, action, "group_type", name, None, details)
        .await;
    Ok(done)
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
    let permissions = of_the_sites_fields(&mut tx, tenant, permissions).await?;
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
            holds: permissions.iter().map(|p| (*p).to_string()).collect(),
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
        let refused = TemplateKind::parse("text_format")
            .err()
            .map(|e| e.to_string());
        assert_eq!(
            refused.as_deref(),
            Some(
                "unknown template kind \"text_format\": the kinds are: role, item_type, \
                 group_type, category, gather"
            )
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
