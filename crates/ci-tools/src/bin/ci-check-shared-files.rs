//! A bot owned file changed by hand: `ci-check-shared-files [BASE [BRANCH]]`.
//!
//! Warns (a GitHub Actions `::warning::` line) when the changes since the
//! merge base of `BASE` (default `origin/main`) and `HEAD`, in the repository
//! of the current directory, touch a file a
//! workflow owns, unless `BRANCH` is that workflow's branch or every commit
//! that changed it is the workflow's. Beside a changed generated file it
//! prints the command that writes it. Always exits 0, even when it cannot
//! run: it warns, it never fails a job. See `trovato_ci_tools::shared_files`.

use std::process::ExitCode;

fn main() -> ExitCode {
    // The repository the command runs in, not the one it was built from, so
    // a test can run it in a fixture repository.
    let root = std::path::PathBuf::from(".");
    let mut args = std::env::args().skip(1);
    let base = args.next().filter(|b| !b.is_empty());
    let branch = args.next().filter(|b| !b.is_empty());
    let printed = trovato_ci_tools::shared_files::run(
        &root,
        base.as_deref(),
        branch.as_deref(),
        &mut std::io::stdout().lock(),
    );
    if let Err(e) = printed {
        eprintln!("ci-check-shared-files: {e}");
    }
    ExitCode::SUCCESS
}
