#![allow(clippy::unwrap_used, clippy::expect_used)]
//! `trovato drupal extract` against a Drupal 10 shaped `config` table.
//!
//! The Drupal database is a scratch database loaded from
//! `tests/fixtures/drupal10/config.sql`; the Trovato database the output is
//! imported into is another. Both are dropped when the test ends, and the
//! output directories are removed with their `TempDir`.

use std::collections::BTreeMap;
use std::path::Path;

use sqlx::PgPool;
use trovato_kernel::config_storage::DirectConfigStorage;
use trovato_kernel::config_storage::yaml::import_config;
use trovato_kernel::drupal::{PgSource, Report, extract};

const FIXTURE: &str = include_str!("fixtures/drupal10/config.sql");

async fn drupal_db(label: &str) -> trovato_test_utils::ScratchDb {
    let db = trovato_test_utils::ScratchDb::create(label).await;
    sqlx::raw_sql(FIXTURE).execute(db.pool()).await.unwrap();
    db
}

/// Every row of `config`, as one comparable string.
async fn snapshot(pool: &PgPool) -> Vec<(String, String, Vec<u8>)> {
    sqlx::query_as("SELECT collection, name, data FROM config ORDER BY collection, name")
        .fetch_all(pool)
        .await
        .unwrap()
}

/// Every file under `dir`, by relative path.
fn read_tree(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut files = BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for entry in std::fs::read_dir(&d).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else {
                let rel = path
                    .strip_prefix(dir)
                    .unwrap()
                    .to_string_lossy()
                    .to_string();
                files.insert(rel, std::fs::read(&path).unwrap());
            }
        }
    }
    files
}

fn entry<'a>(
    report: &'a Report,
    kind: &str,
    reason_contains: &str,
) -> &'a trovato_kernel::drupal::report::Entry {
    report
        .unmapped
        .iter()
        .find(|e| e.kind == kind && e.reason.contains(reason_contains))
        .unwrap_or_else(|| panic!("no {kind} / {reason_contains} in {:#?}", report.unmapped))
}

#[tokio::test]
async fn extract_writes_config_that_imports_and_reports_the_rest() {
    let drupal = drupal_db("drupal_extract").await;
    let before = snapshot(drupal.pool()).await;
    let out = tempfile::tempdir().unwrap();

    let source = PgSource::connect(&drupal.url()).await.unwrap();
    let report = extract(&source, out.path(), "fixture-site").await.unwrap();

    // The source is untouched, and its session cannot write.
    assert_eq!(snapshot(drupal.pool()).await, before);
    let write = sqlx::query("DELETE FROM config")
        .execute(source.pool())
        .await;
    let err = write.expect_err("the extractor's session must be read only");
    // 25006 is read_only_sql_transaction, not a privilege or connection error.
    assert_eq!(
        err.as_database_error().and_then(|e| e.code()).as_deref(),
        Some("25006"),
        "{err}"
    );
    assert_eq!(snapshot(drupal.pool()).await, before);

    assert_eq!(report.mapped["item_types"], 3);
    assert_eq!(report.mapped["categories"], 2);
    assert_eq!(report.mapped["roles"], 4);
    assert_eq!(report.mapped["text_formats"], 3);

    // What the report lists, with counts.
    assert_eq!(entry(&report, "field_type_unmapped", "daterange").count, 1);
    assert_eq!(entry(&report, "field_type_unmapped", "comment").count, 1);
    assert_eq!(entry(&report, "reference_unmapped", "\"media\"").count, 1);
    assert_eq!(
        entry(&report, "reference_unmapped", "2 vocabularies").count,
        1
    );
    assert_eq!(entry(&report, "reference_unmapped", "2 types").count, 1);
    let other = entry(&report, "field_other_entity", "taxonomy_term");
    assert_eq!(
        other.subjects,
        vec!["taxonomy_term.tags.field_color (string)"]
    );
    assert_eq!(
        entry(&report, "field_other_entity", "user entities").count,
        1
    );
    assert_eq!(entry(&report, "config_unmapped", "comment type").count, 1);
    assert_eq!(entry(&report, "config_unmapped", "media type").count, 1);
    assert_eq!(entry(&report, "config_unmapped", "paragraph type").count, 2);
    assert_eq!(
        entry(&report, "permission_unmapped", "administer nodes").subjects,
        vec!["editor"]
    );
    assert_eq!(entry(&report, "filter_unmapped", "filter_align").count, 1);
    assert_eq!(
        entry(&report, "filter_unmapped", "filter_htmlcorrector").count,
        1
    );
    let attachment = report
        .notes
        .iter()
        .find(|n| n.kind == "file_restriction_not_kept" && n.reason.contains("txt pdf"))
        .expect("the attachment extension restriction is reported");
    assert_eq!(attachment.subjects, vec!["node.page.field_attachment"]);
    let decimal = report
        .notes
        .iter()
        .find(|n| n.kind == "decimal_as_float")
        .unwrap();
    assert_eq!(decimal.subjects, vec!["node.event.field_price"]);
    assert!(out.path().join("report.json").exists());
    assert!(out.path().join("report.md").exists());
    let json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(out.path().join("report.json")).unwrap()).unwrap();
    assert_eq!(json["site_key"], "fixture-site");

    // The output loads into a fresh Trovato database.
    let trovato = trovato_test_utils::ScratchDb::create("drupal_extract_into").await;
    trovato_kernel::db::run_migrations(trovato.pool())
        .await
        .unwrap();
    let storage = DirectConfigStorage::new(trovato.pool().clone());
    import_config(&storage, trovato.pool(), &out.path().join("config"), false)
        .await
        .expect("config import must accept the extractor's output");

    let types: Vec<String> = sqlx::query_scalar("SELECT type FROM item_type ORDER BY type")
        .fetch_all(trovato.pool())
        .await
        .unwrap();
    for wanted in ["article", "event", "page"] {
        assert!(types.contains(&wanted.to_string()), "{wanted} in {types:?}");
    }
    let settings: serde_json::Value =
        sqlx::query_scalar("SELECT settings FROM item_type WHERE type = 'event'")
            .fetch_one(trovato.pool())
            .await
            .unwrap();
    let fields = settings["fields"].as_array().unwrap();
    let field = |name: &str| {
        fields
            .iter()
            .find(|f| f["field_name"] == name)
            .unwrap_or_else(|| panic!("{name}"))
    };
    assert_eq!(field("field_price")["field_type"], "Float");
    assert_eq!(field("field_contact")["field_type"], "Email");
    assert_eq!(field("field_contact")["required"], true);
    assert_eq!(field("field_contact")["cardinality"], -1);
    assert_eq!(field("field_website")["field_type"], "Link");
    assert_eq!(field("field_kind")["field_type"], "List");
    assert_eq!(
        field("field_kind")["settings"]["allowed_values"][1]["label"],
        "Atelier"
    );
    assert_eq!(field("field_phone")["field_type"], "Telephone");
    assert_eq!(field("field_starts")["field_type"], "Date");
    assert_eq!(field("field_image")["field_type"], "File");
    assert!(fields.iter().all(|f| f["field_name"] != "field_period"));
    let article: serde_json::Value =
        sqlx::query_scalar("SELECT settings FROM item_type WHERE type = 'article'")
            .fetch_one(trovato.pool())
            .await
            .unwrap();
    let article = article["fields"].as_array().unwrap();
    let a = |name: &str| {
        article
            .iter()
            .find(|f| f["field_name"] == name)
            .unwrap_or_else(|| panic!("{name}"))
    };
    assert_eq!(a("field_subtitle")["field_type"]["Text"]["max_length"], 120);
    assert_eq!(a("field_tags")["field_type"]["CategoryReference"], "tags");
    assert_eq!(a("field_related")["field_type"]["RecordReference"], "event");
    assert_eq!(a("body")["field_type"], "TextLong");
    assert_eq!(a("body")["settings"]["allowed_formats"][0], "basic_html");
    let page: serde_json::Value =
        sqlx::query_scalar("SELECT settings FROM item_type WHERE type = 'page'")
            .fetch_one(trovato.pool())
            .await
            .unwrap();
    let sections = page["fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["field_name"] == "field_sections")
        .unwrap();
    assert_eq!(
        sections["field_type"]["Compound"]["allowed_types"],
        serde_json::json!(["quote", "text_block"])
    );

    let categories: Vec<String> = sqlx::query_scalar("SELECT id FROM category ORDER BY id")
        .fetch_all(trovato.pool())
        .await
        .unwrap();
    assert!(categories.contains(&"tags".to_string()) && categories.contains(&"topics".to_string()));

    let perms: Vec<String> = sqlx::query_scalar(
        "SELECT p.permission FROM role_permissions p JOIN roles r ON r.id = p.role_id \
         WHERE r.name = 'Éditeur' ORDER BY 1",
    )
    .fetch_all(trovato.pool())
    .await
    .unwrap();
    assert_eq!(
        perms,
        vec![
            "access content",
            "create content",
            "edit own content",
            "use basic_html",
            "use full_html"
        ]
    );
    let admin: Vec<String> = sqlx::query_scalar(
        "SELECT p.permission FROM role_permissions p JOIN roles r ON r.id = p.role_id WHERE r.name = 'Administrator'",
    )
    .fetch_all(trovato.pool())
    .await
    .unwrap();
    // An `is_admin` role carries across as the property, not as a grant.
    assert!(admin.is_empty(), "{admin:?}");
    let admin_property: bool =
        sqlx::query_scalar("SELECT is_admin FROM roles WHERE name = 'Administrator'")
            .fetch_one(trovato.pool())
            .await
            .unwrap();
    assert!(
        admin_property,
        "the Drupal is_admin role keeps its property"
    );
    let format_filter: String =
        sqlx::query_scalar("SELECT filter FROM text_format WHERE format = 'basic_html'")
            .fetch_one(trovato.pool())
            .await
            .unwrap();
    assert_eq!(format_filter, "html");
}

#[tokio::test]
async fn a_rerun_writes_byte_identical_files_and_site_key_changes_ids() {
    let drupal = drupal_db("drupal_rerun").await;
    let source = PgSource::connect(&drupal.url()).await.unwrap();
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    extract(&source, first.path(), "k").await.unwrap();
    extract(&source, second.path(), "k").await.unwrap();
    let a = read_tree(first.path());
    assert!(a.len() > 10);
    assert_eq!(a, read_tree(second.path()));

    // Into the same directory again: stale files go, the rest is identical.
    std::fs::write(first.path().join("config/role.stale.yml"), "x").unwrap();
    std::fs::write(first.path().join("config/mine.yml"), "keep").unwrap();
    extract(&source, first.path(), "k").await.unwrap();
    let mut again = read_tree(first.path());
    assert_eq!(again.remove("config/mine.yml"), Some(b"keep".to_vec()));
    assert_eq!(a, again);

    // Another site key changes the derived role ids and nothing else.
    let other = tempfile::tempdir().unwrap();
    extract(&source, other.path(), "other").await.unwrap();
    let b = read_tree(other.path());
    let non_role = |m: &BTreeMap<String, Vec<u8>>| {
        m.iter()
            .filter(|(k, _)| {
                !k.starts_with("config/role.") && *k != "report.json" && *k != "report.md"
            })
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect::<BTreeMap<_, _>>()
    };
    assert_eq!(non_role(&a), non_role(&b));
    let roles = |m: &BTreeMap<String, Vec<u8>>| {
        m.keys()
            .filter(|k| k.starts_with("config/role."))
            .cloned()
            .collect::<Vec<_>>()
    };
    assert_ne!(roles(&a), roles(&b));
}

#[tokio::test]
async fn an_object_in_a_blob_is_refused_naming_the_config_key() {
    let drupal = drupal_db("drupal_object").await;
    sqlx::query(
        "UPDATE config SET data = 'O:8:\"stdClass\":0:{}'::bytea WHERE name = 'node.type.page'",
    )
    .execute(drupal.pool())
    .await
    .unwrap();
    let source = PgSource::connect(&drupal.url()).await.unwrap();
    let out = tempfile::tempdir().unwrap();
    let err = extract(&source, out.path(), "k")
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("node.type.page"), "{err}");
}

/// Every blob the fixture holds parses, so the parser's coverage includes the
/// exact bytes the extractor test reads.
#[test]
fn every_fixture_blob_parses() {
    use trovato_kernel::drupal::php::{PhpValue, unserialize_config};
    let mut seen = 0;
    for line in FIXTURE.lines().filter(|l| l.starts_with("('', '")) {
        let rest = &line["('', '".len()..];
        let (name, rest) = rest.split_once("', '").unwrap();
        let blob = rest.rsplit_once("'::bytea)").unwrap().0;
        let value = unserialize_config(name, blob.as_bytes()).unwrap();
        assert!(matches!(value, PhpValue::Array(_)), "{name}");
        seen += 1;
    }
    assert!(seen > 70, "{seen}");
}

/// The multibyte content type name reads by bytes, not characters.
#[test]
fn fixture_multibyte_blob_reads_by_bytes() {
    use trovato_kernel::drupal::php::unserialize;
    let line = FIXTURE
        .lines()
        .find(|l| l.contains("node.type.event"))
        .unwrap();
    let blob = line
        .split("', '")
        .nth(2)
        .unwrap()
        .rsplit_once("'::bytea")
        .unwrap()
        .0;
    let v = unserialize(blob.as_bytes()).unwrap();
    assert_eq!(v.get("name").unwrap().as_str(), Some("Évènement 📅"));
}

/// The command with no `--site-key` and an unusable `DATABASE_URL`: the key is
/// the database the server reports, and the Trovato database is never opened.
#[tokio::test]
async fn the_command_defaults_the_site_key_and_ignores_database_url() {
    let drupal = drupal_db("drupal_cmd").await;
    let out = tempfile::tempdir().unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_trovato"))
        .args(["drupal", "extract", "--source", &drupal.url(), "--out"])
        .arg(out.path())
        .env("DATABASE_URL", "postgres://nobody@127.0.0.1:1/none")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(out.path().join("report.json")).unwrap()).unwrap();
    let expected: String = sqlx::query_scalar("SELECT current_database()::text")
        .fetch_one(drupal.pool())
        .await
        .unwrap();
    assert!(!expected.is_empty());
    assert_eq!(json["site_key"], expected);
}
