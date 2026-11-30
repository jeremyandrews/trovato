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

/// Every file under `root` (relative to the repository root) whose name ends
/// in one of `extensions`.
fn files_under(root: &str, extensions: &[&str]) -> Vec<(String, String)> {
    fn walk(dir: &Path, root_len: usize, extensions: &[&str], out: &mut Vec<(String, String)>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, root_len, extensions, out);
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if !extensions.iter().any(|ext| name.ends_with(ext)) {
                continue;
            }
            let relative = path.to_string_lossy()[root_len..]
                .trim_start_matches('/')
                .replace('\\', "/");
            let content = std::fs::read_to_string(&path)
                .unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
            out.push((relative, content));
        }
    }

    let full_root = repo_root().join(root);
    let root_len = repo_root().to_string_lossy().len();
    let mut out = Vec::new();
    if full_root.is_dir() {
        walk(&full_root, root_len, extensions, &mut out);
    }
    out
}

/// A `style=` attribute, or a `<style>` element with no `nonce="..."`.
fn blocked_style(content: &str) -> Vec<String> {
    let mut findings = Vec::new();
    if content.contains("style=\"") {
        findings.push("a style= attribute".to_string());
    }
    for (start, _) in content.match_indices("<style") {
        let tag_end = content[start..]
            .find('>')
            .map(|i| start + i)
            .unwrap_or(content.len());
        let tag = &content[start..tag_end];
        if !tag.contains("nonce=") {
            findings.push(format!("an un-nonced <style>: {tag}"));
        }
    }
    findings
}

#[test]
fn templates_and_scripts_carry_no_blocked_style() {
    let allowlist = allowlist();
    let mut failures = Vec::new();

    let mut candidates = files_under("templates", &[".html"]);
    candidates.extend(
        files_under("plugins", &[".html"])
            .into_iter()
            .filter(|(relative, _)| {
                // Only a plugin's own templates/ directory, matching
                // `plugins/*/templates/` (`relative` is rooted at the repository
                // root: `plugins/<name>/templates/...`).
                relative
                    .split('/')
                    .nth(2)
                    .is_some_and(|segment| segment == "templates")
            }),
    );
    candidates.extend(files_under("static/js", &[".js"]));

    for (relative, content) in candidates {
        if is_allowed(&relative, &allowlist) {
            continue;
        }
        for finding in blocked_style(&content) {
            failures.push(format!("{relative}: {finding}"));
        }
    }

    assert!(
        failures.is_empty(),
        "style-src carries no 'unsafe-inline' (BL-68); these were dropped \
         silently by a browser enforcing it:\n{}",
        failures.join("\n")
    );
}
