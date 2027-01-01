//! No CI job and no Compose file connects the kernel or a test as a superuser.
//!
//! A superuser passes every privilege check, so a job that connects as one
//! hides what fails on a real site. A PostgreSQL service makes the role it is
//! told in `POSTGRES_USER` a superuser, so that name is [`SUPERUSER`] and
//! nothing but the step that makes the plain role (`scripts/ci-database-role.sh`,
//! or `docker/postgres/init` under Compose) may connect as it.
//!
//! This reads the files line by line, in the block style they are written in. It
//! runs as a unit test on the repository's own files. It cannot see a server that
//! a script starts: there the script's own check and `database_role_test` do.

use std::path::Path;

/// The one name a server's superuser has.
pub const SUPERUSER: &str = "trovato_superuser";

/// The step that makes the plain role and fails if it is a superuser.
const STEP: &str = "run: ./scripts/ci-database-role.sh";

/// The only variable that may hold a URL of the superuser.
const SETUP_URL: &str = "SUPERUSER_DATABASE_URL:";

/// The Compose files with a PostgreSQL server that need not have the roles, and
/// why. Every other tracked one with such a server must.
pub const COMPOSE_EXCEPTIONS: [(&str, &str); 2] = [
    (
        ".github/docker-compose.cluster.ci.yml",
        "laid over docker-compose.cluster.yml: only the images",
    ),
    (
        "deploy/hosted/studio/compose.yaml",
        "a live installation whose volume has a superuser: moving it is its operator's decision",
    ),
];

/// `line` without its comment, trimmed. A `#` starts a comment at the start or
/// after a space.
fn code(line: &str) -> &str {
    let end = if line.trim_start().starts_with('#') {
        0
    } else {
        line.find(" #").unwrap_or(line.len())
    };
    line[..end].trim()
}

/// Whether `image` is a PostgreSQL server, whatever its registry and tag.
fn is_postgres(image: &str) -> bool {
    let name = image.trim().trim_matches(['"', '\'']);
    let name = name.split('@').next().unwrap_or(name);
    let name = name.rsplit('/').next().unwrap_or(name);
    name.contains("postgres") || name.contains("pgvector")
}

/// The superuser `line` gives a server, if it sets one: `POSTGRES_USER: name` or
/// `POSTGRES_USER=name`, and not a use of the variable, `${POSTGRES_USER}`.
fn superuser_set(line: &str) -> Option<&str> {
    let (before, after) = line.split_once("POSTGRES_USER")?;
    if before.ends_with(['{', '$']) {
        return None;
    }
    let value = after.strip_prefix([':', '='])?.trim();
    let value = value.split_whitespace().next().unwrap_or_default();
    Some(value.trim_matches(['"', '\'']))
}

/// Whether `line` starts a PostgreSQL server, as a service or with `docker run`,
/// or sets the superuser of one whose image is a variable.
fn is_server(line: &str) -> bool {
    let line = line.trim_start_matches("- ");
    line.strip_prefix("image:").is_some_and(is_postgres)
        || superuser_set(line).is_some()
        || line
            .split_once("docker run")
            .is_some_and(|(_, args)| args.split_whitespace().any(is_postgres))
}

/// How many servers `lines` start. The name of a superuser belongs to the image
/// beside it, so it counts only where no image is seen.
fn servers(lines: &[&str]) -> usize {
    let count = |of: &dyn Fn(&str) -> bool| lines.iter().filter(|line| of(line)).count();
    let images =
        count(&|line| is_server(line) && (line.contains("image:") || line.contains("docker run")));
    images.max(count(&|line| superuser_set(line).is_some()))
}

/// The lines of each step of a job, from its `- ` to the next at that depth.
fn steps<'a>(lines: &[(usize, &'a str)]) -> Vec<Vec<&'a str>> {
    let mut steps: Vec<Vec<&str>> = Vec::new();
    let mut at = None;
    for &(indent, line) in lines {
        if line == "steps:" {
            at = Some(None);
        } else if let Some(depth) = &mut at {
            if line.starts_with("- ") && depth.is_none_or(|d| indent <= d) {
                *depth = Some(indent);
                steps.push(Vec::new());
            }
            if let Some(step) = steps.last_mut() {
                step.push(line.trim_start_matches("- "));
            }
        }
    }
    steps
}

/// What is wrong with the lines of one server's `POSTGRES_USER`s in `block`.
fn wrong_users(block: &[&str]) -> Option<String> {
    let users: Vec<&str> = block
        .iter()
        .filter_map(|line| superuser_set(line))
        .collect();
    (users.is_empty() || users.iter().any(|user| *user != SUPERUSER)).then(|| {
        format!("its PostgreSQL server must have POSTGRES_USER: {SUPERUSER}, not {users:?}: that role is a superuser")
    })
}

/// The findings in a workflow's `text`, each starting with `name` and the job.
pub fn check_workflow(name: &str, text: &str) -> Vec<String> {
    let mut findings = Vec::new();
    let mut jobs: Vec<(&str, Vec<(usize, &str)>)> = Vec::new();
    let mut in_jobs = false;
    let mut has_jobs = false;
    for (number, line) in text.lines().enumerate() {
        let code = code(line);
        let names_it = code.contains(SUPERUSER);
        let as_server =
            superuser_set(code) == Some(SUPERUSER) && code.matches(SUPERUSER).count() == 1;
        if names_it && !as_server && !code.starts_with(SETUP_URL) {
            findings.push(format!(
                "{name}:{}: only {SETUP_URL} of the step that makes the role may connect as {SUPERUSER}",
                number + 1
            ));
        }
        if !line.starts_with([' ', '#']) && !code.is_empty() {
            in_jobs = code == "jobs:";
            has_jobs |= in_jobs;
        } else if in_jobs
            && line.starts_with("  ")
            && !line.starts_with("   ")
            && code.ends_with(':')
        {
            jobs.push((code.trim_end_matches(':'), Vec::new()));
        } else if let Some((_, lines)) = jobs.last_mut()
            && in_jobs
        {
            lines.push((line.len() - line.trim_start().len(), code));
        }
    }
    if has_jobs && jobs.is_empty() {
        findings.push(format!(
            "{name}: no job could be read: indent the jobs with two spaces"
        ));
    }
    for (job, indented) in jobs {
        let lines: Vec<&str> = indented.iter().map(|(_, line)| *line).collect();
        if lines.iter().any(|line| line.contains("HOST_AUTH_METHOD")) {
            findings.push(format!(
                "{name}: job {job}: POSTGRES_HOST_AUTH_METHOD lets anyone in as {SUPERUSER}"
            ));
        }
        let servers = servers(&lines);
        if servers == 0 {
            continue;
        }
        if let Some(wrong) = wrong_users(&lines) {
            findings.push(format!("{name}: job {job}: {wrong}"));
        }
        // A step that may not run, or may fail, proves nothing.
        let made = steps(&indented)
            .iter()
            .filter(|step| {
                step.contains(&STEP)
                    && !step.iter().any(|line| {
                        line.starts_with("if:") || line.starts_with("continue-on-error:")
                    })
            })
            .count();
        if made < servers {
            findings.push(format!(
                "{name}: job {job}: {servers} PostgreSQL server(s), but {made} step(s) `{STEP}` that always run"
            ));
        }
    }
    findings
}

/// The findings in a Compose file's `text`.
pub fn check_compose(name: &str, text: &str) -> Vec<String> {
    let lines: Vec<&str> = text.lines().map(code).collect();
    let mut findings = Vec::new();
    if let Some(wrong) = wrong_users(&lines) {
        findings.push(format!("{name}: {wrong}"));
    }
    if !lines.contains(&"- ./docker/postgres/init:/docker-entrypoint-initdb.d:ro") {
        findings.push(format!(
            "{name}: docker/postgres/init is not mounted, so nothing makes the plain role"
        ));
    }
    if lines
        .iter()
        .any(|line| line.contains(&format!("//{SUPERUSER}")) || line.contains("HOST_AUTH_METHOD"))
    {
        findings.push(format!("{name}: nothing may connect as {SUPERUSER}"));
    }
    findings
}

/// Every finding in the workflows and Compose files of the repository at `root`.
///
/// # Errors
///
/// When a file cannot be read, or no workflow is there.
pub fn check(root: &Path) -> std::io::Result<Vec<String>> {
    let mut findings = Vec::new();
    let mut seen = 0;
    for entry in std::fs::read_dir(root.join(".github/workflows"))? {
        let path = entry?.path();
        if path.extension().is_some_and(|e| e == "yml" || e == "yaml") {
            seen += 1;
            let name = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .display()
                .to_string();
            findings.extend(check_workflow(&name, &std::fs::read_to_string(&path)?));
        }
    }
    if seen == 0 {
        return Err(std::io::Error::other("no workflow found"));
    }
    let files = std::process::Command::new("git")
        .current_dir(root)
        .args(["ls-files", "--", "*compose*.yml", "*compose*.yaml"])
        .output()?;
    let files = String::from_utf8_lossy(&files.stdout);
    if !files.lines().any(|name| name == "docker-compose.yml") {
        return Err(std::io::Error::other("git lists no docker-compose.yml"));
    }
    for name in files.lines() {
        if COMPOSE_EXCEPTIONS.iter().any(|(file, _)| *file == name) {
            continue;
        }
        let text = std::fs::read_to_string(root.join(name))?;
        if text.lines().any(|line| is_server(code(line))) {
            findings.extend(check_compose(name, &text));
        }
    }
    findings.sort();
    Ok(findings)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const GOOD: &str = "on: push
jobs:
  test:
    services:
      postgres:
        image: ghcr.io/x/ci-mirror/pgvector:pg16
        env:
          POSTGRES_USER: trovato_superuser
    env:
      DATABASE_URL: postgres://trovato:trovato@localhost:5432/t
    steps:
      - uses: actions/checkout@v5
      - name: Make the database role
        env:
          SUPERUSER_DATABASE_URL: postgres://trovato_superuser:trovato@localhost:5432/t
        run: ./scripts/ci-database-role.sh
  other:
    steps:
      - run: cargo fmt
";

    #[test]
    fn this_repository_connects_as_no_superuser() {
        let findings = check(&crate::paths::repo_root()).unwrap();
        assert!(findings.is_empty(), "{findings:#?}");
    }

    /// `CI_DATABASE_TUNING` gives a job's server settings no real site has, so only
    /// the jobs that run the integration targets ask for it, where it saves time.
    #[test]
    fn only_the_integration_jobs_tune_their_server() {
        let mut tuned = Vec::new();
        let workflows = crate::paths::repo_root().join(".github/workflows");
        for entry in std::fs::read_dir(workflows).unwrap() {
            let text = std::fs::read_to_string(entry.unwrap().path()).unwrap();
            let mut job = "";
            for line in text.lines() {
                let indent = line.len() - line.trim_start().len();
                let code = code(line);
                if indent == 2 && code.ends_with(':') {
                    job = code.trim_end_matches(':');
                } else if code.starts_with("CI_DATABASE_TUNING") {
                    tuned.push(job.to_string());
                }
            }
        }
        tuned.sort();
        assert_eq!(tuned, ["coverage", "flake-gate", "flake-hunt", "test"]);
    }

    #[test]
    fn a_job_that_makes_its_role_passes() {
        assert_eq!(check_workflow("w", GOOD), Vec::<String>::new());
    }

    #[test]
    fn a_job_on_the_servers_own_role_fails() {
        for (from, to) in [
            ("POSTGRES_USER: trovato_superuser", "POSTGRES_USER: trovato"),
            ("          POSTGRES_USER: trovato_superuser\n", ""),
            ("        run: ./scripts/ci-database-role.sh\n", ""),
            (
                "        run: ./scripts/ci-database-role.sh",
                "        # run: ./scripts/ci-database-role.sh",
            ),
            (
                "        run: ./scripts/ci-database-role.sh",
                "        run: ./scripts/ci-database-role.sh --check || true",
            ),
            (
                "DATABASE_URL: postgres://trovato:",
                "DATABASE_URL: postgres://trovato_superuser:",
            ),
        ] {
            let bad = GOOD.replacen(from, to, 1);
            assert_ne!(bad, GOOD, "{from}");
            assert_eq!(check_workflow("w", &bad).len(), 1, "{to}: {bad}");
        }
    }

    #[test]
    fn a_job_that_goes_round_the_step_fails() {
        let run = "        run: ./scripts/ci-database-role.sh\n";
        for (from, to) in [
            (run, format!("{run}        if: false\n")),
            (run, format!("{run}        continue-on-error: true\n")),
            (
                "      - run: cargo fmt",
                "      - run: docker run -d -e POSTGRES_USER=trovato_superuser reg/postgres:16".into(),
            ),
            (
                "    env:\n      DATABASE_URL",
                "      other:\n        image: postgres:17\n    env:\n      DATABASE_URL".into(),
            ),
            (
                "      - run: cargo fmt",
                "      - run: PGUSER=trovato_superuser cargo test".into(),
            ),
            (
                "postgres://trovato:trovato@",
                "postgres://trovato_superuser@".into(),
            ),
            (
                "          POSTGRES_USER: trovato_superuser\n",
                "          POSTGRES_USER: trovato_superuser\n          POSTGRES_HOST_AUTH_METHOD: trust\n".into(),
            ),
        ] {
            let bad = GOOD.replacen(from, &to, 1);
            assert_ne!(bad, GOOD, "{from}");
            assert_eq!(
                check_workflow("w", &bad).len(),
                1,
                "{to}: {:?}",
                check_workflow("w", &bad)
            );
        }
        // An image that is a variable, and jobs this cannot read.
        let variable = GOOD.replace("ghcr.io/x/ci-mirror/pgvector:pg16", "${{ matrix.db }}");
        assert_eq!(check_workflow("w", &variable), Vec::<String>::new());
        let variable =
            variable.replace("POSTGRES_USER: trovato_superuser", "POSTGRES_USER: trovato");
        assert_eq!(check_workflow("w", &variable).len(), 1);
        let deep = "jobs:\n    a:\n        steps:\n            - run: true\n";
        assert_eq!(check_workflow("w", deep).len(), 1);
    }

    #[test]
    fn a_job_that_copies_the_old_service_fails_whatever_the_image_is_called() {
        for image in [
            "postgres:16",
            "\"postgres:17@sha256:ab\"",
            "pgvector/pgvector:pg17",
            "reg:5000/postgres",
        ] {
            let text = format!(
                "jobs:\n  a:\n    services:\n      db:\n        image: {image}\n        env:\n          POSTGRES_USER: trovato\n    steps:\n      - run: true\n"
            );
            assert_eq!(check_workflow("w", &text).len(), 2, "{image}");
        }
    }

    #[test]
    fn a_compose_file_without_the_init_files_or_with_its_own_superuser_fails() {
        let good = "    environment:\n      POSTGRES_USER: trovato_superuser\n    volumes:\n      - ./docker/postgres/init:/docker-entrypoint-initdb.d:ro\n";
        assert_eq!(check_compose("c", good), Vec::<String>::new());
        assert_eq!(
            check_compose("c", &good.replace("trovato_superuser", "trovato")).len(),
            1
        );
        assert_eq!(
            check_compose("c", &good.replace("      - ./docker", "      # ./docker")).len(),
            1
        );
    }
}
