//! The Flake gate's `Swatinem/rust-cache` step computes the key Build tests
//! saves (B575an).
//!
//! rust-cache hashes every environment variable whose name starts with one of
//! [`PREFIXES`] into its key. The gate lacked ci.yml's `RUST_TOOLCHAIN`, so it
//! asked for a key nothing ever saved, and every build it ran was cold. Two
//! things are checked:
//!
//! * the variables with those prefixes that the rust-cache step of
//!   [`GATE`] sees, and the inputs that enter the key ([`KEY_INPUTS`]), are
//!   those of [`BUILD_TESTS`]'s. A step sees its workflow's `env`, its job's,
//!   what an earlier step's `run` text writes to `$GITHUB_ENV`, and its own;
//! * every `RUST_TOOLCHAIN` in a workflow is the `channel` of
//!   `rust-toolchain.toml`, the one source of the version.
//!
//! What it cannot see: a variable an action or a script called by a step
//! writes, and the runner image's own. Both jobs run the same actions before
//! the cache step, on the same image.
//!
//! Values are compared as the workflow writes them, so an expression matches
//! only the same expression. No YAML crate is in the workspace, so this reads
//! the block style the workflows use and returns an error, never a pass, on
//! an `env` written any other way.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;

/// The variable name prefixes rust-cache hashes (its `src/config.ts`).
pub const PREFIXES: [&str; 6] = ["CARGO", "CC", "CFLAGS", "CXX", "CMAKE", "RUST"];

/// rust-cache's inputs that enter the key.
pub const KEY_INPUTS: [&str; 7] = [
    "prefix-key",
    "shared-key",
    "key",
    "add-job-id-key",
    "add-rust-environment-hash-key",
    "env-vars",
    "workspaces",
];

/// The workflow and job that save the cache.
pub const BUILD_TESTS: (&str, &str) = (".github/workflows/ci.yml", "build-tests");
/// The workflow and job that restore it.
pub const GATE: (&str, &str) = (".github/workflows/flake-gate.yml", "flake-gate");

/// The `if` of a step that never runs on the hosted runner the cache is for.
const SELF_HOSTED: &str = "runner.environment == 'self-hosted'";

/// A `NAME=value` of a name rust-cache hashes, in a `run` script.
#[allow(clippy::expect_used)] // Infallible: a constant pattern, compiled by the tests.
static ASSIGNMENT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r#"(?:^|[\s"'])((?:{})[A-Za-z0-9_]*)=([^\s"']*)"#,
        PREFIXES.join("|")
    ))
    .expect("the assignment pattern compiles")
});

/// One entry of a block mapping: its value on the key's line, and the lines
/// below it that belong to it.
struct Entry<'a> {
    key: &'a str,
    inline: &'a str,
    body: Vec<String>,
}

fn indent(line: &str) -> usize {
    line.len() - line.trim_start_matches(' ').len()
}

/// Whether the line is blank or only a comment.
fn is_filler(line: &str) -> bool {
    let t = line.trim_start();
    t.is_empty() || t.starts_with('#')
}

/// The entries of the block mapping `lines` hold.
fn mapping(lines: &[String]) -> Result<Vec<Entry<'_>>, String> {
    let mut out: Vec<Entry<'_>> = Vec::new();
    let Some(first) = lines.iter().find(|l| !is_filler(l)) else {
        return Ok(out);
    };
    let level = indent(first);
    for line in lines {
        let at = indent(line);
        // A list may sit at its key's own indentation.
        if is_filler(line) || at > level || (at == level && line[at..].starts_with("- ")) {
            if let Some(last) = out.last_mut() {
                last.body.push(line.clone());
            }
            continue;
        }
        let text = &line[at..];
        let (key, value) = text
            .split_once(": ")
            .or_else(|| text.trim_end().strip_suffix(':').map(|k| (k, "")))
            .filter(|_| at == level)
            .ok_or_else(|| format!("not a block mapping entry: {}", line.trim()))?;
        out.push(Entry {
            key: key.trim().trim_matches(['"', '\'']),
            inline: value.trim(),
            body: Vec::new(),
        });
    }
    Ok(out)
}

/// The items of the block list `lines` hold, each as the lines of its mapping.
fn items(lines: &[String]) -> Vec<Vec<String>> {
    let mut out: Vec<Vec<String>> = Vec::new();
    let Some(level) = lines.iter().find(|l| !is_filler(l)).map(|l| indent(l)) else {
        return out;
    };
    for line in lines {
        if indent(line) == level && line[level..].starts_with("- ") {
            out.push(vec![line.replacen('-', " ", 1)]);
        } else if let Some(last) = out.last_mut() {
            last.push(line.clone());
        }
    }
    out
}

fn entry<'a, 'b>(entries: &'b [Entry<'a>], key: &str) -> Option<&'b Entry<'a>> {
    entries.iter().find(|e| e.key == key)
}

/// A plain or quoted scalar without its quotes or trailing comment.
fn scalar(text: &str) -> &str {
    for quote in ['"', '\''] {
        if let Some((value, _)) = text.strip_prefix(quote).and_then(|r| r.split_once(quote)) {
            return value;
        }
    }
    if text.starts_with('#') {
        return "";
    }
    text.split_once(" #").map_or(text, |(v, _)| v).trim_end()
}

/// The variables of an `env` entry, if there is one.
fn env_of(entries: &[Entry<'_>], place: &str) -> Result<BTreeMap<String, String>, String> {
    let mut out = BTreeMap::new();
    let Some(env) = entry(entries, "env") else {
        return Ok(out);
    };
    if !scalar(env.inline).is_empty() {
        return Err(format!("{place}: `env` is not a block mapping"));
    }
    for e in mapping(&env.body).map_err(|m| format!("{place}: env: {m}"))? {
        let nested = e.body.iter().any(|l| !is_filler(l));
        if nested || e.key == "<<" || e.inline.starts_with(['|', '>', '{', '[', '&', '*']) {
            return Err(format!("{place}: env {} is not a one line value", e.key));
        }
        out.insert(e.key.to_string(), scalar(e.inline).to_string());
    }
    Ok(out)
}

/// What enters rust-cache's key in one job.
#[derive(Debug, PartialEq, Eq)]
pub struct KeyParts {
    /// The variables with a prefix of [`PREFIXES`], except empty ones, which
    /// rust-cache skips.
    pub env: BTreeMap<String, String>,
    /// The inputs of [`KEY_INPUTS`] the step sets.
    pub inputs: BTreeMap<String, String>,
}

/// The key parts of the one rust-cache step of `job` in the workflow `text`.
///
/// # Errors
///
/// When the job or its one rust-cache step is missing, or an `env` is not
/// written in block style.
pub fn key_parts(text: &str, job: &str) -> Result<KeyParts, String> {
    let lines: Vec<String> = text.lines().map(str::to_string).collect();
    let workflow = mapping(&lines)?;
    let jobs = entry(&workflow, "jobs").ok_or("no `jobs`")?;
    let jobs = mapping(&jobs.body)?;
    let entries = entry(&jobs, job).ok_or_else(|| format!("no job {job}"))?;
    let entries = mapping(&entries.body)?;
    let steps = entry(&entries, "steps").ok_or_else(|| format!("job {job} has no steps"))?;

    let mut env = env_of(&workflow, "the workflow")?;
    env.extend(env_of(&entries, job)?);
    let mut found = None;
    for step in items(&steps.body) {
        let step = mapping(&step)?;
        let value = |key: &str| entry(&step, key).map_or("", |e| scalar(e.inline));
        if value("uses").starts_with("Swatinem/rust-cache@") {
            if found.is_some() {
                return Err(format!("job {job} has more than one rust-cache step"));
            }
            let mut seen = env.clone();
            seen.extend(env_of(&step, "the rust-cache step")?);
            seen.retain(|k, v| !v.is_empty() && PREFIXES.iter().any(|p| k.starts_with(p)));
            let mut inputs = BTreeMap::new();
            if let Some(with) = entry(&step, "with") {
                for e in mapping(&with.body)? {
                    if KEY_INPUTS.contains(&e.key) {
                        let below = e.body.iter().filter(|l| !is_filler(l));
                        let below: Vec<&str> = below.map(|l| l.trim()).collect();
                        let value = format!("{} {}", scalar(e.inline), below.join(" "));
                        inputs.insert(e.key.to_string(), value.trim().to_string());
                    }
                }
            }
            found = Some(KeyParts { env: seen, inputs });
        }
        if found.is_some() || value("if") == SELF_HOSTED {
            continue;
        }
        let Some(run) = entry(&step, "run") else {
            continue;
        };
        let script: Vec<&str> = std::iter::once(run.inline)
            .chain(run.body.iter().map(String::as_str))
            .filter(|l| !is_filler(l))
            .collect();
        if script.iter().any(|l| l.contains("GITHUB_ENV")) {
            for found in script.iter().flat_map(|l| ASSIGNMENT.captures_iter(l)) {
                env.insert(found[1].to_string(), found[2].to_string());
            }
        }
    }
    found.ok_or_else(|| format!("job {job} has no rust-cache step"))
}

/// The differences between Build tests' parts and the gate's, one line each.
pub fn differences(build: &KeyParts, gate: &KeyParts) -> Vec<String> {
    let mut out = Vec::new();
    for (what, b, g) in [
        ("variable", &build.env, &gate.env),
        ("input", &build.inputs, &gate.inputs),
    ] {
        let mut names: Vec<&String> = b.keys().chain(g.keys()).collect();
        names.sort();
        names.dedup();
        for name in names {
            let (b, g) = (b.get(name), g.get(name));
            if b != g {
                let show = |v: Option<&String>| {
                    v.map_or_else(|| "not set".to_string(), |v| format!("`{v}`"))
                };
                out.push(format!(
                    "{}: the {what} {name} is {} for the Flake gate's rust-cache step and {} for \
                     Build tests' ({}), so the gate cannot restore the cache Build tests saves",
                    GATE.0,
                    show(g),
                    show(b),
                    BUILD_TESTS.0
                ));
            }
        }
    }
    out
}

/// Each `RUST_TOOLCHAIN:` of a workflow that is not `channel`.
fn toolchain_findings(name: &str, text: &str, channel: &str) -> Vec<String> {
    text.lines()
        .enumerate()
        .filter_map(|(i, line)| Some((i, line.trim().strip_prefix("RUST_TOOLCHAIN:")?)))
        .map(|(i, value)| (i, scalar(value.trim())))
        .filter(|(_, value)| *value != channel)
        .map(|(i, value)| {
            format!(
                "{name}:{}: RUST_TOOLCHAIN is `{value}`, and rust-toolchain.toml's channel is `{channel}`",
                i + 1
            )
        })
        .collect()
}

/// Checks the repository at `root`. Returns the findings.
///
/// # Errors
///
/// When a file cannot be read, or is not written as the check expects.
pub fn check(root: &Path) -> Result<Vec<String>, String> {
    let read = |name: &str| {
        std::fs::read_to_string(root.join(name)).map_err(|e| format!("cannot read {name}: {e}"))
    };
    let parts = |(name, job): (&str, &str)| {
        read(name).and_then(|t| key_parts(&t, job).map_err(|e| format!("{name}: {e}")))
    };
    let mut out = differences(&parts(BUILD_TESTS)?, &parts(GATE)?);

    let toolchain: toml::Table = read("rust-toolchain.toml")?
        .parse()
        .map_err(|e| format!("rust-toolchain.toml: {e}"))?;
    let channel = toolchain
        .get("toolchain")
        .and_then(|t| t.get("channel"))
        .and_then(toml::Value::as_str)
        .ok_or("rust-toolchain.toml has no toolchain.channel")?;
    let workflows = root.join(".github/workflows");
    for path in crate::paths::glob_name(&workflows, |n| n.ends_with(".yml") || n.ends_with(".yaml"))
    {
        let name = path.strip_prefix(root).unwrap_or(&path);
        let name = crate::paths::display(name);
        out.extend(toolchain_findings(&name, &read(&name)?, channel));
    }
    Ok(out)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    const WORKFLOW: &str = r#"
on: push
env:
  # A comment.
  CARGO_TERM_COLOR: always
  RUST_TOOLCHAIN: "1.97.0"
  OTHER: x
jobs:
  other:
    steps:
      - run: true
  job:
    runs-on: ubuntu-latest
    env:
      RUST_LOG: warn # why
      CARGO_TERM_COLOR: never
      RUST_EMPTY: ""
    steps:
      - name: Self hosted
        if: runner.environment == 'self-hosted'
        run: echo "CARGO_TARGET_DIR=x" >> "$GITHUB_ENV"
      - uses: Swatinem/rust-cache@v2
        if: always()
        with:
          save-if: false
          shared-key: a-${{ steps.profile.outputs.hash }}-test

      # About the next step.
      - run: echo "RUST_LATER=1" >> "$GITHUB_ENV"
"#;

    fn parts(text: &str) -> KeyParts {
        key_parts(text, "job").unwrap()
    }

    #[test]
    fn a_step_sees_the_workflow_and_job_environment() {
        let p = parts(WORKFLOW);
        let env: Vec<(&str, &str)> = p.env.iter().map(|(k, v)| (&k[..], &v[..])).collect();
        assert_eq!(
            env,
            [
                ("CARGO_TERM_COLOR", "never"),
                ("RUST_LOG", "warn"),
                ("RUST_TOOLCHAIN", "1.97.0"),
            ]
        );
        assert_eq!(p.inputs.len(), 1);
        assert_eq!(
            p.inputs["shared-key"],
            "a-${{ steps.profile.outputs.hash }}-test"
        );
    }

    #[test]
    fn a_missing_changed_or_added_variable_is_a_difference() {
        let build = parts(WORKFLOW);
        assert!(differences(&build, &build).is_empty());
        for (from, to, name) in [
            ("  RUST_TOOLCHAIN: \"1.97.0\"\n", "", "RUST_TOOLCHAIN"),
            ("RUST_LOG: warn", "RUST_LOG: info", "RUST_LOG"),
            ("  OTHER: x", "  CC: clang", "CC"),
            ("a-${{", "b-${{", "shared-key"),
        ] {
            let gate = WORKFLOW.replacen(from, to, 1);
            assert_ne!(gate, WORKFLOW);
            let found = differences(&build, &parts(&gate));
            assert_eq!(found.len(), 1, "{found:?}");
            assert!(found[0].contains(name), "{found:?}");
        }
    }

    #[test]
    fn a_step_before_the_cache_that_writes_the_environment_counts() {
        let step = "      - run: |\n          # RUST_NOT=1\n          {\n            echo \"RUST_X=2\"\n          } >> \"$GITHUB_ENV\"\n      - uses: Swatinem";
        let text = WORKFLOW.replacen("      - uses: Swatinem", step, 1);
        let p = parts(&text);
        assert_eq!(p.env["RUST_X"], "2");
        assert!(!p.env.contains_key("RUST_NOT"));
        assert!(!p.env.contains_key("RUST_LATER"));
        // The cache step's own environment, too.
        let text = WORKFLOW.replacen(
            "        if: always()",
            "        env:\n          RUST_Y: 3",
            1,
        );
        assert_eq!(parts(&text).env["RUST_Y"], "3");
    }

    #[test]
    fn what_cannot_be_read_is_an_error_and_not_a_pass() {
        for (from, to) in [
            (
                "      RUST_LOG: warn # why",
                "      RUST_LOG: >-\n        warn",
            ),
            ("      RUST_LOG: warn # why", "      <<: *base"),
            ("    env:\n", "    env: { RUST_LOG: warn }\n    x:\n"),
            ("Swatinem/rust-cache", "actions/cache"),
            ("  job:", "  renamed:"),
        ] {
            let text = WORKFLOW.replacen(from, to, 1);
            assert_ne!(text, WORKFLOW);
            assert!(key_parts(&text, "job").is_err(), "{to}");
        }
    }

    #[test]
    fn a_toolchain_that_is_not_the_pinned_one_is_a_finding() {
        assert!(toolchain_findings("w.yml", WORKFLOW, "1.97.0").is_empty());
        let found = toolchain_findings("w.yml", WORKFLOW, "1.98.0");
        assert_eq!(found.len(), 1);
        assert!(found[0].starts_with("w.yml:6: "), "{found:?}");
    }

    #[test]
    fn the_repository_passes() {
        assert_eq!(
            check(&crate::paths::repo_root()).unwrap(),
            Vec::<String>::new()
        );
    }
}
