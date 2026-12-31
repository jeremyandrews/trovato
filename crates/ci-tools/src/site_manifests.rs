//! No change falls between `ci.yml` and `site-manifests.yml`.
//!
//! `ci.yml` skips a change whose only files are Markdown or under
//! `deploy/aws/sites/`, and `site-manifests.yml` checks that directory
//! instead. The two agree only through their trigger filters, so this check
//! holds the filters to it:
//!
//! * both of `ci.yml`'s filters (`push`, `pull_request`) start from every
//!   file, exclude exactly Markdown and [`SITES`], and after that include
//!   only Markdown files again, by name or as [`NOTES`]. An exclusion that
//!   is dropped, widened or added is a finding: whatever else `ci.yml` skips,
//!   nothing checks;
//! * `site-manifests.yml` runs on [`SITES`] for both events, narrowed by
//!   nothing, and calls the infrastructure checks and the provenance check
//!   without a condition.
//!
//! The reader takes the block style those files are written in and nothing
//! else. A filter it cannot read reads as missing, which is a finding, so
//! another style fails here rather than passing unread.

/// The directory `ci.yml` leaves to `site-manifests.yml`, as a filter pattern.
pub const SITES: &str = "deploy/aws/sites/**";

/// The other exclusion of `ci.yml`: Markdown.
const MARKDOWN: &str = "**/*.md";

/// The one pattern `ci.yml` may include again after its exclusions: the
/// upgrade notes, which tests read, one file each. `*` does not match a `/`.
const NOTES: &str = "upgrading.d/*.md";

/// The events both workflows run on.
const EVENTS: [&str; 2] = ["push", "pull_request"];

/// What `site-manifests.yml` must run, as whole lines.
const SITE_CHECKS: [&str; 2] = [
    "uses: ./.github/workflows/infrastructure.yml",
    "run: ./scripts/provenance-check.sh",
];

/// One trigger of a workflow: its keys, each with its inline value and its
/// list items.
type Event = Vec<(String, String, Vec<String>)>;

/// The spaces a line starts with, and the rest of it.
fn indented(line: &str) -> (usize, &str) {
    let rest = line.trim_start_matches(' ');
    (line.len() - rest.len(), rest.trim_end())
}

/// The lines of `text` that are neither blank nor a comment.
fn code_lines(text: &str) -> impl Iterator<Item = (usize, &str)> {
    text.lines()
        .map(indented)
        .filter(|(_, l)| !l.is_empty() && !l.starts_with('#'))
}

/// `name` under the workflow's `on:`, or `None` when it is not there.
fn event(text: &str, name: &str) -> Option<Event> {
    let mut lines = code_lines(text)
        .skip_while(|l| *l != (0, "on:"))
        .skip(1)
        .take_while(|(indent, _)| *indent > 0)
        .skip_while(|(indent, l)| !(*indent == 2 && l.strip_suffix(':') == Some(name)));
    lines.next()?;
    let mut keys: Event = Vec::new();
    for (indent, line) in lines.take_while(|(indent, _)| *indent > 2) {
        if let Some(item) = line.strip_prefix("- ") {
            if let Some((_, _, items)) = keys.last_mut() {
                items.push(item.trim().trim_matches(['\'', '"']).to_string());
            }
        } else if indent == 4
            && let Some((key, value)) = line.split_once(':')
        {
            keys.push((key.to_string(), value.trim().to_string(), Vec::new()));
        }
    }
    Some(keys)
}

/// The keys of `event` that narrow it by something other than the pull
/// request's or push's branch being `main` and its `paths`.
fn narrowing(event: &Event) -> Vec<&str> {
    event
        .iter()
        .filter(|(key, value, _)| !(key == "paths" || (key == "branches" && value == "[main]")))
        .map(|(key, _, _)| key.as_str())
        .collect()
}

/// The items of `event`'s `paths`, empty when it has none.
fn paths_of(event: &Event) -> &[String] {
    event
        .iter()
        .find(|(key, _, _)| key == "paths")
        .map_or(&[], |(_, _, items)| items.as_slice())
}

/// What is wrong with one of `ci.yml`'s filters.
fn ci_filter(name: &str, event: &Event) -> Vec<String> {
    let mut out = Vec::new();
    for key in narrowing(event) {
        out.push(format!(
            "ci.yml, {name}: `{key}` narrows the trigger beyond `branches: [main]` and `paths`"
        ));
    }
    let paths = paths_of(event);
    if paths.first().map(String::as_str) != Some("**") {
        out.push(format!("ci.yml, {name}: `paths` must start with '**'"));
        return out;
    }
    let excluded: Vec<&str> = paths.iter().filter_map(|p| p.strip_prefix('!')).collect();
    for wanted in [MARKDOWN, SITES] {
        if !excluded.contains(&wanted) {
            out.push(format!("ci.yml, {name}: the filter lost '!{wanted}'"));
        }
    }
    for other in excluded.iter().filter(|p| ![MARKDOWN, SITES].contains(p)) {
        out.push(format!(
            "ci.yml, {name}: '!{other}' excludes files no other workflow checks; only \
             '!{MARKDOWN}' and '!{SITES}' may be excluded"
        ));
    }
    // The last matching pattern wins, so an include has to follow the
    // exclusions, and a wide one there would undo them.
    let last_exclusion = paths.iter().rposition(|p| p.starts_with('!')).unwrap_or(0);
    for (i, p) in paths.iter().enumerate().skip(1) {
        if p.starts_with('!') {
            continue;
        }
        if i < last_exclusion {
            out.push(format!(
                "ci.yml, {name}: '{p}' must come after the exclusions, or they exclude it again"
            ));
        } else if p != NOTES && (p.contains('*') || !p.ends_with(".md")) {
            out.push(format!(
                "ci.yml, {name}: '{p}' after the exclusions is not a single Markdown file"
            ));
        }
    }
    out
}

/// What is wrong with one of `site-manifests.yml`'s filters.
fn site_filter(name: &str, event: &Event) -> Vec<String> {
    let mut out = Vec::new();
    for key in narrowing(event) {
        out.push(format!(
            "site-manifests.yml, {name}: `{key}` narrows the trigger, and ci.yml skips what it drops"
        ));
    }
    if paths_of(event) != [SITES] {
        out.push(format!(
            "site-manifests.yml, {name}: `paths` must be '{SITES}' alone, the directory ci.yml skips"
        ));
    }
    out
}

/// Every way the two workflows, given as their files' text, fail to meet.
pub fn findings(ci: &str, site: &str) -> Vec<String> {
    let mut out = Vec::new();
    for name in EVENTS {
        match event(ci, name) {
            Some(e) => out.extend(ci_filter(name, &e)),
            None => out.push(format!("ci.yml: no `{name}` trigger could be read")),
        }
    }
    for name in EVENTS {
        match event(site, name) {
            Some(e) => out.extend(site_filter(name, &e)),
            None => out.push(format!(
                "site-manifests.yml: no `{name}` trigger could be read"
            )),
        }
    }
    for wanted in SITE_CHECKS {
        if !code_lines(site).any(|(_, l)| l == wanted) {
            out.push(format!("site-manifests.yml no longer has `{wanted}`"));
        }
    }
    if code_lines(site).any(|(_, l)| l.trim_start_matches("- ").starts_with("if:")) {
        out.push("site-manifests.yml: an `if:` can skip a check ci.yml does not run".to_string());
    }
    out
}

#[cfg(test)]
#[allow(clippy::expect_used)] // a test fails by panicking
mod tests {
    use super::*;

    const CI: &str = "name: CI\n\non:\n  push:\n    branches: [main]\n    # Why.\n    paths:\n      - '**'\n      - '!**/*.md'\n      - '!deploy/aws/sites/**'\n      - 'AGENTS.md'\n  pull_request:\n    branches: [main]\n    paths:\n      - '**'\n      - '!**/*.md'\n      - '!deploy/aws/sites/**'\n      - 'AGENTS.md'\n  schedule:\n    - cron: '1 2 * * *'\n\njobs:\n";
    const SITE: &str = "on:\n  push:\n    branches: [main]\n    paths:\n      - 'deploy/aws/sites/**'\n  pull_request:\n    branches: [main]\n    paths:\n      - 'deploy/aws/sites/**'\n\njobs:\n  a:\n    uses: ./.github/workflows/infrastructure.yml\n  b:\n    steps:\n      - name: P\n        run: ./scripts/provenance-check.sh\n";

    /// `text` with the `nth` (from 0) occurrence of `from` replaced.
    fn swap(text: &str, nth: usize, from: &str, to: &str) -> String {
        let (at, _) = text.match_indices(from).nth(nth).expect("the occurrence");
        format!("{}{to}{}", &text[..at], &text[at + from.len()..])
    }

    #[test]
    fn filters_that_meet_pass() {
        assert_eq!(findings(CI, SITE), Vec::<String>::new());
    }

    #[test]
    fn each_ci_filter_is_held_to_the_two_exclusions() {
        let line = "      - '!deploy/aws/sites/**'\n";
        for (nth, name) in EVENTS.iter().enumerate() {
            for (to, says) in [
                ("", "lost '!deploy/aws/sites/**'"),
                ("      - '!deploy/aws/**'\n", "'!deploy/aws/**' excludes"),
                (
                    "      - '!deploy/aws/sites/**'\n      - '!deploy/hosted/**'\n",
                    "'!deploy/hosted/**' excludes",
                ),
                (
                    "      - '!deploy/aws/sites/**'\n      - '**'\n",
                    "'**' after the exclusions",
                ),
                (
                    "      - 'KNOWN-ISSUES.md'\n      - '!deploy/aws/sites/**'\n",
                    "'KNOWN-ISSUES.md' must come after",
                ),
            ] {
                let found = findings(&swap(CI, nth, line, to), SITE);
                assert!(
                    found
                        .iter()
                        .any(|f| f.starts_with(&format!("ci.yml, {name}:")) && f.contains(says)),
                    "{name}, {to:?}: {found:?}"
                );
            }
        }
    }

    #[test]
    fn the_upgrade_notes_are_the_one_pattern_included_again() {
        let line = "      - '!deploy/aws/sites/**'\n";
        let with = |pattern: &str| {
            let to = format!("{line}      - '{pattern}'\n");
            findings(&swap(CI, 1, line, &to), SITE)
        };
        assert_eq!(with("upgrading.d/*.md"), Vec::<String>::new());
        for wider in ["upgrading.d/**", "docs/*.md", "**/*.md"] {
            assert!(!with(wider).is_empty(), "{wider}");
        }
    }

    #[test]
    fn a_ci_trigger_narrowed_another_way_fails() {
        let ignoring = swap(CI, 0, "    paths:\n", "    paths-ignore:\n");
        assert!(!findings(&ignoring, SITE).is_empty());
        let flow = swap(CI, 0, "  push:\n", "  push: {}\n");
        assert_eq!(
            findings(&flow, SITE),
            ["ci.yml: no `push` trigger could be read"]
        );
    }

    #[test]
    fn a_site_workflow_that_stops_covering_the_directory_fails() {
        for nth in 0..2 {
            for (from, to) in [
                ("'deploy/aws/sites/**'", "'deploy/aws/sites/network/**'"),
                (
                    "'deploy/aws/sites/**'\n",
                    "'deploy/aws/sites/**'\n      - '!**/85-cron.yaml'\n",
                ),
                ("branches: [main]", "branches: [release]"),
                ("branches: [main]", "types: [opened]"),
            ] {
                let found = findings(CI, &swap(SITE, nth, from, to));
                assert_eq!(found.len(), 1, "{from} to {to}: {found:?}");
            }
        }
        for (from, to) in [
            ("  pull_request:\n", "  merge_group:\n"),
            ("infrastructure.yml", "lean.yml"),
            (
                "        run: ./scripts/provenance",
                "        # run: ./scripts/provenance",
            ),
            ("    uses: ", "    if: false\n    uses: "),
        ] {
            assert!(
                !findings(CI, &swap(SITE, 0, from, to)).is_empty(),
                "{from} to {to}"
            );
        }
    }
}
