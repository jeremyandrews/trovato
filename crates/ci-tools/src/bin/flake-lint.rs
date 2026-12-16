//! The flake lint: `flake-lint`, run by `scripts/flake-lint.sh` on the
//! repository it is built from. Exit 0 when clean, 1 on a finding, 2 on a
//! malformed allowlist line. See `trovato_ci_tools::flake_lint`.

use std::process::ExitCode;

fn main() -> ExitCode {
    let root = trovato_ci_tools::paths::repo_root();
    match trovato_ci_tools::flake_lint::run(&root, &mut std::io::stdout().lock()) {
        Ok(c) => ExitCode::from(u8::try_from(c).unwrap_or(1)),
        Err(e) => {
            eprintln!("flake-lint: {e}");
            ExitCode::from(1)
        }
    }
}
