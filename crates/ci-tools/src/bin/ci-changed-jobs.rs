//! What this CI run needs of Coverage, the theme checks, the Test shards'
//! second pass, the release image, the modes of the admin checks and the
//! Pagefind Harness:
//! `ci-changed-jobs EVENT [CHANGED_FILES]`, or `ci-changed-jobs --list FILE`.
//!
//! EVENT is the workflow's event name and CHANGED_FILES the number of files
//! the pull request says it changes, which the list read from git is held to.
//! Any other event needs everything; `ci.yml` asks on pull requests alone.
//! `--list` answers for a pull request that changes the paths in FILE, one a
//! line, to try the rule by hand; the files are read at `HEAD`, and the Flake
//! gate's selection, which needs the change itself, is not asked. Prints `coverage=true|false`,
//! `themes=none|all|["<theme>",..]`, `second_pass=true|false`,
//! `release_image=true|false`, `admin_modes=none|all|["<mode>",..]` and
//! `harness=true|false` with the reasons, and writes them to
//! `$GITHUB_OUTPUT` and `$GITHUB_STEP_SUMMARY` when set. The summary also says
//! what became of the job Build, which reads no answer. Exits 0 with an
//! answer, 2 when it cannot write one. See `trovato_ci_tools::changed_jobs`.

use std::io::Write;
use std::process::ExitCode;

use trovato_ci_tools::changed_jobs::{
    Decision, Modes, Reading, Themes, changed_files, decide, profile_code, release_build,
    selected_harness_test, themes_in,
};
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
    let root = paths::repo_root();
    // Themes that cannot be read are none, which the rule answers with all.
    let themes = themes_in(&root).unwrap_or_else(|e| {
        eprintln!("ci-changed-jobs: {e}");
        Vec::new()
    });
    if let [flag, file] = args
        && flag == "--list"
    {
        let text = std::fs::read_to_string(file)?;
        let files: Vec<String> = text.lines().map(String::from).collect();
        return Ok(
            decide("pull_request", Ok(&files), &themes).after_reading(&Reading {
                profile_code: profile_code(&root, &files, &["HEAD"]),
                harness_test: Ok(None),
            }),
        );
    }
    let event = args.first().map_or("", String::as_str);
    if event != "pull_request" {
        return Ok(decide(event, Ok(&[]), &themes));
    }
    let files = args
        .get(1)
        .and_then(|n| n.parse::<usize>().ok())
        .ok_or_else(|| "the pull request's number of changed files is missing".to_string())
        .and_then(|expected| changed_files(&root, expected));
    Ok(match &files {
        Ok(files) => decide(event, Ok(files), &themes).after_reading(&Reading {
            profile_code: profile_code(&root, files, &["HEAD^1", "HEAD"]),
            harness_test: selected_harness_test(&root, "HEAD^1"),
        }),
        Err(why) => decide(event, Err(why), &themes),
    })
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // `--list` answers for a pull request.
    let event = match args.first().map(String::as_str) {
        Some("--list") => "pull_request",
        other => other.unwrap_or_default(),
    };
    let written = answer(&args).and_then(|d| {
        let mut summary = String::new();
        let runs = |run: bool| if run { "runs" } else { "is skipped" }.to_string();
        for (jobs, output, value, verb, why) in [
            (
                "Coverage",
                "coverage",
                d.coverage.run.to_string(),
                runs(d.coverage.run),
                &d.coverage.why,
            ),
            (
                "Theme accessibility",
                "themes",
                d.themes.themes.to_string(),
                match &d.themes.themes {
                    Themes::None => runs(false),
                    Themes::All => "runs on every theme".to_string(),
                    Themes::Only(names) => format!("runs on {}", names.join(", ")),
                },
                &d.themes.why,
            ),
            (
                "The second pass of the integration tests",
                "second_pass",
                d.second_pass.run.to_string(),
                runs(d.second_pass.run),
                &d.second_pass.why,
            ),
            (
                "The release image build",
                "release_image",
                d.release_image.run.to_string(),
                runs(d.release_image.run),
                &d.release_image.why,
            ),
            (
                "Admin accessibility",
                "admin_modes",
                d.admin_modes.modes.to_string(),
                match &d.admin_modes.modes {
                    Modes::None => runs(false),
                    Modes::All => "runs in every mode".to_string(),
                    Modes::Only(names) => format!("runs in {}", names.join(", ")),
                },
                &d.admin_modes.why,
            ),
            (
                "The Pagefind Harness",
                "harness",
                d.harness.run.to_string(),
                runs(d.harness.run),
                &d.harness.why,
            ),
        ] {
            println!("{output}={value}  ({why})");
            append("GITHUB_OUTPUT", &format!("{output}={value}\n"))?;
            summary.push_str(&format!("- {jobs} {verb}: {why}.\n"));
        }
        let build = release_build(event, &d);
        summary.push_str(&format!(
            "- The release build (the job Build) {}: {}.\n",
            runs(build.run),
            build.why
        ));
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
