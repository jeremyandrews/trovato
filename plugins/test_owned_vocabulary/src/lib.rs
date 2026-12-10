//! B108 fixture: a site plugin whose **clubs own vocabularies**.
//!
//! The smallest thing that uses the whole owned-vocabulary surface:
//!
//! - the manifest declares the `club` owner type and its route,
//!   `/club/{owner}/categories`;
//! - the tool `test_owned_vocabulary_create_club` creates a club and its first
//!   vocabulary through `vocabulary::create-owned`;
//! - the tool `test_owned_vocabulary_list_vocabularies` lists them through
//!   `list-owned`;
//! - `tap_vocabulary_owner_access` resolves a club slug to its id and grants
//!   the club's managers (`tov_manager`).

use trovato_sdk::host;
use trovato_sdk::prelude::*;
use trovato_sdk::types::{
    OwnedVocabularyRequest, VocabularyOwnerAccess, VocabularyOwnerAccessRequest,
};

const CREATE_CLUB: &str = "test_owned_vocabulary_create_club";
const LIST_VOCABULARIES: &str = "test_owned_vocabulary_list_vocabularies";

/// May create clubs through the fixture's API.
const PERM_CREATE: &str = "create test clubs";
/// Administers every club's categories (declared in the manifest).
const PERM_ALL_CLUBS: &str = "administer every club's categories";

#[plugin_tap]
pub fn tap_perm() -> Vec<PermissionDefinition> {
    vec![
        PermissionDefinition::new(PERM_CREATE, "Create clubs through the test API"),
        PermissionDefinition::new(PERM_ALL_CLUBS, "Administer the categories of every club"),
    ]
}

#[plugin_tap]
pub fn tap_tools() -> Vec<ToolDeclaration> {
    vec![
        ToolDeclaration::write(
            CREATE_CLUB,
            "Create a club",
            "Create a club and one vocabulary it owns.",
            PERM_CREATE,
        )
        .idempotent(true)
        .input_schema(serde_json::json!({
            "type": "object",
            "properties": {
                "slug": {"type": "string", "minLength": 1},
                "id": {"type": "string"},
                "vocabulary": {"type": "string"},
                "label": {"type": "string"},
                "owner_type": {"type": "string"}
            },
            "required": ["slug"]
        }))
        .output_schema(serde_json::json!({"type": "object"})),
        ToolDeclaration::read(
            LIST_VOCABULARIES,
            "A club's vocabularies",
            "List the vocabularies a club owns.",
            PERM_CREATE,
        )
        .input_schema(serde_json::json!({
            "type": "object",
            "properties": {"slug": {"type": "string", "minLength": 1}},
            "required": ["slug"]
        }))
        .output_schema(serde_json::json!({"type": ["object", "array"]})),
    ]
}

#[plugin_tap]
pub fn tap_tool(request: ToolRequest) -> ToolResponse {
    match request.tool.as_str() {
        CREATE_CLUB => create_club(&request),
        LIST_VOCABULARIES => list_vocabularies(&request),
        other => ToolResponse::not_found(format!("no such tool: {other}")),
    }
}

/// Which club a route's `{owner}` names, and whether this user manages it.
///
/// For the read operation, `view`, the key is the club's id rather than its
/// slug, and a club's managers may read its vocabularies; nobody else is
/// granted, so the kernel hides them from everyone else (B189).
#[plugin_tap]
pub fn tap_vocabulary_owner_access(request: VocabularyOwnerAccessRequest) -> VocabularyOwnerAccess {
    if request.operation == "view" {
        let club_id = request.owner_key;
        return if request.authenticated && manages(&club_id, &request.user_id) {
            VocabularyOwnerAccess::grant(club_id)
        } else {
            VocabularyOwnerAccess::neutral(club_id)
        };
    }
    let Some(club_id) = club_id_of(&request.owner_key) else {
        return VocabularyOwnerAccess::not_found();
    };
    if request.authenticated && manages(&club_id, &request.user_id) {
        VocabularyOwnerAccess::grant(club_id)
    } else {
        // Not a manager: the declared permission still admits.
        VocabularyOwnerAccess::neutral(club_id)
    }
}

fn first_row(json: &str) -> Option<serde_json::Value> {
    serde_json::from_str::<Vec<serde_json::Value>>(json)
        .ok()?
        .into_iter()
        .next()
}

fn club_id_of(slug: &str) -> Option<String> {
    let rows = host::query_raw(
        "SELECT id FROM tov_club WHERE slug = $1",
        &[serde_json::json!(slug)],
    )
    .ok()?;
    first_row(&rows)?.get("id")?.as_str().map(str::to_string)
}

fn manages(club_id: &str, user_id: &str) -> bool {
    host::query_raw(
        "SELECT 1 AS yes FROM tov_manager WHERE club_id = $1 AND user_id = $2::uuid",
        &[serde_json::json!(club_id), serde_json::json!(user_id)],
    )
    .ok()
    .and_then(|rows| first_row(&rows))
    .is_some()
}

/// `{slug, id, vocabulary, label, owner_type?}`: the club and one vocabulary it
/// owns. `owner_type` overrides `club`, so a test can ask for an owner type the
/// plugin does not declare.
fn create_club(request: &ToolRequest) -> ToolResponse {
    let body = &request.input;
    let field = |name: &str| body.get(name).and_then(|v| v.as_str()).unwrap_or_default();
    let (slug, club_id, vocabulary, label) = (
        field("slug"),
        field("id"),
        field("vocabulary"),
        field("label"),
    );
    let owner_type = body
        .get("owner_type")
        .and_then(|v| v.as_str())
        .unwrap_or("club");
    if request.mode == ToolMode::Describe {
        return ToolResponse::described(format!(
            "Would create the club {slug} and its vocabulary {vocabulary}."
        ));
    }

    let inserted = match host::execute_raw(
        "INSERT INTO tov_club (slug, id, name) VALUES ($1, $2, $1) ON CONFLICT (slug) DO NOTHING",
        &[serde_json::json!(slug), serde_json::json!(club_id)],
    ) {
        Ok(rows) => rows,
        Err(code) => {
            return ToolResponse::failed("internal", format!("club write failed with code {code}"));
        }
    };

    let vocabulary_request = OwnedVocabularyRequest::new(owner_type, club_id, vocabulary, label)
        .description("Created by the test fixture")
        .hierarchy(1);
    match host::create_owned_vocabulary(&vocabulary_request) {
        Ok(created) => match serde_json::to_value(&created) {
            Ok(value) => ToolResponse::output(value),
            Err(_) => ToolResponse::failed("internal", "serialize failed"),
        },
        // A refusal is a failed call, not an answer: take back the club this
        // call made, and say the host's code.
        Err(code) => {
            if inserted > 0 {
                let _ = host::execute_raw(
                    "DELETE FROM tov_club WHERE slug = $1 AND id = $2",
                    &[serde_json::json!(slug), serde_json::json!(club_id)],
                );
            }
            let kind = if code == trovato_sdk::host_errors::ERR_VOCABULARY_EXISTS {
                "conflict"
            } else {
                "invalid_input"
            };
            ToolResponse::failed(kind, format!("vocabulary refused, code {code}"))
        }
    }
}

/// The club's vocabularies.
fn list_vocabularies(request: &ToolRequest) -> ToolResponse {
    let Some(club_id) = request.input["slug"].as_str().and_then(club_id_of) else {
        return ToolResponse::not_found("no such club");
    };
    match host::list_owned_vocabularies("club", &club_id) {
        Ok(list) => match serde_json::to_value(&list) {
            Ok(value) => ToolResponse::output(value),
            Err(_) => ToolResponse::failed("internal", "serialize failed"),
        },
        Err(code) => ToolResponse::failed("internal", format!("list failed with code {code}")),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn every_tool_is_named_for_the_plugin() {
        for declaration in __inner_tap_tools() {
            assert!(declaration.name.starts_with("test_owned_vocabulary_"));
        }
    }

    #[test]
    fn the_write_tool_describes_without_changing_anything() {
        assert_tools_describe_without_changing_anything(
            &__inner_tap_tools(),
            __inner_tap_tool,
            |_| serde_json::json!({"slug": "s", "id": "i", "vocabulary": "v", "label": "l"}),
            String::new,
        );
    }
}
