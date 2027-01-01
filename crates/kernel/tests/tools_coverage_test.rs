#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! The admin coverage guard (B419h, B624a): every state changing handler
//! outside `/api/` performs its change through `tools::invoke`, or is on the
//! reviewed allowlist (`trovato_kernel::tools::surface_allowlist::ROUTES_ALLOWED`),
//! or is one of the handlers that predate the rule, each a line of
//! `tests/tools_coverage_pending.txt`.
//!
//! **Adding an admin write?** Put it on the invoker before you write the
//! handler: declare a tool for just that action and call it from the handler
//! through `routes::web_tool::run`. The recipe is "Adding an admin write" in
//! `docs/design/tools-coverage.md`; `admin_field_access::save` and its tool
//! `field_access_set` (`tools/content_type_ops.rs`) are the worked example. The
//! pending list never gains a line: a handler that is not on it fails here, and
//! `ci-check-pending-list` (crates/ci-tools) fails a change that adds a line.
//! A converted or removed handler's line goes: the guard fails until it is
//! deleted, and `UPDATE_TOOLS_COVERAGE=1` deletes it (it never adds one).
//!
//! The axum router cannot be asked for its routes, so the guard reads the
//! source: every `.route(path, post(handler))` (and the `/user` account route
//! tables) in `src/routes/` and `main.rs`. A handler is *covered* when it, or a
//! function of the same file it calls, names `tools::invoke` or the web tool
//! helper (`web_tool::`), and none of those functions writes through a
//! service itself. `docs/design/tools-coverage.md` holds the table this test
//! generates; `UPDATE_TOOLS_COVERAGE=1 cargo test -p trovato-kernel --test
//! tools_coverage_test` rewrites it.
//!
//! No database.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use trovato_kernel::tools::registry;
use trovato_kernel::tools::surface_allowlist::ROUTES_ALLOWED;

/// The handlers that predate the rule and are not on the invoker yet, one
/// `METHOD path file::handler` line each, sorted by path and method. The file
/// only loses lines: see the module docs.
const PENDING_LIST: &str = "tests/tools_coverage_pending.txt";

/// Where an agent adding an admin write reads how to put it on the invoker.
const RECIPE: &str = "docs/design/tools-coverage.md, section \"Adding an admin write\"";

/// The domain order the prompts that follow take (also written in
/// `docs/design/tools-coverage.md`).
const DOMAINS: &[&str] = &[
    "items",
    "content types and fields",
    "categories, tags, menus, aliases, redirects",
    "comments",
    "users, roles, permissions, tokens, OAuth clients",
    "files and media",
    "gather, text formats, languages and translations",
    "stage, workflow, configuration, appearance",
    "search, queue, timers, plugins",
    "sign in, installer and plumbing",
];

/// The row that stands for every plugin page route.
const PLUGIN_ROUTES: &str = "/{plugin page route}";

const METHODS: &[&str] = &["post", "put", "delete", "patch"];

/// Service calls that write items. A covered handler (or a function it calls
/// in its own file) names none of them: the write is the tool's.
const DIRECT_WRITES: &[&str] = &[
    "items().create_retained(",
    "items().create_addressed(",
    "items().create_with_media(",
    "items().update(",
    "items().update_moderated_in(",
    "items().update_addressed(",
    "items().update_with_media(",
    "items().delete(",
    "items().revert_to_revision(",
    "items().delete_revision(",
    "items().clone_item_localized(",
    "items().set_retention(",
    "items().set_comment_mode(",
];

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Entry {
    domain: usize,
    path: String,
    method: String,
    file: String,
    handler: String,
    tools: Vec<String>,
    status: Status,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Status {
    Covered,
    Allowed(String),
    Pending,
}

fn manifest() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn production(source: &str) -> &str {
    source.split("#[cfg(test)]").next().unwrap_or(source)
}

/// The text inside the balanced `open`/`close` that starts at `start` (which
/// is the index of the opener), and the index after the closer.
fn balanced(text: &str, start: usize, open: u8, close: u8) -> Option<(&str, usize)> {
    let bytes = text.as_bytes();
    let mut depth = 0usize;
    let mut i = start;
    let mut in_str = false;
    while i < bytes.len() {
        let b = bytes[i];
        if in_str {
            if b == b'\\' {
                i += 1;
            } else if b == b'"' {
                in_str = false;
            }
        } else if b == b'"' {
            in_str = true;
        } else if b == b'\'' && i + 2 < bytes.len() && bytes[i + 2] == b'\'' {
            i += 2;
        } else if b == open {
            depth += 1;
        } else if b == close {
            depth -= 1;
            if depth == 0 {
                return Some((&text[start + 1..i], i + 1));
            }
        }
        i += 1;
    }
    None
}

/// Split at the first comma outside any bracket or string.
fn split_first_arg(text: &str) -> (&str, &str) {
    let bytes = text.as_bytes();
    let (mut depth, mut in_str) = (0i32, false);
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if in_str {
            if b == b'\\' {
                i += 1;
            } else if b == b'"' {
                in_str = false;
            }
        } else {
            match b {
                b'"' => in_str = true,
                b'(' | b'[' | b'{' => depth += 1,
                b')' | b']' | b'}' => depth -= 1,
                b',' if depth == 0 => return (&text[..i], &text[i + 1..]),
                _ => {}
            }
        }
        i += 1;
    }
    (text, "")
}

/// The `const NAME: &str` of every routes file, for a path built from another
/// module's constant.
fn global_constants() -> BTreeMap<String, String> {
    let mut all = BTreeMap::new();
    for entry in std::fs::read_dir(manifest().join("src/routes")).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|e| e == "rs") {
            let source = std::fs::read_to_string(&path).unwrap();
            all.extend(constants(production(&source)));
        }
    }
    all
}

fn constants(source: &str) -> BTreeMap<String, String> {
    let mut found = BTreeMap::new();
    for line in source.lines() {
        let line = line.trim();
        let rest = line
            .strip_prefix("pub(crate) const ")
            .or_else(|| line.strip_prefix("pub const "))
            .or_else(|| line.strip_prefix("const "));
        let Some(rest) = rest else { continue };
        let Some((name, value)) = rest.split_once(": &str = ") else {
            continue;
        };
        if let Some(value) = value.strip_prefix('"')
            && let Some(end) = value.find('"')
        {
            found.insert(name.to_string(), value[..end].to_string());
        }
    }
    found
}

/// The served path a route's path expression names.
fn resolve_path(expr: &str, consts: &BTreeMap<String, String>) -> String {
    let expr = expr.trim().trim_start_matches('&').trim();
    let literal = if let Some(rest) = expr.strip_prefix("format!(") {
        let rest = rest.trim_end_matches(')').trim();
        rest.split_once(',').map_or(rest, |(first, _)| first).trim()
    } else {
        expr
    };
    if let Some(inner) = literal.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        let mut path = inner.replace("{{", "\u{1}").replace("}}", "\u{2}");
        for (name, value) in consts {
            path = path.replace(&format!("{{{name}}}"), value);
        }
        return path.replace('\u{1}', "{").replace('\u{2}', "}");
    }
    consts
        .get(literal.rsplit("::").next().unwrap_or(literal))
        .cloned()
        .unwrap_or_else(|| format!("?{literal}"))
}

/// `(method, handler name)` for each non GET method router in `expr`.
fn method_handlers(expr: &str) -> Vec<(String, String)> {
    let bytes = expr.as_bytes();
    let mut found = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_alphabetic() || bytes[i] == b'_' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let ident = &expr[start..i];
            if i < bytes.len() && bytes[i] == b'(' {
                let Some((args, after)) = balanced(expr, i, b'(', b')') else {
                    break;
                };
                if METHODS.contains(&ident) {
                    found.push((ident.to_uppercase(), handler_name(args)));
                }
                i = after;
            }
        } else {
            i += 1;
        }
    }
    found
}

/// The function a handler argument names: a path, or for a closure the first
/// function it calls.
fn handler_name(args: &str) -> String {
    let args = args.trim();
    if args.starts_with("move |") || args.starts_with('|') {
        let body = args
            .rsplit_once('|')
            .map_or(args, |(_, b)| b)
            .trim()
            .trim_start_matches('{')
            .trim();
        let name: String = body
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == ':')
            .collect();
        return name;
    }
    let first = split_first_arg(args).0;
    let name: String = first
        .trim()
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == ':')
        .collect();
    name
}

struct RawRoute {
    file: String,
    path: String,
    method: String,
    handler: String,
}

fn scan_file(file: &str, source: &str, out: &mut Vec<RawRoute>) {
    let source = production(source);
    let mut consts = global_constants();
    consts.extend(constants(source));
    let mut from = 0;
    while let Some(at) = source[from..].find(".route(") {
        let open = from + at + ".route".len();
        let Some((inner, after)) = balanced(source, open, b'(', b')') else {
            break;
        };
        from = after;
        let (path_expr, methods) = split_first_arg(inner);
        if path_expr.contains("Method::") {
            // `ApiRoutes::route(method, path, ..)`: a route under `/api/`.
            continue;
        }
        let path = resolve_path(path_expr, &consts);
        for (method, handler) in method_handlers(methods) {
            out.push(RawRoute {
                file: file.to_string(),
                path: path.clone(),
                method,
                handler,
            });
        }
    }
    let mut from = 0;
    while let Some(at) = source[from..].find("AccountRoute {") {
        let open = from + at + "AccountRoute ".len();
        let Some((inner, after)) = balanced(source, open, b'{', b'}') else {
            break;
        };
        from = after;
        let Some(path_at) = inner.find("path:") else {
            continue;
        };
        let (path_expr, _) = split_first_arg(&inner[path_at + 5..]);
        let path = resolve_path(path_expr, &consts);
        let Some(methods_at) = inner.find("methods:") else {
            continue;
        };
        for (method, handler) in method_handlers(&inner[methods_at + 8..]) {
            out.push(RawRoute {
                file: file.to_string(),
                path: path.clone(),
                method,
                handler,
            });
        }
    }
}

/// The text of `fn name` in `source`, to its closing brace at column 0 (or
/// the end of the production source).
fn function_body<'a>(source: &'a str, name: &str) -> Option<&'a str> {
    for prefix in ["async fn ", "fn "] {
        let needle = format!("{prefix}{name}");
        let mut from = 0;
        while let Some(at) = source[from..].find(&needle) {
            let start = from + at;
            from = start + needle.len();
            let next = source[from..].chars().next();
            if !matches!(next, Some('(' | '<')) {
                continue;
            }
            let line_start = source[..start].rfind('\n').map_or(0, |i| i + 1);
            let before = source[line_start..start].trim();
            if !(before.is_empty()
                || before == "pub"
                || before == "pub(crate)"
                || before == "pub(super)")
            {
                continue;
            }
            let end = source[start..]
                .find("\n}\n")
                .map_or(source.len(), |e| start + e + 3);
            return Some(&source[start..end]);
        }
    }
    None
}

/// The function names a body calls that this file defines.
fn callees<'a>(body: &str, defined: &'a BTreeSet<String>) -> Vec<&'a str> {
    defined
        .iter()
        .filter(|name| {
            let mut from = 0;
            while let Some(at) = body[from..].find(name.as_str()) {
                let start = from + at;
                let end = start + name.len();
                let before = body[..start].chars().next_back();
                let after = body[end..].chars().next();
                let boundary_before = before.is_none_or(|c| !(c.is_alphanumeric() || c == '_'));
                if boundary_before && matches!(after, Some('(' | ':')) {
                    return true;
                }
                from = end;
            }
            false
        })
        .map(String::as_str)
        .collect()
}

fn defined_functions(source: &str) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    for line in source.lines() {
        let line = line.trim_start();
        let line = line
            .strip_prefix("pub(crate) ")
            .or_else(|| line.strip_prefix("pub(super) "))
            .or_else(|| line.strip_prefix("pub "))
            .unwrap_or(line);
        let line = line.strip_prefix("async ").unwrap_or(line);
        if let Some(rest) = line.strip_prefix("fn ") {
            let name: String = rest
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect();
            if !name.is_empty() {
                names.insert(name);
            }
        }
    }
    names
}

/// `body` without its comments: `//` to the end of the line, and `/* */`
/// (nested) with its line breaks kept, wherever they start outside a string or
/// character literal. Literals stay whole, so a quoted tool name still counts.
fn code_lines(body: &str) -> String {
    let chars: Vec<char> = body.chars().collect();
    let at = |i: usize| chars.get(i).copied();
    let mut out = String::with_capacity(body.len());
    let mut i = 0;
    while let Some(c) = at(i) {
        match (c, at(i + 1)) {
            ('/', Some('/')) => {
                while at(i).is_some_and(|c| c != '\n') {
                    i += 1;
                }
            }
            ('/', Some('*')) => {
                let mut depth = 0usize;
                while let Some(c) = at(i) {
                    if c == '/' && at(i + 1) == Some('*') {
                        depth += 1;
                        i += 2;
                    } else if c == '*' && at(i + 1) == Some('/') {
                        depth -= 1;
                        i += 2;
                        if depth == 0 {
                            break;
                        }
                    } else {
                        if c == '\n' {
                            out.push('\n');
                        }
                        i += 1;
                    }
                }
            }
            ('"', _) => {
                // A raw string `r#"…"#` ends at a quote and as many hashes as
                // opened it; any other string at an unescaped quote.
                let hashes = out.chars().rev().take_while(|c| *c == '#').count();
                let raw = out.chars().rev().nth(hashes) == Some('r');
                out.push('"');
                i += 1;
                while let Some(c) = at(i) {
                    out.push(c);
                    i += 1;
                    if !raw && c == '\\' {
                        if let Some(escaped) = at(i) {
                            out.push(escaped);
                            i += 1;
                        }
                    } else if c == '"' && (!raw || (0..hashes).all(|k| at(i + k) == Some('#'))) {
                        break;
                    }
                }
            }
            ('\'', next) => {
                // A character literal (`'"'`, `'\''`), or a lifetime, which
                // has no closing quote.
                let end = if next == Some('\\') {
                    (i + 3..chars.len()).find(|&j| at(j) == Some('\''))
                } else if at(i + 2) == Some('\'') {
                    Some(i + 2)
                } else {
                    None
                };
                let end = end.unwrap_or(i);
                out.extend(&chars[i..=end]);
                i = end + 1;
            }
            _ => {
                out.push(c);
                i += 1;
            }
        }
    }
    out
}

/// Whether `text` names the tool `tool` through its name constant, the tool's
/// name in capitals (`FIELD_ACCESS_SET` for `field_access_set`), as a whole
/// word.
fn names_constant(text: &str, tool: &str) -> bool {
    let constant = tool.to_uppercase();
    let word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
    text.match_indices(&constant).any(|(at, _)| {
        !word(text[..at].chars().next_back()) && !word(text[at + constant.len()..].chars().next())
    })
}

/// A handler's own text and that of every function of its file it reaches.
fn reachable(source: &str, handler: &str) -> String {
    let defined = defined_functions(source);
    let mut seen = BTreeSet::new();
    let mut queue = vec![handler.to_string()];
    let mut text = String::new();
    while let Some(name) = queue.pop() {
        if !seen.insert(name.clone()) {
            continue;
        }
        let Some(body) = function_body(source, &name) else {
            continue;
        };
        // A comment that names `web_tool::` puts nothing on the invoker.
        let body = code_lines(body);
        text.push_str(&body);
        text.push('\n');
        for callee in callees(&body, &defined) {
            queue.push(callee.to_string());
        }
    }
    text
}

fn domain_of(path: &str) -> usize {
    const CAT: &str = "categories, tags, menus, aliases, redirects";
    const USERS: &str = "users, roles, permissions, tokens, OAuth clients";
    const GATHER: &str = "gather, text formats, languages and translations";
    const CONFIG: &str = "stage, workflow, configuration, appearance";
    const SEARCH: &str = "search, queue, timers, plugins";
    let rules: &[(&str, &str)] = &[
        ("/translate/", GATHER),
        ("/admin/content/comments", "comments"),
        ("/comment/", "comments"),
        ("/admin/content/files", "files and media"),
        ("/item/", "items"),
        ("/admin/content", "items"),
        ("/admin/structure/types", "content types and fields"),
        ("/admin/structure/record-types", "content types and fields"),
        ("/admin/structure/categories", CAT),
        ("/admin/structure/tags", CAT),
        ("/admin/structure/menus", CAT),
        ("/admin/structure/aliases", CAT),
        ("/admin/structure/redirects", CAT),
        ("/admin/config/aliases", CAT),
        ("/admin/config/redirects", CAT),
        ("/admin/config/pathauto", CAT),
        ("/admin/config/webhooks", CONFIG),
        ("{base}", CAT),
        ("/admin/structure/tiles", CONFIG),
        ("/admin/structure/stages", CONFIG),
        ("/admin/people", USERS),
        ("/admin/users", USERS),
        ("/admin/config/people", USERS),
        ("/user/recovery-codes", USERS),
        ("/user/login", "sign in, installer and plumbing"),
        ("/user/register", "sign in, installer and plumbing"),
        ("/user/logout", "sign in, installer and plumbing"),
        ("/user/password-reset", "sign in, installer and plumbing"),
        ("/user/recover", "sign in, installer and plumbing"),
        ("/user/webauthn", "sign in, installer and plumbing"),
        ("/user", USERS),
        ("/file", "files and media"),
        ("/admin/config/media", "files and media"),
        ("/admin/gather", GATHER),
        ("/admin/config/formats", GATHER),
        ("/admin/config/languages", GATHER),
        ("/admin/config/search", SEARCH),
        ("/admin/reports/page-not-found", CONFIG),
        ("/admin/reports", SEARCH),
        ("/admin/plugins", SEARCH),
        ("/admin/network", SEARCH),
        ("/admin/system/ai", CONFIG),
        ("/admin/stage", CONFIG),
        ("/admin/proposals", CONFIG),
        ("/admin/appearance", CONFIG),
        ("/admin/preferences", CONFIG),
        ("/admin/config", CONFIG),
        ("/admin/embed", CONFIG),
        ("/admin/recovery", CONFIG),
    ];
    let name = rules
        .iter()
        .find(|(prefix, _)| {
            if *prefix == "/translate/" {
                path.contains(prefix)
            } else {
                path.starts_with(prefix)
            }
        })
        .map_or("sign in, installer and plumbing", |(_, d)| *d);
    DOMAINS.iter().position(|d| *d == name).unwrap()
}

/// Every state changing handler. The source is scanned once, for all the tests: a
/// scan is seconds, and none of them changes what it reads.
fn entries() -> &'static [Entry] {
    static ENTRIES: std::sync::LazyLock<Vec<Entry>> = std::sync::LazyLock::new(scan);
    &ENTRIES
}

fn scan() -> Vec<Entry> {
    let routes_dir = manifest().join("src/routes");
    let mut files: Vec<(String, String)> = Vec::new();
    for entry in std::fs::read_dir(&routes_dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|e| e == "rs") {
            files.push((
                path.file_name().unwrap().to_string_lossy().to_string(),
                std::fs::read_to_string(&path).unwrap(),
            ));
        }
    }
    files.push((
        "main.rs".to_string(),
        std::fs::read_to_string(manifest().join("src/main.rs")).unwrap(),
    ));
    files.sort();

    let mut raw = Vec::new();
    for (name, source) in &files {
        scan_file(name, source, &mut raw);
    }
    let allowed: BTreeMap<(&str, &str), &str> = ROUTES_ALLOWED
        .iter()
        .map(|(m, p, r)| ((*m, *p), *r))
        .collect();
    let tool_names: Vec<String> = registry().names().iter().map(|s| s.to_string()).collect();

    let mut out = BTreeSet::new();
    for route in raw {
        if route.path.starts_with("/api/") {
            continue;
        }
        // The handler's file: the module it is named through, or its own, or
        // the first that defines it.
        let mut segments: Vec<&str> = route.handler.split("::").collect();
        let function = segments.pop().unwrap_or("").to_string();
        let hint = segments.last().map(|m| format!("{m}.rs"));
        let own = files.iter().find(|(n, _)| *n == route.file).unwrap();
        let defines = |s: &str| function_body(production(s), &function).is_some();
        let found = hint
            .as_ref()
            .and_then(|h| files.iter().find(|(n, s)| n == h && defines(s)))
            .or_else(|| Some(own).filter(|(_, s)| defines(s)))
            .or_else(|| files.iter().find(|(_, s)| defines(s)))
            .unwrap_or(own);
        let (file, source) = (&found.0, production(&found.1));
        let route = RawRoute {
            handler: function,
            ..route
        };
        let text = reachable(source, &route.handler);
        let covered = text.contains("tools::invoke") || text.contains("web_tool::");
        let status =
            if let Some(reason) = allowed.get(&(route.method.as_str(), route.path.as_str())) {
                Status::Allowed((*reason).to_string())
            } else if covered {
                Status::Covered
            } else {
                Status::Pending
            };
        let mut tools: Vec<String> = tool_names
            .iter()
            .filter(|t| text.contains(&format!("\"{t}\"")) || names_constant(&text, t))
            .cloned()
            .collect();
        tools.sort();
        if status != Status::Covered {
            tools.clear();
        }
        out.insert(Entry {
            domain: domain_of(&route.path),
            path: route.path,
            method: route.method,
            file: file.clone(),
            handler: route.handler,
            tools,
            status,
        });
    }
    // Plugin page routes are declared at run time (`tap_menu`, `handler_type = "route"`),
    // so no source line names them: one row stands for all of them.
    let plugin_status = allowed
        .get(&("ANY", PLUGIN_ROUTES))
        .map_or(Status::Pending, |r| Status::Allowed((*r).to_string()));
    out.insert(Entry {
        domain: domain_of("/admin/plugins"),
        path: PLUGIN_ROUTES.to_string(),
        method: "ANY".to_string(),
        file: "plugin_api.rs".to_string(),
        handler: "tap_page".to_string(),
        tools: Vec::new(),
        status: plugin_status,
    });
    out.into_iter().collect()
}

fn table(entries: &[Entry]) -> String {
    let mut text = String::from(
        "| Domain | Method | Path | Handler | Tool |\n| --- | --- | --- | --- | --- |\n",
    );
    for e in entries {
        let tool = match &e.status {
            Status::Covered if e.tools.is_empty() => "(invoker)".to_string(),
            Status::Covered => e
                .tools
                .iter()
                .map(|t| format!("`{t}`"))
                .collect::<Vec<_>>()
                .join(", "),
            Status::Allowed(reason) => format!("allowlisted: {reason}"),
            Status::Pending => "pending".to_string(),
        };
        text.push_str(&format!(
            "| {} | {} | `{}` | `{}::{}` | {} |\n",
            DOMAINS[e.domain],
            e.method,
            e.path,
            e.file.trim_end_matches(".rs"),
            e.handler,
            tool
        ));
    }
    text
}

const BEGIN: &str = "<!-- BEGIN GENERATED: tools coverage -->";
const END: &str = "<!-- END GENERATED: tools coverage -->";

fn coverage_doc() -> PathBuf {
    manifest().join("../../docs/design/tools-coverage.md")
}

fn pending_by_domain(entries: &[Entry]) -> BTreeMap<&'static str, usize> {
    let mut by = BTreeMap::new();
    for e in entries.iter().filter(|e| e.status == Status::Pending) {
        *by.entry(DOMAINS[e.domain]).or_insert(0) += 1;
    }
    by
}

/// The pending list's line for a handler.
fn pending_line(e: &Entry) -> String {
    format!(
        "{} {} {}::{}",
        e.method,
        e.path,
        e.file.trim_end_matches(".rs"),
        e.handler
    )
}

fn pending_list_path() -> PathBuf {
    manifest().join(PENDING_LIST)
}

/// The list's file: its comment header (lines that start with `#`, and blank
/// lines), and its handler lines in file order.
fn read_pending_list() -> (Vec<String>, Vec<String>) {
    let path = pending_list_path();
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{} cannot be read: {e}", path.display()));
    let (mut header, mut lines) = (Vec::new(), Vec::new());
    for line in text.lines() {
        if lines.is_empty() && (line.starts_with('#') || line.trim().is_empty()) {
            header.push(line.to_string());
        } else {
            lines.push(line.to_string());
        }
    }
    (header, lines)
}

/// The order the list is kept in: by path, then method, then handler.
fn list_order(line: &str) -> (String, String, String) {
    let mut parts = line.splitn(2, ' ');
    let method = parts.next().unwrap_or("").to_string();
    let rest = parts.next().unwrap_or("");
    let (path, handler) = rest.rsplit_once(' ').unwrap_or((rest, ""));
    (path.to_string(), method, handler.to_string())
}

/// What the guard says about a state changing handler that is neither on the
/// invoker, nor allowlisted, nor on the list. No number and no way round it:
/// the one way out is the recipe.
fn not_on_the_invoker_message(lines: &[String]) -> String {
    format!(
        "these state changing handlers do not go through tools::invoke:\n  {}\n\
         Put each on the invoker: declare a tool for just that action and call it from the \
         handler through routes::web_tool::run, as admin_field_access::save calls \
         field_access_set. The recipe is in {RECIPE}. The pending list ({PENDING_LIST}) is \
         the handlers from before the rule; it never gains lines. A handler that changes no \
         site data at all (signing in, session plumbing) takes a reviewed entry in \
         tools/surface_allowlist.rs::ROUTES_ALLOWED instead.",
        lines.join("\n  ")
    )
}

#[test]
fn every_state_changing_handler_is_on_the_invoker_allowed_or_pending() {
    let entries = entries();
    assert!(
        entries.len() > 100,
        "the scan found {} handlers",
        entries.len()
    );
    println!("allowlist:");
    for (method, path, reason) in ROUTES_ALLOWED {
        println!("  {method} {path}: {reason}");
    }
    let covered = entries
        .iter()
        .filter(|e| e.status == Status::Covered)
        .count();
    let pending: BTreeSet<String> = entries
        .iter()
        .filter(|e| e.status == Status::Pending)
        .map(pending_line)
        .collect();
    println!(
        "handlers: {}, covered: {covered}, allowlisted: {}, pending: {}",
        entries.len(),
        ROUTES_ALLOWED.len(),
        pending.len()
    );
    for (domain, n) in pending_by_domain(entries) {
        println!("  pending in {domain}: {n}");
    }

    let (header, listed) = read_pending_list();
    let listed_set: BTreeSet<&str> = listed.iter().map(String::as_str).collect();

    // A state changing handler that is not on the list: it must go on the invoker.
    let unlisted: Vec<String> = pending
        .iter()
        .filter(|line| !listed_set.contains(line.as_str()))
        .cloned()
        .collect();
    assert!(
        unlisted.is_empty(),
        "{}",
        not_on_the_invoker_message(&unlisted)
    );

    // A line whose handler is covered now, allowlisted, renamed or gone: it goes.
    let stale: Vec<&String> = listed
        .iter()
        .filter(|line| !pending.contains(line.as_str()))
        .collect();
    if !stale.is_empty() && std::env::var_os("UPDATE_TOOLS_COVERAGE").is_some() {
        // The one rewrite there is: lines go, none comes.
        let kept: Vec<&String> = listed
            .iter()
            .filter(|line| pending.contains(line.as_str()))
            .collect();
        let mut text = String::new();
        for line in header.iter().chain(kept) {
            text.push_str(line);
            text.push('\n');
        }
        std::fs::write(pending_list_path(), text).unwrap();
        return;
    }
    assert!(
        stale.is_empty(),
        "{PENDING_LIST} names handlers that are no longer pending (on the invoker now, \
         allowlisted, renamed or removed): delete these lines, or run \
         UPDATE_TOOLS_COVERAGE=1 cargo test -p trovato-kernel --test tools_coverage_test, \
         which deletes them:\n  {}",
        stale
            .iter()
            .map(|s| s.as_str())
            .collect::<Vec<_>>()
            .join("\n  ")
    );

    // One line per handler, in one order, so two changes that each delete a
    // line touch only that line.
    let mut sorted = listed.clone();
    sorted.sort_by_key(|l| list_order(l));
    sorted.dedup();
    assert_eq!(
        listed, sorted,
        "{PENDING_LIST} must hold each line once, sorted by path, then method"
    );
}

#[test]
fn the_allowlist_holds_only_served_handlers_with_a_reason() {
    let entries = entries();
    let mut seen = BTreeSet::new();
    for (method, path, reason) in ROUTES_ALLOWED {
        assert!(
            reason.len() > 20,
            "{method} {path} needs a reason a reviewer would accept"
        );
        assert!(seen.insert((method, path)), "{method} {path} listed twice");
        assert!(
            entries
                .iter()
                .any(|e| e.method == *method && e.path == *path),
            "the allowlist names {method} {path}, which no handler serves"
        );
    }
}

#[test]
fn a_covered_handler_writes_nothing_itself() {
    let routes_dir = manifest().join("src/routes");
    for e in entries().iter().filter(|e| e.status == Status::Covered) {
        let source = std::fs::read_to_string(routes_dir.join(&e.file)).unwrap();
        let text = reachable(production(&source), &e.handler);
        for forbidden in DIRECT_WRITES {
            assert!(
                !text.contains(forbidden),
                "{} {} ({}::{}) is covered but calls `{forbidden}` itself",
                e.method,
                e.path,
                e.file,
                e.handler
            );
        }
    }
}

#[test]
fn every_named_tool_is_registered() {
    for e in entries() {
        for tool in &e.tools {
            assert!(registry().get(tool).is_some(), "{tool} is not registered");
        }
    }
}

#[test]
fn the_coverage_table_is_current() {
    let entries = entries();
    let generated = table(entries);
    let path = coverage_doc();
    let current = std::fs::read_to_string(&path).unwrap_or_default();
    let (Some(begin), Some(end)) = (current.find(BEGIN), current.find(END)) else {
        panic!(
            "{} has no generated block between {BEGIN} and {END}",
            path.display()
        );
    };
    let block = &current[begin + BEGIN.len()..end];
    let wanted = format!("\n\n{generated}\n");
    if std::env::var_os("UPDATE_TOOLS_COVERAGE").is_some() {
        if block != wanted {
            let next = format!("{}{BEGIN}{wanted}{}", &current[..begin], &current[end..]);
            std::fs::write(&path, next).unwrap();
        }
        return;
    }
    assert_eq!(
        block, wanted,
        "docs/design/tools-coverage.md is stale: run \
         UPDATE_TOOLS_COVERAGE=1 cargo test -p trovato-kernel --test tools_coverage_test"
    );
}

#[test]
fn the_doc_names_the_domain_order() {
    let doc = std::fs::read_to_string(coverage_doc()).unwrap_or_default();
    let mut at = 0;
    for domain in DOMAINS.iter().filter(|d| **d != "other") {
        let found = doc[at..].find(domain);
        assert!(
            found.is_some(),
            "docs/design/tools-coverage.md does not list `{domain}` in order"
        );
        at += found.unwrap();
    }
}

#[test]
fn the_scanner_reads_the_route_styles() {
    let source = r#"
const BASE: &str = "/admin/x";
fn router() -> Router<AppState> {
    Router::new()
        .route(BASE, get(list).post(save))
        .route(&format!("{BASE}/{{id}}/delete"), get(f).post(delete_it))
        .route("/y", axum::routing::post(go).layer(L))
        .route("/z", get(move |a| g(a)).post(move |a, b| closure_target(a, b)))
}
"#;
    let mut out = Vec::new();
    scan_file("t.rs", source, &mut out);
    let got: Vec<_> = out
        .iter()
        .map(|r| (r.method.as_str(), r.path.as_str(), r.handler.as_str()))
        .collect();
    assert_eq!(
        got,
        vec![
            ("POST", "/admin/x", "save"),
            ("POST", "/admin/x/{id}/delete", "delete_it"),
            ("POST", "/y", "go"),
            ("POST", "/z", "closure_target"),
        ]
    );
}

#[test]
fn a_comment_naming_the_invoker_does_not_cover_a_handler() {
    let source = "async fn save() {\n    // TODO: super::web_tool::run once the domain moves\n    \
                  helper();\n}\n\nfn helper() {\n    // tools::invoke later\n    write();\n}\n\n\
                  async fn moved() {\n    super::web_tool::run(&state, id, \"t\", input).await;\n}\n";
    let save = reachable(source, "save");
    assert!(save.contains("write();"), "{save}");
    assert!(
        !save.contains("web_tool::") && !save.contains("tools::invoke"),
        "{save}"
    );
    assert!(reachable(source, "moved").contains("web_tool::"));
}

#[test]
fn a_tool_is_named_by_its_string_or_its_constant() {
    assert!(names_constant(
        "run(&s, id, FIELD_ACCESS_SET, input)",
        "field_access_set"
    ));
    assert!(!names_constant(
        "run(&s, id, FIELD_ACCESS_SETS, input)",
        "field_access_set"
    ));
    assert!(!names_constant(
        "run(&s, id, MY_FIELD_ACCESS_SET, i)",
        "field_access_set"
    ));
}

#[test]
fn an_inline_or_block_comment_naming_the_invoker_does_not_cover_a_handler() {
    let source = "async fn inline() {\n    write(); // TODO: web_tool::run\n}\n\n\
                  async fn block() {\n    /* tools::invoke later, /* nested */ web_tool:: */\n    \
                  write();\n}\n\n\
                  async fn literals() {\n    let url = \"https://x/\"; let q = '\"'; let e = '\\'';\n    \
                  let r = r#\"a \" // b\"#; let l: &'static str = \"\";\n    \
                  super::web_tool::run(&state, id, \"t\", input).await; // done\n}\n";
    for handler in ["inline", "block"] {
        let text = reachable(source, handler);
        assert!(text.contains("write();"), "{text}");
        assert!(
            !text.contains("web_tool::") && !text.contains("tools::invoke"),
            "{text}"
        );
    }
    let text = reachable(source, "literals");
    assert!(text.contains("super::web_tool::run"), "{text}");
    assert!(text.contains("\"t\""), "{text}");
    assert!(text.contains("\"https://x/\""), "{text}");
    assert!(!text.contains("// done"), "{text}");
}
