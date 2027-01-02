//! Role and permission models.

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use uuid::Uuid;

/// Well-known role IDs.
pub mod well_known {
    use uuid::Uuid;

    /// Anonymous user role (assigned to unauthenticated users).
    pub const ANONYMOUS_ROLE_ID: Uuid = Uuid::from_u128(1);

    /// Authenticated user role (assigned to all logged-in users).
    pub const AUTHENTICATED_ROLE_ID: Uuid = Uuid::from_u128(2);

    /// The anonymous role's machine name: what kernel code, group role
    /// mappings, limits and budgets refer to it by. It never changes, whatever
    /// the role is called.
    pub const ANONYMOUS_MACHINE_NAME: &str = "anonymous";

    /// The authenticated role's machine name, as above.
    pub const AUTHENTICATED_MACHINE_NAME: &str = "authenticated";

    /// The anonymous role's label as the migration seeds it, which an
    /// administrator may change. Only ever shown, never matched.
    pub const ANONYMOUS_ROLE_LABEL: &str = "anonymous user";

    /// The authenticated role's label as the migration seeds it.
    pub const AUTHENTICATED_ROLE_LABEL: &str = "authenticated user";

    /// The machine name of the `system` role the background service account
    /// holds, as the migration seeds it.
    pub const SYSTEM_MACHINE_NAME: &str = "system";
}

/// Permissions the kernel itself defines.
///
/// The single list both the permission grid at `/admin/people/permissions` and
/// `config import` validate against. It lives here rather than in the admin route
/// module because it is not a property of that screen: a role's permissions are
/// now also writable from a config file, and two consumers reading two lists is
/// how they drift.
///
/// **This is not every valid permission.** A plugin declares its own through
/// `tap_perm`, which the kernel dispatches at boot and stores in
/// `plugin_permission`; the grid renders those beside these and config-import
/// validation accepts them. What is already granted in `role_permissions` stays
/// valid too, which covers a site whose plugin is currently disabled, and the
/// seeded `authenticated user` role is the proof that the sets differ: it holds
/// `view own profile`, which is not here.
pub const KERNEL_PERMISSIONS: &[&str] = &[
    "administer site",
    // Use the site while maintenance mode answers everyone else 503
    // (`middleware::maintenance`). An administrator holds it implicitly.
    "bypass maintenance mode",
    // Admission to `/admin`, and nothing more. It sits beside `administer site`
    // because it is the other site-wide permission, and it is deliberately the
    // weaker of the two: it opens the door to the administration section and
    // confers no authority inside it. Every screen there still asks for its own
    // permission.
    "access administration pages",
    "access content",
    // Skip group rules (B298a): see grouped content as site access alone
    // would. A migration grants it to every role holding `administer site`;
    // an administrator holds it implicitly.
    "bypass group access",
    // `/search` and the JSON search (B160). Drupal's permission of the same
    // name, so a migrated site can withhold search from a role. A migration
    // grants it to every role that held `access content`, so an existing site
    // searches as before.
    "search content",
    // No `create content`: who may create an item is decided per type, by
    // `create {type} content` alone ([`RETIRED_CREATE_CONTENT`]).
    "edit own content",
    "edit any content",
    // Whether an item is published. Site-wide, like the three above it: it is
    // one authority over what the site shows the world, and a per-type split
    // would need a permission per type a plugin declares. A migration grants it
    // once to every role that could already create or edit content, so no
    // existing site loses the ability to publish on upgrade; nothing implies it
    // afterwards.
    "publish content",
    // Compose an item's layout with the page builder: the editor on the item
    // form, its component list and preview, and any write that changes a page
    // builder field (`content::page_builder::may_edit_layout`). The kernel
    // enforces it whether or not `trovato_page_builder` is enabled. A
    // migration grants it once to every role that could already create or
    // edit content; nothing implies it afterwards.
    "use page builder",
    // An item's author and authored on time, and its promote and sticky flags
    // whatever else the user holds. Without it an editor's item is always
    // their own, dated when they made it. Granted by no migration; an
    // administrator holds it implicitly.
    "administer content",
    "delete own content",
    "delete any content",
    // An author reads their own unpublished items (Drupal's permission of
    // the same name). Granted by no migration; an administrator holds it
    // implicitly. See `content::item_service::VIEW_OWN_UNPUBLISHED`.
    "view own unpublished content",
    // An item's revision history, its past revisions and a comparison of two,
    // for a user who may view the item but not edit it (an editor sees the
    // history through their edit access already). Drupal's permission of the
    // same name, so a migrated role keeps it. Granted by no migration.
    "view revisions",
    // Delete a past revision of an item the user may delete. The current
    // revision is never deleted. Granted by no migration.
    "delete revisions",
    // How long an item is kept: it is deleted that many days after it was
    // created (B385b). Granted by no migration; an administrator holds it
    // implicitly. A member's own default needs no permission.
    "set item retention",
    // See an item's view count ("N reads") when the site counts views
    // (B160, `content::view_counter`). Drupal's statistics permission of the
    // same name. Granted by no migration.
    "view post access counter",
    // A site's own mail log, `/admin/mail` (BG18): what the outbox sent for
    // the site the request is for, to a member of that site (`user_tenant`).
    // The network's log and suppression list stay `administer site`. Granted
    // by no migration.
    "view own site mail",
    // Add and remove a site's members and the roles they hold there (hosted
    // tenancy part 8, `services::site_roles`): what a site's owner role
    // holds. Granted by no migration.
    "administer site members",
    // A site's own item types, gathers and text formats (hosted tenancy part 9):
    // what a site's owner role holds to define and edit the site's own, never
    // a network definition, which stays `administer site`. Granted by no
    // migration but the site owner seeding.
    "administer site item types",
    "administer site gathers",
    "administer site text formats",
    // A site's own group types and their roles on the site's own host, the
    // `trovato_groups` type screens (BG65): what a site's owner role holds.
    // Each type it adds gets the site's own item type; a network group type
    // stays `administer group types`. Granted by a migration to every site's
    // owner, and by the site owner seeding.
    "administer site group types",
    // Enable and disable, on the site, the catalogue plugins offered to sites
    // (hosted tenancy part 10, `plugin::site_plugins`). Never install,
    // upgrade or remove plugin code, which stays the operator's. Granted by
    // no migration but the site owner seeding.
    "administer site plugins",
    // A site's own settings on the site's own host (BG146,
    // `services::site_settings`): its name, slogan, email address for
    // replies, front page and llms.txt text, and nothing of the network's.
    // Granted by a migration to every site's owner, and by the site owner
    // seeding.
    "administer site settings",
    // A site's own tiles on the site's own host (BG151,
    // `services::tile_edit`). Granted by a migration to every site's owner,
    // and by the site owner seeding. The tiles of the network and of a single
    // site stay `administer site`'s.
    "administer site tiles",
    // A site's own menus on the site's own host (BG79, `services::site_menu`),
    // granted as the tiles' permission is.
    "administer site menus",
    // A site's own audit trail and tool invocations on the site's own host
    // (BG57s26, `/admin/reports/audit` and `/admin/reports/tools`), granted as
    // the tiles' permission is.
    "view site audit trail",
    // A site's own stages on the site's own host (BG57s9, `crate::stage`): make,
    // name, order and delete them, and choose where new content lands. Granted as
    // the tiles' permission is, with `use stages` and `publish stages`.
    "administer site stages",
    // The menus of the network's own site and of a single site (BG100). A
    // migration grants it to every role there holding `administer site`,
    // which opened them before.
    "administer menus",
    // Content moderation (B158, `content::moderation`): one permission per
    // Content moderation (B158, B301, `content::moderation`): the latest
    // moderated content list. Granted by no migration; an administrator
    // holds it implicitly. The transition permissions themselves
    // (`use <workflow> transition <id>`) are not here: they are derived from
    // the stored `moderation.workflows` variable, one per transition of every
    // workflow a site has defined, the same way a text format's `use
    // <format>` permission is (`routes::admin_user::grid_permissions`,
    // `config_storage::yaml::known_permissions`).
    "view latest version",
    // `/admin/content` without `edit any content`: the list of what the viewer
    // may see, with Edit and Delete where the item allows them. Drupal's
    // permission of the same name, for authors (B156). Granted by no
    // migration; an administrator holds it implicitly.
    "access content overview",
    // `/admin/reports/log` without `administer site`, as Drupal's permission of
    // the same name opens its recent log messages (B156).
    "access site reports",
    // Review, apply and reject the proposals other people and agents made:
    // `/admin/proposals`. Applying still checks the tool's own permission as the
    // person applying (B419b). Granted by no migration; an administrator holds
    // it implicitly.
    "apply proposals",
    // Read a stage other than Live: switch the session's active stage, and see
    // it (with Live beneath it) in search, gathers and aliases. Granted to no
    // role by any migration; an administrator holds it implicitly. See
    // `routes::helpers::read_stages`.
    "use stages",
    // Review what publishing a stage will change, publish it, and discard
    // entries from it (B429; `stage::review`). Listing stages needs `use
    // stages`; this one does not imply it. A migration grants it to every
    // role holding `administer site`; an administrator holds it implicitly.
    "publish stages",
    "access user profiles",
    "administer users",
    // `/admin/people/rules`: the username, email and address rules that
    // registration and sign in check (B108). Granted by no migration; an
    // administrator holds it implicitly.
    "administer access rules",
    "administer categories",
    // The terms of a site category without `administer categories`: add,
    // edit or delete a term, and see the term list to find it. The category
    // itself stays with `administer categories`. Drupal's per-category
    // "create terms in X" (edit, delete) is imported as these (B156).
    "create category terms",
    "edit category terms",
    "delete category terms",
    "access files",
    "administer files",
    // `/admin/config/formats`: which tags each text format allows and which
    // roles may use it (B108). Granted by no migration; an administrator holds
    // it implicitly. A stored format's own `use <format>` permission is listed
    // on the grid beside these (`content::text_format`).
    "administer text formats",
    // `/admin/appearance`: the default and admin themes (B108). Granted by no
    // migration; an administrator holds it implicitly.
    "administer themes",
    // `/admin/config/performance`: drop every cached copy on every server,
    // as `trovato cache clear` does (B161). Drupal keeps this under
    // "administer site configuration"; `administer site` still opens it.
    // Granted by no migration; an administrator holds it implicitly.
    "clear caches",
    // `/admin/reports/timers` (B278): see every precise timer, and pause,
    // resume, run, cancel or reschedule one, and set the throttles. A
    // migration grants both to every role holding `administer site`.
    "view timers",
    "administer timers",
    // Run cron now from `/admin/reports/cron` (B161). `administer site`
    // still does too. Granted by no migration; an administrator holds it
    // implicitly.
    "run cron",
    // `/admin/config/languages`: add, edit, order and delete languages and
    // choose whether the default language is prefixed (B161). Drupal's
    // permission of the same name. Granted by no migration; an administrator
    // holds it implicitly.
    "administer languages",
    "use filtered_html",
    "use full_html",
    "use markdown",
    "use ai",
    "use ai chat",
    "use ai assistant",
    "use ai embeddings",
    "use ai image generation",
    "configure ai",
    "view ai usage",
];

/// The general permission to create content, which decided nothing the per
/// type permissions do not decide and was dropped from every role (B656).
/// Nothing reads it, so a grant of it is refused ([`refuse_retired`]). The
/// group permission of the same name (`crate::group`) is another thing.
pub const RETIRED_CREATE_CONTENT: &str = "create content";

/// A grant refused because the permission is [`RETIRED_CREATE_CONTENT`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error(
    "\"create content\" is not a permission: who may create content is decided for each \
     content type. Give \"create {{type}} content\" for each type instead, such as \
     \"create page content\""
)]
pub struct RetiredPermission;

/// Refuse a grant of a permission that decides nothing any more.
///
/// # Errors
///
/// [`RetiredPermission`] for [`RETIRED_CREATE_CONTENT`].
pub fn refuse_retired(permission: &str) -> std::result::Result<(), RetiredPermission> {
    if permission == RETIRED_CREATE_CONTENT {
        return Err(RetiredPermission);
    }
    Ok(())
}

/// Permissions no site role ever holds (hosted tenancy part 8): what reaches
/// the network's shared definitions (item types, gathers, text formats,
/// plugins, access rules, themes and templates, languages), every
/// account on the network, or the running install. Refused when granted to a
/// site's own role, and dropped from what any assignment on a site grants, so
/// a site role named anything holds none of them.
///
/// `use <format>` permissions are listed separately: a site role may use
/// only the formats in [`SITE_USABLE_FORMAT_PERMISSIONS`], never an
/// unfiltered one.
pub const NETWORK_ONLY_PERMISSIONS: &[&str] = &[
    "administer site",
    "administer site configuration",
    "access site reports",
    "bypass maintenance mode",
    "administer content",
    "administer content types",
    // The network's group types, which reach every site: a site's own types
    // are `administer site group types` (BG65).
    "administer group types",
    "administer gathers",
    // A site's own menus are `administer site menus` (BG100).
    "administer menus",
    "administer text formats",
    "administer themes",
    "administer templates",
    "administer plugins",
    "administer access rules",
    "administer users",
    "access user profiles",
    "administer languages",
    "administer locale",
    "administer image styles",
    "administer oauth clients",
    "administer external login",
    "administer webhooks",
    "administer captcha",
    "administer seo",
    "apply proposals",
    "clear caches",
    "run cron",
    "view timers",
    "administer timers",
    "view audit log",
    "view pii",
];

/// The `use ...` permissions a site role may hold. Every other permission
/// starting `use ` (an unfiltered text format such as `use full_html`, or a
/// format the network adds later) is network only.
pub const SITE_USABLE_FORMAT_PERMISSIONS: &[&str] = &[
    "use filtered_html",
    // No text format's permission: a format named `ai` has another one
    // (`text_format::permission_for`). Every name below has a space, which no
    // format's machine name has.
    "use ai",
    "use ai chat",
    "use ai assistant",
    "use ai embeddings",
    "use ai image generation",
    "use block editor",
    "use page builder",
    // Reading the stages of its own site (BG57s9).
    "use stages",
];

/// The permissions a site alone decides about. Its own roles may hold them, and only
/// its own roles give them there, so a grant of the network's (its implicit roles',
/// or a network role an account holds) never reaches a hosted site, and a new site's
/// roles are not given them from the network's.
///
/// - Those that spend or show its AI: each site pays for its own. Until the owner
///   grants them, the site's administrators alone hold them.
/// - Those that open its stages (BG57s9), with text nobody outside may read yet. Its
///   `owner` role is made with them.
pub const SITE_CHOSEN_PERMISSIONS: &[&str] = &[
    "use ai",
    "configure ai",
    "view ai usage",
    "use stages",
    "publish stages",
    "administer site stages",
];

/// Whether an account's own network role gives `permission` on a hosted site
/// too: everything it grants but [`SITE_CHOSEN_PERMISSIONS`].
pub fn network_role_reaches_sites(permission: &str) -> bool {
    !SITE_CHOSEN_PERMISSIONS.contains(&permission)
}

/// Whether a new site's `anonymous user`, `authenticated user` and `system`
/// roles are given `permission` when the network's hold it: what a site role
/// may hold, but for [`SITE_CHOSEN_PERMISSIONS`]. The database function
/// `site_implicit_role_may_hold` says the same.
pub fn copied_to_new_sites(permission: &str) -> bool {
    !is_network_only(permission) && network_role_reaches_sites(permission)
}

/// The site permission that administers a site's own group types on the
/// site's own host (BG65), where [`ADMINISTER_GROUP_TYPES`] opens nothing.
pub const ADMINISTER_SITE_GROUP_TYPES: &str = "administer site group types";

/// The network permission that administers the network's group types, on
/// the network host and on a single site. Network only: a network group
/// type reaches every site.
pub const ADMINISTER_GROUP_TYPES: &str = "administer group types";

/// The permission that opens a site's own audit trail and tool invocations on
/// the site's own host (BG57s26), where [`VIEW_AUDIT_LOG`] opens nothing.
pub const VIEW_SITE_AUDIT_TRAIL: &str = "view site audit trail";

/// The audit log plugin's permission: every site's rows, on the network host
/// and on a single site. Network only.
pub const VIEW_AUDIT_LOG: &str = "view audit log";

/// The network permissions whose work a site does on its own host under a
/// site permission of its own: on a site's own host a gate naming the first
/// is decided by the second ([`permission_here`]).
pub const SITE_COUNTERPARTS: &[(&str, &str)] = &[
    (ADMINISTER_GROUP_TYPES, ADMINISTER_SITE_GROUP_TYPES),
    (VIEW_AUDIT_LOG, VIEW_SITE_AUDIT_TRAIL),
];

/// The permission that decides a gate naming `permission` in the current
/// scope: on a site's own host, the site counterpart of a network
/// permission in [`SITE_COUNTERPARTS`]; anywhere else (the network host, a
/// single site, outside a request) `permission` itself. What a plugin's
/// route and admin link declared as one permission mean on each kind of
/// host: `trovato_groups` gates its type screens on `administer group
/// types`, which a site's owner never holds, and on the site's host they
/// open for `administer site group types`.
pub fn permission_here(permission: &str) -> &str {
    let on_site = crate::tenant_scope::site_host_tenant()
        .is_some_and(|site| site != crate::models::tenant::DEFAULT_TENANT_ID);
    if !on_site {
        return permission;
    }
    SITE_COUNTERPARTS
        .iter()
        .find(|(network, _)| *network == permission)
        .map_or(permission, |(_, site)| site)
}

/// Whether `user` holds `permission` as a gate naming it decides here: the
/// one answer every gate a plugin declares gets (its routes, menu links and
/// admin links) and that `current-user-has-permission` gives the plugin, so
/// a plugin's own check never disagrees with the gate that admitted the
/// request. [`permission_here`] chooses the permission; `can` decides it.
pub fn holds_here(user: &crate::tap::UserContext, permission: &str) -> bool {
    user.can(permission_here(permission))
}

/// The site permissions that had another name before a hosted site was called
/// a site (migration `20261231003100`), by their current names. The old name
/// is the current one with the word `site` replaced.
pub const RENAMED_SITE_PERMISSIONS: &[&str] = &[
    "administer site gathers",
    "administer site item types",
    "administer site members",
    "administer site plugins",
    "administer site text formats",
    "view own site mail",
];

/// The current name of `permission` when it is the old name of one of
/// [`RENAMED_SITE_PERMISSIONS`]: no grant may be stored under an old name,
/// which nothing checks.
pub fn renamed_site_permission(permission: &str) -> Option<&'static str> {
    RENAMED_SITE_PERMISSIONS
        .iter()
        .copied()
        .find(|current| current.replacen("site", "blog", 1) == permission)
}

/// Whether `permission` is one no site role holds
/// ([`NETWORK_ONLY_PERMISSIONS`], or a `use ...` permission outside
/// [`SITE_USABLE_FORMAT_PERMISSIONS`] that is not one of the editorial
/// workflow's transitions, which act on the site's own content).
pub fn is_network_only(permission: &str) -> bool {
    NETWORK_ONLY_PERMISSIONS.contains(&permission)
        || (permission.starts_with("use ")
            && !permission.starts_with("use editorial transition ")
            && !SITE_USABLE_FORMAT_PERMISSIONS.contains(&permission))
}

/// Whether `permission` is `use <format>` for a text format `site` owns, the
/// one `use ...` permission outside the network's list a site role may hold.
pub fn is_site_format_permission(site: Uuid, permission: &str) -> bool {
    // A format named like another permission (`ai`, `stages`) never makes
    // that permission the site's to hold.
    !NETWORK_ONLY_PERMISSIONS.contains(&permission)
        && !KERNEL_PERMISSIONS.contains(&permission)
        && permission
            .strip_prefix("use text format ")
            .or_else(|| permission.strip_prefix("use "))
            .is_some_and(|format| {
                use crate::content::text_format;
                text_format::permission_for(format).as_deref() == Some(permission)
                    && text_format::site_owns(site, format)
            })
}

/// Whether a role of `site` may hold `permission`: anything that is not network
/// only, and `use <format>` for a format the site owns.
pub fn site_role_may_hold(site: Uuid, permission: &str) -> bool {
    !is_network_only(permission) || is_site_format_permission(site, permission)
}

/// Whether a grant of one of the implicit roles holds on the site `tenant`'s
/// own host: from the network's role (`from_network`) only a network only
/// permission, which no site role may hold; from the site's own role only
/// what a site role may hold (BG52b).
pub fn implicit_grant_holds_on_site(from_network: bool, tenant: Uuid, permission: &str) -> bool {
    if from_network {
        is_network_only(permission)
    } else {
        site_role_may_hold(tenant, permission)
    }
}

/// A user's assignments on one site: the names of the roles assigned there
/// and the permissions they grant, network only permissions already removed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SiteAssignments {
    /// The machine names of the site's own roles the user holds there.
    pub roles: Vec<String>,
    /// Whether one of the roles assigned there has `is_admin`: the user then
    /// holds every permission on this site, and on no other.
    pub is_admin: bool,
    /// What the roles grant on the site, never a network only permission.
    pub permissions: Vec<String>,
}

/// The permissions to add and to remove to make `current` equal `desired`.
///
/// Pulled out as a pure function so the set arithmetic is testable without a
/// database. The two tests that used to cover it reimplemented it in their own
/// bodies, which meant they passed whatever the real code did.
pub fn permission_diff(current: &[String], desired: &[String]) -> (Vec<String>, Vec<String>) {
    let current_set: std::collections::HashSet<&str> = current.iter().map(String::as_str).collect();
    let desired_set: std::collections::HashSet<&str> = desired.iter().map(String::as_str).collect();

    // Sorted so the work, and any log of it, is deterministic.
    let mut to_add: Vec<String> = desired_set
        .difference(&current_set)
        .map(|p| (*p).to_string())
        .collect();
    let mut to_remove: Vec<String> = current_set
        .difference(&desired_set)
        .map(|p| (*p).to_string())
        .collect();
    to_add.sort();
    to_remove.sort();

    (to_add, to_remove)
}

/// The grants one write actually changed: what it added and what it took
/// away, each as the statement that made the change found it. A grant another
/// transaction made or revoked meanwhile is in neither list.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GrantDiff {
    pub granted: Vec<String>,
    pub revoked: Vec<String>,
}

impl GrantDiff {
    /// Whether the write changed nothing.
    pub fn is_empty(&self) -> bool {
        self.granted.is_empty() && self.revoked.is_empty()
    }
}

/// The longest a machine name may be.
pub const MACHINE_NAME_MAX: usize = 64;

/// Whether `name` is a well formed role machine name: lowercase letters,
/// digits and underscores, starting with a letter or digit, at most
/// [`MACHINE_NAME_MAX`] long.
pub fn is_valid_machine_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MACHINE_NAME_MAX
        && name.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// A label as a machine name: lowercased, every run of other characters one
/// underscore, none at either end. The database applies the same rule
/// (`role_machine_name_slug`) to a role inserted without one, except for a
/// label with no letter or digit: this returns an empty string, so the admin
/// form and a config import ask for a name, while the database falls back to
/// `role` for code that inserts a role directly.
pub fn machine_name_from_label(label: &str) -> String {
    let mut out = String::new();
    for c in label.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            out.push(c);
        } else if !out.ends_with('_') && !out.is_empty() {
            out.push('_');
        }
    }
    // Room for a numeric suffix within [`MACHINE_NAME_MAX`].
    out.truncate(56);
    out.trim_end_matches('_').to_string()
}

/// The machine name a stored reference to a role means. A machine name is
/// itself; the two implicit roles' names from before machine names
/// (`anonymous user`, `authenticated user`) are `anonymous` and
/// `authenticated`; any other name is read as a label and folded the way the
/// migration derived machine names ([`machine_name_from_label`]). Applied where
/// a caller hands the kernel a role reference to store (a group type's site
/// roles), so a plugin or a file written against the old names keeps mapping
/// the role it meant instead of silently mapping none.
pub fn machine_name_of_reference(name: &str) -> String {
    if is_valid_machine_name(name) {
        return name.to_string();
    }
    let trimmed = name.trim();
    if trimmed.eq_ignore_ascii_case(well_known::ANONYMOUS_ROLE_LABEL) {
        return well_known::ANONYMOUS_MACHINE_NAME.to_string();
    }
    if trimmed.eq_ignore_ascii_case(well_known::AUTHENTICATED_ROLE_LABEL) {
        return well_known::AUTHENTICATED_MACHINE_NAME.to_string();
    }
    machine_name_from_label(trimmed)
}

/// Whether a role made now requires a second factor of whoever holds it when
/// whoever makes it does not say (B676). Every way of making a role asks this:
/// the role form and tools, a site's creation, `trovato site role add`, a
/// config import and the installer.
///
/// A role with the every permission setting (`is_admin`: the network's
/// administrators, a site's owners) always does. Any other role a person makes
/// does too, except the two that everybody holds or nobody signs in as
/// (`authenticated`, `anonymous`) and `system`, which background work holds.
/// The roles a site is `seeded` with for its members (its authors and
/// moderators) do not: they are what ordinary members of a new site get.
pub fn requires_factor_by_default(machine_name: &str, is_admin: bool, seeded: bool) -> bool {
    is_admin
        || (!seeded
            && !matches!(
                machine_name,
                well_known::ANONYMOUS_MACHINE_NAME
                    | well_known::AUTHENTICATED_MACHINE_NAME
                    | well_known::SYSTEM_MACHINE_NAME
            ))
}

/// Why the second factor setting is refused on `anonymous`.
pub const ANONYMOUS_NO_FACTOR: &str =
    "Nobody signs in as the anonymous role, so it cannot require a second factor.";

/// Role record.
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct Role {
    pub id: Uuid,
    /// The role's machine name: lowercase letters, digits and underscores,
    /// unique among the network's roles (and among a site's own), fixed once
    /// the role exists. Every reference to a role (a group rule's site roles,
    /// an upload limit, an AI budget, a rate limit, a config file) names it by
    /// this and never by the label. A config file written before machine names
    /// existed omits it, and one is derived from the label on import.
    #[serde(default)]
    #[sqlx(default)]
    pub machine_name: String,
    /// The label: what a person reads, free to change. Stored in the `name`
    /// column and written as `label` in a config file (`name` is read as an
    /// alias, for files from before machine names).
    #[serde(rename = "label", alias = "name")]
    pub name: String,
    /// Defaults to the time of deserialization, so a hand-written config file
    /// may omit it the way it may for every other config entity.
    #[serde(default = "Utc::now")]
    pub created: DateTime<Utc>,
    /// Whether holding this role grants every permission, as Drupal's role
    /// property of the same name does. The one way a user holds every
    /// permission: no account is special by a flag or an id. A network role
    /// with it grants nothing on a site's host; a site's own role with it
    /// grants everything on that site only.
    #[serde(default)]
    #[sqlx(default)]
    pub is_admin: bool,
    /// Whether an account that holds this role must have a second factor
    /// (B353), read at sign in by [`Self::second_factor_required`]. `None`
    /// only in a config file that does not say, such as one from before the
    /// setting: importing it keeps what is stored, because a file that never
    /// heard of a protection must not take it off. Every query that reads a
    /// role names the column; one that forgets it fails rather than answering
    /// "not required".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requires_second_factor: Option<bool>,
    /// Whether that requirement came by default (B676): from the migration
    /// that made it the default, or because the role was made with it, rather
    /// than ticked by hand on a role that did not have it. Read where it is
    /// selected, `false` where it is not. Never part of a config file.
    #[serde(skip)]
    #[sqlx(default)]
    pub second_factor_by_default: bool,
    /// The site a site's own role belongs to (hosted tenancy part 8), `None`
    /// for a network role. Never part of a config file: a site's role is the
    /// site's, not configuration.
    #[serde(skip)]
    #[sqlx(default)]
    pub tenant_id: Option<Uuid>,
}

impl Role {
    /// Find a network role by ID. A site's own role (hosted tenancy part 8)
    /// is not found here: it is reached through
    /// [`crate::services::site_roles`] only.
    pub async fn find_by_id<'e, E: sqlx::PgExecutor<'e>>(
        pool: E,
        id: Uuid,
    ) -> Result<Option<Self>> {
        let role = sqlx::query_as::<_, Role>(
            "SELECT id, machine_name, name, created, is_admin, requires_second_factor, \
             second_factor_by_default FROM roles \
             WHERE id = $1 AND tenant_id IS NULL",
        )
        .bind(id)
        .fetch_optional(pool)
        .await
        .context("failed to fetch role by id")?;

        Ok(role)
    }

    /// Find a network role by its machine name (never a site's own role).
    pub async fn find_by_machine_name<'e, E: sqlx::PgExecutor<'e>>(
        pool: E,
        machine_name: &str,
    ) -> Result<Option<Self>> {
        let role = sqlx::query_as::<_, Role>(
            "SELECT id, machine_name, name, created, is_admin, requires_second_factor, \
             second_factor_by_default FROM roles \
             WHERE machine_name = $1 AND tenant_id IS NULL",
        )
        .bind(machine_name)
        .fetch_optional(pool)
        .await
        .context("failed to fetch role by machine name")?;

        Ok(role)
    }

    /// Find a network role by its label (never a site's own role). A label
    /// is for people: it is how a duplicate label is refused, never how a
    /// role is referred to.
    pub async fn find_by_name(pool: &PgPool, name: &str) -> Result<Option<Self>> {
        let role = sqlx::query_as::<_, Role>(
            "SELECT id, machine_name, name, created, is_admin, requires_second_factor, \
             second_factor_by_default FROM roles \
             WHERE name = $1 AND tenant_id IS NULL",
        )
        .bind(name)
        .fetch_optional(pool)
        .await
        .context("failed to fetch role by name")?;

        Ok(role)
    }

    /// List the network's roles: every role but the sites' own.
    pub async fn list(pool: &PgPool) -> Result<Vec<Self>> {
        // The statement is the one it always was (the performance fixture
        // pins its text); the sites' own roles are left out here.
        let roles = sqlx::query_as::<_, Role>("SELECT * FROM roles ORDER BY name")
            .fetch_all(pool)
            .await
            .context("failed to list roles")?;

        Ok(roles
            .into_iter()
            .filter(|role| role.tenant_id.is_none())
            .collect())
    }

    /// Create a role from its label; the database derives its machine name
    /// from the label, made unique with a numeric suffix when the name is
    /// taken. Use [`Self::create_with_machine_name`] to choose it.
    pub async fn create<'e, E: sqlx::PgExecutor<'e>>(pool: E, name: &str) -> Result<Self> {
        let id = Uuid::now_v7();

        let role =
            sqlx::query_as::<_, Role>("INSERT INTO roles (id, name) VALUES ($1, $2) RETURNING *")
                .bind(id)
                .bind(name)
                .fetch_one(pool)
                .await
                .context("failed to create role")?;

        Ok(role)
    }

    /// Set whether a role grants every permission. The caller holds the last
    /// administrator guard ([`AdminGuard`]) around it.
    pub async fn set_is_admin<'e, E: sqlx::PgExecutor<'e>>(
        pool: E,
        id: Uuid,
        is_admin: bool,
    ) -> Result<Option<Self>> {
        sqlx::query_as::<_, Role>(
            "UPDATE roles SET is_admin = $1 WHERE id = $2 AND tenant_id IS NULL RETURNING *",
        )
        .bind(is_admin)
        .bind(id)
        .fetch_optional(pool)
        .await
        .context("failed to set the administrator property of a role")
    }

    /// Whether the role requires a second factor.
    pub fn requires_factor(&self) -> bool {
        self.requires_second_factor.unwrap_or(false)
    }

    /// Set whether a network role requires a second factor of whoever holds
    /// it. Refused for `anonymous`, which nobody signs in as.
    pub async fn set_requires_second_factor<'e, E: sqlx::PgExecutor<'e>>(
        pool: E,
        id: Uuid,
        required: bool,
    ) -> Result<Option<Self>> {
        anyhow::ensure!(
            !(required && id == well_known::ANONYMOUS_ROLE_ID),
            "{ANONYMOUS_NO_FACTOR}"
        );
        // Set by hand, so not by default ([`Self::require_factor_by_default`]).
        sqlx::query_as::<_, Role>(
            "UPDATE roles SET requires_second_factor = $1, second_factor_by_default = FALSE \
             WHERE id = $2 AND tenant_id IS NULL RETURNING *",
        )
        .bind(required)
        .bind(id)
        .fetch_optional(pool)
        .await
        .context("failed to set whether a role requires a second factor")
    }

    /// Make the role `id`, the network's or a site's, require a second factor
    /// by default (B676): what a role made with the requirement gets, and the
    /// migration gave the roles that had it from then on. On a server where
    /// nobody could set a factor up such a requirement holds nobody
    /// ([`Self::second_factor_required`]). Refused for `anonymous`.
    pub async fn require_factor_by_default<'e, E: sqlx::PgExecutor<'e>>(
        pool: E,
        id: Uuid,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE roles SET requires_second_factor = TRUE, second_factor_by_default = TRUE \
             WHERE id = $1 AND id <> $2 AND machine_name IS DISTINCT FROM $3",
        )
        .bind(id)
        .bind(well_known::ANONYMOUS_ROLE_ID)
        .bind(well_known::ANONYMOUS_MACHINE_NAME)
        .execute(pool)
        .await
        .context("failed to require a second factor of a role by default")?;
        Ok(())
    }

    /// Whether a role of the network, or of `tenant`, requires a second factor
    /// by default (B676), which a server where nobody could set one up does
    /// not ask for: what its warnings say.
    ///
    /// # Errors
    ///
    /// When the roles cannot be read.
    pub async fn any_factor_by_default<'e, E: sqlx::PgExecutor<'e>>(
        pool: E,
        tenant: Uuid,
    ) -> Result<bool> {
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM roles WHERE requires_second_factor \
             AND second_factor_by_default AND (tenant_id IS NULL OR tenant_id = $1))",
        )
        .bind(tenant)
        .fetch_one(pool)
        .await
        .context("failed to read whether a role requires a second factor by default")
    }

    /// Whether any role the account `user_id` of `tenant` holds requires a
    /// second factor: a network role it is assigned, a role of `tenant`'s own
    /// it is assigned there as an active member, or the role every signed in
    /// account holds there, which is the network's `authenticated` on the
    /// network and a hosted site's own on that site, as its permissions are
    /// read ([`Self::site_assignments`]). One statement.
    ///
    /// A requirement that came by default (B676) counts only when
    /// `defaults_hold`: where somebody could set a factor up. One ticked by
    /// hand always counts.
    ///
    /// # Errors
    ///
    /// When the roles cannot be read: the caller must not take that for "no".
    pub async fn second_factor_required<'e, E: sqlx::PgExecutor<'e>>(
        pool: E,
        user_id: Uuid,
        tenant: Uuid,
        defaults_hold: bool,
    ) -> Result<bool> {
        sqlx::query_scalar(
            r#"
            SELECT EXISTS (
                SELECT 1 FROM roles r
                WHERE r.requires_second_factor
                  AND ($6 OR NOT r.second_factor_by_default) AND (
                    (r.tenant_id IS NULL AND r.id IN (
                        SELECT ur.role_id FROM user_roles ur WHERE ur.user_id = $1))
                    OR (r.tenant_id = $2 AND r.id IN (
                        SELECT utr.role_id FROM user_tenant_role utr
                        JOIN user_tenant ut
                          ON ut.user_id = utr.user_id AND ut.tenant_id = utr.tenant_id
                             AND ut.is_active
                        WHERE utr.user_id = $1 AND utr.tenant_id = $2))
                    OR (r.id = $3 AND $2 = $5)
                    OR (r.tenant_id = $2 AND r.machine_name = $4)
                )
            )
            "#,
        )
        .bind(user_id)
        .bind(tenant)
        .bind(well_known::AUTHENTICATED_ROLE_ID)
        .bind(well_known::AUTHENTICATED_MACHINE_NAME)
        .bind(crate::models::tenant::DEFAULT_TENANT_ID)
        .bind(defaults_hold)
        .fetch_one(pool)
        .await
        .context("failed to read whether a role requires a second factor")
    }

    /// Create a role with the machine name given, which must be well formed
    /// ([`is_valid_machine_name`]) and unused among the network's roles. It
    /// is the role's for good.
    pub async fn create_with_machine_name<'e, E: sqlx::PgExecutor<'e>>(
        pool: E,
        machine_name: &str,
        label: &str,
    ) -> Result<Self> {
        anyhow::ensure!(
            is_valid_machine_name(machine_name),
            "a role's machine name is lowercase letters, digits and underscores"
        );
        let id = Uuid::now_v7();

        let role = sqlx::query_as::<_, Role>(
            "INSERT INTO roles (id, machine_name, name) VALUES ($1, $2, $3) RETURNING *",
        )
        .bind(id)
        .bind(machine_name)
        .bind(label)
        .fetch_one(pool)
        .await
        .context("failed to create role")?;

        Ok(role)
    }

    /// Change a role's label. Its machine name is not an argument and is not
    /// written: nothing that refers to the role reads the label.
    pub async fn update<'e, E: sqlx::PgExecutor<'e>>(
        pool: E,
        id: Uuid,
        name: &str,
    ) -> Result<Option<Self>> {
        let result = sqlx::query_as::<_, Role>(
            "UPDATE roles SET name = $1 WHERE id = $2 AND tenant_id IS NULL RETURNING *",
        )
        .bind(name)
        .bind(id)
        .fetch_optional(pool)
        .await
        .context("failed to update role")?;

        Ok(result)
    }

    /// Delete a role.
    pub async fn delete<'e, E: sqlx::PgExecutor<'e>>(pool: E, id: Uuid) -> Result<bool> {
        // Prevent deletion of well-known roles
        if id == well_known::ANONYMOUS_ROLE_ID || id == well_known::AUTHENTICATED_ROLE_ID {
            anyhow::bail!("cannot delete built-in role");
        }

        let result = sqlx::query("DELETE FROM roles WHERE id = $1 AND tenant_id IS NULL")
            .bind(id)
            .execute(pool)
            .await
            .context("failed to delete role")?;

        Ok(result.rows_affected() > 0)
    }

    /// Get all permissions for this role, sorted by name.
    ///
    /// Sorted here rather than by the statement, whose text the performance
    /// fixtures pin: without an order the rows came in whatever order the
    /// plan read them, the order written under a sequential scan and the
    /// key's under an index scan, so two reads of the same rows could differ
    /// (and a config export of the role with them).
    pub async fn get_permissions<'e, E: sqlx::PgExecutor<'e>>(
        pool: E,
        role_id: Uuid,
    ) -> Result<Vec<String>> {
        let mut permissions = sqlx::query_scalar::<_, String>(
            "SELECT permission FROM role_permissions WHERE role_id = $1",
        )
        .bind(role_id)
        .fetch_all(pool)
        .await
        .context("failed to get role permissions")?;
        permissions.sort_unstable();

        Ok(permissions)
    }

    /// Add a permission to this role. Returns whether this added it (`false`
    /// when the role already held it). Every grant goes through here, so a
    /// retired permission ([`refuse_retired`]) is given by no path.
    pub async fn add_permission<'e, E: sqlx::PgExecutor<'e>>(
        pool: E,
        role_id: Uuid,
        permission: &str,
    ) -> Result<bool> {
        refuse_retired(permission)?;
        let result = sqlx::query(
            "INSERT INTO role_permissions (role_id, permission) VALUES ($1, $2) ON CONFLICT DO NOTHING",
        )
        .bind(role_id)
        .bind(permission)
        .execute(pool)
        .await
        .context("failed to add permission to role")?;

        Ok(result.rows_affected() > 0)
    }

    /// Make this role hold exactly `desired` and nothing else.
    ///
    /// Replace semantics: a permission not in `desired` is revoked. Both the
    /// permission grid and `config import` need that, and both need the same one,
    /// so it lives on the model. [`crate::services::role::RoleService::save_permissions`]
    /// wraps it to invalidate the permission cache; a caller with no cache to
    /// invalidate (the `config import` CLI runs in its own process) uses this
    /// directly.
    ///
    /// Returns the grants it changed.
    pub async fn set_permissions(
        conn: &mut sqlx::PgConnection,
        role_id: Uuid,
        desired: &[String],
    ) -> Result<GrantDiff> {
        Self::set_permissions_within(conn, role_id, desired, None).await
    }

    /// Make this role hold exactly `desired` **among `rendered`**, touching
    /// nothing outside that set.
    ///
    /// [`Self::set_permissions`] replaces the whole set, which is right for
    /// `config import`, where the file is the complete statement of what a role
    /// holds. It is wrong for any caller that knows about only part of the
    /// permission universe, and the permission grid is exactly that caller: it
    /// renders a list and submits checkboxes for that list, so every permission
    /// it never rendered arrives looking identical to one deliberately
    /// unchecked. Replacing on that input silently revoked them, which is how
    /// saving the grid on a 0.102.0 site deleted 29 plugin grants across every
    /// role.
    ///
    /// So removals are confined to `rendered`: a permission outside it is left
    /// exactly as it was, granted or not. `desired` is still applied in full, on
    /// the assumption a caller does not ask for something it did not render.
    /// `None` for `rendered` is the whole universe ([`Self::set_permissions`]).
    ///
    /// Returns the grants it changed, each as its own statement found it.
    pub async fn set_permissions_within(
        conn: &mut sqlx::PgConnection,
        role_id: Uuid,
        desired: &[String],
        rendered: Option<&std::collections::HashSet<String>>,
    ) -> Result<GrantDiff> {
        let current = Self::get_permissions(&mut *conn, role_id).await?;
        let (to_add, to_remove) = permission_diff(&current, desired);

        let mut diff = GrantDiff::default();
        for permission in to_add {
            if Self::add_permission(&mut *conn, role_id, &permission).await? {
                diff.granted.push(permission);
            }
        }
        for permission in to_remove {
            if rendered.is_some_and(|rendered| !rendered.contains(&permission)) {
                // Not on the form at all, so its absence from `desired` says
                // nothing about whether anyone wanted it revoked.
                continue;
            }
            if Self::remove_permission(&mut *conn, role_id, &permission).await? {
                diff.revoked.push(permission);
            }
        }

        Ok(diff)
    }

    /// How many users hold this role.
    ///
    /// Deleting a role removes its assignments (`user_roles.role_id` is
    /// `ON DELETE CASCADE`), which is the right behaviour and a surprising one to
    /// discover afterwards, so the screen that offers the delete says how many
    /// people it affects first.
    pub async fn member_count(pool: &PgPool, role_id: Uuid) -> Result<i64> {
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM user_roles WHERE role_id = $1")
            .bind(role_id)
            .fetch_one(pool)
            .await
            .context("failed to count role members")?;

        Ok(count)
    }

    /// Every permission currently granted to any role.
    ///
    /// The validation set for `config import` alongside [`KERNEL_PERMISSIONS`]:
    /// a permission a plugin declared and a site already granted is valid, and the
    /// kernel has no other way to know it exists while `tap_perm` goes
    /// undispatched.
    pub async fn all_granted_permissions(pool: &PgPool) -> Result<Vec<String>> {
        let permissions = sqlx::query_scalar::<_, String>(
            "SELECT DISTINCT permission FROM role_permissions ORDER BY permission",
        )
        .fetch_all(pool)
        .await
        .context("failed to list granted permissions")?;

        Ok(permissions)
    }

    /// Remove a permission from this role. Returns whether this removed it
    /// (`false` when the role did not hold it).
    pub async fn remove_permission<'e, E: sqlx::PgExecutor<'e>>(
        pool: E,
        role_id: Uuid,
        permission: &str,
    ) -> Result<bool> {
        let result =
            sqlx::query("DELETE FROM role_permissions WHERE role_id = $1 AND permission = $2")
                .bind(role_id)
                .bind(permission)
                .execute(pool)
                .await
                .context("failed to remove permission from role")?;

        Ok(result.rows_affected() > 0)
    }

    /// Take the permissions of the deleted content type `item_type` from the
    /// roles of each site that reads no type of that name any more, so a type
    /// made later under the name starts with none (B656): with `site`, from
    /// that site's roles alone. A site that put a shipped type back, or has one
    /// of its own, keeps its grants. Run it on the transaction that
    /// deletes the type, after the delete. Returns how many grants went.
    pub async fn revoke_type_permissions<'e, E: sqlx::PgExecutor<'e>>(
        conn: E,
        item_type: &str,
        site: Option<Uuid>,
    ) -> Result<u64> {
        let names = crate::content::type_permissions::names_for_type(item_type);
        // `starts_with`, not LIKE: a machine name holds `_`.
        let result = sqlx::query(
            "DELETE FROM role_permissions rp USING roles r \
             WHERE r.id = rp.role_id \
               AND ($4::uuid IS NULL OR r.tenant_id = $4) \
               AND (rp.permission = ANY($1) \
                    OR starts_with(rp.permission, $2) OR starts_with(rp.permission, $3)) \
               AND NOT EXISTS (SELECT 1 FROM item_type_of(r.tenant_id, $5))",
        )
        .bind(names)
        .bind(crate::content::field_limits::permission(
            "view", item_type, "",
        ))
        .bind(crate::content::field_limits::permission(
            "edit", item_type, "",
        ))
        .bind(site)
        .bind(item_type)
        .execute(conn)
        .await
        .context("failed to revoke the deleted type's permissions")?;
        Ok(result.rows_affected())
    }

    /// Take the permissions of the field `field` of the content type
    /// `item_type`, or of all its fields when `None` (B531), from the roles of
    /// the site whose type it is: `site`, or the main site for `None`. Another
    /// site's type of the same name keeps its grants (B660). Returns how many
    /// grants went.
    pub async fn revoke_field_permissions<'e, E: sqlx::PgExecutor<'e>>(
        conn: E,
        item_type: &str,
        field: Option<&str>,
        site: Option<Uuid>,
    ) -> Result<u64> {
        // The names themselves, or for every field what they start with:
        // `starts_with`, not LIKE, because a machine name holds `_`.
        let [view, edit] = ["view", "edit"].map(|op| {
            crate::content::field_limits::permission(op, item_type, field.unwrap_or_default())
        });
        let result = sqlx::query(
            "DELETE FROM role_permissions rp USING roles r \
             WHERE r.id = rp.role_id \
               AND r.tenant_id IS NOT DISTINCT FROM $4 \
               AND (rp.permission IN ($1::text, $2::text) \
                    OR ($3 AND (starts_with(rp.permission, $1::text) \
                                OR starts_with(rp.permission, $2::text))))",
        )
        .bind(view)
        .bind(edit)
        .bind(field.is_none())
        .bind(site)
        .execute(conn)
        .await
        .context("failed to revoke field permissions")?;
        Ok(result.rows_affected())
    }

    /// Get all roles for a user.
    pub async fn get_user_roles<'e, E: sqlx::PgExecutor<'e>>(
        pool: E,
        user_id: Uuid,
    ) -> Result<Vec<Self>> {
        let roles = sqlx::query_as::<_, Role>(
            r#"
            SELECT r.* FROM roles r
            JOIN user_roles ur ON r.id = ur.role_id
            WHERE ur.user_id = $1
            ORDER BY r.name
            "#,
        )
        .bind(user_id)
        .fetch_all(pool)
        .await
        .context("failed to get user roles")?;

        Ok(roles)
    }

    /// The labels of the roles each of `user_ids` holds, `(user_id, label)` by
    /// label: one query for a page of the people list. A label is unique among
    /// roles (`roles.name`), so a caller tells a role by it.
    pub async fn names_for_users(pool: &PgPool, user_ids: &[Uuid]) -> Result<Vec<(Uuid, String)>> {
        sqlx::query_as::<_, (Uuid, String)>(
            "SELECT ur.user_id, r.name FROM user_roles ur \
             JOIN roles r ON r.id = ur.role_id \
             WHERE ur.user_id = ANY($1) ORDER BY r.name",
        )
        .bind(user_ids)
        .fetch_all(pool)
        .await
        .context("failed to list the roles of a page of users")
    }

    /// Assign a role to a user. Returns whether this assigned it (`false`
    /// when the user already held it).
    pub async fn assign_to_user<'e, E: sqlx::PgExecutor<'e>>(
        pool: E,
        user_id: Uuid,
        role_id: Uuid,
    ) -> Result<bool> {
        let result = sqlx::query(
            "INSERT INTO user_roles (user_id, role_id) VALUES ($1, $2) ON CONFLICT DO NOTHING",
        )
        .bind(user_id)
        .bind(role_id)
        .execute(pool)
        .await
        .context("failed to assign role to user")?;

        Ok(result.rows_affected() > 0)
    }

    /// Remove a role from a user. Returns whether this removed it (`false`
    /// when the user did not hold it).
    pub async fn remove_from_user<'e, E: sqlx::PgExecutor<'e>>(
        pool: E,
        user_id: Uuid,
        role_id: Uuid,
    ) -> Result<bool> {
        let result = sqlx::query("DELETE FROM user_roles WHERE user_id = $1 AND role_id = $2")
            .bind(user_id)
            .bind(role_id)
            .execute(pool)
            .await
            .context("failed to remove role from user")?;

        Ok(result.rows_affected() > 0)
    }

    /// What a signed in user holds on `tenant` from its own roles, one query:
    /// the site's `authenticated user` role, which every signed in account
    /// holds there (BG52b), and the site's own roles assigned there to an
    /// active member (`user_tenant_role`), with what they grant there. A role
    /// that is not the site's own is never read, whatever the row says, and a
    /// network only permission ([`is_network_only`]) is dropped.
    pub async fn site_assignments<'e, E: sqlx::PgExecutor<'e>>(
        pool: E,
        user_id: Uuid,
        tenant: Uuid,
    ) -> Result<SiteAssignments> {
        let rows = sqlx::query_as::<_, (String, bool, Option<String>)>(
            r#"
            SELECT r.machine_name, r.is_admin, rp.permission
            FROM user_tenant_role utr
            JOIN user_tenant ut
              ON ut.user_id = utr.user_id AND ut.tenant_id = utr.tenant_id AND ut.is_active
            JOIN roles r ON r.id = utr.role_id AND r.tenant_id = utr.tenant_id
            LEFT JOIN role_permissions rp ON rp.role_id = r.id
            WHERE utr.user_id = $1 AND utr.tenant_id = $2
            UNION ALL
            SELECT r.machine_name, false, rp.permission
            FROM roles r
            LEFT JOIN role_permissions rp ON rp.role_id = r.id
            WHERE r.tenant_id = $2 AND r.machine_name = $3
            "#,
        )
        .bind(user_id)
        .bind(tenant)
        .bind(well_known::AUTHENTICATED_MACHINE_NAME)
        .fetch_all(pool)
        .await
        .context("failed to get the user's roles on the site")?;

        let mut roles = std::collections::BTreeSet::new();
        let mut permissions = std::collections::BTreeSet::new();
        let mut is_admin = false;
        for (role, role_is_admin, permission) in rows {
            roles.insert(role);
            is_admin |= role_is_admin;
            if let Some(permission) = permission
                && (!is_network_only(&permission) || is_site_format_permission(tenant, &permission))
            {
                permissions.insert(permission);
            }
        }
        Ok(SiteAssignments {
            roles: roles.into_iter().collect(),
            is_admin,
            permissions: permissions.into_iter().collect(),
        })
    }

    /// What the anonymous visitor holds on `tenant`'s own host, one query:
    /// the network only permissions of the network's `anonymous user`, which
    /// no site role may hold, and what the site's own `anonymous user` role
    /// grants (BG52b), its network only permissions dropped. Sorted.
    pub async fn site_anonymous_permissions<'e, E: sqlx::PgExecutor<'e>>(
        pool: E,
        tenant: Uuid,
    ) -> Result<Vec<String>> {
        let rows = sqlx::query_as::<_, (bool, String)>(
            "SELECT r.tenant_id IS NULL, rp.permission FROM roles r \
             JOIN role_permissions rp ON rp.role_id = r.id \
             WHERE r.id = $1 OR (r.tenant_id = $2 AND r.machine_name = $3)",
        )
        .bind(well_known::ANONYMOUS_ROLE_ID)
        .bind(tenant)
        .bind(well_known::ANONYMOUS_MACHINE_NAME)
        .fetch_all(pool)
        .await
        .context("failed to get the anonymous permissions on the site")?;
        let mut permissions: Vec<String> = rows
            .into_iter()
            .filter(|(network, permission)| {
                implicit_grant_holds_on_site(*network, tenant, permission)
            })
            .map(|(_, permission)| permission)
            .collect();
        permissions.sort_unstable();
        permissions.dedup();
        Ok(permissions)
    }

    /// Get all permissions for a user (aggregated from all their roles).
    pub async fn get_user_permissions(pool: &PgPool, user_id: Uuid) -> Result<Vec<String>> {
        let permissions = sqlx::query_scalar::<_, String>(
            r#"
            SELECT DISTINCT rp.permission
            FROM role_permissions rp
            JOIN user_roles ur ON rp.role_id = ur.role_id
            WHERE ur.user_id = $1
            "#,
        )
        .bind(user_id)
        .fetch_all(pool)
        .await
        .context("failed to get user permissions")?;

        Ok(permissions)
    }
}

/// The name of the role the installer and the migration create with
/// [`Role::is_admin`] set, as its machine name. Nothing reads the name for a
/// decision: the property decides. It exists so the installer, the command line and a
/// person can find the role.
pub const ADMINISTRATOR_ROLE_NAME: &str = "administrator";

/// The refusal for a change that would leave no active user holding a role
/// with [`Role::is_admin`]. Carries the reason for the person who asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LastAdministrator {
    /// What was being done, for the message: "removing the role from this
    /// user", "blocking this user", and so on.
    pub action: &'static str,
}

impl std::fmt::Display for LastAdministrator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Refused: {} would leave no active user holding an administrator role \
             (a role with the every permission setting). Give such a role to \
             another active user first.",
            self.action
        )
    }
}

impl std::error::Error for LastAdministrator {}

/// The last administrator guard, held across one change in its transaction.
///
/// [`AdminGuard::begin`] takes a transaction scoped advisory lock (so two
/// concurrent removals cannot each see the other's administrator) and counts
/// the active users holding a network role with `is_admin`. After the change
/// has been made on the same connection, [`AdminGuard::finish`] counts again
/// and refuses when the site had an administrator and now has none. A site
/// that had none to begin with (a fresh install) is never refused, so this
/// only ever stops a change from taking the last one away.
#[derive(Debug)]
pub struct AdminGuard {
    before: i64,
}

/// Active users holding a network role with `is_admin`, the one count the
/// guard and the user model share.
pub(crate) const ACTIVE_ADMIN_COUNT: &str = "SELECT COUNT(DISTINCT u.id) FROM users u \
     JOIN user_roles ur ON ur.user_id = u.id \
     JOIN roles r ON r.id = ur.role_id \
     WHERE r.is_admin AND r.tenant_id IS NULL AND u.status = 1 \
       AND u.id <> '00000000-0000-0000-0000-000000000000'";

impl AdminGuard {
    /// Lock and count, on the transaction that will make the change.
    pub async fn begin(conn: &mut sqlx::PgConnection) -> Result<Self> {
        sqlx::query("SELECT pg_advisory_xact_lock(9401)")
            .execute(&mut *conn)
            .await
            .context("failed to lock the administrator guard")?;
        let before = sqlx::query_scalar::<_, i64>(ACTIVE_ADMIN_COUNT)
            .fetch_one(&mut *conn)
            .await
            .context("failed to count the administrators")?;
        Ok(Self { before })
    }

    /// Count again after the change; refuse with `action` when it took the
    /// last administrator away. The caller rolls its transaction back on `Err`
    /// and may downcast the error to [`LastAdministrator`].
    pub async fn finish(self, conn: &mut sqlx::PgConnection, action: &'static str) -> Result<()> {
        if self.before == 0 {
            return Ok(());
        }
        let after = sqlx::query_scalar::<_, i64>(ACTIVE_ADMIN_COUNT)
            .fetch_one(&mut *conn)
            .await
            .context("failed to count the administrators")?;
        if after == 0 {
            return Err(LastAdministrator { action }.into());
        }
        Ok(())
    }
}

/// Whether the administrator of a site, a holder of one of its own roles with
/// `is_admin`, holds `permission` here: everything but what no site role may
/// hold ([`is_network_only`]), so that role never reaches the network's
/// definitions, accounts or install. Asked for a site's administrator alone;
/// a network role with `is_admin` holds everything, and nothing on a site's
/// host (`PermissionService` leaves it out there).
///
/// Outside a site's own scope (work that lost the request's) the answer is
/// the narrower one: the network's permissions are refused all the same, a
/// `use` permission of a site's own format among them.
pub fn administrator_holds(permission: &str) -> bool {
    match crate::tenant_scope::current()
        .filter(|scope| {
            !scope.network_host && scope.tenant != crate::models::tenant::DEFAULT_TENANT_ID
        })
        .map(|scope| scope.tenant)
    {
        None => !is_network_only(permission),
        Some(site) => site_role_may_hold(site, permission),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tenant_scope::{Scope, scope};

    #[tokio::test]
    async fn a_network_permission_with_a_site_counterpart_is_the_counterpart_on_a_site() {
        let site = Scope {
            tenant: uuid::Uuid::now_v7(),
            network_host: false,
        };
        let network = Scope {
            tenant: crate::models::tenant::DEFAULT_TENANT_ID,
            network_host: true,
        };
        // Outside a request and on the network host, as declared.
        assert_eq!(
            permission_here(ADMINISTER_GROUP_TYPES),
            ADMINISTER_GROUP_TYPES
        );
        let on_network = scope(network, async { permission_here(ADMINISTER_GROUP_TYPES) }).await;
        assert_eq!(on_network, ADMINISTER_GROUP_TYPES);
        // On a site's own host, the site's own permission; any other is as
        // declared.
        let (counterpart, other) = scope(site, async {
            (
                permission_here(ADMINISTER_GROUP_TYPES),
                permission_here("administer site"),
            )
        })
        .await;
        assert_eq!(counterpart, ADMINISTER_SITE_GROUP_TYPES);
        assert_eq!(other, "administer site");
        // One decision for every gate and for the plugin's own question: a
        // site's owner holding only the site permission passes a gate naming
        // the network one on the site's host, and nowhere else.
        let owner = crate::tap::UserContext::authenticated(
            uuid::Uuid::now_v7(),
            vec![ADMINISTER_SITE_GROUP_TYPES.to_string()],
        );
        assert!(!holds_here(&owner, ADMINISTER_GROUP_TYPES));
        let owner_on_site = scope(site, async { holds_here(&owner, ADMINISTER_GROUP_TYPES) }).await;
        assert!(owner_on_site);
        let owner_on_network = scope(network, async {
            holds_here(&owner, ADMINISTER_GROUP_TYPES)
        })
        .await;
        assert!(!owner_on_network);
        for (network, site) in SITE_COUNTERPARTS {
            assert!(is_network_only(network), "{network} is network only");
            assert!(!is_network_only(site), "{site} is a site's to hold");
            assert!(KERNEL_PERMISSIONS.contains(site), "{site} is listed");
        }
    }
}
