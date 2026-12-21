//! The guard's cases, one test each, named as in `scripts/ci-scripts-test.sh`
//! (which still runs every one of them through the binary, end to end).

#![allow(clippy::unwrap_used, clippy::expect_used)] // Test code: a failed unwrap is the test failing.

use super::*;

/// What the binary exits with on one file holding `text` and a newline,
/// as `reg` in `scripts/ci-scripts-test.sh` writes it.
fn reg(text: &str) -> i32 {
    let report = check_text(&format!("{text}\n"), "reg.yml", "reg.yml");
    i32::from(!report.problems.is_empty())
}

macro_rules! case {
    ($fn:ident, $name:literal, $want:literal, $text:literal) => {
        #[test]
        fn $fn() {
            assert_eq!(reg($text), $want, "{}", $name);
        }
    };
}

#[test]
fn the_repository_passes() {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run(&[], &crate::paths::repo_root(), &mut out, &mut err);
    assert!(
        matches!(code, Ok(0)),
        "registries: the repository passes\n{}{}",
        String::from_utf8_lossy(&out),
        String::from_utf8_lossy(&err)
    );
}

#[test]
fn a_missing_file_fails() {
    let missing = Path::new(env!("CARGO_MANIFEST_DIR")).join("no-such-file.yml");
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run(
        &[missing.into_os_string()],
        &crate::paths::repo_root(),
        &mut out,
        &mut err,
    );
    assert!(matches!(code, Ok(2)), "registries: a missing file fails");
    assert!(String::from_utf8_lossy(&err).starts_with("cannot read "));
}

case!(
    a_bare_official_image_fails,
    "registries: a bare official image fails",
    1,
    "        image: postgres:16"
);
case!(
    a_quoted_one_fails,
    "registries: a quoted one fails",
    1,
    r#"        image: "redis:7""#
);
case!(
    a_tagless_one_fails,
    "registries: a tagless one fails",
    1,
    "        image: redis"
);
case!(
    library_fails,
    "registries: library/ fails",
    1,
    "        image: library/postgres:16"
);
case!(
    docker_io_fails,
    "registries: docker.io/ fails",
    1,
    "        image: docker.io/library/postgres:16"
);
case!(
    index_docker_io_fails,
    "registries: index.docker.io fails",
    1,
    "        image: index.docker.io/library/redis:7"
);
case!(
    a_docker_hub_user_image_fails,
    "registries: a Docker Hub user image fails",
    1,
    "        image: aquasec/trivy:0.76.2"
);
case!(
    a_matrix_entry_fails,
    "registries: a matrix entry fails",
    1,
    "          - image: postgres:16"
);
case!(
    a_job_container_fails,
    "registries: a job container fails",
    1,
    "    container: node:20"
);
case!(
    a_docker_action_fails,
    "registries: a docker:// action fails",
    1,
    "      - uses: docker://alpine:3.20"
);
case!(
    docker_run_fails,
    "registries: docker run fails",
    1,
    r#"        run: docker run --rm -e A=b -v "$X":/x -p 1:2 postgres:16 psql"#
);
case!(
    a_continued_docker_run_fails,
    "registries: a continued docker run fails",
    1,
    "docker run --rm \\
  --name x \\
  redis:7 redis-server"
);
case!(
    docker_pull_fails,
    "registries: docker pull fails",
    1,
    "if docker pull --quiet redis:7; then :; fi"
);
case!(
    docker_container_run_fails,
    "registries: docker container run fails",
    1,
    "docker container run -d redis:7"
);
case!(
    an_image_assignment_fails,
    "registries: an IMAGE assignment fails",
    1,
    r#"TRIVY_IMAGE="aquasec/trivy:0.76.2@sha256:8f6bb947dbc528902e11f2f5be52f7b519f6a39d5d148f41166f2040499768fb""#
);
case!(
    docker_io_text_anywhere_fails,
    "registries: docker.io text anywhere fails",
    1,
    "        run: echo pulling docker.io/library/postgres:16"
);
case!(
    a_build_without_base_registry_fails,
    "registries: a build without BASE_REGISTRY fails",
    1,
    "      - uses: docker/build-push-action@v6
        with:
          context: ."
);
case!(
    a_build_from_docker_hub_fails,
    "registries: a build from Docker Hub fails",
    1,
    "      - uses: docker/build-push-action@v6
        with:
          build-args: BASE_REGISTRY=docker.io/library"
);
case!(
    a_build_from_the_mirror_passes,
    "registries: a build from the mirror passes",
    0,
    "      - uses: docker/build-push-action@v6
        with:
          build-args: BASE_REGISTRY=public.ecr.aws/docker/library
      - run: true"
);
case!(
    a_flow_style_image_fails,
    "registries: a flow style image fails",
    1,
    "services: { redis: { image: redis:7 } }"
);
case!(
    a_quoted_key_fails,
    "registries: a quoted key fails",
    1,
    r#"  "image": "postgres:16""#
);
case!(
    a_lower_case_image_key_fails,
    "registries: a lower case *_image key fails",
    1,
    "        pg_image: [postgres:16]"
);
case!(
    registry_hub_docker_com_fails,
    "registries: registry.hub.docker.com fails",
    1,
    "y: registry.hub.docker.com/library/redis:7"
);
case!(
    docker_run_after_an_assignment_fails,
    "registries: docker run after an assignment fails",
    1,
    "X=1 docker run redis:7"
);
case!(
    docker_run_under_timeout_fails,
    "registries: docker run under timeout fails",
    1,
    "timeout 60 docker run --rm redis:7"
);
case!(
    docker_pull_under_nohup_fails,
    "registries: docker pull under nohup fails",
    1,
    "nohup docker pull redis:7"
);
case!(
    setup_buildx_without_a_builder_image_fails,
    "registries: setup-buildx without a builder image fails",
    1,
    "      - uses: docker/setup-buildx-action@v3
      - run: true"
);
case!(
    a_docker_hub_builder_image_fails,
    "registries: a Docker Hub builder image fails",
    1,
    "      - uses: docker/setup-buildx-action@v3
        with:
          driver-opts: image=moby/buildkit:latest"
);
case!(
    a_docker_hub_builder_image_outside_the_mirror_fails,
    "registries: a Docker Hub builder image outside the mirror fails",
    1,
    "      - uses: docker/setup-buildx-action@v3
        with:
          driver-opts: image=moby/buildkit:buildx-stable-1"
);
case!(
    the_docker_driver_passes,
    "registries: the docker driver passes",
    0,
    "      - uses: docker/setup-buildx-action@v3
        with:
          driver: docker"
);
case!(
    a_value_flag_is_not_the_image,
    "registries: a value flag is not the image",
    0,
    "docker run --pids-limit 100 --rm public.ecr.aws/docker/library/redis:7"
);
case!(
    a_docker_action_dockerfile_passes,
    "registries: a Docker action Dockerfile passes",
    0,
    "  image: Dockerfile"
);
case!(
    a_second_docker_command_on_a_line_fails,
    "registries: a second docker command on a line fails",
    1,
    "run: docker pull ghcr.io/example/app:1 && docker pull postgres:16"
);
case!(
    a_block_scalar_image_fails,
    "registries: a block scalar image fails",
    1,
    "    image: >-
      postgres:16"
);
case!(
    a_builder_image_in_a_driver_opts_block_fails,
    "registries: a builder image in a driver-opts block fails",
    1,
    "      - uses: docker/setup-buildx-action@v3
        with:
          driver-opts: |
            image=moby/buildkit:latest"
);
case!(
    an_image_named_http_fails,
    "registries: an image named http... fails",
    1,
    "IMAGE=httpd:2.4"
);
case!(
    a_url_assigned_to_an_image_name_passes,
    "registries: a URL assigned to an IMAGE name passes",
    0,
    "IMAGE_URL=https://example.com/a/b"
);
case!(
    the_ecr_public_mirror_passes,
    "registries: the ECR Public mirror passes",
    0,
    "        image: public.ecr.aws/docker/library/postgres:16"
);
case!(
    ghcr_passes,
    "registries: GHCR passes",
    0,
    "        image: ghcr.io/aquasecurity/trivy:0.76.2"
);
case!(
    a_local_registry_passes,
    "registries: a local registry passes",
    0,
    "        image: localhost:5000/postgres:16"
);
case!(
    an_allowlisted_image_passes,
    "registries: an allowlisted image passes",
    0,
    "        image: pgvector/pgvector:pg17"
);
case!(
    a_variable_passes,
    "registries: a variable passes",
    0,
    "        image: ${{ matrix.image }}"
);
case!(
    a_comment_passes,
    "registries: a comment passes",
    0,
    "        # image: postgres:16 was here"
);
case!(
    docker_in_a_message_passes,
    "registries: docker in a message passes",
    0,
    r#"echo "docker pull of the image failed" >&2"#
);
case!(
    docker_run_of_a_variable_passes,
    "registries: docker run of a variable passes",
    0,
    r#"docker run -d --name "$NAME" "$IMAGE" server /data"#
);

/// The messages themselves, as the Python script printed them.
#[test]
fn findings_are_worded_as_before() {
    let r = check_text(
        "        image: postgres:16\n  x: docker.io/library/redis:7\n      - uses: docker/build-push-action@v6\n",
        "reg.yml",
        "reg.yml",
    );
    assert_eq!(
        r.problems,
        [
            "reg.yml:1: image: 'postgres:16' resolves to Docker Hub",
            "reg.yml:2: 'docker.io/library/redis:7' names Docker Hub",
            "reg.yml:3: docker/build-push-action without a BASE_REGISTRY build argument (the Dockerfile defaults to Docker Hub)",
        ]
    );
}

#[test]
fn every_allowlist_entry_has_a_reason() {
    assert!(ALLOWED.iter().all(|(_, why)| !why.trim().is_empty()));
    assert!(
        BUILD_ARG_EXEMPT
            .iter()
            .all(|(_, why)| !why.trim().is_empty())
    );
}

/// A unit separator after a step's `-` is whitespace to Python's `\s` but
/// not the literal space of `\n- `, so it does not end the buildx step.
#[test]
fn a_unit_separator_is_not_a_space() {
    let text = "      - uses: docker/setup-buildx-action@v3\n-\x1fother\n  driver: docker\n";
    assert_eq!(
        check_text(text, "reg.yml", "reg.yml").problems,
        Vec::<String>::new()
    );
}

/// Docker Hub text after a word character is not reported, however many
/// candidates the line holds, and the line is scanned once: a long run of
/// rejected candidates used to be rescanned once per candidate.
#[test]
fn rejected_docker_hub_candidates_are_scanned_once() {
    let line = format!("x{}a", "docker.io/".repeat(50_000));
    assert_eq!(
        check_text(&line, "reg.yml", "reg.yml").problems,
        Vec::<String>::new()
    );
    let r = check_text(
        " docker.io/a:library/b /library/c -docker.io/d",
        "reg.yml",
        "reg.yml",
    );
    assert_eq!(
        r.problems,
        ["reg.yml:1: 'docker.io/a:library/b' names Docker Hub"]
    );
}

/// A script whose name is not UTF-8 is still checked, as Python checked it.
#[test]
fn a_script_name_that_is_not_utf8_is_checked() {
    use std::os::unix::ffi::OsStrExt;
    assert!(is_checked_script(OsStr::from_bytes(b"bad\xff.sh")));
    assert!(!is_checked_script(OsStr::from_bytes(b"bad\xff-test.sh")));
    assert!(!is_checked_script(OsStr::from_bytes(b"bad\xff.txt")));
    assert!(is_yml(
        &OsStr::from_bytes(b"w\xff.yml").to_string_lossy(),
        ""
    ));
}

// ── The CI mirror (B620): files under `.github/` ────────────────────────────

const PIN: &str = "sha256:75d26c23c24cc6ea1cdabf0714a6bff8fd7bf3248716043fd7ae86dac7f41b94";

/// A mirror list like the workflow's, small.
fn test_mirror() -> Vec<Mirrored> {
    parse_mirror_list(&format!(
        "env:\n  MIRROR_IMAGES: |\n    library/postgres:16\n    # a comment\n    pgvector/pgvector:pg16\n    moby/buildkit:buildx-stable-1\n    library/rust:1-bookworm@{PIN}\n\njobs:\n"
    ))
    .expect("the test list parses")
}

/// What the binary exits with on one CI file holding `text`.
fn ci(text: &str) -> i32 {
    let mirror = test_mirror();
    let rules = Rules {
        ci: true,
        mirror: Some(&mirror),
    };
    let report = check_file(
        &format!("{text}\n"),
        "ci.yml",
        ".github/workflows/ci.yml",
        rules,
    );
    i32::from(!report.problems.is_empty())
}

macro_rules! ci_case {
    ($fn:ident, $want:literal, $text:expr) => {
        #[test]
        fn $fn() {
            assert_eq!(ci($text), $want, "{}", stringify!($fn));
        }
    };
}

ci_case!(
    ci_a_mirrored_service_image_passes,
    0,
    "        image: ghcr.io/jeremyandrews/ci-mirror/postgres:16"
);
ci_case!(
    ci_an_ecr_public_image_fails,
    1,
    "        image: public.ecr.aws/docker/library/postgres:16"
);
ci_case!(
    ci_an_allowlisted_docker_hub_image_fails,
    1,
    "        image: pgvector/pgvector:pg17"
);
ci_case!(
    ci_a_docker_hub_image_the_mirror_carries_fails,
    1,
    "        image: pgvector/pgvector:pg16"
);
ci_case!(
    ci_a_publisher_registry_image_fails,
    1,
    "        image: ghcr.io/aquasecurity/trivy:0.76.2"
);
ci_case!(
    ci_an_image_the_mirror_does_not_list_fails,
    1,
    "        image: ghcr.io/jeremyandrews/ci-mirror/redis:7"
);
ci_case!(
    ci_another_tag_of_a_mirrored_image_fails,
    1,
    "        image: ghcr.io/jeremyandrews/ci-mirror/postgres:17"
);
ci_case!(
    ci_the_listed_digest_passes,
    0,
    "        image: ghcr.io/jeremyandrews/ci-mirror/rust:1-bookworm@sha256:75d26c23c24cc6ea1cdabf0714a6bff8fd7bf3248716043fd7ae86dac7f41b94"
);
ci_case!(
    ci_another_digest_fails,
    1,
    "        image: ghcr.io/jeremyandrews/ci-mirror/rust:1-bookworm@sha256:0000000000000000000000000000000000000000000000000000000000000000"
);
ci_case!(
    ci_a_digest_on_an_unpinned_entry_fails,
    1,
    "        image: ghcr.io/jeremyandrews/ci-mirror/postgres:16@sha256:0000000000000000000000000000000000000000000000000000000000000000"
);
ci_case!(
    ci_a_docker_run_outside_the_mirror_fails,
    1,
    "        run: docker run --rm public.ecr.aws/docker/library/redis:7 redis-cli"
);
ci_case!(
    ci_ecr_public_text_anywhere_fails,
    1,
    "        run: echo public.ecr.aws/docker/library"
);
ci_case!(
    ci_a_comment_naming_ecr_public_passes,
    0,
    "        # once from public.ecr.aws/docker/library"
);
ci_case!(
    ci_base_registry_from_ecr_public_fails,
    1,
    "jobs:
  b:
    permissions:
      packages: read
    steps:
      - uses: docker/login-action@v3
        with:
          registry: ghcr.io
      - uses: docker/build-push-action@v6
        with:
          build-args: BASE_REGISTRY=public.ecr.aws/docker/library
      - run: true"
);
ci_case!(
    ci_base_registry_from_another_ghcr_path_fails,
    1,
    "jobs:
  b:
    permissions:
      packages: read
    steps:
      - uses: docker/login-action@v3
        with:
          registry: ghcr.io
      - uses: docker/build-push-action@v6
        with:
          build-args: BASE_REGISTRY=ghcr.io/jeremyandrews
      - run: true"
);
ci_case!(
    ci_base_registry_from_the_mirror_passes,
    0,
    "jobs:
  b:
    permissions:
      packages: read
    steps:
      - uses: docker/login-action@v3
        with:
          registry: ghcr.io
          username: ${{ github.actor }}
      - uses: docker/setup-buildx-action@v3
        with:
          driver-opts: image=ghcr.io/jeremyandrews/ci-mirror/buildkit:buildx-stable-1
      - uses: docker/build-push-action@v6
        with:
          build-args: BASE_REGISTRY=ghcr.io/jeremyandrews/ci-mirror
      - run: true"
);
ci_case!(
    ci_a_build_from_the_mirror_before_logging_in_fails,
    1,
    "jobs:
  b:
    permissions:
      packages: read
    steps:
      - uses: docker/build-push-action@v6
        with:
          build-args: BASE_REGISTRY=ghcr.io/jeremyandrews/ci-mirror
      - uses: docker/login-action@v3
        with:
          registry: ghcr.io"
);
ci_case!(
    ci_a_login_to_another_registry_does_not_count,
    1,
    "jobs:
  b:
    permissions:
      packages: read
    steps:
      - uses: docker/login-action@v3
        with:
          registry: docker.example.com
      - uses: docker/build-push-action@v6
        with:
          build-args: BASE_REGISTRY=ghcr.io/jeremyandrews/ci-mirror"
);
ci_case!(
    ci_a_service_from_the_mirror_without_packages_read_fails,
    1,
    "jobs:
  t:
    permissions:
      contents: read
    services:
      postgres:
        image: ghcr.io/jeremyandrews/ci-mirror/postgres:16
        credentials:
          username: ${{ github.actor }}
          password: ${{ secrets.GITHUB_TOKEN }}
  u:
    permissions:
      packages: read
    steps:
      - run: true"
);
ci_case!(
    ci_a_service_from_the_mirror_with_packages_read_passes,
    0,
    "jobs:
  t:
    permissions:
      contents: read
      packages: read
    services:
      postgres:
        image: ghcr.io/jeremyandrews/ci-mirror/postgres:16
        credentials:
          username: ${{ github.actor }}
          password: ${{ secrets.GITHUB_TOKEN }}"
);
ci_case!(
    ci_packages_read_on_the_workflow_passes,
    0,
    "permissions:
  packages: read
jobs:
  t:
    services:
      postgres:
        credentials:
          username: ${{ github.actor }}
          password: ${{ secrets.GITHUB_TOKEN }}
        image: ghcr.io/jeremyandrews/ci-mirror/postgres:16"
);
ci_case!(
    ci_job_permissions_without_packages_replace_the_workflows,
    1,
    "permissions:
  packages: read
jobs:
  t:
    permissions:
      contents: read
    services:
      postgres:
        image: ghcr.io/jeremyandrews/ci-mirror/postgres:16
        credentials:
          username: ${{ github.actor }}
          password: ${{ secrets.GITHUB_TOKEN }}"
);
ci_case!(
    ci_job_flow_permissions_with_packages_pass,
    0,
    "jobs:
  t:
    permissions: { contents: read, packages: read }
    services:
      postgres:
        image: ghcr.io/jeremyandrews/ci-mirror/postgres:16
        credentials:
          username: ${{ github.actor }}
          password: ${{ secrets.GITHUB_TOKEN }}"
);
ci_case!(
    ci_a_packages_key_outside_permissions_does_not_count,
    1,
    "jobs:
  t:
    env:
      packages: read
    services:
      postgres:
        image: ghcr.io/jeremyandrews/ci-mirror/postgres:16
        credentials:
          username: ${{ github.actor }}
          password: ${{ secrets.GITHUB_TOKEN }}"
);
ci_case!(
    ci_a_service_from_the_mirror_without_credentials_fails,
    1,
    "jobs:
  t:
    permissions:
      packages: read
    services:
      postgres:
        image: ghcr.io/jeremyandrews/ci-mirror/postgres:16
        env:
          POSTGRES_USER: trovato
      redis:
        image: ghcr.io/jeremyandrews/ci-mirror/postgres:16
        credentials:
          username: ${{ github.actor }}
          password: ${{ secrets.GITHUB_TOKEN }}"
);
ci_case!(
    ci_a_matrix_image_fails,
    1,
    "    strategy:
      matrix:
        db: [postgres:16]
    services:
      postgres:
        image: ${{ matrix.db }}"
);
ci_case!(
    ci_a_variable_job_container_fails,
    1,
    "    container: ${{ inputs.image }}"
);
ci_case!(
    ci_starting_the_cluster_without_the_override_fails,
    1,
    "        run: docker compose -f docker-compose.cluster.yml up -d --no-build"
);
ci_case!(
    ci_starting_the_cluster_with_the_override_passes,
    0,
    "        run: docker compose -f docker-compose.cluster.yml -f .github/docker-compose.cluster.ci.yml up -d --no-build"
);
ci_case!(
    ci_stopping_the_cluster_without_the_override_passes,
    0,
    "        run: docker compose -f docker-compose.cluster.yml down -v"
);

/// The same text outside `.github/` keeps the rules it had: ECR Public is
/// a mirror there, and the allowlist holds.
#[test]
fn outside_github_ecr_public_still_passes() {
    assert_eq!(
        reg("        image: public.ecr.aws/docker/library/postgres:16"),
        0
    );
    assert_eq!(
        ci("        image: public.ecr.aws/docker/library/postgres:16"),
        1
    );
}

/// A CI finding says why, and the advice names the mirror workflow.
#[test]
fn ci_findings_name_the_mirror() {
    let mirror = test_mirror();
    let r = check_file(
        "        image: public.ecr.aws/docker/library/redis:7\n        image: ghcr.io/jeremyandrews/ci-mirror/redis:7\n",
        "ci.yml",
        "ci.yml",
        Rules {
            ci: true,
            mirror: Some(&mirror),
        },
    );
    assert_eq!(
        r.problems,
        [
            "ci.yml:1: image: 'public.ecr.aws/docker/library/redis:7' is not from the CI mirror (ghcr.io/jeremyandrews/ci-mirror)",
            "ci.yml:1: 'public.ecr.aws/docker/library/redis:7' names ECR Public",
            "ci.yml:2: image: 'ghcr.io/jeremyandrews/ci-mirror/redis:7' is not in the mirror's list (MIRROR_IMAGES in .github/workflows/ci-image-mirror.yml)",
        ]
    );
    assert!(MIRROR_ADVICE.contains(MIRROR_WORKFLOW));
}

#[test]
fn the_mirror_list_parses() {
    let list = test_mirror();
    let names: Vec<&str> = list.iter().map(|m| m.name_tag.as_str()).collect();
    assert_eq!(
        names,
        [
            "postgres:16",
            "pgvector:pg16",
            "buildkit:buildx-stable-1",
            "rust:1-bookworm"
        ]
    );
    assert_eq!(list[3].digest.as_deref(), Some(PIN));
    assert_eq!(list[0].digest, None);
}

#[test]
fn the_repositorys_mirror_list_parses() {
    let text = std::fs::read_to_string(crate::paths::repo_root().join(MIRROR_WORKFLOW))
        .expect("the mirror workflow");
    let list = parse_mirror_list(&text).expect("its list parses");
    assert!(list.iter().any(|m| m.name_tag == "postgres:16"));
}

#[test]
fn a_mirror_list_line_that_is_not_an_image_fails() {
    let e = parse_mirror_list("  MIRROR_IMAGES: |\n    postgres:16\n").unwrap_err();
    assert!(e.contains("is not `<owner>/<repo>:<tag>"), "{e}");
    assert!(parse_mirror_list("  MIRROR_IMAGES: |\n    library/redis\n").is_err());
    assert!(parse_mirror_list("  MIRROR_IMAGES: |\n    library/redis:7@sha256:abc\n").is_err());
}

#[test]
fn a_mirror_list_naming_one_copy_twice_fails() {
    let e = parse_mirror_list("  MIRROR_IMAGES: |\n    library/redis:7\n    other/redis:7\n")
        .unwrap_err();
    assert!(e.contains("listed twice"), "{e}");
}

#[test]
fn a_missing_or_empty_mirror_list_fails() {
    assert!(parse_mirror_list("env:\n  OTHER: 1\n").is_err());
    assert!(parse_mirror_list("  MIRROR_IMAGES: |\n\n  NEXT: 1\n").is_err());
}

#[test]
fn a_dockerfile_base_image_the_mirror_pins_passes() {
    let text = format!(
        "ARG BASE_REGISTRY=docker.io/library\nFROM ${{BASE_REGISTRY}}/rust:1-bookworm@{PIN} AS chef\nFROM chef AS cook\n"
    );
    assert_eq!(
        check_dockerfile(&text, "Dockerfile", &test_mirror()),
        Vec::<String>::new()
    );
}

#[test]
fn a_dockerfile_base_image_at_another_digest_fails() {
    let text = "FROM ${BASE_REGISTRY}/rust:1-bookworm@sha256:0000000000000000000000000000000000000000000000000000000000000000\n";
    assert_eq!(
        check_dockerfile(text, "Dockerfile", &test_mirror()).len(),
        1
    );
}

#[test]
fn a_dockerfile_base_image_the_mirror_lacks_fails() {
    let text = format!(
        "FROM ${{BASE_REGISTRY}}/debian:bookworm-slim@{PIN}\nFROM ${{BASE_REGISTRY}}/rust:1-bookworm\n"
    );
    assert_eq!(
        check_dockerfile(&text, "Dockerfile", &test_mirror()).len(),
        2
    );
}

#[test]
fn the_repositorys_dockerfile_is_in_its_mirror_list() {
    let root = crate::paths::repo_root();
    let list = parse_mirror_list(
        &std::fs::read_to_string(root.join(MIRROR_WORKFLOW)).expect("the mirror workflow"),
    )
    .expect("its list parses");
    let dockerfile = std::fs::read_to_string(root.join("Dockerfile")).expect("the Dockerfile");
    assert_eq!(
        check_dockerfile(&dockerfile, "Dockerfile", &list),
        Vec::<String>::new()
    );
}

const COMPOSE: &str = "x-kernel: &kernel
  image: trovato-cluster:local

services:
  postgres:
    image: pgvector/pgvector:pg17
  node-a:
    <<: *kernel
  proxy:
    image: public.ecr.aws/docker/library/haproxy:2.9-alpine
";

#[test]
fn a_cluster_override_covering_every_pulled_image_passes() {
    let overlay = "services:\n  postgres:\n    image: ghcr.io/jeremyandrews/ci-mirror/pgvector:pg17\n  proxy:\n    image: ghcr.io/jeremyandrews/ci-mirror/haproxy:2.9-alpine\n";
    assert_eq!(
        check_cluster_override(COMPOSE, overlay),
        Vec::<String>::new()
    );
}

#[test]
fn a_cluster_override_missing_a_service_fails() {
    let overlay =
        "services:\n  postgres:\n    image: ghcr.io/jeremyandrews/ci-mirror/pgvector:pg17\n";
    let problems = check_cluster_override(COMPOSE, overlay);
    assert_eq!(problems.len(), 1);
    assert!(problems[0].contains("service proxy"), "{problems:?}");
}

/// The mirror workflow itself names the sources; the rest of `.github/`
/// may not.
#[test]
fn the_mirror_workflow_alone_is_exempt() {
    assert_eq!(SOURCE_EXEMPT.len(), 1);
    assert_eq!(SOURCE_EXEMPT[0].0, MIRROR_WORKFLOW);
    assert!(!SOURCE_EXEMPT[0].1.trim().is_empty());
}

#[test]
fn a_dockerfile_stage_pulling_around_base_registry_fails() {
    let text = format!(
        "FROM ${{BASE_REGISTRY}}/rust:1-bookworm@{PIN} AS chef\nFROM chef AS cook\nFROM docker.io/library/alpine:3@{PIN} AS extra\nFROM --platform=$BUILDPLATFORM alpine:3\n"
    );
    let problems = check_dockerfile(&text, "Dockerfile", &test_mirror());
    assert_eq!(problems.len(), 2, "{problems:?}");
    assert!(problems[0].starts_with("Dockerfile:3:"), "{problems:?}");
    assert!(problems[1].starts_with("Dockerfile:4:"), "{problems:?}");
}

#[test]
fn a_dockerfile_from_an_earlier_stage_or_scratch_passes() {
    let text = format!(
        "FROM ${{BASE_REGISTRY}}/rust:1-bookworm@{PIN} AS Chef\nfrom chef as cook\nFROM cook\nFROM scratch\n"
    );
    assert_eq!(
        check_dockerfile(&text, "Dockerfile", &test_mirror()),
        Vec::<String>::new()
    );
}

#[test]
fn a_cluster_override_naming_another_image_or_tag_fails() {
    let overlay = "services:\n  postgres:\n    image: ghcr.io/jeremyandrews/ci-mirror/pgvector:pg16\n  proxy:\n    image: ghcr.io/jeremyandrews/ci-mirror/redis:7-alpine\n";
    let problems = check_cluster_override(COMPOSE, overlay);
    assert_eq!(problems.len(), 2, "{problems:?}");
    assert!(problems[0].contains("service postgres"), "{problems:?}");
    assert!(
        problems[0].contains("ci-mirror/pgvector:pg17"),
        "{problems:?}"
    );
    assert!(problems[1].contains("service proxy"), "{problems:?}");
}

/// The command classifies a file under `.github/` as CI's, fails it, and
/// prints the mirror advice; the same text elsewhere passes.
#[test]
fn the_command_holds_files_under_github_to_the_mirror() {
    let root = tempfile::tempdir().expect("a temporary directory");
    let workflows = root.path().join(".github/workflows");
    std::fs::create_dir_all(&workflows).expect("the workflows directory");
    std::fs::write(
        root.path().join(MIRROR_WORKFLOW),
        "env:\n  MIRROR_IMAGES: |\n    library/postgres:16\n",
    )
    .expect("the mirror workflow");
    let text = "        image: public.ecr.aws/docker/library/postgres:16\n";
    let ci_file = workflows.join("ci.yml");
    std::fs::write(&ci_file, text).expect("a workflow");
    let other = root.path().join("other.yml");
    std::fs::write(&other, text).expect("a file outside .github");

    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run(&[ci_file.into_os_string()], root.path(), &mut out, &mut err);
    let out = String::from_utf8_lossy(&out);
    assert!(matches!(code, Ok(1)), "{out}");
    assert!(
        out.contains(".github/workflows/ci.yml:1: image: 'public.ecr.aws/docker/library/postgres:16' is not from the CI mirror"),
        "{out}"
    );
    assert!(out.contains(MIRROR_ADVICE), "{out}");
    assert!(!out.contains(ADVICE), "{out}");

    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run(&[other.into_os_string()], root.path(), &mut out, &mut err);
    assert!(matches!(code, Ok(0)), "{}", String::from_utf8_lossy(&out));
}
