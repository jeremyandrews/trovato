//! Selection: the tests a change set adds or changes (the rules are in the
//! [module docs](super)).

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;

use super::Fail;
use super::lex::{IDENT, IDENT_RE, Item, Sources, code_only, innermost, parse_items, read_text};
use crate::pystr::{is_py_space, re, splitlines};

/// The shared test helper crates' source directories.
pub const SHARED_HELPER_DIRS: [&str; 2] =
    ["crates/kernel-test-common/src/", "crates/test-utils/src/"];
/// Directory names too common to stand for a fixture.
const GENERIC_DIRS: [&str; 7] = [
    "fixtures", "fixture", "data", "golden", "common", "tests", "src",
];
/// Items that hold other items, never a helper themselves.
const CONTAINERS: [&str; 3] = ["impl", "mod", "trait"];

static HUNK: LazyLock<Regex> = LazyLock::new(|| re(r"^@@ -\d+(?:,(\d+))? \+(\d+)(?:,(\d+))? @@"));
static TEST_FILE_NAME: LazyLock<Regex> =
    LazyLock::new(|| re(r"(^|/)(tests|[a-z0-9_]+_tests?)(\.rs$|/)"));
static USE_LINE: LazyLock<Regex> = LazyLock::new(|| re(r"^\s*(?:pub(?:\([^)]*\))?\s+)?use\b(.*)"));
static USE_AS: LazyLock<Regex> = LazyLock::new(|| re(&format!(r"\bas\s+({IDENT})")));
static MOD_OR_ATTR_LINE: LazyLock<Regex> = LazyLock::new(|| {
    re(&format!(
        r"^(?:\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+{IDENT}\s*;|\s*#!?\[)"
    ))
});
static TEST_PLUGIN: LazyLock<Regex> = LazyLock::new(|| re(r"^plugins/(test_[A-Za-z0-9_]+)/"));
static NOT_RUST_TEST: LazyLock<Regex> = LazyLock::new(|| re(r"(_test\.py|-test\.sh)$"));
static TARGET_FILE: LazyLock<Regex> = LazyLock::new(|| re(&format!(r"^tests/({IDENT})\.rs$")));
static TARGET_MAIN: LazyLock<Regex> = LazyLock::new(|| re(&format!(r"^tests/({IDENT})/main\.rs$")));

/// The module a shared helper file is, when it is one of its own below the
/// crate root (`crates/kernel-test-common/src/perf.rs` is `perf`): a test
/// reaches its items only through that name. `None` for a crate root, a
/// nested file and a package's `tests/common/`.
fn helper_module(rel: &str) -> Option<String> {
    let rest = SHARED_HELPER_DIRS
        .iter()
        .find_map(|d| rel.strip_prefix(d))?;
    let stem = rest.strip_suffix(".rs")?;
    (!stem.contains('/') && !matches!(stem, "lib" | "main" | "mod") && IDENT_RE.is_match(stem))
        .then(|| stem.to_string())
}

fn is_container(it: &Item) -> bool {
    CONTAINERS.contains(&it.kind.as_str())
}

/// Python's `str.strip()` is not empty.
fn has_text(s: &str) -> bool {
    s.chars().any(|c| !is_py_space(c))
}

/// Runs git in `root` and returns its standard output.
pub fn git(root: &Path, args: &[&str]) -> Result<String, Fail> {
    let out = git_command(root)
        .args(args)
        .output()
        .map_err(|e| Fail::msg(format!("cannot run git: {e}")))?;
    if !out.status.success() {
        return Err(Fail::msg(format!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(super::lex::universal_newlines(&String::from_utf8_lossy(
        &out.stdout,
    )))
}

/// The variables by which git picks a repository other than the working
/// directory's, set inside a git hook.
pub(crate) const GIT_REPO_ENV: [&str; 7] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_PREFIX",
];

/// A git command on the repository at `root` and no other: under a hook
/// the inherited `GIT_DIR` would otherwise win over the directory.
pub(crate) fn git_command(root: &Path) -> std::process::Command {
    let mut cmd = std::process::Command::new("git");
    cmd.current_dir(root);
    for v in GIT_REPO_ENV {
        cmd.env_remove(v);
    }
    cmd
}

/// Changed line numbers per path (`None`: the whole file, new or untracked).
pub type Changes = BTreeMap<String, Option<BTreeSet<usize>>>;
/// The lines where code was removed, per path.
pub type Anchors = BTreeMap<String, BTreeSet<usize>>;

/// `path -> changed line numbers in the working tree`, `None` meaning the
/// whole file (new or untracked), and `path -> anchors`: the lines where
/// something was removed, which count as a change even when what is there
/// now is blank or a comment (a statement commented out, or deleted between
/// two blank lines). Deleted files are left out.
pub fn changed_lines(root: &Path, base: &str) -> Result<(Changes, Anchors), Fail> {
    let mut out: Changes = BTreeMap::new();
    let mut anchors: Anchors = BTreeMap::new();
    let diff = git(
        root,
        &[
            "diff",
            "-U0",
            "--no-renames",
            "--no-color",
            "--no-ext-diff",
            base,
            "--",
            "*.rs",
        ],
    )?;
    let mut path: Option<String> = None;
    let mut span: BTreeSet<usize> = BTreeSet::new();
    for line in splitlines(&diff) {
        if let Some(p) = line.strip_prefix("+++ ") {
            path = if p == "/dev/null" {
                None
            } else {
                Some(p.strip_prefix("b/").unwrap_or(p).to_string())
            };
            if let Some(p) = &path {
                out.entry(p.clone())
                    .or_insert_with(|| Some(BTreeSet::new()));
            }
        } else if line.starts_with("@@") && path.is_some() {
            let Some(m) = HUNK.captures(line) else {
                continue;
            };
            let num = |i: usize, d: usize| {
                m.get(i)
                    .and_then(|g| g.as_str().parse::<usize>().ok())
                    .unwrap_or(d)
            };
            let (start, count) = (num(2, 0), num(3, 1));
            span = if count == 0 {
                // A pure deletion after line `start`: the lines either side.
                [start, start + 1].into_iter().collect()
            } else {
                (start..start + count).collect()
            };
            if let Some(Some(lines)) = path.as_ref().and_then(|p| out.get_mut(p)) {
                lines.extend(span.iter().copied());
            }
        } else if line.starts_with('-')
            && !line.starts_with("---")
            && let Some(p) = &path
        {
            // A removed line of code (not a comment or a blank): the hunk's
            // lines count whatever they hold now.
            if has_text(&code_only(&line[1..], false)) {
                anchors
                    .entry(p.clone())
                    .or_default()
                    .extend(span.iter().copied());
            }
        }
    }
    for f in splitlines(&git(
        root,
        &["ls-files", "--others", "--exclude-standard", "--", "*.rs"],
    )?) {
        out.insert(f.to_string(), None);
    }
    // A file new since the base: every line.
    for f in splitlines(&git(
        root,
        &[
            "diff",
            "--name-only",
            "--diff-filter=A",
            "--no-renames",
            base,
            "--",
            "*.rs",
        ],
    )?) {
        out.insert(f.to_string(), None);
    }
    let keep: Changes = out
        .into_iter()
        .filter(|(p, _)| root.join(p).is_file())
        .collect();
    let anchors = anchors
        .into_iter()
        .filter(|(p, _)| matches!(keep.get(p), Some(Some(_))))
        .collect();
    Ok((keep, anchors))
}

/// A workspace package.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Package {
    /// Its name.
    pub name: String,
    /// Its directory from the root, `.` for the root.
    pub dir: String,
    /// `""` for the root workspace, else the excluded workspace's directory.
    pub workspace: String,
}

impl Package {
    /// `path` (from the root, inside the package) from the package directory.
    pub fn rel<'a>(&self, path: &'a str) -> &'a str {
        if self.dir == "." {
            path
        } else {
            path.get(self.dir.len() + 1..).unwrap_or("")
        }
    }
}

fn manifest_name(manifest: &Path) -> Result<Option<String>, Fail> {
    let text = std::fs::read_to_string(manifest)
        .map_err(|e| Fail::msg(format!("{}: {e}", manifest.display())))?;
    let t: toml::Table = text
        .parse()
        .map_err(|e| Fail::msg(format!("{}: {e}", manifest.display())))?;
    Ok(t.get("package")
        .and_then(|p| p.get("name"))
        .and_then(|n| n.as_str())
        .map(str::to_string))
}

/// The root workspace's members, and each directory it excludes that is a
/// workspace of its own (crates/pagefind-harness), whose tests are gated too.
pub fn workspace_packages(root: &Path) -> Result<Vec<Package>, Fail> {
    let text = std::fs::read_to_string(root.join("Cargo.toml"))
        .map_err(|e| Fail::msg(format!("Cargo.toml: {e}")))?;
    let ws: toml::Table = text
        .parse()
        .map_err(|e| Fail::msg(format!("Cargo.toml: {e}")))?;
    let list = |key: &str| -> Vec<String> {
        ws.get("workspace")
            .and_then(|w| w.get(key))
            .and_then(|m| m.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    };
    let mut pkgs = Vec::new();
    for (key, own) in [("members", false), ("exclude", true)] {
        for member in list(key) {
            let manifest = root.join(&member).join("Cargo.toml");
            if !manifest.is_file() {
                continue;
            }
            if let Some(name) = manifest_name(&manifest)? {
                let dir = member.trim_end_matches('/').to_string();
                let workspace = if own { dir.clone() } else { String::new() };
                pkgs.push(Package {
                    name,
                    dir,
                    workspace,
                });
            }
        }
    }
    Ok(pkgs)
}

/// Every file changed since `base`, any kind, untracked and deleted
/// included: a fixture removed from a directory a test loads changes that
/// test.
pub fn changed_files(root: &Path, base: &str) -> Result<Vec<String>, Fail> {
    let mut files: BTreeSet<String> = BTreeSet::new();
    for f in splitlines(&git(root, &["diff", "--name-only", "--no-renames", base])?) {
        files.insert(f.to_string());
    }
    for f in splitlines(&git(root, &["ls-files", "--others", "--exclude-standard"])?) {
        files.insert(f.to_string());
    }
    Ok(files.into_iter().collect())
}

/// The package whose directory holds `path`, the deepest one.
pub fn owning_package<'a>(pkgs: &'a [Package], path: &str) -> Option<&'a Package> {
    let mut best: Option<&Package> = None;
    for p in pkgs {
        let prefix = if p.dir == "." {
            String::new()
        } else {
            format!("{}/", p.dir)
        };
        if path.starts_with(&prefix) && best.is_none_or(|b| prefix.len() > b.dir.len() + 1) {
            best = Some(p);
        }
    }
    best
}

/// The integration test target `path` is the root of, by cargo's discovery
/// rules (no package declares a `[[test]]` path): `tests/<t>.rs` or
/// `tests/<t>/main.rs`.
pub fn integration_target(pkg: &Package, path: &str) -> Option<String> {
    let rel = pkg.rel(path);
    TARGET_FILE
        .captures(rel)
        .or_else(|| TARGET_MAIN.captures(rel))
        .and_then(|m| m.get(1))
        .map(|g| g.as_str().to_string())
}

/// An integration test target: its package, name and root file.
#[derive(Clone, Debug)]
pub struct Target {
    /// The package.
    pub pkg: Package,
    /// The target name.
    pub name: String,
    /// Its root file, from the repository root.
    pub path: String,
}

fn rel_to(root: &Path, p: &Path) -> String {
    p.strip_prefix(root)
        .map(|r| r.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Every integration target of every package, in file name order.
pub fn all_integration_targets(root: &Path, pkgs: &[Package]) -> Vec<Target> {
    let mut out = Vec::new();
    for p in pkgs {
        let tdir = root.join(&p.dir).join("tests");
        if !tdir.is_dir() {
            continue;
        }
        for f in crate::paths::glob_name(&tdir, |_| true) {
            let name = f
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let rel = if crate::paths::stem_suffix(&name).1 == ".rs" && f.is_file() {
                rel_to(root, &f)
            } else if f.is_dir() && f.join("main.rs").is_file() {
                rel_to(root, &f.join("main.rs"))
            } else {
                continue;
            };
            if let Some(t) = integration_target(p, &rel) {
                out.push(Target {
                    pkg: p.clone(),
                    name: t,
                    path: rel,
                });
            }
        }
    }
    out
}

/// The module path of a `src/` file by its location (`src/a/b.rs` is `a::b`).
pub fn unit_module_path(pkg: &Package, path: &str) -> String {
    let rel = pkg.rel(path);
    let sub = rel.strip_prefix("src/").unwrap_or(rel);
    let sub = sub.strip_suffix(".rs").unwrap_or(sub);
    let mut parts: Vec<&str> = sub.split('/').collect();
    if parts.last() == Some(&"mod") {
        parts.pop();
    }
    if parts.len() == 1 && matches!(parts[0], "lib" | "main") {
        parts.clear();
    }
    if parts.first() == Some(&"bin") {
        parts = if parts.len() > 2 {
            parts.split_off(2)
        } else {
            Vec::new()
        };
    }
    parts.join("::")
}

/// The start of the reason of a test the change adds or changes itself.
pub const TEST_CHANGED: &str = "test changed ";

/// One selected unit: a test function, or a whole target or module.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pick {
    /// `it` (integration target) or `unit` (lib and bin unit tests).
    pub kind: String,
    /// The package.
    pub package: String,
    /// The integration target name; for `unit`, the file's module path.
    pub target: String,
    /// A function name, or `*` for every test of the target or module.
    pub test: String,
    /// Why it was selected.
    pub reason: String,
    /// `#[ignore]`.
    pub ignored: bool,
    /// The file it was selected for.
    pub path: String,
    /// A unit `*`: the parsed test function names.
    pub names: Vec<String>,
    /// A unit `*`: the module path every test of the group starts with.
    pub prefix: String,
}

impl Pick {
    #[allow(clippy::too_many_arguments)] // The fields of one pick, as the selection names them.
    fn new(
        kind: &str,
        package: &str,
        target: &str,
        test: &str,
        reason: String,
        ignored: bool,
        path: &str,
        names: Vec<String>,
        prefix: &str,
    ) -> Self {
        Pick {
            kind: kind.into(),
            package: package.into(),
            target: target.into(),
            test: test.into(),
            reason,
            ignored,
            path: path.into(),
            names,
            prefix: prefix.into(),
        }
    }

    /// Whether the change adds or changes this test itself (a reason of
    /// [`TEST_CHANGED`]), not a test selected only because a helper or
    /// fixture it uses changed, even when that selection names it: the time
    /// budget runs these first and at least once.
    pub fn is_direct(&self) -> bool {
        self.test != "*" && self.reason.starts_with(TEST_CHANGED)
    }

    /// `(kind, package, target, test)`.
    pub fn key(&self) -> (String, String, String, String) {
        (
            self.kind.clone(),
            self.package.clone(),
            self.target.clone(),
            self.test.clone(),
        )
    }

    /// `key()` and the group: two test modules of one file are two picks.
    pub fn ident(&self) -> (String, String, String, String, String) {
        (
            self.kind.clone(),
            self.package.clone(),
            self.target.clone(),
            self.test.clone(),
            self.prefix.clone(),
        )
    }
}

/// The changed lines that hold code, not only whitespace or comments, and
/// the lines where code was removed, whatever they hold now.
fn changed_code(
    src_lines: &[&str],
    lines: Option<&BTreeSet<usize>>,
    anchors: &BTreeSet<usize>,
) -> BTreeSet<usize> {
    let all: BTreeSet<usize>;
    let lines = match lines {
        Some(l) => l,
        None => {
            all = (1..=src_lines.len()).collect();
            &all
        }
    };
    lines
        .iter()
        .copied()
        .filter(|&n| {
            n >= 1 && n <= src_lines.len() && (has_text(src_lines[n - 1]) || anchors.contains(&n))
        })
        .collect()
}

/// Python's `re` word character, `\w` on a `str` pattern.
fn py_word(c: char) -> bool {
    if c.is_ascii() {
        c.is_ascii_alphanumeric() || c == '_'
    } else {
        crate::pystr::is_py_word(c)
    }
}

/// The maximal runs of word characters in `text`, in order.
fn word_runs(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !py_word(c)).filter(|w| !w.is_empty())
}

/// A set of names searched as `\b(?:a|b|...)\b`: every name is an
/// identifier, so a match is a whole run of word characters equal to one.
/// The empty set is the empty pattern, which matches at any word boundary,
/// that is in any text holding a word character.
#[derive(Clone, Debug, Default)]
struct NameSet(BTreeSet<String>);

impl NameSet {
    /// The first match in `text`: the name, `""` for the empty set.
    fn first(&self, text: &str) -> Option<String> {
        if self.0.is_empty() {
            return text.chars().any(py_word).then(String::new);
        }
        word_runs(text)
            .find(|w| self.0.contains(*w))
            .map(str::to_string)
    }

    fn found(&self, text: &str) -> bool {
        self.first(text).is_some()
    }
}

/// The lines `start..=end` of `lines`, joined.
fn span_text(lines: &[&str], it: &Item) -> String {
    let a = it.start_line.saturating_sub(1).min(lines.len());
    let b = it.end_line.min(lines.len()).max(a);
    lines[a..b].join("\n")
}

/// The names a change to a helper file touches: the innermost item of each
/// changed line; for a changed `use`, the names it brings in; for any other
/// line outside every item, every item of the file.
fn seed_names(items: &[Item], lines: &[&str], changed: &BTreeSet<usize>) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    for &n in changed {
        if let Some(it) = innermost(items, n) {
            names.insert(it.name.clone());
            continue;
        }
        let line = lines[n - 1];
        if let Some(m) = USE_LINE.captures(line) {
            let rest = m.get(1).map_or("", |g| g.as_str());
            let body = USE_AS.replace_all(rest, " $1");
            let last = body.split("::").last().unwrap_or("");
            for w in IDENT_RE.find_iter(last) {
                if !matches!(w.as_str(), "self" | "super" | "crate") {
                    names.insert(w.as_str().to_string());
                }
            }
            continue;
        }
        if MOD_OR_ATTR_LINE.is_match(line) {
            continue;
        }
        names.extend(
            items
                .iter()
                .filter(|it| !is_container(it))
                .map(|it| it.name.clone()),
        );
    }
    names
}

/// A source file's lines (code, strings kept) and items.
type Parsed = (Vec<String>, Vec<Item>);

/// `seeds` and every item in `files` that names one, until nothing new: a
/// test that calls `defer_cleanup` runs through `run_deferred_cleanups`.
fn closure<'a>(
    seeds: &BTreeSet<String>,
    files: impl IntoIterator<Item = &'a Parsed>,
) -> BTreeSet<String> {
    let mut names = seeds.clone();
    // Each body's words, and whether it has one (for the empty pattern).
    let mut bodies: Vec<(String, HashSet<String>, bool)> = Vec::new();
    for (lines, items) in files {
        let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
        for it in items.iter().filter(|it| !is_container(it)) {
            let body = span_text(&lines, it);
            let words: HashSet<String> = word_runs(&body).map(str::to_string).collect();
            let any = !words.is_empty();
            bodies.push((it.name.clone(), words, any));
        }
    }
    loop {
        let new: BTreeSet<String> = bodies
            .iter()
            .filter(|(name, words, any)| {
                !names.contains(name)
                    && if names.is_empty() {
                        *any
                    } else {
                        names.iter().any(|n| words.contains(n))
                    }
            })
            .map(|(name, _, _)| name.clone())
            .collect();
        if new.is_empty() {
            return names;
        }
        names.extend(new);
    }
}

/// A token found in text as `(?<![A-Za-z0-9_])token(?![A-Za-z0-9_])`.
fn token_found(text: &str, token: &str) -> bool {
    if token.is_empty() {
        return true;
    }
    let tb = text.as_bytes();
    let ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut from = 0;
    while let Some(k) = text[from..].find(token) {
        let at = from + k;
        let end = at + token.len();
        if (at == 0 || !ident(tb[at - 1])) && (end >= tb.len() || !ident(tb[end])) {
            return true;
        }
        // The next character boundary after `at`.
        from = at + text[at..].chars().next().map_or(1, char::len_utf8);
    }
    false
}

/// A source file the selection needs (`rel` from the root): a file that
/// cannot be read fails the gate rather than selecting nothing for it.
fn read_source(root: &Path, rel: &str) -> Result<String, Fail> {
    read_text(&root.join(rel)).map_err(|e| Fail::msg(format!("flake gate: cannot read {rel}: {e}")))
}

/// Whether a path is named as test code wholly (`tests.rs`, `*_test(s).rs`,
/// or under such a directory).
fn test_file_name(path: &str) -> bool {
    TEST_FILE_NAME.is_match(path)
}

/// The selection's working state.
struct Selector<'a> {
    root: &'a Path,
    src: Sources,
    targets: Vec<Target>,
    target_code: BTreeMap<String, std::rc::Rc<String>>,
    picks: BTreeMap<(String, String, String, String, String), Pick>,
}

impl Selector<'_> {
    fn add(&mut self, p: Pick) {
        // A test the change edits stays one, whichever reason came first.
        match self.picks.entry(p.ident()) {
            std::collections::btree_map::Entry::Vacant(v) => {
                v.insert(p);
            }
            std::collections::btree_map::Entry::Occupied(mut o) => {
                if p.is_direct() && !o.get().is_direct() {
                    o.insert(p);
                }
            }
        }
    }

    /// A target file's code with its strings kept, read and lexed once.
    fn tcode(&mut self, tpath: &str) -> Result<std::rc::Rc<String>, Fail> {
        if let Some(c) = self.target_code.get(tpath) {
            return Ok(c.clone());
        }
        let c = std::rc::Rc::new(code_only(&read_source(self.root, tpath)?, true));
        self.target_code.insert(tpath.to_string(), c.clone());
        Ok(c)
    }

    /// The integration targets of `pkg` that include `tests/<sub>/...` as a
    /// module.
    fn including_targets(&mut self, pkg: &Package, rel: &str) -> Result<Vec<Target>, Fail> {
        let sub = rel.split('/').nth(1).unwrap_or("");
        let sub = sub.strip_suffix(".rs").unwrap_or(sub);
        let e = regex::escape(sub);
        let pat = re(&format!(
            r#"\bmod\s+{e}\s*[;{{]|#\s*\[\s*path\s*=\s*"[^"]*\b{e}\b"#
        ));
        let candidates: Vec<Target> = self
            .targets
            .iter()
            .filter(|t| t.pkg.name == pkg.name)
            .cloned()
            .collect();
        let mut out = Vec::new();
        for t in candidates {
            if pat.is_match(&self.tcode(&t.path)?) {
                out.push(t);
            }
        }
        Ok(out)
    }

    /// The module path a `src/` file's tests have.
    fn unit_modpath(&self, pkg: &Package, path: &str) -> String {
        match self.src.declared_test_module(path).by_path {
            Some((declared_in, module)) => {
                let parent = unit_module_path(pkg, &declared_in);
                if parent.is_empty() {
                    module
                } else {
                    format!("{parent}::{module}")
                }
            }
            None => unit_module_path(pkg, path),
        }
    }

    /// The unit test groups of a `src/` file: `(module path prefix, the test
    /// functions in it)` for each `#[cfg(test)]` module, or the whole file
    /// when it is test code itself.
    fn unit_groups(&self, pkg: &Package, path: &str, src: &str) -> Vec<(String, Vec<String>)> {
        let items = parse_items(src);
        let tests: Vec<&Item> = items.iter().filter(|t| t.is_test && !t.ignored).collect();
        let modpath = self.unit_modpath(pkg, path);
        if self.src.declared_test_module(path).cfg_test || test_file_name(path) {
            return vec![(modpath, tests.iter().map(|t| t.name.clone()).collect())];
        }
        items
            .iter()
            .filter(|it| it.kind == "mod" && it.cfg_test)
            .map(|m| {
                let inside = tests
                    .iter()
                    .filter(|t| m.start_line <= t.start_line && t.start_line <= m.end_line)
                    .map(|t| t.name.clone())
                    .collect();
                (join_mod(&modpath, &m.name), inside)
            })
            .collect()
    }
}

fn join_mod(modpath: &str, name: &str) -> String {
    if modpath.is_empty() {
        name.to_string()
    } else {
        format!("{modpath}::{name}")
    }
}

/// The lowest line of a set, for a reason.
fn low(s: &BTreeSet<usize>) -> usize {
    s.iter().next().copied().unwrap_or(0)
}

/// The tests the change set since `base` selects, and notes for the printout.
pub fn select(root: &Path, base: &str) -> Result<(Vec<Pick>, Vec<String>), Fail> {
    let pkgs = workspace_packages(root)?;
    let (changes, anchors) = changed_lines(root, base)?;
    let files = changed_files(root, base)?;
    select_changes(root, pkgs, changes, &anchors, files)
}

/// The shared test fixture's Rust files, tracked or untracked (as
/// [`changed_lines`] counts an untracked file): every file of
/// [`SHARED_HELPER_DIRS`] and of a package's `tests/common/`.
pub fn shared_fixture_files(root: &Path, pkgs: &[Package]) -> Result<Vec<String>, Fail> {
    let mut files: BTreeSet<String> = BTreeSet::new();
    for listing in [
        git(root, &["ls-files", "--", "*.rs"])?,
        git(
            root,
            &["ls-files", "--others", "--exclude-standard", "--", "*.rs"],
        )?,
    ] {
        files.extend(
            splitlines(&listing)
                .into_iter()
                .filter(|f| {
                    SHARED_HELPER_DIRS.iter().any(|d| f.starts_with(d))
                        || (f.contains("tests/common/")
                            && owning_package(pkgs, f)
                                .is_some_and(|p| p.rel(f).starts_with("tests/common/")))
                })
                .filter(|f| root.join(f).is_file())
                .map(str::to_string),
        );
    }
    Ok(files.into_iter().collect())
}

/// The full selection (`--all`): what a change to every line of the shared
/// test fixture selects, by the same rules as [`select`], whatever the diff.
/// Every test that uses a shared helper, directly or through another, and
/// the shared helper crates' own unit tests.
pub fn select_all(root: &Path) -> Result<(Vec<Pick>, Vec<String>), Fail> {
    let pkgs = workspace_packages(root)?;
    let files = shared_fixture_files(root, &pkgs)?;
    let changes: Changes = files.iter().map(|f| (f.clone(), None)).collect();
    select_changes(root, pkgs, changes, &Anchors::new(), files)
}

/// The tests a change set selects: `changes` and `anchors` as
/// [`changed_lines`] gives them, `files` as [`changed_files`] does.
fn select_changes(
    root: &Path,
    pkgs: Vec<Package>,
    changes: Changes,
    anchors: &Anchors,
    files: Vec<String>,
) -> Result<(Vec<Pick>, Vec<String>), Fail> {
    let by_name: BTreeMap<String, Package> =
        pkgs.iter().map(|p| (p.name.clone(), p.clone())).collect();
    let mut s = Selector {
        root,
        src: Sources::new(root),
        targets: all_integration_targets(root, &pkgs),
        target_code: BTreeMap::new(),
        picks: BTreeMap::new(),
    };
    let mut notes: Vec<String> = Vec::new();
    // Shared helper file -> names changed in it.
    let mut shared_seeds: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    // Package -> names changed in its #[cfg(test)] helper files.
    let mut unit_seeds: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let none = BTreeSet::new();

    for (path, lines) in &changes {
        let Some(pkg) = owning_package(&pkgs, path) else {
            continue;
        };
        let src = read_source(root, path)?;
        // Comments go, string contents stay: a changed line of a multi-line
        // literal (inline JSON, SQL) is a change.
        let code = code_only(&src, true);
        let cl: Vec<&str> = code.split('\n').collect();
        let changed = changed_code(&cl, lines.as_ref(), anchors.get(path).unwrap_or(&none));
        if changed.is_empty() {
            continue;
        }
        let items = parse_items(&src);
        let tests: Vec<&Item> = items.iter().filter(|it| it.is_test).collect();
        let rel = pkg.rel(path);

        let test_hits = || {
            let mut hits: Vec<(&Item, BTreeSet<usize>)> = Vec::new();
            let mut loose = changed.clone();
            for t in &tests {
                let h: BTreeSet<usize> = changed.iter().copied().filter(|&n| t.holds(n)).collect();
                if !h.is_empty() {
                    for n in &h {
                        loose.remove(n);
                    }
                    hits.push((*t, h));
                }
            }
            (hits, loose)
        };

        if let Some(target) = integration_target(pkg, path) {
            let (hits, loose) = test_hits();
            for (t, h) in &hits {
                s.add(Pick::new(
                    "it",
                    &pkg.name,
                    &target,
                    &t.name,
                    format!("{TEST_CHANGED}({path}:{})", low(h)),
                    t.ignored,
                    path,
                    vec![],
                    "",
                ));
            }
            if !loose.is_empty() {
                s.add(Pick::new(
                    "it",
                    &pkg.name,
                    &target,
                    "*",
                    format!("helper or fixture changed ({path}:{})", low(&loose)),
                    false,
                    path,
                    vec![],
                    "",
                ));
            }
            continue;
        }

        let mut shared = SHARED_HELPER_DIRS.iter().any(|d| path.starts_with(d))
            || rel.starts_with("tests/common");
        if rel.starts_with("tests/") && !shared {
            // A module of one or more targets (`mod agent_guide;`): part of
            // their source, so the same rules as the target's own file.
            let inc = s.including_targets(pkg, rel)?;
            if !inc.is_empty() {
                let (hits, loose) = test_hits();
                for t in &inc {
                    for (it, h) in &hits {
                        s.add(Pick::new(
                            "it",
                            &t.pkg.name,
                            &t.name,
                            &it.name,
                            format!("{TEST_CHANGED}({path}:{})", low(h)),
                            it.ignored,
                            path,
                            vec![],
                            "",
                        ));
                    }
                    if !loose.is_empty() {
                        s.add(Pick::new(
                            "it",
                            &t.pkg.name,
                            &t.name,
                            "*",
                            format!("helper or fixture changed ({path}:{})", low(&loose)),
                            false,
                            path,
                            vec![],
                            "",
                        ));
                    }
                }
                continue;
            }
            shared = true;
        }
        let in_src = rel.starts_with("src/") || rel.contains("/src/");
        if shared {
            shared_seeds
                .entry(path.clone())
                .or_default()
                .extend(seed_names(&items, &cl, &changed));
            // A shared helper crate's own unit tests are unit tests like any.
            if !in_src {
                continue;
            }
        }
        if !in_src {
            continue;
        }

        let modpath = s.unit_modpath(pkg, path);
        let (hits, loose) = test_hits();
        for (t, h) in &hits {
            s.add(Pick::new(
                "unit",
                &pkg.name,
                &modpath,
                &t.name,
                format!("{TEST_CHANGED}({path}:{})", low(h)),
                t.ignored,
                path,
                vec![],
                "",
            ));
        }
        if loose.is_empty() {
            continue;
        }
        let groups = s.unit_groups(pkg, path, &src);
        let cfg_file = s.src.declared_test_module(path).cfg_test;
        let whole = cfg_file || test_file_name(path);
        let mods: Vec<&Item> = items
            .iter()
            .filter(|m| m.kind == "mod" && m.cfg_test)
            .collect();
        let mod_of = |prefix: &str| {
            mods.iter()
                .copied()
                .find(|m| join_mod(&modpath, &m.name) == prefix)
        };
        for (prefix, inside) in &groups {
            if whole {
                s.add(Pick::new(
                    "unit",
                    &pkg.name,
                    &modpath,
                    "*",
                    format!("test helper changed ({path}:{})", low(&loose)),
                    false,
                    path,
                    inside.clone(),
                    prefix,
                ));
                continue;
            }
            let m = mod_of(prefix);
            let h: BTreeSet<usize> = loose
                .iter()
                .copied()
                .filter(|&n| m.is_some_and(|m| m.holds(n)))
                .collect();
            if !h.is_empty() {
                s.add(Pick::new(
                    "unit",
                    &pkg.name,
                    &modpath,
                    "*",
                    format!("test module helper changed ({path}:{})", low(&h)),
                    false,
                    path,
                    inside.clone(),
                    prefix,
                ));
            }
        }
        if !whole {
            // A `#[cfg(test)]` item outside every test module (a helper the
            // file's tests share): the tests of the file that use it.
            let mut local: BTreeSet<String> = BTreeSet::new();
            for &n in &loose {
                if mods.iter().any(|m| m.holds(n)) {
                    continue;
                }
                let around: Vec<&Item> = items.iter().filter(|it| it.holds(n)).collect();
                if around.iter().any(|it| it.cfg_test) {
                    let inner: Vec<&Item> = around
                        .iter()
                        .copied()
                        .filter(|it| !is_container(it))
                        .collect();
                    let pool = if inner.is_empty() { &around } else { &inner };
                    if let Some(it) = innermost(pool.iter().copied(), n) {
                        local.insert(it.name.clone());
                    }
                }
            }
            if !local.is_empty() {
                let parsed: Parsed = (cl.iter().map(|l| l.to_string()).collect(), items.clone());
                let names = NameSet(closure(&local, [&parsed]));
                let why = format!(
                    "test helper changed ({path}:{}: {})",
                    low(&loose),
                    local.iter().cloned().collect::<Vec<_>>().join(", ")
                );
                for (prefix, inside) in &groups {
                    if let Some(m) = mod_of(prefix)
                        && names.found(&span_text(&cl, m))
                    {
                        s.add(Pick::new(
                            "unit",
                            &pkg.name,
                            &modpath,
                            "*",
                            why.clone(),
                            false,
                            path,
                            inside.clone(),
                            prefix,
                        ));
                    }
                }
                for t in &tests {
                    if mods
                        .iter()
                        .any(|m| m.start_line <= t.start_line && t.start_line <= m.end_line)
                    {
                        continue;
                    }
                    if names.found(&span_text(&cl, t)) {
                        s.add(Pick::new(
                            "unit",
                            &pkg.name,
                            &modpath,
                            &t.name,
                            why.clone(),
                            t.ignored,
                            path,
                            vec![],
                            "",
                        ));
                    }
                }
            }
        }
        if cfg_file {
            // A test only helper module (`#[cfg(test)] mod test_log;`): the
            // unit tests that use what changed, anywhere in the package.
            unit_seeds
                .entry(pkg.name.clone())
                .or_default()
                .extend(seed_names(&items, &cl, &loose));
        }
    }

    // Fixtures that are not Rust test code: a data file under a `tests/`
    // directory, and anything in a test plugin (plugins/test_*). The targets
    // that name the file, a directory it is in, or the plugin are selected;
    // a shared helper that names one counts as changed.
    let mut fixture_tokens: BTreeMap<String, String> = BTreeMap::new();
    // Helper module file -> (module name, a fixture it names, the items naming one).
    let mut module_seeds: BTreeMap<String, (String, String, BTreeSet<String>)> = BTreeMap::new();
    for f in files {
        if let Some(m) = TEST_PLUGIN.captures(&f) {
            let t = m.get(1).map_or("", |g| g.as_str()).to_string();
            fixture_tokens.entry(t).or_insert(f);
            continue;
        }
        if f.ends_with(".rs") {
            continue;
        }
        let Some(pkg) = owning_package(&pkgs, &f) else {
            if f.starts_with("tests/") || NOT_RUST_TEST.is_match(&f) {
                notes.push(format!("{f}: not a Rust test; the gate does not run it"));
            }
            continue;
        };
        let rel = pkg.rel(&f);
        if rel.starts_with("tests/") {
            let name = f.rsplit('/').next().unwrap_or("").to_string();
            fixture_tokens.entry(name).or_insert_with(|| f.clone());
            let comps: Vec<&str> = rel.split('/').collect();
            for comp in comps.iter().take(comps.len().saturating_sub(1)).skip(1) {
                if !GENERIC_DIRS.contains(comp) {
                    fixture_tokens
                        .entry(comp.to_string())
                        .or_insert_with(|| f.clone());
                }
            }
        }
    }
    let mut helper_universe: BTreeMap<String, Parsed> = BTreeMap::new();
    if !fixture_tokens.is_empty() || !shared_seeds.is_empty() {
        let mut helper_files: BTreeSet<String> = BTreeSet::new();
        for d in SHARED_HELPER_DIRS {
            for p in crate::paths::walk(&root.join(d)) {
                if p.to_string_lossy().ends_with(".rs") {
                    helper_files.insert(rel_to(root, &p));
                }
            }
        }
        for pk in &pkgs {
            let tdir = root.join(&pk.dir).join("tests");
            if tdir.is_dir() {
                for p in crate::paths::walk(&tdir) {
                    let r = rel_to(root, &p);
                    if r.ends_with(".rs") && integration_target(pk, &r).is_none() {
                        helper_files.insert(r);
                    }
                }
            }
        }
        for h in helper_files {
            let text = read_source(root, &h)?;
            let lines = code_only(&text, true)
                .split('\n')
                .map(str::to_string)
                .collect();
            helper_universe.insert(h, (lines, parse_items(&text)));
        }
    }
    let targets = s.targets.clone();
    for (token, f) in &fixture_tokens {
        let mut hits = 0;
        for t in &targets {
            if token_found(&s.tcode(&t.path)?, token) {
                hits += 1;
                s.add(Pick::new(
                    "it",
                    &t.pkg.name,
                    &t.name,
                    "*",
                    format!("names fixture {f} ({token})"),
                    false,
                    &t.path,
                    vec![],
                    "",
                ));
            }
        }
        for (h, (lines, items)) in &helper_universe {
            for (i, line) in lines.iter().enumerate() {
                if token_found(line, token)
                    && let Some(it) = innermost(items, i + 1)
                {
                    // A helper module of its own (`perf.rs`) is reached only
                    // through its path (`common::perf::check`), so what names
                    // the fixture there is followed inside that module, not
                    // by name across every helper (where `check` is a word
                    // half the fixture uses).
                    let seeds = match helper_module(h) {
                        Some(m) => {
                            &mut module_seeds
                                .entry(h.clone())
                                .or_insert_with(|| (m, f.clone(), BTreeSet::new()))
                                .2
                        }
                        None => shared_seeds.entry(h.clone()).or_default(),
                    };
                    seeds.insert(it.name.clone());
                    hits += 1;
                }
            }
        }
        if hits == 0 {
            notes.push(format!(
                "fixture {f} ({token}) is named by no test file or shared helper; nothing selected for it"
            ));
        }
    }

    // A fixture a helper module names: the module's own items that reach
    // what names it, then the targets (and other helpers) that use one of
    // them through the module's path.
    for (h, (m, f, seeds)) in &module_seeds {
        let Some(own) = helper_universe.get(h) else {
            continue;
        };
        let names = closure(seeds, [own]);
        let pat = NameSet(names);
        let path = re(&format!(r"(?:^|[^A-Za-z0-9_]){}\s*::", regex::escape(m)));
        for (h2, (lines, items)) in &helper_universe {
            if h2 == h {
                continue;
            }
            for (i, line) in lines.iter().enumerate() {
                if !(path.is_match(line) && pat.found(line)) {
                    continue;
                }
                let entry = shared_seeds.entry(h2.clone()).or_default();
                match innermost(items, i + 1) {
                    Some(it) => {
                        entry.insert(it.name.clone());
                    }
                    // A `use` outside every item: every item of the file.
                    None => entry.extend(
                        items
                            .iter()
                            .filter(|it| !is_container(it))
                            .map(|it| it.name.clone()),
                    ),
                }
            }
        }
        let mut hits = 0;
        for t in &targets {
            let code = s.tcode(&t.path)?;
            if !path.is_match(&code) {
                continue;
            }
            if let Some(n) = pat.first(&code) {
                hits += 1;
                s.add(Pick::new(
                    "it",
                    &t.pkg.name,
                    &t.name,
                    "*",
                    format!("uses {m}::{n}, a shared helper that names fixture {f}"),
                    false,
                    &t.path,
                    vec![],
                    "",
                ));
            }
        }
        notes.push(format!(
            "helper module {h} names fixture {f}: {hits} target(s) use it through {m}::"
        ));
    }

    if !shared_seeds.is_empty() {
        let seeds: BTreeSet<String> = shared_seeds.values().flatten().cloned().collect();
        let names = closure(&seeds, helper_universe.values());
        let n_names = names.len();
        let pat = NameSet(names);
        let mut hits = 0;
        for t in &targets {
            let code = code_only(&read_source(root, &t.path)?, false);
            if let Some(m) = pat.first(&code) {
                hits += 1;
                s.add(Pick::new(
                    "it",
                    &t.pkg.name,
                    &t.name,
                    "*",
                    format!("uses {m}, a shared helper the change reaches"),
                    false,
                    &t.path,
                    vec![],
                    "",
                ));
            }
        }
        notes.push(format!(
            "shared helpers {}: changed {} (with what calls them, {n_names} name(s)); {hits} target(s) use one",
            shared_seeds.keys().cloned().collect::<Vec<_>>().join(", "),
            seeds.iter().cloned().collect::<Vec<_>>().join(", "),
        ));
        if hits == 0 {
            notes.push("no test file uses a changed shared helper; nothing selected for it".into());
        }
    }

    for (pkg_name, seeds) in &unit_seeds {
        let Some(pkg) = by_name.get(pkg_name) else {
            continue;
        };
        let src_dir = root.join(&pkg.dir).join("src");
        let mut srcs: BTreeMap<String, String> = BTreeMap::new();
        if src_dir.is_dir() {
            for p in crate::paths::walk(&src_dir) {
                if p.to_string_lossy().ends_with(".rs") {
                    let rel = rel_to(root, &p);
                    let text = read_source(root, &rel)?;
                    srcs.insert(rel, text);
                }
            }
        }
        let mut universe: Vec<Parsed> = Vec::new();
        for (r, text) in &srcs {
            if s.src.declared_test_module(r).cfg_test {
                universe.push((
                    code_only(text, true)
                        .split('\n')
                        .map(str::to_string)
                        .collect(),
                    parse_items(text),
                ));
            }
        }
        let pat = NameSet(closure(seeds, &universe));
        let why = format!(
            "uses a changed test helper ({})",
            seeds.iter().cloned().collect::<Vec<_>>().join(", ")
        );
        for (r, text) in &srcs {
            for (prefix, inside) in s.unit_groups(pkg, r, text) {
                if pat.found(&code_only(text, false)) {
                    let modpath = s.unit_modpath(pkg, r);
                    s.add(Pick::new(
                        "unit",
                        &pkg.name,
                        &modpath,
                        "*",
                        why.clone(),
                        false,
                        r,
                        inside,
                        &prefix,
                    ));
                }
            }
        }
    }
    Ok((s.picks.into_values().collect(), notes))
}
