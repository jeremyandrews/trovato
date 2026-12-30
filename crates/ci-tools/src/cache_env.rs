//! The Flake gate's `Swatinem/rust-cache` step computes the key Build tests
//! saves (B575an). The Cluster job restored that cache too (B575az) until it
//! stopped compiling (B575by).
//!
//! rust-cache hashes every environment variable whose name starts with one of
//! [`PREFIXES`] into its key. The gate lacked ci.yml's `RUST_TOOLCHAIN`, so it
//! asked for a key nothing ever saved, and every build it ran was cold. Two
//! things are checked:
//!
//! * the variables with those prefixes that the rust-cache step of
//!   each of [`READERS`] sees, and the inputs that enter the key ([`KEY_INPUTS`]), are
//!   those of [`BUILD_TESTS`]'s. A step sees its workflow's `env`, its job's,
//!   what an earlier step's `run` text writes to `$GITHUB_ENV`, and its own;
//! * every `RUST_TOOLCHAIN` in a workflow is the `channel` of
//!   `rust-toolchain.toml`, the one source of the version, and these jobs set
//!   it and install their toolchain from it (the installed versions enter the
//!   key too).
//!
//! What it cannot see: a variable an action or a script called by a step
//! writes, and the runner image's own. The jobs run the same actions before
//! the cache step, on the same image.
//!
//! Values are compared as the workflow writes them, so an expression matches
//! only the same expression. No YAML crate is in the workspace, so this reads
//! the block style the workflows use, and an `echo "NAME=value" >>
//! "$GITHUB_ENV"` on a line of its own, and returns an error, never a pass, on
//! an environment written any other way.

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
/// The workflows and jobs that restore it.
pub const READERS: [(&str, &str); 1] = [(".github/workflows/flake-gate.yml", "flake-gate")];

/// The `if` of a step that never runs on the hosted runner the cache is for.
const SELF_HOSTED: &str = "runner.environment == 'self-hosted'";

/// The one way a step before the cache may write the job's environment.
#[allow(clippy::expect_used)] // Infallible: a constant pattern, compiled by the tests.
static EXPORT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"^echo "([A-Za-z_][A-Za-z0-9_]*)=([^"\\]*)" >> "?\$\{?GITHUB_ENV\}?"?$"#)
        .expect("the export pattern compiles")
});

/// The `toolchain` input both jobs give dtolnay/rust-toolchain.
const PINNED: &str = "${{ env.RUST_TOOLCHAIN }}";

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

/// The value of a one line scalar, without its quotes or trailing comment.
/// An escape, text after the closing quote, or a plain number YAML would
/// print differently is an error, so no two values are read as one.
fn scalar(text: &str) -> Result<&str, String> {
    let bad = || format!("a value this check cannot read: {text}");
    for quote in ['"', '\''] {
        if let Some(rest) = text.strip_prefix(quote) {
            let (value, after) = rest.split_once(quote).ok_or_else(bad)?;
            let ends = after.trim().is_empty() || after.trim_start_matches(' ').starts_with('#');
            // `'a''b'` and `"a"#b` go on after the quote.
            if !ends || after.starts_with('#') || (quote == '"' && value.contains('\\')) {
                return Err(bad());
            }
            return Ok(value);
        }
    }
    if text.starts_with('#') {
        return Ok("");
    }
    let value = text.split_once(" #").map_or(text, |(v, _)| v).trim_end();
    if value.parse::<f64>().is_ok_and(|n| n.to_string() != value) {
        return Err(bad());
    }
    Ok(value)
}

/// The variables of an `env` entry, if there is one.
fn env_of(entries: &[Entry<'_>], place: &str) -> Result<BTreeMap<String, String>, String> {
    let mut out = BTreeMap::new();
    let Some(env) = entry(entries, "env") else {
        return Ok(out);
    };
    if !scalar(env.inline)?.is_empty() {
        return Err(format!("{place}: `env` is not a block mapping"));
    }
    for e in mapping(&env.body).map_err(|m| format!("{place}: env: {m}"))? {
        let nested = e.body.iter().any(|l| !is_filler(l));
        if nested || e.key == "<<" || e.inline.starts_with(['|', '>', '{', '[', '&', '*']) {
            return Err(format!("{place}: env {} is not a one line value", e.key));
        }
        let value = scalar(e.inline).map_err(|m| format!("{place}: env {}: {m}", e.key))?;
        out.insert(e.key.to_string(), value.to_string());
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
    /// The `toolchain` input of the job's dtolnay/rust-toolchain step.
    pub toolchain: Option<String>,
}

/// The key parts of the one rust-cache step of `job` in the workflow `text`.
///
/// # Errors
///
/// When the job or its one rust-cache step is missing, or the environment is
/// written in a form this does not read.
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
    let mut toolchain = None;
    for step in items(&steps.body) {
        let step = mapping(&step)?;
        let value = |key: &str| entry(&step, key).map_or(Ok(""), |e| scalar(e.inline));
        let uses = value("uses")?;
        if uses.starts_with("dtolnay/rust-toolchain@")
            && found.is_none()
            && let Some(with) = entry(&step, "with")
            && let Some(e) = entry(&mapping(&with.body)?, "toolchain")
        {
            toolchain = Some(scalar(e.inline)?.to_string());
        }
        if uses.starts_with("Swatinem/rust-cache@") {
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
                        let value = format!("{} {}", scalar(e.inline)?, below.join(" "));
                        inputs.insert(e.key.to_string(), value.trim().to_string());
                    }
                }
            }
            found = Some(KeyParts {
                env: seen,
                inputs,
                toolchain: toolchain.clone(),
            });
        }
        if found.is_some() || entry(&step, "if").is_some_and(|e| e.inline == SELF_HOSTED) {
            continue;
        }
        let Some(run) = entry(&step, "run") else {
            continue;
        };
        let script = std::iter::once(run.inline).chain(run.body.iter().map(String::as_str));
        for line in script.filter(|l| !is_filler(l) && l.contains("GITHUB_ENV")) {
            let export = EXPORT.captures(line.trim()).ok_or_else(|| {
                format!("job {job} writes $GITHUB_ENV before its rust-cache step in a form this check cannot read: {}", line.trim())
            })?;
            env.insert(export[1].to_string(), export[2].to_string());
        }
    }
    found.ok_or_else(|| format!("job {job} has no rust-cache step"))
}

/// The differences between Build tests' parts and those of a job that restores
/// its cache, one line each.
pub fn differences(
    build: &KeyParts,
    (workflow, job): (&str, &str),
    reader: &KeyParts,
) -> Vec<String> {
    let mut out = Vec::new();
    for (what, b, r) in [
        ("variable", &build.env, &reader.env),
        ("input", &build.inputs, &reader.inputs),
    ] {
        let mut names: Vec<&String> = b.keys().chain(r.keys()).collect();
        names.sort();
        names.dedup();
        for name in names {
            let (b, r) = (b.get(name), r.get(name));
            if b != r {
                let show = |v: Option<&String>| {
                    v.map_or_else(|| "not set".to_string(), |v| format!("`{v}`"))
                };
                out.push(format!(
                    "{workflow}: the {what} {name} is {} for job {job}'s rust-cache step and {} for \
                     Build tests' ({}), so {job} cannot restore the cache Build tests saves",
                    show(r),
                    show(b),
                    BUILD_TESTS.0
                ));
            }
        }
    }
    out
}

/// A job that does not set `RUST_TOOLCHAIN`, or installs another toolchain.
fn pin_findings((name, job): (&str, &str), parts: &KeyParts) -> Vec<String> {
    let mut out = Vec::new();
    if !parts.env.contains_key("RUST_TOOLCHAIN") {
        out.push(format!("{name}: job {job} does not see RUST_TOOLCHAIN"));
    }
    if parts.toolchain.as_deref() != Some(PINNED) {
        out.push(format!(
            "{name}: job {job} installs the toolchain `{}`, not `{PINNED}`",
            parts.toolchain.as_deref().unwrap_or("")
        ));
    }
    out
}

/// Each `RUST_TOOLCHAIN:` of a workflow that is not `channel`.
fn toolchain_findings(name: &str, text: &str, channel: &str) -> Vec<String> {
    text.lines()
        .enumerate()
        .filter_map(|(i, line)| Some((i, line.trim().strip_prefix("RUST_TOOLCHAIN:")?.trim())))
        .filter(|(_, value)| scalar(value).as_deref() != Ok(channel))
        .map(|(i, value)| {
            format!(
                "{name}:{}: RUST_TOOLCHAIN is {value}, and rust-toolchain.toml's channel is `{channel}`",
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
    let build = parts(BUILD_TESTS)?;
    let mut out = pin_findings(BUILD_TESTS, &build);
    for reader in READERS {
        let found = parts(reader)?;
        out.extend(differences(&build, reader, &found));
        out.extend(pin_findings(reader, &found));
    }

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
      - uses: dtolnay/rust-toolchain@master
        with:
          toolchain: ${{ env.RUST_TOOLCHAIN }}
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
        let reader = ("w.yml", "job");
        assert!(differences(&build, reader, &build).is_empty());
        for (from, to, name) in [
            ("  RUST_TOOLCHAIN: \"1.97.0\"\n", "", "RUST_TOOLCHAIN"),
            ("RUST_LOG: warn", "RUST_LOG: info", "RUST_LOG"),
            ("  OTHER: x", "  CC: clang", "CC"),
            ("a-${{", "b-${{", "shared-key"),
        ] {
            let gate = WORKFLOW.replacen(from, to, 1);
            assert_ne!(gate, WORKFLOW);
            let found = differences(&build, reader, &parts(&gate));
            assert_eq!(found.len(), 1, "{found:?}");
            assert!(found[0].contains(name), "{found:?}");
        }
    }

    /// The workflow with a `run` step of these lines before the cache step.
    fn with_run(lines: &[&str]) -> String {
        let step = format!("      - run: |\n          {}\n", lines.join("\n          "));
        let cache = "      - uses: Swatinem";
        WORKFLOW.replacen(cache, &format!("{step}{cache}"), 1)
    }

    #[test]
    fn a_step_before_the_cache_that_writes_the_environment_counts() {
        let p = parts(&with_run(&[
            "# echo \"RUST_NOT=1\" >> \"$GITHUB_ENV\"",
            "RUST_LOG=local",
            "echo \"OTHER=1\" >> \"$GITHUB_ENV\"",
            "echo \"RUSTFLAGS=-C opt-level=1\" >> \"$GITHUB_ENV\"",
        ]));
        assert_eq!(p.env["RUST_LOG"], "warn");
        assert_eq!(p.env["RUSTFLAGS"], "-C opt-level=1");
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
    fn an_export_in_any_other_form_is_an_error() {
        for lines in [
            &["{", "  echo \"RUST_X=2\"", "} >> \"$GITHUB_ENV\""][..],
            &["cat vars >> \"$GITHUB_ENV\""],
            &["echo \"RUST_X=1\" >> \"$GITHUB_ENV\" && true"],
        ] {
            assert!(key_parts(&with_run(lines), "job").is_err(), "{lines:?}");
        }
    }

    #[test]
    fn a_scalar_is_read_whole_or_not_at_all() {
        for (text, value) in [
            ("warn # why", "warn"),
            ("\"1.97.0\" # why", "1.97.0"),
            ("'-C a'", "-C a"),
            ("-C a#b", "-C a#b"),
            ("0", "0"),
        ] {
            assert_eq!(scalar(text), Ok(value));
        }
        for text in [
            "'a''b'",
            "'a''c'",
            r#""a\"b""#,
            r#""a\n""#,
            "\"a",
            "\"a\" b",
            "1.10",
        ] {
            assert!(scalar(text).is_err(), "{text}");
        }
    }

    #[test]
    fn a_job_without_the_pin_or_installing_another_toolchain_is_a_finding() {
        let of = |text: &str| pin_findings(("w.yml", "job"), &parts(text));
        assert_eq!(of(WORKFLOW), Vec::<String>::new());
        for (from, to) in [
            ("  RUST_TOOLCHAIN: \"1.97.0\"\n", ""),
            ("${{ env.RUST_TOOLCHAIN }}", "1.96.0"),
            ("dtolnay/rust-toolchain@master", "actions/checkout@v5"),
        ] {
            let text = WORKFLOW.replacen(from, to, 1);
            assert_ne!(text, WORKFLOW);
            assert_eq!(of(&text).len(), 1, "{to}");
        }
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
