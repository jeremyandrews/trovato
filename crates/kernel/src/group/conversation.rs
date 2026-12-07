//! Direct messages as private groups (B298d): the shipped, off by default
//! configuration.
//!
//! A conversation is a private group of 2 to 50 members; a message is an item
//! placed in it. Nothing here is storage: it is a [group type](GroupType), an
//! item type's field definition and two gather definitions, all of which a
//! site installs only by calling these functions (or pasting the same config).
//! `docs/groups.md` shows the config and `docs/benchmarks/group-conversations.md`
//! the measured cost at one million conversations.
//!
//! The two gathers read `group_relationship` and `group_stats` through
//! relationships, so the kernel registers both as joinable tables
//! ([`register_gather_tables`]): the first narrowed to the columns a
//! membership listing needs, the second open.

use super::types::{
    GroupContentType, GroupRole, GroupType, GroupVisibility, JoinPolicy, RoleScope,
};
use crate::gather::{JoinableTable, register_joinable_table};

/// The most members one conversation may have.
pub const MAX_MEMBERS: u32 = 50;

/// The site role every signed in user holds.
const AUTHENTICATED: &str = "authenticated user";

/// Make `group_relationship` and `group_stats` reachable from a gather
/// relationship. Idempotent; the group service calls it when it is built.
///
/// `group_relationship` hides `id`, `owner_id` and `data`; a membership row
/// shows its group, kind, target, state and creation time. A `join` to
/// `group_stats` cannot multiply rows: `group_id` is its key.
pub fn register_gather_tables() {
    let relationship = JoinableTable {
        table: "group_relationship".into(),
        columns: Some(
            [
                "group_id",
                "kind",
                "target_type",
                "target_id",
                "state",
                "created",
            ]
            .map(String::from)
            .to_vec(),
        ),
        unique_keys: vec![
            ["group_id", "kind", "target_type", "target_id"]
                .map(String::from)
                .to_vec(),
        ],
        row_scope: None,
    };
    let stats = JoinableTable {
        table: "group_stats".into(),
        columns: None,
        unique_keys: vec![vec!["group_id".to_string()]],
        row_scope: None,
    };
    for table in [relationship, stats] {
        if let Err(e) = register_joinable_table(table) {
            tracing::error!(error = %e, "could not register a group table for gathers");
        }
    }
}

/// The conversation group type `name`, holding messages of type `message`:
/// private, closed to joining, at most [`MAX_MEMBERS`] members, whose members
/// may add members.
///
/// One insider role, `participant`, for every signed in member: view the
/// group and every message, post, and add members. A member edits or deletes
/// only the messages they wrote (`update own content`, `delete own content`);
/// there is no outsider role, and a private type shuts outsiders out anyway.
pub fn group_type(name: &str, message: &str) -> GroupType {
    let mut t = GroupType::new(name, "Conversation", GroupVisibility::Private);
    t.join_policy = JoinPolicy::Closed;
    t.max_members = Some(MAX_MEMBERS);
    t.content_types = vec![GroupContentType {
        item_type: message.to_string(),
        cardinality: 1,
    }];
    t.roles = vec![GroupRole {
        name: "participant".into(),
        label: "Participant".into(),
        scope: RoleScope::Insider,
        site_roles: vec![AUTHENTICATED.into()],
        admin: false,
        permissions: [
            "view group",
            "view content",
            "create content",
            "update own content",
            "delete own content",
            "administer members",
        ]
        .map(String::from)
        .to_vec(),
    }];
    t
}

/// The field definition of the message item type: a body. The author is the
/// item's own `author_id`.
pub fn message_fields() -> serde_json::Value {
    serde_json::json!({
        "fields": [{
            "field_name": "body",
            "field_type": "TextLong",
            "label": "Body",
            "required": true
        }]
    })
}

/// The inbox gather: the conversations the current user is an active member
/// of, the most recently active first.
///
/// An `exists` on `group_relationship` (kind `member`, the current user,
/// state `active`) and a `join` to `group_stats`, which has one row per group,
/// for the sort key.
pub fn inbox_query(group_type: &str) -> serde_json::Value {
    serde_json::json!({
        "base_table": "item",
        "item_type": group_type,
        "stage_aware": true,
        "filters": [{"field": "status", "operator": "equals", "value": 1}],
        "relationships": [
            {
                "name": "me",
                "target_table": "group_relationship",
                "mode": "exists",
                "local_field": "id",
                "foreign_field": "group_id",
                "conditions": [
                    {"field": "kind", "operator": "equals", "value": "member"},
                    {"field": "target_id", "operator": "equals", "value": "current_user"},
                    {"field": "state", "operator": "equals", "value": "active"}
                ]
            },
            {
                "name": "stats",
                "target_table": "group_stats",
                "local_field": "id",
                "foreign_field": "group_id"
            }
        ],
        "sorts": [{"field": "last_activity", "table_alias": "stats", "direction": "desc"}]
    })
}

/// The thread gather: the messages of one conversation, newest first. The
/// conversation is the URL argument `conversation`.
pub fn thread_query(message_type: &str) -> serde_json::Value {
    serde_json::json!({
        "base_table": "item",
        "item_type": message_type,
        "stage_aware": true,
        "filters": [{"field": "status", "operator": "equals", "value": 1}],
        "relationships": [{
            "name": "thread",
            "target_table": "group_relationship",
            "mode": "exists",
            "local_field": "id",
            "foreign_field": "target_id",
            "conditions": [
                {"field": "kind", "operator": "equals", "value": "content"},
                {"field": "group_id", "operator": "equals", "value": {"url_arg": "conversation"}}
            ]
        }],
        "sorts": [{"field": "created", "direction": "desc"}]
    })
}

#[cfg(test)]
#[allow(clippy::expect_used)] // test code: a failed expectation is the failure
mod tests {
    use super::*;
    use crate::gather::QueryDefinition;
    use std::collections::HashSet;

    #[test]
    fn the_type_is_valid_and_private() {
        let t = group_type("conversation", "message");
        t.validate(&HashSet::new()).expect("valid");
        assert!(t.is_private());
        assert_eq!(t.max_members, Some(50));
    }

    #[test]
    fn the_gathers_parse() {
        for json in [inbox_query("conversation"), thread_query("message")] {
            serde_json::from_value::<QueryDefinition>(json).expect("parses");
        }
    }
}
