#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! "Blog" never names a hosted site again (BG69).
//!
//! A hosted tenant is a **site**; an install that hosts sites is a
//! **network**, whose own site is the **main site**; an install hosting
//! nothing else is a **single site** (docs/design/hosted-tenancy.md). Before
//! BG69 the code, the CLI, the admin screens, the permissions, the schema, the
//! manifest and the docs called a hosted site a "blog", which collided with
//! the blog content type. These tests fail when that use comes back, in:
//!
//! 1. the CLI's help, every subcommand's included;
//! 2. the admin templates and the translation template;
//! 3. the kernel migrations after the one that did the rename;
//! 4. the plugin manifest keys, in the parser and in every manifest;
//! 5. `docs/`, and the documents at the root, `UPGRADING.md` with the notes
//!    waiting for it in `upgrading.d/` among them;
//! 6. the kernel's, SDK's and in-tree plugins' shipped sources (a Rust file
//!    up to its unit tests), the WIT contract, templates, scripts, deploy
//!    and CI, and every file name under them, test files' included, so no
//!    identifier, message or path says it either.
//!
//! "Blog" stays where it means the blog content type and its posts, the
//! `trovato_blog` plugin, the product Trovato Blog or the `trovato.blog`
//! domain, and in third party text. [`KEPT`] holds those uses as patterns,
//! each with its reason; a line is checked with them blanked out. [`KEPT_FILES`]
//! names the few files that are about the content type itself. Keep both
//! short: a new use of the word for a site is renamed, not allowed.
//!
//! These read files and run the `trovato` binary's `--help`, so they need no
//! database. `docs/` is read by walking it, so a Markdown-only pull request
//! (which CI's trigger filter skips) is checked by the next full run and by
//! `./scripts/test-changed.sh`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use regex::Regex;

/// The migration that renamed every blog-named table, column, function,
/// permission and stored value. Kernel migrations after it are scanned.
const RENAME_MIGRATION: &str = "20261231003100";

/// This file, which names the word it refuses.
const THIS_FILE: &str = "crates/kernel/tests/site_word_guard_test.rs";

/// The uses of the word that stay, matched case-insensitively and blanked
/// before a line is checked. Pattern, then why it stays.
const KEPT: &[(&str, &str)] = &[
    (
        r"trovato[_.\-/]blog",
        "the trovato_blog plugin and the trovato.blog domain",
    ),
    (r"(?-i:Trovato Blog)", "the product name"),
    (
        r"blog[ _\-]?posts?",
        "a blog post is an item of the blog content type",
    ),
    (
        r"blog[ _\-]listing",
        "the blog content type's listing gather and its template",
    ),
    (
        r"(full|item|query|template|teasers)(--|-|/)blog",
        "the blog content type's lens, element and fixture templates",
    ),
    (
        r"blog[ _\-]teaser",
        "the blog content type's teaser and its CSS class",
    ),
    (
        r#"(?-i:["'`]blog["'`])"#,
        "the blog content type's machine name, quoted (lower case: a quoted \
         \"Blog\" is a label)",
    ),
    (
        r"(?-i:'Blog', '/blog')",
        "the label of the link to /blog a new site's main menu starts with",
    ),
    (
        r#"/blog([/"'`\s)?#.,;:\]>|\\*]|$)"#,
        "the blog content type's URL path (/blog, /blog/feed, /item/add/blog)",
    ),
    (
        r"(create|edit|delete|view)( own| any)? blog content",
        "the permissions derived from the blog content type",
    ),
    (
        r"blog[ _](content[ _])?types?",
        "the blog content type itself",
    ),
    (r"blog(ger|gers|ging)", "third party words about blogging"),
    (
        r"https?://[^\s)>\]]*",
        "third party URLs (one with an `/admin` path is checked: it is this \
         install's own screen)",
    ),
    (
        r"item_type\.blog",
        "the blog content type's config file name",
    ),
    (
        r"\d{14}_[a-z_]*blog[a-z_]*(\.sql)?",
        "an applied migration's file name, which sqlx checks and never changes",
    ),
    (r"kt_blog", "the KernelTrap import's blog content type"),
    (
        r"blog(,| and| or) news|news,blog",
        "the blog and news content types, side by side",
    ),
    (r"(?-i:Bear Blog)", "a third party product"),
];

/// The Markdown regions skipped whole, each with its reason. A region opens
/// with one of these lines and closes with [`REGION_END`], each on its own
/// line.
const REGION_STARTS: &[(&str, &str)] = &[
    (
        "<!-- guard: the blog content type example -->",
        "an example plugin that ships the blog content type, whose names and \
         permissions say blog",
    ),
    (
        "<!-- guard: the old names, for upgrading -->",
        "the upgrade notes name each old command, path, permission, table and \
         key so an operator can find them",
    ),
];
/// The line that closes a region of [`REGION_STARTS`].
const REGION_END: &str = "<!-- /guard -->";

/// Files about the blog content type itself, read whole. Path relative to the
/// repository root, then why.
/// A path ending in `/` names a directory.
const KEPT_FILES: &[(&str, &str)] = &[
    (
        "plugins/trovato_series/src/lib.rs",
        "series navigation for items of the blog content type",
    ),
    (
        "docs/tutorial/",
        "the tutorial points to the bundled blog content type",
    ),
    (
        "docs/building-your-first-site.md",
        "a walk through the blog content type and its listing",
    ),
    (
        "docs/admin/screen-reader/list.yml",
        "a screen reader snapshot of the content list, whose rows name the blog type",
    ),
    (
        "docs/admin/screen-reader/list-filtered.yml",
        "a screen reader snapshot of the content list, whose rows name the blog type",
    ),
    (
        "docs/admin/screen-reader/search-settings.yml",
        "a screen reader snapshot of the search settings, which list the blog type",
    ),
    (
        "docs/design/Design-Project-Meta.md",
        "the original project plan, built around a reference blog plugin",
    ),
    (
        "docs/design/Phases.md",
        "the original phase plan, built around a reference blog plugin",
    ),
    (
        "docs/screenshots/B377/README.md",
        "screenshots of the blog listing",
    ),
];

/// Single lines that keep the word in its ordinary sense: a path, a piece of
/// the line, and why. An entry that matches no line fails, so the list never
/// outlives the text it allows.
const KEPT_LINES: &[(&str, &str, &str)] = &[
    (
        "crates/kernel/src/theme/trovato_rs_tests.rs",
        "(\"site.blog_listing\", \"Blog\", \"Blog\"),",
        "the title of the blog content type's listing gather",
    ),
    (
        "crates/kernel/src/theme/trovato_rs_tests.rs",
        "(\"site.blog_archive\", \"Archive\", \"Archivio\"),",
        "the blog content type's archive gather",
    ),
    (
        "docs/api-reference.md",
        "\"label\": \"Blog\",",
        "the label of the blog content type's listing gather, blog_listing",
    ),
    (
        "docs/plugin-development.md",
        "\"title\": \"Blog\",",
        "the title of the blog content type's /blog/feed.xml feed",
    ),
    (
        "crates/kernel/src/models/role.rs",
        "current.replacen(\"site\", \"blog\", 1)",
        "refuses a site permission by its old name, naming its new one",
    ),
    (
        "crates/kernel/src/plugin/info_parser.rs",
        "&[(\"blog_tables\", \"site_tables\")]",
        "refuses the old manifest key, naming its new one",
    ),
    (
        "docs/design/themes.md",
        "Three real blogs are the reference readers",
        "real third party blogs the themes were designed against",
    ),
    (
        "docs/design/themes.md",
        "sailing, travel and outdoor blogs",
        "the audience a theme is for, in the ordinary sense",
    ),
    (
        "docs/design/themes.md",
        "multi topic blogs",
        "the audience a theme is for, in the ordinary sense",
    ),
    (
        "docs/design/themes.md",
        "photography blogs",
        "the audience a theme is for, in the ordinary sense",
    ),
    (
        "docs/design/themes.md",
        "legacy blog themes",
        "themes of other blogging systems",
    ),
    (
        "docs/design/privacy-and-consent.md",
        "personal blogs",
        "a regulator's own words",
    ),
    (
        "docs/design/bottega-needs.md",
        "Bringing old blogs across",
        "blogs on other systems, imported whole",
    ),
    (
        "docs/design/bottega-needs.md",
        "beyond a blog host",
        "what Bottega is, a blog host, in the ordinary sense",
    ),
    (
        "docs/design/Design-Render-Theme.md",
        "Home › Blog › Post",
        "the breadcrumb of a blog post under the blog listing",
    ),
    (
        "docs/design/gather-capability-audit.md",
        "the_blog_tag_page_is_headed_by_its_tag",
        "a test of the blog content type's tag page",
    ),
    (
        "docs/design/tracing-and-performance-tests.md",
        "only the blog and search modules",
        "the trovato_blog plugin's module",
    ),
    (
        "docs/design/display.md",
        "a blog list's theme shape",
        "the blog content type's listing",
    ),
];

/// The repository root.
fn root() -> PathBuf {
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| ".".to_string());
    Path::new(&manifest_dir)
        .parent()
        .and_then(|p| p.parent())
        .unwrap_or(Path::new("."))
        .to_path_buf()
}

/// The kept patterns, compiled.
fn kept() -> Vec<Regex> {
    KEPT.iter()
        .map(|(p, _)| Regex::new(&format!("(?i){p}")).expect("kept pattern"))
        .collect()
}

/// Whether a line still says "blog" once the kept uses are blanked. A
/// match reaching into an `/admin` path is never blanked: an admin screen's
/// address is this install's own, whatever host a URL gives it.
fn says_blog(kept: &[Regex], line: &str) -> bool {
    if !line.to_ascii_lowercase().contains("blog") {
        return false;
    }
    let mut rest = line.to_string();
    for re in kept {
        if let std::borrow::Cow::Owned(blanked) = re.replace_all(&rest, |c: &regex::Captures| {
            if c[0].contains("/admin") {
                c[0].to_string()
            } else {
                " ".to_string()
            }
        }) {
            rest = blanked;
        }
    }
    rest.to_ascii_lowercase().contains("blog")
}

/// Every offending line of `text`, as `<label>:<line>: <text>`, outside a
/// region of [`REGION_STARTS`].
fn offences(kept: &[Regex], label: &str, text: &str) -> Vec<String> {
    let mut inside = false;
    let mut out = Vec::new();
    for (i, l) in text.lines().enumerate() {
        match l.trim() {
            t if REGION_STARTS.iter().any(|(start, _)| *start == t) => inside = true,
            REGION_END => inside = false,
            _ if !inside && says_blog(kept, l) && !is_kept_line(label, l) => {
                out.push(format!("{label}:{}: {}", i + 1, l.trim()));
            }
            _ => {}
        }
    }
    assert!(!inside, "{label}: a guard region opened and never closed");
    out
}

/// Every file under `dir` (relative to the root) whose name ends in one of
/// `exts`, sorted, as paths relative to the root.
fn files_under(dir: &str, exts: &[&str]) -> Vec<String> {
    let base = root();
    let mut out = Vec::new();
    let mut stack = vec![base.join(dir)];
    while let Some(d) = stack.pop() {
        let Ok(entries) = fs::read_dir(&d) else {
            continue;
        };
        for e in entries.flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            if p.is_dir() {
                if name != "target" && name != "node_modules" && !name.starts_with('.') {
                    stack.push(p);
                }
            } else if exts.is_empty() || exts.iter().any(|x| name.ends_with(x)) {
                let rel = p
                    .strip_prefix(&base)
                    .expect("under the root")
                    .to_string_lossy()
                    .replace('\\', "/");
                out.push(rel);
            }
        }
    }
    out.sort();
    out
}

fn is_kept_file(rel: &str) -> bool {
    KEPT_FILES
        .iter()
        .any(|(f, _)| *f == rel || (f.ends_with('/') && rel.starts_with(f)))
}

/// Whether `line` of `rel` is one of [`KEPT_LINES`].
fn is_kept_line(rel: &str, line: &str) -> bool {
    KEPT_LINES
        .iter()
        .any(|(f, text, _)| *f == rel && line.contains(text))
}

/// Scan files, returning every offending line.
fn scan(files: &[String]) -> Vec<String> {
    let kept = kept();
    let mut out = Vec::new();
    for rel in files {
        if is_kept_file(rel) {
            continue;
        }
        let Ok(text) = fs::read_to_string(root().join(rel)) else {
            continue;
        };
        out.extend(offences(&kept, rel, shipped_part(rel, &text)));
    }
    out
}

/// The part of a file that ships: a Rust file up to its first
/// `#[cfg(test)]`, whose unit tests use the blog content type as a fixture;
/// any other file whole.
fn shipped_part<'a>(rel: &str, text: &'a str) -> &'a str {
    if !rel.ends_with(".rs") {
        return text;
    }
    match text.find("\n#[cfg(test)]") {
        Some(at) => &text[..at],
        None => text,
    }
}

fn fail_on(what: &str, found: &[String]) {
    assert!(
        found.is_empty(),
        "{} line(s) in {what} call a hosted site a \"blog\"; it is a site (the \
         network's own is the main site). Rename it, or, if it means the blog \
         content type, the trovato_blog plugin, Trovato Blog or trovato.blog, \
         see KEPT in this file:\n{}",
        found.len(),
        found.join("\n")
    );
}

/// The subcommand names a `--help` output lists under `Commands:`.
fn subcommands(help: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut inside = false;
    for line in help.lines() {
        if line.trim_end() == "Commands:" {
            inside = true;
            continue;
        }
        if inside {
            if !line.starts_with("  ") {
                if line.trim().is_empty() {
                    continue;
                }
                break;
            }
            if let Some(name) = line.split_whitespace().next()
                && line.starts_with("  ")
                && !line.starts_with("   ")
                && name != "help"
            {
                out.push(name.to_string());
            }
        }
    }
    out
}

fn help_of(path: &[String]) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_trovato"))
        .args(path)
        .arg("--help")
        .env_remove("DATABASE_URL")
        .output()
        .expect("run trovato --help");
    assert!(
        output.status.success(),
        "trovato {} --help failed: {}",
        path.join(" "),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// Part 1: The CLI's help, every subcommand's included.
#[test]
fn the_cli_help_never_says_blog() {
    let kept = kept();
    let mut found = Vec::new();
    let mut queue: Vec<Vec<String>> = vec![Vec::new()];
    let mut seen = 0;
    while let Some(path) = queue.pop() {
        let help = help_of(&path);
        seen += 1;
        let label = format!("trovato {} --help", path.join(" "));
        found.extend(offences(&kept, label.trim(), &help));
        for sub in subcommands(&help) {
            let mut next = path.clone();
            next.push(sub);
            queue.push(next);
        }
    }
    assert!(seen > 20, "only {seen} help pages were read");
    fail_on("the CLI help", &found);
}

/// Part 2: The admin templates and the translation template.
#[test]
fn the_admin_screens_and_translations_never_say_blog() {
    let mut files = files_under("templates/admin", &[".html"]);
    files.push("translations/trovato.pot".to_string());
    fail_on("the admin templates and translations", &scan(&files));
}

/// Part 3: Kernel migrations after the rename: no permission, table or value
/// names a site a blog again.
#[test]
fn later_migrations_never_say_blog() {
    let later: Vec<String> = files_under("crates/kernel/migrations", &[".sql"])
        .into_iter()
        .filter(|f| {
            let name = f.rsplit('/').next().unwrap_or(f);
            let version = name.split('_').next().unwrap_or("");
            version > RENAME_MIGRATION
        })
        .collect();
    fail_on("the migrations after the rename", &scan(&later));
}

/// Part 4: Manifest keys: the capability fields the parser reads, and every key
/// of every in-tree plugin manifest.
#[test]
fn manifest_keys_never_say_blog() {
    let mut found = Vec::new();
    let parser = fs::read_to_string(root().join("crates/kernel/src/plugin/info_parser.rs"))
        .expect("read info_parser.rs");
    let start = parser
        .find("pub struct PluginCapabilities")
        .expect("PluginCapabilities");
    let body = &parser[start..];
    let body = &body[..body.find("\n}").expect("end of PluginCapabilities")];
    let field = Regex::new(r"^\s*pub ([a-z_0-9]+):").expect("field pattern");
    for line in body.lines() {
        if let Some(c) = field.captures(line)
            && c[1].contains("blog")
        {
            found.push(format!("PluginCapabilities.{}", &c[1]));
        }
    }
    let key = Regex::new(r"^\s*\[?\[?([A-Za-z0-9_.\-]+)\]?\]?\s*(=|$)").expect("key pattern");
    for rel in files_under("plugins", &[".info.toml"]) {
        let text = fs::read_to_string(root().join(&rel)).expect("read manifest");
        for (i, line) in text.lines().enumerate() {
            if let Some(c) = key.captures(line)
                && c[1].to_ascii_lowercase().contains("blog")
                && !c[1].starts_with("trovato_blog")
            {
                found.push(format!("{rel}:{}: {}", i + 1, line.trim()));
            }
        }
    }
    fail_on("the plugin manifest keys", &found);
}

/// A SQL function definition: its name, then its body between `$$`.
fn function_definition() -> Regex {
    Regex::new(r"(?is)CREATE\s+(?:OR\s+REPLACE\s+)?FUNCTION\s+([a-z0-9_.]+)\s*\(.*?\$\$(.*?)\$\$")
        .expect("function pattern")
}

/// Part 4, continued: the database functions the in-tree plugins install.
/// An applied plugin migration keeps its text, so a function it defined is
/// checked as the plugin's migrations leave it: its last definition, in the
/// manifest's order.
#[test]
fn the_functions_plugins_install_never_say_blog() {
    let kept = kept();
    let function = function_definition();
    let mut found = Vec::new();
    for rel in files_under("plugins", &[".info.toml"]) {
        if rel.starts_with("plugins/trovato_blog/") {
            continue;
        }
        let manifest: toml::Table = fs::read_to_string(root().join(&rel))
            .expect("read manifest")
            .parse()
            .expect("parse manifest");
        let Some(files) = manifest
            .get("migrations")
            .and_then(|m| m.get("files"))
            .and_then(|f| f.as_array())
        else {
            continue;
        };
        let dir = Path::new(&rel).parent().expect("the plugin's directory");
        let mut installed: std::collections::BTreeMap<String, (String, String)> =
            std::collections::BTreeMap::new();
        for file in files.iter().filter_map(|f| f.as_str()) {
            let path = dir.join(file);
            let sql = fs::read_to_string(root().join(&path)).expect("read plugin migration");
            for c in function.captures_iter(&sql) {
                installed.insert(
                    c[1].to_ascii_lowercase(),
                    (path.display().to_string(), c[2].to_string()),
                );
            }
        }
        for (name, (file, body)) in installed {
            for line in body.lines().filter(|l| says_blog(&kept, l)) {
                found.push(format!("{file}: {name}: {}", line.trim()));
            }
        }
    }
    fail_on("the functions the plugins install", &found);
}

/// The installed-function check reads a function's last definition.
#[test]
fn a_later_definition_replaces_a_function_that_said_blog() {
    let function = function_definition();
    let sql = "CREATE OR REPLACE FUNCTION f() RETURNS trigger AS $$\nDECLARE blog UUID;\n$$;\n\
               CREATE OR REPLACE FUNCTION f() RETURNS trigger AS $$\nDECLARE site UUID;\n$$;";
    let last = function.captures_iter(sql).last().expect("a definition");
    assert_eq!(&last[1], "f");
    assert!(!says_blog(&kept(), &last[2]));
    let first = function.captures_iter(sql).next().expect("a definition");
    assert!(says_blog(&kept(), &first[2]));
}

/// Part 5: The documentation.
#[test]
fn the_docs_never_call_a_site_a_blog() {
    let files = files_under("docs", &[".md", ".yml", ".yaml", ".txt", ".toml"]);
    let mut more = Vec::new();
    for f in [
        "README.md",
        "INSTALL.md",
        "UPGRADING.md",
        "ROADMAP.md",
        "KNOWN-ISSUES.md",
        "CONTRIBUTING.md",
        "AGENTS.md",
    ] {
        more.push(f.to_string());
    }
    let mut all = files;
    all.extend(more);
    // The upgrade notes waiting for UPGRADING.md. Their README is not one.
    all.extend(
        files_under("upgrading.d", &[".md"])
            .into_iter()
            .filter(|f| f != "upgrading.d/README.md"),
    );
    fail_on("the docs", &scan(&all));
}

/// Part 6: Sources and file names: the kernel, the SDK, the WIT contract, the
/// in-tree plugins (but the blog content type's own), templates, static
/// files, scripts and deploy.
#[test]
fn sources_and_file_names_never_say_blog() {
    let mut files = Vec::new();
    for dir in [
        "crates",
        "plugins",
        "templates",
        "static/css",
        "static/js",
        "scripts",
        "deploy",
        "docker",
        ".github",
        "assets",
        ".config",
    ] {
        files.extend(files_under(
            dir,
            &[
                ".rs", ".wit", ".toml", ".html", ".css", ".js", ".mjs", ".sh", ".py", ".yml",
                ".yaml", ".sql", ".txt", ".json", ".tf", ".pl",
            ],
        ));
    }
    files.retain(|f| {
        // Applied kernel migrations keep their names and text: sqlx checks
        // each file's checksum.
        let applied = f.starts_with("crates/kernel/migrations/")
            && f.rsplit('/')
                .next()
                .and_then(|n| n.split('_').next())
                .is_some_and(|v| v <= RENAME_MIGRATION);
        // An applied plugin migration is checksummed like a kernel one.
        let plugin_migration = f.starts_with("plugins/") && f.contains("/migrations/");
        !applied
            && !plugin_migration
            && f != THIS_FILE
            && !f.starts_with("plugins/trovato_blog/")
            && !f.starts_with("crates/kernel/tests/fixtures/")
    });
    let kept = kept();
    let mut found: Vec<String> = files
        .iter()
        .filter(|f| says_blog(&kept, f))
        .map(|f| format!("{f}: the file name"))
        .collect();
    // Integration tests and their support crates are checked by file name
    // only: they use the blog content type as their fixture throughout.
    files.retain(|f| {
        !f.starts_with("crates/kernel/tests/")
            && !f.starts_with("crates/kernel-test-common/")
            && !f.starts_with("crates/test-utils/")
    });
    found.extend(scan(&files));
    fail_on("the sources", &found);
}

/// Every [`KEPT_LINES`] entry still matches a line, and every [`KEPT_FILES`]
/// entry still names a file, so neither list outlives what it allows.
#[test]
fn every_kept_line_and_file_still_exists() {
    for (path, text, _) in KEPT_LINES {
        let body = fs::read_to_string(root().join(path))
            .unwrap_or_else(|e| panic!("KEPT_LINES names {path}: {e}"));
        assert!(
            body.lines().any(|l| l.contains(text)),
            "KEPT_LINES: no line of {path} holds {text:?} any more; remove the entry"
        );
    }
    for (path, _) in KEPT_FILES {
        assert!(
            root().join(path).exists(),
            "KEPT_FILES names {path}, which is gone; remove the entry"
        );
    }
}

#[test]
fn the_kept_patterns_keep_only_what_they_name() {
    let kept = kept();
    for kept_line in [
        "a blog post",
        "the trovato_blog plugin",
        "Trovato Blog",
        "https://trovato.blog/",
        "templates/gather/query--blog_listing.html",
        "type = 'blog'",
        "/blog/feed",
        "create blog content",
        "https://bearblog.dev/blog/",
        "https://example.com/admin/structure/types/blog",
    ] {
        assert!(!says_blog(&kept, kept_line), "{kept_line} should be kept");
    }
    for site_line in [
        "a blog's members",
        "trovato blog create",
        "/admin/network/blogs",
        "administer blog plugins",
        "blog_item_type",
        "BlogPolicy",
        "--blog",
        "the blog's owner",
        r#"{{ t(s="Blog") }}"#,
        r#"msgid "Blog""#,
        "https://example.com/admin/network/blogs",
        "see <https://mysite.example/admin/network/blogs/alpha>",
    ] {
        assert!(says_blog(&kept, site_line), "{site_line} should be refused");
    }
}
