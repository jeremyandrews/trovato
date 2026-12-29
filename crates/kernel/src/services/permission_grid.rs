//! The permissions the permission grid offers.
//!
//! The screen (`routes::admin_user`) renders them, and the tool that saves a
//! role's permissions (`tools::role_ops`) refuses any other name, so the two
//! read one list.

use crate::models::role::{KERNEL_PERMISSIONS, site_role_may_hold};
use crate::services::people;
use crate::state::AppState;

/// One row of the permission grid.
///
/// The grid used to iterate over bare strings, which left it no way to say who
/// owns a permission or what it does. Now that a plugin's permissions appear
/// beside the kernel's, "who declared this" is the difference between a grid an
/// administrator can reason about and a flat list of strings from nowhere.
#[derive(Debug, serde::Serialize)]
pub struct GridPermission {
    /// The permission string itself.
    pub name: String,
    /// Who declared it: `Kernel`, or the plugin's name.
    pub provider: String,
    /// Human-readable description; empty for kernel permissions, which have
    /// never carried one.
    pub description: String,
}

/// Every permission the grid renders: the kernel's, then each plugin's.
///
/// This is also the exact set the save is allowed to revoke, which is why both
/// sides go through one function. A permission missing from here is one the
/// screen cannot show, cannot grant, and must not take away.
///
/// On a site's own host it is the permissions a role of the site may hold: a
/// network only one is not shown, granted or revoked there.
pub async fn grid_permissions(state: &AppState) -> Vec<GridPermission> {
    let mut rows: Vec<GridPermission> = KERNEL_PERMISSIONS
        .iter()
        .map(|name| GridPermission {
            name: (*name).to_string(),
            provider: "Kernel".to_string(),
            description: String::new(),
        })
        .collect();

    // `use <format>` for each stored text format the kernel's list does not
    // already name (B108): a site's own formats are granted here too.
    for format in crate::content::text_format::all().iter() {
        if let Some(permission) = format.permission()
            && !rows.iter().any(|r| r.name == permission)
        {
            rows.push(GridPermission {
                name: permission,
                provider: "Text formats".to_string(),
                description: format!("Use the {} text format.", format.name),
            });
        }
    }

    // `use <workflow> transition <id>` for every transition of every stored
    // moderation workflow (B301): the same dynamic-permission pattern as the
    // text formats above.
    match state.items().list_moderation_workflows().await {
        Ok(workflows) => {
            for derived in crate::content::moderation::derived_permissions(&workflows) {
                if !rows.iter().any(|r| r.name == derived.name) {
                    rows.push(GridPermission {
                        name: derived.name,
                        provider: "Moderation workflows".to_string(),
                        description: derived.description,
                    });
                }
            }
        }
        Err(e) => {
            tracing::warn!(error = %e, "failed to read the moderation workflows for the permission grid");
        }
    }

    // `vote <kind>` and `view <kind> results` for each vote kind (B294a).
    for (name, description) in crate::votes::kinds::permissions() {
        if !rows.iter().any(|r| r.name == name) {
            rows.push(GridPermission {
                name,
                provider: "Votes".to_string(),
                description,
            });
        }
    }

    // The permissions of every limited field (B531), from the field itself:
    // one for a limited "see" and one for a limited "change", so a field that
    // is gone or open lists nothing.
    let mut types = state.content_types().list();
    types.sort_by(|a, b| a.machine_name.cmp(&b.machine_name));
    for content_type in &types {
        for field in &content_type.fields {
            let limits = crate::content::field_limits::FieldLimits::from_settings(&field.settings);
            for (operation, limited, verb) in [
                ("view", limits.view, "See"),
                ("edit", limits.edit, "Change"),
            ] {
                if limited {
                    rows.push(GridPermission {
                        name: crate::content::field_limits::permission(
                            operation,
                            &content_type.machine_name,
                            &field.field_name,
                        ),
                        provider: "Field access".to_string(),
                        description: format!(
                            "{verb} the {} field of {}.",
                            field.label, content_type.label
                        ),
                    });
                }
            }
        }
    }

    // A plugin uninstalled since this server started, here or on another, owns
    // nothing any more, whatever it declared then.
    let stored: Option<std::collections::HashSet<(String, String)>> =
        match crate::plugin::permission_registry::load_all(state.db()).await {
            Ok(stored) => Some(stored.into_iter().map(|p| (p.plugin, p.name)).collect()),
            Err(e) => {
                tracing::warn!(error = %e, "failed to read the stored plugin permissions for the permission grid");
                None
            }
        };
    for declared in state.plugin_permissions().permissions() {
        if stored
            .as_ref()
            .is_some_and(|s| !s.contains(&(declared.plugin.clone(), declared.name.clone())))
        {
            continue;
        }
        rows.push(GridPermission {
            name: declared.name.clone(),
            provider: declared.plugin.clone(),
            description: declared.description.clone(),
        });
    }

    // `clone {type} content` for every registered content type (B306): held
    // implicitly by an administrator and by `administer content`
    // (`ItemService::clone_item`'s callers check both), granted per type here
    // like a plugin's own declared permission.
    // Names already listed, so a derived name is checked in constant time.
    let mut listed: std::collections::HashSet<String> =
        rows.iter().map(|r| r.name.clone()).collect();
    for content_type in state.content_types().list() {
        for derived in crate::content::type_permissions::for_type(
            &content_type.machine_name,
            &content_type.label,
        ) {
            // A plugin that declares the same name already has its row.
            if !listed.insert(derived.name.clone()) {
                continue;
            }
            rows.push(GridPermission {
                name: derived.name,
                provider: "Content types".to_string(),
                description: derived.description,
            });
        }
    }

    if let Some(site) = people::site() {
        rows.retain(|r| site_role_may_hold(site, &r.name));
    }
    rows
}
