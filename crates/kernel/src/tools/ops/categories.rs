//! `category_list`, `category_list_tags`: category vocabularies and their
//! tags, by the same read rule as the category API (B189) — an owner's
//! vocabulary only to a caller who may see that owner.

use serde::Deserialize;

use crate::content::owned_vocabulary;
use crate::models::{Category, Tag};
use crate::pagination::Page;
use crate::routes::helpers::is_valid_machine_name;
use crate::tools::{Effect, ToolDef};

/// What `category_list` takes: nothing.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct CategoryListInput {}

/// What `category_list_tags` takes.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct CategoryListTagsInput {
    /// Category machine name (e.g. "topics").
    pub category_id: String,
}

pub(super) fn definitions() -> Vec<ToolDef> {
    vec![list(), list_tags()]
}

fn list() -> ToolDef {
    ToolDef::builder::<CategoryListInput, Page<Category>>(
        "category_list",
        "List categories",
        "List all categories. Returns each category's machine name, label, description, and \
         hierarchy type.",
    )
    .effect(Effect::Read)
    .idempotent(true)
    .permission("access content")
    .execute(|ctx, _input: CategoryListInput| async move {
        let categories = owned_vocabulary::visible_categories(&ctx.state, &ctx.principal).await?;
        Ok(Page::all(categories))
    })
    .build()
}

fn list_tags() -> ToolDef {
    ToolDef::builder::<CategoryListTagsInput, Page<Tag>>(
        "category_list_tags",
        "List tags in a category",
        "List all tags within a specific category. Provide the category machine name. \
         Returns tag ID, label, description, and weight.",
    )
    .effect(Effect::Read)
    .idempotent(true)
    .permission("access content")
    .execute(|ctx, input: CategoryListTagsInput| async move {
        if !is_valid_machine_name(&input.category_id) {
            anyhow::bail!(
                "invalid category_id: must be lowercase letters, digits, and underscores"
            );
        }
        // A vocabulary the caller may not read answers as one that does not
        // exist: no tags.
        let readable =
            owned_vocabulary::visible_category(&ctx.state, &ctx.principal, &input.category_id)
                .await?
                .is_some();
        let tags = if readable {
            ctx.state.categories().list_tags(&input.category_id).await?
        } else {
            Vec::new()
        };
        Ok(Page::all(tags))
    })
    .build()
}
