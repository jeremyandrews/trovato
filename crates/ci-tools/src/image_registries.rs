//! CI pulls every container image from its own mirror, and nothing else
//! pulls from Docker Hub when a mirror of it exists (B575g; in Rust since
//! B575u; the CI mirror since B620).
//!
//! THE CI MIRROR (B620). Anonymous pulls from Amazon ECR Public share a
//! 500 GB a month limit per source IP, and GitHub hosted runners share IPs, so
//! CI jobs failed with `toomanyrequests: Data limit exceeded` however often
//! they were rerun. So a file under `.github/` (a workflow, a composite
//! action, the Cluster job's compose override) names an image only as
//! `ghcr.io/jeremyandrews/ci-mirror/<repo>:<tag>`, pulled with the workflow's
//! own `GITHUB_TOKEN`, and only an image [`MIRROR_WORKFLOW`]'s
//! `MIRROR_IMAGES` list carries; a pinned digest must be the list's. Its build arguments set
//! `BASE_REGISTRY` to the mirror itself, the Dockerfile's base images must be
//! in the list at the digests the Dockerfile pins (and no stage pulls around
//! `${BASE_REGISTRY}`), any `public.ecr.aws` text or variable image fails, a
//! job that names the mirror must be granted `packages: read` (by its own
//! `permissions:` when it has them), a mirrored service carries
//! `credentials:`, and the cluster starts with an override naming the
//! mirror's copy of each of its images.
//! The mirror workflow itself is the one file that names the sources.
//!
//! What stays outside the mirror, by the rules below for files outside
//! `.github/`: the scripts CI runs that also run on a developer's machine.
//! Each keeps its publisher's own registry, as before, which no anonymous
//! pull limit has failed: MinIO from Chainguard
//! (`cgr.dev`, scripts/ci-start-minio.sh, whose publisher no longer ships
//! community images to Docker Hub), tflint and trivy from their publishers'
//! GHCR (scripts/ci-infra-check.sh). And the compose files, which keep
//! ECR Public and the allowlisted Docker Hub images for local use; CI starts
//! the cluster with [`CLUSTER_OVERRIDE`] over them.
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
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;

use crate::pystr::{Twin, re, repr, shlex_split, strip_chars};

/// `repo:tag` (no digest) and why it may still come from Docker Hub, in a
/// file outside `.github/` (CI's own files pull only from the mirror).
pub const ALLOWED: &[(&str, &str)] = &[
    (
        "pgvector/pgvector:pg17",
        "pgvector publishes its images only to Docker Hub: no ECR Public or GHCR copy exists (checked 2026-12-14)",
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

/// The workflow that copies CI's images, and holds the list of them.
pub const MIRROR_WORKFLOW: &str = ".github/workflows/ci-image-mirror.yml";

/// Where every CI image comes from.
pub const MIRROR: &str = "ghcr.io/jeremyandrews/ci-mirror";

/// The compose file the Cluster job lays over `docker-compose.cluster.yml`,
/// naming each of its pulled images under the mirror.
pub const CLUSTER_OVERRIDE: &str = ".github/docker-compose.cluster.ci.yml";

/// The compose file [`CLUSTER_OVERRIDE`] must cover.
const CLUSTER_COMPOSE: &str = "docker-compose.cluster.yml";

/// The advice printed under the CI mirror findings.
pub const MIRROR_ADVICE: &str =
    "CI pulls its images from ghcr.io/jeremyandrews/ci-mirror/<repo>:<tag> only: add the 
image to MIRROR_IMAGES in .github/workflows/ci-image-mirror.yml, run that workflow 
(gh workflow run ci-image-mirror.yml --ref <branch>), then name the mirror's copy, with 
`credentials:` from GITHUB_TOKEN and `packages: read` on the job (docs/testing-ci.md).";

/// The advice printed under the findings in files outside `.github/`.
pub const ADVICE: &str = "Outside .github/, pull it from public.ecr.aws/docker/library/<name>:<tag> (official images) or the \
publisher's own registry, same tag; or add it to ALLOWED in \
crates/ci-tools/src/image_registries.rs with the reason no mirror exists.";

fn allowed(name_tag: &str) -> bool {
    ALLOWED.iter().any(|(n, _)| *n == name_tag)
}

/// One image the mirror carries: a `MIRROR_IMAGES` line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mirrored {
    /// `<repo>:<tag>`, the copy's name under [`MIRROR`].
    pub name_tag: String,
    /// The pinned `sha256:...` digest, when the copy is pinned.
    pub digest: Option<String>,
}

static MIRROR_LIST_KEY: LazyLock<Regex> = LazyLock::new(|| re(r"^(\s*)MIRROR_IMAGES:\s*\|\s*$"));
static MIRROR_ENTRY: LazyLock<Regex> = LazyLock::new(|| {
    re(r"^[a-z0-9][a-z0-9._-]*/([a-z0-9][a-z0-9._-]*):([\w][\w.-]*)(?:@(sha256:[0-9a-f]{64}))?$")
});

/// The mirror's list, from the mirror workflow's text: the `MIRROR_IMAGES: |`
/// block, one `<owner>/<repo>:<tag>[@sha256:<digest>]` a line.
///
/// # Errors
///
/// A message when the block is missing or empty, or a line is not one image.
pub fn parse_mirror_list(text: &str) -> Result<Vec<Mirrored>, String> {
    let lines: Vec<&str> = text.lines().collect();
    let Some((start, indent)) = lines.iter().enumerate().find_map(|(i, l)| {
        MIRROR_LIST_KEY
            .captures(l)
            .and_then(|c| c.get(1))
            .map(|m| (i, m.as_str().len()))
    }) else {
        return Err(format!("{MIRROR_WORKFLOW}: no `MIRROR_IMAGES: |` list"));
    };
    let mut list = Vec::new();
    for (i, line) in lines.iter().enumerate().skip(start + 1) {
        let entry = line.trim();
        if entry.is_empty() {
            continue;
        }
        if line.len() - line.trim_start().len() <= indent {
            break;
        }
        if entry.starts_with('#') {
            continue;
        }
        let Some(c) = MIRROR_ENTRY.captures(entry) else {
            return Err(format!(
                "{MIRROR_WORKFLOW}:{}: {} is not `<owner>/<repo>:<tag>[@sha256:<digest>]`",
                i + 1,
                repr(entry)
            ));
        };
        let name_tag = format!("{}:{}", &c[1], &c[2]);
        if list.iter().any(|m: &Mirrored| m.name_tag == name_tag) {
            return Err(format!(
                "{MIRROR_WORKFLOW}:{}: {} is listed twice",
                i + 1,
                repr(&name_tag)
            ));
        }
        list.push(Mirrored {
            name_tag,
            digest: c.get(3).map(|d| d.as_str().to_string()),
        });
    }
    if list.is_empty() {
        return Err(format!("{MIRROR_WORKFLOW}: MIRROR_IMAGES lists no image"));
    }
    Ok(list)
}

/// Which rules a file is held to.
#[derive(Debug, Clone, Copy, Default)]
pub struct Rules<'a> {
    /// A file CI itself runs (under `.github/`): every image from the mirror.
    pub ci: bool,
    /// The mirror's list; `None` reads as empty.
    pub mirror: Option<&'a [Mirrored]>,
}

/// Why a CI reference is not one the mirror serves, or `None` when it is.
fn mirror_problem(r: &str, mirror: &[Mirrored]) -> Option<String> {
    let Some(rest) = r.strip_prefix(MIRROR).and_then(|s| s.strip_prefix('/')) else {
        return Some(format!("is not from the CI mirror ({MIRROR})"));
    };
    let (nt, digest) = match rest.split_once('@') {
        Some((nt, d)) => (nt, Some(d)),
        None => (rest, None),
    };
    let Some(entry) = mirror.iter().find(|m| m.name_tag == nt) else {
        return Some(format!(
            "is not in the mirror's list (MIRROR_IMAGES in {MIRROR_WORKFLOW})"
        ));
    };
    match (digest, &entry.digest) {
        (Some(d), Some(pin)) if d != pin => Some(format!(
            "pins {d}, the mirror's list {pin} ({MIRROR_WORKFLOW})"
        )),
        (Some(d), None) => Some(format!(
            "pins {d}, which the mirror's list does not ({MIRROR_WORKFLOW})"
        )),
        _ => None,
    }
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
/// `regex` lacks. Here the pattern consumes that character instead,
/// `(?:^|[^\w./-])`, and group 1 is the text. The matches are the same: a
/// match ends only before a character that cannot start one, so no character
/// is ever needed both as the end of one match and as the one before the
/// next. Checking the character before each candidate after matching it would
/// rescan the rest of the line once per rejected candidate.
static HUB_TEXT: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?:^|[^\w./-])((?:(?:index\.|registry-1\.|registry\.hub\.)?docker\.(?:io|com)/[\w./:@-]+|library/[a-z0-9][\w./:@-]*))",
    )
});
static BUILD_PUSH: LazyLock<Regex> =
    LazyLock::new(|| re(r#"\buses:\s*['"]?docker/build-push-action@"#));
/// ECR Public text, the whole reference.
static ECR_PUBLIC: LazyLock<Regex> = LazyLock::new(|| re(r"public\.ecr\.aws[\w./:@-]*"));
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
    HUB_TEXT
        .captures_iter(&line.s)
        .filter_map(|c| c.get(1))
        .map(|m| line.slice(m.range()))
        .collect()
}

/// What one file holds.
#[derive(Debug, Default)]
pub struct FileReport {
    /// One message per finding, without the `::error::` prefix.
    pub problems: Vec<String>,
    /// Every non variable reference's `repo:tag`, for the stale allowlist rule.
    pub seen: Vec<String>,
}

/// Checks one file's text, outside `.github/`. `file_name` decides
/// [`BUILD_ARG_EXEMPT`]; `rel` is how findings name the file.
pub fn check_text(text: &str, file_name: &str, rel: &str) -> FileReport {
    check_file(text, file_name, rel, Rules::default())
}

/// Checks one file's text under `rules`.
pub fn check_file(text: &str, file_name: &str, rel: &str, rules: Rules<'_>) -> FileReport {
    let mut report = FileReport::default();
    let mut done: HashSet<(usize, String)> = HashSet::new();
    let mirror = rules.mirror.unwrap_or_default();
    let mut consider = |report: &mut FileReport, n: usize, r: &Twin, how: &str| {
        // In CI, an image named through a variable (`image: ${{ matrix.db }}`)
        // cannot be checked against the mirror's list, so it is refused.
        if rules.ci && ["image:", "container:", "uses:"].contains(&how) {
            let b = bare_ref(r);
            if (b.contains('$') || b.contains("{{")) && done.insert((n, r.o.clone())) {
                report.problems.push(format!(
                    "{rel}:{n}: {how} {} is a variable, which the CI mirror guard cannot check: name the mirror's copy",
                    repr(&r.o)
                ));
                return;
            }
        }
        let Some(reg) = registry_of(r) else {
            return;
        };
        let nt = name_tag(r);
        report.seen.push(nt.clone());
        if !done.insert((n, r.o.clone())) {
            return;
        }
        if rules.ci {
            if let Some(why) = mirror_problem(&bare_ref(r), mirror) {
                report
                    .problems
                    .push(format!("{rel}:{n}: {how} {} {why}", repr(&r.o)));
            }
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
            if rules.ci || !allowed(&name_tag(&m)) {
                report
                    .problems
                    .push(format!("{rel}:{n}: {} names Docker Hub", repr(&m.o)));
            }
        }
        if rules.ci
            && let Some(m) = ECR_PUBLIC.find(&line.s)
        {
            report.problems.push(format!(
                "{rel}:{n}: {} names ECR Public",
                repr(&line.slice(m.range()).o)
            ));
        }
    }

    if !BUILD_ARG_EXEMPT.iter().any(|(f, _)| *f == file_name) {
        report
            .problems
            .extend(check_build_args(text, rel, rules.ci));
        report.problems.extend(check_buildx_builder(text, rel));
    }
    if rules.ci {
        report.problems.extend(check_packages_read(text, rel));
        report.problems.extend(check_cluster_commands(text, rel));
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

/// Every docker/build-push-action step sets a `BASE_REGISTRY` that is not
/// Docker Hub; in a CI file, the CI mirror itself.
fn check_build_args(text: &str, rel: &str, ci: bool) -> Vec<String> {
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
                if ci {
                    if value.o != MIRROR {
                        problems.push(format!(
                            "{rel}:{}: BASE_REGISTRY={} is not the CI mirror ({MIRROR})",
                            i + 1,
                            value.o
                        ));
                    }
                    continue;
                }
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

static JOBS_KEY: LazyLock<Regex> = LazyLock::new(|| re(r"^jobs:\s*$"));
static JOB_KEY: LazyLock<Regex> = LazyLock::new(|| re(r"^  ([A-Za-z0-9_-]+):\s*$"));
static PERMISSIONS_KEY: LazyLock<Regex> = LazyLock::new(|| re(r"^(\s*)permissions:\s*(.*?)\s*$"));
static PACKAGES_GRANT: LazyLock<Regex> =
    LazyLock::new(|| re(r"^\s*packages:\s*(?:read|write)\s*$"));
static FLOW_PACKAGES_GRANT: LazyLock<Regex> =
    LazyLock::new(|| re(r"[{,]\s*packages:\s*(?:read|write)\s*[,}]"));
static CREDENTIALS_KEY: LazyLock<Regex> = LazyLock::new(|| re(r"^(\s*)credentials:"));
static LOGIN_ACTION: LazyLock<Regex> =
    LazyLock::new(|| re(r#"\buses:\s*['"]?docker/login-action@"#));
static LOGIN_GHCR: LazyLock<Regex> =
    LazyLock::new(|| re(r#"^\s*registry:\s*['"]?ghcr\.io['"]?\s*$"#));

fn indent_of(l: &Twin) -> usize {
    l.s.len() - l.s.trim_start().len()
}

/// The `permissions:` mapping at exactly `indent` among `lines`: `None` when
/// there is none, else whether it grants `packages` read or write.
fn packages_granted(lines: &[Twin], indent: usize) -> Option<bool> {
    let (k, c) = lines.iter().enumerate().find_map(|(k, l)| {
        PERMISSIONS_KEY
            .captures(&l.s)
            .filter(|c| c[1].len() == indent)
            .map(|c| (k, (c[2]).to_string()))
    })?;
    if !c.is_empty() {
        return Some(c == "read-all" || c == "write-all" || FLOW_PACKAGES_GRANT.is_match(&c));
    }
    Some(
        lines[k + 1..]
            .iter()
            .take_while(|l| l.s.trim().is_empty() || indent_of(l) > indent)
            .any(|l| PACKAGES_GRANT.is_match(&l.s)),
    )
}

/// Whether the mapping holding line `k` (its sibling keys at its indent) has
/// a `credentials:` key.
fn has_credentials(job: &[Twin], k: usize) -> bool {
    let indent = indent_of(&job[k]);
    let inside = |l: &&Twin| l.s.trim().is_empty() || indent_of(l) >= indent;
    let sibling = |l: &Twin| {
        CREDENTIALS_KEY
            .captures(&l.s)
            .is_some_and(|c| c[1].len() == indent)
    };
    job[k + 1..].iter().take_while(inside).any(sibling)
        || job[..k].iter().rev().take_while(inside).any(sibling)
}

/// A job that names the mirror is granted `packages: read` (or write): by
/// its own `permissions:`, or, when it has none, by the workflow's. The
/// workflow's token reads a package only so granted. A service or job
/// container from the mirror carries `credentials:` (the token), and a build
/// or builder that pulls from the mirror (anything naming it outside an
/// `image:` key) follows a `docker/login-action` step for `ghcr.io` in the
/// same job.
fn check_packages_read(text: &str, rel: &str) -> Vec<String> {
    let lines: Vec<Twin> = Twin::lines(text).iter().map(strip_comment).collect();
    let Some(jobs) = lines.iter().position(|l| JOBS_KEY.is_match(&l.s)) else {
        return Vec::new();
    };
    let workflow_grants = packages_granted(&lines[..jobs], 0).unwrap_or(false);
    let mut problems = Vec::new();
    let mut start = jobs + 1;
    while start < lines.len() {
        let Some(c) = JOB_KEY.captures(&lines[start].s) else {
            start += 1;
            continue;
        };
        let name = c[1].to_string();
        let end = lines[start + 1..]
            .iter()
            .position(|l| JOB_KEY.is_match(&l.s) || l.s.starts_with(|ch: char| !ch.is_whitespace()))
            .map_or(lines.len(), |p| start + 1 + p);
        let job = &lines[start..end];
        let granted = packages_granted(&job[1..], 4).unwrap_or(workflow_grants);
        if job.iter().any(|l| l.s.contains(MIRROR)) && !granted {
            problems.push(format!(
                "{rel}:{}: job {name} pulls from the CI mirror without `packages: read`",
                start + 1
            ));
        }
        let mut logged_in = false;
        let mut login_reported = false;
        for (k, l) in job.iter().enumerate() {
            if LOGIN_ACTION.is_match(&l.s)
                && job[k + 1..]
                    .iter()
                    .take(6)
                    .any(|w| LOGIN_GHCR.is_match(&w.s))
            {
                logged_in = true;
            }
            if !l.s.contains(MIRROR) {
                continue;
            }
            if IMAGE_KEY.is_match(&l.s) {
                if !has_credentials(job, k) {
                    problems.push(format!(
                        "{rel}:{}: job {name} pulls a container from the CI mirror without `credentials:` from GITHUB_TOKEN",
                        start + k + 1
                    ));
                }
            } else if !logged_in && !login_reported {
                problems.push(format!(
                    "{rel}:{}: job {name} pulls from the CI mirror before a docker/login-action step for ghcr.io",
                    start + k + 1
                ));
                login_reported = true;
            }
        }
        start = end;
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

/// The name `prefix*.y*ml` matches (`fnmatch`, case sensitive).
fn is_yml(name: &str, prefix: &str) -> bool {
    name.strip_prefix(prefix).is_some_and(|rest| {
        rest.ends_with("ml") && rest.find(".y").is_some_and(|i| i + 2 <= rest.len() - 2)
    })
}

/// A file name under `scripts/` that is checked: a `.sh`, `.py` or `.bash`
/// script that is not a test. Test scripts feed the checks made up workflows
/// and Dockerfiles; they pull nothing. A name that is not UTF-8 is matched on
/// its UTF-8 parts, as Python matched it through its surrogate escapes.
fn is_checked_script(name: &OsStr) -> bool {
    let name = name.to_string_lossy();
    let (stem, suffix) = crate::paths::stem_suffix(&name);
    matches!(suffix, ".sh" | ".py" | ".bash")
        && !stem.ends_with("-test")
        && !stem.ends_with("_test")
}

fn name_of(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// The files checked when none are named: the workflows, the composite
/// actions, the compose files (the Cluster job's override under `.github/` too), and the scripts under `scripts/` that are not
/// tests.
pub fn default_files(root: &Path) -> Vec<PathBuf> {
    use crate::paths::{glob_name, walk};
    let mut files = glob_name(&root.join(".github/workflows"), |n| is_yml(n, ""));
    let mut actions: Vec<PathBuf> = walk(&root.join(".github/actions"))
        .into_iter()
        .filter(|p| {
            name_of(p)
                .strip_prefix("action.y")
                .is_some_and(|r| r.ends_with("ml"))
        })
        .collect();
    actions.sort();
    files.extend(actions);
    files.extend(glob_name(root, |n| is_yml(n, "docker-compose")));
    files.extend(glob_name(&root.join(".github"), |n| {
        is_yml(n, "docker-compose")
    }));
    let mut scripts = walk(&root.join("scripts"));
    scripts.sort();
    files.extend(
        scripts
            .into_iter()
            .filter(|f| f.file_name().is_some_and(is_checked_script)),
    );
    files
}

static DOCKERFILE_FROM: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)^\s*FROM\s+(?:--\S+\s+)*(\S+)(?:\s+AS\s+(\S+))?"));

/// Every stage of the Dockerfile starts from an earlier stage or from
/// `${BASE_REGISTRY}/...`, and every such base image is in the mirror's list
/// at the digest the Dockerfile pins, so CI's
/// `BASE_REGISTRY=ghcr.io/jeremyandrews/ci-mirror` resolves all of them. A
/// `FROM` naming a registry itself would pull around the mirror.
pub fn check_dockerfile(text: &str, rel: &str, mirror: &[Mirrored]) -> Vec<String> {
    let mut problems = Vec::new();
    let mut stages: HashSet<String> = HashSet::new();
    for (i, line) in text.lines().enumerate() {
        let Some(c) = DOCKERFILE_FROM.captures(line) else {
            continue;
        };
        let image = c[1].to_string();
        let earlier_stage = stages.contains(&image.to_lowercase());
        if let Some(alias) = c.get(2) {
            stages.insert(alias.as_str().to_lowercase());
        }
        if earlier_stage || image == "scratch" {
            continue;
        }
        let Some(rest) = image.strip_prefix("${BASE_REGISTRY}/") else {
            problems.push(format!(
                "{rel}:{}: FROM {} pulls around ${{BASE_REGISTRY}}, so not from the CI mirror",
                i + 1,
                repr(&image)
            ));
            continue;
        };
        let (nt, digest) = match rest.split_once('@') {
            Some((nt, d)) => (nt, Some(d)),
            None => (rest, None),
        };
        let listed = mirror
            .iter()
            .find(|m| m.name_tag == nt)
            .is_some_and(|m| m.digest.as_deref() == digest);
        if !listed {
            problems.push(format!(
                "{rel}:{}: base image {} is not in the mirror's list at {} ({MIRROR_WORKFLOW})",
                i + 1,
                repr(nt),
                digest.unwrap_or("its tag")
            ));
        }
    }
    problems
}

static COMPOSE_SERVICES: LazyLock<Regex> = LazyLock::new(|| re(r"^services:\s*$"));
static COMPOSE_SERVICE: LazyLock<Regex> = LazyLock::new(|| re(r"^  ([A-Za-z0-9_.-]+):\s*$"));
static COMPOSE_IMAGE: LazyLock<Regex> = LazyLock::new(|| re(r"^    image:\s*(\S+)"));

/// The services of a compose file that name an image of their own.
fn compose_images(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut in_services = false;
    let mut service = None;
    for line in text.lines() {
        if !line.starts_with([' ', '#']) && !line.trim().is_empty() {
            in_services = COMPOSE_SERVICES.is_match(line);
            service = None;
            continue;
        }
        if !in_services {
            continue;
        }
        if let Some(c) = COMPOSE_SERVICE.captures(line) {
            service = Some(c[1].to_string());
        } else if let (Some(s), Some(c)) = (&service, COMPOSE_IMAGE.captures(line)) {
            out.push((s.clone(), c[1].to_string()));
        }
    }
    out
}

/// Every service of the cluster compose file that pulls an image has the
/// mirror's copy of that same image and tag in the Cluster job's override,
/// so `docker compose up` in CI pulls nothing from anywhere else and nothing
/// other than what the compose file names.
pub fn check_cluster_override(compose: &str, overlay: &str) -> Vec<String> {
    let overrides: Vec<(String, String)> = compose_images(overlay);
    compose_images(compose)
        .into_iter()
        .filter_map(|(s, image)| {
            let nt = image.split('@').next().unwrap_or_default();
            let copy = format!("{MIRROR}/{}", nt.rsplit('/').next().unwrap_or(nt));
            match overrides.iter().find(|(o, _)| *o == s) {
                Some((_, named)) if *named == copy => None,
                Some((_, named)) => Some(format!(
                    "{CLUSTER_OVERRIDE}: service {s} names {}, but {CLUSTER_COMPOSE} pulls {}: \
                     its copy is {}",
                    repr(named),
                    repr(&image),
                    repr(&copy)
                )),
                None => Some(format!(
                    "{CLUSTER_COMPOSE}: service {s} pulls {} in the Cluster job: \
                     name the mirror's copy in {CLUSTER_OVERRIDE}",
                    repr(&image)
                )),
            }
        })
        .collect()
}

static CLUSTER_PULLING_COMMAND: LazyLock<Regex> = LazyLock::new(|| {
    re(r"docker[ -]compose\b.*docker-compose\.cluster\.yml.*\s(?:up|pull|create|run|start)\b")
});

/// A CI command that starts or pulls the cluster lays [`CLUSTER_OVERRIDE`]
/// over the compose file.
fn check_cluster_commands(text: &str, rel: &str) -> Vec<String> {
    logical_lines(text)
        .into_iter()
        .filter(|(_, l)| CLUSTER_PULLING_COMMAND.is_match(&l.s) && !l.s.contains(CLUSTER_OVERRIDE))
        .map(|(n, _)| {
            format!(
                "{rel}:{n}: docker compose pulls the cluster's images without -f {CLUSTER_OVERRIDE}, \
                 so not from the CI mirror"
            )
        })
        .collect()
}

/// Files that name the mirror's sources, and are held to no source rule.
pub const SOURCE_EXEMPT: &[(&str, &str)] = &[(
    MIRROR_WORKFLOW,
    "copies each image from ECR Public or Docker Hub into the mirror: the one place CI names them",
)];

/// Runs the check as the command line does: on `args`, or on
/// [`default_files`] (with the stale allowlist rule, the Dockerfile's base
/// images and the cluster override) when there are none. A file under
/// `.github/` is held to the CI mirror rules, read from [`MIRROR_WORKFLOW`].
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
    let mut ci_problems = Vec::new();
    let mirror = match std::fs::read_to_string(root.join(MIRROR_WORKFLOW)) {
        Ok(text) => match parse_mirror_list(&text) {
            Ok(list) => list,
            Err(e) => {
                ci_problems.push(e);
                Vec::new()
            }
        },
        Err(e) => {
            ci_problems.push(format!("{MIRROR_WORKFLOW}: {e}"));
            Vec::new()
        }
    };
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
        let rel_text = crate::paths::display(rel);
        if SOURCE_EXEMPT.iter().any(|(p, _)| *p == rel_text) {
            continue;
        }
        let rules = Rules {
            ci: f.starts_with(root.join(".github")),
            mirror: Some(&mirror),
        };
        let report = check_file(&text, &name_of(f), &rel_text, rules);
        if rules.ci {
            ci_problems.extend(report.problems);
        } else {
            problems.extend(report.problems);
        }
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
        let read = |p: &str| std::fs::read_to_string(root.join(p));
        match read("Dockerfile") {
            Ok(text) => ci_problems.extend(check_dockerfile(&text, "Dockerfile", &mirror)),
            Err(e) => ci_problems.push(format!("Dockerfile: {e}")),
        }
        match (read(CLUSTER_COMPOSE), read(CLUSTER_OVERRIDE)) {
            (Ok(compose), Ok(overlay)) => {
                ci_problems.extend(check_cluster_override(&compose, &overlay));
            }
            (Err(e), _) => ci_problems.push(format!("{CLUSTER_COMPOSE}: {e}")),
            (_, Err(e)) => ci_problems.push(format!("{CLUSTER_OVERRIDE}: {e}")),
        }
    }
    for p in ci_problems.iter().chain(&problems) {
        writeln!(out, "{}", crate::error_line(p))?;
    }
    if !ci_problems.is_empty() {
        writeln!(out, "{MIRROR_ADVICE}")?;
    }
    if !problems.is_empty() {
        writeln!(out, "{ADVICE}")?;
    }
    if !problems.is_empty() || !ci_problems.is_empty() {
        return Ok(1);
    }
    writeln!(
        out,
        "every CI image from the CI mirror, and no Docker Hub image outside the allowlist, in {} files",
        files.len()
    )?;
    Ok(0)
}

#[cfg(test)]
mod tests;
