//! Trovato Kernel Library
//!
//! This library exposes kernel internals for integration testing.
//! The main entry point for running the server is the `trovato` binary.

// Items exposed for integration tests and plugin use; not all are consumed by the binary.
#![allow(dead_code)]

pub mod access;
pub mod aggregate;
pub mod assistant;
pub mod audit;
pub mod auth_scope;
pub mod background_fair;
pub mod batch;
pub mod cache;
pub mod canonical;
pub mod catalogue;
pub mod circuit_breaker;
pub mod client_addr;
pub mod config;
pub mod config_storage;
pub mod content;
pub mod cron;
pub mod db;
pub mod display;
pub mod drupal;
pub mod edge_cache;
pub mod error;
pub(crate) mod external_identity;
pub mod file;
pub mod form;
pub mod gather;
pub mod generate;
pub mod group;
pub mod host;
pub mod i18n;
pub mod import;
pub mod inbound;
pub mod lockout;
pub mod mcp;
pub mod menu;
pub mod metrics;
pub mod middleware;
pub mod migrate;
pub mod migration_rule;
pub mod models;
pub(crate) mod net_policy;
pub mod pagination;
pub mod pattern_store;
pub mod permission_model;
pub mod permissions;
pub mod plugin;
pub(crate) mod plugin_http_allow;
pub mod plugin_mail_allow;
pub mod recovery;
pub mod redis_conn;
pub mod release;
pub mod routes;
pub mod search;
pub mod secret_box;
pub mod services;
pub mod session;
pub mod settings_schema;
pub(crate) mod shallow;
pub mod site_problems;
pub mod slots;
pub mod stage;
pub mod state;
pub mod system_log;
pub mod tap;
pub mod telemetry;
pub mod tenant_scope;
pub mod theme;
pub mod timer;
pub mod tls;
pub mod tools;
pub mod update_status;
pub mod votes;
pub mod write_probe;

#[cfg(test)]
mod state_formats;
#[cfg(test)]
mod style_src_guard_tests;
#[cfg(test)]
mod style_src_scan;
#[cfg(test)]
pub(crate) mod test_log;

// Re-export key types for testing
pub use config::Config;
pub use config_storage::{
    ConfigEntity, ConfigFilter, ConfigStorage, DirectConfigStorage, SearchFieldConfig, entity_types,
};
pub use models::stage::{LIVE_STAGE_ID, StageVisibility};
pub use stage::{
    ConflictInfo, ConflictResolution, ConflictType, PublishPhase, PublishResult, Resolution,
    StageService,
};
pub use state::AppState;
