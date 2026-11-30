#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The one static guard on interface text: every word a template or a script
//! puts on a page goes through translation, read from the source files
//! themselves.
//!
//! Two halves, one test binary, no database:
//!
//! - **Templates.** Every template a page renders (`templates/**` and each
//!   plugin's `templates/**`, mail templates excepted: a mail goes out in its
//!   recipient's language through its own path) has no letter in a text node,
//!   or in an attribute a person hears or sees (`aria-label`, `title`,
//!   `placeholder`, `alt`, `aria-description`, `data-confirm`, a button's
//!   `value`), outside a Tera tag. Interface text is `{{ t(s="…") }}`; data is
//!   printed `{{ value }}`. A brand name or a code word that is not
//!   translated is [`ALLOWED_WORDS`]. This was a Node script for the admin
//!   templates only (`check-template-strings.mjs`, B199), run by hand.
//! - **Scripts.** Every script under `static/js/` assigns no literal word to
//!   a property that shows it (`textContent`, `innerHTML`, `innerText`,
//!   `placeholder`, `title`, or `aria-label` / `title` / `placeholder`
//!   through `setAttribute`, or `document.createTextNode`). A script asks for
//!   a word with `window.trovatoText('…')`, from the translated table the page
//!   renders (`templates/script-text.html`). B253 started this for two admin
//!   scripts; B86b fixed the last seven (B270) and made it every script.
//!
//! The rendered check is `admin_i18n_test.rs`: marker mode, every admin and
//! front-end page, which also sees words built in Rust. This one is quicker
//! and sees templates no crawl reaches.

mod common;

use regex::Regex;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

// ---------------------------------------------------------------- templates

/// Words a template may print untranslated: names, and code a person types.
const ALLOWED_WORDS: &[&str] = &["Trovato", "Puck", "JSON", "API", "RSS", "URL"];

/// Every template a page renders, repo-relative.
fn page_templates(root: &Path) -> Vec<PathBuf> {
    let mut dirs = vec![root.join("templates")];
    if let Ok(plugins) = std::fs::read_dir(root.join("plugins")) {
        for plugin in plugins.flatten() {
            let dir = plugin.path().join("templates");
            if dir.is_dir() {
                dirs.push(dir);
            }
        }
    }
    let mut files = Vec::new();
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(&dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                if path.file_name().is_some_and(|n| n != "email") {
                    dirs.push(path);
                }
            } else if path.extension().is_some_and(|e| e == "html") {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

/// Blank out what is not text on the page, keeping line numbers: Tera
/// comments, tags and expressions, `<script>` and `<style>` bodies, HTML
/// comments.
fn strip(source: &str) -> String {
    static BLOCKS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
        [
            r"(?s)\{#.*?#\}",
            r"(?is)<script\b.*?</script>",
            r"(?is)<style\b.*?</style>",
            r"(?s)\{\{.*?\}\}",
            r"(?s)\{%.*?%\}",
            r"(?s)<!--.*?-->",
        ]
        .iter()
        .map(|p| Regex::new(p).expect("valid regex"))
        .collect()
    });
    let mut out = source.to_string();
    for re in BLOCKS.iter() {
        out = re
            .replace_all(&out, |c: &regex::Captures<'_>| {
                c[0].chars()
                    .map(|ch| if ch == '\n' { '\n' } else { ' ' })
                    .collect::<String>()
            })
            .into_owned();
    }
    out
}

/// Whether `text` has a letter that is not an entity or an allowed word.
fn has_words(text: &str) -> bool {
    static ENTITY: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"&[a-zA-Z]+;|&#x?[0-9a-fA-F]+;").expect("valid regex"));
    let text = ENTITY.replace_all(text, " ");
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().any(char::is_alphabetic))
        .any(|w| !ALLOWED_WORDS.contains(&w))
}

/// Every literal word in a template's source, as `line: what`.
fn untranslated_in_template(source: &str) -> Vec<String> {
    static TEXT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r">([^<>]*)<").expect("valid"));
    static ATTR: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r#"\b(aria-label|title|placeholder|alt|aria-description|data-confirm)\s*=\s*"([^"]*)""#,
        )
        .expect("valid")
    });
    static BUTTON: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"<input\b[^>]*type="(?:submit|button|reset)"[^>]*>"#).expect("valid")
    });
    static VALUE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"\bvalue\s*=\s*"([^"]*)""#).expect("valid"));

    let s = strip(source);
    let line = |at: usize| s[..at].matches('\n').count() + 1;
    let mut found = Vec::new();
    for c in TEXT.captures_iter(&s) {
        if has_words(&c[1]) {
            found.push(format!(
                "{}: text \"{}\"",
                line(c.get(0).unwrap().start()),
                c[1].trim()
            ));
        }
    }
    for c in ATTR.captures_iter(&s) {
        if has_words(&c[2]) {
            found.push(format!(
                "{}: {}=\"{}\"",
                line(c.get(0).unwrap().start()),
                &c[1],
                &c[2]
            ));
        }
    }
    for m in BUTTON.find_iter(&s) {
        if let Some(v) = VALUE.captures(m.as_str())
            && has_words(&v[1])
        {
            found.push(format!("{}: button value=\"{}\"", line(m.start()), &v[1]));
        }
    }
    found
}

#[test]
fn no_template_prints_a_word_outside_t() {
    let root = common::project_root();
    let mut problems = Vec::new();
    let files = page_templates(&root);
    assert!(files.len() > 100, "found only {} templates", files.len());
    for file in files {
        let source = std::fs::read_to_string(&file).unwrap();
        for found in untranslated_in_template(&source) {
            problems.push(format!(
                "{}:{found}",
                file.strip_prefix(&root).unwrap_or(&file).display()
            ));
        }
    }
    assert!(
        problems.is_empty(),
        "template text that does not go through t() (wrap it in {{{{ t(s=\"…\") }}}}, \
         or add a brand name to ALLOWED_WORDS):\n{}",
        problems.join("\n")
    );
}

#[test]
fn the_template_check_catches_a_word_and_passes_t_data_and_brands() {
    let bad = "<p>Hello</p>\n<a title=\"Go home\">{{ t(s=\"Home\") }}</a>\n<input type=\"submit\" value=\"Save\">";
    assert_eq!(
        untranslated_in_template(bad),
        vec![
            "1: text \"Hello\"".to_string(),
            "2: title=\"Go home\"".to_string(),
            "3: button value=\"Save\"".to_string(),
        ]
    );
    let good = "{# A comment with words #}\n<p>{{ t(s=\"Hello\") }} {{ user.name }}</p>\n\
        <p>&copy; Trovato &middot; 3</p>\n<script>el.textContent = 'x';</script>\n\
        {% if a %}<b>{{ t(s='Bold') }}</b>{% endif %}";
    assert_eq!(untranslated_in_template(good), Vec::<String>::new());
}

// ------------------------------------------------------------------ scripts

/// `.textContent = '…'`, `.innerHTML = "…"`, and the same for `innerText`,
/// `placeholder`, `title`: a non-empty quoted literal assigned to a property
/// that displays it. Two alternatives rather than a backreference on the
/// quote char: this crate's `regex` engine (guaranteed linear time) supports
/// neither backreferences nor lookaround.
static PROPERTY_ASSIGN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"\.(textContent|innerHTML|innerText|placeholder|title)\s*=\s*(?:'([^']+)'|"([^"]+)")"#,
    )
    .expect("valid regex")
});

/// `setAttribute('aria-label', '…')` and the same for `title`/`placeholder`.
static SET_ATTRIBUTE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"setAttribute\(\s*(?:'(aria-label|title|placeholder)'|"(aria-label|title|placeholder)")\s*,\s*(?:'([^']+)'|"([^"]+)")\s*\)"#,
    )
    .expect("valid regex")
});

/// `document.createTextNode('…')`.
static CREATE_TEXT_NODE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"createTextNode\(\s*(?:'([^']+)'|"([^"]+)")\s*\)"#).expect("valid regex")
});

/// The first non-empty alternative among `groups`, by index.
fn first_some<'a>(groups: &[Option<regex::Match<'a>>]) -> Option<&'a str> {
    groups.iter().flatten().map(|m| m.as_str()).next()
}

/// Whether a matched literal is a word on the page rather than incidental:
/// not an escape sequence standing in for a symbol (`'✅ '`), not an HTML
/// fragment a script assembles by concatenation, and with a letter in it.
fn looks_like_text(value: &str) -> bool {
    !value.starts_with('\\')
        && !value.contains('<')
        && !value.contains('>')
        && value.chars().any(char::is_alphabetic)
}

/// Every literal, display-setting assignment `source` makes, each reported
/// as `property: "value"`.
fn literal_display_assignments(source: &str) -> Vec<String> {
    let mut found = Vec::new();
    for cap in PROPERTY_ASSIGN.captures_iter(source) {
        let value = first_some(&[cap.get(2), cap.get(3)]).unwrap_or_default();
        if looks_like_text(value) {
            found.push(format!("{}: \"{value}\"", &cap[1]));
        }
    }
    for cap in SET_ATTRIBUTE.captures_iter(source) {
        let attr = first_some(&[cap.get(1), cap.get(2)]).unwrap_or_default();
        let value = first_some(&[cap.get(3), cap.get(4)]).unwrap_or_default();
        if looks_like_text(value) {
            found.push(format!("setAttribute({attr}): \"{value}\""));
        }
    }
    for cap in CREATE_TEXT_NODE.captures_iter(source) {
        let value = first_some(&[cap.get(1), cap.get(2)]).unwrap_or_default();
        if looks_like_text(value) {
            found.push(format!("createTextNode: \"{value}\""));
        }
    }
    found
}

/// The page builder editor's bundle, built by esbuild from
/// [`EDITOR_SOURCES`] and committed: minified, with its libraries' code in
/// it, so the sources are what is read.
const EDITOR_BUNDLE: &str = "page-builder-editor.js";

/// The editor's TypeScript sources.
const EDITOR_SOURCES: &str = "plugins/trovato_page_builder/editor/src";

/// Every script a page runs, as source: `static/js/*.js` but the editor's
/// bundle, and the editor's sources in its place.
fn scripts(root: &Path) -> Vec<PathBuf> {
    let mut scripts: Vec<PathBuf> = std::fs::read_dir(root.join("static/js"))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "js"))
        .filter(|p| p.file_name().is_some_and(|n| n != EDITOR_BUNDLE))
        .collect();
    let mut dirs = vec![root.join(EDITOR_SOURCES)];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(&dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                dirs.push(path);
            } else if path.extension().is_some_and(|e| e == "ts" || e == "tsx")
                && !path.to_string_lossy().contains(".test.")
            {
                scripts.push(path);
            }
        }
    }
    scripts.sort();
    scripts
}

#[test]
fn no_script_sets_a_literal_word_into_the_page() {
    let root = common::project_root();
    let scripts = scripts(&root);
    assert!(scripts.len() > 20, "found only {} scripts", scripts.len());
    let mut problems = Vec::new();
    for path in scripts {
        let source = std::fs::read_to_string(&path).unwrap();
        for found in literal_display_assignments(&source) {
            problems.push(format!(
                "{}: {found}",
                path.strip_prefix(&root).unwrap_or(&path).display()
            ));
        }
    }
    assert!(
        problems.is_empty(),
        "scripts set a literal word into the page, bypassing translation \
         (use window.trovatoText and add the word to templates/script-text.html):\n{}",
        problems.join("\n")
    );
}

/// The guard actually catches a reintroduced literal: proven here on a
/// string standing in for a script.
#[test]
fn the_script_check_catches_a_literal_and_not_a_translated_reference_or_a_clear() {
    let regression = "msgEl.textContent = 'Testing connection...';";
    assert_eq!(
        literal_display_assignments(regression),
        vec!["textContent: \"Testing connection...\"".to_string()]
    );

    let fixed = "msgEl.textContent = tr('Testing connection...');";
    assert_eq!(literal_display_assignments(fixed), Vec::<String>::new());

    let clears = "\
        el.innerHTML = '';\n\
        el.textContent = \"\";\n\
        el.textContent = '\u{d7}';\n\
        el.setAttribute('aria-label', i18n.remove_filter);\n\
        document.createTextNode(' ' + i18n.singular_label);\n\
    ";
    assert_eq!(literal_display_assignments(clears), Vec::<String>::new());

    let incidental = "\
        msgEl.textContent = (ok ? '\\u2705 ' : '\\u274c ') + data.message;\n\
        row.innerHTML = '<select name=\"op_' + idx + '\"></select>';\n\
    ";
    assert_eq!(
        literal_display_assignments(incidental),
        Vec::<String>::new()
    );
}

/// Every word a script asks `trovatoText` for is in the translated table the
/// page renders, so it is in the `.pot` and a translation reaches it.
#[test]
fn every_script_word_is_in_the_translated_table() {
    static CALL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"\btr\(\s*(?:'((?:[^'\\]|\\.)*)'|"((?:[^"\\]|\\.)*)")"#).expect("valid")
    });
    let root = common::project_root();
    let table = std::fs::read_to_string(root.join("templates/script-text.html")).unwrap();
    let mut missing = Vec::new();
    for path in scripts(&root) {
        let source = std::fs::read_to_string(&path).unwrap();
        for cap in CALL.captures_iter(&source) {
            let word = first_some(&[cap.get(1), cap.get(2)])
                .unwrap_or_default()
                .replace("\\'", "'")
                .replace("\\\"", "\"");
            let entry = format!("data-s=\"{}\"", word.replace('"', "&quot;"));
            if !table.contains(&entry) {
                missing.push(format!(
                    "{}: {word}",
                    path.file_name().unwrap().to_string_lossy()
                ));
            }
        }
    }
    missing.sort();
    missing.dedup();
    assert!(
        missing.is_empty(),
        "words scripts ask trovatoText for, missing from templates/script-text.html:\n{}",
        missing.join("\n")
    );
}
