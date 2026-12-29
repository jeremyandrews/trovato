//! Whether this CI run needs Coverage, the theme checks and a release image:
//! `ci-changed-jobs EVENT [CHANGED_FILES]`, or `ci-changed-jobs --list FILE`.
//!
//! EVENT is the workflow's event name and CHANGED_FILES the number of files
//! the pull request says it changes, which the list read from git is held to.
//! Any other event needs everything; `ci.yml` asks on pull requests alone.
//! `--list` answers for a pull request that changes the paths in FILE, one a
//! line, to try the rule by hand. Prints `coverage=true|false`,
//! `themes=true|false` and `release_image=true|false` with the reasons, and
//! writes them to `$GITHUB_OUTPUT` and `$GITHUB_STEP_SUMMARY` when set. Exits 0 with an answer, 2 when it
//! cannot write one. See `trovato_ci_tools::changed_jobs`.

use std::io::Write;
use std::process::ExitCode;

use trovato_ci_tools::changed_jobs::{Decision, changed_files, decide};
use trovato_ci_tools::paths;

/// Appends `text` to the file the variable `name` names, if it is set.
fn append(name: &str, text: &str) -> std::io::Result<()> {
    match std::env::var_os(name).filter(|p| !p.is_empty()) {
        Some(path) => std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)?
            .write_all(text.as_bytes()),
        None => Ok(()),
    }
}

fn answer(args: &[String]) -> std::io::Result<Decision> {
    if let [flag, file] = args
        && flag == "--list"
    {
        let text = std::fs::read_to_string(file)?;
        let files: Vec<String> = text.lines().map(String::from).collect();
        return Ok(decide("pull_request", Ok(&files)));
    }
    let event = args.first().map_or("", String::as_str);
    if event != "pull_request" {
        return Ok(decide(event, Ok(&[])));
    }
    let files = args
        .get(1)
        .and_then(|n| n.parse::<usize>().ok())
        .ok_or_else(|| "the pull request's number of changed files is missing".to_string())
        .and_then(|expected| changed_files(&paths::repo_root(), expected));
    Ok(match &files {
        Ok(files) => decide(event, Ok(files)),
        Err(why) => decide(event, Err(why)),
    })
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let written = answer(&args).and_then(|d| {
        let mut summary = String::new();
        for (jobs, output, a) in [
            ("Coverage", "coverage", &d.coverage),
            ("Theme accessibility", "themes", &d.themes),
            ("The release image build", "release_image", &d.release_image),
        ] {
            println!("{output}={}  ({})", a.run, a.why);
            append("GITHUB_OUTPUT", &format!("{output}={}\n", a.run))?;
            let verb = if a.run { "runs" } else { "is skipped" };
            summary.push_str(&format!("- {jobs} {verb}: {}.\n", a.why));
        }
        append("GITHUB_STEP_SUMMARY", &summary)
    });
    match written {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("ci-changed-jobs: {e}");
            ExitCode::from(2)
        }
    }
}
