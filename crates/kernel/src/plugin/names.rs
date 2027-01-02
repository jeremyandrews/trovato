//! Every plugin name with a meaning of its own, and the rule a name must meet
//! (B366).
//!
//! A plugin's name is its identity: its status, its migrations, its settings,
//! its queue jobs, its permissions and its table exceptions are all kept under
//! it. So a name belongs to one plugin, and never to the kernel. This file is
//! the one place that knows a name: the ones the kernel uses for itself, which
//! no plugin may have, and the ones of plugins the kernel treats specially,
//! which only the bundled plugin may have. Code elsewhere uses the constants;
//! `the_kernel_names_plugins_by_these_constants` keeps it so.
//!
//! [`super::discovery`] applies the rules where plugins are found.

/// `name` without the `trovato_` a bundled plugin's name may start with, which a
/// row's `plugin` column may leave out.
pub fn unprefixed(name: &str) -> &str {
    name.strip_prefix("trovato_").unwrap_or(name)
}

// --- Names the kernel uses for itself: no plugin may have one ---

/// The owner of what belongs to the kernel where a plugin's name would stand:
/// timers, looks and spreads.
pub const KERNEL: &str = "kernel";
/// The owner of the kernel's own content types, tiles, gathers and menu links
/// where a plugin's name would stand (`item_type.plugin`, `tile.plugin`,
/// `gather_query.plugin`, `menu_link.plugin`).
pub const CORE: &str = "core";
/// The built in service account and role, and the name operators read for "the
/// server itself".
pub const SYSTEM: &str = "system";
/// The owner of a gather an administrator made (`gather_query.plugin`), and
/// the segment every admin page is under.
pub const ADMIN: &str = "admin";
/// The product itself.
pub const TROVATO: &str = "trovato";
/// The queue owner of a batch the kernel runs.
pub const KERNEL_BATCH: &str = "__kernel_batch";
/// The queue owner of a gather export.
pub const KERNEL_GATHER_EXPORT: &str = "__kernel_gather_export";
/// The queue owner of a comment kind's deletion.
pub const KERNEL_COMMENT_DELETE: &str = "__kernel_comment_delete";
/// The queue owner of the search vectors an upgrade builds again.
pub const KERNEL_SEARCH_VECTORS: &str = "__kernel_search_vectors";
/// The queue owner of the checks that make a field with values unique.
pub const KERNEL_UNIQUE_CHECK: &str = "__kernel_unique_check";
/// The visitor chat, where AI use is counted by plugin.
pub const KERNEL_CHAT: &str = "kernel_chat";
/// The administrators' assistant, where AI use is counted by plugin.
pub const KERNEL_ASSISTANT: &str = "kernel_assistant";
/// Search answers, where AI use is counted by plugin.
pub const KERNEL_SEARCH: &str = "kernel_search";
/// The mood filter of search, where AI use is counted by plugin.
pub const KERNEL_SEARCH_SENTIMENT: &str = "kernel_search_sentiment";
/// The semantic filter of a gather, where AI use is counted by plugin.
pub const KERNEL_SEMANTIC_SEARCH: &str = "kernel_semantic_search";
/// Machine translation, where AI use is counted by plugin.
pub const TRANSLATE: &str = "translate";

/// The names the kernel uses for itself that [`RESERVED_PREFIXES`] does not
/// already cover. The second group is the first segment of each path the
/// kernel keeps ([`crate::services::reserved_path`]), and the third the
/// segments below them that hold other plugins' pages too: a plugin may serve
/// a path under one when a segment is its own name, so a plugin named for the
/// segment could serve any path there.
pub const RESERVED_NAMES: &[&str] = &[
    KERNEL,
    CORE,
    SYSTEM,
    TROVATO,
    TRANSLATE, // Paths.
    ADMIN,
    "api",
    "cron",
    "file",
    "files",
    "health",
    "install",
    "oauth",
    "search",
    "static",
    "user", // Below `/admin` and `/api`.
    "config",
    "content",
    "network",
    "people",
    "reports",
    "structure",
    "v1",
];

/// What no plugin's name starts with: the kernel's queue owners start with
/// `_`, and the names it counts AI use under start with `kernel_`.
pub const RESERVED_PREFIXES: &[&str] = &["_", "kernel_"];

// --- Plugins the kernel treats specially: only the bundled one may load ---

/// Counts AI use of the writing assistant under its name.
pub const AI: &str = "trovato_ai";
/// Gates the audit log's routes, and the content rows written to it.
pub const AUDIT_LOG: &str = "trovato_audit_log";
/// Gates the block editor's upload routes.
pub const BLOCK_EDITOR: &str = "trovato_block_editor";
/// Reads `item`, and serves `/admin/structure/books`.
pub const BOOK: &str = "trovato_book";
/// Gates the category routes.
pub const CATEGORIES: &str = "trovato_categories";
/// Gates comments.
pub const COMMENTS: &str = "trovato_comments";
/// Gates content locks, and its rows are erased with an account.
pub const CONTENT_LOCKING: &str = "trovato_content_locking";
/// Gates the translation routes, and turns translated reads on.
pub const CONTENT_TRANSLATION: &str = "trovato_content_translation";
/// Reads `item` and `item_type`.
pub const DOC_INGEST: &str = "trovato_doc_ingest";
/// Reads `group_relationship`, and serves `/admin/structure/group-types`.
pub const GROUPS: &str = "trovato_groups";
/// Gates image derivatives.
pub const IMAGE_STYLES: &str = "trovato_image_styles";
/// Turns interface translation on.
pub const LOCALE: &str = "trovato_locale";
/// Gates the OAuth2 server's routes.
pub const OAUTH2: &str = "trovato_oauth2";
/// Gates external sign in, and serves `/admin/config/external-login`.
pub const OIDC_LOGIN: &str = "trovato_oidc_login";
/// Gives a content type its page builder field.
pub const PAGE_BUILDER: &str = "trovato_page_builder";
/// Its rows are erased with an account.
pub const RECORD_REF: &str = "trovato_record_ref";
/// Gates redirects.
pub const REDIRECTS: &str = "trovato_redirects";
/// Writes `item`.
pub const SCHEDULED_PUBLISHING: &str = "trovato_scheduled_publishing";
/// Reads `search_index_queue`, and turns the static search index on.
pub const SEARCH: &str = "trovato_search";
/// Writes the embeddings, and ranks a semantic gather.
pub const SEMANTIC: &str = "trovato_semantic";
/// Reads `item`.
pub const SERIES: &str = "trovato_series";
/// Reads the endpoints' signing secrets, and gates their routes.
pub const WEBHOOKS: &str = "trovato_webhooks";
/// The Ritrovo conference importer, which writes `item`. It is built from its
/// own repository and has none of the [`BUNDLED_PREFIXES`].
pub const RITROVO_IMPORTER: &str = "ritrovo_importer";

// --- Named only for the permissions they declare (`super::shipped_permissions`) ---

/// Declares `administer captcha`.
pub const CAPTCHA: &str = "trovato_captcha";
/// Declares `translate configuration`.
pub const CONFIG_TRANSLATION: &str = "trovato_config_translation";
/// Declares `access site-wide contact form`.
pub const CONTACT: &str = "trovato_contact";
/// Declares the permissions of its example fields.
pub const FIELD_ACCESS_REF: &str = "trovato_field_access_ref";
/// Declares the media permissions.
pub const MEDIA: &str = "trovato_media";
/// Declares the search engine permissions.
pub const SEO: &str = "trovato_seo";

// --- Named only for the definitions they ship (`crate::catalogue`) ---

/// Ships the blog content type and its listing gather.
pub const TROVATO_BLOG: &str = "trovato_blog";
/// Ships the example person item type.
pub const DISPLAY_EXAMPLE: &str = "trovato_display_example";

/// The name `plugin_db_batch_test` gives its probe, which writes
/// `lens_config`.
pub const TEST_DB_BATCH: &str = "test_db_batch";
/// Reads a tag's item row and a stage's `category_tag` row.
pub const TEST_LIFECYCLE_TAPS: &str = "test_lifecycle_taps";
/// Serves `/admin/tpa`.
pub const TEST_PLUGIN_API: &str = "test_plugin_api";
/// Writes `item`.
pub const TEST_SEARCH_ENQUEUE: &str = "test_search_enqueue";
/// Writes several kernel tables, for the isolation tests.
pub const TEST_SITE_TABLES: &str = "test_site_tables";

/// How the name of a plugin that ships with Trovato starts. A plugin with such
/// a name loads from the bundled directory only.
pub const BUNDLED_PREFIXES: &[&str] = &["trovato_", "test_"];

/// The plugins that load from the bundled directory only although their name
/// starts with none of the [`BUNDLED_PREFIXES`]: each has something of the
/// kernel's that another plugin of its name would get.
pub const BUNDLED_NAMES: &[&str] = &[RITROVO_IMPORTER];

/// The most characters in a name.
pub const MAX_LENGTH: usize = 40;

/// Whether `name` is `[a-z][a-z0-9_]{1,39}`.
pub fn is_well_formed(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_lowercase())
        && (2..=MAX_LENGTH).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// Whether the kernel uses `name`, or every name that starts as it does, for
/// itself.
pub fn is_reserved(name: &str) -> bool {
    RESERVED_NAMES.contains(&name) || RESERVED_PREFIXES.iter().any(|p| name.starts_with(p))
}

/// Whether a plugin called `name` loads from the bundled directory only.
pub fn is_bundled_only(name: &str) -> bool {
    BUNDLED_NAMES.contains(&name) || BUNDLED_PREFIXES.iter().any(|p| name.starts_with(p))
}

/// Why no plugin may be called `name`, as the end of a sentence that says
/// which plugin; `None` when one may.
pub fn refusal(name: &str) -> Option<String> {
    if is_reserved(name) {
        return Some(format!(
            "'{name}' is a name the kernel uses for itself (docs/plugin-development.md lists \
             them). Give the plugin another name"
        ));
    }
    if !is_well_formed(name) {
        return Some(format!(
            "'{name}' is not a plugin name: 2 to {MAX_LENGTH} lowercase letters, digits and \
             underscores, starting with a letter ([a-z][a-z0-9_]{{1,39}}). Give the plugin \
             another name"
        ));
    }
    None
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    #[test]
    fn the_shape_of_a_name() {
        for good in ["ab", "a1", "a_", "goose", &"a".repeat(40)] {
            assert!(is_well_formed(good), "{good}");
        }
        for bad in [
            "",
            "a",
            "_a",
            "1a",
            "A1",
            "aB",
            "a-b",
            "a b",
            "aé",
            &"a".repeat(41),
        ] {
            assert!(!is_well_formed(bad), "{bad}");
            assert!(refusal(bad).is_some(), "{bad}");
        }
    }

    /// Every name the kernel files its own things under is refused.
    #[test]
    fn the_kernels_names_are_reserved() {
        for name in [
            KERNEL,
            CORE,
            SYSTEM,
            ADMIN,
            TROVATO,
            TRANSLATE,
            KERNEL_BATCH,
            KERNEL_GATHER_EXPORT,
            KERNEL_COMMENT_DELETE,
            KERNEL_SEARCH_VECTORS,
            KERNEL_UNIQUE_CHECK,
            crate::models::user::SYSTEM_ACCOUNT_NAME,
            crate::models::role::well_known::SYSTEM_MACHINE_NAME,
        ] {
            assert!(is_reserved(name), "{name}");
        }
        for source in crate::services::ai_provider::KernelAiSource::ALL {
            let (label, _) = source.entry();
            // The writing assistant is counted under the plugin that asks.
            assert!(is_reserved(label) || label == AI, "{label}");
        }
    }

    /// A plugin named for the first segment of a path the kernel keeps could
    /// serve any path under it.
    #[test]
    fn the_first_segment_of_a_kernel_path_is_reserved() {
        let mut segments: Vec<&str> = crate::services::reserved_path::first_segments();
        segments.push("user");
        for segment in segments {
            let name = segment.replace(['-', '.'], "_");
            assert!(refusal(&name).is_some(), "{segment}");
        }
        // The segments that hold the pages of several shipped plugins.
        for name in ["config", "content", "structure", "v1"] {
            assert!(refusal(name).is_some(), "{name}");
        }
    }

    /// Whatever the kernel gives to a plugin by name, only the bundled plugin
    /// of that name can take.
    #[test]
    fn a_plugin_the_kernel_treats_specially_is_bundled_only() {
        let tables = crate::plugin::db_policy::EXCEPTIONS.iter().map(|e| e.0);
        let routes = crate::plugin::gate::GATED_ROUTE_PLUGINS
            .iter()
            .map(|g| g.name);
        let paths = crate::routes::plugin_api::RESERVED_GRANTS
            .iter()
            .map(|g| g.0);
        for name in tables.chain(routes).chain(paths) {
            assert!(is_bundled_only(name), "{name}");
            assert!(refusal(name).is_none(), "{name} may load");
        }
    }

    /// The source under `dir`, tests left out.
    fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                sources(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push(path);
            }
        }
    }

    /// `source` without the items under `#[cfg(test)]` and without comments.
    fn production(source: &str) -> Vec<(usize, &str)> {
        let mut kept = Vec::new();
        // The indentation of the test item being skipped, until it closes.
        let mut skipping: Option<usize> = None;
        for (at, line) in source.lines().enumerate() {
            // Clippy lets no item follow a file's test module.
            if skipping == Some(0) && line.starts_with("mod ") && line.ends_with('{') {
                break;
            }
            let text = line.trim_start();
            let indent = line.len() - text.len();
            if let Some(outer) = skipping {
                let closes = indent == outer
                    && (text.starts_with('}') || (text.ends_with(';') && !text.starts_with('#')));
                if closes {
                    skipping = None;
                }
                continue;
            }
            if text.starts_with("#[cfg(test)]") {
                skipping = Some(indent);
            } else if !text.starts_with("//") {
                kept.push((at + 1, line));
            }
        }
        kept
    }

    /// No kernel code spells out the name of a plugin in the tree: it uses the
    /// constant here, so every plugin treated specially is on this one list.
    #[test]
    fn the_kernel_names_plugins_by_these_constants() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let plugins: Vec<String> = std::fs::read_dir(root.join("../../plugins"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            // A developer's own plugin may be called by any other word.
            .filter(|name| is_bundled_only(name))
            .map(|name| format!("\"{name}\""))
            .collect();
        assert!(plugins.len() > 50, "the plugins were found");
        let mut files = Vec::new();
        sources(&root.join("src"), &mut files);
        let mut spelled = Vec::new();
        for file in files {
            if file.ends_with("plugin/names.rs") || file.ends_with("tests.rs") {
                continue;
            }
            let source = std::fs::read_to_string(&file).unwrap();
            for (line, text) in production(&source) {
                if plugins.iter().any(|name| text.contains(name.as_str())) {
                    spelled.push(format!("{}:{line}: {}", file.display(), text.trim()));
                }
            }
        }
        assert!(
            spelled.is_empty(),
            "use the constants of plugin::names:\n{}",
            spelled.join("\n")
        );
    }
}
