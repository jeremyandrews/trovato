//! A site's own settings as tools (BG146).
//!
//! * `site_settings_get`: what the site has and what it inherits.
//! * `site_settings_save`: change any of the settings.
//!
//! Both take `administer site settings` and act on the site whose own host
//! the request is on. Neither has an input that names a site, and off a
//! site's own host there is nothing for them to act on. What they read and
//! write is [`crate::services::site_settings`].

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::builtin::internal;
use super::definition::{Description, Effect, Tool, ToolContext};
use super::error::ToolError;
use super::registry::{Registry, RegistryError};
use crate::services::people::site;
use crate::services::site_settings::{
    self, ADMINISTER_SITE_SETTINGS, Changes, Problem, SaveError, SiteSettings,
};

/// The name of the tool that reads the settings.
pub const SITE_SETTINGS_GET: &str = "site_settings_get";
/// The name of the tool that saves them.
pub const SITE_SETTINGS_SAVE: &str = "site_settings_save";

/// Register the site settings tools.
pub(super) fn register(registry: &mut Registry) -> Result<(), RegistryError> {
    registry.register(get())?;
    registry.register(save())?;
    Ok(())
}

/// The site the request is on, or the refusal everywhere else.
fn own_site() -> Result<Uuid, ToolError> {
    site().ok_or_else(|| {
        ToolError::conflict(
            "a hosted site's settings are read and changed on that site's own host",
            None,
        )
    })
}

/// The refusal of a change with something wrong with it. More than one
/// problem is one `pointer (code): message` segment each, as the item field
/// check answers.
fn refused(problems: &[Problem]) -> ToolError {
    let message = |problem: &Problem| problem.message.text(None, "en");
    match problems {
        [] => ToolError::invalid("", "nothing to save"),
        [only] => ToolError::invalid(format!("/{}", only.field), message(only)),
        [first, ..] => ToolError::invalid(
            format!("/{}", first.field),
            problems
                .iter()
                .map(|problem| format!("/{} (invalid): {}", problem.field, message(problem)))
                .collect::<Vec<_>>()
                .join("; "),
        ),
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
struct GetInput {}

fn get() -> Tool {
    Tool::new(
        SITE_SETTINGS_GET,
        "Read the site's settings",
        "Read this site's own settings: its name, slogan, email address (where replies to the \
         site's mail go, not the From address), front page path, llms.txt text and privacy \
         notice with its label. The name, slogan and email address say whether they are inherited from the hosting network, whose \
         value the site follows until it is given its own.",
        Effect::Read,
        ADMINISTER_SITE_SETTINGS,
        |ctx: ToolContext, _input: GetInput| async move {
            let site = own_site()?;
            site_settings::read(ctx.state.db(), site)
                .await
                .map_err(internal)
        },
    )
}

#[derive(Debug, Serialize, JsonSchema)]
struct SaveOutput {
    /// The stored keys that changed; empty when the site already had every
    /// value given.
    changed: Vec<String>,
    /// The settings as they are now.
    settings: SiteSettings,
}

fn save() -> Tool {
    Tool::new(
        SITE_SETTINGS_SAVE,
        "Change the site's settings",
        "Change this site's own settings: any of its name, slogan, email address (where replies \
         to the site's mail go, not the From address), front page path, llms.txt text, privacy \
         notice and the label of the notice's text. A field left out is left as it is. null gives \
         a name, slogan or email address back to the hosting network, and clears any other. The \
         front page must be a path that exists on this site; the privacy notice one too, or an \
         https address. A value equal to the inherited one is not stored. The change \
         shows on the site at once and reaches no other site.",
        Effect::Write,
        ADMINISTER_SITE_SETTINGS,
        |ctx: ToolContext, input: Changes| async move {
            let site = own_site()?;
            let changed = match site_settings::save(&ctx.state, site, &input, ctx.user.id).await {
                Ok(changed) => changed,
                Err(SaveError::Invalid(problems)) => return Err(refused(&problems)),
                Err(SaveError::Failed(e)) => return Err(internal(e)),
            };
            Ok(SaveOutput {
                changed: changed.into_iter().map(str::to_string).collect(),
                settings: site_settings::read(ctx.state.db(), site)
                    .await
                    .map_err(internal)?,
            })
        },
    )
    .idempotent(true)
    .with_describe(|ctx: ToolContext, input: Changes| async move {
        let site = own_site()?;
        // A change that could only be refused never waits for a reviewer.
        let problems = site_settings::problems(&ctx.state, site, &input).await;
        if !problems.is_empty() {
            return Err(refused(&problems));
        }
        let names = input.names();
        Ok(Description {
            summary: if names.is_empty() {
                "Change nothing in the site's settings.".to_string()
            } else {
                format!("Change the site's settings: {}.", names.join(", "))
            },
            details: serde_json::to_value(&input).map_err(ToolError::internal)?,
        })
    })
}
