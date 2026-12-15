//! No new Python: `ci-check-no-new-python`.
//!
//! Fails when a tracked `*.py` file is not on the allowlist, or an allowlist
//! entry is no longer tracked. Exit 0 when clean, 1 on a finding, 2 when
//! `git ls-files` cannot run. See `trovato_ci_tools::no_new_python`.

use std::process::ExitCode;

fn main() -> ExitCode {
    let root = trovato_ci_tools::image_registries::repo_root();
    let code = trovato_ci_tools::no_new_python::run(
        &root,
        &mut std::io::stdout().lock(),
        &mut std::io::stderr().lock(),
    );
    match code {
        Ok(c) => ExitCode::from(u8::try_from(c).unwrap_or(1)),
        Err(e) => {
            eprintln!("ci-check-no-new-python: {e}");
            ExitCode::from(1)
        }
    }
}
