//! The Inventory as code (hosted tenancy part S3,
//! `docs/design/hosted-tenancy.md`, "Inventory" and "Tables").
//!
//! [`TABLES`] names every table a kernel or in tree plugin migration
//! creates, with its [`TableKind`], the [`ExportKey`] that says how a move
//! finds a site's rows, the violation it carries (if any) and which of the
//! hand kept lists in [`crate::tenant_scope`] it belongs to. [`EXPORT_ORDER`]
//! is the order the move writes the site and both tables in: parents before
//! children.
//!
//! A test reads every migration file and fails, naming the table, when a
//! migration creates a table this registry does not name or the registry
//! names a table no migration creates.
//!
//! **To add a table:** add a [`TableEntry`] to [`TABLES`] (kept sorted by
//! name), add it to [`EXPORT_ORDER`] if it is `Site` or `Both`, and add its
//! row to the `### Tables` table under `## Inventory` in
//! `docs/design/hosted-tenancy.md`.

/// Whose rows a table holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableKind {
    /// Every row is one site's data.
    Site,
    /// A site's rows are its data; the network's rows are the operator's.
    Both,
    /// The install's own, never exported.
    Operator,
    /// A table of a test plugin under `plugins/test_*`, never on an install.
    Fixture,
}

/// How a move finds a site's rows in a table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportKey {
    /// The table's own `tenant_id`.
    OwnTenantId,
    /// The table's own `tenant_id`, secrets sealed again on the target.
    OwnTenantIdResealed,
    /// `tenant_id`, a column the table does not have yet.
    OwnTenantIdToAdd,
    /// `tenant_id` plus the `uri` prefix (files). A file's row carries its
    /// storage URI and its `public_path` (S16), which a move keeps.
    OwnTenantIdAndPrefix,
    /// The `id` of the site itself (the `tenant` table).
    OwnId,
    /// A join to an item.
    ViaItem,
    /// A join to an item or a comment.
    ViaItemOrComment,
    /// A join to an account.
    ViaUser,
    /// A join to an account, secrets hashed again on the target.
    ViaUserRehashed,
    /// A join to an account, secrets sealed again on the target.
    ViaUserResealed,
    /// A join to a role.
    ViaRole,
    /// A join to a group.
    ViaGroup,
    /// A join to a stage.
    ViaStage,
    /// A join to an assistant conversation.
    ViaConversation,
    /// Derived: built again on the target.
    Rebuilt,
    /// Transient (queues, outboxes, tokens, locks): drained or reissued.
    NotExported,
    /// Code shipped: compared by catalogue hash.
    CatalogueHash,
    /// No export key: an operator or fixture table, or a reference plugin
    /// table the design gives no export method (a dash).
    None,
}

/// Which hand kept lists in [`crate::tenant_scope`] a table is a member of.
#[derive(Debug, Clone, Copy)]
pub struct Lists {
    /// Member of `PER_SITE_TABLES`.
    pub per_site: bool,
    /// Member of `SITE_TAGGED_TABLES`.
    pub site_tagged: bool,
    /// Member of `PLUGIN_SITE_TABLES`.
    pub plugin_site: bool,
    /// Member of `KERNEL_WRITTEN_TABLES`.
    pub kernel_written: bool,
    /// Member of `NETWORK_ONLY_TABLES`.
    pub network_only: bool,
}

impl Lists {
    /// Member of none of the lists; entries start here and name only the
    /// lists they are in.
    pub const NONE: Lists = Lists {
        per_site: false,
        site_tagged: false,
        plugin_site: false,
        kernel_written: false,
        network_only: false,
    };
}

/// One table of the Inventory.
#[derive(Debug, Clone, Copy)]
pub struct TableEntry {
    /// The table's name.
    pub name: &'static str,
    /// Whose rows it holds.
    pub kind: TableKind,
    /// How a move finds a site's rows.
    pub export: ExportKey,
    /// The violation id (`V7`) the design's "Violations" names for it.
    pub violation: Option<&'static str>,
    /// The hand kept lists it is in.
    pub lists: Lists,
}

/// Every table, sorted by name.
pub const TABLES: &[TableEntry] = &[
    TableEntry {
        name: "access_rule",
        kind: TableKind::Operator,
        export: ExportKey::None,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "account_audit_key",
        kind: TableKind::Operator,
        export: ExportKey::None,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "admin_preference",
        kind: TableKind::Site,
        export: ExportKey::ViaUser,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "ai_conversation",
        kind: TableKind::Site,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists {
            site_tagged: true,
            ..Lists::NONE
        },
    },
    TableEntry {
        name: "ai_proposal",
        kind: TableKind::Site,
        export: ExportKey::ViaConversation,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "ai_provider_key",
        kind: TableKind::Both,
        export: ExportKey::OwnTenantIdResealed,
        violation: Some("V31"),
        lists: Lists::NONE,
    },
    TableEntry {
        name: "ai_usage_log",
        kind: TableKind::Site,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "api_tokens",
        kind: TableKind::Site,
        export: ExportKey::ViaUser,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "audit_log",
        kind: TableKind::Site,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists::NONE,
    },
    // Who acted in a row a network administrator left on a site: the
    // operator's, so it stays when the site moves (S26).
    TableEntry {
        name: "audit_network_actor",
        kind: TableKind::Operator,
        export: ExportKey::None,
        violation: None,
        lists: Lists {
            network_only: true,
            ..Lists::NONE
        },
    },
    TableEntry {
        name: "audit_placing",
        kind: TableKind::Operator,
        export: ExportKey::None,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "b71_form_submits",
        kind: TableKind::Fixture,
        export: ExportKey::None,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "b83b_form_submits",
        kind: TableKind::Fixture,
        export: ExportKey::None,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "b83b_refuse_forms",
        kind: TableKind::Fixture,
        export: ExportKey::None,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "background_turn",
        kind: TableKind::Operator,
        export: ExportKey::None,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "bg54_coded",
        kind: TableKind::Fixture,
        export: ExportKey::None,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "bg54_note",
        kind: TableKind::Fixture,
        export: ExportKey::None,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "book_page",
        kind: TableKind::Site,
        export: ExportKey::OwnTenantId,
        violation: Some("V25"),
        lists: Lists {
            plugin_site: true,
            ..Lists::NONE
        },
    },
    TableEntry {
        name: "callee_owned",
        kind: TableKind::Fixture,
        export: ExportKey::None,
        violation: None,
        lists: Lists::NONE,
    },
    // What the kernel and the plugins ship, by owner, kind, id and hash (S4).
    TableEntry {
        name: "catalogue_definition",
        kind: TableKind::Operator,
        export: ExportKey::None,
        violation: None,
        lists: Lists::NONE,
    },
    // Which kinds of definition the first start divided between the catalogue,
    // the templates and the sites (S5).
    TableEntry {
        name: "catalogue_split",
        kind: TableKind::Operator,
        export: ExportKey::None,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "category",
        kind: TableKind::Site,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists {
            per_site: true,
            ..Lists::NONE
        },
    },
    TableEntry {
        name: "category_tag",
        kind: TableKind::Both,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists {
            per_site: true,
            ..Lists::NONE
        },
    },
    TableEntry {
        name: "comment_link_name",
        kind: TableKind::Both,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists {
            site_tagged: true,
            ..Lists::NONE
        },
    },
    TableEntry {
        name: "comment_search_fields",
        kind: TableKind::Site,
        export: ExportKey::Rebuilt,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "comment_search_pending",
        kind: TableKind::Site,
        export: ExportKey::Rebuilt,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "config_revision",
        kind: TableKind::Both,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists {
            site_tagged: true,
            ..Lists::NONE
        },
    },
    TableEntry {
        name: "config_stage_association",
        kind: TableKind::Site,
        export: ExportKey::ViaStage,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "config_translation",
        kind: TableKind::Site,
        export: ExportKey::OwnTenantId,
        violation: Some("V18"),
        lists: Lists::NONE,
    },
    TableEntry {
        name: "data_export_job",
        kind: TableKind::Both,
        export: ExportKey::NotExported,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "doc_ingest_mapping",
        kind: TableKind::Site,
        export: ExportKey::OwnTenantId,
        violation: Some("V26"),
        lists: Lists::NONE,
    },
    TableEntry {
        name: "doc_ingest_status",
        kind: TableKind::Site,
        export: ExportKey::OwnTenantId,
        violation: Some("V25"),
        lists: Lists {
            plugin_site: true,
            ..Lists::NONE
        },
    },
    TableEntry {
        name: "editing_lock",
        kind: TableKind::Site,
        export: ExportKey::NotExported,
        violation: None,
        lists: Lists {
            plugin_site: true,
            ..Lists::NONE
        },
    },
    TableEntry {
        name: "email_verification_tokens",
        kind: TableKind::Site,
        export: ExportKey::NotExported,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "erased_account",
        kind: TableKind::Site,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists {
            network_only: true,
            ..Lists::NONE
        },
    },
    TableEntry {
        name: "external_identity",
        kind: TableKind::Site,
        export: ExportKey::OwnTenantId,
        violation: Some("V26"),
        lists: Lists::NONE,
    },
    TableEntry {
        name: "file_managed",
        kind: TableKind::Both,
        export: ExportKey::OwnTenantIdAndPrefix,
        violation: Some("V23"),
        lists: Lists {
            per_site: true,
            ..Lists::NONE
        },
    },
    TableEntry {
        name: "form_state_cache",
        kind: TableKind::Operator,
        export: ExportKey::None,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "gather_export_job",
        kind: TableKind::Both,
        export: ExportKey::NotExported,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "gather_query",
        kind: TableKind::Operator,
        export: ExportKey::CatalogueHash,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "geocode_cache",
        kind: TableKind::Operator,
        export: ExportKey::None,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "group_membership_role",
        kind: TableKind::Site,
        export: ExportKey::ViaGroup,
        violation: None,
        lists: Lists {
            site_tagged: true,
            ..Lists::NONE
        },
    },
    TableEntry {
        name: "group_relationship",
        kind: TableKind::Site,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists {
            site_tagged: true,
            ..Lists::NONE
        },
    },
    TableEntry {
        name: "group_stats",
        kind: TableKind::Site,
        export: ExportKey::ViaGroup,
        violation: None,
        lists: Lists {
            site_tagged: true,
            ..Lists::NONE
        },
    },
    TableEntry {
        name: "group_type",
        kind: TableKind::Both,
        export: ExportKey::OwnTenantId,
        violation: Some("V13"),
        lists: Lists {
            site_tagged: true,
            ..Lists::NONE
        },
    },
    TableEntry {
        name: "image_set",
        kind: TableKind::Site,
        export: ExportKey::OwnTenantId,
        violation: Some("V26"),
        lists: Lists::NONE,
    },
    TableEntry {
        name: "image_style",
        kind: TableKind::Site,
        export: ExportKey::OwnTenantId,
        violation: Some("V26"),
        lists: Lists::NONE,
    },
    TableEntry {
        name: "import_job",
        kind: TableKind::Site,
        export: ExportKey::NotExported,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "inbound_endpoint",
        kind: TableKind::Operator,
        export: ExportKey::None,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "inbound_event",
        kind: TableKind::Both,
        export: ExportKey::NotExported,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "inbound_route",
        kind: TableKind::Both,
        export: ExportKey::NotExported,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "item",
        kind: TableKind::Site,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists {
            per_site: true,
            ..Lists::NONE
        },
    },
    TableEntry {
        name: "item_accessibility",
        kind: TableKind::Site,
        export: ExportKey::ViaItem,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "item_aggregate",
        kind: TableKind::Site,
        export: ExportKey::Rebuilt,
        violation: None,
        lists: Lists {
            site_tagged: true,
            kernel_written: true,
            ..Lists::NONE
        },
    },
    TableEntry {
        name: "item_counter",
        kind: TableKind::Site,
        export: ExportKey::ViaItem,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "item_embed_state",
        kind: TableKind::Site,
        export: ExportKey::ViaItem,
        violation: Some("V26"),
        lists: Lists::NONE,
    },
    TableEntry {
        name: "item_embed_status",
        kind: TableKind::Site,
        export: ExportKey::ViaItem,
        violation: Some("V26"),
        lists: Lists::NONE,
    },
    TableEntry {
        name: "item_embeddings",
        kind: TableKind::Site,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists {
            site_tagged: true,
            ..Lists::NONE
        },
    },
    TableEntry {
        name: "item_field_index",
        kind: TableKind::Site,
        export: ExportKey::Rebuilt,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "item_kind",
        kind: TableKind::Operator,
        export: ExportKey::CatalogueHash,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "item_reference",
        kind: TableKind::Site,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists {
            site_tagged: true,
            kernel_written: true,
            ..Lists::NONE
        },
    },
    TableEntry {
        name: "item_revision",
        kind: TableKind::Site,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists {
            per_site: true,
            ..Lists::NONE
        },
    },
    TableEntry {
        name: "item_tag_index",
        kind: TableKind::Site,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists {
            site_tagged: true,
            kernel_written: true,
            ..Lists::NONE
        },
    },
    TableEntry {
        name: "item_tag_parent",
        kind: TableKind::Site,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists {
            site_tagged: true,
            kernel_written: true,
            ..Lists::NONE
        },
    },
    TableEntry {
        name: "item_type",
        kind: TableKind::Operator,
        export: ExportKey::CatalogueHash,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "item_unique",
        kind: TableKind::Site,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists {
            site_tagged: true,
            kernel_written: true,
            ..Lists::NONE
        },
    },
    TableEntry {
        name: "language",
        kind: TableKind::Both,
        export: ExportKey::OwnTenantId,
        violation: Some("V18"),
        lists: Lists::NONE,
    },
    TableEntry {
        name: "lens_config",
        kind: TableKind::Operator,
        export: ExportKey::CatalogueHash,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "locale_string",
        kind: TableKind::Both,
        export: ExportKey::OwnTenantId,
        violation: Some("V18"),
        lists: Lists::NONE,
    },
    TableEntry {
        name: "mail_outbox",
        kind: TableKind::Both,
        export: ExportKey::NotExported,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "mail_suppression",
        kind: TableKind::Operator,
        export: ExportKey::None,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "menu",
        kind: TableKind::Site,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists {
            per_site: true,
            ..Lists::NONE
        },
    },
    TableEntry {
        name: "message_outbox",
        kind: TableKind::Both,
        export: ExportKey::NotExported,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "not_found_log",
        kind: TableKind::Site,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "oauth_client",
        kind: TableKind::Site,
        export: ExportKey::OwnTenantId,
        violation: Some("V26"),
        lists: Lists::NONE,
    },
    TableEntry {
        name: "oauth_consent",
        kind: TableKind::Site,
        export: ExportKey::NotExported,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "oauth_registered_client",
        kind: TableKind::Site,
        export: ExportKey::NotExported,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "oauth_token_family",
        kind: TableKind::Site,
        export: ExportKey::NotExported,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "pagefind_index_status",
        kind: TableKind::Site,
        export: ExportKey::Rebuilt,
        violation: Some("V16"),
        lists: Lists::NONE,
    },
    TableEntry {
        name: "password_reset_tokens",
        kind: TableKind::Site,
        export: ExportKey::NotExported,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "pb_live_call",
        kind: TableKind::Fixture,
        export: ExportKey::None,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "pb_live_counter",
        kind: TableKind::Fixture,
        export: ExportKey::None,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "pb_live_signup",
        kind: TableKind::Fixture,
        export: ExportKey::None,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "pending_file_erasure",
        kind: TableKind::Operator,
        export: ExportKey::None,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "plugin_migration",
        kind: TableKind::Operator,
        export: ExportKey::None,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "plugin_permission",
        kind: TableKind::Operator,
        export: ExportKey::None,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "plugin_queue",
        kind: TableKind::Both,
        export: ExportKey::NotExported,
        violation: None,
        lists: Lists {
            site_tagged: true,
            ..Lists::NONE
        },
    },
    TableEntry {
        name: "plugin_site_policy",
        kind: TableKind::Operator,
        export: ExportKey::None,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "plugin_status",
        kind: TableKind::Operator,
        export: ExportKey::None,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "plugin_tenant",
        kind: TableKind::Site,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "record_event",
        kind: TableKind::Site,
        export: ExportKey::None,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "record_leak",
        kind: TableKind::Site,
        export: ExportKey::None,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "record_legacy",
        kind: TableKind::Site,
        export: ExportKey::None,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "recovery_codes",
        kind: TableKind::Site,
        export: ExportKey::ViaUser,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "recovery_email_challenges",
        kind: TableKind::Site,
        export: ExportKey::NotExported,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "redirect",
        kind: TableKind::Site,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists {
            per_site: true,
            ..Lists::NONE
        },
    },
    TableEntry {
        name: "role_permissions",
        kind: TableKind::Both,
        export: ExportKey::ViaRole,
        violation: Some("V5"),
        lists: Lists::NONE,
    },
    TableEntry {
        name: "roles",
        kind: TableKind::Both,
        export: ExportKey::OwnTenantId,
        violation: Some("V5"),
        lists: Lists::NONE,
    },
    TableEntry {
        name: "scheduled_timer",
        kind: TableKind::Both,
        export: ExportKey::OwnTenantId,
        violation: Some("V27"),
        lists: Lists::NONE,
    },
    TableEntry {
        name: "search_chunk",
        kind: TableKind::Site,
        export: ExportKey::Rebuilt,
        violation: Some("V16"),
        lists: Lists::NONE,
    },
    TableEntry {
        name: "search_daily",
        kind: TableKind::Site,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists {
            site_tagged: true,
            ..Lists::NONE
        },
    },
    TableEntry {
        name: "search_field_config",
        kind: TableKind::Operator,
        export: ExportKey::CatalogueHash,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "search_index_file",
        kind: TableKind::Site,
        export: ExportKey::Rebuilt,
        violation: Some("V16"),
        lists: Lists::NONE,
    },
    TableEntry {
        name: "search_index_incomplete",
        kind: TableKind::Site,
        export: ExportKey::Rebuilt,
        violation: Some("V16"),
        lists: Lists::NONE,
    },
    TableEntry {
        name: "search_index_queue",
        kind: TableKind::Site,
        export: ExportKey::Rebuilt,
        violation: Some("V16"),
        lists: Lists::NONE,
    },
    TableEntry {
        name: "search_index_state",
        kind: TableKind::Site,
        export: ExportKey::Rebuilt,
        violation: Some("V16"),
        lists: Lists::NONE,
    },
    TableEntry {
        name: "search_page",
        kind: TableKind::Site,
        export: ExportKey::Rebuilt,
        violation: Some("V16"),
        lists: Lists::NONE,
    },
    TableEntry {
        name: "search_page_terms",
        kind: TableKind::Site,
        export: ExportKey::Rebuilt,
        violation: Some("V16"),
        lists: Lists::NONE,
    },
    TableEntry {
        name: "search_query_daily",
        kind: TableKind::Site,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists {
            site_tagged: true,
            ..Lists::NONE
        },
    },
    TableEntry {
        name: "security_audit_log",
        kind: TableKind::Operator,
        export: ExportKey::None,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "site_config",
        kind: TableKind::Both,
        export: ExportKey::OwnTenantId,
        violation: Some("V19"),
        lists: Lists::NONE,
    },
    TableEntry {
        name: "site_gather_query",
        kind: TableKind::Site,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists {
            site_tagged: true,
            ..Lists::NONE
        },
    },
    TableEntry {
        name: "site_item_type",
        kind: TableKind::Site,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists {
            site_tagged: true,
            ..Lists::NONE
        },
    },
    TableEntry {
        name: "site_lens_config",
        kind: TableKind::Site,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists {
            site_tagged: true,
            ..Lists::NONE
        },
    },
    TableEntry {
        name: "site_search_field_config",
        kind: TableKind::Site,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists {
            site_tagged: true,
            ..Lists::NONE
        },
    },
    TableEntry {
        name: "site_stage",
        kind: TableKind::Site,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists {
            site_tagged: true,
            ..Lists::NONE
        },
    },
    TableEntry {
        name: "site_static_file",
        kind: TableKind::Both,
        export: ExportKey::OwnTenantIdAndPrefix,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "site_text_format",
        kind: TableKind::Site,
        export: ExportKey::OwnTenantId,
        violation: Some("V8"),
        lists: Lists {
            site_tagged: true,
            ..Lists::NONE
        },
    },
    TableEntry {
        name: "site_theme_live",
        kind: TableKind::Site,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists {
            site_tagged: true,
            kernel_written: true,
            ..Lists::NONE
        },
    },
    TableEntry {
        name: "site_theme_revision",
        kind: TableKind::Site,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists {
            site_tagged: true,
            kernel_written: true,
            ..Lists::NONE
        },
    },
    TableEntry {
        name: "stage_config",
        kind: TableKind::Site,
        export: ExportKey::ViaStage,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "stage_deletion",
        kind: TableKind::Site,
        export: ExportKey::ViaStage,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "stage_item_revision",
        kind: TableKind::Site,
        export: ExportKey::ViaItem,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "stage_publish",
        kind: TableKind::Site,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists {
            site_tagged: true,
            ..Lists::NONE
        },
    },
    TableEntry {
        name: "stage_published_revision",
        kind: TableKind::Site,
        export: ExportKey::ViaItem,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "stage_retired_copy_translation",
        kind: TableKind::Site,
        export: ExportKey::ViaItem,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "system_log",
        kind: TableKind::Operator,
        export: ExportKey::None,
        violation: None,
        lists: Lists::NONE,
    },
    // Where a site's copy of a network template came from (S4).
    TableEntry {
        name: "template_origin",
        kind: TableKind::Site,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "tenant",
        kind: TableKind::Site,
        export: ExportKey::OwnId,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "tenant_domain",
        kind: TableKind::Site,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "text_format",
        kind: TableKind::Operator,
        export: ExportKey::CatalogueHash,
        violation: Some("V8"),
        lists: Lists::NONE,
    },
    TableEntry {
        name: "tile_placement",
        kind: TableKind::Site,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists {
            per_site: true,
            kernel_written: true,
            ..Lists::NONE
        },
    },
    TableEntry {
        name: "tlt_marker",
        kind: TableKind::Fixture,
        export: ExportKey::None,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "tool_invocation",
        kind: TableKind::Site,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists {
            network_only: true,
            ..Lists::NONE
        },
    },
    TableEntry {
        name: "tool_proposal",
        kind: TableKind::Site,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists {
            site_tagged: true,
            ..Lists::NONE
        },
    },
    TableEntry {
        name: "tov_club",
        kind: TableKind::Fixture,
        export: ExportKey::None,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "tov_manager",
        kind: TableKind::Fixture,
        export: ExportKey::None,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "tpa_notes",
        kind: TableKind::Fixture,
        export: ExportKey::None,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "trovato_release",
        kind: TableKind::Operator,
        export: ExportKey::None,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "url_alias",
        kind: TableKind::Site,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists {
            per_site: true,
            ..Lists::NONE
        },
    },
    TableEntry {
        name: "user_mail_preference",
        kind: TableKind::Site,
        export: ExportKey::ViaUser,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "user_recovery_codes",
        kind: TableKind::Site,
        export: ExportKey::ViaUserRehashed,
        violation: Some("V31"),
        lists: Lists::NONE,
    },
    TableEntry {
        name: "user_roles",
        kind: TableKind::Operator,
        export: ExportKey::None,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "user_subscriptions",
        kind: TableKind::Site,
        export: ExportKey::ViaUser,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "user_tenant",
        kind: TableKind::Site,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "user_tenant_role",
        kind: TableKind::Site,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "user_totp",
        kind: TableKind::Site,
        export: ExportKey::ViaUserResealed,
        violation: Some("V31"),
        lists: Lists::NONE,
    },
    TableEntry {
        name: "users",
        kind: TableKind::Both,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "vote",
        kind: TableKind::Site,
        export: ExportKey::ViaItemOrComment,
        violation: Some("V17"),
        lists: Lists::NONE,
    },
    TableEntry {
        name: "vote_aggregate",
        kind: TableKind::Site,
        export: ExportKey::ViaItemOrComment,
        violation: Some("V17"),
        lists: Lists::NONE,
    },
    TableEntry {
        name: "vote_kind",
        kind: TableKind::Site,
        export: ExportKey::OwnTenantId,
        violation: Some("V17"),
        lists: Lists::NONE,
    },
    TableEntry {
        name: "vote_reaction_count",
        kind: TableKind::Site,
        export: ExportKey::ViaItemOrComment,
        violation: Some("V17"),
        lists: Lists::NONE,
    },
    TableEntry {
        name: "webauthn_credentials",
        kind: TableKind::Site,
        export: ExportKey::ViaUser,
        violation: None,
        lists: Lists::NONE,
    },
    TableEntry {
        name: "webhook",
        kind: TableKind::Site,
        export: ExportKey::OwnTenantId,
        violation: Some("V26"),
        lists: Lists::NONE,
    },
    TableEntry {
        name: "webhook_delivery",
        kind: TableKind::Site,
        export: ExportKey::OwnTenantId,
        violation: Some("V26"),
        lists: Lists::NONE,
    },
    TableEntry {
        name: "write_probe",
        kind: TableKind::Operator,
        export: ExportKey::None,
        violation: None,
        lists: Lists::NONE,
    },
];

/// The `Site` and `Both` tables in the order a move writes them: a table
/// follows every table its foreign keys reference.
pub const EXPORT_ORDER: &[&str] = &[
    "tenant",
    "users",
    "admin_preference",
    "ai_conversation",
    "ai_proposal",
    "ai_provider_key",
    "ai_usage_log",
    "api_tokens",
    "audit_log",
    "comment_link_name",
    "site_gather_query",
    "site_item_type",
    "site_lens_config",
    "site_search_field_config",
    "site_text_format",
    "site_theme_revision",
    "site_theme_live",
    "book_page",
    "category",
    "category_tag",
    "language",
    "menu",
    "item",
    "config_revision",
    "config_stage_association",
    "config_translation",
    "data_export_job",
    "gather_export_job",
    "doc_ingest_mapping",
    "doc_ingest_status",
    "editing_lock",
    "email_verification_tokens",
    "erased_account",
    "external_identity",
    "file_managed",
    "group_relationship",
    "group_membership_role",
    "group_stats",
    "group_type",
    "image_set",
    "image_style",
    "import_job",
    "inbound_event",
    "inbound_route",
    "item_accessibility",
    "item_aggregate",
    "item_counter",
    "item_embed_state",
    "item_embed_status",
    "item_embeddings",
    "item_field_index",
    "item_reference",
    "item_revision",
    "item_tag_index",
    "item_tag_parent",
    "item_unique",
    "locale_string",
    "mail_outbox",
    "message_outbox",
    "not_found_log",
    "oauth_client",
    "oauth_registered_client",
    "oauth_consent",
    "oauth_token_family",
    "pagefind_index_status",
    "password_reset_tokens",
    "plugin_queue",
    "plugin_tenant",
    "record_event",
    "record_leak",
    "record_legacy",
    "recovery_codes",
    "recovery_email_challenges",
    "redirect",
    "roles",
    "role_permissions",
    "template_origin",
    "scheduled_timer",
    "search_chunk",
    "comment_search_fields",
    "comment_search_pending",
    "search_daily",
    "search_index_file",
    "search_index_incomplete",
    "search_index_queue",
    "search_index_state",
    "search_page",
    "search_page_terms",
    "search_query_daily",
    "site_config",
    "site_static_file",
    "stage_config",
    "site_stage",
    "stage_deletion",
    "stage_item_revision",
    "stage_publish",
    "stage_published_revision",
    "stage_retired_copy_translation",
    "tenant_domain",
    "tile_placement",
    "tool_invocation",
    "tool_proposal",
    "url_alias",
    "user_mail_preference",
    "user_recovery_codes",
    "user_subscriptions",
    "user_tenant",
    "user_tenant_role",
    "user_totp",
    "vote",
    "vote_aggregate",
    "vote_kind",
    "vote_reaction_count",
    "webauthn_credentials",
    "webhook",
    "webhook_delivery",
];

/// Foreign keys the order may not honour because the column is nullable
/// and set after both tables exist: `item.current_revision_id` references
/// `item_revision`, which references `item`.
pub const DEFERRED_REFERENCES: &[(&str, &str)] = &[("item", "item_revision")];

/// References a trigger checks and no foreign key declares, which a move has to
/// keep all the same: a menu link item is refused where its menu is not.
pub const TRIGGER_REFERENCES: &[(&str, &str)] = &[("item", "menu")];

/// The registry entry of `table`, if it is named.
pub fn entry(table: &str) -> Option<&'static TableEntry> {
    TABLES.iter().find(|entry| entry.name == table)
}

/// How many tables of `kind` the registry names.
pub fn count(kind: TableKind) -> usize {
    TABLES.iter().filter(|entry| entry.kind == kind).count()
}

#[cfg(test)]
// Tests read fixture files and state invariants with `expect`.
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use crate::tenant_scope::{
        KERNEL_WRITTEN_TABLES, NETWORK_ONLY_TABLES, PER_SITE_TABLES, PLUGIN_SITE_TABLES,
        SITE_TAGGED_TABLES,
    };
    use regex::Regex;
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::{Path, PathBuf};
    use std::sync::OnceLock;

    /// Every migration file, kernel first then plugins, each group in file
    /// name order (the order they run in).
    fn migration_files() -> Vec<PathBuf> {
        let kernel = Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
        let plugins = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins");
        let mut files = sql_files(&kernel);
        let mut dirs: Vec<PathBuf> = std::fs::read_dir(&plugins)
            .expect("plugins directory")
            .map(|e| e.expect("entry").path().join("migrations"))
            .filter(|p| p.is_dir())
            .collect();
        dirs.sort();
        for dir in dirs {
            files.extend(sql_files(&dir));
        }
        files
    }

    fn sql_files(dir: &Path) -> Vec<PathBuf> {
        let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
            .expect("migrations directory")
            .map(|e| e.expect("entry").path())
            .filter(|p| p.extension().is_some_and(|e| e == "sql"))
            .collect();
        files.sort();
        files
    }

    /// The migration files read once per test binary: each file's text with
    /// comments removed, in run order.
    fn sources() -> &'static Vec<String> {
        static SOURCES: OnceLock<Vec<String>> = OnceLock::new();
        SOURCES.get_or_init(|| {
            let comments = Regex::new(r"(?s)/\*.*?\*/|--[^\n]*").expect("regex");
            migration_files()
                .iter()
                .map(|file| {
                    let text = std::fs::read_to_string(file).expect("migration file");
                    comments.replace_all(&text, "").into_owned()
                })
                .collect()
        })
    }

    /// The tables and the references between them that a series of
    /// migration files leaves behind.
    type Scan = (BTreeSet<String>, BTreeMap<String, BTreeSet<String>>);

    /// A table name as written (`"public"."t"`, `public.t`, `t`) reduced to
    /// the bare lower case name.
    fn bare(name: &str) -> String {
        name.rsplit('.')
            .next()
            .unwrap_or(name)
            .trim_matches('"')
            .to_ascii_lowercase()
    }

    /// Follow each statement of each file in order: a table is live from its
    /// `CREATE TABLE` (also `UNLOGGED`, schema qualified, or `AS`) until a
    /// `DROP TABLE`; a rename moves the table and every reference to it; the
    /// references are the `REFERENCES` clauses of the creating statement and
    /// of any `ALTER TABLE` on it.
    fn scan_sql(files: &[&str]) -> Scan {
        let create = Regex::new(
            r#"(?is)\bcreate\s+(?:unlogged\s+)?table\s+(?:if\s+not\s+exists\s+)?((?:"?\w+"?\.)?"?\w+"?)"#,
        )
        .expect("regex");
        let drop =
            Regex::new(r#"(?is)^\s*drop\s+table\s+(?:if\s+exists\s+)?(.+)$"#).expect("regex");
        let rename = Regex::new(
            r#"(?is)^\s*alter\s+table\s+(?:if\s+exists\s+)?(?:only\s+)?((?:"?\w+"?\.)?"?\w+"?)\s+rename\s+to\s+((?:"?\w+"?\.)?"?\w+"?)\s*$"#,
        )
        .expect("regex");
        let alter = Regex::new(
            r#"(?is)^\s*alter\s+table\s+(?:if\s+exists\s+)?(?:only\s+)?((?:"?\w+"?\.)?"?\w+"?)\s+(.*)$"#,
        )
        .expect("regex");
        let references = Regex::new(r#"(?i)references\s+((?:"?\w+"?\.)?"?\w+"?)"#).expect("regex");
        let mut live = BTreeSet::new();
        let mut refs: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let add_refs = |refs: &mut BTreeMap<String, BTreeSet<String>>, table: &str, text: &str| {
            for r in references.captures_iter(text) {
                refs.entry(table.to_owned())
                    .or_default()
                    .insert(bare(&r[1]));
            }
        };
        for text in files {
            for statement in text.split(';') {
                if let Some(caps) = create.captures(statement) {
                    let name = bare(&caps[1]);
                    live.insert(name.clone());
                    refs.remove(&name);
                    add_refs(&mut refs, &name, statement);
                } else if let Some(caps) = drop.captures(statement) {
                    for t in caps[1].split(',') {
                        if let Some(t) = t.split_whitespace().next() {
                            let t = bare(t);
                            live.remove(&t);
                            refs.remove(&t);
                        }
                    }
                } else if let Some(caps) = rename.captures(statement) {
                    let (from, to) = (bare(&caps[1]), bare(&caps[2]));
                    if live.remove(&from) {
                        live.insert(to.clone());
                    }
                    if let Some(own) = refs.remove(&from) {
                        refs.insert(to.clone(), own);
                    }
                    for targets in refs.values_mut() {
                        if targets.remove(&from) {
                            targets.insert(to.clone());
                        }
                    }
                } else if let Some(caps) = alter.captures(statement) {
                    add_refs(&mut refs, &bare(&caps[1]), &caps[2]);
                }
            }
        }
        (live, refs)
    }

    /// The scan of every real migration, computed once per test binary.
    fn scan() -> &'static Scan {
        static SCAN: OnceLock<Scan> = OnceLock::new();
        SCAN.get_or_init(|| {
            let files: Vec<&str> = sources().iter().map(String::as_str).collect();
            let (mut live, mut refs) = scan_sql(&files);
            // A table the kernel replaced by a view stays one: the migrations
            // of the plugin that made it, read after the kernel's, do nothing
            // where the view is.
            for view in crate::tenant_scope::PER_SITE_VIEWS {
                live.remove(*view);
                refs.remove(*view);
            }
            (live, refs)
        })
    }

    #[test]
    fn the_scan_reads_the_ways_a_migration_names_a_table() {
        let (live, _) = scan_sql(&["CREATE TABLE public.s3_a (id int);"]);
        assert!(live.contains("s3_a"), "schema qualified");
        let (live, _) = scan_sql(&["CREATE UNLOGGED TABLE s3_b (id int);"]);
        assert!(live.contains("s3_b"), "unlogged");
        let (live, _) = scan_sql(&["CREATE TABLE s3_c AS SELECT 1 AS id;"]);
        assert!(live.contains("s3_c"), "create table as");
        let (live, _) = scan_sql(&["CREATE TABLE s3_d (id int); DROP TABLE s3_d;"]);
        assert!(live.is_empty(), "dropped");
        let (live, refs) = scan_sql(&["CREATE TABLE s3_e (id int, p int REFERENCES s3_old(id));\
             DROP TABLE IF EXISTS s3_e;\
             CREATE TABLE s3_e (id int, q int REFERENCES s3_new(id));"]);
        assert!(live.contains("s3_e"), "dropped then created again");
        assert_eq!(
            refs["s3_e"],
            BTreeSet::from(["s3_new".to_owned()]),
            "only the current references"
        );
    }

    #[test]
    fn the_scan_follows_a_rename_with_its_references() {
        let (live, refs) = scan_sql(&["CREATE TABLE s3_parent (id int);\
             CREATE TABLE s3_mid (id int, p int REFERENCES s3_parent(id));\
             CREATE TABLE s3_child (id int, m int REFERENCES s3_mid(id));\
             ALTER TABLE s3_mid RENAME TO s3_middle;"]);
        assert!(live.contains("s3_middle") && !live.contains("s3_mid"));
        assert_eq!(refs["s3_middle"], BTreeSet::from(["s3_parent".to_owned()]));
        assert_eq!(refs["s3_child"], BTreeSet::from(["s3_middle".to_owned()]));
        // A later table may take the old name and is its own table.
        let (live, _) = scan_sql(&[
            "CREATE TABLE s3_x (id int); ALTER TABLE s3_x RENAME TO s3_y; CREATE TABLE s3_x (id int);",
        ]);
        assert!(live.contains("s3_x") && live.contains("s3_y"));
    }

    #[test]
    fn the_scan_finds_the_foreign_keys_of_the_real_migrations() {
        let (_, refs) = scan();
        assert!(
            refs["item_revision"].contains("item"),
            "item_revision references item (unquoted target)"
        );
        assert!(refs["item"].contains("users"));
    }

    #[test]
    fn the_order_check_catches_a_child_before_its_parent() {
        let (_, refs) = scan_sql(&[
            "CREATE TABLE s3_p (id int); CREATE TABLE s3_c (p int REFERENCES s3_p(id));",
        ]);
        assert_eq!(
            order_problems(&["s3_c", "s3_p"], &refs, &[], &|_| true).len(),
            1
        );
        assert!(order_problems(&["s3_p", "s3_c"], &refs, &[], &|_| true).is_empty());
        // A parent outside the order must be one the caller accepts.
        assert_eq!(order_problems(&["s3_c"], &refs, &[], &|_| false).len(), 1);
    }

    /// Where a reference points at a table later in `order`, or at a table
    /// outside it that `supplied` does not accept.
    fn order_problems(
        order: &[&str],
        refs: &BTreeMap<String, BTreeSet<String>>,
        deferred: &[(&str, &str)],
        supplied: &dyn Fn(&str) -> bool,
    ) -> Vec<String> {
        let position: BTreeMap<&str, usize> =
            order.iter().enumerate().map(|(i, t)| (*t, i)).collect();
        let mut problems = Vec::new();
        for table in order {
            for target in refs.get(*table).into_iter().flatten() {
                if target == table || deferred.contains(&(*table, target.as_str())) {
                    continue;
                }
                match position.get(target.as_str()) {
                    Some(at) if *at > position[table] => {
                        problems.push(format!("{table} references {target}, which comes later"));
                    }
                    Some(_) => {}
                    None if supplied(target) => {}
                    None => problems.push(format!(
                        "{table} references {target}, which is not in the order"
                    )),
                }
            }
        }
        problems
    }

    #[test]
    fn every_table_a_migration_creates_is_in_the_registry() {
        let (live, _) = scan();
        let missing: Vec<&String> = live.iter().filter(|t| entry(t).is_none()).collect();
        assert!(
            missing.is_empty(),
            "a migration creates {} table(s) the registry does not name: {missing:?}. \
             Add each to TABLES (and EXPORT_ORDER if it is Site or Both) in \
             crates/kernel/src/tenant_scope/inventory.rs, and add its row to the Inventory's \
             `### Tables` in docs/design/hosted-tenancy.md",
            missing.len()
        );
    }

    #[test]
    fn every_table_in_the_registry_is_created_by_a_migration() {
        let (live, _) = scan();
        let stale: Vec<&str> = TABLES
            .iter()
            .map(|e| e.name)
            .filter(|t| !live.contains(*t))
            .collect();
        assert!(
            stale.is_empty(),
            "the registry names {} table(s) no migration creates: {stale:?}. Remove each from \
             TABLES and EXPORT_ORDER in crates/kernel/src/tenant_scope/inventory.rs and from the \
             Inventory's `### Tables` in docs/design/hosted-tenancy.md",
            stale.len()
        );
    }

    #[test]
    fn the_registry_is_sorted_and_names_each_table_once() {
        let names: Vec<&str> = TABLES.iter().map(|e| e.name).collect();
        let mut sorted = names.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(names, sorted, "TABLES must be sorted by name, no repeats");
    }

    #[test]
    fn the_export_order_holds_the_site_and_both_tables_parents_first() {
        let mut refs = scan().1.clone();
        for (table, target) in TRIGGER_REFERENCES {
            refs.entry((*table).to_owned())
                .or_default()
                .insert((*target).to_owned());
        }
        let exported: BTreeSet<&str> = TABLES
            .iter()
            .filter(|e| matches!(e.kind, TableKind::Site | TableKind::Both))
            .map(|e| e.name)
            .collect();
        let ordered: BTreeSet<&str> = EXPORT_ORDER.iter().copied().collect();
        assert_eq!(
            EXPORT_ORDER.len(),
            ordered.len(),
            "EXPORT_ORDER repeats a table"
        );
        assert_eq!(
            exported, ordered,
            "EXPORT_ORDER must hold exactly the Site and Both tables"
        );
        // A parent outside the order is accepted only when the install
        // supplies it before any site data: an operator or fixture table.
        let problems = order_problems(EXPORT_ORDER, &refs, DEFERRED_REFERENCES, &|t| {
            entry(t).is_some_and(|e| matches!(e.kind, TableKind::Operator | TableKind::Fixture))
        });
        assert!(
            problems.is_empty(),
            "EXPORT_ORDER does not put parents first: {problems:?}"
        );
    }

    fn flagged(pick: fn(&Lists) -> bool) -> BTreeSet<&'static str> {
        TABLES
            .iter()
            .filter(|e| pick(&e.lists))
            .map(|e| e.name)
            .collect()
    }

    #[test]
    fn the_hand_kept_lists_match_the_registry() {
        let cases: [(&str, &[&str], BTreeSet<&str>); 5] = [
            ("PER_SITE_TABLES", PER_SITE_TABLES, flagged(|l| l.per_site)),
            (
                "SITE_TAGGED_TABLES",
                SITE_TAGGED_TABLES,
                flagged(|l| l.site_tagged),
            ),
            (
                "PLUGIN_SITE_TABLES",
                PLUGIN_SITE_TABLES,
                flagged(|l| l.plugin_site),
            ),
            (
                "KERNEL_WRITTEN_TABLES",
                KERNEL_WRITTEN_TABLES,
                flagged(|l| l.kernel_written),
            ),
            (
                "NETWORK_ONLY_TABLES",
                NETWORK_ONLY_TABLES,
                flagged(|l| l.network_only),
            ),
        ];
        for (name, list, from_registry) in cases {
            let members: BTreeSet<&str> = list.iter().copied().collect();
            assert_eq!(members.len(), list.len(), "{name} repeats a table");
            assert_eq!(
                members, from_registry,
                "{name} and the registry's flags disagree"
            );
        }
    }

    #[test]
    fn file_managed_carries_its_public_path_under_its_export_key() {
        // S16: a file's bytes are under its site's prefix and its address is
        // `public_path`; a move finds the rows by `tenant_id` and the prefix,
        // and carries both columns. V20 is closed; the files placed before it
        // (V23) stay outside their prefix until S17.
        let file = entry("file_managed").expect("file_managed is registered");
        assert_eq!(file.kind, TableKind::Both);
        assert_eq!(file.export, ExportKey::OwnTenantIdAndPrefix);
        assert_eq!(file.violation, Some("V23"));
        assert!(EXPORT_ORDER.contains(&"file_managed"));
        let adds = Regex::new(
            r"(?is)alter\s+table\s+(if\s+exists\s+)?file_managed\s+add\s+column\s+(if\s+not\s+exists\s+)?public_path\b",
        )
        .expect("regex");
        assert!(
            sources().iter().any(|text| adds.is_match(text)),
            "a migration adds file_managed.public_path"
        );
    }

    #[test]
    fn the_registry_counts_are_the_designs_with_its_corrections() {
        // The design's Inventory said 82 site, 17 both (18 with `gather_export_job`), 15 operator (16 with `background_turn`) and 9
        // fixtures; `item_embed_state` (plugin `trovato_semantic`) is the
        // one site table added since it was written; `item_kind` (BG11 part 5a) is
        // an operator table beside `item_type`; `item_aggregate` and
        // `item_tag_index` (BG11 part 7) are site tables; the inbound tables
        // (B484a) are two both and one operator; `gather_export_job` (BG11
        // part 15) is a both table, and so is `site_static_file` (BG85h);
        // `image_set` (plugin `trovato_image_styles`, B478h) is a site table
        // beside `image_style`, and so are the three OAuth tables beside
        // `oauth_client` (B419g); `menu` (BG100) is one
        // too, and `menu_link` went with BG15 part 20; `write_probe` and `trovato_release` (B552) are
        // operator tables; `ai_provider_key` (B607) is a both table. `file_reference`
        // went with BG15 part 6b, and `comment`, a view since, with BG11 part 9;
        // `tile_placement` (BG15 part 14) is a site table, `tile` went with
        // BG15 part 15, and `item_tag_parent` (BG11 part 12) is a site table too;
        // `item_translation` is a view since BG167, and `category_tag_hierarchy`
        // one since BG11 part 13. S4 added `template_origin` (site) and
        // `catalogue_definition` (operator), S5 `catalogue_split` (operator),
        // S26 `audit_network_actor` and `audit_placing` (operator), S11
        // `site_lens_config` and `site_search_field_config` (site), after which
        // `lens_config` and `search_field_config` are the operator's.
        // `comment_link_name` (BG11 part 10) is a both table, and
        // `search_index_incomplete` (B663) a site table beside
        // `search_index_queue`; so are
        // `comment_search_fields` and `comment_search_pending` (BG11 part 11). S8 made
        // `category` a site table: every site has its own. S7 added
        // `site_gather_query` (site), after which `gather_query` is the operator's. S9
        // added `site_stage` (site).
        assert_eq!(count(TableKind::Site), 95);
        assert_eq!(count(TableKind::Both), 21);
        assert_eq!(count(TableKind::Operator), 27);
        assert_eq!(count(TableKind::Fixture), 13);
    }
}
