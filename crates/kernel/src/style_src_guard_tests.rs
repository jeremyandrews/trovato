#![allow(clippy::unwrap_used, clippy::expect_used)]
//! BL-68: fails the build on a new `style=` attribute or un-nonced `<style>`
//! element in `templates/`, `plugins/*/templates/` or `static/js/` — the
//! three places `style-src` without `'unsafe-inline'` covers.
//!
//! A `style=` attribute built in markup (a Tera template, or a JS template
//! string assigned to `innerHTML`) is silently dropped by a browser enforcing
//! that policy; this is the test from BL-68's part of the CSP work, kept
//! running as a guard against a new one creeping back in. See
//! `docs/BACKLOG.md` BL-68 and `UPGRADING.md` "`style-src` no longer allows
//! `'unsafe-inline'`".
//!
//! `templates/email/` is excluded: mail is never served under the kernel's
//! CSP, and a mail client needs the style inline to render it at all. Any
//! other exception is named, one path prefix per line, in
//! `style_src_guard_allowlist.txt` beside this file.
//!
//! No database: reads the source tree directly.

use std::path::{Path, PathBuf};

use crate::style_src_scan::{NonceContext, blocked_style, without_tera_code};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repository root")
}

/// One path prefix per line from `style_src_guard_allowlist.txt`, relative to
/// the repository root; blank lines and `#` comments are ignored.
fn allowlist() -> Vec<String> {
    let raw = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("src/style_src_guard_allowlist.txt"),
    )
    .expect("style_src_guard_allowlist.txt");
    raw.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(str::to_string)
        .collect()
}

fn is_allowed(relative: &str, allowlist: &[String]) -> bool {
    allowlist.iter().any(|prefix| relative.starts_with(prefix))
}

/// What a scan covered and what it found.
#[derive(Default)]
struct Scan {
    failures: Vec<String>,
    files: usize,
}

/// Scans every file under `dir` whose name ends in one of `extensions`, one
/// file at a time (so memory is bounded by the largest file, not the tree).
/// A path on the allow list is skipped before it is read. A directory or
/// file that cannot be read is a failure naming its path: a silent skip
/// would let the guard pass over part of the tree it promises to cover.
fn scan_dir(dir: &Path, root: &Path, extensions: &[&str], allow: &[String], scan: &mut Scan) {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) => {
            scan.failures
                .push(format!("{}: cannot read directory: {e}", dir.display()));
            return;
        }
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) => {
                scan.failures
                    .push(format!("{}: cannot list an entry: {e}", dir.display()));
                continue;
            }
        };
        let path = entry.path();
        let relative = path
            .strip_prefix(root)
            .expect("under the repository root")
            .to_string_lossy()
            .replace('\\', "/");
        let is_dir = match entry.file_type() {
            Ok(t) => t.is_dir(),
            Err(e) => {
                scan.failures.push(format!("{relative}: cannot stat: {e}"));
                continue;
            }
        };
        if is_dir {
            if !is_allowed(&format!("{relative}/"), allow) {
                scan_dir(&path, root, extensions, allow, scan);
            }
            continue;
        }
        if !extensions.iter().any(|ext| relative.ends_with(ext)) || is_allowed(&relative, allow) {
            continue;
        }
        match std::fs::read_to_string(&path) {
            Ok(content) => {
                scan.files += 1;
                let source = if relative.ends_with(".html") {
                    without_tera_code(&content)
                } else {
                    content
                };
                for finding in blocked_style(&source, &NonceContext::StaticSource) {
                    scan.failures.push(format!("{relative}: {finding}"));
                }
            }
            Err(e) => scan.failures.push(format!("{relative}: cannot read: {e}")),
        }
    }
}

/// Scans a root that must exist.
fn scan_root(relative: &str, extensions: &[&str], allow: &[String], scan: &mut Scan) {
    let root = repo_root();
    let dir = root.join(relative);
    if !dir.is_dir() {
        scan.failures
            .push(format!("{relative}: required scan root is missing"));
        return;
    }
    scan_dir(&dir, &root, extensions, allow, scan);
}

#[test]
fn templates_and_scripts_carry_no_blocked_style() {
    let allow = allowlist();
    let mut scan = Scan::default();

    scan_root("templates", &[".html"], &allow, &mut scan);
    scan_root("static/js", &[".js"], &allow, &mut scan);

    // Only each plugin's own templates/ directory, `plugins/*/templates/`:
    // the rest of a plugin (an editor's installed dependencies, say) is
    // never walked.
    let plugins = repo_root().join("plugins");
    match std::fs::read_dir(&plugins) {
        Ok(entries) => {
            for entry in entries.flatten() {
                let templates = entry.path().join("templates");
                if templates.is_dir() {
                    scan_dir(&templates, &repo_root(), &[".html"], &allow, &mut scan);
                }
            }
        }
        Err(e) => scan
            .failures
            .push(format!("plugins: cannot read directory: {e}")),
    }

    assert!(
        scan.files > 100,
        "the guard scanned only {} files; the tree it promises to cover is missing",
        scan.files
    );
    assert!(
        scan.failures.is_empty(),
        "style-src carries no 'unsafe-inline' (BL-68); these were dropped \
         silently by a browser enforcing it:\n{}",
        scan.failures.join("\n")
    );
}

#[test]
fn an_unreadable_directory_is_a_failure_naming_its_path() {
    let root = std::env::temp_dir().join(format!("style_guard_{}", std::process::id()));
    let missing = root.join("nope");
    std::fs::create_dir_all(&root).unwrap();
    let mut scan = Scan::default();
    scan_dir(&missing, &root, &[".html"], &[], &mut scan);
    std::fs::remove_dir_all(&root).unwrap();
    assert_eq!(scan.failures.len(), 1, "{:?}", scan.failures);
    assert!(scan.failures[0].contains("nope"), "{:?}", scan.failures);
}

#[test]
fn an_allow_listed_directory_is_skipped_unread() {
    let root = std::env::temp_dir().join(format!("style_guard_allow_{}", std::process::id()));
    let mail = root.join("email");
    std::fs::create_dir_all(&mail).unwrap();
    std::fs::write(mail.join("a.html"), r#"<p style="color:red">"#).unwrap();
    std::fs::write(root.join("b.html"), r#"<p style='color:red'>"#).unwrap();
    let mut scan = Scan::default();
    scan_dir(&root, &root, &[".html"], &["email/".to_string()], &mut scan);
    std::fs::remove_dir_all(&root).unwrap();
    assert_eq!(scan.files, 1);
    assert_eq!(scan.failures.len(), 1, "{:?}", scan.failures);
    assert!(scan.failures[0].starts_with("b.html"));
}
