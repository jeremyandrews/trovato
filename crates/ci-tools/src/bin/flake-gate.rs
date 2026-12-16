//! The flake gate: `flake-gate [--base REF] [--select-only] [--prebuilt
//! MANIFEST]`, run by `scripts/flake-gate.sh`. Exit 0 when the selected tests
//! passed every run (or nothing was selected), 1 on a failure, 2 on a bad
//! argument or `FLAKE_GATE_SEED`. See `trovato_ci_tools::flake_gate`.

use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = trovato_ci_tools::flake_gate::main_with(
        &args,
        &mut std::io::stdout().lock(),
        &mut std::io::stderr().lock(),
    );
    ExitCode::from(u8::try_from(code).unwrap_or(1))
}
