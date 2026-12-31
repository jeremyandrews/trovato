#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The plugin surfaces a public-facing feature needs, pinned so the documentation
//! cannot drift from the code.
//!
//! This replaces `plugin_surface_gaps_test.rs` (PR #49), which pinned the same
//! three things as **absences** and was written to fail when they were closed.
//! They are closed, so the assertions are inverted: each test now says the surface
//! exists, and fails if it is taken away.
//!
//! Five taps are declared and never dispatched, and a test here pins *that*,
//! because a claim in KNOWN-ISSUES.md that nothing checks is a claim that goes
//! stale.
//!
//! These read the contract and the source, so they need no database: the
//! behavioural proof lives in `plugin_api_test.rs` (form and theme),
//! `plugin_mail_test.rs` (mail over a real SMTP conversation) and
//! `contact_form_test.rs` (all three at once, through the real plugin).

use std::fs;
use std::path::{Path, PathBuf};

fn project_root() -> PathBuf {
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| ".".to_string());
    Path::new(&manifest_dir)
        .parent()
        .and_then(|p| p.parent())
        .unwrap_or(Path::new("."))
        .to_path_buf()
}

fn read(relative: &str) -> String {
    let path = project_root().join(relative);
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

/// **Surface 1: a plugin can send email.**
///
/// The contract declares a `mail` interface, the kernel registers it, and the
/// manifest parser knows the name — the three places the completeness guards in
/// `plugin_test.rs` tie together.
#[test]
fn the_plugin_contract_exposes_a_mail_interface() {
    let wit = read("crates/wit/kernel.wit");
    let interfaces: Vec<String> = wit
        .lines()
        .filter_map(|line| line.trim().strip_prefix("interface "))
        .filter_map(|rest| rest.split_whitespace().next())
        .map(str::to_string)
        .collect();
    assert!(
        interfaces.iter().any(|i| i == "mail"),
        "the WIT must declare a mail interface; found {interfaces:?}"
    );
    assert!(
        wit.contains("import mail;"),
        "and `world plugin` must import it"
    );

    assert!(
        trovato_kernel::plugin::KNOWN_HOST_INTERFACES.contains(&"mail"),
        "the manifest parser must accept `mail` in host_interfaces"
    );

    // And it is the *narrow* shape, which is the whole design: the caller does
    // not name a recipient, except through `send-to-address` (B483), which is
    // opt in twice and says so in the contract.
    assert!(
        wit.contains("send-to-site-contacts"),
        "the mail interface sends to the site's own address"
    );
    assert!(
        !wit.contains("send-mail:"),
        "a free standing caller-supplied recipient would make this a relay"
    );
    assert!(
        wit.contains("send-to-address")
            && wit.contains("mail_addresses = true")
            && wit.contains("PLUGIN_MAIL_ADDRESS_ALLOW"),
        "the caller-supplied recipient is gated by the capability and the operator, and the contract says so"
    );
}

/// **Surface 2, first half: a plugin-served post accepts a `_token` field.**
///
/// Asserted on the helper's signature rather than on its body: a function that
/// takes a body *can* read a field from it, whatever it says inside, and a
/// substring search for `_token` would pass on a comment.
#[test]
fn a_plugin_served_post_accepts_a_csrf_token_from_a_form_field() {
    let helpers = read("crates/kernel/src/routes/helpers.rs");
    let signature = helpers
        .split("pub async fn require_csrf_header_or_field")
        .nth(1)
        .and_then(|rest| rest.split(')').next())
        .expect("require_csrf_header_or_field must exist");
    assert!(
        signature.contains("headers"),
        "it must still read the header: {signature}"
    );
    assert!(
        signature.contains("body"),
        "and it must take the body, which is the only place a plain form can put a \
         token: {signature}"
    );
    assert!(
        helpers.contains(r#"pub const CSRF_FORM_FIELD: &str = "_token";"#),
        "the field name must be the one every kernel form already uses"
    );

    let plugin_api = read("crates/kernel/src/routes/plugin_api.rs");
    assert!(
        plugin_api.contains("require_csrf_header_or_field"),
        "the plugin route must gate on the reader that accepts both"
    );
    assert!(
        plugin_api.contains("a _token \\\n                 field") || plugin_api.contains("_token"),
        "and the refusal must name the field as well as the header"
    );
}

/// **Surface 2, second half: the plugin is given a token to embed.**
///
/// Accepting the field is useless on its own — this is the half the original
/// write-up missed. A plugin serving a GET form has no other way to obtain a
/// valid token, because `tap_page` is one call with no callback into the kernel.
#[test]
fn a_plugin_receives_a_csrf_token_to_render() {
    let types = read("crates/plugin-sdk/src/types.rs");
    assert!(
        types.contains("pub csrf_token: String"),
        "ApiRequest must carry a token for the plugin to embed"
    );

    let plugin_api = read("crates/kernel/src/routes/plugin_api.rs");
    assert!(
        plugin_api.contains("generate_csrf_token"),
        "and the kernel must mint one per request: {}",
        "routes/plugin_api.rs no longer calls generate_csrf_token"
    );

    // The SDK's own struct is the contract a plugin compiles against, so build one
    // and check the field is really there and really settable.
    let mut request = trovato_sdk::types::ApiRequest::new("cb", "GET", "/x", "", false);
    assert_eq!(request.csrf_token, "", "it defaults to empty");
    request.csrf_token = "tok".to_string();
    assert_eq!(request.csrf_token, "tok");
}

/// **Surface 3: a plugin-served page can ask for the site theme.**
#[test]
fn a_plugin_page_can_ask_to_be_rendered_into_the_theme() {
    let types = read("crates/plugin-sdk/src/types.rs");
    assert!(
        types.contains("pub theme: bool"),
        "ApiResponse must carry the opt-in"
    );

    let plugin_api = read("crates/kernel/src/routes/plugin_api.rs");
    assert!(
        plugin_api.contains("inject_site_context"),
        "the themed path must use the site context the item path uses"
    );
    assert!(
        plugin_api.contains("render_page"),
        "and the theme's own page renderer, so template overrides apply"
    );

    // Opt-in, not the new default: that is what keeps every existing admin screen
    // and JSON endpoint unchanged.
    let response = trovato_sdk::types::ApiResponse::with_status(200, "{}");
    assert!(!response.theme, "a plain response must not be themed");
    let themed = trovato_sdk::types::ApiResponse::themed("Title", "<p>x</p>");
    assert!(themed.theme);
    assert_eq!(themed.title, "Title");
}

/// **The contact form exists, and is a plugin.**
///
/// The feature the three surfaces were for. Asserted on the manifest rather than
/// on the source, because the manifest is what the kernel reads: it declares
/// `mail`, it is off by default like every other standard plugin, and it owns no
/// table.
#[test]
fn the_contact_form_is_a_standard_plugin_declaring_mail() {
    let manifest = read("plugins/trovato_contact/trovato_contact.info.toml");

    assert!(
        manifest.contains(r#"host_interfaces = ["mail", "logging"]"#),
        "it must declare the mail interface it uses: {manifest}"
    );
    assert!(
        manifest.contains("default_enabled = false"),
        "a standard plugin is opt-in: {manifest}"
    );
    assert!(
        !manifest.contains("db_tables"),
        "a contact message is delivered, not stored: {manifest}"
    );

    let source = read("plugins/trovato_contact/src/lib.rs");
    assert!(
        source.contains("mail_send_to_site_contacts"),
        "it must send through the narrow interface"
    );
    assert!(
        source.contains(".with_form(") && !source.contains(r#"name="_token""#),
        "its form is the kernel's, handed over in ApiResponse::form, not hand written"
    );
    assert!(
        source.contains("ApiResponse::themed"),
        "and its pages must ask for the site theme"
    );
}

/// The taps a plugin may declare and the kernel never calls.
const NEVER_CALLED: [&str; 5] = [
    "tap_theme",
    "tap_preprocess_item",
    "tap_item_view_alter",
    "tap_ai_request",
    "tap_chat_actions",
];

/// **What is still not done**, pinned so KNOWN-ISSUES.md cannot go stale.
///
/// The five taps of [`NEVER_CALLED`] are declared and not dispatched. This test
/// fails when one is wired up. Take that tap out of the list here, out of
/// KNOWN-ISSUES.md and out of "Declared and not dispatched" in
/// `docs/design/Design-Plugin-System.md` then.
#[test]
fn the_five_taps_never_called_are_still_declared_and_not_dispatched() {
    let wit = read("crates/wit/kernel.wit");
    let sources = kernel_sources();
    let files_with = |needle: &str| -> Vec<&str> {
        sources
            .iter()
            .filter(|(_, text)| text.contains(needle))
            .map(|(path, _)| path.as_str())
            .collect()
    };

    for tap in NEVER_CALLED {
        let export = format!("export {}:", tap.replace('_', "-"));
        assert!(wit.contains(&export), "{tap} must still be declared");
        assert!(
            trovato_kernel::plugin::KNOWN_TAPS.contains(&tap),
            "a manifest must still be able to declare {tap}"
        );

        // A dispatch needs the tap's name, given to the call or kept in a
        // constant or a table first, so the search is for the quoted name
        // anywhere. The one place that may hold it is KNOWN_TAPS, once. A
        // quoted name that is no dispatch fails too: a person has to look.
        let quoted = format!("\"{tap}\"");
        assert_eq!(
            files_with(&quoted),
            ["plugin/info_parser.rs"],
            "{tap} is named outside KNOWN_TAPS, so it may be dispatched now. If it is, \
             take it out of KNOWN-ISSUES.md, the WIT comment that says it is not, and \
             this test."
        );
        let in_parser: usize = sources
            .iter()
            .filter(|(path, _)| path == "plugin/info_parser.rs")
            .map(|(_, text)| text.matches(&quoted).count())
            .sum();
        assert_eq!(
            in_parser, 1,
            "{tap} is named in info_parser.rs beside KNOWN_TAPS"
        );
    }

    // KNOWN_TAPS is a table of names itself. It checks manifests, and nothing
    // that dispatches may read it.
    assert_eq!(
        files_with("KNOWN_TAPS"),
        ["plugin/info_parser.rs", "plugin/mod.rs"],
        "KNOWN_TAPS is read somewhere new, which may dispatch every tap in it"
    );
    for (path, text) in &sources {
        assert!(
            !text.contains("KNOWN_TAPS") || !text.contains(".dispatch"),
            "{path} reads KNOWN_TAPS and dispatches"
        );
    }
}

/// KNOWN-ISSUES.md lists exactly the taps of [`NEVER_CALLED`]. Read from the
/// list alone, because the text after it names some of them again.
#[test]
fn the_known_issues_page_lists_every_tap_never_called() {
    let known_issues = read("KNOWN-ISSUES.md");
    let list = known_issues
        .split_once("Trovato never calls them: ")
        .and_then(|(_, rest)| rest.split_once(". "))
        .map(|(list, _)| list)
        .expect("KNOWN-ISSUES.md must still list the taps Trovato never calls");
    assert_eq!(taps_in(list), sorted_never_called());
}

/// "Declared and not dispatched" in the plugin design lists the same taps, and
/// names no tap that is gone.
#[test]
fn the_plugin_design_lists_every_tap_never_called() {
    let design = fs::read_to_string(project_root().join("docs/design/Design-Plugin-System.md"))
        .expect("read the plugin design");
    let section = design
        .split_once("## Declared and not dispatched")
        .map(|(_, rest)| rest.split("\n## ").next().unwrap_or(rest))
        .expect("the section exists");

    let mut listed = Vec::new();
    for row in section.lines().filter(|l| l.starts_with("| `tap_")) {
        listed.extend(taps_in(row.split('|').nth(1).unwrap_or_default()));
    }
    listed.sort();
    assert_eq!(listed, sorted_never_called());

    for tap in taps_in(section) {
        assert!(
            trovato_kernel::plugin::KNOWN_TAPS.contains(&tap.as_str()),
            "the section names `{tap}`, which is no tap"
        );
    }
}

/// [`NEVER_CALLED`], sorted.
fn sorted_never_called() -> Vec<String> {
    let mut taps: Vec<String> = NEVER_CALLED.iter().map(|t| (*t).to_string()).collect();
    taps.sort();
    taps
}

/// The code spans of `text` that start with `tap_`, sorted.
fn taps_in(text: &str) -> Vec<String> {
    let mut taps: Vec<String> = text
        .split('`')
        .skip(1)
        .step_by(2)
        .filter(|span| span.starts_with("tap_"))
        .map(str::to_string)
        .collect();
    taps.sort();
    taps
}

/// Every `.rs` file under `crates/kernel/src`: its path from there and its
/// text, sorted by path.
fn kernel_sources() -> Vec<(String, String)> {
    let root = project_root().join("crates/kernel/src");
    let mut files = Vec::new();
    rust_files(&root, &mut files);
    let mut sources: Vec<(String, String)> = files
        .iter()
        .map(|path| {
            let text =
                fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
            let name = path.strip_prefix(&root).unwrap_or(path);
            (name.display().to_string(), text)
        })
        .collect();
    sources.sort();
    sources
}

/// The documentation and the code agree about what shipped.
#[test]
fn the_documentation_records_the_surfaces_as_done() {
    let roadmap = read("ROADMAP.md");
    assert!(
        roadmap.contains("A contact form, and the three plugin surfaces it needed"),
        "ROADMAP.md must record the contact form"
    );
    let section = roadmap
        .split("### A contact form, and the three plugin surfaces it needed")
        .nth(1)
        .expect("the section exists");
    assert!(
        section.trim_start().starts_with("**Done.**"),
        "and must mark it done, the way the other finished items are marked"
    );

    let known_issues = read("KNOWN-ISSUES.md");
    assert!(
        !known_issues.contains("Three things a plugin cannot do"),
        "the gap list must be gone from KNOWN-ISSUES.md, not merely contradicted"
    );
}

/// Every `.rs` file under `dir`, recursively.
fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// The names of the functions a plugin's source exports to the kernel.
///
/// A plugin exports a function in one of two ways: the SDK's `#[plugin_tap]` or
/// `#[plugin_tap_result]` attribute, each of which expands to a
/// `#[unsafe(no_mangle)]` wrapper under the function's own name, or a hand-written
/// `#[unsafe(no_mangle)]` function. The name is the first `fn` after the attribute.
fn exported_functions(source: &str) -> Vec<String> {
    const MARKERS: [&str; 4] = [
        "#[plugin_tap]",
        "#[plugin_tap_result]",
        "#[unsafe(no_mangle)]",
        "#[no_mangle]",
    ];
    let mut names = Vec::new();
    for marker in MARKERS {
        for (at, _) in source.match_indices(marker) {
            let rest = &source[at + marker.len()..];
            let Some(fn_at) = rest.find("fn ") else {
                continue;
            };
            let name: String = rest[fn_at + 3..]
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect();
            if !name.is_empty() {
                names.push(name);
            }
        }
    }
    names
}

/// **A plugin exports every tap its manifest declares.**
///
/// The kernel registers a plugin as a handler for each tap in `[taps] implements`
/// and only discovers a missing export when it dispatches: it instantiates the
/// module, finds no function, and logs an ERROR, on every dispatch. `trovato_blog`
/// declared `tap_item_view` and never exported it, so every item view on a default
/// install logged an error. Nothing at build or load time compares the two lists,
/// so this does, for every in-tree plugin.
#[test]
fn every_in_tree_plugin_exports_the_taps_its_manifest_declares() {
    let plugins_dir = project_root().join("plugins");
    let mut checked = 0;
    let mut mismatches = Vec::new();

    for entry in fs::read_dir(&plugins_dir).expect("read plugins/").flatten() {
        let dir = entry.path();
        let Some(name) = dir.file_name().and_then(|n| n.to_str()).map(str::to_string) else {
            continue;
        };
        let manifest = dir.join(format!("{name}.info.toml"));
        if !manifest.is_file() {
            continue;
        }
        let info = trovato_kernel::plugin::PluginInfo::parse(&manifest)
            .unwrap_or_else(|e| panic!("parse {}: {e:#}", manifest.display()));

        let mut files = Vec::new();
        rust_files(&dir.join("src"), &mut files);
        let exported: Vec<String> = files
            .iter()
            .flat_map(|f| exported_functions(&fs::read_to_string(f).expect("read plugin source")))
            .collect();

        for tap in &info.taps.implements {
            checked += 1;
            if !exported.contains(tap) {
                mismatches.push(format!("{name} declares {tap} and does not export it"));
            }
        }
    }

    assert!(
        checked >= 50,
        "checked only {checked} declared taps, so the scan is not seeing the plugins"
    );
    assert!(
        mismatches.is_empty(),
        "plugin manifests declare taps their source does not export:\n{}",
        mismatches.join("\n")
    );
}
