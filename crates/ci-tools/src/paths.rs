//! Paths as Python's `pathlib` treats them: `resolve()`, `glob`, `rglob`,
//! `stem` and `suffix`.

use std::path::{Component, Path, PathBuf};

/// `pathlib.Path(p).resolve()`: absolute, symbolic links followed as far as
/// the path exists, `.` and `..` folded; a missing tail is kept as written.
pub fn resolve(p: &Path) -> PathBuf {
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(p)
    };
    resolve_from(PathBuf::from("/"), &abs, 0)
}

fn resolve_from(mut out: PathBuf, p: &Path, depth: usize) -> PathBuf {
    for c in p.components() {
        match c {
            Component::Prefix(_) | Component::RootDir => out = PathBuf::from("/"),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(name) => {
                let next = out.join(name);
                match std::fs::read_link(&next) {
                    // A loop is left as written, where Python would raise.
                    Ok(target) if depth < 40 => {
                        let base = out.clone();
                        out = resolve_from(base, &target, depth + 1);
                    }
                    _ => out = next,
                }
            }
        }
    }
    out
}

/// The entries of `dir` whose names `matches`, sorted (`Path.glob` on one
/// level, then `sorted()`).
pub fn glob_name(dir: &Path, matches: impl Fn(&str) -> bool) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_str().is_some_and(&matches))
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
}
