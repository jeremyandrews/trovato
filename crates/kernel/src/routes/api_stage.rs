//! The stage JSON API (B429): list stages, review a stage, publish what was
//! reviewed, discard an entry. Every route is an adapter over a tool
//! (`stage_list`, `stage_review`, `stage_publish`, `stage_discard`, B419d);
//! the permission, the service calls and the conflict answer live in the
//! tools and the invoker.
//!
//! Listing needs `use stages`; review, publish and discard need `publish
//! stages`. A publish whose fingerprint is stale answers `409` with the fresh
//! review under `detail`. A publish or discard from a token without the
//! `apply` grant is a proposal (`202`).

use axum::http::Method;

use super::api::{ApiRoutes, QueryKind, ToolBinding, doc};

/// The stage JSON API, under `/api/v1`.
pub fn api() -> ApiRoutes {
    ApiRoutes::new("stages")
        .tool(
            Method::GET,
            "/stages",
            ToolBinding::new("stage_list"),
            doc("List the stages, with whether each has changes to publish (`use stages`)"),
        )
        .tool(
            Method::GET,
            "/stages/{id}/review",
            ToolBinding {
                path: &[("id", "stage")],
                query: &[
                    ("overwrite", "overwrite", QueryKind::List),
                    ("cancel_on_conflict", "cancel_on_conflict", QueryKind::Flag),
                ],
                ..ToolBinding::new("stage_review")
            },
            doc("What publishing the stage would change, its conflicts, what is held back, and the fingerprint to publish it (`publish stages`). Writes nothing")
                .query(
                    "overwrite",
                    "A conflict to plan with Overwrite (`type:id`); repeatable. Every other conflict is skipped",
                )
                .query(
                    "cancel_on_conflict",
                    "`true` to plan publishing nothing if there is any conflict",
                ),
        )
        .tool(
            Method::POST,
            "/stages/{id}/publish",
            ToolBinding {
                path: &[("id", "stage")],
                ..ToolBinding::new("stage_publish")
            },
            doc("Publish the stage exactly as reviewed (`publish stages`; `X-CSRF-Token`). Body: `{fingerprint, overwrite: [..], cancel_on_conflict}`. 409 with the fresh review under `detail` when the stage or Live changed since")
                .describe("Ask for the plan the review was asked for: the fingerprint covers the plan, so an `overwrite` or `cancel_on_conflict` that changes it does not match, while a key that names no conflict changes nothing."),
        )
        .tool(
            Method::POST,
            "/stages/{id}/discard",
            ToolBinding {
                path: &[("id", "stage")],
                preview: Some("preview"),
                ..ToolBinding::new("stage_discard")
            },
            doc("Remove one entry from the stage, never touching Live (`publish stages`; `X-CSRF-Token`). Body: `{entity}`, e.g. `item:<id>`, `url_alias:<id>`, `menu_link:<id>`, `deletion:item:<id>`. With `preview: true`, only says what would go"),
        )
}
