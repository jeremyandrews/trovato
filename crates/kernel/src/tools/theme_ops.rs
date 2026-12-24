//! The appearance domain's tools (BG27j).
//!
//! * `theme_images_set`: put uploaded images in a theme's logo, dark mode
//!   logo, header image and favicon, describe them, or take them out.
//!
//! The write itself is [`uploads::save`], which every check of the images
//! lives in. The appearance page's images form uploads its files and calls
//! this tool through `routes::web_tool::run`.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::definition::{Description, Effect, Tool, ToolContext};
use super::error::ToolError;
use super::registry::{Registry, RegistryError};
use crate::theme::choice::{WriteError, Writer};
use crate::theme::uploads::{self, Change, Moderation, SaveError, Saving, Slot};

/// The name of the images save.
pub const THEME_IMAGES_SET: &str = "theme_images_set";

/// The permission of a network administrator of themes. A site's owner needs
/// no permission of this name: the role is what lets them ([`writer`]).
const ADMINISTER_THEMES: &str = "administer themes";

/// Register the appearance domain's tools.
pub(super) fn register(registry: &mut Registry) -> Result<(), RegistryError> {
    registry.register(theme_images_set())?;
    Ok(())
}

/// What to do with one of the images.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ThemeImageChange {
    /// Which image.
    pub slot: Slot,
    /// A file the caller just uploaded, to become this image. Left out, the
    /// image already there is kept and described again.
    #[serde(default)]
    pub file: Option<Uuid>,
    /// The alternative text. A logo needs one; a header image needs one
    /// unless it is decorative.
    #[serde(default)]
    pub alt: String,
    /// The header image is decoration and is read out to nobody.
    #[serde(default)]
    pub decorative: bool,
    /// Take the image out. Not with `file`.
    #[serde(default)]
    pub remove: bool,
}

/// The input of `theme_images_set`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ThemeImagesSetInput {
    /// The machine name of the theme whose settings hold the images.
    pub theme: String,
    /// What to change. An image not listed stays as it is.
    pub images: Vec<ThemeImageChange>,
}

/// The output of `theme_images_set`.
#[derive(Debug, Serialize, JsonSchema)]
struct ThemeImagesSetOutput {
    /// The theme.
    theme: String,
    /// The media items made or described.
    written: Vec<Uuid>,
    /// The replaced media items deleted, since nothing else used them.
    deleted: Vec<Uuid>,
}

/// What the caller may write on this request's site: anything as a network
/// administrator of themes, the site's own as its owner.
async fn writer(ctx: &ToolContext, tenant: Uuid) -> Result<Writer, ToolError> {
    if ctx.user.can(ADMINISTER_THEMES) {
        return Ok(Writer::NetworkAdmin);
    }
    // The role is read from the account, so the permission says that this
    // sign in or token may do the site's administration at all.
    if ctx.user.can("access administration pages") {
        let held = crate::models::Role::site_assignments(ctx.state.db(), ctx.user.id, tenant)
            .await
            .map_err(ToolError::internal)?;
        if held
            .roles
            .iter()
            .any(|r| r == crate::services::site_roles::OWNER)
        {
            return Ok(Writer::SiteRole);
        }
    }
    Err(ToolError::forbidden(ADMINISTER_THEMES))
}

/// The media items the settings of `theme` name that the caller may edit as
/// items: describing an image writes its media item, which may be another
/// person's.
async fn may_edit(ctx: &ToolContext, tenant: Uuid, theme: &str) -> Result<Vec<Uuid>, ToolError> {
    let items = ctx.state.items();
    let mut out = Vec::new();
    for id in uploads::named(ctx.state.db(), tenant, theme)
        .await
        .map_err(ToolError::internal)?
    {
        if let Some(item) = items.load(id).await.map_err(ToolError::internal)?
            && items
                .check_access(&item, "edit", &ctx.user)
                .await
                .map_err(ToolError::internal)?
        {
            out.push(id);
        }
    }
    Ok(out)
}

/// The changes `input` asks for, each slot at most once.
fn changes(input: &ThemeImagesSetInput) -> Result<Vec<(Slot, Change)>, ToolError> {
    let mut out: Vec<(Slot, Change)> = Vec::new();
    for (i, image) in input.images.iter().enumerate() {
        let slot = image.slot;
        if out.iter().any(|(s, _)| *s == slot) {
            return Err(ToolError::invalid(
                format!("/images/{i}/slot"),
                format!("{} is listed twice", slot.key()),
            ));
        }
        let (alt, decorative) = (image.alt.clone(), image.decorative);
        let change = match (image.remove, image.file) {
            (true, Some(_)) => {
                return Err(ToolError::invalid(
                    format!("/images/{i}/remove"),
                    "an image is either replaced or removed",
                ));
            }
            (true, None) => Change::Remove,
            (false, Some(file)) => Change::Upload {
                file,
                alt,
                decorative,
            },
            (false, None) => Change::Describe { alt, decorative },
        };
        out.push((slot, change));
    }
    Ok(out)
}

fn theme_images_set() -> Tool {
    Tool::new(
        THEME_IMAGES_SET,
        "Set the site's logo, header image and favicon",
        "Set the images one theme shows for this site: the logo, the dark mode logo, the header \
         image and the favicon. Each uploaded file becomes a media item of the site with its \
         alternative text. An image that is replaced or removed is deleted when nothing else on \
         the site uses it. Only the site's owner or an administrator of themes may. The images \
         form of the Appearance page saves through this tool.",
        Effect::Write,
        "access content",
        |ctx: ToolContext, input: ThemeImagesSetInput| async move {
            let tenant = crate::tenant_scope::write_tenant();
            let writer = writer(&ctx, tenant).await?;
            let changes = changes(&input)?;
            let theme = ctx.state.theme().theme(&input.theme).ok_or_else(|| {
                ToolError::not_found(format!("theme not found: {}", input.theme))
            })?;
            let may_edit = if changes
                .iter()
                .any(|(_, change)| matches!(change, Change::Describe { .. }))
            {
                may_edit(&ctx, tenant, &input.theme).await?
            } else {
                Vec::new()
            };
            let workflows = ctx
                .state
                .items()
                .moderation_type_workflows()
                .await
                .map_err(ToolError::internal)?;
            let saving = Saving {
                tenant,
                writer,
                user: ctx.user.id,
                theme: &theme,
                may_edit: &may_edit,
                moderation: Some(Moderation {
                    user: &ctx.user,
                    workflows: &workflows,
                }),
            };
            let saved = uploads::save(
                ctx.state.db(),
                ctx.state.theme(),
                ctx.state.files().storage().as_ref(),
                saving,
                &changes,
            )
            .await
            .map_err(|e| match e {
                SaveError::Slot(refusal) => ToolError::invalid(
                    format!("/fields/{}", refusal.slot.key()),
                    refusal.message,
                ),
                SaveError::Write(WriteError::Storage(e)) => ToolError::internal(e),
                SaveError::Write(refused) => ToolError::invalid("/theme", refused.to_string()),
            })?;
            for id in &saved.written {
                ctx.state.items().invalidate(*id);
            }
            // The save stands whatever becomes of what it replaced.
            let deleted = match uploads::release(
                ctx.state.db(),
                ctx.state.files(),
                tenant,
                &saved.replaced,
            )
            .await
            {
                Ok(deleted) => deleted,
                Err(error) => {
                    tracing::warn!(%error, "a replaced theme image was not deleted");
                    Vec::new()
                }
            };
            for id in &deleted {
                ctx.state.items().invalidate(*id);
            }
            tracing::info!(log_type = "config", user_id = %ctx.user.id, theme = %input.theme, "theme images changed");
            Ok(ThemeImagesSetOutput {
                theme: input.theme,
                written: saved.written,
                deleted,
            })
        },
    )
    .with_describe(|ctx: ToolContext, input: ThemeImagesSetInput| async move {
        writer(&ctx, crate::tenant_scope::write_tenant()).await?;
        let words: Vec<String> = changes(&input)?
            .iter()
            .map(|(slot, change)| {
                let slot = slot.key().replace('_', " ");
                match change {
                    Change::Upload { .. } => format!("replace the {slot}"),
                    Change::Describe { .. } => format!("describe the {slot} again"),
                    Change::Remove => format!("remove the {slot}"),
                }
            })
            .collect();
        Ok(Description {
            summary: format!("In the theme {}: {}.", input.theme, words.join(", ")),
            details: serde_json::json!({ "theme": input.theme, "images": input.images }),
        })
    })
}
