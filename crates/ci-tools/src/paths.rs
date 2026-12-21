//! Paths as Python's `pathlib` treats them: `resolve()`, `glob`, `rglob`,
//! `stem` and `suffix`.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

/// The repository root: two levels above this crate.
pub fn repo_root() -> PathBuf {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let root = manifest.parent().and_then(Path::parent).unwrap_or(manifest);
    resolve(root)
}

/// `pathlib.Path(p).resolve()`, which is `os.path.realpath`: absolute,
/// symbolic links followed as far as the path exists, `.` and `..` folded, a
/// missing tail kept as written. As in Python, each link is resolved once and
/// then remembered, and a link met again while it is still being resolved (a
/// loop) is left as it is, so the work is bounded by the links on the path.
pub fn resolve(p: &Path) -> PathBuf {
    enum Part {
        Name(OsString),
        /// The link at this path has been resolved to the current path.
        Resolved(PathBuf),
    }
    let mut path = if p.is_absolute() {
        PathBuf::from("/")
    } else {
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"))
    };
    let push_parts = |rest: &mut Vec<Part>, p: &Path| {
        let parts: Vec<Part> = p
            .components()
            .filter_map(|c| match c {
                Component::Normal(n) => Some(Part::Name(n.to_os_string())),
                Component::ParentDir => Some(Part::Name(OsString::from(".."))),
                _ => None,
            })
            .collect();
        rest.extend(parts.into_iter().rev());
    };
    let mut rest = Vec::new();
    push_parts(&mut rest, p);
    // A link's path, and what it resolved to (None while it is resolving).
    let mut seen: HashMap<PathBuf, Option<PathBuf>> = HashMap::new();
    while let Some(part) = rest.pop() {
        let name = match part {
            Part::Resolved(link) => {
                seen.insert(link, Some(path.clone()));
                continue;
            }
            Part::Name(n) => n,
        };
        if name == ".." {
            path.pop();
            continue;
        }
        let next = path.join(&name);
        let is_link = std::fs::symlink_metadata(&next).is_ok_and(|m| m.file_type().is_symlink());
        if !is_link {
            path = next;
            continue;
        }
        match seen.get(&next) {
            Some(Some(resolved)) => {
                path = resolved.clone();
                continue;
            }
            Some(None) => {
                // A loop: left unresolved.
                path = next;
                continue;
            }
            None => {}
        }
        let Ok(target) = std::fs::read_link(&next) else {
            path = next;
            continue;
        };
        seen.insert(next.clone(), None);
        if target.is_absolute() {
            path = PathBuf::from("/");
        }
        rest.push(Part::Resolved(next));
        push_parts(&mut rest, &target);
    }
    path
}

/// The entries of `dir` whose names `matches`, sorted (`Path.glob` on one
/// level, then `sorted()`). A name that is not UTF-8 is matched on its UTF-8
/// parts.
pub fn glob_name(dir: &Path, matches: impl Fn(&str) -> bool) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| matches(&e.file_name().to_string_lossy()))
        .map(|e| e.path())
        .collect();
    out.sort();
    out
}

/// Every entry below `dir`, files and directories, without following
/// symbolic links into directories (`Path.rglob("*")`), unsorted.
pub fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let path = e.path();
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                todo.push(path.clone());
            }
            out.push(path);
        }
    }
    out
}

/// `str(path)` as Python prints it: bytes that are not UTF-8 appear as the
/// surrogate escapes Python decodes them to, written `\udcXX` as its error
/// handler on stderr writes them.
pub fn display(p: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    let mut out = String::new();
    for chunk in p.as_os_str().as_bytes().utf8_chunks() {
        out.push_str(chunk.valid());
        for b in chunk.invalid() {
            out.push_str(&format!("\\udc{b:02x}"));
        }
    }
    out
}

/// `(Path.stem, Path.suffix)` of a file name.
pub fn stem_suffix(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(i) if i > 0 && i < name.len() - 1 => (&name[..i], &name[i..]),
        _ => (name, ""),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// THROWAWAY (B575am, reverted before merge): fails on purpose, so a
    /// dispatched flake gate with `issues` opens a `flake` issue.
    #[test]
    fn throwaway_b575am_fails_on_purpose() {
        let expected = 2;
        assert_eq!(1 + 1, expected + 1, "B575am: a deliberate failure");
    }

    #[test]
    fn stem_and_suffix_match_pathlib() {
        assert_eq!(stem_suffix("a-test.sh"), ("a-test", ".sh"));
        assert_eq!(stem_suffix(".sh"), (".sh", ""));
        assert_eq!(stem_suffix("a.b.py"), ("a.b", ".py"));
    }

    #[test]
    fn a_name_that_is_not_utf8_is_shown_as_python_shows_it() {
        use std::os::unix::ffi::OsStrExt;
        let p = Path::new(std::ffi::OsStr::from_bytes(b"/a/bad\xff.yml"));
        assert_eq!(display(p), "/a/bad\\udcff.yml");
    }

    #[test]
    fn resolve_folds_dots_and_keeps_a_missing_tail() {
        assert_eq!(
            resolve(Path::new("/no-such-dir-b575u/./a/../b.yml")),
            PathBuf::from("/no-such-dir-b575u/b.yml")
        );
    }

    /// A directory of its own under the system temporary directory, removed
    /// when dropped.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(test: &str) -> Self {
            let dir = std::env::temp_dir()
                .join(format!("trovato-ci-tools-{test}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display()));
            TempDir(resolve(&dir))
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn link(target: &str, at: &Path) {
        std::os::unix::fs::symlink(target, at).unwrap_or_else(|e| panic!("{}: {e}", at.display()));
    }

    /// `a -> a/../a/..` names itself twice: resolved naively, every level
    /// doubles the work. Python resolves the link once, sees the loop, and
    /// lands in the link's directory.
    #[test]
    fn a_link_that_names_itself_twice_resolves_once() {
        let dir = TempDir::new("self-link");
        link("a/../a/..", &dir.0.join("a"));
        assert_eq!(resolve(&dir.0.join("a/x.yml")), dir.0.join("x.yml"));
    }

    #[test]
    fn a_link_loop_is_left_unresolved() {
        let dir = TempDir::new("link-loop");
        link("c", &dir.0.join("b"));
        link("b", &dir.0.join("c"));
        assert_eq!(resolve(&dir.0.join("b")), dir.0.join("b"));
    }

    #[test]
    fn a_link_is_followed() {
        let dir = TempDir::new("link-followed");
        std::fs::create_dir_all(dir.0.join("real")).unwrap_or_else(|e| panic!("{e}"));
        link("real", &dir.0.join("l"));
        assert_eq!(
            resolve(&dir.0.join("l/../l/x.yml")),
            dir.0.join("real/x.yml")
        );
    }
}
