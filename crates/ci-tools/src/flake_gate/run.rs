//! The run: test binaries found or built, each selected test run in two
//! lanes [`RUNS`] times (the rules are in the [module docs](super)).

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::LazyLock;
use std::time::Instant;

use regex::Regex;

use super::lex::read_text;
use super::plan::{Planner, plan_daily, plan_runs};
use super::select::{Pick, workspace_packages};
use super::{Fail, NEIGHBOUR_MAX_WEIGHT, RUNS};
use crate::pystr::{re, shlex_join, shlex_quote, splitlines};

static PKG_IN_ID: LazyLock<Regex> = LazyLock::new(|| re(r"#([A-Za-z0-9_\-]+)@"));
static FAILED_TEST: LazyLock<Regex> = LazyLock::new(|| re(r"(?m)^test (\S+) \.\.\. FAILED"));
static RESULT_LINE: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?m)^test result: \w+\. (\d+) passed; (\d+) failed; (\d+) ignored"));

/// A test binary: what runs, where, and the bundle's `<target>::` prefix
/// (else empty).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Binary {
    /// The executable.
    pub exe: String,
    /// The directory it runs in.
    pub cwd: String,
    /// The bundle's `<target>::`, else `""`.
    pub prefix: String,
}

/// The built test binaries: `(package, kind, target) -> executables`, kind
/// `test` for an integration target and `unit` (target `""`) for a
/// package's lib and bin unit test binaries.
pub type Built = BTreeMap<(String, String, String), Vec<String>>;

/// What builds the test binaries: [`cargo_build`], or a test's stand in.
pub type Builder<'a> = dyn FnMut(
        &Path,
        &BTreeSet<(String, String)>,
        &BTreeSet<String>,
        &mut dyn Write,
    ) -> Result<Built, Fail>
    + 'a;

/// The binaries a prebuilt manifest names, by what the gate looks them up by.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Prebuilt {
    /// `module <target> <exe>`: a kernel target and the bundle that holds it.
    pub modules: BTreeMap<String, Binary>,
    /// `test <pkg> <target> <exe> <dir>`: a target outside the bundle.
    pub tests: BTreeMap<(String, String), Binary>,
    /// `unit <pkg> <exe>`: one of a package's lib and bin unit test binaries,
    /// a line each.
    pub units: BTreeMap<String, Vec<String>>,
}

/// Reads a prebuilt manifest: the `module <target> <exe>` and `test <pkg>
/// <target> <exe> <dir>` lines Build tests writes (scripts/ci-test-shard.sh,
/// PREBUILD), and the `unit <pkg> <exe>` lines of the unit test binaries the
/// jobs that build them write ([`manifest_lines`]). Other lines (`bundle`,
/// `bin`) are the shards'.
pub fn load_manifest(root: &Path, path: &str) -> Result<Prebuilt, Fail> {
    let text = read_text(Path::new(path)).map_err(|e| Fail::msg(format!("{path}: {e}")))?;
    let kernel_dir = root
        .join("crates")
        .join("kernel")
        .to_string_lossy()
        .into_owned();
    let mut p = Prebuilt::default();
    for line in splitlines(&text) {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() == 3 && f[0] == "module" {
            p.modules.insert(
                f[1].to_string(),
                Binary {
                    exe: f[2].into(),
                    cwd: kernel_dir.clone(),
                    prefix: format!("{}::", f[1]),
                },
            );
        } else if f.len() == 5 && f[0] == "test" {
            p.tests.insert(
                (f[1].to_string(), f[2].to_string()),
                Binary {
                    exe: f[3].into(),
                    cwd: f[4].into(),
                    prefix: String::new(),
                },
            );
        } else if f.len() == 3 && f[0] == "unit" {
            let exes = p.units.entry(f[1].to_string()).or_default();
            if !exes.iter().any(|e| e == f[2]) {
                exes.push(f[2].into());
            }
        }
    }
    Ok(p)
}

/// The manifest lines for what a `cargo test --no-run` built: `test <pkg>
/// <target> <exe> <dir>` for an integration target, `unit <pkg> <exe>` for a
/// lib or bin unit test binary, `<dir>` the package's directory. What the
/// jobs that build the unit tests, `cluster_test` and the Pagefind harness
/// hand the gate (`flake-gate --manifest-from`).
pub fn manifest_lines(root: &Path, built: &Built) -> Result<Vec<String>, Fail> {
    let pkg_dir = package_dirs(root)?;
    let mut lines = Vec::new();
    for ((pkg, kind, target), exes) in built {
        for exe in exes {
            if kind == "test" {
                let dir = pkg_dir.get(pkg).ok_or_else(|| {
                    Fail::msg(format!(
                        "{pkg}: not a package of this repository's workspaces"
                    ))
                })?;
                lines.push(format!("test {pkg} {target} {exe} {dir}"));
            } else {
                lines.push(format!("unit {pkg} {exe}"));
            }
        }
    }
    Ok(lines)
}

/// Every package of the workspaces, by name: its directory, absolute.
fn package_dirs(root: &Path) -> Result<BTreeMap<String, String>, Fail> {
    Ok(workspace_packages(root)?
        .into_iter()
        .map(|p| {
            let dir = if p.dir == "." {
                root.to_path_buf()
            } else {
                root.join(&p.dir)
            };
            (p.name, dir.to_string_lossy().into_owned())
        })
        .collect())
}

/// Builds the test binaries with `cargo test --no-run`, one invocation per
/// workspace.
pub fn cargo_build(
    root: &Path,
    its: &BTreeSet<(String, String)>,
    units: &BTreeSet<String>,
    out: &mut dyn Write,
) -> Result<Built, Fail> {
    let ws_of: BTreeMap<String, String> = workspace_packages(root)?
        .into_iter()
        .map(|p| (p.name, p.workspace))
        .collect();
    let ws = |p: &str| ws_of.get(p).cloned().unwrap_or_default();
    let all: BTreeSet<String> = its
        .iter()
        .map(|(p, _)| ws(p))
        .chain(units.iter().map(|p| ws(p)))
        .collect();
    let mut built = Built::new();
    for w in all {
        let its_w: BTreeSet<(String, String)> =
            its.iter().filter(|(p, _)| ws(p) == w).cloned().collect();
        let units_w: BTreeSet<String> = units.iter().filter(|p| ws(p) == w).cloned().collect();
        built.extend(cargo_build_one(root, &w, &its_w, &units_w, out)?);
    }
    Ok(built)
}

fn cargo_build_one(
    root: &Path,
    ws: &str,
    its: &BTreeSet<(String, String)>,
    units: &BTreeSet<String>,
    out: &mut dyn Write,
) -> Result<Built, Fail> {
    if its.is_empty() && units.is_empty() {
        return Ok(Built::new());
    }
    let mut args: Vec<String> = [
        "cargo",
        "test",
        "--no-run",
        "--message-format=json-render-diagnostics",
    ]
    .map(String::from)
    .to_vec();
    if !ws.is_empty() {
        args.extend(["--manifest-path".into(), format!("{ws}/Cargo.toml")]);
    }
    let pkgs: BTreeSet<&String> = its.iter().map(|(p, _)| p).chain(units.iter()).collect();
    for p in pkgs {
        args.extend(["-p".into(), p.clone()]);
    }
    for (_, t) in its {
        args.extend(["--test".into(), t.clone()]);
    }
    if !units.is_empty() {
        args.extend(["--lib".into(), "--bins".into()]);
    }
    writeln!(out, "building: {}", shlex_join(&args))?;
    out.flush()?;
    let proc = Command::new(&args[0])
        .args(&args[1..])
        .current_dir(root)
        .stdout(Stdio::piped())
        // Progress and compiler errors reach the terminal, as they did.
        .stderr(Stdio::inherit())
        .output()
        .map_err(|e| Fail::msg(format!("cannot run cargo: {e}")))?;
    let built = cargo_artifacts(&String::from_utf8_lossy(&proc.stdout))?;
    if !proc.status.success() {
        return Err(Fail::msg("flake gate: the build failed (above)".into()));
    }
    Ok(built)
}

/// The test executables in the JSON messages of `cargo test --no-run
/// --message-format=json...`, keyed as [`Built`] is: an integration target
/// by its name, every other test binary (lib, bin) as the package's `unit`.
pub fn cargo_artifacts(text: &str) -> Result<Built, Fail> {
    let mut built = Built::new();
    for line in splitlines(text) {
        let Ok(msg) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let exe = msg.get("executable").and_then(|e| e.as_str()).unwrap_or("");
        if msg.get("reason").and_then(|r| r.as_str()) != Some("compiler-artifact") || exe.is_empty()
        {
            continue;
        }
        if !msg
            .pointer("/profile/test")
            .and_then(|t| t.as_bool())
            .unwrap_or(false)
        {
            continue;
        }
        let pkg_id = msg.get("package_id").and_then(|p| p.as_str()).unwrap_or("");
        let pkg = match PKG_IN_ID.captures(pkg_id).and_then(|m| m.get(1)) {
            Some(g) => g.as_str().to_string(),
            None => {
                let manifest = msg
                    .get("manifest_path")
                    .and_then(|m| m.as_str())
                    .unwrap_or("");
                let t: toml::Table = std::fs::read_to_string(manifest)
                    .ok()
                    .and_then(|s| s.parse().ok())
                    .ok_or_else(|| Fail::msg(format!("{manifest}: no package name")))?;
                t.get("package")
                    .and_then(|p| p.get("name"))
                    .and_then(|n| n.as_str())
                    .ok_or_else(|| Fail::msg(format!("{manifest}: no package name")))?
                    .to_string()
            }
        };
        let kinds: Vec<&str> = msg
            .pointer("/target/kind")
            .and_then(|k| k.as_array())
            .map(|a| a.iter().filter_map(|k| k.as_str()).collect())
            .unwrap_or_default();
        let key = if kinds.contains(&"test") {
            let name = msg
                .pointer("/target/name")
                .and_then(|n| n.as_str())
                .unwrap_or("");
            (pkg, "test".to_string(), name.to_string())
        } else {
            (pkg, "unit".to_string(), String::new())
        };
        built.entry(key).or_default().push(exe.to_string());
    }
    Ok(built)
}

/// `(name without the bundle prefix, ignored)` for every test `b` holds (its
/// target's share of a bundle).
pub fn list_tests(b: &Binary) -> Result<Vec<(String, bool)>, Fail> {
    let list = |ignored: bool| -> Result<String, Fail> {
        let mut cmd = test_command(&b.exe);
        cmd.args(["--list", "--format", "terse"]);
        if ignored {
            cmd.arg("--ignored");
        }
        let o = cmd
            .current_dir(&b.cwd)
            .env("RUSTC_BOOTSTRAP", "1")
            .output()
            .map_err(|e| Fail::msg(format!("cannot run {}: {e}", b.exe)))?;
        if !o.status.success() {
            return Err(Fail::msg(format!(
                "{} --list failed ({}): {}",
                b.exe,
                o.status,
                String::from_utf8_lossy(&o.stderr).trim()
            )));
        }
        Ok(super::lex::universal_newlines(&String::from_utf8_lossy(
            &o.stdout,
        )))
    };
    let every = list(false)?;
    let ign = list(true)?;
    let ignored: BTreeSet<&str> = splitlines(&ign)
        .into_iter()
        .filter_map(|l| l.strip_suffix(": test"))
        .collect();
    let mut out = Vec::new();
    for ln in splitlines(&every) {
        let Some(name) = ln.strip_suffix(": test") else {
            continue;
        };
        if b.prefix.is_empty() {
            out.push((name.to_string(), ignored.contains(name)));
        } else if let Some(short) = name.strip_prefix(&b.prefix) {
            out.push((short.to_string(), ignored.contains(name)));
        }
    }
    Ok(out)
}

/// What one lane runs as one process: a binary and the test names.
#[derive(Clone, Debug)]
pub struct Unit {
    /// `<package> <target>` or `<package> unit tests (<exe>)`.
    pub label: String,
    /// The binary.
    pub binary: Binary,
    /// The full names (without bundle prefix) the change selected.
    pub selected: Vec<String>,
    /// The target's other tests, run beside them.
    pub neighbours: Vec<String>,
    /// The selected tests the change adds or changes itself (named by a
    /// changed line in the test), as against those selected only through a
    /// changed helper or fixture: these come first in a budgeted plan.
    pub direct: BTreeSet<String>,
    /// The target's seconds in .config/ci-test-weights.txt (both CI passes),
    /// `None` when it has none (a unit test binary, a new target).
    pub weight: Option<f64>,
    /// How many tests the binary lists for this target (not `#[ignore]`):
    /// a process that runs `n` of them is charged `n / listed` of the weight.
    pub listed: usize,
    /// How many runs each selected test gets ([`super::plan::plan_runs`]);
    /// a selected test it does not name does not run.
    pub runs: BTreeMap<String, usize>,
}

impl Unit {
    /// A unit of `selected` tests and their `neighbours`, none of them
    /// direct, with no weight, and no runs planned yet.
    pub fn new(
        label: &str,
        binary: Binary,
        selected: Vec<String>,
        neighbours: Vec<String>,
    ) -> Self {
        let listed = selected.len() + neighbours.len();
        Unit {
            label: label.into(),
            binary,
            selected,
            neighbours,
            direct: BTreeSet::new(),
            weight: None,
            listed,
            runs: BTreeMap::new(),
        }
    }

    /// The test names run `run` runs: none when no selected test runs then.
    pub fn names_for(&self, run: usize) -> Vec<String> {
        let sel: Vec<&String> = self
            .selected
            .iter()
            .filter(|n| self.runs.get(*n).copied().unwrap_or(0) >= run)
            .collect();
        if sel.is_empty() {
            return Vec::new();
        }
        let all: BTreeSet<String> = sel
            .into_iter()
            .cloned()
            .chain(self.neighbours.iter().cloned())
            .collect();
        all.into_iter().collect()
    }
}

/// `<package>::<target> -> seconds` from `.config/ci-test-weights.txt`,
/// some lines with a further column after the seconds.
pub fn load_weights(root: &Path) -> BTreeMap<String, f64> {
    let mut w = BTreeMap::new();
    let Ok(text) = read_text(&root.join(".config").join("ci-test-weights.txt")) else {
        return w;
    };
    for line in splitlines(&text) {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() >= 2
            && parts[0].contains("::")
            && !line.starts_with('#')
            && let Ok(v) = parts[1].parse::<f64>()
        {
            w.insert(parts[0].to_string(), v);
        }
    }
    w
}

/// The listed tests named `fn`, under `modpath` when one is given.
fn match_names(
    listed: &[(String, bool)],
    func: &str,
    modpath: Option<&str>,
) -> Vec<(String, bool)> {
    listed
        .iter()
        .filter(|(name, _)| name.rsplit("::").next() == Some(func))
        .filter(|(name, _)| match modpath {
            Some(m) if !m.is_empty() => name.starts_with(&format!("{m}::")),
            _ => true,
        })
        .cloned()
        .collect()
}

/// Python's `%g`: six significant digits, no trailing zeros.
pub fn fmt_g(v: f64) -> String {
    if v == 0.0 {
        return "0".into();
    }
    if !v.is_finite() {
        return if v.is_nan() {
            "nan".into()
        } else if v > 0.0 {
            "inf".into()
        } else {
            "-inf".into()
        };
    }
    let exp = format!("{v:.5e}");
    let (mant, e) = exp.split_once('e').unwrap_or((&exp, "0"));
    let e: i32 = e.parse().unwrap_or(0);
    let trim = |s: &str| -> String {
        if s.contains('.') {
            s.trim_end_matches('0').trim_end_matches('.').to_string()
        } else {
            s.to_string()
        }
    };
    if (-4..6).contains(&e) {
        let decimals = usize::try_from(5 - e).unwrap_or(0);
        trim(&format!("{v:.decimals$}"))
    } else {
        let sign = if e < 0 { '-' } else { '+' };
        format!("{}e{sign}{:02}", trim(mant), e.abs())
    }
}

/// The binaries and test names each lane runs for `picks`; prints notes and
/// fails on a selected test no binary lists.
pub fn plan_units(
    root: &Path,
    picks: &[Pick],
    prebuilt: Option<&str>,
    build: &mut Builder<'_>,
    out: &mut dyn Write,
) -> Result<Vec<Unit>, Fail> {
    let its: BTreeSet<(String, String)> = picks
        .iter()
        .filter(|p| p.kind == "it")
        .map(|p| (p.package.clone(), p.target.clone()))
        .collect();
    let unit_pkgs: BTreeSet<String> = picks
        .iter()
        .filter(|p| p.kind == "unit")
        .map(|p| p.package.clone())
        .collect();
    let mut pre = Prebuilt::default();
    let mut built = if let Some(manifest) = prebuilt {
        pre = load_manifest(root, manifest)?;
        let missing: BTreeSet<(String, String)> = its
            .iter()
            .filter(|(p, t)| {
                !pre.modules.contains_key(t) && !pre.tests.contains_key(&(p.clone(), t.clone()))
            })
            .cloned()
            .collect();
        let missing_units: BTreeSet<String> = unit_pkgs
            .iter()
            .filter(|p| !pre.units.contains_key(*p))
            .cloned()
            .collect();
        // Said before cargo's own `building:` line, so a log tells a build
        // the manifest could not spare from one it should have.
        for (p, t) in &missing {
            writeln!(
                out,
                "note: the prebuilt manifest has no binary for {p}'s {t}, so the gate builds it"
            )?;
        }
        for p in &missing_units {
            writeln!(
                out,
                "note: the prebuilt manifest has no unit test binary of {p}, so the gate builds them"
            )?;
        }
        build(root, &missing, &missing_units, out)?
    } else {
        build(root, &its, &unit_pkgs, out)?
    };
    for (pkg, exes) in &pre.units {
        if unit_pkgs.contains(pkg) {
            built
                .entry((pkg.clone(), "unit".into(), String::new()))
                .or_insert_with(|| exes.clone());
        }
    }
    let (modules, tests) = (pre.modules, pre.tests);
    let pkg_dir = package_dirs(root)?;
    let dir_of = |pkg: &str| {
        pkg_dir
            .get(pkg)
            .cloned()
            .unwrap_or_else(|| root.to_string_lossy().into_owned())
    };
    let weights = load_weights(root);
    let mut notes: Vec<String> = Vec::new();
    let mut units: Vec<Unit> = Vec::new();
    let mut errors: Vec<String> = Vec::new();

    // Integration targets: one unit each.
    for (pkg, t) in &its {
        let b = if prebuilt.is_some() && modules.contains_key(t) {
            modules[t].clone()
        } else if let Some(b) = tests.get(&(pkg.clone(), t.clone())) {
            b.clone()
        } else {
            let exes = built
                .get(&(pkg.clone(), "test".into(), t.clone()))
                .cloned()
                .unwrap_or_default();
            let Some(exe) = exes.last() else {
                errors.push(format!("no test binary was built for {pkg}'s {t}"));
                continue;
            };
            Binary {
                exe: exe.clone(),
                cwd: dir_of(pkg),
                prefix: String::new(),
            }
        };
        let listed = list_tests(&b)?;
        let mut sel: BTreeSet<String> = BTreeSet::new();
        let mut direct: BTreeSet<String> = BTreeSet::new();
        for p in picks
            .iter()
            .filter(|p| p.kind == "it" && &p.package == pkg && &p.target == t)
        {
            if p.test == "*" {
                sel.extend(
                    listed
                        .iter()
                        .filter(|(_, ign)| !ign)
                        .map(|(n, _)| n.clone()),
                );
                continue;
            }
            let found = match_names(&listed, &p.test, None);
            if found.is_empty() {
                errors.push(format!(
                    "{pkg} {t}: the selected test {} is not in the binary's list",
                    p.test
                ));
            }
            for (n, ign) in found {
                if ign {
                    notes.push(format!(
                        "{pkg} {t}::{n} is #[ignore]: CI does not run it, nor does the gate"
                    ));
                } else {
                    if p.is_direct() {
                        direct.insert(n.clone());
                    }
                    sel.insert(n);
                }
            }
        }
        let weight = weights.get(&format!("{pkg}::{t}")).copied();
        let runnable = listed.iter().filter(|(_, ign)| !ign).count();
        let mut rest: Vec<String> = listed
            .iter()
            .filter(|(n, ign)| !ign && !sel.contains(n))
            .map(|(n, _)| n.clone())
            .collect();
        if let Some(w) = weight
            && w > NEIGHBOUR_MAX_WEIGHT
            && !rest.is_empty()
        {
            notes.push(format!(
                "{pkg} {t}: weight {} s > {} s, so its {} other test(s) do not run beside the selection",
                fmt_g(w),
                fmt_g(NEIGHBOUR_MAX_WEIGHT),
                rest.len()
            ));
            rest.clear();
        }
        if !sel.is_empty() {
            let mut u = Unit::new(&format!("{pkg} {t}"), b, sel.into_iter().collect(), rest);
            u.direct = direct;
            u.weight = weight;
            u.listed = u.listed.max(runnable);
            units.push(u);
        }
    }

    // Unit tests: one unit per package binary that holds a selected test.
    for pkg in &unit_pkgs {
        let exes = built
            .get(&(pkg.clone(), "unit".into(), String::new()))
            .cloned()
            .unwrap_or_default();
        let mut lists: Vec<(Binary, Vec<(String, bool)>)> = Vec::new();
        for e in exes {
            let b = Binary {
                exe: e,
                cwd: dir_of(pkg),
                prefix: String::new(),
            };
            let listed = list_tests(&b)?;
            lists.push((b, listed));
        }
        let mut per_bin: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut direct: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut neighbours: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for p in picks
            .iter()
            .filter(|p| p.kind == "unit" && &p.package == pkg)
        {
            let fns: Vec<String> = if p.test != "*" {
                vec![p.test.clone()]
            } else {
                p.names.clone()
            };
            let mut found_any = false;
            for (b, listed) in &lists {
                for f in &fns {
                    // By module path first; a module whose path the file name
                    // does not give (a `#[path]` or an inline `mod`) by name
                    // alone, which can only select more.
                    let mut hits = match_names(listed, f, Some(&p.target));
                    if hits.is_empty() {
                        hits = match_names(listed, f, None);
                    }
                    for (n, ign) in hits {
                        found_any = true;
                        if ign {
                            notes.push(format!(
                                "{pkg} unit {n} is #[ignore]: CI does not run it, nor does the gate"
                            ));
                            continue;
                        }
                        if p.is_direct() {
                            direct.entry(b.exe.clone()).or_default().insert(n.clone());
                        }
                        per_bin.entry(b.exe.clone()).or_default().insert(n);
                    }
                }
                if p.test == "*" && !p.prefix.is_empty() {
                    // Every test of the module, also those a macro made.
                    let pre = format!("{}::", p.prefix);
                    for (n, ign) in listed {
                        if n.starts_with(&pre) && !ign {
                            per_bin.entry(b.exe.clone()).or_default().insert(n.clone());
                            found_any = true;
                        }
                    }
                }
                // The neighbours of a unit test: the tests of the same file.
                if !p.target.is_empty() {
                    let pre = format!("{}::", p.target);
                    for (n, ign) in listed {
                        if n.starts_with(&pre) && !ign {
                            neighbours
                                .entry(b.exe.clone())
                                .or_default()
                                .insert(n.clone());
                        }
                    }
                }
            }
            if !found_any && !fns.is_empty() {
                errors.push(format!(
                    "{pkg} unit tests: the selected test(s) {} of {} are in no unit test binary's list",
                    fns.join(", "),
                    p.path
                ));
            }
        }
        for (b, listed) in &lists {
            if let Some(sel) = per_bin.get(&b.exe).filter(|s| !s.is_empty()) {
                let near: Vec<String> = neighbours
                    .get(&b.exe)
                    .map(|n| n.difference(sel).cloned().collect())
                    .unwrap_or_default();
                let name = Path::new(&b.exe)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let mut u = Unit::new(
                    &format!("{pkg} unit tests ({name})"),
                    b.clone(),
                    sel.iter().cloned().collect(),
                    near,
                );
                u.direct = direct.get(&b.exe).cloned().unwrap_or_default();
                u.listed = u.listed.max(listed.iter().filter(|(_, ign)| !ign).count());
                units.push(u);
            }
        }
    }
    for n in &notes {
        writeln!(out, "note: {n}")?;
    }
    if !errors.is_empty() {
        for e in &errors {
            writeln!(out, "::error::flake gate: {e}")?;
        }
        return Err(Fail::code(1));
    }
    Ok(units)
}

/// Where the processes' output goes.
#[derive(Clone, Debug)]
pub struct Logs {
    /// `FLAKE_GATE_LOGS` when set and not empty: kept (CI uploads it).
    pub dir: Option<PathBuf>,
    /// Otherwise a directory made for this run alone, removed when the gate
    /// passes: under this one, or the system temporary directory when `None`.
    pub temp_root: Option<PathBuf>,
}

impl Logs {
    /// From the environment: `FLAKE_GATE_LOGS`, else the system temporary
    /// directory.
    pub fn from_env() -> Self {
        Logs {
            dir: std::env::var_os("FLAKE_GATE_LOGS")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from),
            temp_root: None,
        }
    }
}

/// `shutil.which`: the first executable `name` on `PATH`.
fn which(name: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|d| d.join(name))
        .find(|p| {
            p.is_file()
                && p.metadata()
                    .is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
        })
}

/// A command for a test binary. `cargo run`, if it started the gate (the
/// scripts run the built binary), gives it
/// `CARGO_PKG_*` and a few more variables about trovato-ci-tools; a test
/// process gets none of them, as it got none from the Python gate.
fn test_command(exe: &str) -> Command {
    let mut c = Command::new(exe);
    for (k, _) in std::env::vars_os() {
        let name = k.to_string_lossy();
        if name.starts_with("CARGO_PKG_")
            || matches!(
                name.as_ref(),
                "CARGO_CRATE_NAME"
                    | "CARGO_BIN_NAME"
                    | "CARGO_PRIMARY_PACKAGE"
                    | "CARGO_MANIFEST_PATH"
            )
        {
            c.env_remove(&k);
        }
    }
    c
}

/// One finished process that failed.
struct Failure {
    unit: usize,
    lane: char,
    lane_seed: u64,
    names: Vec<String>,
    cmd: Vec<String>,
    log: PathBuf,
    failed: Vec<String>,
    rc: i32,
    ran: usize,
}

/// Plans the runs ([`plan_runs`]: today's sample, or within a budget; or
/// [`plan_daily`]: the daily run's slice), then
/// runs each test as often as planned, at most [`RUNS`] times, in two lanes;
/// 0 when every process passed. The first unit whose lanes fail ends the
/// gate once both have exited: no further unit or run starts, and it returns
/// 1 with the report. `rerun` is the command line that repeats the whole
/// gate.
#[allow(clippy::too_many_arguments)] // The gate's inputs, each from its own source.
pub fn run_gate(
    units: &mut [Unit],
    seed: u64,
    threads: usize,
    rerun: &str,
    logs: &Logs,
    planner: &Planner<'_>,
    out: &mut dyn Write,
) -> Result<i32, Fail> {
    let summary = match planner {
        Planner::Rules(costs, budget) => plan_runs(units, seed, costs, *budget, out)?.1,
        Planner::Daily {
            costs,
            day,
            days,
            budget,
        } => {
            let p = plan_daily(units, *day, *days, *budget, costs, out)?;
            format!(
                "today's slice {} of {}, {} test(s) {RUNS} of {RUNS} runs",
                p.slice + 1,
                p.days,
                p.tests.len()
            )
        }
    };
    let total: usize = units.iter().map(|u| u.selected.len()).sum();
    let last_run = units
        .iter()
        .flat_map(|u| u.runs.values().copied())
        .max()
        .unwrap_or(0);
    writeln!(
        out,
        "flake gate: {total} selected test(s) in {} binary unit(s), up to {last_run} runs of two concurrent lanes, --test-threads={threads}, base seed {seed}",
        units.len()
    )?;
    for u in units.iter() {
        writeln!(
            out,
            "  {}: {} selected, {} beside them",
            u.label,
            u.selected.len(),
            u.neighbours.len()
        )?;
    }
    // The processes' output: a directory made for this invocation alone
    // (removed when the gate passes), or FLAKE_GATE_LOGS (CI uploads it).
    let (work, own_dir) = match &logs.dir {
        Some(d) => {
            std::fs::create_dir_all(d).map_err(|e| Fail::msg(format!("{}: {e}", d.display())))?;
            (d.clone(), false)
        }
        None => {
            let mut b = tempfile::Builder::new();
            b.prefix("flake-gate-");
            let d = match &logs.temp_root {
                Some(root) => b.tempdir_in(root),
                None => b.tempdir(),
            }
            .map_err(|e| Fail::msg(format!("a log directory: {e}")))?;
            (d.keep(), true)
        }
    };
    let cargo = if std::env::var_os("CARGO").is_none() {
        which("cargo")
    } else {
        None
    };
    // In each run the units with a test the change adds or changes go first,
    // so a failure of a test selected only through a helper, which ends the
    // gate, cannot keep those from running.
    let order: Vec<usize> = (0..units.len())
        .filter(|&i| !units[i].direct.is_empty())
        .chain((0..units.len()).filter(|&i| units[i].direct.is_empty()))
        .collect();
    let started = Instant::now();
    for run in 1..=last_run {
        let t0 = Instant::now();
        // One target at a time, its two copies at once: the copies are what
        // must meet, and a process per target for every target at once would
        // take more database connections than a server has.
        let mut failures: Vec<Failure> = Vec::new();
        let mut nprocs = 0;
        let mut stopped_at: Option<usize> = None;
        for &ui in &order {
            let u = &units[ui];
            let names = u.names_for(run);
            if names.is_empty() {
                continue;
            }
            let mut procs = Vec::new();
            for (lane_i, lane) in ['A', 'B'].into_iter().enumerate() {
                let lane_seed = seed + 2 * (run as u64 - 1) + lane_i as u64;
                let mut cmd: Vec<String> = vec![u.binary.exe.clone(), "--exact".into()];
                cmd.extend(names.iter().map(|n| format!("{}{n}", u.binary.prefix)));
                cmd.extend([
                    format!("--test-threads={threads}"),
                    "-Z".into(),
                    "unstable-options".into(),
                    format!("--shuffle-seed={lane_seed}"),
                ]);
                let log = work.join(format!("run{run}-lane{lane}-unit{ui}.log"));
                let fh = std::fs::File::create(&log)
                    .map_err(|e| Fail::msg(format!("{}: {e}", log.display())))?;
                let fh2 = fh
                    .try_clone()
                    .map_err(|e| Fail::msg(format!("{}: {e}", log.display())))?;
                let mut c = test_command(&cmd[0]);
                c.args(&cmd[1..])
                    .current_dir(&u.binary.cwd)
                    .env("RUSTC_BOOTSTRAP", "1")
                    .env("CARGO_MANIFEST_DIR", &u.binary.cwd)
                    .stdout(fh)
                    .stderr(fh2);
                if let Some(cargo) = &cargo {
                    c.env("CARGO", cargo);
                }
                let child = c
                    .spawn()
                    .map_err(|e| Fail::msg(format!("cannot run {}: {e}", cmd[0])))?;
                procs.push((lane, lane_seed, cmd, log, child));
            }
            nprocs += procs.len();
            for (lane, lane_seed, cmd, log, mut child) in procs {
                let status = child
                    .wait()
                    .map_err(|e| Fail::msg(format!("waiting for {}: {e}", cmd[0])))?;
                let rc = status.code().unwrap_or_else(|| {
                    use std::os::unix::process::ExitStatusExt;
                    -status.signal().unwrap_or(0)
                });
                let text = read_text(&log).unwrap_or_default();
                let failed: Vec<String> = FAILED_TEST
                    .captures_iter(&text)
                    .filter_map(|m| m.get(1))
                    .map(|g| {
                        let f = g.as_str();
                        if u.binary.prefix.is_empty() {
                            f.to_string()
                        } else {
                            f.strip_prefix(&u.binary.prefix).unwrap_or(f).to_string()
                        }
                    })
                    .collect();
                let ran = RESULT_LINE.captures(&text).map_or(0, |m| {
                    let n = |i: usize| {
                        m.get(i)
                            .and_then(|g| g.as_str().parse::<usize>().ok())
                            .unwrap_or(0)
                    };
                    n(1) + n(2)
                });
                if rc != 0 || !failed.is_empty() || ran != names.len() {
                    failures.push(Failure {
                        unit: ui,
                        lane,
                        lane_seed,
                        names: names.clone(),
                        cmd,
                        log,
                        failed,
                        rc,
                        ran,
                    });
                }
            }
            // Both lanes of this unit have exited, so both logs are whole: a
            // failure is reported now, not when every other unit of the run
            // has run (a failure in the first unit of a selection of 4226
            // surfaced 75 minutes later, run 50700361186).
            if !failures.is_empty() {
                stopped_at = Some(ui);
                break;
            }
        }
        writeln!(
            out,
            "  run {run}/{RUNS}: {nprocs} process(es), {} in {:.0} s",
            if failures.is_empty() { "ok" } else { "FAILED" },
            t0.elapsed().as_secs_f64()
        )?;
        out.flush()?;
        if let Some(ui) = stopped_at {
            writeln!(
                out,
                "flake gate: stopped at unit {} of {} ({}) in run {run}; no further unit or run starts",
                order.iter().position(|&i| i == ui).unwrap_or(ui) + 1,
                units.len(),
                units[ui].label
            )?;
            for f in &failures {
                let u = &units[f.unit];
                let tests = if f.failed.is_empty() {
                    format!(
                        "(the process: exit {}, {} of {} tests reported)",
                        f.rc,
                        f.ran,
                        f.names.len()
                    )
                } else {
                    f.failed.join(", ")
                };
                let any_selected = f.failed.iter().any(|x| u.selected.contains(x));
                let kind = if any_selected || f.failed.is_empty() {
                    "selected"
                } else {
                    "beside the selection"
                };
                writeln!(
                    out,
                    "::error::flake gate: {}: {tests} failed ({kind}) in run {run} of {RUNS}, lane {}, seed {} (base seed {seed})",
                    u.label, f.lane, f.lane_seed
                )?;
                writeln!(
                    out,
                    "reproduce, as the gate ran it (the other lane ran at the same time):"
                )?;
                writeln!(
                    out,
                    "  (cd {} && RUSTC_BOOTSTRAP=1 {})",
                    shlex_quote(&u.binary.cwd),
                    shlex_join(&f.cmd)
                )?;
                writeln!(out, "  or the whole gate: FLAKE_GATE_SEED={seed} {rerun}")?;
                // The one local use of the gate (docs/testing-ci.md): the
                // failing test alone, as CI's gate would run it.
                let local_target = match u.label.split_once(" unit tests (") {
                    Some((pkg, _)) => pkg.to_string(),
                    None => u.label.rsplit(' ').next().unwrap_or("").to_string(),
                };
                for t in f.failed.iter().filter(|x| u.selected.contains(*x)).take(3) {
                    writeln!(
                        out,
                        "  or on your machine, that test alone: ./scripts/flake-gate.sh --test {} {}",
                        shlex_quote(&local_target),
                        shlex_quote(t)
                    )?;
                }
                // The count lets a reader of this output (flake-gate-issues)
                // skip the process's lines exactly, whatever they print.
                let text = read_text(&f.log).unwrap_or_default();
                let lines = splitlines(&text);
                let from = lines.len().saturating_sub(300);
                writeln!(
                    out,
                    "---- output of run {run}, lane {}: {} ({} lines) ----",
                    f.lane,
                    u.label,
                    lines.len() - from
                )?;
                for l in &lines[from..] {
                    writeln!(out, "{l}")?;
                }
                writeln!(out, "---- end ----")?;
            }
            writeln!(
                out,
                "flake gate: FAILED in run {run} of {RUNS}, after {:.0} s; every process's output is in {}",
                started.elapsed().as_secs_f64(),
                work.display()
            )?;
            return Ok(1);
        }
    }
    writeln!(
        out,
        "flake gate: every planned run passed in both lanes ({summary}), {:.0} s",
        started.elapsed().as_secs_f64()
    )?;
    if own_dir {
        let _ = std::fs::remove_dir_all(&work);
    }
    Ok(0)
}
