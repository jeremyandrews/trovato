//! HTTP middleware components.
//!
//! Provides rate limiting, metrics collection, path alias resolution,
//! and other request processing layers.

pub mod api_token;
pub mod audit_actor;
pub mod bearer_auth;
pub mod edge_cache;
pub mod error_page;
pub mod install_check;
pub mod language;
pub mod maintenance;
pub mod not_found_log;
pub mod page_cache;
pub mod path_alias;
pub mod query_profiler;
pub mod rate_limit;
pub mod redirect;
pub mod requested_path;
pub mod required_action;
pub mod security_headers;
pub mod session_tracking;
pub mod tenant;
pub mod theme_scope;

pub use api_token::authenticate_api_token;
pub use audit_actor::scope_audit_actor;
pub use bearer_auth::authenticate_bearer_token;
pub use edge_cache::{EdgeCacheConfig, set_cache_headers};
pub use error_page::{ErrorPage, PluginBody, render_error_pages};
pub use install_check::check_installation;
pub use language::{LanguageSource, ResolvedLanguageSource, negotiate_language};
pub use maintenance::check_maintenance;
pub use not_found_log::record_not_found;
pub use page_cache::page_cache_lookup;
pub use path_alias::{EXACT_ALIAS_CAPACITY, path_alias_fallback, resolve_path_alias};
pub use query_profiler::{ServerTimingDetail, track_request_timing};
pub use rate_limit::{
    BUCKETS, Checked, ClientIp, DEFAULT_STATIC_PREFIXES, RateLimitCaller, RateLimitConfig,
    RateLimiter, SiteBudget, SiteRateLimits, bucket_config_key, bucket_env_key, categorize_path,
    categorize_path_with, check_authenticated_rate_limit, check_rate_limit, limit_event_site,
    rate_limit_response, resolve_client_ip, role_config_key, role_env_key, role_key,
};
pub use redirect::check_redirect;
pub use requested_path::{RequestedPath, RequestedPathAndQuery};
pub use required_action::{
    SECOND_FACTOR_SETUP_REQUIRED, SESSION_PASSWORD_CHANGE_REQUIRED, SESSION_SECOND_FACTOR_REQUIRED,
    enforce_required_actions, password_change_required, second_factor_required,
};
pub use security_headers::{SecurityHeaders, inject_security_headers};
pub use session_tracking::track_session;
pub use tenant::{TenantDirectory, TenantResolution, resolve_tenant};
pub use theme_scope::scope_theme;
