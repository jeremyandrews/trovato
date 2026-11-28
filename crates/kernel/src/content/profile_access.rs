//! Who may see an account or profile type field (B292).
//!
//! Each field's `settings.visibility` ("public", "members" or "private")
//! sets a baseline the kernel enforces itself; a plugin's `tap_field_access`
//! answer, dispatched through the existing
//! [`crate::content::ItemService::field_access_decisions`] (reused
//! unmodified — it is keyed by a plain `item_type: &str` with no check that
//! the name is a real content type, so `"account"` and `"profile:<type>"`
//! are legitimate callers), can only narrow that baseline further: the two
//! are combined by AND, deny-wins, the same rule
//! `aggregate_field_decisions` already applies across plugins. An
//! administrator sees every field regardless of visibility, same as
//! [`ItemService::field_access_decisions`]'s own bypass.
//!
//! Only the "view" operation reads `visibility`: who may *edit* a field is
//! decided by which route can be reached at all (an account's own owner, or
//! an administrator) plus whatever a plugin's `tap_field_access` answers for
//! `"edit"` — there is no separate owner/members/private distinction for
//! writing a field, only for showing it.

use std::collections::HashMap;

use trovato_sdk::types::FieldDefinition;
use uuid::Uuid;

use crate::content::ItemService;
use crate::tap::UserContext;

/// A field's configured visibility, from `settings.visibility`. Unset or
/// unrecognised reads as `Public`, so a field an admin has not touched shows
/// exactly as it did when it was added.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Visibility {
    /// Anyone, signed in or not.
    Public,
    /// Signed-in members only.
    Members,
    /// The account's own owner, and an administrator.
    Private,
}

impl Visibility {
    /// The `settings.visibility` of `field`.
    pub fn of(field: &FieldDefinition) -> Self {
        match field.settings.get("visibility").and_then(|v| v.as_str()) {
            Some("members") => Self::Members,
            Some("private") => Self::Private,
            _ => Self::Public,
        }
    }

    /// The stored value this variant writes.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Public => "public",
            Self::Members => "members",
            Self::Private => "private",
        }
    }

    /// Parse an admin-submitted value; `None` for anything else.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "public" => Some(Self::Public),
            "members" => Some(Self::Members),
            "private" => Some(Self::Private),
            _ => None,
        }
    }
}

/// Whether `viewer` meets `field`'s configured visibility for the account
/// owned by `owner_id`. The kernel's half of the decision; see the module
/// docs for how it combines with a plugin's.
pub fn visibility_allows(field: &FieldDefinition, viewer: &UserContext, owner_id: Uuid) -> bool {
    if viewer.is_admin() {
        return true;
    }
    match Visibility::of(field) {
        Visibility::Public => true,
        Visibility::Members => viewer.authenticated,
        Visibility::Private => viewer.authenticated && viewer.id == owner_id,
    }
}

/// View-access decisions for every field in `fields`: `visibility_allows`
/// ANDed with the matching `tap_field_access` "view" decision for
/// `item_type_key` (`content::account_field::ITEM_TYPE_KEY` or
/// `content::profile_type::item_type_key`).
pub async fn view_decisions(
    items: &ItemService,
    viewer: &UserContext,
    owner_id: Uuid,
    item_type_key: &str,
    fields: &[FieldDefinition],
) -> HashMap<String, bool> {
    let names: Vec<String> = fields.iter().map(|f| f.field_name.clone()).collect();
    let tap_decisions = items
        .field_access_decisions(viewer, item_type_key, &names, "view")
        .await;
    fields
        .iter()
        .map(|f| {
            let allowed = visibility_allows(f, viewer, owner_id)
                && tap_decisions.get(&f.field_name).copied().unwrap_or(true);
            (f.field_name.clone(), allowed)
        })
        .collect()
}

/// The fields of `fields` that `viewer` may see on the account owned by
/// `owner_id`: [`view_decisions`], filtered to the allowed names, input
/// order kept.
pub async fn visible_fields(
    items: &ItemService,
    viewer: &UserContext,
    owner_id: Uuid,
    item_type_key: &str,
    fields: &[FieldDefinition],
) -> Vec<FieldDefinition> {
    let decisions = view_decisions(items, viewer, owner_id, item_type_key, fields).await;
    fields
        .iter()
        .filter(|f| decisions.get(&f.field_name).copied().unwrap_or(true))
        .cloned()
        .collect()
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use trovato_sdk::types::FieldType;

    fn field_with_visibility(visibility: &str) -> FieldDefinition {
        let mut f = FieldDefinition::new("bio", FieldType::TextLong);
        f.settings = serde_json::json!({"visibility": visibility});
        f
    }

    fn user(id: Uuid, authenticated: bool) -> UserContext {
        if authenticated {
            UserContext::authenticated(id, Vec::new())
        } else {
            UserContext::anonymous()
        }
    }

    #[test]
    fn public_is_visible_to_anyone() {
        let field = field_with_visibility("public");
        let owner = Uuid::now_v7();
        assert!(visibility_allows(&field, &user(Uuid::nil(), false), owner));
        assert!(visibility_allows(
            &field,
            &user(Uuid::now_v7(), true),
            owner
        ));
    }

    #[test]
    fn members_only_hides_from_anonymous() {
        let field = field_with_visibility("members");
        let owner = Uuid::now_v7();
        assert!(!visibility_allows(&field, &user(Uuid::nil(), false), owner));
        assert!(visibility_allows(
            &field,
            &user(Uuid::now_v7(), true),
            owner
        ));
    }

    #[test]
    fn private_is_owner_and_admin_only() {
        let field = field_with_visibility("private");
        let owner = Uuid::now_v7();
        assert!(!visibility_allows(
            &field,
            &user(Uuid::now_v7(), true),
            owner
        ));
        assert!(visibility_allows(&field, &user(owner, true), owner));
    }

    #[test]
    fn an_unset_visibility_reads_as_public() {
        let field = FieldDefinition::new("bio", FieldType::TextLong);
        assert_eq!(Visibility::of(&field), Visibility::Public);
    }
}
