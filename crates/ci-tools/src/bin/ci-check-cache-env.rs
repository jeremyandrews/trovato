//! The Flake gate and the Cluster job restore Build tests' cache:
//! `ci-check-cache-env [ROOT]`.
//!
//! Fails when what `Swatinem/rust-cache` hashes into its key differs between
//! either job and Build tests', or when a workflow's
//! `RUST_TOOLCHAIN` is not `rust-toolchain.toml`'s channel. `ROOT` is the
//! repository checked (default: this one). Exit 0 when clean, 1 on a finding,
//! 2 when a file cannot be read as the check expects. See
//! `trovato_ci_tools::cache_env`.

use std::process::ExitCode;

fn main() -> ExitCode {
    let root = std::env::args()
        .nth(1)
        .map_or_else(trovato_ci_tools::paths::repo_root, std::path::PathBuf::from);
    match trovato_ci_tools::cache_env::check(&root) {
        Ok(findings) if findings.is_empty() => {
            println!(
                "the Flake gate's and Cluster's rust-cache environments match Build tests', and every \
                 RUST_TOOLCHAIN matches rust-toolchain.toml"
            );
            ExitCode::SUCCESS
        }
        Ok(findings) => {
            for finding in &findings {
                eprintln!("{}", trovato_ci_tools::error_line(finding));
            }
            ExitCode::from(1)
        }
        Err(e) => {
            eprintln!("ci-check-cache-env: {e}");
            ExitCode::from(2)
        }
    }
}
