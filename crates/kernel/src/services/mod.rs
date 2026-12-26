//! Kernel services.
//!
//! Core services (`user`, `role`) are always present in `AppState`.
//! Plugin-optional services (`comment`, `content_lock`, etc.) are
//! wrapped in `Option<Arc<...>>` and initialized only when the
//! corresponding plugin is enabled.

pub mod access_rule;
pub mod account_access;
pub mod ai_assistant;
pub mod ai_chat;
pub mod ai_profile;
pub mod ai_provider;
pub mod ai_switch;
pub mod ai_token_budget;
pub mod ai_tools;
pub mod anonymous_release;
pub mod api_token;
pub mod audit;
pub mod comment;
pub mod content_lock;
pub mod crypto_keys;
pub mod data_export;
pub mod doc_convert;
pub mod domain_check;
pub mod domain_rewrite;
pub mod email;
pub mod email_templates;
pub mod file_scan;
pub mod geo;
pub mod image_set;
pub mod image_style;
pub mod install;
pub mod limit_events;
pub mod limit_report;
pub mod locale;
pub mod mail_log;
pub mod mail_slot;
pub mod mail_transport;
pub mod mail_worker;
pub mod menu_link;
pub mod message;
pub mod oauth;
pub mod oauth_client;
pub mod operator;
pub mod pathauto;
pub mod people;
pub mod permission_grid;
pub mod recovery_builtins;
pub mod recovery_flow;
pub mod redirect;
pub mod reserved_path;
pub mod role;
pub mod session_registry;
pub mod site_items;
pub mod site_menu;
pub mod site_roles;
pub mod site_settings;
pub mod system_account;
pub mod tenant_service;
pub mod text_translate;
pub mod tile;
pub mod tile_edit;
pub mod totp;
pub mod url_alias;
pub mod user;
pub mod user_erasure;
pub mod webauthn;
