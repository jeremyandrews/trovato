//! No CI job and no Compose file connects the kernel or a test as a superuser.
//!
//! A superuser passes every privilege check, so a job that connects as one
//! hides what fails on a real site. A PostgreSQL service makes the role it is
//! told in `POSTGRES_USER` a superuser, so that name is [`SUPERUSER`] and
//! nothing but the step that makes the plain role (`scripts/ci-database-role.sh`,
//! or `docker/postgres/init` under Compose) may connect as it.
//!
//! This reads the files line by line, in the block style they are written in. It
//! runs as a unit test on the repository's own files, and what it cannot see (a
//! server a script starts) the step's own check and `database_role_test` do.

use std::path::Path;

/// The one name a server's superuser has.
pub const SUPERUSER: &str = "trovato_superuser";

/// The step that makes the plain role and fails if it is a superuser.
const STEP: &str = "run: ./scripts/ci-database-role.sh";

/// The only variable that may hold a URL of the superuser.
const SETUP_URL: &str = "SUPERUSER_DATABASE_URL:";

/// The Compose files a kernel runs against.
pub const COMPOSE_FILES: [&str; 2] = ["docker-compose.yml", "docker-compose.cluster.yml"];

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

/// Whether `line` names a PostgreSQL image, for a service or a container.
fn is_server(line: &str) -> bool {
    let line = line.trim_start_matches("- ");
    line.strip_prefix("image:").is_some_and(|image| {
        let name = image.trim().trim_matches(['"', '\'']);
        let name = name.split('@').next().unwrap_or(name);
        let name = name.rsplit('/').next().unwrap_or(name);
        name.contains("postgres") || name.contains("pgvector")
    })
}

/// What is wrong with the lines of one server's `POSTGRES_USER`s in `block`.
fn wrong_users(block: &[&str]) -> Option<String> {
    let users: Vec<&str> = block
        .iter()
        .filter_map(|line| line.trim_start_matches("- ").strip_prefix("POSTGRES_USER"))
        .map(|rest| {
            rest.trim_start_matches([':', '='])
                .trim()
                .trim_matches(['"', '\''])
        })
        .collect();
    (users.is_empty() || users.iter().any(|user| *user != SUPERUSER)).then(|| {
        format!("its PostgreSQL server must have POSTGRES_USER: {SUPERUSER}, not {users:?}: that role is a superuser")
    })
}

/// The findings in a workflow's `text`, each starting with `name` and the job.
pub fn check_workflow(name: &str, text: &str) -> Vec<String> {
    let mut findings = Vec::new();
    let mut jobs: Vec<(&str, Vec<&str>)> = Vec::new();
    let mut in_jobs = false;
    for (number, line) in text.lines().enumerate() {
        let code = code(line);
        if code.contains(&format!("{SUPERUSER}:")) && !code.starts_with(SETUP_URL) {
            findings.push(format!(
                "{name}:{}: only {SETUP_URL} of the step that makes the role may connect as {SUPERUSER}",
                number + 1
            ));
        }
        if !line.starts_with([' ', '#']) && !code.is_empty() {
            in_jobs = code == "jobs:";
        } else if in_jobs
            && line.starts_with("  ")
            && !line.starts_with("   ")
            && code.ends_with(':')
        {
            jobs.push((code.trim_end_matches(':'), Vec::new()));
        } else if let Some((_, lines)) = jobs.last_mut()
            && in_jobs
        {
            lines.push(code);
        }
    }
    for (job, lines) in jobs {
        if !lines.iter().any(|line| is_server(line)) {
            continue;
        }
        if let Some(wrong) = wrong_users(&lines) {
            findings.push(format!("{name}: job {job}: {wrong}"));
        }
        if !lines
            .iter()
            .any(|line| line.trim_start_matches("- ") == STEP)
        {
            findings.push(format!("{name}: job {job}: no step `{STEP}`"));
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
    if text.contains(&format!("{SUPERUSER}:")) {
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
    for name in COMPOSE_FILES {
        findings.extend(check_compose(
            name,
            &std::fs::read_to_string(root.join(name))?,
        ));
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
