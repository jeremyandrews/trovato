//! The image styles and image sets domain's tools (B478h).
//!
//! The domain has not moved onto the invoker as a whole (the domain order is
//! in `docs/design/tools-coverage.md`); these are the writes of the image
//! styles admin (`routes::admin_image_style`), one tool per action:
//!
//! * `image_style_create`, `image_style_update`, `image_style_delete`: a
//!   style of the `trovato_image_styles` plugin's `image_style` table;
//! * `image_set_create`, `image_set_update`, `image_set_delete`: a set of its
//!   `image_set` table.
//!
//! Each tool checks its input, writes the row and reloads the styles and sets
//! on every server ([`image_style::changed`]), so the next derivative address
//! names the new version. The screens parse their forms, show each problem at
//! its own box, and call these tools through `routes::web_tool::run`.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::definition::{Description, Effect, Tool, ToolContext};
use super::error::ToolError;
use super::registry::{Registry, RegistryError};
use crate::services::image_set::ImageSet;
use crate::services::image_style::{self, Format, ImageEffect};
use crate::state::AppState;

/// The name of the style add.
pub const IMAGE_STYLE_CREATE: &str = "image_style_create";
/// The name of the style edit.
pub const IMAGE_STYLE_UPDATE: &str = "image_style_update";
/// The name of the style delete.
pub const IMAGE_STYLE_DELETE: &str = "image_style_delete";
/// The name of the set add.
pub const IMAGE_SET_CREATE: &str = "image_set_create";
/// The name of the set edit.
pub const IMAGE_SET_UPDATE: &str = "image_set_update";
/// The name of the set delete.
pub const IMAGE_SET_DELETE: &str = "image_set_delete";

/// The permission the image styles admin and its tools take, declared by the
/// `trovato_image_styles` plugin.
const ADMINISTER_IMAGE_STYLES: &str = "administer image styles";

/// Register the image styles domain's tools.
pub(super) fn register(registry: &mut Registry) -> Result<(), RegistryError> {
    registry.register(image_style_create())?;
    registry.register(image_style_update())?;
    registry.register(image_style_delete())?;
    registry.register(image_set_create())?;
    registry.register(image_set_update())?;
    registry.register(image_set_delete())?;
    Ok(())
}

/// The styles service, or not found while the plugin is off (its tables may
/// not exist).
fn require_plugin(state: &AppState) -> Result<(), ToolError> {
    if state.image_styles().is_some() {
        Ok(())
    } else {
        Err(ToolError::not_found(
            "image styles are not available: the trovato_image_styles plugin is off",
        ))
    }
}

/// Whether `e` is the unique name refusing a second row of a name.
fn is_duplicate_name(e: &sqlx::Error) -> bool {
    e.as_database_error()
        .and_then(|d| d.code())
        .is_some_and(|c| c == "23505")
}

// =============================================================================
// Styles
// =============================================================================

/// One effect of a style's chain, in order.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct EffectInput {
    /// `scale`, `crop`, `resize` or `desaturate`.
    #[serde(rename = "type")]
    pub effect_type: String,
    /// The width in pixels, 1 to 4096: a scale needs a width or a height, a
    /// crop and a resize both; a desaturate takes none.
    #[serde(default)]
    pub width: Option<u32>,
    /// The height in pixels, 1 to 4096.
    #[serde(default)]
    pub height: Option<u32>,
    /// On the last effect only: the format the derivative is written in
    /// (`jpeg`, `png`, `webp` or `avif`); none keeps the original's.
    #[serde(default)]
    pub output_format: Option<String>,
}

/// A style to save.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ImageStyleSaveInput {
    /// The style's machine name: lowercase letters, digits, underscores and
    /// hyphens. On an update, the style to change.
    pub name: String,
    /// The label shown to people.
    pub label: String,
    /// The effect chain, applied in order; at least one.
    pub effects: Vec<EffectInput>,
}

/// A style or a set to delete.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct NameInput {
    /// The machine name.
    pub name: String,
}

/// What a write did.
#[derive(Debug, Serialize, JsonSchema)]
pub struct NameOutput {
    /// The machine name written or removed.
    pub name: String,
}

/// Every reason a style cannot be saved, as (JSON pointer, message). A
/// `creating` save also checks the machine name.
pub fn style_problems(input: &ImageStyleSaveInput, creating: bool) -> Vec<(String, String)> {
    let mut out = Vec::new();
    if creating {
        let name = input.name.as_str();
        if !crate::routes::image_style::is_style_name(name)
            || name.bytes().any(|b| b.is_ascii_uppercase())
        {
            out.push((
                "/name".to_string(),
                "The machine name must be lowercase letters, digits, underscores and hyphens."
                    .to_string(),
            ));
        } else if image_style::is_synthesised_name(name) {
            out.push((
                "/name".to_string(),
                "That name is one the site makes itself (a width, or a width of an image set). Choose another."
                    .to_string(),
            ));
        }
    }
    if input.label.trim().is_empty() {
        out.push(("/label".to_string(), "The label is required.".to_string()));
    }
    if input.effects.is_empty() {
        out.push((
            "/effects".to_string(),
            "Choose at least one effect.".to_string(),
        ));
    }
    let size_ok = |v: Option<u32>| v.is_none_or(|v| (1..=image_style::MAX_DIMENSION).contains(&v));
    let last = input.effects.len().saturating_sub(1);
    for (i, effect) in input.effects.iter().enumerate() {
        let at = format!("/effects/{i}");
        let kind = effect.effect_type.as_str();
        if !image_style::EFFECT_TYPES.contains(&kind) {
            out.push((format!("{at}/type"), "Choose an effect.".to_string()));
            continue;
        }
        if !size_ok(effect.width) || !size_ok(effect.height) {
            out.push((
                format!("{at}/width"),
                format!("A size must be 1 to {} pixels.", image_style::MAX_DIMENSION),
            ));
        }
        match kind {
            "scale" if effect.width.is_none() && effect.height.is_none() => out.push((
                format!("{at}/width"),
                "A scale needs a width, a height or both.".to_string(),
            )),
            "crop" | "resize" if effect.width.is_none() || effect.height.is_none() => {
                out.push((
                    format!("{at}/width"),
                    "A crop or a resize needs a width and a height.".to_string(),
                ));
            }
            _ => {}
        }
        if let Some(token) = effect.output_format.as_deref() {
            if i != last {
                out.push((
                    format!("{at}/output_format"),
                    "Only the last effect names the output format.".to_string(),
                ));
            } else if Format::parse(token).is_none_or(|f| f.token() != token) {
                out.push((
                    format!("{at}/output_format"),
                    "Choose an output format.".to_string(),
                ));
            }
        }
    }
    out
}

/// The chain as stored: a desaturate keeps no size.
fn stored_effects(effects: &[EffectInput]) -> Vec<ImageEffect> {
    effects
        .iter()
        .map(|e| {
            let sized = e.effect_type != "desaturate";
            ImageEffect {
                effect_type: e.effect_type.clone(),
                width: e.width.filter(|_| sized),
                height: e.height.filter(|_| sized),
                output_format: e.output_format.clone(),
            }
        })
        .collect()
}

/// The first problem of `problems` as the tool's refusal.
fn refuse(problems: Vec<(String, String)>) -> Result<(), ToolError> {
    match problems.into_iter().next() {
        Some((pointer, message)) => Err(ToolError::invalid(pointer, message)),
        None => Ok(()),
    }
}

fn image_style_create() -> Tool {
    Tool::new(
        IMAGE_STYLE_CREATE,
        "Add an image style",
        "Add an image style: a named chain of effects (scale, crop, resize, desaturate) and an \
         output format, whose derivatives are served at /files/styles/<name>/. The image styles \
         admin's add form saves through this tool.",
        Effect::Write,
        ADMINISTER_IMAGE_STYLES,
        |ctx: ToolContext, input: ImageStyleSaveInput| async move {
            require_plugin(&ctx.state)?;
            refuse(style_problems(&input, true))?;
            let effects = serde_json::to_value(stored_effects(&input.effects))
                .map_err(ToolError::internal)?;
            let now = chrono::Utc::now().timestamp();
            let done = sqlx::query(
                "INSERT INTO image_style (id, name, label, effects, created, changed) \
                 VALUES ($1, $2, $3, $4, $5, $5)",
            )
            .bind(Uuid::now_v7())
            .bind(&input.name)
            .bind(input.label.trim())
            .bind(effects)
            .bind(now)
            .execute(ctx.state.db())
            .await;
            match done {
                Ok(_) => {
                    image_style::changed(ctx.state.db(), Vec::new()).await;
                    Ok(NameOutput { name: input.name })
                }
                Err(e) if is_duplicate_name(&e) => Err(ToolError::conflict(
                    "A style of that machine name already exists.",
                    None,
                )),
                Err(e) => Err(ToolError::internal(e)),
            }
        },
    )
    .with_describe(|_ctx: ToolContext, input: ImageStyleSaveInput| async move {
        Ok(Description {
            summary: format!(
                "Add the image style {} with {} effect(s).",
                input.name,
                input.effects.len()
            ),
            details: serde_json::json!({ "name": input.name, "label": input.label }),
        })
    })
}

fn image_style_update() -> Tool {
    Tool::new(
        IMAGE_STYLE_UPDATE,
        "Change an image style",
        "Replace an image style's label and effect chain; its derivative addresses take a new \
         version, and an address of the old one redirects to it. The image styles admin's edit \
         form saves through this tool.",
        Effect::Write,
        ADMINISTER_IMAGE_STYLES,
        |ctx: ToolContext, input: ImageStyleSaveInput| async move {
            require_plugin(&ctx.state)?;
            refuse(style_problems(&input, false))?;
            let effects = serde_json::to_value(stored_effects(&input.effects))
                .map_err(ToolError::internal)?;
            // `changed` only moves forward, so two saves in one second still differ.
            let done = sqlx::query(
                "UPDATE image_style SET label = $2, effects = $3, \
                 changed = GREATEST($4, changed + 1) WHERE name = $1",
            )
            .bind(&input.name)
            .bind(input.label.trim())
            .bind(effects)
            .bind(chrono::Utc::now().timestamp())
            .execute(ctx.state.db())
            .await
            .map_err(ToolError::internal)?;
            if done.rows_affected() == 0 {
                return Err(ToolError::not_found("no image style of that name"));
            }
            image_style::changed(ctx.state.db(), Vec::new()).await;
            Ok(NameOutput { name: input.name })
        },
    )
    .with_describe(|_ctx: ToolContext, input: ImageStyleSaveInput| async move {
        Ok(Description {
            summary: format!(
                "Replace the image style {}'s effects with {} effect(s).",
                input.name,
                input.effects.len()
            ),
            details: serde_json::json!({ "name": input.name, "label": input.label }),
        })
    })
}

fn image_style_delete() -> Tool {
    Tool::new(
        IMAGE_STYLE_DELETE,
        "Delete an image style",
        "Delete an image style; its stored derivatives are removed by the next sweep. The image \
         styles admin's delete form saves through this tool.",
        Effect::Destructive,
        ADMINISTER_IMAGE_STYLES,
        |ctx: ToolContext, input: NameInput| async move {
            require_plugin(&ctx.state)?;
            let done = sqlx::query("DELETE FROM image_style WHERE name = $1")
                .bind(&input.name)
                .execute(ctx.state.db())
                .await
                .map_err(ToolError::internal)?;
            if done.rows_affected() == 0 {
                return Err(ToolError::not_found("no image style of that name"));
            }
            // Its derivatives no longer resolve: the sweep removes them.
            image_style::changed(ctx.state.db(), Vec::new()).await;
            Ok(NameOutput { name: input.name })
        },
    )
    .with_describe(|_ctx: ToolContext, input: NameInput| async move {
        Ok(Description {
            summary: format!("Delete the image style {}.", input.name),
            details: serde_json::json!({ "name": input.name }),
        })
    })
}

// =============================================================================
// Sets
// =============================================================================

/// A set to save.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ImageSetSaveInput {
    /// The set's machine name: lowercase letters, digits and underscores,
    /// starting with a letter. On an update, the set to change.
    pub name: String,
    /// The label shown to people.
    pub label: String,
    /// The widths, in pixels, each made as a derivative.
    pub widths: Vec<u32>,
    /// The formats in preference order: `avif`, `webp`, `jpeg`, `png` or
    /// `original`. The last is the `<img>`'s, each before it a `<source>`.
    pub formats: Vec<String>,
    /// The width the `<img>`'s own `src` names.
    pub fallback_width: i32,
    /// `original`, or an aspect ratio such as `3:2`.
    pub ratio: String,
    /// `scale` keeps the whole picture; `crop` cuts it to the ratio.
    pub fit: String,
}

impl ImageSetSaveInput {
    /// The set this input describes, widths sorted and without repeats,
    /// `jpg` read as `jpeg`.
    pub fn to_set(&self) -> ImageSet {
        let mut widths = self.widths.clone();
        widths.sort_unstable();
        widths.dedup();
        ImageSet {
            id: Uuid::nil(),
            name: self.name.clone(),
            label: self.label.trim().to_string(),
            widths,
            formats: self
                .formats
                .iter()
                .map(|f| f.trim().to_ascii_lowercase())
                .map(|f| if f == "jpg" { "jpeg".to_string() } else { f })
                .collect(),
            fallback_width: self.fallback_width,
            ratio: self.ratio.clone(),
            fit: self.fit.clone(),
            created: 0,
            changed: 0,
        }
    }
}

/// The set's problems as the tool's refusal.
fn refuse_set(set: &ImageSet) -> Result<(), ToolError> {
    refuse(
        set.validate()
            .into_iter()
            .map(|(field, message)| (format!("/{field}"), message))
            .collect(),
    )
}

fn image_set_create() -> Tool {
    Tool::new(
        IMAGE_SET_CREATE,
        "Add an image set",
        "Add an image set: the widths and formats a look draws a responsive picture from, with \
         a fallback width, a ratio and a fit. The image styles admin's set add form saves \
         through this tool.",
        Effect::Write,
        ADMINISTER_IMAGE_STYLES,
        |ctx: ToolContext, input: ImageSetSaveInput| async move {
            require_plugin(&ctx.state)?;
            let set = input.to_set();
            refuse_set(&set)?;
            let now = chrono::Utc::now().timestamp();
            let done = sqlx::query(
                "INSERT INTO image_set (id, name, label, widths, formats, fallback_width, ratio, fit, created, changed) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $9)",
            )
            .bind(Uuid::now_v7())
            .bind(&set.name)
            .bind(&set.label)
            .bind(serde_json::json!(set.widths))
            .bind(serde_json::json!(set.formats))
            .bind(set.fallback_width)
            .bind(&set.ratio)
            .bind(&set.fit)
            .bind(now)
            .execute(ctx.state.db())
            .await;
            match done {
                Ok(_) => {
                    image_style::changed(ctx.state.db(), vec![format!("image_set:{}", set.name)])
                        .await;
                    Ok(NameOutput { name: set.name })
                }
                Err(e) if is_duplicate_name(&e) => Err(ToolError::conflict(
                    "A set of that machine name already exists.",
                    None,
                )),
                Err(e) => Err(ToolError::internal(e)),
            }
        },
    )
    .with_describe(|_ctx: ToolContext, input: ImageSetSaveInput| async move {
        Ok(Description {
            summary: format!(
                "Add the image set {} with {} width(s).",
                input.name,
                input.widths.len()
            ),
            details: serde_json::json!({ "name": input.name, "widths": input.widths, "formats": input.formats }),
        })
    })
}

fn image_set_update() -> Tool {
    Tool::new(
        IMAGE_SET_UPDATE,
        "Change an image set",
        "Replace an image set's label, widths, formats, fallback width, ratio and fit; pages \
         drawn through it are drawn again. The image styles admin's set edit form saves through \
         this tool.",
        Effect::Write,
        ADMINISTER_IMAGE_STYLES,
        |ctx: ToolContext, input: ImageSetSaveInput| async move {
            require_plugin(&ctx.state)?;
            let set = input.to_set();
            refuse_set(&set)?;
            let done = sqlx::query(
                "UPDATE image_set SET label = $2, widths = $3, formats = $4, fallback_width = $5, \
                 ratio = $6, fit = $7, changed = GREATEST($8, changed + 1) WHERE name = $1",
            )
            .bind(&set.name)
            .bind(&set.label)
            .bind(serde_json::json!(set.widths))
            .bind(serde_json::json!(set.formats))
            .bind(set.fallback_width)
            .bind(&set.ratio)
            .bind(&set.fit)
            .bind(chrono::Utc::now().timestamp())
            .execute(ctx.state.db())
            .await
            .map_err(ToolError::internal)?;
            if done.rows_affected() == 0 {
                return Err(ToolError::not_found("no image set of that name"));
            }
            image_style::changed(ctx.state.db(), vec![format!("image_set:{}", set.name)]).await;
            Ok(NameOutput { name: set.name })
        },
    )
    .with_describe(|_ctx: ToolContext, input: ImageSetSaveInput| async move {
        Ok(Description {
            summary: format!("Replace the image set {}'s settings.", input.name),
            details: serde_json::json!({ "name": input.name, "widths": input.widths, "formats": input.formats }),
        })
    })
}

fn image_set_delete() -> Tool {
    Tool::new(
        IMAGE_SET_DELETE,
        "Delete an image set",
        "Delete an image set; a look naming it draws through the content set from then on. The \
         image styles admin's set delete form saves through this tool.",
        Effect::Destructive,
        ADMINISTER_IMAGE_STYLES,
        |ctx: ToolContext, input: NameInput| async move {
            require_plugin(&ctx.state)?;
            let done = sqlx::query("DELETE FROM image_set WHERE name = $1")
                .bind(&input.name)
                .execute(ctx.state.db())
                .await
                .map_err(ToolError::internal)?;
            if done.rows_affected() == 0 {
                return Err(ToolError::not_found("no image set of that name"));
            }
            // A look naming it draws `content` from now on.
            image_style::changed(ctx.state.db(), vec![format!("image_set:{}", input.name)]).await;
            Ok(NameOutput { name: input.name })
        },
    )
    .with_describe(|_ctx: ToolContext, input: NameInput| async move {
        Ok(Description {
            summary: format!("Delete the image set {}.", input.name),
            details: serde_json::json!({ "name": input.name }),
        })
    })
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn style(effects: Vec<EffectInput>) -> ImageStyleSaveInput {
        ImageStyleSaveInput {
            name: "b478h_tool".to_string(),
            label: "Tool".to_string(),
            effects,
        }
    }

    fn effect(kind: &str, width: Option<u32>, height: Option<u32>) -> EffectInput {
        EffectInput {
            effect_type: kind.to_string(),
            width,
            height,
            output_format: None,
        }
    }

    #[test]
    fn a_style_the_form_would_save_has_no_problems() {
        let mut last = effect("desaturate", None, None);
        last.output_format = Some("webp".to_string());
        let input = style(vec![effect("scale", Some(1200), None), last]);
        assert!(style_problems(&input, true).is_empty());
    }

    #[test]
    fn a_style_the_form_would_refuse_is_refused() {
        assert!(!style_problems(&style(Vec::new()), true).is_empty());
        assert!(!style_problems(&style(vec![effect("crop", Some(10), None)]), true).is_empty());
        assert!(!style_problems(&style(vec![effect("blur", None, None)]), true).is_empty());
        assert!(!style_problems(&style(vec![effect("scale", Some(5000), None)]), true).is_empty());
        let mut named = style(vec![effect("scale", Some(10), None)]);
        named.name = "w400".to_string();
        assert!(!style_problems(&named, true).is_empty());
        assert!(
            style_problems(&named, false).is_empty(),
            "an update does not reread the name"
        );
    }
}
