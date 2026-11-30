//! No template runs inline script (BL-08).
//!
//! The site's Content-Security-Policy (`middleware::security_headers`) allows
//! script only from the site's own files, so an inline `<script>` block or an
//! `onclick=` attribute in a template is code the browser refuses to run: the
//! page renders and its buttons do nothing. Account recovery, session
//! revocation and passkey management shipped broken that way. These tests read
//! every template in the source tree and fail on either, so the next one fails
//! `cargo test` instead of a visitor.
//!
//! A `<script>` with a `src`, and a data block (`type="application/json"` or
//! `application/ld+json`, which a browser never executes), pass. Email
//! templates are not pages a browser runs and are not checked.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repository root")
}

/// Every `.html` template the site can render: the kernel's and each
/// plugin's, without the email templates.
fn templates() -> Vec<PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if path.file_name().is_some_and(|n| n == "email") {
                    continue;
                }
                walk(&path, out);
            } else if path.extension().is_some_and(|e| e == "html") {
                out.push(path);
            }
        }
    }
    let root = repo_root();
    let mut out = Vec::new();
    walk(&root.join("templates"), &mut out);
    if let Ok(plugins) = std::fs::read_dir(root.join("plugins")) {
        for plugin in plugins.flatten() {
            walk(&plugin.path().join("templates"), &mut out);
        }
    }
    out.sort();
    out
}

/// Template source with Tera comments (`{# … #}`) removed, so a comment that
/// talks about `<script>` is not taken for one.
fn without_comments(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    let mut rest = source;
    while let Some(start) = rest.find("{#") {
        out.push_str(&rest[..start]);
        match rest[start..].find("#}") {
            Some(end) => rest = &rest[start + end + 2..],
            None => return out,
        }
    }
    out.push_str(rest);
    out
}

/// The opening tags of `name` in `html`: the text from `<name` to its `>`.
fn opening_tags<'a>(html: &'a str, name: &str) -> Vec<&'a str> {
    let lower = html.to_ascii_lowercase();
    let needle = format!("<{name}");
    let mut tags = Vec::new();
    let mut from = 0;
    while let Some(at) = lower[from..].find(&needle) {
        let start = from + at;
        let after = start + needle.len();
        let boundary = lower[after..].chars().next();
        if matches!(boundary, Some(c) if c.is_whitespace() || c == '>') {
            let end = lower[start..]
                .find('>')
                .map_or(lower.len(), |e| start + e + 1);
            tags.push(&html[start..end]);
            from = end;
        } else {
            from = after;
        }
    }
    tags
}

/// Why a `<script …>` opening tag runs inline code, or `None` when it does not.
fn inline_script(tag: &str) -> Option<&'static str> {
    let lower = tag.to_ascii_lowercase();
    if lower.contains(" src=") || lower.contains("\nsrc=") {
        return None;
    }
    for data in ["application/json", "application/ld+json"] {
        if lower.contains(&format!("type=\"{data}\"")) || lower.contains(&format!("type='{data}'"))
        {
            return None;
        }
    }
    Some("a <script> without src")
}

/// The `on…=` event handler attributes in `html`'s tags.
fn event_handlers(html: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut rest = html;
    while let Some(open) = rest.find('<') {
        let tail = &rest[open + 1..];
        let Some(close) = tail.find('>') else { break };
        let tag = &tail[..close];
        if tag.starts_with(|c: char| c.is_ascii_alphabetic()) {
            let bytes = tag.as_bytes();
            for (i, _) in tag.match_indices("on") {
                let before = if i == 0 { b' ' } else { bytes[i - 1] };
                if !before.is_ascii_whitespace() {
                    continue;
                }
                let name: String = tag[i..]
                    .chars()
                    .take_while(|c| c.is_ascii_alphabetic())
                    .collect();
                if name.len() > 2 && tag[i + name.len()..].trim_start().starts_with('=') {
                    found.push(name.to_ascii_lowercase());
                }
            }
        }
        rest = &tail[close..];
    }
    found
}

#[test]
fn no_template_has_an_inline_script() {
    let mut problems = Vec::new();
    for path in templates() {
        let source = without_comments(&std::fs::read_to_string(&path).unwrap());
        for tag in opening_tags(&source, "script") {
            if let Some(why) = inline_script(tag) {
                problems.push(format!("{}: {why}: {tag}", path.display()));
            }
        }
    }
    assert!(
        problems.is_empty(),
        "the Content-Security-Policy blocks inline script; move it to a file under \
         static/js/ and load it with <script src>:\n{}",
        problems.join("\n")
    );
}

#[test]
fn no_template_has_an_inline_event_handler() {
    let mut problems = Vec::new();
    for path in templates() {
        let source = without_comments(&std::fs::read_to_string(&path).unwrap());
        for name in event_handlers(&source) {
            problems.push(format!("{}: {name}=", path.display()));
        }
    }
    assert!(
        problems.is_empty(),
        "the Content-Security-Policy blocks inline event handlers; use data-confirm, or a \
         listener in a script under static/js/:\n{}",
        problems.join("\n")
    );
}

#[test]
fn the_checks_catch_what_they_are_for() {
    assert!(inline_script("<script>").is_some());
    assert!(inline_script("<script type=\"module\">").is_some());
    assert!(inline_script("<script src=\"/static/js/x.js\" defer>").is_none());
    assert!(inline_script("<script id=\"c\" type=\"application/json\">").is_none());
    assert_eq!(
        event_handlers("<button type=\"button\" onclick=\"go()\">x</button>"),
        vec!["onclick".to_string()]
    );
    assert_eq!(
        event_handlers("<a href=\"/x\"\n   onClick = 'go()'>x</a>"),
        vec!["onclick".to_string()]
    );
    assert!(event_handlers("<p>Click on=this</p><input name=\"done\" data-on=\"x\">").is_empty());
    assert!(opening_tags("<scripts><script src=\"a\">", "script").len() == 1);
    assert_eq!(without_comments("a{# <script> #}b"), "ab");
}
