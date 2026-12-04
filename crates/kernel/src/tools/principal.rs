//! Who is calling, through which credential, and by which surface.

use uuid::Uuid;

/// How the caller proved who they are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Credential {
    /// A browser session.
    Session,
    /// An API token (its id, never the token).
    ApiToken { id: Option<Uuid> },
    /// An OAuth token: the client it was issued to, and the token's id.
    OAuth { client_id: String, id: Option<Uuid> },
    /// Nobody signed in.
    Anonymous,
}

impl Credential {
    /// The word the audit row stores.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Session => "session",
            Self::ApiToken { .. } => "api_token",
            Self::OAuth { .. } => "oauth",
            Self::Anonymous => "none",
        }
    }

    /// The credential's own id, when it has one.
    pub fn id(&self) -> Option<Uuid> {
        match self {
            Self::ApiToken { id } | Self::OAuth { id, .. } => *id,
            _ => None,
        }
    }

    /// The OAuth client, when the credential is an OAuth token.
    pub fn oauth_client_id(&self) -> Option<&str> {
        match self {
            Self::OAuth { client_id, .. } => Some(client_id),
            _ => None,
        }
    }
}

/// Who is calling: a user (or nobody) and the credential they presented. The
/// invoker loads the user's account and permissions fresh on every call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Principal {
    pub user_id: Option<Uuid>,
    pub credential: Credential,
}

impl Principal {
    /// A signed-in browser session.
    pub fn session(user_id: Uuid) -> Self {
        Self {
            user_id: Some(user_id),
            credential: Credential::Session,
        }
    }

    /// An API token. `token_id` is the token's row id.
    pub fn api_token(user_id: Uuid, token_id: Uuid) -> Self {
        Self {
            user_id: Some(user_id),
            credential: Credential::ApiToken {
                id: (!token_id.is_nil()).then_some(token_id),
            },
        }
    }

    /// An API token whose id is not known to the caller.
    pub fn api_token_unidentified(user_id: Uuid) -> Self {
        Self {
            user_id: Some(user_id),
            credential: Credential::ApiToken { id: None },
        }
    }

    /// An OAuth token issued to `client_id`.
    pub fn oauth(user_id: Uuid, client_id: impl Into<String>) -> Self {
        Self {
            user_id: Some(user_id),
            credential: Credential::OAuth {
                client_id: client_id.into(),
                id: None,
            },
        }
    }

    /// Nobody signed in.
    pub fn anonymous() -> Self {
        Self {
            user_id: None,
            credential: Credential::Anonymous,
        }
    }
}

/// The surface a call came in by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Channel {
    /// The JSON API.
    Api,
    /// The MCP server.
    Mcp,
    /// The AI Assistant.
    Assistant,
    /// An AI feature inside the site.
    SiteAi,
    /// The HTML forms.
    Form,
}

impl Channel {
    /// The word the audit row stores.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Api => "api",
            Self::Mcp => "mcp",
            Self::Assistant => "assistant",
            Self::SiteAi => "site_ai",
            Self::Form => "form",
        }
    }

    /// Whether a model is the caller on this surface: the AI token budget
    /// applies.
    pub fn is_ai(self) -> bool {
        matches!(self, Self::Mcp | Self::Assistant | Self::SiteAi)
    }
}

/// What the invoker is asked to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Run the tool.
    Execute,
    /// Say what running it would do, and change nothing.
    Describe,
}
