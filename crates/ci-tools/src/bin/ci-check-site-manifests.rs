//! No change falls between CI and the site manifests workflow:
//! `ci-check-site-manifests [CI_YML SITE_MANIFESTS_YML]`.
//!
//! Without arguments it reads both from this checkout's `.github/workflows/`.
//! Exit 0 when clean, 1 on a finding, 2 when a file cannot be read or the
//! arguments are wrong. See `trovato_ci_tools::site_manifests`.

use std::path::PathBuf;
use std::process::ExitCode;

use trovato_ci_tools::{error_line, paths, site_manifests};

fn main() -> ExitCode {
    let args: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    let (ci, site) = match args.as_slice() {
        [] => {
            let workflows = paths::repo_root().join(".github/workflows");
            (
                workflows.join("ci.yml"),
                workflows.join("site-manifests.yml"),
            )
        }
        [ci, site] => (ci.clone(), site.clone()),
        _ => {
            eprintln!("usage: ci-check-site-manifests [CI_YML SITE_MANIFESTS_YML]");
            return ExitCode::from(2);
        }
    };
    let mut texts = Vec::new();
    for path in [&ci, &site] {
        match std::fs::read_to_string(path) {
            Ok(text) => texts.push(text),
            Err(e) => {
                eprintln!("ci-check-site-manifests: {}: {e}", path.display());
                return ExitCode::from(2);
            }
        }
    }
    let found = site_manifests::findings(&texts[0], &texts[1]);
    for f in &found {
        println!("{}", error_line(f));
    }
    if found.is_empty() {
        println!(
            "{} is excluded from ci.yml alone and checked by site-manifests.yml",
            site_manifests::SITES
        );
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}
