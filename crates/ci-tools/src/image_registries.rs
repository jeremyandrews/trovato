//! CI pulls no container image from Docker Hub when a mirror of it exists
//! (B575g; in Rust since B575u).
//!
//! An anonymous Docker Hub pull fails a job whenever Docker Hub's token
//! service has a bad minute (runs 48864127687 and 48866682656:
//! `auth.docker.io/token: 504 Gateway Timeout`). So every image a workflow,
//! the cluster compose file or a CI script names comes from a registry that is
//! not Docker Hub: Docker's own mirror of the official images on Amazon ECR
//! Public (`public.ecr.aws/docker/library/<name>:<tag>`), or the publisher's
//! own registry. An image that has no such mirror stays on Docker Hub only
//! through [`ALLOWED`], each entry with its reason.
//!
//! What resolves to Docker Hub, by Docker's own rule: a reference whose first
//! path component has no `.` or `:` and is not `localhost` (`postgres:16`,
//! `library/postgres:16`, `pgvector/pgvector:pg16`), and anything naming
//! `docker.io`, `index.docker.io` or `registry-1.docker.io`.
//!
//! Where references are looked for:
//!   * `image:` and string `container:` values, `uses: docker://...`;
//!   * `docker run|create|pull` (and `docker container run|create`,
//!     `docker image pull`) commands, the first argument that is not an
//!     option;
//!   * shell or YAML assignments to a name containing IMAGE;
//!   * any `docker.io/...` or bare `library/...` text outside a comment;
//!   * every `docker/build-push-action` step must pass a `BASE_REGISTRY`
//!     build argument that is not Docker Hub, since the Dockerfile's default
//!     is;
//!   * every `docker/setup-buildx-action` step names its builder image
//!     (`driver-opts: image=...`) or uses `driver: docker`, since the action's
//!     default builder image comes from Docker Hub.
//!
//! The patterns, and the Python string semantics they were first written
//! against, are kept exactly ([`crate::pystr`]), so the findings are those of
//! the Python script this replaces, line for line.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;

use crate::pystr::{Twin, re, repr, shlex_split, strip_chars};

/// `repo:tag` (no digest) and why it may still come from Docker Hub.
pub const ALLOWED: &[(&str, &str)] = &[
    (
        "pgvector/pgvector:pg16",
        "pgvector publishes its images only to Docker Hub: no ECR Public or GHCR copy exists (checked 2026-12-14)",
    ),
    (
        "pgvector/pgvector:pg17",
        "pgvector publishes its images only to Docker Hub: no ECR Public or GHCR copy exists (checked 2026-12-14)",
    ),
    (
        "moby/buildkit:buildx-stable-1",
        "docker/setup-buildx-action's builder image; BuildKit publishes it only to Docker Hub (GHCR answers 403, no ECR Public copy from its publisher, checked 2026-12-14)",
    ),
    (
        "trovato-cluster:local",
        "built and loaded in the Cluster job itself; `docker compose up --no-build` never pulls it",
    ),
];

/// Files whose image builds (build-push-action's `BASE_REGISTRY`,
/// setup-buildx's builder image) this check leaves alone, and why.
pub const BUILD_ARG_EXEMPT: &[(&str, &str)] = &[(
    "docker-publish.yml",
    "builds the published release image, which keeps the Dockerfile's default (its outage path is deploy/aws/README.md); no test job runs it",
)];

const HUB_HOSTS: &[&str] = &[
    "docker.io",
    "index.docker.io",
    "registry-1.docker.io",
    "registry.hub.docker.com",
];

/// The advice printed under the findings.
pub const ADVICE: &str = "Pull it from public.ecr.aws/docker/library/<name>:<tag> (official images) or the \
publisher's own registry, same tag; or add it to ALLOWED in \
crates/ci-tools/src/image_registries.rs with the reason no mirror exists.";

fn allowed(name_tag: &str) -> bool {
    ALLOWED.iter().any(|(n, _)| *n == name_tag)
}

const VALUE_FLAGS: &[&str] = &[
    "-a",
    "--attach",
    "-c",
    "--cpu-shares",
    "-e",
    "--env",
    "--env-file",
    "-h",
    "--hostname",
    "-l",
    "--label",
    "--label-file",
    "-m",
    "--memory",
    "--memory-swap",
    "--mount",
    "--name",
    "--network",
    "--net",
    "-p",
    "--publish",
    "--platform",
    "--pull",
    "--restart",
    "-u",
    "--user",
    "-v",
    "--volume",
    "--volumes-from",
    "-w",
    "--workdir",
    "--entrypoint",
    "--add-host",
    "--tmpfs",
    "--cpus",
    "--cpuset-cpus",
    "--cidfile",
    "--log-driver",
    "--log-opt",
    "--health-cmd",
    "--health-interval",
    "--health-retries",
    "--health-timeout",
    "--health-start-period",
    "--ulimit",
    "--device",
    "--cap-add",
    "--cap-drop",
    "--security-opt",
    "--shm-size",
    "--gpus",
    "--ip",
    "--ip6",
    "--dns",
    "--dns-search",
    "--dns-option",
    "--link",
    "--stop-signal",
    "--stop-timeout",
    "--runtime",
    "--cgroupns",
    "--cgroup-parent",
    "--ipc",
    "--pid",
    "--userns",
    "--uts",
    "--expose",
    "--group-add",
    "--sysctl",
    "--storage-opt",
    "--isolation",
    "--detach-keys",
    "--network-alias",
    "--annotation",
    "--pids-limit",
    "--memory-reservation",
    "--health-start-interval",
    "--oom-score-adj",
    "--cpu-period",
    "--cpu-quota",
    "--blkio-weight",
    "--mac-address",
    "--domainname",
    "--kernel-memory",
];
/// `docker pull -a` is --all-tags, not --attach.
const PULL_BOOL_FLAGS: &[&str] = &[
    "-a",
    "--all-tags",
    "-q",
    "--quiet",
    "--disable-content-trust",
];

/// A comment start: whitespace, then `#`.
static COMMENT: LazyLock<Regex> = LazyLock::new(|| re(r"\s#"));
/// Only where a command starts: `echo "docker pull failed"` names no image.
static DOCKER_CMD: LazyLock<Regex> = LazyLock::new(|| {
    re(concat!(
        r"(?:^|[;&|(!{]|\$\(|`|\b(?:if|then|do|else|elif|exec|sudo|time|nohup|env|run:|-)\s",
        r"|\btimeout\s+\S+\s|\b[A-Za-z_][A-Za-z0-9_]*=\S*\s)\s*",
        r"docker\s+(?:container\s+(run|create)|image\s+(pull)|(run|create|pull))\b(.*)",
    ))
});
static COMMAND_SEP: LazyLock<Regex> = LazyLock::new(|| re(r"&&|\|\||;|\|"));
static COMMAND_END: LazyLock<Regex> = LazyLock::new(|| re(r"\s(?:&&|\|\||;|\||>|2>)\s?"));
static IMAGE_KEY: LazyLock<Regex> =
    LazyLock::new(|| re(r#"^\s*(?:-\s+)?['"]?(image|container)['"]?:\s*(\S.*?)\s*$"#));
/// buildx driver options, on the driver-opts line or the lines of its block.
static DRIVER_IMAGE: LazyLock<Regex> = LazyLock::new(|| re(r#"(?:^|[\s,'"])image=([^\s,'"]+)"#));
static FLOW_IMAGE: LazyLock<Regex> =
    LazyLock::new(|| re(r#"[{,]\s*['"]?image['"]?:\s*([^,}\s]+)"#));
static USES_DOCKER: LazyLock<Regex> = LazyLock::new(|| re(r#"\buses:\s*['"]?(docker://[^\s'"]+)"#));
static IMAGE_ASSIGN: LazyLock<Regex> = LazyLock::new(|| {
    re(r#"\b[A-Za-z0-9_]*(?:IMAGE|_image)[A-Za-z0-9_]*['"]?\s*(?:=|:\s)\s*\[?['"]?([^\s'",\]]+)"#)
});
static REF_CHARS: LazyLock<Regex> = LazyLock::new(|| re(r"[:/@]"));
/// Docker Hub text. Python wrote it with a lookbehind, `(?<![\w./-])`, which
/// `regex` lacks; [`hub_text`] applies it by hand.
static HUB_TEXT: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?:(?:index\.|registry-1\.|registry\.hub\.)?docker\.(?:io|com)/[\w./:@-]+|library/[a-z0-9][\w./:@-]*)",
    )
});
static HUB_TEXT_BEFORE: LazyLock<Regex> = LazyLock::new(|| re(r"^[\w./-]$"));
static BUILD_PUSH: LazyLock<Regex> =
    LazyLock::new(|| re(r#"\buses:\s*['"]?docker/build-push-action@"#));
static BASE_REGISTRY: LazyLock<Regex> = LazyLock::new(|| re(r#"BASE_REGISTRY=([^\s'"]+)"#));
static SETUP_BUILDX: LazyLock<Regex> =
    LazyLock::new(|| re(r#"\buses:\s*['"]?docker/setup-buildx-action@"#));
static NEXT_STEP: LazyLock<Regex> = LazyLock::new(|| re(r"\n\s*- (?:uses|name|run|id|if):"));
static DRIVER_DOCKER: LazyLock<Regex> = LazyLock::new(|| re(r"(?m)\bdriver:\s*docker\s*$"));
static DRIVER_OPTS_IMAGE: LazyLock<Regex> = LazyLock::new(|| re(r"(?s)driver-opts:.*\bimage=\S"));

/// A reference with surrounding space, quotes and `docker://` removed.
fn bare_ref(r: &Twin) -> String {
    let stripped = r.strip().o;
    let unquoted = strip_chars(&stripped, &['\'', '"']);
    unquoted
        .strip_prefix("docker://")
        .unwrap_or(unquoted)
        .to_string()
}

/// The registry host a reference resolves to, or `None` for a variable.
fn registry_of(r: &Twin) -> Option<String> {
    let r = bare_ref(r);
    if r.is_empty() || r.contains('$') || r.contains("{{") {
        return None;
    }
    // A Docker action's `runs: image: Dockerfile` builds, it does not pull.
    if r == "Dockerfile" || r.ends_with("/Dockerfile") {
        return None;
    }
    let Some((first, _)) = r.split_once('/') else {
        return Some("docker.io".to_string());
    };
    if first.contains('.') || first.contains(':') || first == "localhost" {
        return Some(first.to_lowercase());
    }
    Some("docker.io".to_string())
}

/// The reference without its digest.
fn name_tag(r: &Twin) -> String {
    let r = bare_ref(r);
    match r.split_once('@') {
        Some((name, _)) => name.to_string(),
        None => r,
    }
}

/// The line without a trailing shell or YAML comment.
fn strip_comment(line: &Twin) -> Twin {
    if line.s.trim_start().starts_with('#') {
        return Twin::default();
    }
    match COMMENT.find(&line.s) {
        Some(m) => line.slice(0..m.start()),
        None => line.clone(),
    }
}

/// (line number, text) with backslash continuations joined.
fn logical_lines(text: &str) -> Vec<(usize, Twin)> {
    let mut out = Vec::new();
    let mut buf = Twin::default();
    let mut start = None;
    let mut pending = false;
    for (i, raw) in Twin::lines(text).iter().enumerate() {
        let n = i + 1;
        let line = strip_comment(raw);
        let begin = *start.get_or_insert(n);
        let trimmed = line.rstrip();
        if trimmed.s.ends_with('\\') {
            buf.push(&trimmed.slice(0..trimmed.s.len() - 1));
            buf.push_str(" ");
            pending = true;
            continue;
        }
        buf.push(&line);
        out.push((begin, std::mem::take(&mut buf)));
        start = None;
        pending = false;
    }
    if pending && let Some(begin) = start {
        out.push((begin, buf));
    }
    out
}

/// The image of every docker command on the line, one per command.
fn docker_command_images(line: &Twin) -> Vec<String> {
    let mut images = Vec::new();
    let mut last = 0;
    for m in COMMAND_SEP.find_iter(&line.s) {
        images.extend(command_image(&line.slice(last..m.start())));
        last = m.end();
    }
    images.extend(command_image(&line.slice(last..line.s.len())));
    images
}

fn command_image(line: &Twin) -> Option<String> {
    let caps = DOCKER_CMD.captures(&line.s)?;
    let sub = caps
        .get(1)
        .or_else(|| caps.get(2))
        .or_else(|| caps.get(3))
        .map(|m| m.as_str())?;
    let rest_range = caps.get(4)?.range();
    // Stop at the end of this command.
    let mut rest = Twin::default();
    rest.push_str(" ");
    rest.push(&line.slice(rest_range));
    if let Some(m) = COMMAND_END.find(&rest.s) {
        rest = rest.slice(0..m.start());
    }
    let words: Vec<String> = match shlex_split(&rest.o) {
        Ok(words) => words,
        Err(_) => rest.split_whitespace().into_iter().map(|w| w.o).collect(),
    };
    let mut i = 0;
    while i < words.len() {
        let w = &words[i];
        if w.starts_with('-') {
            let takes_value = !w.contains('=')
                && VALUE_FLAGS.contains(&w.as_str())
                && !(sub == "pull" && PULL_BOOL_FLAGS.contains(&w.as_str()));
            i += if takes_value { 2 } else { 1 };
            continue;
        }
        return Some(w.trim_end_matches([';', '&', '|', ')', '`']).to_string());
    }
    None
}

/// Every Docker Hub text match on the line: [`HUB_TEXT`] where the character
/// before it is not a word character, `.`, `/` or `-`.
fn hub_text(line: &Twin) -> Vec<Twin> {
    let mut out = Vec::new();
    let mut pos = 0;
    while let Some(m) = HUB_TEXT.find_at(&line.s, pos) {
        let before = line.s[..m.start()].chars().next_back();
        let ok = before.is_none_or(|c| {
            let mut buf = [0u8; 4];
            !HUB_TEXT_BEFORE.is_match(c.encode_utf8(&mut buf))
        });
        if ok {
            out.push(line.slice(m.range()));
            pos = m.end();
        } else {
            pos = m.start() + line.s[m.start()..].chars().next().map_or(1, char::len_utf8);
        }
        if pos > line.s.len() {
            break;
        }
    }
    out
}

/// What one file holds.
#[derive(Debug, Default)]
pub struct FileReport {
    /// One message per finding, without the `::error::` prefix.
    pub problems: Vec<String>,
    /// Every non variable reference's `repo:tag`, for the stale allowlist rule.
    pub seen: Vec<String>,
}

/// Checks one file's text. `file_name` decides [`BUILD_ARG_EXEMPT`]; `rel` is
/// how findings name the file.
pub fn check_text(text: &str, file_name: &str, rel: &str) -> FileReport {
    let mut report = FileReport::default();
    let mut done: HashSet<(usize, String)> = HashSet::new();
    let mut consider = |report: &mut FileReport, n: usize, r: &Twin, how: &str| {
        let Some(reg) = registry_of(r) else {
            return;
        };
        let nt = name_tag(r);
        report.seen.push(nt.clone());
        if !done.insert((n, r.o.clone())) {
            return;
        }
        if HUB_HOSTS.contains(&reg.as_str()) && !allowed(&nt) {
            report.problems.push(format!(
                "{rel}:{n}: {how} {} resolves to Docker Hub",
                repr(&r.o)
            ));
        }
    };

    let lines = logical_lines(text);
    for (k, (n, line)) in lines.iter().enumerate() {
        let n = *n;
        if let Some(caps) = IMAGE_KEY.captures(&line.s)
            && let (Some(key), Some(val)) = (caps.get(1), caps.get(2))
        {
            let how = format!("{}:", key.as_str());
            let val = line.slice(val.range());
            if val.o.starts_with(['|', '>']) {
                // A block scalar: the value is on the next line that has one.
                for (n2, value) in lines.iter().skip(k + 1).take(3) {
                    let v = value.strip();
                    if !v.o.is_empty() {
                        consider(&mut report, *n2, &v, &how);
                        break;
                    }
                }
            } else if !val.o.starts_with('{') {
                consider(&mut report, n, &val, &how);
            }
        }
        for c in DRIVER_IMAGE.captures_iter(&line.s) {
            if let Some(g) = c.get(1) {
                consider(
                    &mut report,
                    n,
                    &line.slice(g.range()),
                    "buildx driver image",
                );
            }
        }
        for c in FLOW_IMAGE.captures_iter(&line.s) {
            if let Some(g) = c.get(1) {
                consider(&mut report, n, &line.slice(g.range()), "image:");
            }
        }
        for c in USES_DOCKER.captures_iter(&line.s) {
            if let Some(g) = c.get(1) {
                consider(&mut report, n, &line.slice(g.range()), "uses:");
            }
        }
        for image in docker_command_images(line) {
            consider(&mut report, n, &Twin::new(&image), "docker command image");
        }
        for c in IMAGE_ASSIGN.captures_iter(&line.s) {
            if let Some(g) = c.get(1) {
                let val = line.slice(g.range());
                if REF_CHARS.is_match(&val.o)
                    && !["./", "/", "http://", "https://"]
                        .iter()
                        .any(|p| val.o.starts_with(p))
                {
                    consider(&mut report, n, &val, "image assignment");
                }
            }
        }
        for m in hub_text(line) {
            if !allowed(&name_tag(&m)) {
                report
                    .problems
                    .push(format!("{rel}:{n}: {} names Docker Hub", repr(&m.o)));
            }
        }
    }

    if !BUILD_ARG_EXEMPT.iter().any(|(f, _)| *f == file_name) {
        report.problems.extend(check_build_args(text, rel));
        report.problems.extend(check_buildx_builder(text, rel));
    }
    report
}

fn join_uncommented(lines: &[Twin]) -> Twin {
    let mut body = Twin::default();
    for (i, l) in lines.iter().enumerate() {
        if i > 0 {
            body.push_str("\n");
        }
        body.push(&strip_comment(l));
    }
    body
}

/// Every docker/build-push-action step sets a non Docker Hub `BASE_REGISTRY`.
fn check_build_args(text: &str, rel: &str) -> Vec<String> {
    let mut problems = Vec::new();
    let lines = Twin::lines(text);
    for (i, line) in lines.iter().enumerate() {
        if !BUILD_PUSH.is_match(&line.s) {
            continue;
        }
        let indent = (line.o.len() - line.o.trim_start_matches([' ', '-']).len()) as isize;
        let mut step = vec![line.clone()];
        for nxt in &lines[i + 1..] {
            let stripped = nxt.o.trim_start_matches(' ');
            let lead = (nxt.o.len() - stripped.len()) as isize;
            if !stripped.is_empty()
                && (lead < indent || stripped.starts_with("- ") && lead <= indent - 2)
            {
                break;
            }
            step.push(nxt.clone());
        }
        let body = join_uncommented(&step);
        match BASE_REGISTRY.captures(&body.s).and_then(|c| c.get(1)) {
            None => problems.push(format!(
                "{rel}:{}: docker/build-push-action without a BASE_REGISTRY build argument \
                 (the Dockerfile defaults to Docker Hub)",
                i + 1
            )),
            Some(g) => {
                let value = body.slice(g.range());
                let mut probe = value.clone();
                probe.push_str("/x:y");
                if registry_of(&probe).is_some_and(|r| HUB_HOSTS.contains(&r.as_str())) {
                    problems.push(format!(
                        "{rel}:{}: BASE_REGISTRY={} is Docker Hub",
                        i + 1,
                        value.o
                    ));
                }
            }
        }
    }
    problems
}

/// setup-buildx-action pulls a BuildKit image unless told which (or
/// `driver: docker`).
fn check_buildx_builder(text: &str, rel: &str) -> Vec<String> {
    let mut problems = Vec::new();
    let lines = Twin::lines(text);
    for (i, line) in lines.iter().enumerate() {
        if !SETUP_BUILDX.is_match(&line.s) {
            continue;
        }
        let body = join_uncommented(&lines[i..(i + 12).min(lines.len())]);
        let mut step = body.s.split("\n- ").next().unwrap_or_default();
        if let Some(m) = NEXT_STEP.find(step) {
            step = &step[..m.start()];
        }
        if DRIVER_DOCKER.is_match(step) {
            continue;
        }
        if !DRIVER_OPTS_IMAGE.is_match(step) {
            problems.push(format!(
                "{rel}:{}: docker/setup-buildx-action without driver-opts image=...: \
                 it pulls moby/buildkit from Docker Hub unseen",
                i + 1
            ));
        }
    }
    problems
}

/// The repository root: two levels above this crate.
pub fn repo_root() -> PathBuf {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let root = manifest.parent().and_then(Path::parent).unwrap_or(manifest);
    crate::paths::resolve(root)
}

/// The files checked when none are named: the workflows, the composite
/// actions, the compose files, and the scripts under `scripts/` that are not
/// tests.
pub fn default_files(root: &Path) -> Vec<PathBuf> {
    use crate::paths::{glob_name, walk};
    let yml = |name: &str, prefix: &str| {
        name.strip_prefix(prefix).is_some_and(|rest| {
            rest.ends_with("ml") && rest.find(".y").is_some_and(|i| i + 2 <= rest.len() - 2)
        })
    };
    let mut files = glob_name(&root.join(".github/workflows"), |n| yml(n, ""));
    let mut actions: Vec<PathBuf> = walk(&root.join(".github/actions"))
        .into_iter()
        .filter(|p| {
            p.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                n.strip_prefix("action.y")
                    .is_some_and(|r| r.ends_with("ml"))
            })
        })
        .collect();
    actions.sort();
    files.extend(actions);
    files.extend(glob_name(root, |n| yml(n, "docker-compose")));
    let mut scripts = walk(&root.join("scripts"));
    scripts.sort();
    for f in scripts {
        let Some(name) = f.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let (stem, suffix) = crate::paths::stem_suffix(name);
        if !matches!(suffix, ".sh" | ".py" | ".bash") {
            continue;
        }
        // Test scripts feed the checks made up workflows and Dockerfiles; they
        // pull nothing.
        if stem.ends_with("-test") || stem.ends_with("_test") {
            continue;
        }
        files.push(f);
    }
    files
}

/// Runs the check as the command line does: on `args`, or on
/// [`default_files`] (with the stale allowlist rule) when there are none.
/// Writes the findings to `out` and errors to `err`; returns the exit code:
/// 0 clean, 1 a finding or an unreadable file's text, 2 a file missing.
pub fn run(
    args: &[std::ffi::OsString],
    root: &Path,
    out: &mut impl std::io::Write,
    err: &mut impl std::io::Write,
) -> std::io::Result<i32> {
    let explicit = !args.is_empty();
    let files: Vec<PathBuf> = if explicit {
        args.iter()
            .map(|a| crate::paths::resolve(Path::new(a)))
            .collect()
    } else {
        default_files(root)
    };
    let mut problems = Vec::new();
    let mut seen = HashSet::new();
    for f in &files {
        if !f.is_file() {
            writeln!(err, "cannot read {}", crate::paths::display(f))?;
            return Ok(2);
        }
        let rel = f.strip_prefix(root).unwrap_or(f);
        let text = match std::fs::read(f).map(String::from_utf8) {
            Ok(Ok(text)) => text,
            Ok(Err(e)) => {
                writeln!(err, "{}: not UTF-8: {e}", crate::paths::display(f))?;
                return Ok(1);
            }
            Err(e) => {
                writeln!(err, "{}: {e}", crate::paths::display(f))?;
                return Ok(1);
            }
        };
        let name = f.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        let report = check_text(&text, name, &crate::paths::display(rel));
        problems.extend(report.problems);
        seen.extend(report.seen);
    }
    if !explicit {
        let mut stale: Vec<&str> = ALLOWED
            .iter()
            .map(|(n, _)| *n)
            .filter(|n| !seen.contains(*n))
            .collect();
        stale.sort_unstable();
        for s in stale {
            problems.push(format!(
                "ALLOWED names {}, which nothing uses any more: remove it",
                repr(s)
            ));
        }
    }
    for p in &problems {
        writeln!(out, "::error::{p}")?;
    }
    if !problems.is_empty() {
        writeln!(out, "{ADVICE}")?;
        return Ok(1);
    }
    writeln!(
        out,
        "no Docker Hub image outside the allowlist in {} files",
        files.len()
    )?;
    Ok(0)
}

#[cfg(test)]
mod tests;
