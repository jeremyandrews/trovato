//! The stage JSON API (B429): list stages, review a stage, publish what was
//! reviewed, discard an entry, and review and carry out the undo of a
//! publish (B432). Every route is an adapter over a tool (`stage_list`,
//! `stage_review`, `stage_publish`, `stage_discard`, B419d;
//! `undo_stage_publish_review`, `undo_stage_publish`, B432);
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
        .tool(
            Method::GET,
            "/stage-publishes/{id}/undo-review",
            ToolBinding {
                path: &[("id", "publish")],
                query: &[("overwrite", "overwrite", QueryKind::List)],
                ..ToolBinding::new("undo_stage_publish_review")
            },
            doc("What undoing a publish would change: Live returns to how it was before it for everything it touched, each Live edit since as a conflict, and the fingerprint to undo it (`publish stages`). Changes nothing: until the undo is prepared (POST `undo` with `review: true`) it answers `prepared: false` with what goes back and no review")
                .query(
                    "overwrite",
                    "A conflict to plan with Overwrite (`type:id`); repeatable. Every other conflict is skipped, keeping the Live edit",
                ),
        )
        .tool(
            Method::POST,
            "/stage-publishes/{id}/undo",
            ToolBinding {
                path: &[("id", "publish")],
                ..ToolBinding::new("undo_stage_publish")
            },
            doc("Undo a publish exactly as reviewed (`publish stages`; `X-CSRF-Token`). Body: `{fingerprint, overwrite: [..]}`, or `{review: true}` to prepare the undo and answer its review without publishing. 409 with the fresh review under `detail` when Live changed since. The undo is itself a publish, recorded and undoable"),
        )
}
