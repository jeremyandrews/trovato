//! The upgrade notes as the tests read them: `UPGRADING.md`, with the notes
//! waiting for the next release in `upgrading.d/` in the place that
//! `scripts/upgrading-fold.sh` will give them (B575cj). So a test finds a note
//! wherever it is, before the fold and after.

use std::path::{Path, PathBuf};

/// The repository root, from this crate's manifest directory, as the shared
/// fixture's `project_root` finds it.
fn repo_root() -> PathBuf {
    let crate_dir = std::env::var("CARGO_MANIFEST_DIR")
        .unwrap_or_else(|_| env!("CARGO_MANIFEST_DIR").to_string());
    Path::new(&crate_dir).join("../..")
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{} is readable: {e}", path.display()))
}

/// Every note: `UPGRADING.md` with those of `upgrading.d/`, the newest first,
/// above its first entry. The directory's README is not a note.
pub fn all() -> String {
    let guide = read(&repo_root().join("UPGRADING.md"));
    let mut waiting: Vec<PathBuf> = std::fs::read_dir(repo_root().join("upgrading.d"))
        .expect("upgrading.d/ is readable")
        .map(|entry| entry.expect("an entry of upgrading.d/").path())
        .filter(|p| p.extension().is_some_and(|e| e == "md") && !p.ends_with("README.md"))
        .collect();
    // The names start with the time.
    waiting.sort();
    let (opening, entries) = guide.split_once("\n## ").expect("UPGRADING.md has entries");
    let mut out = format!("{opening}\n");
    for note in waiting.iter().rev() {
        out.push_str(read(note).trim_matches('\n'));
        out.push_str("\n\n");
    }
    out.push_str("## ");
    out.push_str(entries);
    out
}
