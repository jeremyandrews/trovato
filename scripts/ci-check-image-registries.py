#!/usr/bin/env python3
"""CI pulls no container image from Docker Hub when a mirror of it exists (B575g).

An anonymous Docker Hub pull fails a job whenever Docker Hub's token service
has a bad minute (runs 48864127687 and 48866682656: `auth.docker.io/token:
504 Gateway Timeout`). So every image a workflow, the cluster compose file or
a CI script names comes from a registry that is not Docker Hub: Docker's own
mirror of the official images on Amazon ECR Public
(`public.ecr.aws/docker/library/<name>:<tag>`), or the publisher's own
registry. An image that has no such mirror stays on Docker Hub only through
ALLOWED below, each entry with its reason.

What resolves to Docker Hub, by Docker's own rule: a reference whose first
path component has no `.` or `:` and is not `localhost` (`postgres:16`,
`library/postgres:16`, `pgvector/pgvector:pg16`), and anything naming
`docker.io`, `index.docker.io` or `registry-1.docker.io`.

Where references are looked for:
  * `image:` and string `container:` values, `uses: docker://...`;
  * `docker run|create|pull` (and `docker container run|create`,
    `docker image pull`) commands, the first argument that is not an option;
  * shell or YAML assignments to a name containing IMAGE;
  * any `docker.io/...` or bare `library/...` text outside a comment;
  * every `docker/build-push-action` step must pass a `BASE_REGISTRY`
    build argument that is not Docker Hub, since the Dockerfile's default is;
  * every `docker/setup-buildx-action` step names its builder image
    (`driver-opts: image=...`) or uses `driver: docker`, since the action's
    default builder image comes from Docker Hub.

    ./scripts/ci-check-image-registries.py              # the repository
    ./scripts/ci-check-image-registries.py FILE ...     # just these files
"""

import pathlib
import re
import shlex
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent

# repo:tag (no digest) -> why it may still come from Docker Hub.
ALLOWED = {
    "pgvector/pgvector:pg16": "pgvector publishes its images only to Docker Hub: "
    "no ECR Public or GHCR copy exists (checked 2026-12-14)",
    "pgvector/pgvector:pg17": "pgvector publishes its images only to Docker Hub: "
    "no ECR Public or GHCR copy exists (checked 2026-12-14)",
    "moby/buildkit:buildx-stable-1": "docker/setup-buildx-action's builder "
    "image; BuildKit publishes it only to Docker Hub (GHCR answers 403, no "
    "ECR Public copy from its publisher, checked 2026-12-14)",
    "trovato-cluster:local": "built and loaded in the Cluster job itself; "
    "`docker compose up --no-build` never pulls it",
}

# Files whose image builds (build-push-action's BASE_REGISTRY, setup-buildx's
# builder image) this check leaves alone, and why.
BUILD_ARG_EXEMPT = {
    "docker-publish.yml": "builds the published release image, which keeps "
    "the Dockerfile's default (its outage path is deploy/aws/README.md); no "
    "test job runs it",
}

HUB_HOSTS = {"docker.io", "index.docker.io", "registry-1.docker.io", "registry.hub.docker.com"}


def default_files():
    files = sorted((ROOT / ".github" / "workflows").glob("*.y*ml"))
    files += sorted((ROOT / ".github" / "actions").glob("**/action.y*ml"))
    files += sorted(ROOT.glob("docker-compose*.y*ml"))
    for f in sorted((ROOT / "scripts").rglob("*")):
        if f.suffix not in (".sh", ".py", ".bash") or f.name == pathlib.Path(__file__).name:
            continue
        # Test scripts feed the checks made up workflows and Dockerfiles; they
        # pull nothing.
        if f.stem.endswith("-test") or f.stem.endswith("_test"):
            continue
        files.append(f)
    return files


def registry_of(ref):
    """The registry host a reference resolves to, or None for a variable."""
    ref = ref.strip().strip("'\"")
    if ref.startswith("docker://"):
        ref = ref[len("docker://"):]
    if not ref or "$" in ref or "{{" in ref:
        return None
    # A Docker action's `runs: image: Dockerfile` builds, it does not pull.
    if ref == "Dockerfile" or ref.endswith("/Dockerfile"):
        return None
    first, sep, _ = ref.partition("/")
    if not sep:
        return "docker.io"
    if "." in first or ":" in first or first == "localhost":
        return first.lower()
    return "docker.io"


def name_tag(ref):
    ref = ref.strip().strip("'\"")
    if ref.startswith("docker://"):
        ref = ref[len("docker://"):]
    return ref.split("@", 1)[0]


def strip_comment(line):
    """The line without a trailing shell or YAML comment."""
    if line.lstrip().startswith("#"):
        return ""
    return re.split(r"\s#", line, maxsplit=1)[0]


def logical_lines(text):
    """(line number, text) with backslash continuations joined."""
    out, buf, start = [], "", None
    for n, raw in enumerate(text.splitlines(), 1):
        line = strip_comment(raw)
        if start is None:
            start = n
        if line.rstrip().endswith("\\"):
            buf += line.rstrip()[:-1] + " "
            continue
        out.append((start, buf + line))
        buf, start = "", None
    if buf:
        out.append((start, buf))
    return out


VALUE_FLAGS = {
    "-a", "--attach", "-c", "--cpu-shares", "-e", "--env", "--env-file", "-h",
    "--hostname", "-l", "--label", "--label-file", "-m", "--memory", "--memory-swap",
    "--mount", "--name", "--network", "--net", "-p", "--publish", "--platform", "--pull",
    "--restart", "-u", "--user", "-v", "--volume", "--volumes-from", "-w", "--workdir",
    "--entrypoint", "--add-host", "--tmpfs", "--cpus", "--cpuset-cpus", "--cidfile",
    "--log-driver", "--log-opt", "--health-cmd", "--health-interval", "--health-retries",
    "--health-timeout", "--health-start-period", "--ulimit", "--device", "--cap-add",
    "--cap-drop", "--security-opt", "--shm-size", "--gpus", "--ip", "--ip6", "--dns",
    "--dns-search", "--dns-option", "--link", "--stop-signal", "--stop-timeout",
    "--runtime", "--cgroupns", "--cgroup-parent", "--ipc", "--pid", "--userns", "--uts",
    "--expose", "--group-add", "--sysctl", "--storage-opt", "--isolation",
    "--detach-keys", "--network-alias", "--annotation", "--pids-limit",
    "--memory-reservation", "--health-start-interval", "--oom-score-adj", "--cpu-period",
    "--cpu-quota", "--blkio-weight", "--mac-address", "--domainname", "--kernel-memory",
}
# `docker pull -a` is --all-tags, not --attach.
PULL_BOOL_FLAGS = {"-a", "--all-tags", "-q", "--quiet", "--disable-content-trust"}
# Only where a command starts: `echo "docker pull failed"` names no image.
DOCKER_CMD = re.compile(
    r"(?:^|[;&|(!{]|\$\(|`|\b(?:if|then|do|else|elif|exec|sudo|time|nohup|env|run:|-)\s"
    r"|\btimeout\s+\S+\s|\b[A-Za-z_][A-Za-z0-9_]*=\S*\s)\s*"
    r"docker\s+(?:container\s+(run|create)|image\s+(pull)|(run|create|pull))\b(.*)"
)


def docker_command_images(line):
    """The image of every docker command on the line, one per command."""
    images = []
    for command in re.split(r"&&|\|\||;|\|", line):
        images += command_image(command)
    return images


def command_image(line):
    m = DOCKER_CMD.search(line)
    if not m:
        return []
    sub = m.group(1) or m.group(2) or m.group(3)
    rest = m.group(4)
    # Stop at the end of this command.
    rest = re.split(r"\s(?:&&|\|\||;|\||>|2>)\s?", " " + rest)[0]
    try:
        words = shlex.split(rest, posix=True)
    except ValueError:
        words = rest.split()
    i = 0
    while i < len(words):
        w = words[i]
        if w.startswith("-"):
            takes_value = (
                "=" not in w
                and w in VALUE_FLAGS
                and not (sub == "pull" and w in PULL_BOOL_FLAGS)
            )
            i += 2 if takes_value else 1
            continue
        return [w.rstrip(";&|)`")]
    return []


IMAGE_KEY = re.compile(r"^\s*(?:-\s+)?['\"]?(image|container)['\"]?:\s*(\S.*?)\s*$")
# buildx driver options, on the driver-opts line or the lines of its block.
DRIVER_IMAGE = re.compile(r"(?:^|[\s,'\"])image=([^\s,'\"]+)")
FLOW_IMAGE = re.compile(r"[{,]\s*['\"]?image['\"]?:\s*([^,}\s]+)")
USES_DOCKER = re.compile(r"\buses:\s*['\"]?(docker://[^\s'\"]+)")
IMAGE_ASSIGN = re.compile(
    r"\b[A-Za-z0-9_]*(?:IMAGE|_image)[A-Za-z0-9_]*['\"]?\s*(?:=|:\s)\s*\[?['\"]?([^\s'\",\]]+)"
)
HUB_TEXT = re.compile(
    r"(?<![\w./-])(?:(?:index\.|registry-1\.|registry\.hub\.)?docker\.(?:io|com)/[\w./:@-]+|library/[a-z0-9][\w./:@-]*)"
)


def check_file(path, rel):
    problems, seen, done = [], [], set()
    text = path.read_text()

    def consider(n, ref, how):
        reg = registry_of(ref)
        if reg is None:
            return
        seen.append(name_tag(ref))
        if (n, ref) in done:
            return
        done.add((n, ref))
        if reg in HUB_HOSTS and name_tag(ref) not in ALLOWED:
            problems.append(f"{rel}:{n}: {how} {ref!r} resolves to Docker Hub")

    lines = logical_lines(text)
    for k, (n, line) in enumerate(lines):
        m = IMAGE_KEY.match(line)
        if m and m.group(2).startswith(("|", ">")):
            # A block scalar: the value is on the next line that has one.
            for n2, value in lines[k + 1:k + 4]:
                if value.strip():
                    consider(n2, value.strip(), f"{m.group(1)}:")
                    break
        elif m and not m.group(2).startswith("{"):
            consider(n, m.group(2), f"{m.group(1)}:")
        for m in DRIVER_IMAGE.finditer(line):
            consider(n, m.group(1), "buildx driver image")
        for m in FLOW_IMAGE.finditer(line):
            consider(n, m.group(1), "image:")
        for m in USES_DOCKER.finditer(line):
            consider(n, m.group(1), "uses:")
        for ref in docker_command_images(line):
            consider(n, ref, "docker command image")
        for m in IMAGE_ASSIGN.finditer(line):
            val = m.group(1)
            if re.search(r"[:/@]", val) and not val.startswith(("./", "/", "http://", "https://")):
                consider(n, val, "image assignment")
        for m in HUB_TEXT.finditer(line):
            if name_tag(m.group(0)) not in ALLOWED:
                problems.append(f"{rel}:{n}: {m.group(0)!r} names Docker Hub")

    if path.name not in BUILD_ARG_EXEMPT:
        problems += check_build_args(text, rel)
        problems += check_buildx_builder(text, rel)
    return problems, seen


def check_build_args(text, rel):
    """Every docker/build-push-action step sets a non Docker Hub BASE_REGISTRY."""
    problems = []
    lines = text.splitlines()
    for i, line in enumerate(lines):
        if not re.search(r"\buses:\s*['\"]?docker/build-push-action@", line):
            continue
        indent = len(line) - len(line.lstrip(" -"))
        step = [line]
        for nxt in lines[i + 1:]:
            stripped = nxt.lstrip(" ")
            if stripped and (len(nxt) - len(stripped) < indent or stripped.startswith("- ")
                             and len(nxt) - len(stripped) <= indent - 2):
                break
            step.append(nxt)
        body = "\n".join(strip_comment(s) for s in step)
        m = re.search(r"BASE_REGISTRY=([^\s'\"]+)", body)
        if not m:
            problems.append(f"{rel}:{i + 1}: docker/build-push-action without a "
                            "BASE_REGISTRY build argument (the Dockerfile defaults to Docker Hub)")
        elif registry_of(m.group(1) + "/x:y") in HUB_HOSTS:
            problems.append(f"{rel}:{i + 1}: BASE_REGISTRY={m.group(1)} is Docker Hub")
    return problems


def check_buildx_builder(text, rel):
    """setup-buildx-action pulls a BuildKit image unless told which (or driver: docker)."""
    problems = []
    lines = text.splitlines()
    for i, line in enumerate(lines):
        if not re.search(r"\buses:\s*['\"]?docker/setup-buildx-action@", line):
            continue
        body = "\n".join(strip_comment(s) for s in lines[i:i + 12])
        step = body.split("\n- ", 1)[0]
        nxt = re.search(r"\n\s*- (?:uses|name|run|id|if):", step)
        if nxt:
            step = step[:nxt.start()]
        if re.search(r"\bdriver:\s*docker\s*$", step, re.M):
            continue
        if not re.search(r"driver-opts:.*\bimage=\S", step, re.S):
            problems.append(f"{rel}:{i + 1}: docker/setup-buildx-action without "
                            "driver-opts image=...: it pulls moby/buildkit from Docker Hub unseen")
    return problems


def main(argv):
    explicit = bool(argv)
    files = [pathlib.Path(a).resolve() for a in argv] if explicit else default_files()
    problems, seen = [], []
    for f in files:
        if not f.is_file():
            print(f"cannot read {f}", file=sys.stderr)
            return 2
        try:
            rel = f.relative_to(ROOT)
        except ValueError:
            rel = f
        p, s = check_file(f, rel)
        problems += p
        seen += s
    if not explicit:
        for stale in sorted(set(ALLOWED) - set(seen)):
            problems.append(f"ALLOWED names {stale!r}, which nothing uses any more: remove it")
    for p in problems:
        print(f"::error::{p}")
    if problems:
        print("Pull it from public.ecr.aws/docker/library/<name>:<tag> (official images) or the "
              "publisher's own registry, same tag; or add it to ALLOWED in "
              "scripts/ci-check-image-registries.py with the reason no mirror exists.")
        return 1
    print(f"no Docker Hub image outside the allowlist in {len(files)} files")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
