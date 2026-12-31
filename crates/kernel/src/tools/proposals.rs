//! Proposals: the writes nobody has applied yet (B419b).
//!
//! The invoker turns a `write` or `destructive` call into a `tool_proposal`
//! row unless the caller is a person in an interactive browser session
//! ([`runs_directly`]). A person with the right to review it applies or rejects
//! it at `/admin/proposals`: [`apply`] runs the tool again through the invoker
//! as that person, on the stored input, so access is checked when it is applied
//! and not when it was asked for. Every proposal and every decision is a
//! `tool_invocation` row.
//!
//! The AI Assistant's proposals live in the same table. Their tool is a
//! plugin's Assistant tool, not a registry tool, so [`apply`] hands those to
//! the plugin dispatch (until B419e makes plugin tools registry tools).

use anyhow::{Context, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{AssertSqlSafe, PgPool};
use uuid::Uuid;

use super::audit;
use super::definition::Effect;
use super::error::ToolError;
use super::invoke::{Origin, declared_descriptor_of, invoke_origin, resolve_user};
use super::principal::{Channel, Credential, Mode, Principal};
use crate::access::profile::ADMINISTER_USERS;
use crate::models::SiteConfig;
use crate::state::AppState;
use crate::tap::UserContext;

/// The permission that lets a person review other people's proposals.
pub const REVIEW_PERMISSION: &str = "apply proposals";

/// Site config key holding the days a proposal stays open.
pub const EXPIRY_CONFIG_KEY: &str = "tools.proposal_expiry_days";

/// Days a proposal stays open when the site has not said.
pub const DEFAULT_EXPIRY_DAYS: i64 = 7;

const MAX_EXPIRY_DAYS: i64 = 3_650;

/// How long one apply may hold a proposal before another may take it over, in
/// seconds (the process running it died).
const CLAIM_SECS: i64 = 300;

/// Longest outcome text a row keeps.
const MAX_OUTCOME_BYTES: usize = 4_000;

/// The states a proposal is in.
pub const PROPOSED: &str = "proposed";
pub const APPLIED: &str = "applied";
pub const REJECTED: &str = "rejected";
pub const EXPIRED: &str = "expired";

/// What a surface is told when a call became a proposal.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct Receipt {
    /// The proposal to ask `proposal_get` about.
    pub proposal_id: Uuid,
    /// One sentence saying what applying it would do.
    pub summary: String,
    /// `write` or `destructive`.
    pub effect: String,
    /// Where a person reviews and applies it.
    pub review_url: String,
}

/// The JSON Schema of a [`Receipt`]: what a surface on which every write
/// becomes a proposal (MCP) advertises as a write tool's output.
///
/// The schema is the same for every tool and caller, so it is built once.
pub fn receipt_schema() -> Value {
    static SCHEMA: std::sync::LazyLock<Value> =
        std::sync::LazyLock::new(super::definition::schema_of::<Receipt>);
    SCHEMA.clone()
}

/// Whether a call runs at once (`true`) or becomes a proposal.
///
/// The one rule for every surface: a person in an interactive browser session
/// (cookie plus CSRF, which the surface checked), or an API token holding the
/// `apply` grant on the JSON API (`TokenGrant::apply`, read for this call). MCP, the Assistant and any in site AI channel never, whatever
/// their credential says.
pub fn runs_directly(
    principal: &Principal,
    channel: Channel,
    grant: Option<&crate::auth_scope::TokenGrant>,
) -> bool {
    match (&principal.credential, channel) {
        (Credential::Session, Channel::Api | Channel::Form) => true,
        (Credential::ApiToken { .. }, Channel::Api) => grant.is_some_and(|g| g.apply),
        _ => false,
    }
}

/// A row of `tool_proposal`.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct Proposal {
    pub id: Uuid,
    pub tool: String,
    pub input: Value,
    pub user_id: Uuid,
    pub requester: Option<String>,
    pub credential_id: Option<Uuid>,
    pub credential_kind: String,
    pub channel: String,
    pub summary: String,
    pub details: Value,
    pub effect: String,
    pub state: String,
    pub outcome: Option<String>,
    pub created: i64,
    pub decided_by: Option<Uuid>,
    pub decided_at: Option<i64>,
    pub expires: i64,
    pub claimed_at: Option<i64>,
    pub conversation_id: Option<Uuid>,
    pub scope: Option<String>,
    pub scope_id: Option<String>,
    /// Whether it would change a person's profile, whose values others may not see.
    #[serde(skip)]
    pub of_profile: bool,
}

/// Whether the proposal `p` is about a profile, or a translation of one, by the
/// `id` it names.
macro_rules! of_profile {
    () => {
        "EXISTS (SELECT 1 FROM item i WHERE i.id = CASE WHEN p.input ->> 'id' \
             ~* '^[0-9a-f]{8}-([0-9a-f]{4}-){3}[0-9a-f]{12}$' THEN (p.input ->> 'id')::uuid END \
         AND (i.kind = 4 OR (i.kind = 8 AND EXISTS (SELECT 1 FROM item o \
              WHERE o.id = i.host_id AND o.kind = 4))))"
    };
}

/// `SELECT <columns> FROM tool_proposal p JOIN users u ON u.id = p.user_id` and
/// `$tail`, as one static string.
macro_rules! select_proposal {
    ($tail:literal) => {
        concat!(
            "SELECT p.id, p.tool, p.input, p.user_id, u.name AS requester, p.credential_id, \
             p.credential_kind, p.channel, p.summary, p.details, p.effect, p.state, p.outcome, \
             p.created, p.decided_by, p.decided_at, p.expires, p.claimed_at, p.conversation_id, \
             p.scope, p.scope_id, ",
            of_profile!(),
            " AS of_profile FROM tool_proposal p JOIN users u ON u.id = p.user_id ",
            $tail
        )
    };
}

/// `sql` with the current request's site filter on `p.tenant_id` where the
/// marker `/*TENANT*/` stands (hosted tenancy part 6): a proposal is read,
/// listed and decided on the site it was made on only. Nothing outside a
/// `host` scope, so a single site's statements are unchanged.
fn scoped(sql: &str) -> String {
    sql.replace(
        "/*TENANT*/",
        &crate::tenant_scope::sql_filter("p.tenant_id"),
    )
}

impl Proposal {
    /// Whether the proposal is a destructive one.
    pub fn is_destructive(&self) -> bool {
        self.effect == Effect::Destructive.as_str()
    }

    /// The input as a person or the audit record should see it: values the
    /// tool's schema marks `x-sensitive` are replaced. A registry tool's schema
    /// is its input schema, kernel tool or plugin tool alike.
    pub fn display_input(&self, state: &AppState) -> Value {
        match declared_descriptor_of(state, &self.tool) {
            Some(tool) => audit::redact(&tool.input_schema, &self.input),
            None => self.input.clone(),
        }
    }

    /// [`Self::display_input`] as the row of `person`'s decision keeps it.
    fn recorded_input(&self, state: &AppState, person: Uuid) -> audit::Input {
        audit::Input::new(
            declared_descriptor_of(state, &self.tool)
                .as_ref()
                .map(|tool| &tool.input_schema),
            self.display_input(state),
            Some(person),
        )
    }

    /// Whether `viewer` may see, apply and reject this proposal: the person
    /// who asked, or anyone holding [`REVIEW_PERMISSION`]. An Assistant
    /// proposal belongs to its conversation's owner alone.
    /// One about a profile is reviewed by who administers accounts, whom alone the
    /// profile's values are for besides the person.
    pub fn reviewable_by(&self, viewer: &UserContext) -> bool {
        if !viewer.authenticated {
            return false;
        }
        if self.user_id == viewer.id {
            return true;
        }
        self.conversation_id.is_none()
            && viewer.can(REVIEW_PERMISSION)
            && (!self.of_profile || viewer.can(ADMINISTER_USERS))
    }
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

/// The days a proposal stays open: the site's setting when it is a positive
/// whole number, otherwise [`DEFAULT_EXPIRY_DAYS`].
pub async fn expiry_days(pool: &PgPool) -> Result<i64> {
    let value = SiteConfig::get(pool, EXPIRY_CONFIG_KEY)
        .await
        .context("failed to read the proposal expiry")?;
    Ok(value
        .and_then(|v| {
            v.as_i64()
                .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
        })
        .filter(|d| *d > 0)
        .map_or(DEFAULT_EXPIRY_DAYS, |d| d.min(MAX_EXPIRY_DAYS)))
}

/// What to store for a new proposal.
pub struct NewProposal<'a> {
    pub id: Uuid,
    pub tool: &'a str,
    pub input: &'a Value,
    /// The input as the audit row may keep it (sensitive values replaced).
    pub audit_input: audit::Input,
    pub principal: &'a Principal,
    pub channel: Channel,
    pub summary: &'a str,
    pub details: Value,
    pub effect: Effect,
    pub conversation: Option<(Uuid, String, Option<String>)>,
}

/// Store a proposal and write its audit row.
///
/// # Errors
///
/// A database failure, or a proposal with no user (nobody can apply it).
pub async fn create(pool: &PgPool, new: NewProposal<'_>) -> Result<Receipt> {
    let user_id = new
        .principal
        .user_id
        .context("a proposal needs a user to attribute it to")?;
    let created = now();
    let expires = created + expiry_days(pool).await? * 86_400;
    let (conversation_id, scope, scope_id) = match new.conversation {
        Some((c, s, i)) => (Some(c), Some(s), i),
        None => (None, None, None),
    };
    sqlx::query(
        "INSERT INTO tool_proposal (id, tool, input, user_id, credential_id, credential_kind, \
         channel, summary, details, effect, state, created, expires, conversation_id, scope, \
         scope_id, tenant_id) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, 'proposed', $11, \
         $12, $13, $14, $15, $16)",
    )
    .bind(new.id)
    .bind(new.tool)
    .bind(new.input)
    .bind(user_id)
    .bind(new.principal.credential.id())
    .bind(new.principal.credential.kind())
    .bind(new.channel.as_str())
    .bind(new.summary)
    .bind(&new.details)
    .bind(new.effect.as_str())
    .bind(created)
    .bind(expires)
    .bind(conversation_id)
    .bind(scope)
    .bind(scope_id)
    .bind(crate::tenant_scope::write_tenant())
    .execute(pool)
    .await
    .context("failed to store the proposal")?;
    let record = audit::Record {
        tool: new.tool.to_string(),
        effect: new.effect.as_str().to_string(),
        channel: new.channel.as_str().to_string(),
        user_id: Some(user_id),
        credential_id: new.principal.credential.id(),
        credential_kind: new.principal.credential.kind().to_string(),
        oauth_client_id: new
            .principal
            .credential
            .oauth_client_id()
            .map(str::to_string),
        input: new.audit_input,
        outcome: "proposal".to_string(),
        proposal_id: Some(new.id),
        duration_ms: 0,
    };
    if let Err(e) = audit::write(pool, record).await {
        tracing::error!(error = %e, "failed to record a proposal");
    }
    Ok(Receipt {
        proposal_id: new.id,
        summary: new.summary.to_string(),
        effect: new.effect.as_str().to_string(),
        review_url: format!("/admin/proposals/{}", new.id),
    })
}

/// One proposal by id, if it was made on the current request's site.
pub async fn find(pool: &PgPool, id: Uuid) -> Result<Option<Proposal>> {
    sqlx::query_as::<_, Proposal>(AssertSqlSafe(scoped(select_proposal!(
        "WHERE p.id = $1/*TENANT*/"
    ))))
    .bind(id)
    .fetch_optional(pool)
    .await
    .context("failed to load a proposal")
}

/// What the listing filters on.
#[derive(Debug, Clone, Default)]
pub struct Filter {
    pub state: Option<String>,
    pub tool: Option<String>,
    pub channel: Option<String>,
    /// A fragment of the requester's name.
    pub requester: Option<String>,
}

/// The listing's `WHERE`, as one static string.
macro_rules! proposal_filter {
    () => {
        concat!(
            "WHERE ($1::text IS NULL OR p.state = $1) \
         AND ($2::text IS NULL OR p.tool = $2) \
         AND ($3::text IS NULL OR p.channel = $3) \
         AND ($4::text IS NULL OR u.name ILIKE '%' || $4 || '%') \
         AND (p.user_id = $5 OR ($6 AND p.conversation_id IS NULL AND ($7 OR NOT ",
            of_profile!(),
            ")))/*TENANT*/"
        )
    };
}

/// One page of the proposals `viewer` may review, newest first, and how many
/// there are. A viewer holding [`REVIEW_PERMISSION`] sees everyone's (not an
/// Assistant conversation's); anyone else sees their own.
pub async fn list(
    pool: &PgPool,
    viewer: &UserContext,
    filter: &Filter,
    limit: i64,
    offset: i64,
) -> Result<(Vec<Proposal>, i64)> {
    let all = viewer.can(REVIEW_PERMISSION);
    let total: i64 = sqlx::query_scalar(AssertSqlSafe(scoped(concat!(
        "SELECT COUNT(*) FROM tool_proposal p JOIN users u ON u.id = p.user_id ",
        proposal_filter!()
    ))))
    .bind(&filter.state)
    .bind(&filter.tool)
    .bind(&filter.channel)
    .bind(&filter.requester)
    .bind(viewer.id)
    .bind(all)
    .bind(viewer.can(ADMINISTER_USERS))
    .fetch_one(pool)
    .await
    .context("failed to count proposals")?;
    let rows = sqlx::query_as::<_, Proposal>(AssertSqlSafe(scoped(concat!(
        select_proposal!(""),
        proposal_filter!(),
        " ORDER BY p.created DESC, p.id DESC LIMIT $8 OFFSET $9"
    ))))
    .bind(&filter.state)
    .bind(&filter.tool)
    .bind(&filter.channel)
    .bind(&filter.requester)
    .bind(viewer.id)
    .bind(all)
    .bind(viewer.can(ADMINISTER_USERS))
    .bind(limit)
    .bind(offset)
    .fetch_all(pool)
    .await
    .context("failed to list proposals")?;
    Ok((rows, total))
}

/// The tools named by the proposals `viewer` may review, for the listing's
/// tool filter (an Assistant plugin tool is not in the registry).
///
/// # Errors
///
/// A database failure.
pub async fn tool_names(pool: &PgPool, viewer: &UserContext) -> Result<Vec<String>> {
    sqlx::query_scalar(AssertSqlSafe(scoped(concat!(
        "SELECT DISTINCT p.tool FROM tool_proposal p \
         WHERE (p.user_id = $1 OR ($2 AND p.conversation_id IS NULL AND ($3 OR NOT ",
        of_profile!(),
        ")))/*TENANT*/ ORDER BY p.tool LIMIT 500",
    ))))
    .bind(viewer.id)
    .bind(viewer.can(REVIEW_PERMISSION))
    .bind(viewer.can(ADMINISTER_USERS))
    .fetch_all(pool)
    .await
    .context("failed to list the proposals' tools")
}

/// Every proposal of an Assistant conversation, oldest first.
pub async fn for_conversation(pool: &PgPool, conversation_id: Uuid) -> Result<Vec<Proposal>> {
    sqlx::query_as::<_, Proposal>(AssertSqlSafe(scoped(select_proposal!(
        "WHERE p.conversation_id = $1/*TENANT*/ ORDER BY p.created, p.id"
    ))))
    .bind(conversation_id)
    .fetch_all(pool)
    .await
    .context("failed to load the conversation's proposals")
}

/// Most proposals one sweep expires; a later sweep takes the rest.
const EXPIRE_BATCH: i64 = 1_000;

/// Expire open proposals past their time, at most 1,000 of them per sweep.
/// Returns how many.
///
/// A proposal an apply has claimed is left alone while the claim is fresh. A
/// stale claim means the apply's process died with the outcome unknown, so the
/// proposal is never run again (an apply never takes a claim over); expiring
/// closes it.
///
/// # Errors
///
/// A database failure.
pub async fn expire(pool: &PgPool) -> Result<u64> {
    let t = now();
    let count: i64 = sqlx::query_scalar(
        "WITH due AS (SELECT id FROM tool_proposal WHERE state = 'proposed' AND expires <= $1 \
         AND (claimed_at IS NULL OR claimed_at < $2) ORDER BY expires LIMIT $3 \
         FOR UPDATE SKIP LOCKED), \
         done AS (UPDATE tool_proposal p SET state = 'expired', decided_at = $1 \
         FROM due WHERE p.id = due.id RETURNING p.id), \
         mirrored AS (UPDATE ai_proposal a SET status = 'discarded', resolved = $1 \
         FROM done WHERE a.id = done.id AND a.status = 'proposed' RETURNING a.id) \
         SELECT COUNT(*) FROM done",
    )
    .bind(t)
    .bind(t - CLAIM_SECS)
    .bind(EXPIRE_BATCH)
    .fetch_one(pool)
    .await
    .context("failed to expire proposals")?;
    Ok(u64::try_from(count).unwrap_or(0))
}

/// Expire proposal `id` if it is open and past its time.
async fn expire_one(pool: &PgPool, id: Uuid) -> Result<()> {
    let t = now();
    sqlx::query(
        "WITH done AS (UPDATE tool_proposal SET state = 'expired', decided_at = $2 \
         WHERE id = $1 AND state = 'proposed' AND expires <= $2 AND claimed_at IS NULL \
         RETURNING id) \
         UPDATE ai_proposal a SET status = 'discarded', resolved = $2 \
         FROM done WHERE a.id = done.id AND a.status = 'proposed'",
    )
    .bind(id)
    .bind(t)
    .execute(pool)
    .await
    .context("failed to expire a proposal")?;
    Ok(())
}

/// Carry a decision on an Assistant proposal over to its `ai_proposal` row,
/// when it has one (the migration copied it), so the previous release, which
/// still reads that table, never offers to run it again after a rollback.
async fn mirror_decision(
    pool: &PgPool,
    id: Uuid,
    status: &str,
    result: Option<&str>,
    by: Uuid,
) -> Result<()> {
    sqlx::query(
        "UPDATE ai_proposal SET status = $2, result = COALESCE($3, result), resolved = $4, \
         resolved_by = $5 WHERE id = $1 AND status = 'proposed'",
    )
    .bind(id)
    .bind(status)
    .bind(result)
    .bind(now())
    .bind(by)
    .execute(pool)
    .await
    .context("failed to mirror a proposal decision")?;
    Ok(())
}

/// Why a decision did not happen.
#[derive(Debug)]
pub enum DecideError {
    /// No such proposal, or the person may not see it.
    NotFound,
    /// It is not open any more (the state it is in).
    Closed(String),
    /// Another apply is running it.
    Busy,
    /// A destructive proposal needs the person to confirm.
    ConfirmRequired,
    /// Running it was refused or failed; it stays open. The words say why.
    Refused(String),
    /// Something broke that the person can do nothing about.
    Internal,
}

impl From<anyhow::Error> for DecideError {
    fn from(e: anyhow::Error) -> Self {
        tracing::error!(error = %e, "proposal decision failed");
        Self::Internal
    }
}

fn cut(text: &str) -> String {
    crate::services::ai_tools::truncate_on_char_boundary(text, MAX_OUTCOME_BYTES)
}

pub(crate) fn refusal_words(error: &ToolError) -> String {
    match error {
        ToolError::Internal => "The change could not be made.".to_string(),
        other => other.to_string(),
    }
}

async fn load_reviewable(
    state: &AppState,
    person: &UserContext,
    id: Uuid,
    confirm: Option<bool>,
) -> Result<Proposal, DecideError> {
    let proposal = find(state.db(), id)
        .await?
        .filter(|p| p.reviewable_by(person))
        .ok_or(DecideError::NotFound)?;
    if proposal.state == PROPOSED && proposal.expires <= now() {
        expire_one(state.db(), proposal.id).await?;
        return Err(DecideError::Closed(EXPIRED.to_string()));
    }
    if proposal.state != PROPOSED {
        return Err(DecideError::Closed(proposal.state));
    }
    if confirm == Some(false) && proposal.is_destructive() {
        return Err(DecideError::ConfirmRequired);
    }
    Ok(proposal)
}

/// Claim proposal `id` for one apply, and say at what time (the claim's
/// token), or `None` when it is not open or another apply holds it.
///
/// A claim is never taken over, however old: an apply whose process died may
/// have made its change before it could record it, so running the proposal
/// again could make the change twice. A stale claim stays until the proposal
/// expires. An Assistant proposal the previous release already decided (its
/// `ai_proposal` row, during a mixed version upgrade) is not open either.
async fn claim(pool: &PgPool, id: Uuid) -> Result<Option<i64>, DecideError> {
    let t = now();
    let result = sqlx::query(AssertSqlSafe(crate::tenant_scope::scoped_sql(
        "UPDATE tool_proposal SET claimed_at = $2 WHERE id = $1/*TENANT*/ AND state = 'proposed' \
         AND expires > $2 AND claimed_at IS NULL \
         AND NOT EXISTS (SELECT 1 FROM ai_proposal a WHERE a.id = $1 AND a.status <> 'proposed')",
    )))
    .bind(id)
    .bind(t)
    .execute(pool)
    .await
    .map_err(|e| DecideError::from(anyhow::Error::from(e)))?;
    Ok((result.rows_affected() == 1).then_some(t))
}

/// What a requester may read of a successful apply: the ids it produced or
/// touched, never the output itself, which was read with the access of the
/// person who applied it.
fn applied_outcome(output: &Value) -> String {
    let mut kept = serde_json::Map::new();
    if let Some(object) = output.as_object() {
        for key in ["id", "stage"] {
            if let Some(value) = object.get(key).filter(|v| v.is_string()) {
                kept.insert(key.to_string(), value.clone());
            }
        }
    }
    if kept.is_empty() {
        "Applied.".to_string()
    } else {
        Value::Object(kept).to_string()
    }
}

/// Apply proposal `id` as `person`: run its tool through the invoker as them,
/// on the stored input, in `execute` mode. Access is checked now. A refusal
/// leaves the proposal open and says why; success closes it.
///
/// `confirmed` is whether the person ticked the confirmation a destructive
/// proposal needs.
pub async fn apply(
    state: &AppState,
    person: Uuid,
    id: Uuid,
    confirmed: bool,
) -> Result<Proposal, DecideError> {
    let principal = Principal::session(person);
    let user = resolve_user(state, &principal)
        .await
        .map_err(|_| DecideError::NotFound)?;
    let proposal = load_reviewable(state, &user, id, Some(confirmed)).await?;
    let Some(token) = claim(state.db(), id).await? else {
        return Err(DecideError::Busy);
    };

    // An Assistant proposal also needs the scope it was made in: a person who
    // has lost the right to use that Assistant may not apply it, wherever they
    // press Apply.
    let gate = if proposal.conversation_id.is_some() {
        crate::services::ai_assistant::may_apply(
            state,
            &user,
            proposal.scope.as_deref(),
            &proposal.tool,
            &proposal.effect,
        )
    } else {
        Ok(())
    };
    let ran: Result<String, String> = match gate {
        Err(words) => Err(words),
        Ok(()) => match invoke_origin(
            state,
            &principal,
            Channel::Form,
            &proposal.tool,
            proposal.input.clone(),
            Mode::Execute,
            Origin::Apply(proposal.id),
        )
        .await
        {
            Ok(done) => Ok(applied_outcome(&done.into_value())),
            Err(error) => Err(refusal_words(&error)),
        },
    };

    let (state_now, text) = match &ran {
        Ok(text) => (APPLIED, text.clone()),
        Err(text) => (PROPOSED, text.clone()),
    };
    let updated = sqlx::query(
        "UPDATE tool_proposal SET state = $2, outcome = $3, claimed_at = NULL, \
         decided_by = CASE WHEN $2 = 'applied' THEN $4 ELSE decided_by END, \
         decided_at = CASE WHEN $2 = 'applied' THEN $5 ELSE decided_at END \
         WHERE id = $1 AND state = 'proposed' AND claimed_at = $6",
    )
    .bind(id)
    .bind(state_now)
    .bind(cut(&text))
    .bind(person)
    .bind(now())
    .bind(token)
    .execute(state.db())
    .await
    .map_err(|e| DecideError::from(anyhow::Error::from(e)))?;
    if updated.rows_affected() != 1 {
        // The claim is ours until we release it, so this is a row someone
        // removed underneath the apply; say what we did.
        tracing::error!(proposal = %id, "an applied proposal could not be closed");
        return Err(DecideError::Internal);
    }
    if proposal.conversation_id.is_some() && ran.is_ok() {
        mirror_decision(state.db(), id, "applied", Some(&cut(&text)), person).await?;
    }
    let proposal = find(state.db(), id).await?.ok_or(DecideError::NotFound)?;
    match ran {
        Ok(_) => Ok(proposal),
        Err(words) => Err(DecideError::Refused(words)),
    }
}

/// Reject proposal `id` as `person`. Nothing runs.
pub async fn reject(
    state: &AppState,
    person: Uuid,
    id: Uuid,
    channel: Channel,
) -> Result<Proposal, DecideError> {
    let principal = Principal::session(person);
    let user = resolve_user(state, &principal)
        .await
        .map_err(|_| DecideError::NotFound)?;
    let proposal = load_reviewable(state, &user, id, None).await?;
    let t = now();
    let updated = sqlx::query(AssertSqlSafe(crate::tenant_scope::scoped_sql(
        "UPDATE tool_proposal SET state = 'rejected', decided_by = $2, decided_at = $3 \
         WHERE id = $1/*TENANT*/ AND state = 'proposed' AND claimed_at IS NULL \
         AND NOT EXISTS (SELECT 1 FROM ai_proposal a WHERE a.id = $1 AND a.status <> 'proposed')",
    )))
    .bind(id)
    .bind(person)
    .bind(t)
    .execute(state.db())
    .await
    .map_err(|e| DecideError::from(anyhow::Error::from(e)))?;
    if updated.rows_affected() != 1 {
        return Err(DecideError::Busy);
    }
    if proposal.conversation_id.is_some() {
        mirror_decision(state.db(), id, "discarded", None, person).await?;
    }
    let record = audit::Record {
        tool: proposal.tool.clone(),
        effect: proposal.effect.clone(),
        channel: channel.as_str().to_string(),
        user_id: Some(person),
        credential_id: None,
        credential_kind: Credential::Session.kind().to_string(),
        oauth_client_id: None,
        input: proposal.recorded_input(state, person),
        outcome: "rejected".to_string(),
        proposal_id: Some(proposal.id),
        duration_ms: 0,
    };
    if let Err(e) = audit::write(state.db(), record).await {
        tracing::error!(error = %e, "failed to record a proposal decision");
    }
    find(state.db(), id).await?.ok_or(DecideError::NotFound)
}

/// Reject every open proposal of an Assistant conversation, and say how many.
/// Start over does this: a proposal whose conversation is gone can never be
/// applied, so leaving it open would be a lie.
///
/// # Errors
///
/// A database failure.
pub async fn discard_open(state: &AppState, conversation_id: Uuid, by: Uuid) -> Result<u64> {
    // A claimed proposal is being applied right now; its apply decides it.
    let closed: Vec<Uuid> = sqlx::query_scalar(
        "UPDATE tool_proposal SET state = 'rejected', decided_by = $2, decided_at = $3 \
         WHERE conversation_id = $1 AND state = 'proposed' AND claimed_at IS NULL \
         RETURNING id",
    )
    .bind(conversation_id)
    .bind(by)
    .bind(now())
    .fetch_all(state.db())
    .await
    .context("failed to discard open proposals")?;
    for id in &closed {
        mirror_decision(state.db(), *id, "discarded", None, by).await?;
        let Some(proposal) = find(state.db(), *id).await? else {
            continue;
        };
        let record = audit::Record {
            tool: proposal.tool.clone(),
            effect: proposal.effect.clone(),
            channel: Channel::Assistant.as_str().to_string(),
            user_id: Some(by),
            credential_id: None,
            credential_kind: Credential::Session.kind().to_string(),
            oauth_client_id: None,
            input: proposal.recorded_input(state, by),
            outcome: "rejected".to_string(),
            proposal_id: Some(proposal.id),
            duration_ms: 0,
        };
        if let Err(e) = audit::write(state.db(), record).await {
            tracing::error!(error = %e, "failed to record a proposal decision");
        }
    }
    Ok(u64::try_from(closed.len()).unwrap_or(u64::MAX))
}
