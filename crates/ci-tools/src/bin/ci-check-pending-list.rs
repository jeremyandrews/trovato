//! The tools coverage pending list never gains a line: `ci-check-pending-list [BASE]`.
//!
//! Fails when `crates/kernel/tests/tools_coverage_pending.txt` holds a line
//! the list at `BASE` (default: `git merge-base HEAD origin/main`) does not.
//! Exit 0 when clean, 1 on a finding, 2 when the base or the list cannot be
//! read. See `trovato_ci_tools::pending_list`.

use std::process::ExitCode;

fn main() -> ExitCode {
    let root = trovato_ci_tools::paths::repo_root();
    let base = std::env::args().nth(1).filter(|b| !b.is_empty());
    let code = trovato_ci_tools::pending_list::run(
        &root,
        base.as_deref(),
        &mut std::io::stdout().lock(),
        &mut std::io::stderr().lock(),
    );
    match code {
        Ok(c) => ExitCode::from(u8::try_from(c).unwrap_or(1)),
        Err(e) => {
            eprintln!("ci-check-pending-list: {e}");
            ExitCode::from(2)
        }
    }
}
