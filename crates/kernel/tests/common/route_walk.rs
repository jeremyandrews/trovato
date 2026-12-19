//! The kernel's routes as its source registers them, for tests that walk
//! every route: the router does not list its own. Included by `#[path]` in
//! the targets that walk them, not in the shared fixture, so a change here
//! selects only those targets in the flake gate.

// Each target reads only the fields its walk needs.
#![allow(dead_code)]

/// One `.route("path", …)` call under `crates/kernel/src`.
pub struct RegisteredRoute {
    /// The path pattern, `{param}` segments and all.
    pub path: String,
    /// The source between the path's closing quote and the call's closing
    /// paren: the method router.
    pub call: String,
    /// The file name the call is in.
    pub file: String,
}

/// Every `.route("/path", …)` with a literal path under `crates/kernel/src`,
/// in file order.
pub fn registered_routes() -> Vec<RegisteredRoute> {
    let root = super::common::project_root().join("crates/kernel/src");
    let mut files = Vec::new();
    let mut stack = vec![root];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).expect("read the kernel source") {
            let path = entry.expect("a directory entry").path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|e| e == "rs") {
                files.push(path);
            }
        }
    }
    files.sort();
    let mut routes = Vec::new();
    for file in files {
        let text = std::fs::read_to_string(&file).expect("read a source file");
        let name = file
            .file_name()
            .expect("a file name")
            .to_string_lossy()
            .into_owned();
        let mut rest = text.as_str();
        while let Some(at) = rest.find(".route(") {
            rest = &rest[at + ".route(".len()..];
            let Some(open) = rest.find('"') else { break };
            // Only a literal path directly after the paren.
            if !rest[..open].trim().is_empty() {
                continue;
            }
            let Some(close) = rest[open + 1..].find('"') else {
                break;
            };
            let path = rest[open + 1..open + 1 + close].to_string();
            // A string that only mentions `.route(`, as a source scanner does.
            if !path.starts_with('/') {
                continue;
            }
            // The call ends at its matching paren.
            let mut depth = 1usize;
            let after_path = open + 1 + close + 1;
            let mut end = rest.len();
            for (i, c) in rest[after_path..].char_indices() {
                let i = after_path + i;
                match c {
                    '(' => depth += 1,
                    ')' => {
                        depth -= 1;
                        if depth == 0 {
                            end = i;
                            break;
                        }
                    }
                    _ => {}
                }
            }
            routes.push(RegisteredRoute {
                path,
                call: rest[after_path..end].to_string(),
                file: name.clone(),
            });
        }
    }
    routes
}

/// `path` with each `{param}` filled in: a UUID, or `x` for a `{*rest}`.
pub fn concrete_path(path: &str) -> String {
    let mut out = String::new();
    let mut rest = path;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let close = rest[open..].find('}').map_or(rest.len(), |c| open + c + 1);
        let name = &rest[open + 1..close.saturating_sub(1)];
        out.push_str(if name.starts_with('*') {
            "x"
        } else {
            "00000000-0000-0000-0000-000000000001"
        });
        rest = &rest[close..];
    }
    out.push_str(rest);
    out
}
