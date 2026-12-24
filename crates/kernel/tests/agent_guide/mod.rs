//! The agent guide's generator and its name check.
//!
//! [`generate`] writes the facts block of `AGENTS.md` from the source of truth
//! for each fact, never from the prose docs:
//!
//! | Fact | Read from |
//! | --- | --- |
//! | kernel version | `[workspace.package] version` in `Cargo.toml` |
//! | plugin API | `trovato_kernel::plugin::KERNEL_API_VERSION` |
//! | host interfaces and their functions, taps | `crates/wit/kernel.wit` |
//! | manifest capability keys | `PluginCapabilities` in `crates/kernel/src/plugin/info_parser.rs` |
//! | plugin error codes | the `ERR_*` constants in `crates/plugin-sdk/src/host_errors.rs` |
//! | CLI subcommands | the clap `Commands` enum in `crates/kernel/src/main.rs` |
//!
//! [`check`] reads a guide file and reports every path, script, `trovato`
//! subcommand, host function, tap or error constant it names that does not
//! exist. Both are line scans, like the WIT guard in `plugin_test.rs`: the
//! sources are regular enough, and a parser for each would be most of the
//! code for nothing.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Component, Path, PathBuf};

/// Everything the guide may name, read from the source.
struct Facts {
    version: String,
    /// WIT interface name to the functions it declares.
    interfaces: BTreeMap<String, BTreeSet<String>>,
    /// Tap exports, kebab case as the WIT writes them.
    taps: BTreeSet<String>,
    /// Top level subcommand to its own subcommands (empty when it has none).
    cli: BTreeMap<String, BTreeSet<String>>,
    capabilities: BTreeSet<String>,
    /// `(code, constant)`.
    errors: Vec<(i32, String)>,
    /// Cargo package names under `crates/` and `plugins/`, and the skills
    /// under `.agents/skills/`: the other kebab case names a guide may use.
    packages: BTreeSet<String>,
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

fn facts(root: &Path) -> Facts {
    let (interfaces, taps) = wit(&read(&root.join("crates/wit/kernel.wit")));
    let main_rs = read(&root.join("crates/kernel/src/main.rs"));
    let mut cli = BTreeMap::new();
    for (command, nested) in enum_variants(&main_rs, "Commands") {
        let subs = nested
            .map(|e| {
                enum_variants(&main_rs, &e)
                    .into_iter()
                    .map(|(v, _)| v)
                    .collect()
            })
            .unwrap_or_default();
        cli.insert(command, subs);
    }
    assert!(
        !cli.is_empty(),
        "no subcommands found in crates/kernel/src/main.rs"
    );

    Facts {
        version: workspace_version(&read(&root.join("Cargo.toml"))),
        interfaces,
        taps,
        cli,
        capabilities: capabilities(&read(&root.join("crates/kernel/src/plugin/info_parser.rs"))),
        errors: error_codes(&read(&root.join("crates/plugin-sdk/src/host_errors.rs"))),
        packages: packages(root),
    }
}

fn workspace_version(cargo_toml: &str) -> String {
    let mut in_package = false;
    for line in cargo_toml.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_package = line == "[workspace.package]";
        } else if in_package && let Some(rest) = line.strip_prefix("version = \"") {
            return rest.trim_end_matches('"').to_string();
        }
    }
    panic!("no [workspace.package] version in Cargo.toml");
}

/// The interfaces with their functions, and the tap exports.
fn wit(src: &str) -> (BTreeMap<String, BTreeSet<String>>, BTreeSet<String>) {
    let mut interfaces: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut taps = BTreeSet::new();
    let mut current: Option<String> = None;
    for raw in src.lines() {
        if raw.starts_with('}') {
            current = None;
            continue;
        }
        let line = raw.trim();
        if line.starts_with("//") {
            continue;
        }
        if let Some(rest) = raw.strip_prefix("interface ") {
            let name = rest.trim_end_matches('{').trim().to_string();
            interfaces.entry(name.clone()).or_default();
            current = Some(name);
        } else if let Some(rest) = line.strip_prefix("export tap-") {
            if let Some((name, _)) = rest.split_once(':') {
                taps.insert(format!("tap-{}", name.trim()));
            }
        } else if let Some(interface) = &current
            && let Some((name, rest)) = line.split_once(':')
            && rest.trim_start().starts_with("func")
            && is_kebab_word(name)
        {
            interfaces
                .get_mut(interface)
                .expect("the interface was inserted when it opened")
                .insert(name.to_string());
        }
    }
    assert!(
        !interfaces.is_empty() && !taps.is_empty(),
        "no interfaces or taps found in crates/wit/kernel.wit"
    );
    (interfaces, taps)
}

fn is_kebab_word(s: &str) -> bool {
    s.starts_with(|c: char| c.is_ascii_lowercase())
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// The variants of a clap `Subcommand` enum, kebab case as clap names them,
/// each with the enum of its own subcommands when it has one.
fn enum_variants(src: &str, name: &str) -> Vec<(String, Option<String>)> {
    let header = format!("enum {name} {{");
    let mut lines = src
        .lines()
        .skip_while(|l| l.trim_start_matches("pub ").trim() != header);
    assert!(lines.next().is_some(), "no `{header}` in main.rs");

    let mut variants: Vec<(String, Option<String>)> = Vec::new();
    let mut renamed: Option<String> = None;
    let mut subcommand_next = false;
    for line in lines {
        if line.starts_with('}') {
            break;
        }
        let trimmed = line.trim();
        let top = line.starts_with("    ") && !line.starts_with("     ");
        if top
            && trimmed.starts_with("#[command(")
            && let Some((_, rest)) = trimmed.split_once("name = \"")
        {
            renamed = rest.split('"').next().map(str::to_string);
        } else if top && trimmed.starts_with(|c: char| c.is_ascii_uppercase()) {
            let ident: String = trimmed
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric())
                .collect();
            let cli_name = renamed.take().unwrap_or_else(|| kebab(&ident));
            variants.push((cli_name, None));
        } else if trimmed == "#[command(subcommand)]" {
            subcommand_next = true;
        } else if subcommand_next && !trimmed.is_empty() {
            subcommand_next = false;
            let ty = trimmed
                .split_once(':')
                .map(|(_, t)| t.trim().trim_end_matches(',').to_string());
            if let Some(last) = variants.last_mut() {
                last.1 = ty;
            }
        }
    }
    assert!(!variants.is_empty(), "no variants in `enum {name}`");
    variants
}

fn kebab(ident: &str) -> String {
    let mut out = String::new();
    for (i, c) in ident.chars().enumerate() {
        if c.is_ascii_uppercase() {
            if i > 0 {
                out.push('-');
            }
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

/// The field names of `PluginCapabilities`, the `[capabilities]` table.
fn capabilities(src: &str) -> BTreeSet<String> {
    let keys: BTreeSet<String> = src
        .lines()
        .skip_while(|l| !l.starts_with("pub struct PluginCapabilities {"))
        .skip(1)
        .take_while(|l| !l.starts_with('}'))
        .filter_map(|l| l.strip_prefix("    pub "))
        .filter_map(|l| l.split_once(':').map(|(k, _)| k.trim().to_string()))
        .collect();
    assert!(
        !keys.is_empty(),
        "no PluginCapabilities fields in info_parser.rs"
    );
    keys
}

fn error_codes(src: &str) -> Vec<(i32, String)> {
    let mut codes: Vec<(i32, String)> = src
        .lines()
        .filter_map(|l| l.trim().strip_prefix("pub const "))
        .filter(|l| l.starts_with("ERR_"))
        .filter_map(|l| {
            let (name, rest) = l.split_once(": i32 = ")?;
            let value = rest.trim_end_matches(';').trim().parse().ok()?;
            Some((value, name.to_string()))
        })
        .collect();
    assert!(!codes.is_empty(), "no ERR_ constants in host_errors.rs");
    codes.sort_by_key(|(code, name)| (std::cmp::Reverse(*code), name.clone()));
    codes
}

fn packages(root: &Path) -> BTreeSet<String> {
    let mut names: BTreeSet<String> = fs::read_dir(root.join(".agents/skills"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    for dir in ["crates", "plugins"] {
        let Ok(entries) = fs::read_dir(root.join(dir)) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(toml) = fs::read_to_string(entry.path().join("Cargo.toml")) else {
                continue;
            };
            if let Some(name) = toml
                .lines()
                .find_map(|l| l.strip_prefix("name = \""))
                .map(|n| n.trim_end_matches('"').to_string())
            {
                names.insert(name);
            }
        }
    }
    names
}

fn ticked<'a>(items: impl IntoIterator<Item = &'a String>) -> String {
    items
        .into_iter()
        .map(|i| format!("`{i}`"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The facts block of `AGENTS.md`, without its markers.
pub fn generate(root: &Path) -> String {
    let f = facts(root);
    let (major, minor) = trovato_kernel::plugin::KERNEL_API_VERSION;
    let mut out = String::new();
    out.push_str(
        "<!-- Generated from the source by crates/kernel/tests/agent_guide/mod.rs. \
         Do not edit by hand: refresh with \
         UPDATE_AGENT_GUIDE=1 cargo test -p trovato-kernel --test agent_guide_test -->\n\n",
    );
    let _ = writeln!(
        out,
        "- Kernel version, `[workspace.package]` in `Cargo.toml`: `{}`",
        f.version
    );
    let _ = writeln!(
        out,
        "- Plugin API, `KERNEL_API_VERSION` in `crates/kernel/src/plugin/mod.rs`: \
         `({major}, {minor})`, declared in a manifest as `api_version = \"{major}.{minor}\"`"
    );
    out.push_str("- CLI subcommands, from `crates/kernel/src/main.rs`:\n");
    for (command, subs) in &f.cli {
        if subs.is_empty() {
            let _ = writeln!(out, "  - `trovato {command}`");
        } else {
            let _ = writeln!(out, "  - `trovato {command}`: {}", ticked(subs));
        }
    }
    out.push_str(
        "- Host interfaces a manifest may list in `host_interfaces`, \
         with their functions, from `crates/wit/kernel.wit`:\n",
    );
    for (interface, functions) in &f.interfaces {
        let _ = writeln!(out, "  - `{interface}`: {}", ticked(functions));
    }
    let _ = writeln!(
        out,
        "- Taps a plugin may export, from `crates/wit/kernel.wit` \
         (the exported symbol is the snake case name): {}",
        ticked(&f.taps)
    );
    let _ = writeln!(
        out,
        "- Manifest `[capabilities]` keys, from `PluginCapabilities` in \
         `crates/kernel/src/plugin/info_parser.rs`: {}",
        ticked(&f.capabilities)
    );
    out.push_str(
        "- Plugin error codes, from `crates/plugin-sdk/src/host_errors.rs` \
         (meanings in `docs/plugin-error-codes.md`):\n",
    );
    let mut decades: BTreeMap<i32, Vec<String>> = BTreeMap::new();
    for (code, name) in &f.errors {
        decades
            .entry(code.abs() / 10)
            .or_default()
            .push(format!("`{name} = {code}`"));
    }
    for codes in decades.values() {
        let _ = writeln!(out, "  - {}", codes.join(", "));
    }
    out
}

/// Every name in a guide file that does not exist, as `file:line: message`.
///
/// `label` is the file's path relative to the repository root. A path the
/// guide names may be relative to the file or to the root, and may exist
/// under `root` or any of `extra_roots` (a scaffolded plugin's guide lives in
/// a workspace of its own). A Markdown link resolves from the file alone,
/// as Markdown resolves it. The generated block is skipped: the block test
/// holds it to the source.
pub fn check(root: &Path, label: &str, text: &str, extra_roots: &[&Path]) -> Vec<String> {
    let f = facts(root);
    let roots: Vec<&Path> = std::iter::once(root)
        .chain(extra_roots.iter().copied())
        .collect();
    let file_dir = Path::new(label).parent().unwrap_or(Path::new(""));
    let mut problems = Vec::new();
    let mut in_fence = false;
    let mut in_generated = false;

    for (n, line) in text.lines().enumerate() {
        // The generated block is the source, written out: the block test
        // holds it to the source, and it is skipped here so that refreshing
        // a block that names something removed is not also a failure here.
        if line.starts_with("<!-- BEGIN GENERATED: agent facts -->") {
            in_generated = true;
        }
        if in_generated {
            in_generated = !line.starts_with("<!-- END GENERATED: agent facts -->");
            continue;
        }
        let at = |token: &str, why: &str| format!("{label}:{}: `{token}` {why}", n + 1);
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        let (spans, prose) = if in_fence {
            (vec![line.trim().to_string()], String::new())
        } else {
            split_code(line)
        };

        for span in &spans {
            check_span(&f, &roots, file_dir, span, &mut |t, w| {
                problems.push(at(t, w));
            });
        }

        // Link targets, which Markdown resolves from the file alone, and
        // scripts named outside code.
        for target in link_targets(&prose) {
            let linked = normalize(&file_dir.join(&target));
            if !linked.is_some_and(|p| roots.iter().any(|r| r.join(&p).exists())) {
                problems.push(at(&target, "is linked but does not exist"));
            }
        }
        for word in prose.split(|c: char| c.is_whitespace() || "()[],;".contains(c)) {
            let word = word.trim_end_matches(['.', ':']);
            if word.contains("scripts/")
                && is_path_word(word)
                && !path_exists(&roots, file_dir, word)
            {
                problems.push(at(word, "is not a script in the repository"));
            }
        }
    }
    problems
}

/// The code spans of a line, and the line with them removed.
fn split_code(line: &str) -> (Vec<String>, String) {
    let mut spans = Vec::new();
    let mut prose = String::new();
    for (i, part) in line.split('`').enumerate() {
        if i % 2 == 1 {
            spans.push(part.to_string());
            prose.push(' ');
        } else {
            prose.push_str(part);
        }
    }
    (spans, prose)
}

fn link_targets(prose: &str) -> Vec<String> {
    let mut targets = Vec::new();
    let mut rest = prose;
    while let Some(i) = rest.find("](") {
        rest = &rest[i + 2..];
        let Some(end) = rest.find(')') else { break };
        let target = rest[..end].split('#').next().unwrap_or("").trim();
        if !target.is_empty() && !target.contains("://") && !target.starts_with("mailto:") {
            targets.push(target.to_string());
        }
        rest = &rest[end..];
    }
    targets
}

const PATH_EXTENSIONS: &[&str] = &[
    ".md", ".rs", ".toml", ".sh", ".wit", ".yml", ".yaml", ".json", ".txt", ".lock",
];

/// A word that names a file or directory in the repository, as opposed to a
/// placeholder (`<name>`, `{name}`, `*`), a flag, a URL or an absolute path.
fn is_path_word(word: &str) -> bool {
    !word.is_empty()
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_.-/".contains(c))
        && !word.starts_with('-')
        && !word.starts_with('/')
        // A remote branch (`origin/main`), not a path.
        && !word.starts_with("origin/")
        && !word.contains("//")
        && word.chars().any(|c| c.is_ascii_alphabetic())
        && !PATH_EXTENSIONS.contains(&word)
        && (word.contains('/') || PATH_EXTENSIONS.iter().any(|e| word.ends_with(e)))
}

/// Whether a path exists relative to the file or to the root, under any root.
fn path_exists(roots: &[&Path], file_dir: &Path, path: &str) -> bool {
    let path = path.trim_start_matches("./");
    [normalize(&file_dir.join(path)), normalize(Path::new(path))]
        .into_iter()
        .flatten()
        .any(|p| roots.iter().any(|r| r.join(&p).exists()))
}

/// Resolve `.` and `..` lexically; `None` if the path climbs out of the root.
fn normalize(path: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::Normal(p) => out.push(p),
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    return None;
                }
            }
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(out)
}

fn check_span(
    f: &Facts,
    roots: &[&Path],
    file_dir: &Path,
    span: &str,
    problem: &mut dyn FnMut(&str, &str),
) {
    let words: Vec<&str> = span.split_whitespace().collect();
    let Some(&first) = words.first() else { return };

    // `trovato <subcommand> [<subcommand>]`
    if first == "trovato" && words.len() > 1 {
        let command = words[1];
        match f.cli.get(command) {
            None if command.starts_with('-') => {}
            None => problem(span, "is not a trovato subcommand"),
            Some(subs) => {
                if let Some(&sub) = words.get(2)
                    && !subs.is_empty()
                    && sub.starts_with(|c: char| c.is_ascii_lowercase())
                    && sub.chars().all(|c| c.is_ascii_lowercase() || c == '-')
                    && !subs.contains(sub)
                {
                    problem(span, "is not a trovato subcommand");
                }
            }
        }
    }

    for word in &words {
        if word.starts_with("ERR_")
            && word
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
            && !f.errors.iter().any(|(_, name)| name == word)
        {
            problem(
                word,
                "is not an error constant in crates/plugin-sdk/src/host_errors.rs",
            );
        }
        if is_path_word(word) && !path_exists(roots, file_dir, word) {
            problem(word, "is not a path in the repository");
        }
    }

    if words.len() != 1 {
        return;
    }
    let token = first.trim_end_matches("()");
    if is_path_word(token) {
        return;
    }
    let wit_names = || {
        f.interfaces
            .iter()
            .flat_map(|(i, fns)| std::iter::once(i).chain(fns))
            .chain(&f.taps)
    };

    // A tap, kebab or snake case.
    if let Some(rest) = token
        .strip_prefix("tap_")
        .or_else(|| token.strip_prefix("tap-"))
        && !rest.is_empty()
        && rest
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
    {
        if !f.taps.contains(&format!("tap-{}", rest.replace('_', "-"))) {
            problem(first, "is not a tap in crates/wit/kernel.wit");
        }
        return;
    }

    // A host function, `interface.function` or `interface::function`.
    let qualified = token
        .split_once("::")
        .or_else(|| token.split_once('.'))
        .filter(|(i, func)| {
            i.starts_with(|c: char| c.is_ascii_lowercase())
                && !func.is_empty()
                && func
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
                && i.chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
        });
    if let Some((interface, function)) = qualified {
        // The dot form is how the docs write a WIT function, so an unknown
        // interface there is a misspelling; `::` is also a Rust path
        // (`serde_json::json`), so only a kebab case one is held to the WIT.
        let dotted = !token.contains("::");
        let interface_kebab = interface.replace('_', "-");
        match f.interfaces.get(&interface_kebab) {
            Some(functions) => {
                if !functions.contains(&function.replace('_', "-")) {
                    problem(first, "is not a host function in crates/wit/kernel.wit");
                }
            }
            None if dotted || interface.contains('-') => {
                problem(first, "names no interface in crates/wit/kernel.wit");
            }
            None => {}
        }
        return;
    }

    // A bare kebab case name: a WIT interface, function or tap, or a crate.
    if token.contains('-')
        && is_kebab_word(token)
        && !token.ends_with('-')
        && !token.contains("--")
        && !wit_names().any(|n| n == token)
        && !f.packages.contains(token)
        && !f.cli.contains_key(token)
        && !f.cli.values().any(|subs| subs.contains(token))
    {
        problem(
            first,
            "is not a name in crates/wit/kernel.wit, a crate, a skill or a trovato subcommand",
        );
    }
}

/// The checker and the parsers on inputs of their own.
mod tests {
    use super::*;

    fn root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
    }

    const SKILL: &str = ".agents/skills/writing-trovato-plugins/SKILL.md";

    /// Help printed in colour, as under CI's `CARGO_TERM_COLOR=always`,
    /// still names its flags.
    #[test]
    fn a_coloured_help_text_still_names_its_flags() {
        let help = "\u{1b}[1m\u{1b}[36m--test\u{1b}[0m <NAME>  Test only the specified test target";
        let plain = strip_escapes(help);
        assert_eq!(unknown_flag(&["--test"], &plain), None, "{plain:?}");
        assert_eq!(unknown_flag(&["--tset"], &plain), Some("--tset"));
    }

    #[test]
    fn a_misspelled_host_function_is_named_with_its_file_and_line() {
        let text =
            "Intro.\nQueue it with `quue.enqueue`, or `queue.enqueu`; `queue.enqueue` is right.\n";
        let problems = check(&root(), SKILL, text, &[]);
        assert_eq!(
            problems,
            vec![
                format!("{SKILL}:2: `quue.enqueue` names no interface in crates/wit/kernel.wit"),
                format!(
                    "{SKILL}:2: `queue.enqueu` is not a host function in crates/wit/kernel.wit"
                ),
            ]
        );
        // A Rust path is not held to the WIT.
        assert!(check(&root(), SKILL, "Use `serde_json::json`.\n", &[]).is_empty());
    }

    #[test]
    fn a_link_resolves_from_the_file_alone() {
        let text = "[broken](docs/plugin-queue.md) and [right](../../../docs/plugin-queue.md)\n";
        assert_eq!(
            check(&root(), SKILL, text, &[]),
            vec![format!(
                "{SKILL}:1: `docs/plugin-queue.md` is linked but does not exist"
            )]
        );
    }

    #[test]
    fn the_generated_block_is_held_to_the_source_not_checked_again() {
        let text = "<!-- BEGIN GENERATED: agent facts -->\n- `trovato gone`\n\
                    <!-- END GENERATED: agent facts -->\nRun `trovato gone`.\n";
        assert_eq!(
            check(&root(), "AGENTS.md", text, &[]),
            vec!["AGENTS.md:4: `trovato gone` is not a trovato subcommand".to_string()]
        );
    }

    #[test]
    fn a_rename_anywhere_in_a_command_attribute_is_followed() {
        let src = "enum Commands {\n    /// Doc.\n    #[command(about = \"x\", name = \"other\")]\n    \
                   Renamed,\n    PlainOne,\n}\n";
        let names: Vec<String> = enum_variants(src, "Commands")
            .into_iter()
            .map(|(n, _)| n)
            .collect();
        assert_eq!(names, ["other", "plain-one"]);
    }

    /// The subcommands `trovato --help` lists, without clap's own `help`.
    fn clap_commands(args: &[&str]) -> BTreeSet<String> {
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_trovato"))
            .args(args)
            .arg("--help")
            .output()
            .expect("run trovato --help");
        assert!(out.status.success(), "trovato {args:?} --help failed");
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .skip_while(|l| l.trim() != "Commands:")
            .skip(1)
            .take_while(|l| !l.trim().is_empty())
            .filter_map(|l| l.split_whitespace().next())
            .filter(|c| *c != "help")
            .map(str::to_string)
            .collect()
    }

    /// The source scan agrees with the command tree clap actually builds, so
    /// an attribute the scan does not understand cannot leave a stale name in
    /// both the generated block and the check.
    #[test]
    fn the_scanned_cli_is_the_cli_clap_builds() {
        let scanned = facts(&root()).cli;
        let top: BTreeSet<String> = scanned.keys().cloned().collect();
        assert_eq!(top, clap_commands(&[]), "top level subcommands");
        for (command, subs) in &scanned {
            assert_eq!(
                *subs,
                clap_commands(&[command]),
                "subcommands of `trovato {command}`"
            );
        }
    }
}

/// The heading of the section [`check_merge_section`] reads.
pub const MERGE_SECTION: &str = "## When you merge `main`";

/// A Cargo package as `cargo metadata` describes it.
struct Package {
    /// The directory its `Cargo.toml` is in.
    dir: PathBuf,
    /// Its `test` targets: name to source file.
    tests: BTreeMap<String, PathBuf>,
}

/// The workspace's packages by name, from `cargo metadata`, read once.
fn workspace_packages(root: &Path) -> &'static BTreeMap<String, Package> {
    static PACKAGES: std::sync::OnceLock<BTreeMap<String, Package>> = std::sync::OnceLock::new();
    PACKAGES.get_or_init(|| {
        let out = cargo(root)
            .args(["metadata", "--no-deps", "--format-version", "1"])
            .output()
            .expect("cargo metadata runs");
        assert!(out.status.success(), "cargo metadata: {out:?}");
        let meta: serde_json::Value =
            serde_json::from_slice(&out.stdout).expect("cargo metadata prints JSON");
        let path = |v: &serde_json::Value| PathBuf::from(v.as_str().unwrap_or_default());
        meta["packages"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|p| {
                let manifest = path(&p["manifest_path"]);
                let tests = p["targets"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|t| {
                        t["kind"]
                            .as_array()
                            .is_some_and(|k| k.iter().any(|k| k == "test"))
                    })
                    .map(|t| {
                        (
                            t["name"].as_str().unwrap_or_default().to_string(),
                            path(&t["src_path"]),
                        )
                    })
                    .collect();
                let dir = manifest.parent().map(Path::to_path_buf).unwrap_or_default();
                (
                    p["name"].as_str().unwrap_or_default().to_string(),
                    Package { dir, tests },
                )
            })
            .collect()
    })
}

/// The Cargo this test runs under, in `root`.
fn cargo(root: &Path) -> std::process::Command {
    let mut cmd =
        std::process::Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
    cmd.current_dir(root);
    cmd
}

/// What `program args --help` (or `-h`) prints, stdout and stderr together,
/// whatever its exit code: git prints its usage and exits 129.
fn help_text(root: &Path, program: &str, args: &[&str]) -> String {
    let mut cmd = if program == "cargo" {
        cargo(root)
    } else {
        let mut cmd = std::process::Command::new(program);
        cmd.current_dir(root);
        cmd
    };
    // Colour off: CI sets `CARGO_TERM_COLOR=always`, which wraps every flag
    // in escape codes; any that still come through are removed.
    let out = cmd
        .args(args)
        .env("CARGO_TERM_COLOR", "never")
        .env("NO_COLOR", "1")
        .output()
        .expect("the help command runs");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    strip_escapes(&text)
}

/// `text` without its ANSI escape sequences (`ESC [ ... letter`).
fn strip_escapes(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.next() == Some('[') {
                for c in chars.by_ref() {
                    if c.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// The `--flag` in `args` that `help` does not name, if one is not. A flag
/// with a value (`--flag=value`) is looked up by its name; `--` alone is the
/// separator, not a flag.
fn unknown_flag<'a>(args: &[&'a str], help: &str) -> Option<&'a str> {
    args.iter()
        .copied()
        .filter(|a| a.starts_with("--") && *a != "--")
        .find(|a| {
            let name = a.split('=').next().unwrap_or(a);
            !help
                .split(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
                .any(|w| w == name)
        })
}

/// Every `.rs` file under `dir`, recursively.
fn rust_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            out.extend(rust_files(&path));
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
    out
}

/// Why the command `span` would not do what the guide says, if it would
/// not: `None` for a span that is not a command, or a command that is whole.
///
/// A command is a span whose first word, after any `NAME=value`
/// assignments, is `cargo`, `git` or a script under `scripts/`:
///
/// * `cargo test -p <package> --test <target>`: the package exists, the
///   target is one of its `test` targets (`cargo metadata`), and each
///   variable set before it is read, as a string literal, by that target's
///   file or by the shared fixture (`crates/kernel-test-common/src/`);
/// * `cargo test -p <package> --lib <filter>`: the package exists and a
///   source file of it is named for the filter or declares it as a module;
/// * any other `cargo` command is one of the subcommands Cargo ships, with
///   `-p` naming a package if given;
/// * each `--flag` of a `cargo` command is one `cargo <subcommand> --help`
///   lists, and each after ` -- ` one the test harness's `--help` lists
///   (this binary's own: every test target here uses the standard harness);
/// * `git <subcommand>` is one the guide has reason to name, and each
///   `--flag` is one `git <subcommand> -h` lists;
/// * a script exists, is executable, and names every `--flag` it is given.
fn check_command(root: &Path, span: &str) -> Option<String> {
    let words: Vec<&str> = span.split_whitespace().collect();
    let mut vars = Vec::new();
    let mut rest = &words[..];
    while let Some((first, tail)) = rest.split_first() {
        match first.split_once('=') {
            Some((name, _))
                if !name.is_empty()
                    && name
                        .chars()
                        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_') =>
            {
                vars.push(name);
                rest = tail;
            }
            _ => break,
        }
    }
    let (&program, args) = rest.split_first()?;
    let script = program.trim_start_matches("./");
    if script.starts_with("scripts/") {
        let path = root.join(script);
        let Ok(text) = fs::read_to_string(&path) else {
            return Some("names a script that does not exist".to_string());
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(&path)
                .map(|m| m.permissions().mode())
                .unwrap_or(0);
            if mode & 0o111 == 0 {
                return Some("names a script that is not executable".to_string());
            }
        }
        return args
            .iter()
            .filter(|a| a.starts_with("--"))
            .find(|flag| !text.contains(**flag))
            .map(|flag| format!("passes `{flag}`, which the script does not take"));
    }
    match program {
        "git" => return check_git(root, args),
        "cargo" => {}
        _ => return None,
    }
    let Some(&sub) = args.first() else {
        return Some("is `cargo` with no subcommand".to_string());
    };
    const CARGO: &[&str] = &["build", "check", "clippy", "fmt", "test", "update"];
    if !CARGO.contains(&sub) {
        return Some(format!(
            "uses `cargo {sub}`, which this check does not know"
        ));
    }
    let (cargo_args, runner_args) = match args.iter().position(|a| *a == "--") {
        Some(i) => (&args[..i], &args[i + 1..]),
        None => (args, &[][..]),
    };
    if let Some(flag) = unknown_flag(cargo_args, &help_text(root, "cargo", &[sub, "--help"])) {
        return Some(format!(
            "passes `{flag}`, which `cargo {sub}` does not take"
        ));
    }
    if !runner_args.is_empty() {
        let exe = std::env::current_exe().expect("a test knows its own binary");
        let help = help_text(root, &exe.to_string_lossy(), &["--help"]);
        if let Some(flag) = unknown_flag(runner_args, &help) {
            return Some(format!(
                "passes `{flag}` to the test harness, which does not take it"
            ));
        }
    }
    let after = |flag: &str| {
        cargo_args
            .iter()
            .position(|a| *a == flag)
            .and_then(|i| cargo_args.get(i + 1))
            .copied()
    };
    let package = match after("-p") {
        Some(name) => match workspace_packages(root).get(name) {
            Some(package) => Some(package),
            None => {
                return Some(format!("names the package `{name}`, which does not exist"));
            }
        },
        None => None,
    };
    if sub != "test" {
        return (!vars.is_empty()).then(|| "sets a variable no test reads".to_string());
    }
    let Some(package) = package else {
        return Some("is a `cargo test` without `-p <package>`".to_string());
    };
    let mut readers = rust_files(&root.join("crates/kernel-test-common/src"));
    if let Some(target) = after("--test") {
        let Some(file) = package.tests.get(target) else {
            return Some(format!(
                "names the test target `{target}`, which does not exist"
            ));
        };
        readers.push(file.clone());
    } else if let Some(filter) = after("--lib") {
        let sources = rust_files(&package.dir.join("src"));
        let declared = sources.iter().any(|f| {
            f.file_stem().is_some_and(|s| s == filter)
                || fs::read_to_string(f).is_ok_and(|t| {
                    t.lines().any(|l| {
                        let l = l.trim();
                        l.starts_with("mod ") && l.contains(&format!("mod {filter};"))
                    })
                })
        });
        if !declared {
            return Some(format!(
                "filters on `{filter}`, which no module of the package is"
            ));
        }
        readers.extend(sources);
    } else {
        return Some("is a `cargo test` with neither `--test` nor `--lib`".to_string());
    }
    vars.iter()
        .find(|var| {
            !readers
                .iter()
                .any(|f| fs::read_to_string(f).is_ok_and(|t| t.contains(&format!("\"{var}\""))))
        })
        .map(|var| format!("sets `{var}`, which the test does not read"))
}

/// Why `git args` would not run as written, if it would not.
fn check_git(root: &Path, args: &[&str]) -> Option<String> {
    let Some(&sub) = args.first() else {
        return Some("is `git` with no subcommand".to_string());
    };
    const GIT: &[&str] = &["checkout", "fetch", "merge"];
    if !GIT.contains(&sub) {
        return Some(format!("uses `git {sub}`, which this check does not know"));
    }
    let options = match args.iter().position(|a| *a == "--") {
        Some(i) => &args[..i],
        None => args,
    };
    unknown_flag(options, &help_text(root, "git", &[sub, "-h"]))
        .map(|flag| format!("passes `{flag}`, which `git {sub}` does not take"))
}

/// Checks the section "When you merge `main`" of `AGENTS.md`: it exists,
/// its table has rows, each `generated` row names a command, every command
/// it names would run as written ([`check_command`]), and every path it names
/// exists.
pub fn check_merge_section(root: &Path, text: &str) -> Vec<String> {
    let Some(start) = text.find(MERGE_SECTION) else {
        return vec![format!("AGENTS.md has no `{MERGE_SECTION}` section")];
    };
    let body = &text[start + MERGE_SECTION.len()..];
    let body = &body[..body.find("\n## ").unwrap_or(body.len())];
    let first_line = text[..start].lines().count() + 1;
    let mut problems = Vec::new();
    let mut rows = 0;
    for (n, line) in body.lines().enumerate() {
        let at = |token: &str, why: &str| format!("AGENTS.md:{}: `{token}` {why}", first_line + n);
        let (spans, _) = split_code(line);
        let is_command = |s: &&String| {
            let w = s.split_whitespace().find(|w| !w.contains('='));
            w.is_some_and(|w| w == "cargo" || w.trim_start_matches("./").starts_with("scripts/"))
        };
        if line.starts_with("| `") {
            rows += 1;
            let kind = line.split('|').nth(2).unwrap_or("").trim();
            if kind == "generated" && !spans.iter().any(|s| is_command(&s)) {
                problems.push(at(line, "is a generated row that names no command"));
            }
        }
        for span in &spans {
            if let Some(why) = check_command(root, span) {
                problems.push(at(span, &why));
            }
            for word in span.split_whitespace() {
                if is_path_word(word) && !path_exists(&[root], Path::new(""), word) {
                    problems.push(at(word, "is not a path in the repository"));
                }
            }
        }
    }
    if rows < 5 {
        problems.push(format!(
            "AGENTS.md's `{MERGE_SECTION}` table has {rows} rows; it lists the shared files"
        ));
    }
    problems
}
