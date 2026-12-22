//! Every route to the self hosted runner requires Jeremy as the actor:
//! `ci-check-self-hosted-actor [FILE_OR_DIRECTORY ...]`.
//!
//! Without arguments it reads every `*.yml` and `*.yaml` under this
//! checkout's `.github/workflows/`; a directory argument is read the same
//! way, recursively, without following a symbolic link to a directory.
//! Exit 0 when clean, 1 on a finding, 2 when a path does not exist or holds
//! no workflow. See `trovato_ci_tools::self_hosted_actor`.

use std::path::PathBuf;
use std::process::ExitCode;

use trovato_ci_tools::{error_line, paths, self_hosted_actor};

fn main() -> ExitCode {
    let mut args: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    if args.is_empty() {
        args.push(paths::repo_root().join(".github/workflows"));
    }
    let mut files = Vec::new();
    for arg in &args {
        if arg.is_dir() {
            match self_hosted_actor::workflows(arg) {
                Ok(found) => files.extend(found),
                Err(e) => {
                    eprintln!("ci-check-self-hosted-actor: {}: {e}", arg.display());
                    return ExitCode::from(2);
                }
            }
        } else if arg.is_file() {
            files.push(arg.clone());
        } else {
            println!(
                "{}",
                error_line(&format!(
                    "no such workflow file or directory: {}",
                    arg.display()
                ))
            );
            return ExitCode::from(2);
        }
    }
    if files.is_empty() {
        println!("{}", error_line("no workflow found"));
        return ExitCode::from(2);
    }
    files.sort();
    let mut bad = false;
    for file in &files {
        let text = match std::fs::read_to_string(file) {
            Ok(t) => t,
            Err(e) => {
                eprintln!("ci-check-self-hosted-actor: {}: {e}", file.display());
                return ExitCode::from(2);
            }
        };
        for f in self_hosted_actor::findings(&file.display().to_string(), &text) {
            println!("{}", error_line(&f));
            bad = true;
        }
    }
    if bad {
        ExitCode::from(1)
    } else {
        println!(
            "every route to {} requires github.actor == '{}', in {} workflow file(s)",
            self_hosted_actor::RUNNER,
            self_hosted_actor::ACTOR,
            files.len()
        );
        ExitCode::SUCCESS
    }
}
