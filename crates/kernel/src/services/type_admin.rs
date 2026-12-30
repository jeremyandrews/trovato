//! Who may administer which content types (B659, B660).
//!
//! The content type screens (`routes::admin_content_type`), the scripted "Add
//! field" button, the Field access screen and its tool
//! (`tools::content_type_ops`) serve two kinds of administrator by one rule:
//!
//! - on the network host and a single site, a holder of `administer site`,
//!   over any type;
//! - on a site's own host, a holder of `administer site item types`, over
//!   that site's own types and nothing else.

use crate::state::AppState;

/// The permission that administers the types of the network or a single site.
/// Network only: no site role may hold it.
pub const ADMINISTER_SITE: &str = "administer site";
/// The permission that administers a site's own types, on the site's own host.
pub const ADMINISTER_SITE_ITEM_TYPES: &str = "administer site item types";

/// The permission that administers item types on this host. On a site's own
/// host it opens that site's own types only ([`administered_here`]).
pub fn permission_here() -> &'static str {
    if crate::tenant_scope::site_host_tenant().is_some() {
        ADMINISTER_SITE_ITEM_TYPES
    } else {
        ADMINISTER_SITE
    }
}

/// Whether whoever holds [`permission_here`] may administer `type_name` on
/// this host: any type on the network host and a single site, and on a site's
/// own host that site's own types only, never a network type or another
/// site's. A type that cannot be looked up is not.
pub async fn administered_here(state: &AppState, type_name: &str) -> bool {
    let Some(site) = crate::tenant_scope::site_host_tenant() else {
        return true;
    };
    crate::models::ItemType::find_own(state.db(), site, type_name)
        .await
        .ok()
        .flatten()
        .is_some()
}
