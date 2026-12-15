//! The Docker Hub image guard: `ci-check-image-registries [FILE ...]`.
//!
//! With no arguments it checks the repository's workflows, composite actions,
//! compose files and CI scripts, and also fails on an allowlist entry nothing
//! uses; with arguments, just those files. Exit 0 when clean, 1 on a finding,
//! 2 when a named file does not exist. See
//! `trovato_ci_tools::image_registries`.

use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    let root = trovato_ci_tools::image_registries::repo_root();
    let code = trovato_ci_tools::image_registries::run(
        &args,
        &root,
        &mut std::io::stdout().lock(),
        &mut std::io::stderr().lock(),
    );
    match code {
        Ok(c) => ExitCode::from(u8::try_from(c).unwrap_or(1)),
        Err(e) => {
            eprintln!("ci-check-image-registries: {e}");
            ExitCode::from(1)
        }
    }
}
