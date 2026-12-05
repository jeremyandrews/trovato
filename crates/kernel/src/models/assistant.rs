//! Conversations: the AI Assistant's table.
//!
//! A [`Conversation`] is one person configuring one thing. Its `transcript` is a
//! JSONB array of [`TranscriptEntry`], written whole on every change, because it
//! is only ever read whole: the page renders all of it and the turn loop feeds
//! all of it to the model.
//!
//! A proposal, a write the model asked for and the person has not applied, is a
//! `tool_proposal` row ([`crate::tools::proposals`]), the one store for every
//! surface. It is a row rather than another transcript entry because it has a
//! lifecycle the transcript does not.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sqlx::{AssertSqlSafe, PgPool};
use uuid::Uuid;

use crate::tenant_scope;

// =============================================================================
// Transcript
// =============================================================================

/// One entry in a conversation's transcript.
///
/// Tagged by `kind` on the wire, so the page and the model builder can both
/// match on it and a new kind can be added without rewriting stored rows.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TranscriptEntry {
    /// Something the person typed.
    User {
        /// What they said.
        text: String,
        /// Epoch seconds.
        ts: i64,
    },
    /// Something the model said.
    Assistant {
        /// What it said.
        text: String,
        /// Epoch seconds.
        ts: i64,
    },
    /// A tool the model called.
    ToolCall {
        /// Provider-assigned id, matching the [`TranscriptEntry::ToolResult`].
        call_id: String,
        /// The tool's name.
        tool: String,
        /// The arguments the model supplied.
        arguments: serde_json::Value,
        /// Epoch seconds.
        ts: i64,
    },
    /// What a tool call produced.
    ToolResult {
        /// The id of the call this answers.
        call_id: String,
        /// The tool's name.
        tool: String,
        /// Whether the call succeeded.
        ok: bool,
        /// One sentence for the person, when the plugin gave one.
        summary: Option<String>,
        /// What the model reads.
        content: String,
        /// Epoch seconds.
        ts: i64,
    },
    /// A write the model asked for, waiting on the person.
    ///
    /// Carries the arguments because rebuilding the next request's message list
    /// means reconstructing the model's own tool call from this entry: without
    /// them the assistant turn that produced the proposal could not be replayed.
    Proposal {
        /// The `tool_proposal` row's id.
        proposal_id: String,
        /// The model's call id for the tool call this stands in for.
        call_id: String,
        /// The tool's name.
        tool: String,
        /// The arguments the model supplied.
        arguments: serde_json::Value,
        /// The plugin's one-sentence description of what applying would do.
        description: String,
        /// How much care applying deserves.
        risk: String,
        /// Epoch seconds.
        ts: i64,
    },
    /// Something the kernel is telling both the person and the model.
    ///
    /// Reaches the model as a user message prefixed `[Trovato] `, which is how
    /// it learns that a proposal was applied or discarded, that history was
    /// dropped, or that a limit was reached.
    Note {
        /// The message.
        text: String,
        /// Epoch seconds.
        ts: i64,
    },
}

impl TranscriptEntry {
    /// The epoch second this entry was written.
    pub fn ts(&self) -> i64 {
        match self {
            Self::User { ts, .. }
            | Self::Assistant { ts, .. }
            | Self::ToolCall { ts, .. }
            | Self::ToolResult { ts, .. }
            | Self::Proposal { ts, .. }
            | Self::Note { ts, .. } => *ts,
        }
    }

    /// Whether this entry starts a new exchange, for history bounding.
    pub fn starts_exchange(&self) -> bool {
        matches!(self, Self::User { .. })
    }
}

/// The current epoch second.
pub fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

// =============================================================================
// Conversation
// =============================================================================

/// Conversation status: `open` or `closed`.
pub const STATUS_OPEN: &str = "open";
/// A conversation that Start over replaced.
pub const STATUS_CLOSED: &str = "closed";

/// One person configuring one thing.
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct Conversation {
    /// Conversation id, in the URL of every API call about it.
    pub id: Uuid,
    /// The person it belongs to. Nobody else can read or write it.
    pub user_id: Uuid,
    /// The plugin that owns the scope.
    pub plugin: String,
    /// The scope name.
    pub scope: String,
    /// The scope id, when the scope takes one.
    pub scope_id: Option<String>,
    /// Page title, from the plugin's context.
    pub title: String,
    /// [`STATUS_OPEN`] or [`STATUS_CLOSED`].
    pub status: String,
    /// The plugin's description of the thing, as of when this opened.
    pub snapshot: String,
    /// Links for the header, as declared by the plugin.
    pub links: serde_json::Value,
    /// The transcript, a JSON array of [`TranscriptEntry`].
    pub transcript: serde_json::Value,
    /// How many messages the person has sent.
    pub message_count: i32,
    /// Total tokens this conversation has cost.
    pub tokens_used: i64,
    /// Epoch seconds.
    pub created: i64,
    /// Epoch seconds of the last change.
    pub changed: i64,
}

impl Conversation {
    /// Decode the transcript.
    ///
    /// An entry that does not decode is skipped rather than failing the read: a
    /// conversation from a future kernel with a kind this one does not know is
    /// still worth showing, minus the entries it cannot render.
    pub fn entries(&self) -> Vec<TranscriptEntry> {
        self.transcript
            .as_array()
            .map(|entries| {
                entries
                    .iter()
                    .filter_map(|entry| serde_json::from_value(entry.clone()).ok())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The header links.
    pub fn link_list(&self) -> Vec<trovato_sdk::types::AssistantLink> {
        serde_json::from_value(self.links.clone()).unwrap_or_default()
    }

    /// Whether this conversation is still open.
    pub fn is_open(&self) -> bool {
        self.status == STATUS_OPEN
    }

    /// Insert a new conversation, on the current request's blog
    /// ([`tenant_scope::write_tenant`]: the default tenant on a single site).
    pub async fn create(pool: &PgPool, conversation: &Conversation) -> Result<()> {
        sqlx::query(
            r#"
            INSERT INTO ai_conversation
                (id, user_id, plugin, scope, scope_id, title, status, snapshot, links,
                 transcript, message_count, tokens_used, created, changed, tenant_id)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)
            "#,
        )
        .bind(conversation.id)
        .bind(conversation.user_id)
        .bind(&conversation.plugin)
        .bind(&conversation.scope)
        .bind(&conversation.scope_id)
        .bind(&conversation.title)
        .bind(&conversation.status)
        .bind(&conversation.snapshot)
        .bind(&conversation.links)
        .bind(&conversation.transcript)
        .bind(conversation.message_count)
        .bind(conversation.tokens_used)
        .bind(conversation.created)
        .bind(conversation.changed)
        .bind(tenant_scope::write_tenant())
        .execute(pool)
        .await
        .context("failed to create conversation")?;
        Ok(())
    }

    /// The caller's open conversation for this scope and id on the current
    /// request's blog, if there is one.
    pub async fn find_open(
        pool: &PgPool,
        user_id: Uuid,
        scope: &str,
        scope_id: Option<&str>,
    ) -> Result<Option<Self>> {
        sqlx::query_as::<_, Self>(AssertSqlSafe(tenant_scope::scoped_sql(
            r#"
            SELECT * FROM ai_conversation
            WHERE user_id = $1 AND scope = $2 AND COALESCE(scope_id, '') = COALESCE($3, '')
              AND status = 'open'/*TENANT*/
            "#,
        )))
        .bind(user_id)
        .bind(scope)
        .bind(scope_id)
        .fetch_optional(pool)
        .await
        .context("failed to look up an open conversation")
    }

    /// One conversation by id, whoever owns it, if it is on the current
    /// request's blog (any blog outside a `host` scope).
    pub async fn find_by_id(pool: &PgPool, id: Uuid) -> Result<Option<Self>> {
        sqlx::query_as::<_, Self>(AssertSqlSafe(tenant_scope::scoped_sql(
            "SELECT * FROM ai_conversation WHERE id = $1/*TENANT*/",
        )))
            .bind(id)
            .fetch_optional(pool)
            .await
            .context("failed to load conversation")
    }

    /// Write the transcript and the counters back.
    ///
    /// Called at the end of a turn **and after every tool execution**, so a crash
    /// mid-turn loses at most one model call rather than the whole exchange.
    pub async fn save_transcript(
        pool: &PgPool,
        id: Uuid,
        entries: &[TranscriptEntry],
        message_count: i32,
        tokens_used: i64,
    ) -> Result<()> {
        let transcript = serde_json::to_value(entries).context("failed to encode transcript")?;
        sqlx::query(AssertSqlSafe(tenant_scope::scoped_sql(
            r#"
            UPDATE ai_conversation
            SET transcript = $2, message_count = $3, tokens_used = $4, changed = $5
            WHERE id = $1/*TENANT*/
            "#,
        )))
        .bind(id)
        .bind(transcript)
        .bind(message_count)
        .bind(tokens_used)
        .bind(now())
        .execute(pool)
        .await
        .context("failed to save transcript")?;
        Ok(())
    }

    /// Close a conversation. Start over is the only thing that does this.
    pub async fn close(pool: &PgPool, id: Uuid) -> Result<()> {
        sqlx::query(AssertSqlSafe(tenant_scope::scoped_sql(
            "UPDATE ai_conversation SET status = 'closed', changed = $2 WHERE id = $1/*TENANT*/",
        )))
            .bind(id)
            .bind(now())
            .execute(pool)
            .await
            .context("failed to close conversation")?;
        Ok(())
    }
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn transcript_entries_are_tagged_by_kind() {
        let entries = vec![
            TranscriptEntry::User {
                text: "hi".into(),
                ts: 1,
            },
            TranscriptEntry::ToolCall {
                call_id: "c1".into(),
                tool: "read_widget".into(),
                arguments: serde_json::json!({}),
                ts: 2,
            },
            TranscriptEntry::Proposal {
                proposal_id: "p1".into(),
                call_id: "c2".into(),
                tool: "set_widget_color".into(),
                arguments: serde_json::json!({"color": "teal"}),
                description: "Set widget color to teal".into(),
                risk: "normal".into(),
                ts: 3,
            },
        ];
        let json = serde_json::to_string(&entries).unwrap();
        assert!(json.contains(r#""kind":"user""#), "{json}");
        assert!(json.contains(r#""kind":"tool_call""#), "{json}");
        assert!(json.contains(r#""kind":"proposal""#), "{json}");

        let back: Vec<TranscriptEntry> = serde_json::from_str(&json).unwrap();
        assert_eq!(back.len(), 3);
        assert!(back[0].starts_exchange());
        assert!(!back[1].starts_exchange());
        assert_eq!(back[2].ts(), 3);
    }

    #[test]
    fn a_proposal_entry_keeps_the_arguments_it_would_be_applied_with() {
        // Not decoration: the next request's message list rebuilds the model's
        // own tool call out of this entry, and cannot without them.
        let json = r#"{"kind":"proposal","proposal_id":"p","call_id":"c","tool":"t",
                       "arguments":{"color":"teal"},"description":"d","risk":"low","ts":1}"#;
        let entry: TranscriptEntry = serde_json::from_str(json).unwrap();
        match entry {
            TranscriptEntry::Proposal { arguments, .. } => {
                assert_eq!(arguments["color"], "teal");
            }
            other => panic!("expected a proposal entry, got {other:?}"),
        }
    }

    #[test]
    fn an_unknown_entry_kind_is_skipped_rather_than_failing_the_whole_transcript() {
        let conversation = Conversation {
            id: Uuid::nil(),
            user_id: Uuid::nil(),
            plugin: "p".into(),
            scope: "s".into(),
            scope_id: None,
            title: "t".into(),
            status: STATUS_OPEN.into(),
            snapshot: String::new(),
            links: serde_json::json!([]),
            transcript: serde_json::json!([
                {"kind": "user", "text": "hi", "ts": 1},
                {"kind": "from_the_future", "whatever": true},
                {"kind": "assistant", "text": "hello", "ts": 2}
            ]),
            message_count: 1,
            tokens_used: 0,
            created: 0,
            changed: 0,
        };
        let entries = conversation.entries();
        assert_eq!(entries.len(), 2);
        assert!(conversation.is_open());
    }
}
