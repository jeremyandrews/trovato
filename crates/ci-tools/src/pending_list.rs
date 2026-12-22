//! The tools coverage pending list never gains a line (B624a).
//!
//! `crates/kernel/tests/tools_coverage_pending.txt` lists the state changing
//! admin handlers that predate the rule that every one goes through
//! `tools::invoke`. `tools_coverage_test` fails on a pending handler that is
//! not on the list and on a line whose handler is no longer pending; this
//! check fails on a line the base commit's list does not have, so the list can
//! only lose lines. A new admin write goes on the invoker instead
//! (`docs/design/tools-coverage.md`, "Adding an admin write").
//!
//! The base is the commit given on the command line (CI passes the pull
//! request's base, fetched), else `git merge-base HEAD origin/main`. A base
//! without the list (the change that introduced it) has nothing to compare.

use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;

/// The list, relative to the repository root.
pub const LIST: &str = "crates/kernel/tests/tools_coverage_pending.txt";

/// The advice printed under the findings. It names no way to extend the list:
/// there is none.
pub const ADVICE: &str = "The pending list never gains lines. Put the handler on \
tools::invoke instead: a tool for just that action, called from the handler through \
routes::web_tool::run. The recipe is in docs/design/tools-coverage.md, section \
\"Adding an admin write\"; admin_field_access::save is the example.";

/// The handler lines of a list: every line that is neither blank nor a `#`
/// comment.
pub fn entries(text: &str) -> BTreeSet<&str> {
    text.lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .collect()
}

/// The lines of `head` that `base` does not have, in `head`'s order.
pub fn added<'a>(base: &str, head: &'a str) -> Vec<&'a str> {
    let before = entries(base);
    let mut seen = BTreeSet::new();
    head.lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .filter(|l| !before.contains(l) && seen.insert(*l))
        .collect()
}

fn git(root: &Path, args: &[&str]) -> std::io::Result<std::process::Output> {
    Command::new("git").arg("-C").arg(root).args(args).output()
}

/// Runs the check on the repository at `root` against `base` (or the merge
/// base of `HEAD` and `origin/main`), as the command line does. Returns the
/// exit code: 0 clean, 1 a line was added, 2 the base or the list cannot be
/// read.
pub fn run(
    root: &Path,
    base: Option<&str>,
    out: &mut impl std::io::Write,
    err: &mut impl std::io::Write,
) -> std::io::Result<i32> {
    let base = match base {
        Some(b) => b.to_string(),
        None => {
            let found = git(root, &["merge-base", "HEAD", "origin/main"])?;
            if !found.status.success() {
                writeln!(
                    err,
                    "ci-check-pending-list: no merge base of HEAD and origin/main (fetch origin, \
                     or pass the base commit): {}",
                    String::from_utf8_lossy(&found.stderr).trim()
                )?;
                return Ok(2);
            }
            String::from_utf8_lossy(&found.stdout).trim().to_string()
        }
    };
    let commit = format!("{base}^{{commit}}");
    let verified = git(root, &["rev-parse", "--verify", "--quiet", &commit])?;
    if !verified.status.success() {
        writeln!(
            err,
            "ci-check-pending-list: the base {base} is not a commit here (fetch it first)"
        )?;
        return Ok(2);
    }
    // Whether the base has the list at all: `ls-tree` prints nothing for a
    // path the base's tree lacks and fails on a tree it cannot read, so only
    // a real absence is exempt, never a broken object.
    let listed = git(root, &["ls-tree", "--name-only", &base, "--", LIST])?;
    if !listed.status.success() {
        writeln!(
            err,
            "ci-check-pending-list: cannot read the tree of {base}: {}",
            String::from_utf8_lossy(&listed.stderr).trim()
        )?;
        return Ok(2);
    }
    let spec = format!("{base}:{LIST}");
    if listed.stdout.iter().all(u8::is_ascii_whitespace) {
        writeln!(
            out,
            "{LIST} is not in the base {base}: nothing to compare it with"
        )?;
        return Ok(0);
    }
    let shown = git(root, &["show", &spec])?;
    if !shown.status.success() {
        writeln!(
            err,
            "ci-check-pending-list: cannot read {spec}: {}",
            String::from_utf8_lossy(&shown.stderr).trim()
        )?;
        return Ok(2);
    }
    let before = String::from_utf8_lossy(&shown.stdout).into_owned();
    let now = match std::fs::read_to_string(root.join(LIST)) {
        Ok(text) => text,
        Err(e) => {
            writeln!(err, "ci-check-pending-list: cannot read {LIST}: {e}")?;
            return Ok(2);
        }
    };
    let found = added(&before, &now);
    if found.is_empty() {
        writeln!(
            out,
            "{LIST}: {} lines, none that the base {base} does not have",
            entries(&now).len()
        )?;
        return Ok(0);
    }
    for line in &found {
        writeln!(
            err,
            "{}",
            crate::error_line(&format!("{LIST}: a line the base does not have: {line}"))
        )?;
    }
    writeln!(err, "{ADVICE}")?;
    Ok(1)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    const BASE: &str = "# header\n\nPOST /a x::a\nPOST /b x::b\nPOST /c x::c\n";

    #[test]
    fn a_deleted_line_is_no_finding_and_an_added_one_is() {
        assert!(added(BASE, "# header\nPOST /a x::a\nPOST /c x::c\n").is_empty());
        assert_eq!(
            added(
                BASE,
                "# header\nPOST /a x::a\nPOST /a2 x::a2\nPOST /b x::b\n"
            ),
            vec!["POST /a2 x::a2"]
        );
    }

    #[test]
    fn comments_and_blank_lines_are_not_entries() {
        assert!(added(BASE, "# a new comment\n\nPOST /a x::a\n").is_empty());
        assert_eq!(entries(BASE).len(), 3);
    }

    fn sh(root: &Path, args: &[&str]) {
        let status = Command::new("git")
            .arg("-C")
            .arg(root)
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.com",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(status.status.success(), "git {args:?}: {status:?}");
    }

    fn check(root: &Path, base: &str) -> (i32, String) {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run(root, Some(base), &mut out, &mut err).unwrap();
        (
            code,
            format!(
                "{}{}",
                String::from_utf8_lossy(&out),
                String::from_utf8_lossy(&err)
            ),
        )
    }

    #[test]
    fn the_check_reads_the_base_from_git() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        sh(root, &["init", "-q", "-b", "main"]);
        let list = root.join(LIST);
        std::fs::create_dir_all(list.parent().unwrap()).unwrap();
        std::fs::write(root.join("README"), "x\n").unwrap();
        sh(root, &["add", "README"]);
        sh(root, &["commit", "-q", "-m", "no list yet"]);
        std::fs::write(&list, BASE).unwrap();
        let (code, said) = check(root, "HEAD");
        assert_eq!(code, 0, "{said}");
        assert!(said.contains("nothing to compare"), "{said}");

        sh(root, &["add", "."]);
        sh(root, &["commit", "-q", "-m", "the list"]);
        std::fs::write(&list, "# header\nPOST /a x::a\nPOST /c x::c\n").unwrap();
        assert_eq!(check(root, "HEAD").0, 0);

        std::fs::write(&list, format!("{BASE}POST /new x::new\n")).unwrap();
        let (code, said) = check(root, "HEAD");
        assert_eq!(code, 1, "{said}");
        assert!(said.contains("POST /new x::new"), "{said}");
        assert!(said.contains("never gains lines"), "{said}");

        assert_eq!(check(root, "no-such-commit").0, 2);
    }

    #[test]
    fn an_unreadable_base_tree_fails_rather_than_passes() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        sh(root, &["init", "-q", "-b", "main"]);
        let list = root.join(LIST);
        std::fs::create_dir_all(list.parent().unwrap()).unwrap();
        std::fs::write(&list, BASE).unwrap();
        sh(root, &["add", "."]);
        sh(root, &["commit", "-q", "-m", "the list"]);
        // The commit stays and its tree goes: the base cannot be read.
        let tree = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(["rev-parse", "HEAD^{tree}"])
            .output()
            .unwrap();
        let tree = String::from_utf8(tree.stdout).unwrap();
        let tree = tree.trim();
        std::fs::remove_file(root.join(".git/objects").join(&tree[..2]).join(&tree[2..])).unwrap();
        std::fs::write(&list, format!("{BASE}POST /new x::new\n")).unwrap();
        let (code, said) = check(root, "HEAD");
        assert_eq!(code, 2, "{said}");
        assert!(said.contains("cannot read the tree"), "{said}");
    }
}
