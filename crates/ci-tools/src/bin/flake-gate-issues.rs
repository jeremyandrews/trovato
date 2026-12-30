//! The daily flake gate run's issues: `flake-gate-issues --log GATE_LOG
//! --run-url URL [--sha SHA] [--dry-run]`, run by the Flake gate workflow's
//! scheduled run when it fails, and the nightly flake hunt's: `--hunt DIR
//! --shards N` in place of `--log`, run by the CI workflow's scheduled run
//! after the hunt's shards. Exit 0 when every issue was opened or
//! commented on, 1 when `gh` failed, 2 on a bad argument. See
//! `trovato_ci_tools::flake_gate::issues`.

use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = trovato_ci_tools::flake_gate::issues::main_with(
        &args,
        &mut std::io::stdout().lock(),
        &mut std::io::stderr().lock(),
    );
    ExitCode::from(u8::try_from(code).unwrap_or(1))
}
