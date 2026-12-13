//! The Inventory as code (hosted tenancy part S3,
//! `docs/design/hosted-tenancy.md`, "Inventory" and "Tables").
//!
//! [`TABLES`] names every table a kernel or in tree plugin migration
//! creates, with its [`TableKind`], the [`ExportKey`] that says how a move
//! finds a blog's rows, the violation it carries (if any) and which of the
//! hand kept lists in [`crate::tenant_scope`] it belongs to. [`EXPORT_ORDER`]
//! is the order the move writes the blog and both tables in: parents before
//! children.
//!
//! A test reads every migration file and fails, naming the table, when a
//! migration creates a table this registry does not name or the registry
//! names a table no migration creates.
//!
//! **To add a table:** add a [`TableEntry`] to [`TABLES`] (kept sorted by
//! name), add it to [`EXPORT_ORDER`] if it is `Blog` or `Both`, and add its
//! row to the `### Tables` table under `## Inventory` in
//! `docs/design/hosted-tenancy.md`.

/// Whose rows a table holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableKind {
    /// Every row is one blog's data.
    Blog,
    /// A blog's rows are its data; the network's rows are the operator's.
    Both,
    /// The install's own, never exported.
    Operator,
    /// A table of a test plugin under `plugins/test_*`, never on an install.
    Fixture,
}

/// How a move finds a blog's rows in a table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportKey {
    /// The table's own `tenant_id`.
    OwnTenantId,
    /// `tenant_id`, a column the table does not have yet.
    OwnTenantIdToAdd,
    /// `tenant_id` plus the `uri` prefix (files).
    OwnTenantIdAndPrefix,
    /// The `id` of the blog itself (the `tenant` table).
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
    /// Not exported and not a blog's: operator or fixture tables.
    None,
}

/// Which hand kept lists in [`crate::tenant_scope`] a table is a member of.
#[derive(Debug, Clone, Copy)]
pub struct Lists {
    /// Member of `PER_BLOG_TABLES`.
    pub per_blog: bool,
    /// Member of `BLOG_TAGGED_TABLES`.
    pub blog_tagged: bool,
    /// Member of `PLUGIN_BLOG_TABLES`.
    pub plugin_blog: bool,
    /// Member of `KERNEL_WRITTEN_TABLES`.
    pub kernel_written: bool,
    /// Member of `NETWORK_ONLY_TABLES`.
    pub network_only: bool,
}

/// One table of the Inventory.
#[derive(Debug, Clone, Copy)]
pub struct TableEntry {
    /// The table's name.
    pub name: &'static str,
    /// Whose rows it holds.
    pub kind: TableKind,
    /// How a move finds a blog's rows.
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
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "account_audit_key",
        kind: TableKind::Operator,
        export: ExportKey::None,
        violation: None,
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "admin_preference",
        kind: TableKind::Blog,
        export: ExportKey::ViaUser,
        violation: None,
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "ai_conversation",
        kind: TableKind::Blog,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists {
            per_blog: false,
            blog_tagged: true,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "ai_proposal",
        kind: TableKind::Blog,
        export: ExportKey::ViaConversation,
        violation: None,
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "ai_usage_log",
        kind: TableKind::Blog,
        export: ExportKey::ViaUser,
        violation: Some("V29"),
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "api_tokens",
        kind: TableKind::Blog,
        export: ExportKey::ViaUser,
        violation: None,
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "audit_log",
        kind: TableKind::Blog,
        export: ExportKey::OwnTenantId,
        violation: Some("V29"),
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: true,
        },
    },
    TableEntry {
        name: "b71_form_submits",
        kind: TableKind::Fixture,
        export: ExportKey::None,
        violation: None,
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "b83b_form_submits",
        kind: TableKind::Fixture,
        export: ExportKey::None,
        violation: None,
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "b83b_refuse_forms",
        kind: TableKind::Fixture,
        export: ExportKey::None,
        violation: None,
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "bg54_coded",
        kind: TableKind::Fixture,
        export: ExportKey::None,
        violation: None,
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "bg54_note",
        kind: TableKind::Fixture,
        export: ExportKey::None,
        violation: None,
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "blog_item_type",
        kind: TableKind::Blog,
        export: ExportKey::OwnTenantId,
        violation: Some("V7"),
        lists: Lists {
            per_blog: false,
            blog_tagged: true,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "blog_text_format",
        kind: TableKind::Blog,
        export: ExportKey::OwnTenantId,
        violation: Some("V8"),
        lists: Lists {
            per_blog: false,
            blog_tagged: true,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "book_page",
        kind: TableKind::Blog,
        export: ExportKey::OwnTenantId,
        violation: Some("V25"),
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: true,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "callee_owned",
        kind: TableKind::Fixture,
        export: ExportKey::None,
        violation: None,
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "category",
        kind: TableKind::Both,
        export: ExportKey::OwnTenantId,
        violation: Some("V11"),
        lists: Lists {
            per_blog: true,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "category_tag",
        kind: TableKind::Both,
        export: ExportKey::OwnTenantId,
        violation: Some("V12"),
        lists: Lists {
            per_blog: true,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "category_tag_hierarchy",
        kind: TableKind::Blog,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists {
            per_blog: true,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "comment",
        kind: TableKind::Blog,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists {
            per_blog: true,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "config_revision",
        kind: TableKind::Both,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists {
            per_blog: false,
            blog_tagged: true,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "config_stage_association",
        kind: TableKind::Blog,
        export: ExportKey::ViaStage,
        violation: Some("V12"),
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "config_translation",
        kind: TableKind::Blog,
        export: ExportKey::OwnTenantId,
        violation: Some("V18"),
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "data_export_job",
        kind: TableKind::Both,
        export: ExportKey::NotExported,
        violation: None,
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "doc_ingest_mapping",
        kind: TableKind::Blog,
        export: ExportKey::OwnTenantId,
        violation: Some("V26"),
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "doc_ingest_status",
        kind: TableKind::Blog,
        export: ExportKey::OwnTenantId,
        violation: Some("V25"),
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: true,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "editing_lock",
        kind: TableKind::Blog,
        export: ExportKey::NotExported,
        violation: None,
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: true,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "email_verification_tokens",
        kind: TableKind::Blog,
        export: ExportKey::NotExported,
        violation: None,
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "erased_account",
        kind: TableKind::Blog,
        export: ExportKey::OwnTenantIdToAdd,
        violation: Some("V3"),
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "external_identity",
        kind: TableKind::Blog,
        export: ExportKey::OwnTenantId,
        violation: Some("V26"),
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "file_managed",
        kind: TableKind::Both,
        export: ExportKey::OwnTenantIdAndPrefix,
        violation: Some("V20"),
        lists: Lists {
            per_blog: true,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "file_reference",
        kind: TableKind::Blog,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists {
            per_blog: true,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "form_state_cache",
        kind: TableKind::Operator,
        export: ExportKey::None,
        violation: None,
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "gather_query",
        kind: TableKind::Both,
        export: ExportKey::OwnTenantId,
        violation: Some("V9"),
        lists: Lists {
            per_blog: false,
            blog_tagged: true,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "geocode_cache",
        kind: TableKind::Operator,
        export: ExportKey::None,
        violation: None,
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "group_membership_role",
        kind: TableKind::Blog,
        export: ExportKey::ViaGroup,
        violation: None,
        lists: Lists {
            per_blog: false,
            blog_tagged: true,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "group_relationship",
        kind: TableKind::Blog,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists {
            per_blog: false,
            blog_tagged: true,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "group_stats",
        kind: TableKind::Blog,
        export: ExportKey::ViaGroup,
        violation: None,
        lists: Lists {
            per_blog: false,
            blog_tagged: true,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "group_type",
        kind: TableKind::Both,
        export: ExportKey::OwnTenantId,
        violation: Some("V13"),
        lists: Lists {
            per_blog: false,
            blog_tagged: true,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "image_style",
        kind: TableKind::Blog,
        export: ExportKey::OwnTenantId,
        violation: Some("V26"),
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "import_job",
        kind: TableKind::Blog,
        export: ExportKey::NotExported,
        violation: None,
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "item",
        kind: TableKind::Blog,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists {
            per_blog: true,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "item_accessibility",
        kind: TableKind::Blog,
        export: ExportKey::ViaItem,
        violation: None,
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "item_counter",
        kind: TableKind::Blog,
        export: ExportKey::ViaItem,
        violation: None,
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "item_embed_state",
        kind: TableKind::Blog,
        export: ExportKey::ViaItem,
        violation: Some("V26"),
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "item_embed_status",
        kind: TableKind::Blog,
        export: ExportKey::ViaItem,
        violation: Some("V26"),
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "item_embeddings",
        kind: TableKind::Blog,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists {
            per_blog: false,
            blog_tagged: true,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "item_field_index",
        kind: TableKind::Blog,
        export: ExportKey::Rebuilt,
        violation: None,
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "item_reference",
        kind: TableKind::Blog,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists {
            per_blog: false,
            blog_tagged: true,
            plugin_blog: false,
            kernel_written: true,
            network_only: false,
        },
    },
    TableEntry {
        name: "item_revision",
        kind: TableKind::Blog,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists {
            per_blog: true,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "item_translation",
        kind: TableKind::Blog,
        export: ExportKey::OwnTenantId,
        violation: Some("V25"),
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: true,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "item_type",
        kind: TableKind::Operator,
        export: ExportKey::CatalogueHash,
        violation: Some("V7"),
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "item_unique",
        kind: TableKind::Blog,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists {
            per_blog: false,
            blog_tagged: true,
            plugin_blog: false,
            kernel_written: true,
            network_only: false,
        },
    },
    TableEntry {
        name: "language",
        kind: TableKind::Both,
        export: ExportKey::OwnTenantId,
        violation: Some("V18"),
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "lens_config",
        kind: TableKind::Blog,
        export: ExportKey::OwnTenantId,
        violation: Some("V15"),
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "locale_string",
        kind: TableKind::Both,
        export: ExportKey::OwnTenantId,
        violation: Some("V18"),
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "mail_outbox",
        kind: TableKind::Both,
        export: ExportKey::NotExported,
        violation: None,
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "mail_suppression",
        kind: TableKind::Operator,
        export: ExportKey::None,
        violation: None,
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "menu_link",
        kind: TableKind::Blog,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists {
            per_blog: true,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "message_outbox",
        kind: TableKind::Both,
        export: ExportKey::NotExported,
        violation: None,
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "not_found_log",
        kind: TableKind::Blog,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "oauth_client",
        kind: TableKind::Blog,
        export: ExportKey::OwnTenantId,
        violation: Some("V26"),
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "pagefind_index_status",
        kind: TableKind::Blog,
        export: ExportKey::Rebuilt,
        violation: Some("V16"),
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "password_reset_tokens",
        kind: TableKind::Blog,
        export: ExportKey::NotExported,
        violation: None,
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "pending_file_erasure",
        kind: TableKind::Operator,
        export: ExportKey::None,
        violation: None,
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "plugin_blog_policy",
        kind: TableKind::Operator,
        export: ExportKey::None,
        violation: None,
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "plugin_migration",
        kind: TableKind::Operator,
        export: ExportKey::None,
        violation: None,
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "plugin_permission",
        kind: TableKind::Operator,
        export: ExportKey::None,
        violation: None,
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "plugin_queue",
        kind: TableKind::Both,
        export: ExportKey::NotExported,
        violation: None,
        lists: Lists {
            per_blog: false,
            blog_tagged: true,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "plugin_status",
        kind: TableKind::Operator,
        export: ExportKey::None,
        violation: None,
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "plugin_tenant",
        kind: TableKind::Blog,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "record_event",
        kind: TableKind::Blog,
        export: ExportKey::None,
        violation: None,
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "record_leak",
        kind: TableKind::Blog,
        export: ExportKey::None,
        violation: None,
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "record_legacy",
        kind: TableKind::Blog,
        export: ExportKey::None,
        violation: None,
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "recovery_codes",
        kind: TableKind::Blog,
        export: ExportKey::ViaUser,
        violation: None,
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "recovery_email_challenges",
        kind: TableKind::Blog,
        export: ExportKey::NotExported,
        violation: None,
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "redirect",
        kind: TableKind::Blog,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists {
            per_blog: true,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "role_permissions",
        kind: TableKind::Both,
        export: ExportKey::ViaRole,
        violation: Some("V5"),
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "roles",
        kind: TableKind::Both,
        export: ExportKey::OwnTenantId,
        violation: Some("V5"),
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "scheduled_timer",
        kind: TableKind::Both,
        export: ExportKey::OwnTenantId,
        violation: Some("V27"),
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "search_chunk",
        kind: TableKind::Blog,
        export: ExportKey::Rebuilt,
        violation: Some("V16"),
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "search_daily",
        kind: TableKind::Blog,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists {
            per_blog: false,
            blog_tagged: true,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "search_field_config",
        kind: TableKind::Blog,
        export: ExportKey::OwnTenantId,
        violation: Some("V14"),
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "search_index_file",
        kind: TableKind::Blog,
        export: ExportKey::Rebuilt,
        violation: Some("V16"),
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "search_index_queue",
        kind: TableKind::Blog,
        export: ExportKey::Rebuilt,
        violation: Some("V16"),
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "search_index_state",
        kind: TableKind::Blog,
        export: ExportKey::Rebuilt,
        violation: Some("V16"),
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "search_page",
        kind: TableKind::Blog,
        export: ExportKey::Rebuilt,
        violation: Some("V16"),
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "search_page_terms",
        kind: TableKind::Blog,
        export: ExportKey::Rebuilt,
        violation: Some("V16"),
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "search_query_daily",
        kind: TableKind::Blog,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists {
            per_blog: false,
            blog_tagged: true,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "security_audit_log",
        kind: TableKind::Operator,
        export: ExportKey::None,
        violation: None,
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "site_config",
        kind: TableKind::Both,
        export: ExportKey::OwnTenantId,
        violation: Some("V19"),
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "stage_config",
        kind: TableKind::Blog,
        export: ExportKey::ViaStage,
        violation: Some("V12"),
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "stage_deletion",
        kind: TableKind::Blog,
        export: ExportKey::ViaStage,
        violation: Some("V12"),
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "stage_item_revision",
        kind: TableKind::Blog,
        export: ExportKey::ViaItem,
        violation: Some("V12"),
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "stage_publish",
        kind: TableKind::Blog,
        export: ExportKey::ViaStage,
        violation: Some("V12"),
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "stage_published_revision",
        kind: TableKind::Blog,
        export: ExportKey::ViaItem,
        violation: Some("V12"),
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "stage_retired_copy_translation",
        kind: TableKind::Blog,
        export: ExportKey::ViaItem,
        violation: Some("V12"),
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "system_log",
        kind: TableKind::Operator,
        export: ExportKey::None,
        violation: None,
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "tenant",
        kind: TableKind::Blog,
        export: ExportKey::OwnId,
        violation: None,
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "tenant_domain",
        kind: TableKind::Blog,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "text_format",
        kind: TableKind::Operator,
        export: ExportKey::CatalogueHash,
        violation: Some("V8"),
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "tile",
        kind: TableKind::Blog,
        export: ExportKey::OwnTenantId,
        violation: Some("V10"),
        lists: Lists {
            per_blog: true,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "tool_invocation",
        kind: TableKind::Blog,
        export: ExportKey::ViaUser,
        violation: Some("V29"),
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "tool_proposal",
        kind: TableKind::Blog,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists {
            per_blog: false,
            blog_tagged: true,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "tov_club",
        kind: TableKind::Fixture,
        export: ExportKey::None,
        violation: None,
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "tov_manager",
        kind: TableKind::Fixture,
        export: ExportKey::None,
        violation: None,
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "tpa_notes",
        kind: TableKind::Fixture,
        export: ExportKey::None,
        violation: None,
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "url_alias",
        kind: TableKind::Blog,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists {
            per_blog: true,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "user_mail_preference",
        kind: TableKind::Blog,
        export: ExportKey::ViaUser,
        violation: None,
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "user_recovery_codes",
        kind: TableKind::Blog,
        export: ExportKey::ViaUserRehashed,
        violation: Some("V31"),
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "user_roles",
        kind: TableKind::Operator,
        export: ExportKey::None,
        violation: None,
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "user_subscriptions",
        kind: TableKind::Blog,
        export: ExportKey::ViaUser,
        violation: None,
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "user_tenant",
        kind: TableKind::Blog,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "user_tenant_role",
        kind: TableKind::Blog,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "user_totp",
        kind: TableKind::Blog,
        export: ExportKey::ViaUserResealed,
        violation: Some("V31"),
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "users",
        kind: TableKind::Both,
        export: ExportKey::OwnTenantId,
        violation: None,
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "vote",
        kind: TableKind::Blog,
        export: ExportKey::ViaItemOrComment,
        violation: Some("V17"),
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "vote_aggregate",
        kind: TableKind::Blog,
        export: ExportKey::ViaItemOrComment,
        violation: Some("V17"),
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "vote_kind",
        kind: TableKind::Blog,
        export: ExportKey::OwnTenantId,
        violation: Some("V17"),
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "vote_reaction_count",
        kind: TableKind::Blog,
        export: ExportKey::ViaItemOrComment,
        violation: Some("V17"),
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "webauthn_credentials",
        kind: TableKind::Blog,
        export: ExportKey::ViaUser,
        violation: None,
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "webhook",
        kind: TableKind::Blog,
        export: ExportKey::OwnTenantId,
        violation: Some("V26"),
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
    TableEntry {
        name: "webhook_delivery",
        kind: TableKind::Blog,
        export: ExportKey::OwnTenantId,
        violation: Some("V26"),
        lists: Lists {
            per_blog: false,
            blog_tagged: false,
            plugin_blog: false,
            kernel_written: false,
            network_only: false,
        },
    },
];

/// The `Blog` and `Both` tables in the order a move writes them: a table
/// follows every table its foreign keys reference.
pub const EXPORT_ORDER: &[&str] = &[
    "tenant",
    "users",
    "admin_preference",
    "ai_conversation",
    "ai_proposal",
    "ai_usage_log",
    "api_tokens",
    "audit_log",
    "blog_item_type",
    "blog_text_format",
    "book_page",
    "category",
    "category_tag",
    "category_tag_hierarchy",
    "language",
    "item",
    "comment",
    "config_revision",
    "config_stage_association",
    "config_translation",
    "data_export_job",
    "doc_ingest_mapping",
    "doc_ingest_status",
    "editing_lock",
    "email_verification_tokens",
    "erased_account",
    "external_identity",
    "file_managed",
    "file_reference",
    "gather_query",
    "group_relationship",
    "group_membership_role",
    "group_stats",
    "group_type",
    "image_style",
    "import_job",
    "item_accessibility",
    "item_counter",
    "item_embed_state",
    "item_embed_status",
    "item_embeddings",
    "item_field_index",
    "item_reference",
    "item_revision",
    "item_translation",
    "item_unique",
    "lens_config",
    "locale_string",
    "mail_outbox",
    "menu_link",
    "message_outbox",
    "not_found_log",
    "oauth_client",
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
    "scheduled_timer",
    "search_chunk",
    "search_daily",
    "search_field_config",
    "search_index_file",
    "search_index_queue",
    "search_index_state",
    "search_page",
    "search_page_terms",
    "search_query_daily",
    "site_config",
    "stage_config",
    "stage_deletion",
    "stage_item_revision",
    "stage_publish",
    "stage_published_revision",
    "stage_retired_copy_translation",
    "tenant_domain",
    "tile",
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

/// The registry entry of `table`, if it is named.
pub fn entry(table: &str) -> Option<&'static TableEntry> {
    TABLES.iter().find(|entry| entry.name == table)
}

/// How many tables of `kind` the registry names.
pub fn count(kind: TableKind) -> usize {
    TABLES.iter().filter(|entry| entry.kind == kind).count()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::tenant_scope::{
        BLOG_TAGGED_TABLES, KERNEL_WRITTEN_TABLES, NETWORK_ONLY_TABLES, PER_BLOG_TABLES,
        PLUGIN_BLOG_TABLES,
    };
    use regex::Regex;
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::{Path, PathBuf};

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

    fn source(path: &Path) -> String {
        let text = std::fs::read_to_string(path).expect("migration file");
        let comments = Regex::new(r"(?s)/\*.*?\*/|--[^\n]*").expect("regex");
        // `gather_view` was renamed `gather_query` once; keep the later name.
        comments
            .replace_all(&text, "")
            .replace("gather_view", "gather_query")
    }

    /// The tables the migrations leave behind (created, minus dropped,
    /// renames followed) and the tables each references.
    fn scan() -> (BTreeSet<String>, BTreeMap<String, BTreeSet<String>>) {
        let create = Regex::new(r#"(?i)create\s+table\s+(?:if\s+not\s+exists\s+)?"?(\w+)"?\s*\("#)
            .expect("regex");
        let drop = Regex::new(r#"(?i)drop\s+table\s+(?:if\s+exists\s+)?([^;]+);"#).expect("regex");
        let rename = Regex::new(
            r#"(?i)alter\s+table\s+(?:if\s+exists\s+)?"?(\w+)"?\s+rename\s+to\s+"?(\w+)""#,
        )
        .expect("regex");
        let alter = Regex::new(
            r#"(?i)alter\s+table\s+(?:if\s+exists\s+)?(?:only\s+)?"?(\w+)"?\s+([^;]*);"#,
        )
        .expect("regex");
        let references = Regex::new(r#"(?i)references\s+"?(\w+)""#).expect("regex");
        let mut live = BTreeSet::new();
        let mut refs: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for file in migration_files() {
            let text = source(&file);
            for caps in create.captures_iter(&text) {
                let name = caps[1].to_ascii_lowercase();
                live.insert(name.clone());
                let start = caps.get(0).expect("match").end();
                let mut depth = 1usize;
                let mut end = start;
                for (i, c) in text[start..].char_indices() {
                    match c {
                        '(' => depth += 1,
                        ')' => {
                            depth -= 1;
                            if depth == 0 {
                                end = start + i;
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                for r in references.captures_iter(&text[start..end]) {
                    refs.entry(name.clone())
                        .or_default()
                        .insert(r[1].to_ascii_lowercase());
                }
            }
            for caps in drop.captures_iter(&text) {
                for t in caps[1].split(',') {
                    if let Some(t) = t.split_whitespace().next() {
                        live.remove(&t.trim_matches('"').to_ascii_lowercase());
                    }
                }
            }
            for caps in rename.captures_iter(&text) {
                let (from, to) = (caps[1].to_ascii_lowercase(), caps[2].to_ascii_lowercase());
                if live.remove(&from) {
                    live.insert(to);
                }
            }
            for caps in alter.captures_iter(&text) {
                for r in references.captures_iter(&caps[2]) {
                    refs.entry(caps[1].to_ascii_lowercase())
                        .or_default()
                        .insert(r[1].to_ascii_lowercase());
                }
            }
        }
        (live, refs)
    }

    #[test]
    fn every_table_a_migration_creates_is_in_the_registry() {
        let (live, _) = scan();
        let missing: Vec<&String> = live.iter().filter(|t| entry(t).is_none()).collect();
        assert!(
            missing.is_empty(),
            "a migration creates {} table(s) the registry does not name: {missing:?}. \
             Add each to TABLES (and EXPORT_ORDER if it is Blog or Both) in \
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
    fn the_export_order_holds_the_blog_and_both_tables_parents_first() {
        let (_, refs) = scan();
        let exported: BTreeSet<&str> = TABLES
            .iter()
            .filter(|e| matches!(e.kind, TableKind::Blog | TableKind::Both))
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
            "EXPORT_ORDER must hold exactly the Blog and Both tables"
        );
        let position: BTreeMap<&str, usize> = EXPORT_ORDER
            .iter()
            .enumerate()
            .map(|(i, t)| (*t, i))
            .collect();
        let mut late = Vec::new();
        for table in EXPORT_ORDER {
            for target in refs.get(*table).into_iter().flatten() {
                if target == table || DEFERRED_REFERENCES.contains(&(*table, target.as_str())) {
                    continue;
                }
                if let Some(at) = position.get(target.as_str())
                    && *at > position[table]
                {
                    late.push(format!("{table} references {target}"));
                }
            }
        }
        assert!(
            late.is_empty(),
            "EXPORT_ORDER puts a table before the table it references: {late:?}"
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
            ("PER_BLOG_TABLES", PER_BLOG_TABLES, flagged(|l| l.per_blog)),
            (
                "BLOG_TAGGED_TABLES",
                BLOG_TAGGED_TABLES,
                flagged(|l| l.blog_tagged),
            ),
            (
                "PLUGIN_BLOG_TABLES",
                PLUGIN_BLOG_TABLES,
                flagged(|l| l.plugin_blog),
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
    fn the_registry_counts_are_the_designs_with_its_corrections() {
        // The design's Inventory said 82 blog, 17 both, 15 operator and 9
        // fixtures; `item_embed_state` (plugin `trovato_semantic`) is the
        // one blog table added since it was written.
        assert_eq!(count(TableKind::Blog), 83);
        assert_eq!(count(TableKind::Both), 17);
        assert_eq!(count(TableKind::Operator), 15);
        assert_eq!(count(TableKind::Fixture), 9);
    }
}
