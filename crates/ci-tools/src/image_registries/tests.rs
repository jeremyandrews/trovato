//! The guard's cases, one test each, named as in `scripts/ci-scripts-test.sh`
//! (which still runs every one of them through the binary, end to end).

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
    the_allowlisted_builder_image_passes,
    "registries: the allowlisted builder image passes",
    0,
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
    "        image: pgvector/pgvector:pg16"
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
