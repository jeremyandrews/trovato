//! The catalogue: the definitions the kernel and the plugins ship (hosted
//! tenancy part S4, `docs/design/hosted-tenancy.md`, "Catalogue definitions,
//! templates and a site's own").
//!
//! A catalogue definition is an item type, a gather or a text format that
//! code puts in the database: the kernel's (`core.*` gathers, the `page` and
//! `comment` types, the built in text formats) and each plugin's (what its
//! migrations and taps seed). Each is known by its owner (`kernel` or the
//! plugin's name), its kind and id, its canonical JSON ([`crate::canonical`])
//! as the code shipped it, and the SHA-256 of that.
//!
//! The definitions ship with the code, never read from the database: an operator
//! may have edited a shipped gather, and a hash taken from the edited row
//! would call the edit shipped. They are generated, one file per owner under
//! `crates/kernel/catalogue/`, by a test that installs a fresh database with
//! every in tree plugin enabled and hashes what it holds
//! (`crates/kernel/tests/catalogue_shipped_test.rs`, which fails naming the
//! command when a file is out of date). Every start writes the kernel's and
//! the enabled plugins' hashes to `catalogue_definition` in one statement
//! ([`record_shipped`]); a page request reads none of it.
//!
//! [`shipped_definition`] is the definition itself: what the first start after
//! an upgrade puts a changed row back to
//! ([`crate::services::catalogue_split`]).
//!
//! [`report`] compares each with the definition stored now: the same hash is
//! [`DefinitionState::Shipped`], another one an operator's edit
//! ([`DefinitionState::Edited`]), reported and never overwritten here.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, bail};
use sqlx::PgPool;

use crate::plugin::names;

/// The owner of the kernel's own definitions.
pub const KERNEL: &str = "kernel";

/// The value of a definition's `plugin` column that names the kernel.
const KERNEL_PLUGIN_COLUMN: &str = "core";

/// The command that rewrites the files under `crates/kernel/catalogue/`.
pub const REGENERATE: &str =
    "UPDATE_CATALOGUE=1 cargo test -p trovato-kernel --test catalogue_shipped_test";

/// The first line of every file under `crates/kernel/catalogue/`.
pub const FILE_HEADER: &str = "# What this owner ships: kind, id, the SHA-256 of its canonical JSON \
     and that JSON, one per line. Generated; do not edit.";

/// The kinds of definition the catalogue records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum DefinitionKind {
    /// A gather (`gather_query`).
    Gather,
    /// An item type (`item_type`).
    ItemType,
    /// A text format (`text_format`).
    TextFormat,
}

impl DefinitionKind {
    /// Every kind, in the order the catalogue lists them.
    pub const ALL: [DefinitionKind; 3] = [Self::Gather, Self::ItemType, Self::TextFormat];

    /// The kind as `catalogue_definition.kind` stores it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Gather => "gather",
            Self::ItemType => "item_type",
            Self::TextFormat => "text_format",
        }
    }

    /// The kind `name` names, `None` for any other text.
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.as_str() == name)
    }
}

/// The generated files, one per owner, compiled in: each is the owner's name
/// (a constant of [`crate::plugin::names`], or [`KERNEL`]) and its file's
/// name without `.tsv`, written as a word because `concat!` needs it written
/// out. A unit test checks that the two agree.
macro_rules! shipped_files {
    ($(($owner:expr, $file:ident)),* $(,)?) => {
        /// `(owner, contents)` of every `crates/kernel/catalogue/<owner>.tsv`.
        /// An owner whose definitions appear or go is added here or taken
        /// away; the generating test names it.
        pub const SHIPPED_FILES: &[(&str, &str)] = &[$((
            $owner,
            include_str!(concat!("../catalogue/", stringify!($file), ".tsv")),
        )),*];
        /// `(owner, file name without .tsv)` of each of [`SHIPPED_FILES`].
        #[cfg(test)]
        const SHIPPED_FILE_NAMES: &[(&str, &str)] = &[$(($owner, stringify!($file))),*];
    };
}

shipped_files![
    (KERNEL, kernel),
    (names::AUDIT_LOG, trovato_audit_log),
    (names::TROVATO_BLOG, trovato_blog),
    (names::CATEGORIES, trovato_categories),
    (names::COMMENTS, trovato_comments),
    (names::DISPLAY_EXAMPLE, trovato_display_example),
    (names::MEDIA, trovato_media),
    (names::OAUTH2, trovato_oauth2),
    (names::PAGE_BUILDER, trovato_page_builder),
    (names::REDIRECTS, trovato_redirects),
    (names::SCHEDULED_PUBLISHING, trovato_scheduled_publishing),
    (names::WEBHOOKS, trovato_webhooks),
];

/// One definition the code ships.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Shipped {
    /// `kernel` or the plugin's name.
    pub owner: String,
    /// The kind, as [`DefinitionKind::as_str`] names it.
    pub kind: String,
    /// The definition's id: a gather's query id, an item type's machine
    /// name, a text format's machine name.
    pub id: String,
    /// SHA-256 of its canonical JSON, lowercase hex.
    pub sha256: String,
    /// Its canonical JSON: every column of its row but the timestamps.
    pub json: String,
}

/// The definitions the file `text` of `owner` lists.
///
/// # Errors
///
/// When a line is not `kind<TAB>id<TAB>sha256<TAB>json` with a known kind and a
/// hash of 64 lowercase hex digits.
pub fn parse_file(owner: &str, text: &str) -> Result<Vec<Shipped>> {
    let mut out = Vec::new();
    for (n, line) in text.lines().enumerate() {
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = line.split('\t').collect();
        let [kind, id, sha256, json] = fields.as_slice() else {
            bail!(
                "catalogue file of {owner}, line {}: not kind, id, hash and definition",
                n + 1
            );
        };
        if DefinitionKind::parse(kind).is_none() {
            bail!(
                "catalogue file of {owner}, line {}: unknown kind {kind:?}",
                n + 1
            );
        }
        if sha256.len() != 64
            || !sha256
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            bail!("catalogue file of {owner}, line {}: not a SHA-256", n + 1);
        }
        out.push(Shipped {
            owner: owner.to_string(),
            kind: (*kind).to_string(),
            id: (*id).to_string(),
            sha256: (*sha256).to_string(),
            json: (*json).to_string(),
        });
    }
    Ok(out)
}

/// The file of `owner` listing `definitions` (each `(kind, id, json)`, the JSON
/// canonical), sorted, as the generating test writes it. Canonical JSON holds no
/// tab and no line break: both are escaped in a string.
pub fn render_file(definitions: &[(String, String, serde_json::Value)]) -> String {
    let mut sorted: Vec<&(String, String, serde_json::Value)> = definitions.iter().collect();
    sorted.sort_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
    let mut out = format!("{FILE_HEADER}\n# Regenerate: {REGENERATE}\n");
    for (kind, id, definition) in sorted {
        out.push_str(&format!(
            "{kind}\t{id}\t{}\t{}\n",
            crate::canonical::sha256_hex(definition),
            crate::canonical::canonical_json(definition)
        ));
    }
    out
}

/// What the kernel and the plugins `enabled` names ship, from the compiled in
/// files.
///
/// # Errors
///
/// When a compiled in file does not parse, which its test prevents.
pub fn shipped_by(enabled: impl Fn(&str) -> bool) -> Result<Vec<Shipped>> {
    let mut out = Vec::new();
    for (owner, text) in SHIPPED_FILES {
        if *owner == KERNEL || enabled(owner) {
            out.extend(parse_file(owner, text)?);
        }
    }
    out.sort();
    Ok(out)
}

/// The definition `id` of `kind` as `owner` ([`KERNEL`] or a plugin, with or
/// without its `trovato_` prefix) ships it: its row without the timestamps.
/// `None` when it ships none, or a plugin outside this repository does.
///
/// # Errors
///
/// When a compiled in file does not parse, which its test prevents.
pub fn shipped_definition(
    owner: &str,
    kind: DefinitionKind,
    id: &str,
) -> Result<Option<serde_json::Value>> {
    let wanted = names::unprefixed(owner);
    for (file_owner, text) in SHIPPED_FILES {
        if names::unprefixed(file_owner) != wanted {
            continue;
        }
        for shipped in parse_file(file_owner, text)? {
            if shipped.kind == kind.as_str() && shipped.id == id {
                return serde_json::from_str(&shipped.json)
                    .map(Some)
                    .context("a shipped definition does not parse");
            }
        }
    }
    Ok(None)
}

/// Write what the kernel and the enabled plugins ship to
/// `catalogue_definition`, and take away the rows of those owners that they
/// no longer ship, and every row of an owner that ships nothing now (one no
/// longer in [`SHIPPED_FILES`]): one statement, whatever changed. Returns how
/// many rows it wrote or removed, 0 when the table already said so. A plugin
/// that ships definitions and is not enabled keeps its rows as they were:
/// what it seeded stays in the database while it is disabled.
///
/// # Errors
///
/// When the statement fails.
pub async fn record_shipped(pool: &PgPool, enabled: impl Fn(&str) -> bool) -> Result<u64> {
    let shipped = shipped_by(&enabled)?;
    let owners: Vec<&str> = SHIPPED_FILES
        .iter()
        .map(|(owner, _)| *owner)
        .filter(|owner| *owner == KERNEL || enabled(owner))
        .collect();
    let column = |f: fn(&Shipped) -> &str| -> Vec<&str> { shipped.iter().map(f).collect() };
    let changed: i64 = sqlx::query_scalar(
        "WITH shipped AS ( \
             SELECT * FROM UNNEST($1::text[], $2::text[], $3::text[], $4::text[]) \
                 AS s(owner, kind, id, sha256) \
         ), written AS ( \
             INSERT INTO catalogue_definition (kind, id, owner, sha256, recorded) \
             SELECT kind, id, owner, sha256, EXTRACT(EPOCH FROM NOW())::BIGINT FROM shipped \
             ORDER BY kind, id \
             ON CONFLICT (kind, id) DO UPDATE \
                 SET owner = EXCLUDED.owner, sha256 = EXCLUDED.sha256, \
                     recorded = EXCLUDED.recorded \
                 WHERE catalogue_definition.owner IS DISTINCT FROM EXCLUDED.owner \
                    OR catalogue_definition.sha256 IS DISTINCT FROM EXCLUDED.sha256 \
             RETURNING 1 \
         ), removed AS ( \
             DELETE FROM catalogue_definition c \
             WHERE (c.owner = ANY($5) OR c.owner <> ALL($6)) \
               AND NOT EXISTS (SELECT 1 FROM shipped s WHERE s.kind = c.kind AND s.id = c.id) \
             RETURNING 1 \
         ) \
         SELECT (SELECT COUNT(*) FROM written) + (SELECT COUNT(*) FROM removed)",
    )
    .bind(column(|s| &s.owner))
    .bind(column(|s| &s.kind))
    .bind(column(|s| &s.id))
    .bind(column(|s| &s.sha256))
    .bind(&owners)
    .bind(self::owners().into_iter().collect::<Vec<_>>())
    .fetch_one(pool)
    .await
    .context("failed to record what the code ships")?;
    Ok(u64::try_from(changed).unwrap_or(0))
}

/// One network definition as the database holds it now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stored {
    /// Who the row says wrote it: `kernel`, or what its `plugin` column
    /// holds, a plugin's name with or without its `trovato_` prefix. Read by
    /// the generating test only, on a fresh install, where it is the owner.
    pub owner: String,
    /// The kind.
    pub kind: DefinitionKind,
    /// The id.
    pub id: String,
    /// SHA-256 of its canonical JSON now.
    pub sha256: String,
    /// The definition now.
    pub definition: serde_json::Value,
}

/// Every catalogue item type, gather and text format stored now, as the main site
/// reads it (its own copy of an item type or a gather it changed), with the hash
/// of what it holds, in one statement. A row's canonical JSON is every column
/// but its timestamps (`created`, `changed`), so saving a definition
/// unchanged leaves its hash as it was.
///
/// # Errors
///
/// When the definitions cannot be read.
pub async fn stored(pool: &PgPool) -> Result<Vec<Stored>> {
    let rows: Vec<(String, String, String, serde_json::Value)> = sqlx::query_as(
        "SELECT 'gather', g.query_id::text, g.plugin::text, \
                COALESCE(to_jsonb(o) - 'created' - 'changed' - 'tenant_id' - 'template' - 'given', \
                         to_jsonb(g) - 'created' - 'changed') \
           FROM gather_query g \
           LEFT JOIN site_gather_query o ON o.query_id = g.query_id AND o.tenant_id = $2 \
         UNION ALL \
         SELECT 'item_type', t.type::text, t.plugin::text, \
                COALESCE(to_jsonb(s) - 'tenant_id', to_jsonb(t) - 'template') \
           FROM item_type t \
           LEFT JOIN site_item_type s ON s.type = t.type AND s.tenant_id = $2 \
          WHERE NOT t.template \
         UNION ALL \
         SELECT 'text_format', format::text, $1, to_jsonb(f) - 'created' - 'changed' \
           FROM text_format f",
    )
    .bind(KERNEL_PLUGIN_COLUMN)
    .bind(crate::models::tenant::DEFAULT_TENANT_ID)
    .fetch_all(pool)
    .await
    .context("failed to read the stored definitions")?;
    let mut out: Vec<Stored> = rows
        .into_iter()
        .filter_map(|(kind, id, plugin, doc)| {
            let kind = DefinitionKind::parse(&kind)?;
            let owner = if plugin == KERNEL_PLUGIN_COLUMN {
                KERNEL.to_string()
            } else {
                plugin
            };
            Some(Stored {
                owner,
                kind,
                id,
                sha256: crate::canonical::sha256_hex(&doc),
                definition: doc,
            })
        })
        .collect();
    out.sort_by(|a, b| (a.kind, &a.id).cmp(&(b.kind, &b.id)));
    Ok(out)
}

/// How a catalogue definition stands against the stored one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DefinitionState {
    /// Stored as the code shipped it.
    Shipped,
    /// Stored, and changed since: an operator's edit, kept.
    Edited,
    /// Not stored: deleted, or never seeded on this install.
    Missing,
}

impl DefinitionState {
    /// The word `trovato site catalogue` prints.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Shipped => "shipped",
            Self::Edited => "edited",
            Self::Missing => "missing",
        }
    }
}

/// One row of [`report`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct CatalogueEntry {
    /// `kernel` or the plugin's name.
    pub owner: String,
    /// The kind.
    pub kind: String,
    /// The id.
    pub id: String,
    /// What the code shipped.
    pub shipped_sha256: String,
    /// What is stored now, `None` when nothing is.
    pub stored_sha256: Option<String>,
    /// Which of the three it is.
    #[serde(serialize_with = "state_word")]
    pub state: DefinitionState,
}

fn state_word<S: serde::Serializer>(state: &DefinitionState, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(state.as_str())
}

/// Every row of `catalogue_definition` beside the definition stored now, by
/// owner, kind and id.
///
/// # Errors
///
/// When either cannot be read.
pub async fn report(pool: &PgPool) -> Result<Vec<CatalogueEntry>> {
    let recorded: Vec<(String, String, String, String)> = sqlx::query_as(
        "SELECT owner::text, kind::text, id::text, sha256::text FROM catalogue_definition",
    )
    .fetch_all(pool)
    .await
    .context("failed to read the catalogue")?;
    let now: BTreeMap<(String, String), String> = stored(pool)
        .await?
        .into_iter()
        .map(|s| ((s.kind.as_str().to_string(), s.id), s.sha256))
        .collect();
    let mut out: Vec<CatalogueEntry> = recorded
        .into_iter()
        .map(|(owner, kind, id, shipped)| {
            let stored = now.get(&(kind.clone(), id.clone())).cloned();
            let state = match &stored {
                None => DefinitionState::Missing,
                Some(hash) if *hash == shipped => DefinitionState::Shipped,
                Some(_) => DefinitionState::Edited,
            };
            CatalogueEntry {
                owner,
                kind,
                id,
                shipped_sha256: shipped,
                stored_sha256: stored,
                state,
            }
        })
        .collect();
    out.sort_by(|a, b| (&a.owner, &a.kind, &a.id).cmp(&(&b.owner, &b.kind, &b.id)));
    Ok(out)
}

/// The owners [`SHIPPED_FILES`] names.
pub fn owners() -> BTreeSet<&'static str> {
    SHIPPED_FILES.iter().map(|(owner, _)| *owner).collect()
}

#[cfg(test)]
// A test fails loudly on a fixture that does not parse.
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn every_compiled_in_file_parses_and_names_each_definition_once() {
        let mut seen = BTreeSet::new();
        for (owner, text) in SHIPPED_FILES {
            assert!(text.starts_with(FILE_HEADER), "{owner}'s file is generated");
            for s in parse_file(owner, text).expect("a generated file parses") {
                assert!(
                    seen.insert((s.kind.clone(), s.id.clone())),
                    "{} {} is shipped twice",
                    s.kind,
                    s.id
                );
                let json: serde_json::Value =
                    serde_json::from_str(&s.json).expect("a shipped definition parses");
                assert_eq!(crate::canonical::canonical_json(&json), s.json);
                assert_eq!(crate::canonical::sha256_hex(&json), s.sha256, "{}", s.id);
            }
        }
        assert!(owners().contains(KERNEL));
    }

    #[test]
    fn each_owner_has_the_file_of_its_name() {
        for (owner, file) in SHIPPED_FILE_NAMES {
            assert_eq!(
                owner, file,
                "the owner {owner} is given the file {file}.tsv"
            );
        }
        assert_eq!(SHIPPED_FILE_NAMES.len(), SHIPPED_FILES.len());
    }

    #[test]
    fn a_file_round_trips_and_a_bad_line_is_refused() {
        let hash = "a".repeat(64);
        let text = render_file(&[
            (
                "text_format".into(),
                "plain_text".into(),
                serde_json::json!({"name": "Plain\ttext\n"}),
            ),
            (
                "gather".into(),
                "core.all_items".into(),
                serde_json::json!({}),
            ),
        ]);
        let parsed = parse_file("kernel", &text).expect("a rendered file parses");
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].kind, "gather", "sorted by kind and id");
        assert_eq!(parsed[1].json, r#"{"name":"Plain\ttext\n"}"#);
        assert!(parse_file("kernel", &format!("gather\tx\t{hash}\n")).is_err());
        assert!(parse_file("kernel", &format!("view\tx\t{hash}\t{{}}\n")).is_err());
        assert!(parse_file("kernel", "gather\tx\tABC\t{}\n").is_err());
    }

    #[test]
    fn a_shipped_definition_is_found_by_its_owner() {
        let of = |owner: &str, id: &str| {
            shipped_definition(owner, DefinitionKind::ItemType, id).expect("the files parse")
        };
        assert_eq!(
            of(KERNEL, "page").expect("the kernel ships page")["type"],
            "page"
        );
        assert!(of(names::TROVATO_BLOG, "blog").is_some());
        assert!(of("blog", "blog").is_some(), "without its prefix");
        assert!(of(KERNEL, "blog").is_none(), "another owner's");
        assert!(of(KERNEL, "no_such_type").is_none());
    }
}
