//! The issues about tests that stay over their time limit on `main`:
//! `ci-time-issues --values DIR --runs FILE --budgets FILE --repo-url URL
//! [--over | --dry-run]`, run daily by `scripts/ci-time-issues.sh`. Exit 0
//! when every issue was opened or commented on, or none was needed, 1 when
//! `gh` failed or an input could not be read, 2 on a bad argument. See
//! `trovato_ci_tools::time_issues`.

use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = trovato_ci_tools::time_issues::main_with(
        &args,
        &mut std::io::stdout().lock(),
        &mut std::io::stderr().lock(),
    );
    ExitCode::from(u8::try_from(code).unwrap_or(1))
}
